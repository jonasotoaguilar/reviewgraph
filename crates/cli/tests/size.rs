//! End-to-end behaviour of `reviewgraph size` against real Git repositories.
//!
//! Every expectation is read from a committed diff: the fixtures below commit
//! their changes and then, where the test is about worktree state, dirty the
//! worktree afterwards.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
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
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    fs::write(path, contents).expect("write fixture file");
}

fn write_bytes(repo: &Path, path: &str, contents: &[u8]) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    fs::write(path, contents).expect("write fixture file");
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

/// A base commit and a candidate commit that adds one file of `lines` lines.
struct Fixture {
    dir: tempfile::TempDir,
    base: String,
    head: String,
}

fn added_lines_fixture(lines: usize) -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "base.txt", "base\n");
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    let contents = (1..=lines)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    write(repo, "bulk.txt", &contents);
    let head = commit(repo, "candidate");

    Fixture { dir, base, head }
}

#[test]
fn classifies_each_boundary_from_the_table() {
    for (lines, class, reviewable) in [
        (400usize, "normal", true),
        (401, "large", true),
        (800, "large", true),
        (801, "oversized", false),
    ] {
        let fixture = added_lines_fixture(lines);
        let output = run(
            fixture.dir.path(),
            &["size", "--base", &fixture.base, "--json"],
        );

        assert_eq!(output.status.code(), Some(0), "size of {lines} lines");
        assert_eq!(stderr(&output), "");
        let envelope = envelope(&output);
        assert_eq!(envelope["schema_version"], 1);
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["error"], Value::Null);
        assert_eq!(envelope["warnings"], serde_json::json!([]));

        let data = &envelope["data"];
        assert_eq!(data["base"], fixture.base.as_str());
        assert_eq!(data["head"], fixture.head.as_str());
        assert_eq!(data["max_changed_lines"], 800);
        assert_eq!(data["changed_lines"], lines);
        assert_eq!(data["class"], class);
        assert_eq!(data["automatically_reviewable"], reviewable);
        assert_eq!(
            data["files"],
            serde_json::json!([{
                "path": "bulk.txt",
                "change": "added",
                "added": lines,
                "deleted": 0,
                "binary": false,
            }])
        );
    }
}

#[test]
fn a_configured_maximum_moves_the_oversized_boundary() {
    let fixture = added_lines_fixture(1_200);
    let repo = fixture.dir.path();

    let default = run(repo, &["size", "--base", &fixture.base, "--json"]);
    assert_eq!(default.status.code(), Some(0));
    assert_eq!(stderr(&default), "");
    let default = envelope(&default);
    assert_eq!(default["data"]["changed_lines"], 1_200);
    assert_eq!(default["data"]["class"], "oversized");
    assert_eq!(default["data"]["automatically_reviewable"], false);
    assert_eq!(default["data"]["max_changed_lines"], 800);

    let raised = run(
        repo,
        &[
            "size",
            "--base",
            &fixture.base,
            "--auto-max",
            "1200",
            "--json",
        ],
    );
    assert_eq!(raised.status.code(), Some(0));
    assert_eq!(stderr(&raised), "");
    let raised = envelope(&raised);
    assert_eq!(raised["data"]["changed_lines"], 1_200);
    assert_eq!(raised["data"]["max_changed_lines"], 1_200);
    assert_eq!(raised["data"]["class"], "large");
    assert_eq!(raised["data"]["automatically_reviewable"], true);

    let fixture = added_lines_fixture(1_201);
    let over = run(
        fixture.dir.path(),
        &[
            "size",
            "--base",
            &fixture.base,
            "--auto-max",
            "1200",
            "--json",
        ],
    );
    assert_eq!(over.status.code(), Some(0));
    assert_eq!(stderr(&over), "");
    let over = envelope(&over);
    assert_eq!(over["data"]["changed_lines"], 1_201);
    assert_eq!(over["data"]["max_changed_lines"], 1_200);
    assert_eq!(over["data"]["class"], "oversized");
    assert_eq!(over["data"]["automatically_reviewable"], false);
}

#[test]
fn reports_a_binary_file_without_a_line_count() {
    let fixture = tempfile::tempdir().expect("create fixture directory");
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "src/keep.txt", "one\n");
    write_bytes(repo, "bin.dat", &[0, 1, 2, 3]);
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    write(repo, "src/keep.txt", "one\ntwo\n");
    write_bytes(repo, "bin.dat", &[0, 9, 2, 3, 4]);
    let head = commit(repo, "candidate");

    let output = run(repo, &["size", "--base", &base, "--head", &head, "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stderr(&output), "");
    let data = &envelope(&output)["data"];
    // Only the text line counts; the binary blob is neither zero nor a guess.
    assert_eq!(data["changed_lines"], 1);
    assert_eq!(data["class"], "normal");
    assert_eq!(
        data["files"],
        serde_json::json!([
            {
                "path": "bin.dat",
                "change": "modified",
                "added": Value::Null,
                "deleted": Value::Null,
                "binary": true,
            },
            {
                "path": "src/keep.txt",
                "change": "modified",
                "added": 1,
                "deleted": 0,
                "binary": false,
            },
        ])
    );
}

#[test]
fn a_rename_reports_only_its_content_change() {
    let fixture = tempfile::tempdir().expect("create fixture directory");
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "old.txt", "alpha\nbravo\ncharlie\n");
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    git(repo, &["mv", "old.txt", "new.txt"]);
    write(repo, "new.txt", "alpha\nbravo\ncharlie\ndelta\n");
    let head = commit(repo, "rename and append");

    let output = run(repo, &["size", "--base", &base, "--head", &head, "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stderr(&output), "");
    let data = &envelope(&output)["data"];
    assert_eq!(data["changed_lines"], 1);
    assert_eq!(
        data["files"],
        serde_json::json!([{
            "path": "new.txt",
            "previous_path": "old.txt",
            "change": "renamed",
            "added": 1,
            "deleted": 0,
            "binary": false,
        }])
    );
}

#[test]
fn an_added_and_a_deleted_file_both_count_their_lines() {
    let fixture = tempfile::tempdir().expect("create fixture directory");
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "gone.txt", "removed one\nremoved two\n");
    write(repo, "kept.txt", "unchanged\n");
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    fs::remove_file(repo.join("gone.txt")).expect("delete fixture file");
    write(repo, "new.txt", "added one\nadded two\nadded three\n");
    let head = commit(repo, "delete and add");

    let output = run(repo, &["size", "--base", &base, "--head", &head, "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stderr(&output), "");
    let data = &envelope(&output)["data"];
    assert_eq!(data["changed_lines"], 5);
    assert_eq!(
        data["files"],
        serde_json::json!([
            {
                "path": "gone.txt",
                "change": "deleted",
                "added": 0,
                "deleted": 2,
                "binary": false,
            },
            {
                "path": "new.txt",
                "change": "added",
                "added": 3,
                "deleted": 0,
                "binary": false,
            },
        ])
    );
}

#[test]
fn reads_committed_blobs_and_writes_nothing_to_the_store() {
    let fixture = tempfile::tempdir().expect("create fixture directory");
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "app.txt", "alpha\n");
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    write(repo, "app.txt", "alpha\nbeta\ngamma\n");
    let head = commit(repo, "candidate");

    // Staged, unstaged and untracked state must not participate in the count.
    write(repo, "app.txt", &"staged\n".repeat(40));
    git(repo, &["add", "app.txt"]);
    write(repo, "app.txt", &"worktree\n".repeat(90));
    write(repo, "untracked.txt", &"untracked\n".repeat(120));

    for args in [
        vec!["size", "--base", base.as_str(), "--json"],
        vec![
            "size",
            "--base",
            base.as_str(),
            "--head",
            head.as_str(),
            "--json",
        ],
    ] {
        let output = run(repo, &args);
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(stderr(&output), "");
        let data = &envelope(&output)["data"];
        assert_eq!(data["base"], base.as_str());
        assert_eq!(data["head"], head.as_str());
        assert_eq!(data["changed_lines"], 2);
        assert_eq!(
            data["files"],
            serde_json::json!([{
                "path": "app.txt",
                "change": "modified",
                "added": 2,
                "deleted": 0,
                "binary": false,
            }])
        );
    }

    assert!(
        !repo.join(".git/reviewgraph").exists(),
        "size must not create the store"
    );
}

#[test]
fn prints_a_stable_human_report() {
    let fixture = added_lines_fixture(401);
    let output = run(fixture.dir.path(), &["size", "--base", &fixture.base]);

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stderr(&output), "");
    assert_eq!(
        stdout(&output),
        format!(
            "base {} head {}\n\
             max 800 changed 401 class large automatically reviewable true\n\
             added bulk.txt +401 -0\n",
            fixture.base, fixture.head
        )
    );
}

#[test]
fn rejects_a_maximum_below_the_normal_band_as_invalid_usage() {
    let fixture = added_lines_fixture(1);
    let message = "the size maximum must be at least 400 changed lines, got 399";

    let plain = run(
        fixture.dir.path(),
        &["size", "--base", &fixture.base, "--auto-max", "399"],
    );
    assert_eq!(plain.status.code(), Some(2));
    assert_eq!(stdout(&plain), "");
    assert_eq!(stderr(&plain), format!("{message}\n"));

    let json = run(
        fixture.dir.path(),
        &[
            "size",
            "--base",
            &fixture.base,
            "--auto-max",
            "399",
            "--json",
        ],
    );
    assert_eq!(json.status.code(), Some(2));
    assert_eq!(stderr(&json), format!("{message}\n"));
    let envelope = envelope(&json);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["data"], Value::Null);
    assert_eq!(envelope["error"]["kind"], "invalid_usage");
    assert_eq!(envelope["error"]["message"], message);
}

#[test]
fn the_help_names_every_size_option() {
    let output = Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .args(["size", "--help"])
        .output()
        .expect("reviewgraph binary runs");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stderr(&output), "");
    let help = stdout(&output);
    for option in ["--base", "--head", "--repo", "--auto-max", "--json"] {
        assert!(help.contains(option), "help must name {option}");
    }
    assert!(help.contains("800"), "help must state the default maximum");
}

#[test]
fn json_envelope_keys_are_stable() {
    let fixture = added_lines_fixture(1);
    let output = run(
        fixture.dir.path(),
        &["size", "--base", &fixture.base, "--json"],
    );
    let envelope = envelope(&output);
    assert_eq!(
        envelope
            .as_object()
            .expect("envelope is an object")
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "schema_version",
            "ok",
            "data",
            "warnings",
            "error",
            "request_id",
        ])
    );
}

#[test]
fn untracked_diff_attributes_cannot_reclassify_a_committed_delta() {
    let fixture = added_lines_fixture(801);
    let repo = fixture.dir.path();
    let args = [
        "size",
        "--base",
        fixture.base.as_str(),
        "--head",
        fixture.head.as_str(),
        "--json",
    ];
    let before = run(repo, &args);
    assert_eq!(before.status.code(), Some(0), "{}", stderr(&before));
    let before = envelope(&before);
    assert_eq!(before["data"]["changed_lines"], 801);
    assert_eq!(before["data"]["class"], "oversized");

    write(repo, ".gitattributes", "bulk.txt -diff\n");
    assert_eq!(
        git(repo, &["status", "--short", "--", ".gitattributes"]),
        "?? .gitattributes\n"
    );

    let after = run(repo, &args);
    assert_eq!(after.status.code(), Some(0), "{}", stderr(&after));
    assert_eq!(envelope(&after)["data"], before["data"]);
    assert!(!repo.join(".git/reviewgraph").exists());
}
