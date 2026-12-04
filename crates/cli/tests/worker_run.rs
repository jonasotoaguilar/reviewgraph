//! End-to-end behaviour of `reviewgraph worker run` against a stub Pi.
//!
//! The stub is a real executable placed first on `PATH`, so the launcher is
//! tested at its process boundary without a model, a provider or a network.
//! Every assertion is about what the command carried or what the RPC stream and
//! the process status actually produced: an acknowledgement is never a result,
//! and only a durable submission exits successfully.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::Value;

/// The tools the developer session owns; none may reach a worker.
const DEVELOPER_TOOLS: &[&str] = &[
    "rg_open",
    "rg_status",
    "rg_findings",
    "rg_inspect",
    "rg_finalize",
    "rg_reopen",
    "rg_resolve",
    "rg_close",
    "rg_deep_scan",
    "rg_scan_status",
    "rg_scan_report",
    "rg_verify",
];

/// The PRD role table, in the order the role model reports it.
const ROLE_TOOLS: &[(&str, &[&str])] = &[
    ("rg-router", &["rg_start"]),
    ("lens-reviewer", &["rg_analysis", "rg_related", "rg_submit"]),
    ("rg-map", &["rg_map_submit", "rg_evidence"]),
    ("rg-hunt", &["rg_submit", "rg_evidence"]),
    ("rg-verify", &["rg_verify_submit", "rg_evidence"]),
];

const STUB: &str = r#"#!/bin/sh
if [ -n "$STUB_ARGS" ]; then printf '%s\n' "$@" > "$STUB_ARGS"; fi
case "$STUB_SCENARIO" in
  submitted)
    printf '%s\n' '{"type":"response","id":"prompt-1","command":"prompt","success":true,"data":{"disposition":"started"}}'
    printf '%s\n' '{"type":"tool_execution_start","toolName":"rg_verify_submit"}'
    printf '%s\n' '{"type":"tool_execution_end","toolName":"rg_verify_submit","isError":false,"result":{"details":{"accepted":true,"status":"queued"}}}'
    ;;
  no-submission)
    printf '%s\n' '{"type":"response","id":"prompt-1","command":"prompt","success":true,"data":{"disposition":"started"}}'
    ;;
  failed)
    printf 'stub exploded\n' >&2
    exit 3
    ;;
  durable)
    printf '%s\n' '{"type":"response","id":"prompt-1","command":"prompt","success":true,"data":{"disposition":"started"}}'
    if [ -n "$STUB_FINISH" ]; then
      "$STUB_FINISH" job finish --job "$STUB_JOB" --lease-token "$STUB_TOKEN" --json >/dev/null
    fi
    ;;
  sleeping)
    if [ -n "$STUB_CHILD_PID" ]; then
      sleep 60 &
      echo $! > "$STUB_CHILD_PID"
      wait
    fi
    ;;
esac
exit 0
"#;

struct Fixture {
    /// One claimed job per role, so a run always holds the work it executes.
    jobs: Vec<(&'static str, String, String)>,
    dir: tempfile::TempDir,
    bin_dir: PathBuf,
    stub: PathBuf,
    args_file: PathBuf,
    child_pid_file: PathBuf,
    prompt: PathBuf,
    extension: PathBuf,
    cancel_file: PathBuf,
}

fn commit(repo: &Path, message: &str) -> String {
    // Each commit must change something, so the content names the commit.
    fs::write(
        repo.join("lib.ts"),
        format!("export function {message}() {{ return 1; }}\n"),
    )
    .expect("write fixture file");
    git(repo, &["add", "-A"]);
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            message,
        ],
    );
    git(repo, &["rev-parse", "HEAD"]).trim().to_owned()
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git is available");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("git stdout is UTF-8")
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let bin_dir = dir.path().join("bin");
    fs::create_dir(&bin_dir).expect("create stub directory");
    let stub = bin_dir.join("pi");
    fs::write(&stub, STUB).expect("write the stub");
    let mut permissions = fs::metadata(&stub).expect("stat the stub").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&stub, permissions).expect("make the stub executable");
    let prompt = dir.path().join("prompt.md");
    fs::write(&prompt, "You are the independent verifier.\n").expect("write the prompt");
    let extension = dir.path().join("worker.ts");
    fs::write(&extension, "export default function () {}\n").expect("write the extension");

    // A worker can only run work the caller holds, so the fixture leases one job
    // per role, in the kind that role is bound to.
    let base = commit(dir.path(), "base");
    git(dir.path(), &["branch", "feature"]);
    git(dir.path(), &["switch", "-q", "-c", "candidate"]);
    let head = commit(dir.path(), "work");
    run_cli(
        dir.path(),
        &[
            "candidate",
            "open",
            "--branch",
            "candidate",
            "--base",
            &base,
        ],
    );
    let candidate =
        String::from_utf8(run_cli(dir.path(), &["candidate", "status", "--json"]).stdout)
            .map(|text| text.trim().to_owned())
            .expect("stdout is UTF-8");
    let candidate =
        serde_json::from_str::<Value>(&candidate).expect("a JSON envelope")["data"]["candidates"]
            [0]["id"]
            .as_str()
            .expect("candidate id")
            .to_owned();
    let mut jobs = Vec::new();
    for (role, kind) in [
        ("rg-router", "route"),
        ("lens-reviewer", "review.security"),
        ("rg-map", "map"),
        ("rg-hunt", "hunt"),
        ("rg-verify", "verify"),
    ] {
        run_cli(
            dir.path(),
            &[
                "job",
                "submit",
                "--candidate",
                &candidate,
                "--commit",
                &head,
                "--kind",
                kind,
            ],
        );
        let claimed = String::from_utf8(
            run_cli(
                dir.path(),
                &["job", "claim", "--lease-seconds", "600", "--json"],
            )
            .stdout,
        )
        .expect("stdout is UTF-8");
        let claimed = serde_json::from_str::<Value>(&claimed).expect("a JSON envelope");
        let job = claimed["data"]["job"]["id"]
            .as_str()
            .expect("job id")
            .to_owned();
        let token = claimed["data"]["lease_token"]
            .as_str()
            .expect("lease token")
            .to_owned();
        jobs.push((role, job, token));
    }

    Fixture {
        jobs,
        args_file: dir.path().join("args.txt"),
        child_pid_file: dir.path().join("child.pid"),
        cancel_file: dir.path().join("cancel"),
        dir,
        bin_dir,
        stub,
        prompt,
        extension,
    }
}

fn run_cli(repo: &Path, args: &[&str]) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .current_dir(repo)
        .args(args)
        .output()
        .expect("reviewgraph binary runs");
    assert_eq!(
        output.status.code(),
        Some(0),
        "reviewgraph {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn command(fixture: &Fixture, scenario: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_reviewgraph"));
    command
        .current_dir(fixture.dir.path())
        .env("STUB_SCENARIO", scenario)
        .env("STUB_ARGS", &fixture.args_file)
        .env("STUB_CHILD_PID", &fixture.child_pid_file)
        .env(
            "PATH",
            format!(
                "{}:{}",
                fixture.bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        );
    command
}

fn base_args(fixture: &Fixture, role: &str) -> Vec<String> {
    let (_, job, token) = fixture
        .jobs
        .iter()
        .find(|(name, _, _)| *name == role)
        .expect("the fixture leases one job per role");
    vec![
        "worker".to_owned(),
        "run".to_owned(),
        "--role".to_owned(),
        role.to_owned(),
        "--job".to_owned(),
        job.clone(),
        "--lease-token".to_owned(),
        token.clone(),
        "--prompt".to_owned(),
        fixture.prompt.display().to_string(),
        "--model".to_owned(),
        "stub/model".to_owned(),
        "--timeout".to_owned(),
        "10".to_owned(),
        "--extension".to_owned(),
        fixture.extension.display().to_string(),
        "--json".to_owned(),
    ]
}

fn run(fixture: &Fixture, scenario: &str, role: &str) -> Output {
    command(fixture, scenario)
        .args(base_args(fixture, role))
        .output()
        .expect("reviewgraph binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

fn envelope(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("stdout is one JSON object")
}

fn recorded_arguments(fixture: &Fixture) -> Vec<String> {
    let text = fs::read_to_string(&fixture.args_file).expect("the stub recorded its arguments");
    text.lines().map(str::to_owned).collect()
}

fn store_of(repo: &Path) -> PathBuf {
    let common = git(repo, &["rev-parse", "--git-common-dir"]);
    let common = PathBuf::from(common.trim_end());
    let common = if common.is_absolute() {
        common
    } else {
        repo.join(common)
    };
    common.join("reviewgraph")
}

fn tool_arguments(arguments: &[String]) -> Vec<&str> {
    arguments
        .windows(2)
        .filter(|pair| pair[0] == "-t")
        .map(|pair| pair[1].as_str())
        .collect()
}

fn value_after<'a>(arguments: &'a [String], flag: &str) -> &'a str {
    let index = arguments
        .iter()
        .position(|argument| argument == flag)
        .unwrap_or_else(|| panic!("missing {flag} in {arguments:?}"));
    arguments
        .get(index + 1)
        .unwrap_or_else(|| panic!("{flag} has no value"))
}

fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        sleep(Duration::from_millis(20));
    }
    panic!("{} was never written", path.display());
}

fn wait_for_gone(pid: u32) {
    let path = PathBuf::from(format!("/proc/{pid}"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !path.exists() {
            return;
        }
        sleep(Duration::from_millis(20));
    }
    panic!("child process {pid} is still alive");
}

#[test]
fn every_role_carries_exactly_its_tools_and_no_developer_tool() {
    let fixture = fixture();
    for (role, expected) in ROLE_TOOLS {
        let _ = fs::remove_file(&fixture.args_file);
        let output = run(&fixture, "no-submission", role);
        assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));

        let arguments = recorded_arguments(&fixture);
        assert_eq!(
            tool_arguments(&arguments),
            *expected,
            "role {role} arguments {arguments:?}"
        );
        let count = arguments
            .iter()
            .filter(|argument| *argument == "-t")
            .count();
        assert_eq!(count, expected.len(), "role {role} arguments {arguments:?}");
        for developer in DEVELOPER_TOOLS {
            assert!(
                !arguments.iter().any(|argument| argument == developer),
                "role {role} received developer tool {developer}: {arguments:?}"
            );
        }
        assert!(!arguments.iter().any(|argument| argument == "--no-tools"));

        for (flag, next) in [
            ("--mode", "rpc"),
            ("--model", "stub/model"),
            ("-e", &fixture.extension.display().to_string()),
        ] {
            assert_eq!(value_after(&arguments, flag), next, "role {role}");
        }
        for flag in ["--no-session", "-ne", "-ns", "-nc", "-np", "--no-mcp"] {
            assert!(
                arguments.iter().any(|argument| argument == flag),
                "role {role} is missing {flag}: {arguments:?}"
            );
        }

        let agent_dir = Path::new(value_after(&arguments, "--agent-dir"));
        assert!(
            agent_dir.starts_with(store_of(fixture.dir.path()).join("workers")),
            "agent dir {} is outside the store",
            agent_dir.display()
        );
        assert!(
            agent_dir.is_dir(),
            "agent dir {} missing",
            agent_dir.display()
        );
        assert_eq!(
            Path::new(value_after(&arguments, "--system-prompt")),
            fs::canonicalize(&fixture.prompt).expect("the prompt resolves")
        );
        assert!(
            !arguments.iter().any(|argument| argument == "lease-secret"),
            "the lease token reached the command line: {arguments:?}"
        );
    }
}

#[test]
fn an_acknowledgement_followed_by_a_tool_result_is_not_a_submission() {
    let fixture = fixture();
    let output = run(&fixture, "submitted", "rg-verify");

    // The tool result says `accepted`, but nothing durable was recorded, so the
    // run approved nothing and must not exit successfully.
    assert_eq!(output.status.code(), Some(5), "{}", stdout(&output));
    let envelope = envelope(&output);
    let data = &envelope["data"];
    assert_eq!(data["outcome"], "completed_without_submission");
    assert_eq!(data["acknowledged"], true);
    assert_eq!(data["submitted"], false);
    assert_eq!(data["durable_submission"], false);
    assert_eq!(
        data["tool_executions"],
        serde_json::json!(["rg_verify_submit"])
    );
}

#[test]
fn an_acknowledgement_and_a_zero_exit_without_a_submission_are_incomplete() {
    let fixture = fixture();
    let output = run(&fixture, "no-submission", "rg-verify");

    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    let envelope = envelope(&output);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["kind"], "worker_incomplete");
    let data = &envelope["data"];
    assert_eq!(data["outcome"], "completed_without_submission");
    assert_eq!(data["acknowledged"], true);
    assert_eq!(data["submitted"], false);
    assert_eq!(data["submission_source"], Value::Null);
    assert_eq!(data["exit_code"], 0);
}

#[test]
fn a_durable_job_result_is_a_submission_without_a_tool_result() {
    let fixture = fixture();
    let (_, job, token) = fixture
        .jobs
        .iter()
        .find(|(name, _, _)| *name == "rg-verify")
        .expect("the fixture leases a verifier job")
        .clone();

    // A durable row is the only thing that makes a run a submission, and the
    // worker writes it through its allowlisted tool, not through stdout.
    let output = command(&fixture, "durable")
        .env("STUB_FINISH", env!("CARGO_BIN_EXE_reviewgraph"))
        .env("STUB_JOB", &job)
        .env("STUB_TOKEN", &token)
        .args([
            "worker",
            "run",
            "--role",
            "rg-verify",
            "--job",
            &job,
            "--lease-token",
            &token,
            "--prompt",
            fixture.prompt.to_str().expect("prompt path is UTF-8"),
            "--model",
            "stub/model",
            "--timeout",
            "10",
            "--extension",
            fixture.extension.to_str().expect("extension path is UTF-8"),
            "--json",
        ])
        .output()
        .expect("reviewgraph binary runs");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let envelope = envelope(&output);
    assert_eq!(envelope["ok"], true);
    let data = &envelope["data"];
    assert_eq!(data["outcome"], "submitted");
    assert_eq!(data["submitted"], true);
    assert_eq!(data["durable_submission"], true);
    assert_eq!(data["submission_source"], "job_result");
    assert_eq!(data["submission_tool"], Value::Null);
    assert_eq!(data["job_result"], "accepted");
    assert_eq!(data["job_generation"], 1);
}

#[test]
fn a_non_zero_exit_is_failed_with_its_stderr() {
    let fixture = fixture();
    let output = run(&fixture, "failed", "rg-verify");

    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    let envelope = envelope(&output);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["kind"], "runtime_failure");
    assert_eq!(envelope["data"]["outcome"], "failed");
    assert_eq!(envelope["data"]["exit_code"], 3);
    assert_eq!(envelope["data"]["submitted"], false);
    assert!(
        envelope["data"]["stderr"]
            .as_str()
            .expect("stderr evidence is text")
            .contains("stub exploded"),
        "{}",
        envelope["data"]["stderr"]
    );
}

#[test]
fn a_run_over_its_timeout_is_killed_without_leaving_a_child() {
    let fixture = fixture();
    let mut arguments = base_args(&fixture, "rg-verify");
    let timeout = arguments
        .iter()
        .position(|argument| argument == "--timeout")
        .expect("--timeout is present");
    arguments[timeout + 1] = "1".to_owned();

    let started = Instant::now();
    let output = command(&fixture, "sleeping")
        .args(&arguments)
        .output()
        .expect("reviewgraph binary runs");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the timeout did not bound the run"
    );
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    let envelope = envelope(&output);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["kind"], "worker_timed_out");
    assert_eq!(envelope["data"]["outcome"], "timed_out");
    assert_eq!(envelope["data"]["timed_out"], true);
    assert_eq!(envelope["data"]["submitted"], false);

    let pid = fs::read_to_string(&fixture.child_pid_file)
        .expect("the stub reported its child")
        .trim()
        .parse()
        .expect("the child pid is a number");
    wait_for_gone(pid);
}

#[test]
fn a_cancellation_request_stops_the_run_as_cancelled() {
    let fixture = fixture();
    let mut arguments = base_args(&fixture, "rg-verify");
    arguments.extend([
        "--cancel-file".to_owned(),
        fixture.cancel_file.display().to_string(),
    ]);

    let mut child = command(&fixture, "sleeping")
        .args(&arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("reviewgraph binary runs");
    wait_for_file(&fixture.child_pid_file);
    fs::write(&fixture.cancel_file, "cancel\n").expect("write the cancellation request");
    let output = child.wait_with_output().expect("read the command result");

    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    let envelope = envelope(&output);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["kind"], "worker_cancelled");
    assert_eq!(envelope["data"]["outcome"], "cancelled");
    assert_eq!(envelope["data"]["cancelled"], true);
    assert_eq!(envelope["data"]["submitted"], false);
    assert_eq!(envelope["data"]["timed_out"], false);

    let pid = fs::read_to_string(&fixture.child_pid_file)
        .expect("the stub reported its child")
        .trim()
        .parse()
        .expect("the child pid is a number");
    wait_for_gone(pid);
}

#[test]
fn an_unknown_role_is_refused_before_any_process_starts() {
    let fixture = fixture();
    let output = command(&fixture, "no-submission")
        .args([
            "worker",
            "run",
            "--role",
            "general-worker",
            "--job",
            "job-1",
            "--lease-token",
            "lease-secret",
            "--prompt",
            fixture.prompt.to_str().expect("prompt path is UTF-8"),
            "--model",
            "stub/model",
            "--json",
        ])
        .output()
        .expect("reviewgraph binary runs");

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let envelope = envelope(&output);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["kind"], "invalid_usage");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .expect("the refusal is text")
            .contains("general-worker")
    );
    assert!(
        !fixture.args_file.exists(),
        "the stub ran for a refused role"
    );
    assert!(!fixture.child_pid_file.exists());
}

#[test]
fn the_binary_path_can_be_substituted() {
    let fixture = fixture();
    let (_, job, token) = fixture
        .jobs
        .iter()
        .find(|(name, _, _)| *name == "rg-verify")
        .expect("the fixture leases a verifier job")
        .clone();
    let mut arguments = base_args(&fixture, "rg-verify");
    arguments.extend(["--binary".to_owned(), fixture.stub.display().to_string()]);
    let output = Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .current_dir(fixture.dir.path())
        .env("STUB_SCENARIO", "durable")
        .env("STUB_ARGS", &fixture.args_file)
        .env("STUB_CHILD_PID", &fixture.child_pid_file)
        .env("STUB_FINISH", env!("CARGO_BIN_EXE_reviewgraph"))
        .env("STUB_JOB", &job)
        .env("STUB_TOKEN", &token)
        // The default `pi` must not be reachable: only --binary may be used.
        .env("PATH", "/usr/bin:/bin")
        .args(&arguments)
        .output()
        .expect("reviewgraph binary runs");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let envelope = envelope(&output);
    assert_eq!(envelope["data"]["outcome"], "submitted");
    assert_eq!(
        envelope["data"]["binary"],
        fixture.stub.display().to_string()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_child_that_leaves_the_process_group_is_killed_too() {
    let fixture = fixture();
    fs::write(
        &fixture.stub,
        "#!/bin/sh\nsetsid sleep 5 </dev/null >/dev/null 2>&1 &\n\
         printf '%s\\n' \"$!\" > \"$STUB_CHILD_PID\"\nwait\n",
    )
    .expect("write the detached stub");
    let mut arguments = base_args(&fixture, "rg-verify");
    let index = arguments
        .iter()
        .position(|argument| argument == "--timeout")
        .expect("the base arguments carry a timeout");
    arguments[index + 1] = "1".to_owned();

    let output = command(&fixture, "detached")
        .args(&arguments)
        .output()
        .expect("reviewgraph binary runs");
    assert_eq!(output.status.code(), Some(5), "{}", stdout(&output));
    assert_eq!(envelope(&output)["data"]["outcome"], "timed_out");

    let pid = fs::read_to_string(&fixture.child_pid_file).expect("the stub wrote its child pid");
    match fs::read_to_string(format!("/proc/{}/stat", pid.trim())) {
        Ok(stat) => {
            let state = stat
                .rsplit_once(')')
                .expect("the stat line carries the command")
                .1
                .split_whitespace()
                .next();
            assert!(
                matches!(state, Some("Z") | Some("X") | None),
                "child {pid} is still running after the timeout"
            );
        }
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
    }
}

#[test]
fn a_run_for_a_role_the_job_does_not_bind_is_refused() {
    let fixture = fixture();
    let (_, job, token) = fixture
        .jobs
        .iter()
        .find(|(name, _, _)| *name == "rg-verify")
        .expect("the fixture leases a verifier job")
        .clone();
    let output = command(&fixture, "no-submission")
        .args([
            "worker",
            "run",
            "--role",
            "rg-router",
            "--job",
            &job,
            "--lease-token",
            &token,
            "--prompt",
            fixture.prompt.to_str().expect("prompt path is UTF-8"),
            "--model",
            "stub/model",
            "--json",
        ])
        .output()
        .expect("reviewgraph binary runs");

    assert_eq!(output.status.code(), Some(2), "{}", stdout(&output));
    let envelope = envelope(&output);
    assert!(
        envelope["error"]["message"]
            .as_str()
            .expect("an error message")
            .contains("not for `rg-router`"),
        "{envelope}"
    );
    assert!(
        !fixture.args_file.exists(),
        "the stub ran for a role the job does not bind"
    );
}

#[test]
fn a_run_without_a_held_lease_is_refused_before_the_process_starts() {
    let fixture = fixture();
    let (_, job, _) = fixture
        .jobs
        .iter()
        .find(|(name, _, _)| *name == "rg-verify")
        .expect("the fixture leases a verifier job")
        .clone();
    let output = command(&fixture, "no-submission")
        .args([
            "worker",
            "run",
            "--role",
            "rg-verify",
            "--job",
            &job,
            "--lease-token",
            "not-the-token",
            "--prompt",
            fixture.prompt.to_str().expect("prompt path is UTF-8"),
            "--model",
            "stub/model",
            "--json",
        ])
        .output()
        .expect("reviewgraph binary runs");

    assert_eq!(output.status.code(), Some(5), "{}", stdout(&output));
    assert!(
        !fixture.args_file.exists(),
        "the stub ran without a held lease"
    );
}

#[test]
fn a_finished_job_with_a_wrong_token_never_starts() {
    let fixture = fixture();
    let (_, job, token) = fixture
        .jobs
        .iter()
        .find(|(name, _, _)| *name == "rg-verify")
        .expect("the fixture leases a verifier job")
        .clone();
    run_cli(
        fixture.dir.path(),
        &["job", "finish", "--job", &job, "--lease-token", &token],
    );
    fs::write(&fixture.cancel_file, "cancel\n").expect("write the cancel file");

    let mut arguments = base_args(&fixture, "rg-verify");
    let index = arguments
        .iter()
        .position(|argument| argument == "--lease-token")
        .expect("the base arguments carry a lease token");
    arguments[index + 1] = "wrong-token".to_owned();
    let output = command(&fixture, "no-submission")
        .args(&arguments)
        .arg("--cancel-file")
        .arg(&fixture.cancel_file)
        .output()
        .expect("reviewgraph binary runs");

    // The finished job's own row must not be read as this run's work.
    assert_eq!(output.status.code(), Some(5), "{}", stdout(&output));
    assert!(
        envelope(&output)["error"]["message"]
            .as_str()
            .expect("an error message")
            .contains("is not held by an active lease"),
        "{}",
        stdout(&output)
    );
    assert!(
        !fixture.args_file.exists(),
        "the stub ran for a finished job"
    );
}

#[test]
fn a_queued_tool_result_does_not_mask_a_nonzero_exit() {
    let fixture = fixture();
    fs::write(&fixture.stub, STUB.replace("\nexit 0\n", "\nexit 3\n"))
        .expect("write the failing stub");

    let output = run(&fixture, "submitted", "rg-verify");
    assert_eq!(output.status.code(), Some(5), "{}", stdout(&output));
    let report = envelope(&output);
    assert_eq!(report["data"]["outcome"], "failed");
    assert_eq!(report["data"]["exit_code"], 3);
    assert_eq!(report["data"]["submitted"], false);
    assert_eq!(report["data"]["submission_source"], Value::Null);
}
