//! End-to-end behaviour of `reviewgraph gc` against real Git repositories.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use reviewgraph_core::{StructuralGraph, read_committed_sources};
use reviewgraph_storage::Database;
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

const API: &str = "export function leaf() {}\nexport function target() {}\n";
const CALLER: &str =
    "import { leaf, target } from './api';\nexport function first() { target(); leaf(); }\n";
const LOOSE: &str = "export function loose() { missing(); }\n";

/// A repository whose `head` carries one more caller than its `base`.
struct Fixture {
    dir: tempfile::TempDir,
    base: String,
    head: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API);
    write(repo, "src/caller.ts", CALLER);
    write(repo, "src/loose.ts", LOOSE);
    let base = commit(repo, "base");
    write(
        repo,
        "src/caller.ts",
        &format!("{CALLER}export function second() {{ target(); }}\n"),
    );
    let head = commit(repo, "second caller");
    git(repo, &["branch", "feature"]);
    Fixture { dir, base, head }
}

fn graph(repo: &Path, rev: &str) -> StructuralGraph {
    let sources = read_committed_sources(repo, rev, &["ts"]).expect("read committed sources");
    StructuralGraph::from_sources(&sources).expect("index committed sources")
}

/// Store the graph of `rev`, whose revision row no candidate references.
fn store_unreferenced(repo: &Path, rev: &str) {
    let graph = graph(repo, rev);
    let mut database = Database::open(repo).expect("open store");
    database
        .store_graph(repo, &graph)
        .expect("store the revision graph");
}

/// One count as the human report names it.
fn counted(value: u64, singular: &str, plural: &str) -> String {
    if value == 1 {
        format!("{value} {singular}")
    } else {
        format!("{value} {plural}")
    }
}

/// The human line reporting the rows a collection removed or would remove.
fn rows_line(
    outcome: &str,
    graph_revisions: u64,
    definitions: u64,
    resolved_calls: u64,
    unresolved_call_sites: u64,
) -> String {
    format!(
        "{outcome} {}, {}, {}, {}",
        counted(graph_revisions, "graph revision", "graph revisions"),
        counted(definitions, "definition", "definitions"),
        counted(resolved_calls, "resolved call", "resolved calls"),
        counted(
            unresolved_call_sites,
            "unresolved call site",
            "unresolved call sites"
        )
    )
}

/// Wait until a zero-day retention sees `written_at` as older than its cutoff.
///
/// The store records whole seconds, so the wait crosses the next second
/// boundary; the bound keeps a stopped clock from hanging the test.
fn wait_out_the_written_second(written_at: SystemTime) {
    while written_at.elapsed().unwrap_or_default() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn collects_old_unreferenced_revisions_and_reports_them_as_a_versioned_envelope() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let written_at = SystemTime::now();
    store_unreferenced(repo, &fixture.head);
    let head_graph = graph(repo, &fixture.head);
    wait_out_the_written_second(written_at);

    let dry = run(
        repo,
        &["gc", "--older-than-days", "0", "--dry-run", "--json"],
    );
    assert_eq!(dry.status.code(), Some(0), "{}", stderr(&dry));
    let dry = envelope(&dry);
    assert_eq!(
        keys(&dry),
        BTreeSet::from([
            "schema_version",
            "ok",
            "data",
            "warnings",
            "error",
            "request_id",
        ])
    );
    assert_eq!(dry["schema_version"], 1);
    assert_eq!(dry["ok"], true);
    assert_eq!(dry["error"], Value::Null);
    assert_eq!(dry["warnings"], serde_json::json!([]));
    let data = &dry["data"];
    assert_eq!(
        keys(data),
        BTreeSet::from([
            "repository",
            "database",
            "older_than_days",
            "dry_run",
            "cutoff",
            "removed",
        ])
    );
    let common_dir = common_dir(repo);
    assert_eq!(data["repository"], common_dir.to_str().unwrap());
    assert_eq!(
        data["database"],
        common_dir
            .join("reviewgraph")
            .join("reviewgraph.sqlite3")
            .to_str()
            .unwrap()
    );
    assert_eq!(data["older_than_days"], 0);
    assert_eq!(data["dry_run"], true);
    assert!(
        !data["cutoff"].as_str().expect("cutoff is text").is_empty(),
        "the envelope names the cutoff it applied"
    );
    let removed = &data["removed"];
    assert_eq!(
        keys(removed),
        BTreeSet::from([
            "graph_revisions",
            "definitions",
            "resolved_calls",
            "unresolved_call_sites",
        ])
    );
    assert_eq!(removed["graph_revisions"], 1);
    assert_eq!(removed["definitions"], head_graph.definitions().len());
    assert_eq!(removed["resolved_calls"], head_graph.resolved_calls().len());
    assert_eq!(
        removed["unresolved_call_sites"],
        head_graph.unresolved_calls().len()
    );

    let reported = removed.clone();
    let dry_again = run(
        repo,
        &["gc", "--older-than-days", "0", "--dry-run", "--json"],
    );
    assert_eq!(dry_again.status.code(), Some(0));
    assert_eq!(
        envelope(&dry_again)["data"]["removed"],
        reported,
        "a repeated dry run reports the same counts and deletes nothing"
    );

    let collected = run(repo, &["gc", "--older-than-days", "0", "--json"]);
    assert_eq!(collected.status.code(), Some(0), "{}", stderr(&collected));
    let collected = envelope(&collected);
    assert_eq!(collected["data"]["dry_run"], false);
    assert_eq!(
        collected["data"]["removed"], reported,
        "the collection removes what the dry run reported"
    );

    let after = run(repo, &["gc", "--older-than-days", "0", "--json"]);
    assert_eq!(after.status.code(), Some(0));
    assert_eq!(
        envelope(&after)["data"]["removed"]["graph_revisions"],
        0,
        "running collection twice is safe"
    );
}

#[test]
fn reports_the_removal_in_human_output_and_names_the_cutoff() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    git(repo, &["branch", "-f", "feature", &fixture.base]);
    let opened = run(
        repo,
        &[
            "candidate",
            "open",
            "--base",
            &fixture.base,
            "--branch",
            "feature",
            "--json",
        ],
    );
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let opened = envelope(&opened);
    let base_graph = graph(repo, &fixture.base);
    store_unreferenced(repo, &fixture.base);
    let head_graph = graph(repo, &fixture.head);
    let written_at = {
        store_unreferenced(repo, &fixture.head);
        SystemTime::now()
    };
    wait_out_the_written_second(written_at);

    let dry = run(repo, &["gc", "--older-than-days", "0", "--dry-run"]);
    assert_eq!(dry.status.code(), Some(0), "{}", stderr(&dry));
    assert_eq!(stderr(&dry), "");
    let dry_lines = stdout(&dry);
    let dry_lines = dry_lines.lines().collect::<Vec<_>>();
    assert_eq!(dry_lines.len(), 3, "{dry_lines:?}");
    assert_eq!(
        dry_lines[0],
        format!("repository {}", common_dir(repo).to_str().unwrap())
    );
    let cutoff = dry_lines[1]
        .strip_prefix("cutoff ")
        .and_then(|line| line.strip_suffix(" (older than 0 days)"))
        .unwrap_or_else(|| panic!("the cutoff line names the cutoff: {dry_lines:?}"));
    assert!(!cutoff.is_empty());
    assert_eq!(
        dry_lines[2],
        rows_line(
            "would remove",
            1,
            head_graph.definitions().len() as u64,
            head_graph.resolved_calls().len() as u64,
            head_graph.unresolved_calls().len() as u64
        )
    );

    let collected = run(repo, &["gc", "--older-than-days", "0"]);
    assert_eq!(collected.status.code(), Some(0), "{}", stderr(&collected));
    assert_eq!(stderr(&collected), "");
    let collected_lines = stdout(&collected);
    let collected_lines = collected_lines.lines().collect::<Vec<_>>();
    assert_eq!(collected_lines.len(), 3, "{collected_lines:?}");
    assert_eq!(
        collected_lines[0],
        format!("repository {}", common_dir(repo).to_str().unwrap())
    );
    assert!(
        collected_lines[1]
            .strip_prefix("cutoff ")
            .and_then(|line| line.strip_suffix(" (older than 0 days)"))
            .is_some_and(|applied| !applied.is_empty()),
        "the cutoff line names the cutoff: {collected_lines:?}"
    );
    assert_eq!(
        collected_lines[2],
        rows_line(
            "removed",
            1,
            head_graph.definitions().len() as u64,
            head_graph.resolved_calls().len() as u64,
            head_graph.unresolved_calls().len() as u64
        )
    );

    let after = run(repo, &["gc"]);
    assert_eq!(after.status.code(), Some(0));
    assert_eq!(
        stdout(&after).lines().last().unwrap(),
        rows_line("removed", 0, 0, 0, 0)
    );

    let database = Database::open(repo).expect("open store");
    assert!(
        database
            .graph_counts(&fixture.head)
            .expect("counts")
            .is_none(),
        "the unreferenced revision is gone"
    );
    assert_eq!(
        database.graph_counts(&fixture.base).expect("counts"),
        Some(reviewgraph_storage::GraphCounts {
            definitions: base_graph.definitions().len() as u64,
            resolved_calls: base_graph.resolved_calls().len() as u64,
            unresolved_call_sites: base_graph.unresolved_calls().len() as u64,
        }),
        "the candidate's base revision is never collected"
    );
    let status = run(repo, &["candidate", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0));
    let status = envelope(&status);
    assert_eq!(status["data"]["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(
        status["data"]["candidates"][0]["id"], opened["data"]["candidate"]["id"],
        "collection deletes no candidate rows"
    );
}

#[test]
fn a_negative_retention_is_invalid_usage_and_touches_no_store() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let store = common_dir(repo).join("reviewgraph");
    assert!(!store.exists());

    let json = run(repo, &["gc", "--older-than-days", "-1", "--json"]);
    assert_eq!(json.status.code(), Some(2), "{}", stderr(&json));
    let message = stderr(&json);
    assert!(
        message.contains("retention"),
        "stderr names the rejected retention: {message}"
    );
    let failure = envelope(&json);
    assert_eq!(failure["ok"], false);
    assert_eq!(failure["data"], Value::Null);
    assert_eq!(failure["error"]["kind"], "invalid_usage");
    assert_eq!(
        failure["error"]["message"].as_str().unwrap(),
        message.trim_end()
    );

    let human = run(repo, &["gc", "--older-than-days", "-1"]);
    assert_eq!(human.status.code(), Some(2));
    assert_eq!(stdout(&human), "");
    assert_eq!(stderr(&human), message);
    assert!(!store.exists(), "a rejected retention creates no store");
}

#[test]
fn a_repository_that_cannot_be_read_is_a_runtime_failure() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let elsewhere = tempfile::tempdir().expect("create a non-repository directory");

    let output = run(
        repo,
        &[
            "gc",
            "--repo",
            elsewhere.path().to_str().expect("utf-8 path"),
            "--json",
        ],
    );

    assert_eq!(output.status.code(), Some(5));
    let failure = envelope(&output);
    assert_eq!(failure["ok"], false);
    assert_eq!(failure["data"], Value::Null);
    assert_eq!(failure["error"]["kind"], "runtime_failure");
    assert!(
        !failure["error"]["message"]
            .as_str()
            .expect("the failure carries a message")
            .is_empty()
    );
    assert_eq!(
        stderr(&output),
        format!("{}\n", failure["error"]["message"].as_str().unwrap())
    );
}

#[test]
fn gc_preserves_stored_candidate_heads_in_both_states() {
    for closed in [false, true] {
        let f = fixture();
        let repo = f.dir.path();
        let opened = run(
            repo,
            &[
                "candidate",
                "open",
                "--branch",
                "feature",
                "--base",
                &f.base,
            ],
        );
        assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
        store_unreferenced(repo, &f.head);
        if closed {
            let close = run(repo, &["candidate", "close", "--branch", "feature"]);
            assert_eq!(close.status.code(), Some(0), "{}", stderr(&close));
        }

        wait_out_the_written_second(SystemTime::now());
        let gc = run(repo, &["gc", "--older-than-days", "0", "--json"]);
        assert_eq!(gc.status.code(), Some(0), "{}", stderr(&gc));
        assert_eq!(envelope(&gc)["data"]["removed"]["graph_revisions"], 0);
        assert!(
            Database::open(repo)
                .unwrap()
                .graph_counts(&f.head)
                .unwrap()
                .is_some(),
            "a candidate head graph was collected (closed: {closed})"
        );
    }
}

#[test]
fn gc_dry_run_neither_creates_nor_upgrades_a_store() {
    let f = fixture();
    let repo = f.dir.path();
    let path = common_dir(repo).join("reviewgraph/reviewgraph.sqlite3");
    let args = ["gc", "--older-than-days", "30", "--dry-run", "--json"];

    let fresh = run(repo, &args);
    assert_eq!(fresh.status.code(), Some(0), "{}", stderr(&fresh));
    assert!(!path.exists(), "dry-run created a store");

    store_unreferenced(repo, &f.head);
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "ALTER TABLE graph_revisions DROP COLUMN created_at; PRAGMA user_version = 3;",
        )
        .unwrap();
    drop(connection);

    let store_files = || {
        let mut entries: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort();
        entries
    };
    let files_before = store_files();
    let before = fs::read(&path).unwrap();
    let preview = run(repo, &args);
    assert_eq!(preview.status.code(), Some(0), "{}", stderr(&preview));
    assert_eq!(envelope(&preview)["data"]["removed"]["graph_revisions"], 0);
    assert!(
        fs::read(&path).unwrap() == before,
        "dry-run rewrote an old store"
    );
    assert_eq!(store_files(), files_before, "dry-run created store files");
}
