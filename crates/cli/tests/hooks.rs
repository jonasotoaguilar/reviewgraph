//! End-to-end behaviour of `reviewgraph hooks` against real Git repositories.
//!
//! Every test drives the built binary and real `git` in a scratch repository, so
//! what is asserted is what Git actually runs on a commit.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const MARKER_HOOK: &str = "#!/bin/sh\n";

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
            "--allow-empty",
        ],
    );
    git(repo, &["rev-parse", "HEAD"]).trim().to_owned()
}

fn run(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .current_dir(repo)
        .args(args)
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

fn common_dir(repo: &Path) -> PathBuf {
    let path = git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    fs::canonicalize(path.trim()).expect("canonical common dir")
}

fn hooks_dir(repo: &Path) -> PathBuf {
    common_dir(repo).join("hooks")
}

fn store_dir(repo: &Path) -> PathBuf {
    common_dir(repo).join("reviewgraph")
}

fn database(repo: &Path) -> PathBuf {
    store_dir(repo).join("reviewgraph.sqlite3")
}

fn log_file(repo: &Path) -> PathBuf {
    store_dir(repo).join("hooks.log")
}

fn manifest(repo: &Path) -> PathBuf {
    store_dir(repo).join("hooks.record")
}

/// A repository with one commit on `main`.
fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("README.md"), "fixture\n").expect("write fixture file");
    commit(repo, "base");
    dir
}

/// Write an executable hook owned by the fixture, not by reviewgraph.
fn write_foreign_hook(repo: &Path, name: &str, body: &str) {
    let path = hooks_dir(repo).join(name);
    fs::create_dir_all(path.parent().expect("hook has a parent")).expect("create hooks dir");
    fs::write(&path, format!("{MARKER_HOOK}{body}")).expect("write foreign hook");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
        .expect("make the hook executable");
}

/// Every entry of the hook directory, with the bytes and mode it holds.
fn hook_directory(repo: &Path) -> BTreeMap<String, (Vec<u8>, u32)> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(hooks_dir(repo)).expect("read the hook directory") {
        let entry = entry.expect("read one hook directory entry");
        let metadata = entry.metadata().expect("read hook metadata");
        entries.insert(
            entry.file_name().to_string_lossy().into_owned(),
            (
                fs::read(entry.path()).expect("read hook file"),
                metadata.permissions().mode() & 0o777,
            ),
        );
    }
    entries
}

/// The `(kind, reference)` of every stored event, in recording order.
fn event_rows(repo: &Path) -> Vec<(String, String)> {
    let path = database(repo);
    if !path.is_file() {
        return Vec::new();
    }
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let mut statement = connection
        .prepare("SELECT kind, reference FROM events ORDER BY id")
        .expect("read the event table");
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query events");
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect events")
}

fn hook_entry<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["data"]["hooks"]
        .as_array()
        .expect("hooks is an array")
        .iter()
        .find(|hook| hook["hook"] == name)
        .unwrap_or_else(|| panic!("no `{name}` entry in {report}"))
}

fn core_hooks_path(repo: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["config", "--get", "core.hooksPath"])
        .output()
        .expect("git is available");
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[test]
fn installing_chains_an_existing_hook_and_git_runs_both() {
    let dir = fixture();
    let repo = dir.path();
    let marker = repo.join("foreign-ran");
    write_foreign_hook(
        repo,
        "post-commit",
        &format!("echo ran >> '{}'\n", marker.display()),
    );

    let installed = run(repo, &["hooks", "install", "--json"]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    let report = envelope(&installed);
    let hook = hook_entry(&report, "post-commit");
    assert_eq!(hook["state"], "chained");
    assert_eq!(
        hook["chained"],
        hooks_dir(repo)
            .join("post-commit.reviewgraph-chained")
            .to_str()
            .unwrap()
    );
    assert_eq!(report["data"]["layout"], "managed");
    assert_eq!(
        report["data"]["hooks_dir"],
        hooks_dir(repo).to_str().unwrap()
    );

    let committed = commit(repo, "with hooks");
    assert!(
        marker.is_file(),
        "the foreign hook still runs after our install"
    );
    let ran = fs::read_to_string(&marker).expect("read the foreign marker");
    assert_eq!(ran, "ran\n", "the foreign hook ran exactly once");

    assert_eq!(
        event_rows(repo),
        vec![("post-commit".to_owned(), committed)],
        "the dispatcher recorded the commit it ran for"
    );
}

#[test]
fn one_commit_records_one_event_and_repeating_the_hook_does_not_duplicate_it() {
    let dir = fixture();
    let repo = dir.path();
    let installed = run(repo, &["hooks", "install", "--json"]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    assert_eq!(
        hook_entry(&envelope(&installed), "post-commit")["state"],
        "installed"
    );

    let first = commit(repo, "first");
    assert_eq!(
        event_rows(repo),
        vec![("post-commit".to_owned(), first.clone())]
    );

    let replayed = Command::new(hooks_dir(repo).join("post-commit"))
        .current_dir(repo)
        .output()
        .expect("the installed hook runs");
    assert_eq!(replayed.status.code(), Some(0));
    assert_eq!(
        event_rows(repo),
        vec![("post-commit".to_owned(), first.clone())],
        "an identical observation is not recorded twice"
    );

    let recorded = run(
        repo,
        &["hooks", "record", "--kind", "post-commit", "--json"],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    let report = envelope(&recorded);
    assert_eq!(report["data"]["event"]["duplicate"], true);
    assert_eq!(report["data"]["event"]["reference"], first);

    let second = commit(repo, "second");
    assert_eq!(
        event_rows(repo),
        vec![
            ("post-commit".to_owned(), first),
            ("post-commit".to_owned(), second)
        ],
        "a later commit is its own event"
    );
}

#[test]
fn a_failing_store_keeps_the_commit_and_logs_the_error() {
    let dir = fixture();
    let repo = dir.path();
    let installed = run(repo, &["hooks", "install", "--json"]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));

    // A directory where the store's database belongs makes every recording fail.
    fs::create_dir_all(database(repo)).expect("block the database path");

    let committed = commit(repo, "store is broken");
    assert!(!committed.is_empty(), "the commit still succeeded");

    let log = log_file(repo);
    assert!(log.is_file(), "the failure is logged beside the store");
    let logged = fs::read_to_string(&log).expect("read the hook log");
    assert!(
        logged.contains("post-commit"),
        "the log names the hook that failed: {logged:?}"
    );
}

#[test]
fn status_reports_installed_chained_and_conflicting_states_distinctly() {
    let dir = fixture();
    let repo = dir.path();

    let absent = run(repo, &["hooks", "status", "--json"]);
    assert_eq!(absent.status.code(), Some(0), "{}", stderr(&absent));
    assert_eq!(
        hook_entry(&envelope(&absent), "post-commit")["state"],
        "absent"
    );

    write_foreign_hook(repo, "post-commit", "echo foreign\n");
    let foreign = run(repo, &["hooks", "status", "--json"]);
    assert_eq!(foreign.status.code(), Some(0));
    assert_eq!(
        hook_entry(&envelope(&foreign), "post-commit")["state"],
        "foreign"
    );

    assert_eq!(
        run(repo, &["hooks", "install"]).status.code(),
        Some(0),
        "install chains the foreign hook"
    );
    let chained = run(repo, &["hooks", "status", "--json"]);
    assert_eq!(chained.status.code(), Some(0));
    assert_eq!(
        hook_entry(&envelope(&chained), "post-commit")["state"],
        "chained"
    );

    // Losing the preserved hook breaks the chain the record promises.
    fs::remove_file(hooks_dir(repo).join("post-commit.reviewgraph-chained"))
        .expect("remove the preserved hook");
    let conflicting = run(repo, &["hooks", "status", "--json"]);
    assert_eq!(
        conflicting.status.code(),
        Some(0),
        "{}",
        stderr(&conflicting)
    );
    let report = envelope(&conflicting);
    let hook = hook_entry(&report, "post-commit");
    assert_eq!(hook["state"], "conflict");
    assert!(
        hook["detail"]
            .as_str()
            .expect("a conflict explains itself")
            .contains("post-commit.reviewgraph-chained"),
        "the conflict names the missing chained hook: {hook}"
    );

    let human = run(repo, &["hooks", "status"]);
    assert_eq!(human.status.code(), Some(0));
    assert!(
        stdout(&human).contains("post-commit conflict"),
        "the human report names the state: {}",
        stdout(&human)
    );
}

#[test]
fn uninstall_restores_the_hook_directory_exactly() {
    let dir = fixture();
    let repo = dir.path();
    write_foreign_hook(repo, "post-commit", "echo foreign\n");
    let before = hook_directory(repo);

    let installed = run(repo, &["hooks", "install", "--json"]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    assert_ne!(
        hook_directory(repo),
        before,
        "installing owns the post-commit name"
    );

    let uninstalled = run(repo, &["hooks", "uninstall", "--json"]);
    assert_eq!(
        uninstalled.status.code(),
        Some(0),
        "{}",
        stderr(&uninstalled)
    );
    assert_eq!(
        hook_directory(repo),
        before,
        "uninstall restores every byte and every mode"
    );
    assert!(
        !manifest(repo).exists(),
        "the install record is removed with the hooks"
    );

    let restored = envelope(&uninstalled);
    let foreign = hook_entry(&restored, "post-commit");
    assert_eq!(foreign["state"], "foreign");
    assert_eq!(
        foreign["path"],
        hooks_dir(repo).join("post-commit").to_str().unwrap()
    );
}

#[test]
fn a_custom_hook_path_is_reported_as_unsupported_and_left_alone() {
    let dir = fixture();
    let repo = dir.path();
    let custom = tempfile::tempdir().expect("create a custom hook directory");
    git(
        repo,
        &["config", "core.hooksPath", custom.path().to_str().unwrap()],
    );
    let before: Vec<PathBuf> = fs::read_dir(custom.path())
        .expect("read the custom hook directory")
        .map(|entry| entry.expect("entry").path())
        .collect();
    assert!(before.is_empty());

    let installed = run(repo, &["hooks", "install", "--json"]);
    assert_eq!(
        installed.status.code(),
        Some(5),
        "an unsupported layout is a runtime failure: {}",
        stderr(&installed)
    );
    assert!(
        stderr(&installed).contains("core.hooksPath"),
        "the failure names what it will not change: {}",
        stderr(&installed)
    );
    assert_eq!(
        fs::read_dir(custom.path())
            .expect("read the custom hook directory")
            .count(),
        0,
        "the custom hook directory is not modified"
    );
    assert!(
        !hooks_dir(repo).join("post-commit").exists(),
        "the default hook directory is not modified either"
    );

    let status = run(repo, &["hooks", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let report = envelope(&status);
    assert_eq!(report["data"]["layout"], "unsupported");
    assert!(
        report["data"]["layout_detail"]
            .as_str()
            .expect("an unsupported layout explains itself")
            .contains("core.hooksPath")
    );
    assert_eq!(report["data"]["hooks"], serde_json::json!([]));

    let uninstalled = run(repo, &["hooks", "uninstall", "--json"]);
    assert_eq!(uninstalled.status.code(), Some(5));
    assert_eq!(
        fs::read_dir(custom.path())
            .expect("read the custom hook directory")
            .count(),
        0
    );
}

#[test]
fn hooks_never_change_core_hooks_path() {
    let dir = fixture();
    let repo = dir.path();
    assert_eq!(core_hooks_path(repo), None);

    assert_eq!(run(repo, &["hooks", "install"]).status.code(), Some(0));
    assert_eq!(
        core_hooks_path(repo),
        None,
        "installing leaves core.hooksPath unset"
    );

    assert_eq!(run(repo, &["hooks", "status"]).status.code(), Some(0));
    assert_eq!(core_hooks_path(repo), None);

    assert_eq!(run(repo, &["hooks", "uninstall"]).status.code(), Some(0));
    assert_eq!(
        core_hooks_path(repo),
        None,
        "uninstalling leaves core.hooksPath unset"
    );
}

#[test]
fn a_failed_install_leaves_the_hook_directory_untouched() {
    let dir = fixture();
    let repo = dir.path();
    write_foreign_hook(repo, "post-commit", "echo foreign\n");
    let before = hook_directory(repo);
    fs::create_dir_all(store_dir(repo).join("hooks.record.new")).unwrap();

    assert_eq!(run(repo, &["hooks", "install"]).status.code(), Some(5));
    assert_eq!(hook_directory(repo), before);
    assert_eq!(run(repo, &["hooks", "uninstall"]).status.code(), Some(0));
    assert_eq!(hook_directory(repo), before);
}

#[test]
fn a_busy_store_never_puts_its_timeout_on_a_commit() {
    let dir = fixture();
    let repo = dir.path();
    assert_eq!(run(repo, &["hooks", "install"]).status.code(), Some(0));
    commit(repo, "seed the event store");

    let holder = rusqlite::Connection::open(database(repo)).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    commit(repo, "store writer is busy");
    let elapsed = started.elapsed();
    holder.execute_batch("ROLLBACK").unwrap();

    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "a commit waited {elapsed:?} on the store"
    );
}

#[test]
fn a_blocked_store_still_leaves_a_failure_log() {
    fn holds_log(path: &Path) -> bool {
        if path.is_dir() {
            return fs::read_dir(path)
                .unwrap()
                .any(|entry| holds_log(&entry.unwrap().path()));
        }
        fs::read(path).is_ok_and(|bytes| {
            bytes
                .windows(b"post-commit:".len())
                .any(|window| window == b"post-commit:")
        })
    }

    let dir = fixture();
    let repo = dir.path();
    assert_eq!(run(repo, &["hooks", "install"]).status.code(), Some(0));
    fs::rename(store_dir(repo), common_dir(repo).join("offline-store")).unwrap();
    fs::write(store_dir(repo), b"blocked store\n").unwrap();

    commit(repo, "store path is occupied");
    assert_eq!(fs::read(store_dir(repo)).unwrap(), b"blocked store\n");
    assert!(
        holds_log(&common_dir(repo)),
        "no failure log anywhere under the common directory"
    );
}
