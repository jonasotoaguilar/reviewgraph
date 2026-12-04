//! End-to-end behaviour of `reviewgraph daemon` against real Git repositories.
//!
//! Every test spawns the built binary and lets real `git` change scratch
//! repositories. What is asserted is only what another process can observe: the
//! daemon lease beside the store, the daemon record the store keeps, the events
//! reconciliation writes and the reports the CLI prints.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use rusqlite::OptionalExtension;
use serde_json::Value;

/// How long a test waits for the daemon to do something observable.
const WAIT: Duration = Duration::from_secs(40);

/// How often a test looks again while it waits.
const POLL: Duration = Duration::from_millis(25);

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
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

fn init(repo: &Path) {
    git(repo, &["init", "-q", "-b", "main"]);
}

fn write(repo: &Path, path: &str, contents: &str) {
    fs::create_dir_all(repo.join(path).parent().expect("file has a parent"))
        .expect("create directory");
    fs::write(repo.join(path), contents).expect("write fixture file");
}

fn commit(repo: &Path, message: &str) -> String {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", message, "--allow-empty"]);
    git(repo, &["rev-parse", "HEAD"]).trim().to_owned()
}

/// Run one reviewgraph command to completion.
fn run(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .current_dir(repo)
        .args(args)
        .output()
        .expect("reviewgraph binary runs")
}

/// Spawn `daemon start` the way a user runs it: in the foreground.
fn start(repo: &Path, interval: u64) -> Child {
    let interval = interval.to_string();
    Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .current_dir(repo)
        .args(["daemon", "start", "--interval", &interval, "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("reviewgraph daemon start runs")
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

fn common_dir(repo: &Path) -> PathBuf {
    let path = git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    fs::canonicalize(path.trim()).expect("canonical common dir")
}

fn database(repo: &Path) -> PathBuf {
    common_dir(repo)
        .join("reviewgraph")
        .join("reviewgraph.sqlite3")
}

fn lease(repo: &Path) -> PathBuf {
    common_dir(repo).join("reviewgraph").join("daemon.lock")
}

/// Poll `probe` until it answers, and fail the test when `what` never happens.
fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(answer) = probe() {
            return answer;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        sleep(POLL);
    }
}

/// Wait for the daemon to exit on its own, and read what it reported.
fn wait_exit(mut child: Child, what: &str) -> Output {
    let deadline = Instant::now() + WAIT;
    loop {
        match child.try_wait().expect("poll the daemon") {
            Some(_) => return child.wait_with_output().expect("read the daemon report"),
            None => {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                sleep(POLL);
            }
        }
    }
}

fn status(repo: &Path) -> Value {
    let output = run(repo, &["daemon", "status", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    envelope(&output)
}

fn stop(repo: &Path) -> Value {
    let output = run(repo, &["daemon", "stop", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    envelope(&output)
}

/// The pid of the daemon status reports as running, once it has named itself.
///
/// A daemon records its process id just after it takes the lease, so a status
/// taken in between reports a daemon that has not named itself yet; waiting for
/// both keeps the probe honest instead of asserting the invariant away.
fn running_pid(repo: &Path) -> Option<u64> {
    let report = status(repo);
    (report["data"]["running"] == Value::Bool(true))
        .then(|| report["data"]["pid"].as_u64())
        .flatten()
}

/// Whether the daemon lease is held right now, and the pid it records.
///
/// The lease is the single-writer guarantee, so a test reads it the way another
/// process would: by trying to take it.
fn lease_state(repo: &Path) -> (bool, Option<u32>) {
    let path = lease(repo);
    let file = match fs::OpenOptions::new().read(true).write(true).open(&path) {
        Ok(file) => file,
        Err(_) => return (false, None),
    };
    let pid = fs::read_to_string(&path)
        .ok()
        .and_then(|text| text.trim().parse().ok());
    match file.try_lock() {
        Ok(()) => {
            file.unlock().expect("release the probe lock");
            (false, pid)
        }
        Err(_) => (true, pid),
    }
}

/// The daemon record the store keeps, as another process reads it.
struct DaemonRow {
    state: String,
    started_at: String,
    stopped_at: Option<String>,
    last_reconciled_at: Option<String>,
    last_failure_at: Option<String>,
    last_failure_reason: Option<String>,
}

fn open_store(database: &Path) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(database).expect("open the store directly");
    connection
        .busy_timeout(Duration::from_secs(10))
        .expect("wait for the store rather than fail");
    connection
}

fn daemon_row_at(database: &Path) -> Option<DaemonRow> {
    if !database.is_file() {
        return None;
    }
    let connection = open_store(database);
    connection
        .query_row(
            "SELECT state, started_at, stopped_at, last_reconciled_at, last_failure_at,
                    last_failure_reason
               FROM daemon",
            [],
            |row| {
                Ok(DaemonRow {
                    state: row.get(0)?,
                    started_at: row.get(1)?,
                    stopped_at: row.get(2)?,
                    last_reconciled_at: row.get(3)?,
                    last_failure_at: row.get(4)?,
                    last_failure_reason: row.get(5)?,
                })
            },
        )
        .optional()
        // Another process creates the store and migrates it in one step, so a
        // reader can briefly see the file without its tables; that is "not yet",
        // not a failure.
        .unwrap_or(None)
}

fn daemon_row(repo: &Path) -> Option<DaemonRow> {
    daemon_row_at(&database(repo))
}

/// Every commit reconciliation stored an event for, ordered.
fn event_references_at(database: &Path) -> Vec<String> {
    if !database.is_file() {
        return Vec::new();
    }
    let connection = open_store(database);
    let Ok(mut statement) =
        connection.prepare("SELECT reference FROM events WHERE kind = 'post-commit'")
    else {
        // The store is created and migrated by whichever process opens it first,
        // so a reader can briefly see the file without its tables. That is "not
        // yet", not a failure.
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([], |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    let mut references = rows.filter_map(Result::ok).collect::<Vec<String>>();
    references.sort();
    references
}

fn event_references(repo: &Path) -> Vec<String> {
    event_references_at(&database(repo))
}

/// A repository with one commit, and the store path resolved before any daemon.
fn repository() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let base = {
        let repo = dir.path();
        init(repo);
        write(repo, "README.md", "base\n");
        commit(repo, "base")
    };
    (dir, base)
}

#[test]
fn status_reports_stopped_before_any_daemon_has_run() {
    let (dir, _base) = repository();
    let repo = dir.path();

    let report = status(repo);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["data"]["running"], false);
    assert!(report["data"]["pid"].is_null(), "{report}");
    assert!(report["data"]["started_at"].is_null(), "{report}");
    assert!(report["data"]["last_reconciled_at"].is_null(), "{report}");
    assert!(report["data"]["last_failure_at"].is_null(), "{report}");
    assert!(report["data"]["last_failure_reason"].is_null(), "{report}");
    assert!(
        daemon_row(repo).is_none(),
        "status invented a daemon record"
    );

    let human = run(repo, &["daemon", "status"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    assert_eq!(
        stdout(&human).lines().skip(1).collect::<Vec<_>>(),
        vec!["stopped"],
        "a repository no daemon ever ran in reports only that it is stopped"
    );
}

#[test]
fn stop_reports_when_nothing_is_running_instead_of_failing() {
    let (dir, _base) = repository();
    let repo = dir.path();

    let report = stop(repo);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["data"]["stopped"], false, "{report}");
    assert!(report["data"]["pid"].is_null(), "{report}");

    let human = run(repo, &["daemon", "stop"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    assert_eq!(stdout(&human), "no daemon running\n");
}

#[test]
fn start_reconciles_at_startup_without_waiting_an_interval() {
    let (dir, base) = repository();
    let repo = dir.path();
    let database = database(repo);
    write(repo, "second.txt", "second\n");
    let second = commit(repo, "second");
    let mut expected = vec![base, second];
    expected.sort();

    // An interval far longer than the test: only the startup pass can explain
    // an event.
    let child = start(repo, 3600);
    wait_for("the startup reconciliation", || {
        (event_references_at(&database) == expected).then_some(())
    });

    let report = status(repo);
    assert_eq!(report["data"]["running"], true, "{report}");
    assert_eq!(report["data"]["pid"].as_u64(), Some(child.id() as u64));
    let row = daemon_row_at(&database).expect("the store records the daemon");
    assert_eq!(row.state, "running");
    assert!(
        row.last_reconciled_at.is_some(),
        "the startup pass was not recorded"
    );
    assert_eq!(
        report["data"]["started_at"].as_str(),
        Some(row.started_at.as_str())
    );

    assert_eq!(stop(repo)["data"]["stopped"], true);
    let output = wait_exit(child, "the daemon to exit after stop");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let report = envelope(&output);
    assert_eq!(
        report["data"]["passes"], 1,
        "a daemon whose interval never elapsed reconciles exactly once: {report}"
    );
    assert_eq!(report["data"]["failures"], 0, "{report}");
}

#[test]
fn a_second_start_is_refused_and_the_first_keeps_running() {
    let (dir, _base) = repository();
    let repo = dir.path();

    let mut child = start(repo, 1);
    let pid = wait_for("the daemon to start", || running_pid(repo));
    // Taking the lease and recording the start are two steps, so the row can
    // appear a moment after the lease does.
    let before = wait_for("the store to record the daemon", || daemon_row(repo));
    let (held, lease_pid) = lease_state(repo);
    assert!(held, "the running daemon holds the lease");
    assert_eq!(lease_pid, Some(pid as u32));

    let second = run(repo, &["daemon", "start", "--interval", "1", "--json"]);
    assert_eq!(
        second.status.code(),
        Some(2),
        "a second start is invalid usage, not a second writer: {}",
        stderr(&second)
    );
    let failure = envelope(&second);
    assert_eq!(failure["ok"], false, "{failure}");
    assert_eq!(failure["error"]["kind"], "invalid_usage", "{failure}");
    let message = failure["error"]["message"]
        .as_str()
        .expect("the failure carries its message");
    assert!(
        message.contains("already running"),
        "the refusal is clear: {message}"
    );
    assert!(
        stderr(&second).contains("already running"),
        "the refusal reaches stderr: {}",
        stderr(&second)
    );
    assert!(
        failure["error"]["message"]
            .as_str()
            .is_some_and(|it| it.contains(&pid.to_string())),
        "the refusal names the daemon that is running: {failure}"
    );

    assert_eq!(
        running_pid(repo),
        Some(pid),
        "the first daemon is still the one running"
    );
    assert!(
        child.try_wait().expect("poll the daemon").is_none(),
        "the refused start did not end the first daemon"
    );
    let after = daemon_row(repo).expect("the store still records the daemon");
    assert_eq!(
        after.started_at, before.started_at,
        "the first daemon kept its start"
    );

    let human = run(repo, &["daemon", "stop"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    assert_eq!(stdout(&human), format!("stopped pid {pid}\n"));
    let output = wait_exit(child, "the daemon to exit after stop");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
}

#[test]
fn stop_ends_the_daemon_within_a_bounded_wait_and_status_reports_stopped() {
    let (dir, _base) = repository();
    let repo = dir.path();
    let database = database(repo);

    let child = start(repo, 1);
    let pid = wait_for("the daemon to start", || running_pid(repo));
    let reconciled = wait_for("a reconciliation", || {
        daemon_row_at(&database).and_then(|row| row.last_reconciled_at)
    });

    let report = stop(repo);
    assert_eq!(report["data"]["stopped"], true, "{report}");
    assert_eq!(report["data"]["pid"].as_u64(), Some(pid));

    let output = wait_exit(child, "the daemon to exit after stop");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let report = envelope(&output);
    assert_eq!(report["data"]["pid"].as_u64(), Some(pid), "{report}");
    assert_eq!(report["data"]["failures"], 0, "{report}");

    let report = status(repo);
    assert_eq!(report["data"]["running"], false, "{report}");
    assert!(report["data"]["pid"].is_null(), "{report}");
    assert!(report["data"]["started_at"].is_null(), "{report}");
    assert_eq!(
        report["data"]["last_reconciled_at"].as_str(),
        Some(reconciled.as_str()),
        "the last reconciliation is kept after the daemon is gone"
    );

    let row = daemon_row_at(&database).expect("the record outlives the daemon");
    assert_eq!(row.state, "stopped");
    assert!(row.stopped_at.is_some(), "the stop is recorded");
    assert!(
        !lease_state(repo).0,
        "the daemon released the lease when it exited"
    );

    let human = run(repo, &["daemon", "status"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let lines = stdout(&human);
    let lines: Vec<&str> = lines.lines().collect();
    assert!(lines[0].starts_with("repository "), "{lines:?}");
    assert_eq!(lines[1], "stopped", "{lines:?}");
    assert!(
        lines[2].starts_with("last reconciled "),
        "the human report names the last reconciliation: {lines:?}"
    );
}

#[test]
fn the_last_reconciliation_survives_killing_the_process_and_starting_again() {
    let (dir, _base) = repository();
    let repo = dir.path();
    let database = database(repo);

    let mut child = start(repo, 1);
    wait_for("the first reconciliation", || {
        daemon_row_at(&database).and_then(|row| row.last_reconciled_at)
    });
    let before = daemon_row_at(&database).expect("the store records the daemon");

    child.kill().expect("kill the daemon");
    child.wait().expect("reap the daemon");

    let after = daemon_row_at(&database).expect("the record outlives the process");
    assert_eq!(
        after.last_reconciled_at, before.last_reconciled_at,
        "the store keeps the last reconciliation the killed daemon recorded"
    );

    let report = status(repo);
    assert_eq!(report["data"]["running"], false, "{report}");
    assert!(report["data"]["pid"].is_null(), "{report}");
    assert_eq!(
        report["data"]["last_reconciled_at"].as_str(),
        before.last_reconciled_at.as_deref(),
        "status answers from the store after the process is gone"
    );

    // The lease the killed process left behind must not block a new daemon.
    let child = start(repo, 3600);
    let pid = wait_for("the restarted daemon to run", || running_pid(repo));
    assert_eq!(
        lease_state(repo),
        (true, Some(pid as u32)),
        "the restarted daemon reclaimed the abandoned lease"
    );
    wait_for("the restarted daemon to record its start", || {
        let row = daemon_row_at(&database)?;
        (row.state == "running").then_some(())
    });

    assert_eq!(stop(repo)["data"]["stopped"], true);
    let output = wait_exit(child, "the restarted daemon to exit after stop");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        !stderr(&output).contains("already running"),
        "the restart was refused instead of reclaiming its lease: {}",
        stderr(&output)
    );
    let report = envelope(&output);
    assert_eq!(report["data"]["passes"], 1, "{report}");
}

#[test]
fn a_reconciliation_that_fails_is_recorded_and_retried() {
    let (dir, base) = repository();
    let repo = dir.path();
    // Resolved before the repository is made unreadable: a broken repository
    // also breaks `git rev-parse`, so the store path has to be known already.
    let database = database(repo);

    let mut child = start(repo, 1);
    wait_for("the first reconciliation", || {
        daemon_row_at(&database).and_then(|row| row.last_reconciled_at)
    });

    let aside = repo.join(".git-away");
    // The store travels with the directory that holds it, so the record is read
    // where the daemon writes it while the repository is unreadable.
    let aside_database = aside.join("reviewgraph").join("reviewgraph.sqlite3");
    fs::rename(repo.join(".git"), &aside).expect("make the repository unreadable");
    let (failed_at, reason) = wait_for("the failed reconciliation to be recorded", || {
        let row = daemon_row_at(&aside_database)?;
        row.last_failure_at
            .clone()
            .map(|at| (at, row.last_failure_reason))
    });
    assert!(
        reason.as_deref().is_some_and(|it| !it.trim().is_empty()),
        "the failure was recorded without its reason: {reason:?}"
    );
    assert!(
        child.try_wait().expect("poll the daemon").is_none(),
        "a failed reconciliation ended the daemon"
    );

    fs::rename(&aside, repo.join(".git")).expect("restore the repository");
    write(repo, "later.txt", "later\n");
    let later = commit(repo, "later");
    wait_for("the retry to record the new commit", || {
        let mut expected = vec![base.clone(), later.clone()];
        expected.sort();
        (event_references_at(&database) == expected).then_some(())
    });

    let row = daemon_row_at(&database).expect("the store records the daemon");
    assert_eq!(
        row.last_failure_at.as_deref(),
        Some(failed_at.as_str()),
        "a later success keeps the failure that preceded it"
    );
    assert!(
        row.last_failure_reason.is_some(),
        "the reason is still stored"
    );

    assert_eq!(stop(repo)["data"]["stopped"], true);
    let output = wait_exit(child, "the daemon to exit after stop");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let report = envelope(&output);
    assert!(
        report["data"]["failures"]
            .as_u64()
            .is_some_and(|it| it >= 1),
        "the daemon reports the failed pass it survived: {report}"
    );
}

#[test]
fn the_daemon_never_fetches_from_a_remote() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    let bare_parent = tempfile::tempdir().expect("create bare parent");
    let bare = bare_parent.path().join("origin.git");
    let bare_init = Command::new("git")
        .args(["init", "--bare", "-q"])
        .arg(&bare)
        .output()
        .expect("git is available");
    assert!(
        bare_init.status.success(),
        "git init --bare failed: {}",
        String::from_utf8_lossy(&bare_init.stderr)
    );

    init(repo);
    git(repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    write(repo, "README.md", "base\n");
    let base = commit(repo, "base");
    git(repo, &["push", "-q", "-u", "origin", "main"]);

    // A commit reaches the remote without ever being fetched here.
    let clone_parent = tempfile::tempdir().expect("create clone parent");
    let clone = clone_parent.path().join("clone");
    let cloned = Command::new("git")
        .args(["clone", "-q", "--branch", "main"])
        .arg(&bare)
        .arg(&clone)
        .output()
        .expect("git is available");
    assert!(
        cloned.status.success(),
        "git clone failed: {}",
        String::from_utf8_lossy(&cloned.stderr)
    );
    write(&clone, "remote-only.txt", "remote only\n");
    let remote_only = commit(&clone, "remote only");
    git(&clone, &["push", "-q", "origin", "main"]);

    let head_before = git(repo, &["rev-parse", "HEAD"]);
    let refs_before = git(repo, &["for-each-ref", "--format=%(refname) %(objectname)"]);

    let child = start(repo, 1);
    wait_for("a reconciliation", || {
        daemon_row(repo).and_then(|row| row.last_reconciled_at)
    });

    assert_eq!(
        event_references(repo),
        vec![base],
        "the daemon recorded a commit only a fetch could have made reachable"
    );
    assert!(
        !event_references(repo).contains(&remote_only),
        "the daemon fetched"
    );
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(
        git(repo, &["for-each-ref", "--format=%(refname) %(objectname)"]),
        refs_before,
        "the daemon changes no ref"
    );

    assert_eq!(stop(repo)["data"]["stopped"], true);
    let output = wait_exit(child, "the daemon to exit after stop");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(envelope(&output)["data"]["failures"], 0);
}

#[test]
fn a_hook_wakes_a_pass_before_the_interval_elapses() {
    let (dir, base) = repository();
    let repo = dir.path();
    let child = start(repo, 3600);
    wait_for("the startup pass", || {
        daemon_row(repo).and_then(|row| row.last_reconciled_at)
    });

    let installed = run(repo, &["hooks", "install", "--json"]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    git(
        repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "-qm",
            "missed",
        ],
    );
    let missed = git(repo, &["rev-parse", "HEAD"]).trim().to_owned();
    let hooked = commit(repo, "hooked");
    let mut expected = vec![base, missed, hooked];
    expected.sort();

    let deadline = Instant::now() + Duration::from_secs(5);
    let observed = loop {
        let observed = event_references(repo);
        if observed == expected || Instant::now() >= deadline {
            break observed;
        }
        sleep(POLL);
    };

    assert_eq!(stop(repo)["data"]["stopped"], true);
    let output = wait_exit(child, "the daemon to exit after stop");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(observed, expected, "a hook did not wake reconciliation");
    assert_eq!(envelope(&output)["data"]["passes"], 2);
}

#[test]
fn a_wake_that_arrives_after_the_ref_snapshot_is_not_swallowed() {
    let (dir, base) = repository();
    let repo = dir.path();
    run(repo, &["sync", "--json"]);

    // The pass reads refs through `git rev-list`. A shim holds that call open
    // after it has already answered, which is the only moment where a wake can
    // arrive behind a pass that has taken its snapshot. Without the shim the
    // interleaving is a race no test can hit on purpose.
    let shim = tempfile::tempdir().expect("create the shim directory");
    let marker = shim.path().join("rev-list-returned");
    let real_git = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("find git");
    let real_git = String::from_utf8(real_git.stdout)
        .unwrap()
        .trim()
        .to_owned();
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in *rev-list*)\n  {real_git} \"$@\" || exit $?\n  : > \"{}\"\n  sleep 1\n  exit 0;;\nesac\nexec {real_git} \"$@\"\n",
        marker.display()
    );
    let git_path = shim.path().join("git");
    fs::write(&git_path, script).expect("write the shim");
    let mut permissions = fs::metadata(&git_path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    fs::set_permissions(&git_path, permissions).expect("make the shim executable");

    let interval = 3600u64.to_string();
    let mut path = std::ffi::OsString::from(shim.path());
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let child = Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .current_dir(repo)
        .env("PATH", &path)
        .args(["daemon", "start", "--interval", &interval, "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("reviewgraph daemon start runs");

    wait_for("the pass to finish reading refs", || {
        marker.is_file().then_some(())
    });
    git(
        repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "-qm",
            "missed behind the pass",
        ],
    );
    let missed = git(repo, &["rev-parse", "HEAD"]).trim().to_owned();
    fs::write(shim.path().join("unused"), b"").ok();
    fs::write(
        common_dir(repo).join("reviewgraph").join("daemon.wake"),
        b"wake\n",
    )
    .expect("wake the daemon");

    let mut expected = vec![base, missed];
    expected.sort();
    let observed = wait_for("the woken pass to record the missed commit", || {
        let observed = event_references(repo);
        (observed.len() >= expected.len()).then_some(observed)
    });

    let stopped = stop(repo);
    assert_eq!(stopped["data"]["stopped"], true);
    let output = wait_exit(child, "the daemon to exit");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(observed, expected, "a wake behind the pass was lost");
    assert_eq!(
        envelope(&output)["data"]["passes"].as_u64(),
        Some(2),
        "a wake that arrived after the ref snapshot earned no pass of its own"
    );
}

#[test]
fn a_losing_start_leaves_the_winner_pid_intact() {
    let (dir, _base) = repository();
    let repo = dir.path();
    let child = start(repo, 60);
    let winner = wait_for("the winner to publish its pid", || {
        fs::read_to_string(lease(repo))
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
    });

    let loser = run(repo, &["daemon", "start", "--interval", "60", "--json"]);
    assert_eq!(loser.status.code(), Some(2), "{}", stdout(&loser));
    assert_eq!(
        fs::read_to_string(lease(repo))
            .expect("read the lease")
            .trim()
            .parse::<u32>()
            .ok(),
        Some(winner),
        "a losing start overwrote the holder's pid"
    );
    assert_eq!(stop(repo)["data"]["stopped"], true);
    assert_eq!(
        wait_exit(child, "the daemon to exit").status.code(),
        Some(0)
    );
}

#[test]
fn a_dead_pid_is_never_reported_as_the_running_daemon() {
    let (dir, _base) = repository();
    let repo = dir.path();
    let child = start(repo, 60);
    wait_for("the lease", || {
        fs::read_to_string(lease(repo))
            .ok()
            .filter(|text| !text.trim().is_empty())
            .map(|_| ())
    });

    // The file now names the holder. Replacing it with a pid no process owns is
    // what a reader would see mid-handover; it must not be reported as running.
    let holder = fs::read(lease(repo)).expect("read the lease");
    fs::write(lease(repo), b"4294967295\n").expect("write a dead pid");
    let status = run(repo, &["daemon", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let status = envelope(&status);
    assert_eq!(status["data"]["running"], true);
    assert_eq!(status["data"]["pid"], serde_json::Value::Null);

    // The daemon is still running; its pid is only needed to stop it.
    fs::write(lease(repo), holder).expect("restore the holder pid");
    assert_eq!(stop(repo)["data"]["stopped"], true);
    assert_eq!(
        wait_exit(child, "the daemon to exit").status.code(),
        Some(0)
    );
}

#[test]
fn an_exited_but_unreaped_daemon_is_not_the_holder() {
    let (dir, _base) = repository();
    let repo = dir.path();
    let child = start(repo, 60);
    let holder = wait_for("the lease", || {
        fs::read_to_string(lease(repo))
            .ok()
            .filter(|text| !text.trim().is_empty())
    });

    // A process that has exited but has not been reaped still has an entry under
    // /proc, so "the pid exists" is not "the daemon is alive". Leaving such a
    // pid in the lease must not become the answer.
    let mut zombie = Command::new("true")
        .spawn()
        .expect("spawn a short-lived process");
    let zombie_pid = zombie.id();
    wait_for("the process to become a zombie", || {
        let stat = fs::read_to_string(format!("/proc/{zombie_pid}/stat")).ok()?;
        stat.rsplit_once(')')
            .map(|(_, rest)| rest.trim_start().starts_with('Z'))
            .filter(|zombie| *zombie)
            .map(|_| ())
    });
    fs::write(lease(repo), format!("{zombie_pid}\n")).expect("write a zombie pid");

    let status = run(repo, &["daemon", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let status = envelope(&status);
    assert_eq!(status["data"]["running"], true);
    assert_eq!(
        status["data"]["pid"],
        serde_json::Value::Null,
        "an exited process was reported as the daemon"
    );

    fs::write(lease(repo), holder).expect("restore the holder pid");
    let stopped = stop(repo);
    assert_eq!(stopped["data"]["stopped"], true);
    let output = wait_exit(child, "the daemon to exit");
    assert_eq!(output.status.code(), Some(0));
    let _ = zombie.wait();
}
