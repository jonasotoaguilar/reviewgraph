//! Retention of stored revision graphs against real Git repositories.
//!
//! Every fixture is a real Git repository in a temporary directory. Age is
//! expressed only through the cutoff a call supplies, so no test reads a stored
//! timestamp: a cutoff in the future expires everything written so far and a
//! cutoff in the past expires nothing.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use reviewgraph_core::{StructuralGraph, read_committed_sources};
use reviewgraph_storage::{Database, Error, GraphCounts, OpenCandidate};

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

const API: &str = "export function leaf() {}\nexport function target() {}\n";
const CALLER: &str =
    "import { leaf, target } from './api';\nexport function first() { target(); leaf(); }\n";
const LATER_CALLER: &str = "import { leaf, target } from './api';\nexport function first() { target(); leaf(); }\nexport function second() { target(); }\n";
const LOOSE: &str = "export function loose() { missing(); }\n";

const SECONDS_PER_DAY: u64 = 86_400;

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
    write(repo, "src/caller.ts", LATER_CALLER);
    let head = commit(repo, "second caller");
    git(repo, &["branch", "feature"]);
    git(repo, &["branch", "side"]);
    Fixture { dir, base, head }
}

fn graph(repo: &Path, rev: &str) -> StructuralGraph {
    let sources = read_committed_sources(repo, rev, &["ts"]).expect("read committed sources");
    StructuralGraph::from_sources(&sources).expect("index committed sources")
}

fn counts(graph: &StructuralGraph) -> GraphCounts {
    GraphCounts {
        definitions: graph.definitions().len() as u64,
        resolved_calls: graph.resolved_calls().len() as u64,
        unresolved_call_sites: graph.unresolved_calls().len() as u64,
    }
}

/// A cutoff after every revision these tests write, so all of them are older.
fn expires_everything() -> SystemTime {
    SystemTime::now() + Duration::from_secs(SECONDS_PER_DAY)
}

/// A cutoff before every revision these tests write, so none of them is older.
fn expires_nothing() -> SystemTime {
    SystemTime::now() - Duration::from_secs(SECONDS_PER_DAY)
}

#[test]
fn an_unreferenced_revision_older_than_the_cutoff_is_collected_with_its_rows() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let head_graph = graph(repo, &fixture.head);
    let head_counts = counts(&head_graph);
    let mut database = Database::open(repo).expect("open store");
    database
        .store_graph(repo, &head_graph)
        .expect("store the head graph");

    let retention = database
        .collect_graph_revisions(expires_everything())
        .expect("collect");

    assert_eq!(retention.graph_revisions, 1);
    assert_eq!(retention.definitions, head_counts.definitions);
    assert_eq!(retention.resolved_calls, head_counts.resolved_calls);
    assert_eq!(
        retention.unresolved_call_sites,
        head_counts.unresolved_call_sites
    );
    assert!(
        !retention.cutoff.is_empty(),
        "the report names the cutoff it applied"
    );
    assert_eq!(
        database.graph_counts(&fixture.head).expect("read counts"),
        None,
        "the revision row and every row it owned are gone"
    );
    match database.direct_callers(&fixture.head, "src/api.ts", "target") {
        Err(Error::GraphRevisionNotFound { commit }) => assert_eq!(commit, fixture.head),
        other => panic!("expected the revision to be gone, got {other:?}"),
    }
    assert!(
        database.candidates().expect("list candidates").is_empty(),
        "collecting deletes no candidate rows"
    );
    assert_eq!(
        database.graph_counts(&fixture.base).expect("read counts"),
        None,
        "a revision that was never stored stays absent"
    );
}

#[test]
fn a_referenced_revision_survives_including_behind_a_closed_candidate() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let open = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &fixture.base,
                branch: Some("feature"),
                intent: None,
            },
        )
        .expect("open candidate on the base");
    let base_graph = graph(repo, &fixture.base);
    let base_counts = counts(&base_graph);
    database
        .store_graph(repo, &base_graph)
        .expect("store the base graph");

    let closed = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &fixture.head,
                branch: Some("side"),
                intent: None,
            },
        )
        .expect("open candidate on the head");
    let closed = database
        .close_candidate(&closed.id, Some("shipped"))
        .expect("close the side candidate");
    let head_graph = graph(repo, &fixture.head);
    let head_counts = counts(&head_graph);
    database
        .store_graph(repo, &head_graph)
        .expect("store the head graph");
    let base_answers = database
        .direct_callers(&fixture.base, "src/api.ts", "target")
        .expect("stored query");

    let retention = database
        .collect_graph_revisions(expires_everything())
        .expect("collect");

    assert_eq!(
        retention.graph_revisions, 0,
        "a revision either candidate references is never collected"
    );
    assert_eq!(retention.definitions, 0);
    assert_eq!(retention.resolved_calls, 0);
    assert_eq!(retention.unresolved_call_sites, 0);
    assert_eq!(
        database.graph_counts(&fixture.base).expect("read counts"),
        Some(base_counts)
    );
    assert_eq!(
        database.graph_counts(&fixture.head).expect("read counts"),
        Some(head_counts)
    );
    assert_eq!(
        database
            .direct_callers(&fixture.base, "src/api.ts", "target")
            .expect("stored query"),
        base_answers,
        "the history of an open candidate stays queryable"
    );
    assert_eq!(
        database
            .direct_callers(&fixture.head, "src/api.ts", "target")
            .expect("stored query"),
        vec![
            reviewgraph_core::Caller {
                file: "src/caller.ts".into(),
                symbol: "first".into(),
                line: 2,
            },
            reviewgraph_core::Caller {
                file: "src/caller.ts".into(),
                symbol: "second".into(),
                line: 3,
            },
        ],
        "the history of a closed candidate stays queryable"
    );
    let stored = database.candidates().expect("list candidates");
    assert_eq!(stored.len(), 2);
    assert_eq!(
        stored.iter().find(|candidate| candidate.id == open.id),
        Some(&open),
        "the open candidate row is untouched"
    );
    assert_eq!(
        stored.iter().find(|candidate| candidate.id == closed.id),
        Some(&closed),
        "the closed candidate row is untouched"
    );
}

#[test]
fn an_unreferenced_revision_inside_the_retention_survives() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let head_graph = graph(repo, &fixture.head);
    let head_counts = counts(&head_graph);
    let mut database = Database::open(repo).expect("open store");
    database
        .store_graph(repo, &head_graph)
        .expect("store the head graph");

    let retention = database
        .collect_graph_revisions(expires_nothing())
        .expect("collect");

    assert_eq!(retention.graph_revisions, 0);
    assert_eq!(retention.definitions, 0);
    assert_eq!(retention.resolved_calls, 0);
    assert_eq!(retention.unresolved_call_sites, 0);
    assert_eq!(
        database.graph_counts(&fixture.head).expect("read counts"),
        Some(head_counts)
    );
}

#[test]
fn collecting_twice_removes_the_same_rows_once_and_nothing_the_second_time() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let base_graph = graph(repo, &fixture.base);
    let head_graph = graph(repo, &fixture.head);
    let expected_definitions = counts(&base_graph).definitions + counts(&head_graph).definitions;
    let expected_resolved_calls =
        counts(&base_graph).resolved_calls + counts(&head_graph).resolved_calls;
    let expected_unresolved_call_sites =
        counts(&base_graph).unresolved_call_sites + counts(&head_graph).unresolved_call_sites;
    let mut database = Database::open(repo).expect("open store");
    database
        .store_graph(repo, &base_graph)
        .expect("store the base graph");
    database
        .store_graph(repo, &head_graph)
        .expect("store the head graph");

    let first = database
        .collect_graph_revisions(expires_everything())
        .expect("first collection");
    assert_eq!(first.graph_revisions, 2);
    assert_eq!(first.definitions, expected_definitions);
    assert_eq!(first.resolved_calls, expected_resolved_calls);
    assert_eq!(first.unresolved_call_sites, expected_unresolved_call_sites);

    let second = database
        .collect_graph_revisions(expires_everything())
        .expect("second collection");
    assert_eq!(second.graph_revisions, 0);
    assert_eq!(second.definitions, 0);
    assert_eq!(second.resolved_calls, 0);
    assert_eq!(second.unresolved_call_sites, 0);
    assert_eq!(database.graph_counts(&fixture.base).expect("counts"), None);
    assert_eq!(database.graph_counts(&fixture.head).expect("counts"), None);
}

#[test]
fn the_dry_run_reports_the_same_counts_and_deletes_nothing() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    git(repo, &["branch", "-f", "feature", &fixture.base]);
    let open = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &fixture.base,
                branch: Some("feature"),
                intent: None,
            },
        )
        .expect("open candidate on the base");
    let base_graph = graph(repo, &fixture.base);
    let base_counts = counts(&base_graph);
    database
        .store_graph(repo, &base_graph)
        .expect("store the base graph");
    let head_graph = graph(repo, &fixture.head);
    let head_counts = counts(&head_graph);
    database
        .store_graph(repo, &head_graph)
        .expect("store the head graph");

    let reported = database
        .collectable_graph_revisions(expires_everything())
        .expect("report collectable revisions");

    assert_eq!(reported.graph_revisions, 1);
    assert_eq!(reported.definitions, head_counts.definitions);
    assert_eq!(reported.resolved_calls, head_counts.resolved_calls);
    assert_eq!(
        reported.unresolved_call_sites,
        head_counts.unresolved_call_sites
    );
    assert_eq!(
        database.graph_counts(&fixture.head).expect("read counts"),
        Some(head_counts),
        "reporting removes nothing"
    );
    assert_eq!(
        database.graph_counts(&fixture.base).expect("read counts"),
        Some(base_counts)
    );
    assert_eq!(database.candidates().expect("list candidates"), vec![open]);

    assert_eq!(
        database
            .collectable_graph_revisions(expires_everything())
            .expect("report again"),
        reported,
        "a repeated report is the same report"
    );

    let removed = database
        .collect_graph_revisions(expires_everything())
        .expect("collect");
    assert_eq!(removed, reported, "the collection removes what it reported");
    assert_eq!(database.graph_counts(&fixture.head).expect("counts"), None);
    assert_eq!(
        database.graph_counts(&fixture.base).expect("counts"),
        Some(base_counts),
        "the referenced revision is still stored"
    );
}
