//! End-to-end behaviour of `reviewgraph sync` against real Git repositories.
//!
//! Every test drives the built binary and real `git` in scratch repositories, so
//! what is asserted is the state Git actually reports after a commit, amend,
//! rename, merge or delete.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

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

/// Commit with the installed hook directory bypassed, as a disabled hook would.
fn commit_without_hooks(repo: &Path, hooks: &Path, message: &str) -> String {
    git(repo, &["add", "-A"]);
    let hooks_path = format!("core.hooksPath={}", hooks.display());
    git(
        repo,
        &["-c", &hooks_path, "commit", "-qm", message, "--allow-empty"],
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

fn database(repo: &Path) -> PathBuf {
    common_dir(repo)
        .join("reviewgraph")
        .join("reviewgraph.sqlite3")
}

/// Every stored commit event, in the order the store recorded it.
fn event_rows(repo: &Path) -> Vec<(i64, String, bool)> {
    let path = database(repo);
    if !path.is_file() {
        return Vec::new();
    }
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let mut statement = connection
        .prepare("SELECT id, reference, present FROM events WHERE kind = 'post-commit' ORDER BY id")
        .expect("read the event table");
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query events");
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect events")
}

/// The `(commit, present)` state of every stored event, ordered by commit.
fn event_states(repo: &Path) -> Vec<(String, bool)> {
    let mut rows: Vec<(String, bool)> = event_rows(repo)
        .into_iter()
        .map(|(_, reference, present)| (reference, present))
        .collect();
    rows.sort();
    rows
}

fn install_hooks(repo: &Path) {
    let installed = run(repo, &["hooks", "install", "--json"]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
}

fn sync(repo: &Path) -> Value {
    let output = run(repo, &["sync", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    envelope(&output)
}

/// The three counts a sync reports.
fn counts(report: &Value) -> (u64, u64, u64) {
    (
        report["data"]["recorded"]
            .as_u64()
            .expect("recorded is a count"),
        report["data"]["already_recorded"]
            .as_u64()
            .expect("already_recorded is a count"),
        report["data"]["marked_missing"]
            .as_u64()
            .expect("marked_missing is a count"),
    )
}

/// A repository with a base commit before the hooks and one commit they missed.
struct Missed {
    dir: tempfile::TempDir,
    base: String,
    missed: String,
    #[allow(dead_code)]
    disabled: tempfile::TempDir,
}

fn missed_fixture() -> Missed {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    init(repo);
    write(repo, "README.md", "base\n");
    let base = commit(repo, "base");
    install_hooks(repo);

    let disabled = tempfile::tempdir().expect("create a disabled hook directory");
    write(repo, "missed.txt", "missed\n");
    let missed = commit_without_hooks(repo, disabled.path(), "hooks are disabled");
    Missed {
        dir,
        base,
        missed,
        disabled,
    }
}

#[test]
fn a_commit_made_with_hooks_disabled_is_recorded_by_sync() {
    let fixture = missed_fixture();
    let repo = fixture.dir.path();
    assert!(
        event_rows(repo).is_empty(),
        "the hooks recorded nothing before sync"
    );

    let report = sync(repo);
    assert_eq!(counts(&report), (2, 0, 0));
    let mut expected = vec![(fixture.base, true), (fixture.missed, true)];
    expected.sort();
    assert_eq!(event_states(repo), expected);
}

#[test]
fn running_sync_twice_records_nothing_the_second_time() {
    let fixture = missed_fixture();
    let repo = fixture.dir.path();

    assert_eq!(counts(&sync(repo)), (2, 0, 0));
    let before = event_rows(repo);

    let second = sync(repo);
    assert_eq!(counts(&second), (0, 2, 0));
    assert_eq!(event_rows(repo), before, "the second sync writes no rows");

    let human = run(repo, &["sync"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    assert_eq!(
        stdout(&human).lines().skip(1).collect::<Vec<_>>(),
        vec![
            "recorded 0 events",
            "already recorded 2 events",
            "marked 0 events as no longer present",
        ],
        "the human report names all three counts"
    );
}

#[test]
fn a_multi_commit_merge_records_each_commit_once() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    init(repo);
    write(repo, "README.md", "base\n");
    let base = commit(repo, "base");

    git(repo, &["checkout", "-q", "-b", "feature"]);
    write(repo, "first.txt", "first\n");
    let first = commit(repo, "feature first");
    write(repo, "second.txt", "second\n");
    let second = commit(repo, "feature second");

    git(repo, &["checkout", "-q", "main"]);
    git(
        repo,
        &["merge", "-q", "--no-ff", "-m", "merge feature", "feature"],
    );
    let merge = git(repo, &["rev-parse", "HEAD"]).trim().to_owned();

    let report = sync(repo);
    assert_eq!(counts(&report), (4, 0, 0));
    let mut expected = vec![(base, true), (first, true), (second, true), (merge, true)];
    expected.sort();
    assert_eq!(
        event_states(repo),
        expected,
        "every commit on the merged path is one event, not only the merge tip"
    );

    assert_eq!(counts(&sync(repo)), (0, 4, 0));
}

#[test]
fn an_amend_records_the_new_commit_and_marks_the_replaced_one() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    init(repo);
    install_hooks(repo);

    write(repo, "README.md", "base\n");
    let base = commit(repo, "base");
    write(repo, "work.txt", "old\n");
    let replaced = commit(repo, "old");
    let replaced_id = event_rows(repo)
        .into_iter()
        .find(|(_, reference, _)| reference == &replaced)
        .expect("the hook recorded the replaced commit")
        .0;

    let disabled = tempfile::tempdir().expect("create a disabled hook directory");
    let hooks_path = format!("core.hooksPath={}", disabled.path().display());
    write(repo, "work.txt", "amended\n");
    git(repo, &["add", "-A"]);
    git(
        repo,
        &["-c", &hooks_path, "commit", "--amend", "-qm", "amended"],
    );
    let amended = git(repo, &["rev-parse", "HEAD"]).trim().to_owned();
    assert_ne!(amended, replaced);

    let report = sync(repo);
    assert_eq!(counts(&report), (1, 1, 1));
    let mut expected = vec![(base, true), (replaced.clone(), false), (amended, true)];
    expected.sort();
    assert_eq!(event_states(repo), expected);

    let stored = event_rows(repo);
    let marked = stored
        .iter()
        .find(|(_, reference, _)| reference == &replaced)
        .expect("the replaced commit is marked, not erased");
    assert_eq!(marked.0, replaced_id, "marking keeps the original row");
    assert!(!marked.2);
}

#[test]
fn a_branch_rename_keeps_its_events_and_adds_no_phantom_ones() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    init(repo);
    install_hooks(repo);

    write(repo, "README.md", "base\n");
    commit(repo, "base");
    write(repo, "second.txt", "second\n");
    commit(repo, "second");
    let before = event_rows(repo);
    assert_eq!(before.len(), 2);

    git(repo, &["branch", "-m", "main", "renamed"]);
    let report = sync(repo);
    assert_eq!(counts(&report), (0, 2, 0));
    assert_eq!(event_rows(repo), before, "renaming a ref writes no events");
}

#[test]
fn a_deleted_ref_keeps_its_events_and_marks_them() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    init(repo);
    install_hooks(repo);

    write(repo, "README.md", "base\n");
    let base = commit(repo, "base");
    git(repo, &["checkout", "-q", "-b", "feature"]);
    write(repo, "first.txt", "first\n");
    let first = commit(repo, "feature first");
    write(repo, "second.txt", "second\n");
    let second = commit(repo, "feature second");
    git(repo, &["checkout", "-q", "main"]);

    let before = event_rows(repo);
    assert_eq!(before.len(), 3);
    git(repo, &["branch", "-D", "feature"]);

    let report = sync(repo);
    assert_eq!(counts(&report), (0, 1, 2));
    let mut expected = vec![(base, true), (first, false), (second, false)];
    expected.sort();
    assert_eq!(event_states(repo), expected);

    let stored = event_rows(repo);
    assert_eq!(stored.len(), before.len(), "deleting a ref erases no event");
    for (id, reference, _) in before {
        let row = stored
            .iter()
            .find(|(_, candidate, _)| candidate == &reference)
            .expect("every previously stored event is still there");
        assert_eq!(row.0, id, "the stored row keeps its identity");
    }

    assert_eq!(counts(&sync(repo)), (0, 1, 0));
    assert_eq!(event_states(repo), expected);
}

#[test]
fn sync_never_fetches_from_a_remote_and_never_changes_a_commit() {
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
    install_hooks(repo);
    write(repo, "README.md", "base\n");
    let base = commit(repo, "base");
    git(repo, &["push", "-q", "-u", "origin", "main"]);

    // One more commit reaches the remote without ever being fetched here.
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
    let commit_before = git(repo, &["cat-file", "-p", "HEAD"]);
    let refs_before = git(repo, &["for-each-ref", "--format=%(refname) %(objectname)"]);

    let report = sync(repo);
    assert_eq!(counts(&report), (0, 1, 0));
    assert_eq!(event_states(repo), vec![(base, true)]);
    assert!(
        !event_states(repo)
            .iter()
            .any(|(reference, _)| reference == &remote_only),
        "sync recorded a commit only a fetch could have made reachable"
    );

    assert_eq!(git(repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(git(repo, &["cat-file", "-p", "HEAD"]), commit_before);
    assert_eq!(
        git(repo, &["for-each-ref", "--format=%(refname) %(objectname)"]),
        refs_before,
        "sync changes no ref"
    );
}

#[test]
fn sync_never_records_a_commit_that_only_a_detached_head_reaches() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    init(repo);
    let base = commit(repo, "base");
    assert_eq!(counts(&sync(repo)), (1, 0, 0));

    git(repo, &["switch", "--detach", "-q"]);
    let detached = commit(repo, "detached only");
    assert!(git(repo, &["for-each-ref", "--contains", &detached]).is_empty());

    let preview = sync(repo);
    assert_eq!(counts(&preview), (0, 1, 0));
    let report = preview;
    assert_eq!(report["data"]["detached_head"], true);
    assert!(
        report["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning["kind"] == "detached_head"),
        "{report}"
    );
    assert!(
        event_states(repo).iter().all(|(oid, _)| oid != &detached),
        "a detached-only commit was recorded"
    );
    assert_eq!(event_states(repo), vec![(base, true)]);
}

#[test]
fn sync_reports_a_branch_head_as_not_detached() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    init(repo);
    commit(repo, "base");

    let report = sync(repo);
    assert_eq!(report["data"]["detached_head"], false);
    assert!(report["warnings"].as_array().unwrap().is_empty());
}
