//! End-to-end behaviour of `reviewgraph candidate` against real Git repositories.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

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

fn commit(repo: &Path, message: &str) -> String {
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

fn write(repo: &Path, path: &str, contents: &str) {
    fs::create_dir_all(repo.join(path).parent().expect("file has a parent"))
        .expect("create directory");
    fs::write(repo.join(path), contents).expect("write fixture file");
}

fn run(repo: &Path, args: &[&str]) -> Output {
    run_with_env(repo, args, &[])
}

fn run_with_env(repo: &Path, args: &[&str], environment: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_reviewgraph"));
    command.current_dir(repo).args(args);
    for (name, value) in environment {
        command.env(name, value);
    }
    command.output().expect("reviewgraph binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

fn common_dir(repo: &Path) -> PathBuf {
    let path = git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    fs::canonicalize(path.trim()).expect("canonical common dir")
}

fn envelope(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("stdout is one JSON object")
}

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .expect("value is an object")
        .keys()
        .map(String::as_str)
        .collect()
}

/// A repository on `main` one commit ahead of the `feature` branch it carries.
struct Fixture {
    dir: tempfile::TempDir,
    /// Commit `feature` points at, and the tip of `main` before it advanced.
    feature: String,
    /// Tip of `main` after the advancing commit.
    advanced: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let feature = commit(repo, "base");
    git(repo, &["branch", "feature"]);
    write(repo, "lib.ts", "export function value() { return 2; }\n");
    let advanced = commit(repo, "base advances");
    Fixture {
        dir,
        feature,
        advanced,
    }
}

#[test]
fn opens_a_candidate_and_prints_it_as_human_output() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let output = run(
        repo,
        &[
            "candidate",
            "open",
            "--base",
            "refs/heads/main",
            "--branch",
            "feature",
        ],
    );

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stderr(&output), "");
    let human = stdout(&output);
    let lines = human.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 6, "{human}");
    let identifier = lines[0]
        .strip_prefix("candidate ")
        .expect("first line names the candidate");
    assert_eq!(identifier.len(), 36, "{identifier}");
    assert_eq!(lines[1], "branch refs/heads/feature");
    assert_eq!(lines[2], format!("base {}", fixture.advanced));
    assert_eq!(lines[3], format!("head {}", fixture.feature));
    assert_eq!(lines[4], "generation 1");
    assert_eq!(lines[5], "state open");
    assert!(
        !human.contains("reviewgraph.sqlite3"),
        "the database path is not printed: {human}"
    );
}

#[test]
fn prints_the_opened_candidate_as_a_versioned_json_envelope() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let output = run(
        repo,
        &[
            "candidate",
            "open",
            "--base",
            "refs/heads/main",
            "--branch",
            "feature",
            "--intent",
            "review the feature",
            "--json",
        ],
    );

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stderr(&output), "");
    let envelope = envelope(&output);
    assert_eq!(
        keys(&envelope),
        BTreeSet::from([
            "schema_version",
            "ok",
            "data",
            "warnings",
            "error",
            "request_id",
        ])
    );
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["error"], Value::Null);
    assert_eq!(envelope["warnings"], serde_json::json!([]));
    assert!(!envelope["request_id"].as_str().unwrap().is_empty());

    let common_dir = common_dir(repo);
    let data = &envelope["data"];
    assert_eq!(keys(data), BTreeSet::from(["repository", "candidate"]));
    assert_eq!(data["repository"], common_dir.to_str().unwrap());

    let candidate = &data["candidate"];
    assert_eq!(
        keys(candidate),
        BTreeSet::from([
            "closed_reason",
            "id",
            "branch_ref",
            "base_revision",
            "base_commit",
            "head_commit",
            "generation",
            "state",
            "intent",
        ])
    );
    assert_eq!(candidate["id"].as_str().unwrap().len(), 36);
    assert_eq!(candidate["branch_ref"], "refs/heads/feature");
    assert_eq!(candidate["base_revision"], "refs/heads/main");
    assert_eq!(candidate["base_commit"], fixture.advanced.as_str());
    assert_eq!(candidate["head_commit"], fixture.feature.as_str());
    assert_eq!(candidate["generation"], 1);
    assert_eq!(candidate["state"], "open");
    assert_eq!(candidate["intent"], "review the feature");
}

#[test]
fn reopening_the_same_branch_reuses_the_candidate_across_processes() {
    let fixture = fixture();
    let repo = fixture.dir.path();

    let first = run_with_env(
        repo,
        &["candidate", "open", "--base", "refs/heads/main", "--json"],
        &[("PI_SESSION_ID", "session-one")],
    );
    assert_eq!(first.status.code(), Some(0));
    let second = run_with_env(
        repo,
        &[
            "candidate",
            "open",
            "--base",
            "refs/heads/main",
            "--intent",
            "another session",
            "--json",
        ],
        &[("PI_SESSION_ID", "session-two")],
    );
    assert_eq!(second.status.code(), Some(0));

    let first = envelope(&first);
    let second = envelope(&second);
    assert_eq!(
        second["data"]["candidate"]["id"], first["data"]["candidate"]["id"],
        "identity does not depend on the Pi session that opened it"
    );
    assert_eq!(second["data"]["candidate"]["intent"], Value::Null);
    assert_eq!(
        second["data"]["candidate"]["base_commit"],
        first["data"]["candidate"]["base_commit"]
    );

    let status = run(repo, &["candidate", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0));
    let status = envelope(&status);
    let candidates = status["data"]["candidates"]
        .as_array()
        .expect("candidates are an array");
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0]["id"], first["data"]["candidate"]["id"]);
}

#[test]
fn status_carries_the_shared_database_path_and_stored_candidates() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let opened = run(
        repo,
        &[
            "candidate",
            "open",
            "--base",
            &fixture.feature,
            "--branch",
            "feature",
            "--json",
        ],
    );
    assert_eq!(opened.status.code(), Some(0));

    let status = run(repo, &["candidate", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0));
    assert_eq!(stderr(&status), "");
    let status = envelope(&status);
    assert_eq!(
        keys(&status["data"]),
        BTreeSet::from(["repository", "database", "candidates"])
    );
    let common_dir = status["data"]["repository"]
        .as_str()
        .expect("repository is a path");
    assert_eq!(
        status["data"]["database"],
        PathBuf::from(common_dir)
            .join("reviewgraph")
            .join("reviewgraph.sqlite3")
            .to_str()
            .unwrap()
    );

    let candidates = status["data"]["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0]["base_commit"], fixture.feature.as_str());
    assert_eq!(candidates[0]["state"], "open");
    assert_eq!(candidates[0]["generation"], 1);

    let one = run(
        repo,
        &[
            "candidate",
            "status",
            "--candidate",
            candidates[0]["id"].as_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(one.status.code(), Some(0));
    let one = envelope(&one);
    assert_eq!(one["data"]["candidates"].as_array().unwrap().len(), 1);

    let human = run(repo, &["candidate", "status"]);
    assert_eq!(human.status.code(), Some(0));
    assert_eq!(
        stdout(&human),
        format!(
            "repository {common_dir}\n{} refs/heads/feature base {} head {} generation 1 state open\n",
            candidates[0]["id"].as_str().unwrap(),
            fixture.feature,
            fixture.feature
        )
    );
    assert!(!stdout(&human).contains("reviewgraph.sqlite3"));
}

#[test]
fn a_fresh_repository_has_no_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    commit(repo, "base");

    let output = run(repo, &["candidate", "status", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&output)).unwrap()["data"]["candidates"],
        serde_json::json!([])
    );

    let human = run(repo, &["candidate", "status"]);
    assert_eq!(
        stdout(&human),
        format!("repository {}\n", common_dir(repo).to_str().unwrap())
    );
}

#[test]
fn rejects_missing_and_unknown_inputs_with_their_own_exit_codes() {
    let fixture = fixture();
    let repo = fixture.dir.path();

    let missing = run(repo, &["candidate", "open", "--json"]);
    assert_eq!(missing.status.code(), Some(2));
    let message = stderr(&missing);
    assert!(
        message.contains("--base"),
        "stderr names the missing option"
    );
    let missing_envelope = envelope(&missing);
    assert_eq!(missing_envelope["ok"], false);
    assert_eq!(missing_envelope["data"], Value::Null);
    assert_eq!(missing_envelope["error"]["kind"], "invalid_usage");
    assert_eq!(
        missing_envelope["error"]["message"].as_str().unwrap(),
        message.trim_end()
    );

    let unknown_base = run(
        repo,
        &["candidate", "open", "--base", "does-not-exist", "--json"],
    );
    assert_eq!(unknown_base.status.code(), Some(5));
    let message = "revision `does-not-exist` does not resolve to a commit";
    assert_eq!(stderr(&unknown_base), format!("{message}\n"));
    let unknown_envelope = envelope(&unknown_base);
    assert_eq!(unknown_envelope["ok"], false);
    assert_eq!(unknown_envelope["data"], Value::Null);
    assert_eq!(unknown_envelope["warnings"], serde_json::json!([]));
    assert_eq!(unknown_envelope["error"]["kind"], "runtime_failure");
    assert_eq!(unknown_envelope["error"]["message"], message);

    let unknown_candidate = run(
        repo,
        &[
            "candidate",
            "status",
            "--candidate",
            "not-a-candidate",
            "--json",
        ],
    );
    assert_eq!(unknown_candidate.status.code(), Some(5));
    let message = "no candidate `not-a-candidate` in this repository";
    assert_eq!(stderr(&unknown_candidate), format!("{message}\n"));
    let absent_envelope = envelope(&unknown_candidate);
    assert_eq!(absent_envelope["error"]["kind"], "runtime_failure");
    assert_eq!(absent_envelope["error"]["message"], message);
}

#[test]
fn a_detached_head_requires_an_explicit_branch() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    git(repo, &["switch", "-q", "--detach", "HEAD"]);

    let output = run(
        repo,
        &["candidate", "open", "--base", "refs/heads/main", "--json"],
    );
    assert_eq!(output.status.code(), Some(2));
    let message = "HEAD is detached; pass a branch to bind a candidate";
    assert_eq!(stderr(&output), format!("{message}\n"));
    let detached = envelope(&output);
    assert_eq!(detached["ok"], false);
    assert_eq!(detached["error"]["kind"], "invalid_usage");
    assert_eq!(detached["error"]["message"], message);

    let bound = run(
        repo,
        &[
            "candidate",
            "open",
            "--base",
            "refs/heads/main",
            "--branch",
            "feature",
            "--json",
        ],
    );
    assert_eq!(bound.status.code(), Some(0));
    assert_eq!(
        envelope(&bound)["data"]["candidate"]["branch_ref"],
        "refs/heads/feature"
    );
}

#[test]
fn concurrent_first_opens_of_a_fresh_repository_all_succeed() {
    // The race only exists while a repository has no store yet, so every round
    // starts from a fresh clone and races four first opens against each other.
    for round in 0..12 {
        let fixture = tempfile::tempdir().unwrap();
        let repo = fixture.path();
        git(repo, &["init", "-q", "-b", "main"]);
        write(repo, "lib.ts", "export function value() { return 1; }\n");
        let _ = commit(repo, "base");
        assert!(!common_dir(repo).join("reviewgraph").exists());

        let children: Vec<_> = (0..5)
            .map(|_| {
                Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
                    .current_dir(repo)
                    .args(["candidate", "status", "--json"])
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .expect("spawn reviewgraph")
            })
            .collect();
        for child in children {
            let output = child.wait_with_output().expect("wait for reviewgraph");
            assert_eq!(
                output.status.code(),
                Some(0),
                "round {round} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(envelope(&output)["ok"], true);
        }
    }
}

#[test]
fn an_existing_store_directory_becomes_owner_only() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let _ = commit(repo, "base");

    let directory = common_dir(repo).join("reviewgraph");
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(
        &directory,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();

    let output = run(repo, &["candidate", "status", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    let mode = std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
}

#[test]
fn a_rejected_first_open_creates_no_store() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let store = common_dir(repo).join("reviewgraph");
    assert!(!store.exists());

    let output = run(repo, &["candidate", "open", "--base", "missing", "--json"]);
    assert_eq!(output.status.code(), Some(5));
    assert_eq!(
        stderr(&output),
        "revision `missing` does not resolve to a commit\n"
    );
    assert!(!store.exists());
}
