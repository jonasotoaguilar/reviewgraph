//! A persisted revision graph answers exactly what the in-memory graph answers.
//!
//! Every fixture is a real Git repository in a temporary directory. The stored
//! answers are compared against [`StructuralGraph::direct_callers`] on the graph
//! the same commit was indexed into, so a divergence is a test failure rather
//! than an argued claim.

use std::fs;
use std::path::Path;
use std::process::Command;

use reviewgraph_core::{
    Caller, CommittedSources, Error as CoreError, StructuralGraph, read_committed_sources,
};
use reviewgraph_storage::{Database, Error, GraphCounts};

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

fn sources(repo: &Path, rev: &str) -> CommittedSources {
    read_committed_sources(repo, rev, &["ts"]).expect("read committed sources")
}

fn graph(repo: &Path, rev: &str) -> StructuralGraph {
    StructuralGraph::from_sources(&sources(repo, rev)).expect("index committed sources")
}

const API: &str = "export function leaf() {}\nexport function target() {}\n";
const CALLER: &str =
    "import { leaf, target } from './api';\nexport function first() { target(); leaf(); }\n";
const LOOSE: &str = "export function loose() { missing(); }\n";

/// A repository with one revision of a small caller graph.
fn fixture() -> (tempfile::TempDir, String) {
    let repo = tempfile::tempdir().expect("create fixture directory");
    git(repo.path(), &["init", "-q", "-b", "main"]);
    write(repo.path(), "src/api.ts", API);
    write(repo.path(), "src/caller.ts", CALLER);
    write(repo.path(), "src/loose.ts", LOOSE);
    let base = commit(repo.path(), "base");
    (repo, base)
}

/// Queries whose answers must be identical whether they come from the store or
/// from a freshly built graph, covering a plain caller, a second caller of the
/// same symbol, a symbol with no callers, and a module-level definition.
const QUERIES: [(&str, &str); 4] = [
    ("src/api.ts", "target"),
    ("src/api.ts", "leaf"),
    ("src/caller.ts", "first"),
    ("src/loose.ts", "loose"),
];

fn counts_of(graph: &StructuralGraph) -> GraphCounts {
    GraphCounts {
        definitions: graph.definitions().len() as u64,
        resolved_calls: graph.resolved_calls().len() as u64,
        unresolved_call_sites: graph.unresolved_calls().len() as u64,
    }
}

/// Assert the store answers every query exactly as the in-memory graph does.
fn assert_matches_memory(
    database: &Database,
    graph: &StructuralGraph,
    commit: &str,
) -> Vec<Vec<Caller>> {
    let answers: Vec<Vec<Caller>> = QUERIES
        .iter()
        .map(|(file, name)| {
            let stored = database
                .direct_callers(commit, file, name)
                .unwrap_or_else(|error| panic!("stored query for `{name}` failed: {error}"));
            let memory = graph.direct_callers(file, name).expect("in-memory query");
            assert_eq!(stored, memory, "stored answer for `{name}` in `{file}`");
            stored
        })
        .collect();
    answers
}

#[test]
fn a_stored_revision_answers_exactly_what_the_in_memory_graph_answers() {
    let (repo, base) = fixture();
    let repo = repo.path();
    let sources = sources(repo, &base);
    let graph = StructuralGraph::from_sources(&sources).expect("index");
    let mut database = Database::open(repo).expect("open store");

    database
        .store_graph(repo, &graph)
        .expect("store the revision graph");

    let answers = assert_matches_memory(&database, &graph, &base);
    assert_eq!(
        answers[0],
        vec![Caller {
            file: "src/caller.ts".into(),
            symbol: "first".into(),
            line: 2,
        }]
    );
    assert_eq!(answers[3], vec![], "a module-level call has no callers");
    assert_eq!(
        database.graph_counts(&base).expect("read counts"),
        Some(counts_of(&graph)),
        "every view row is persisted"
    );

    let connection =
        rusqlite::Connection::open(database.path()).expect("open the database directly");
    let tree: String = connection
        .query_row(
            "SELECT tree_sha FROM graph_revisions WHERE commit_sha = ?1",
            [&base],
            |row| row.get(0),
        )
        .expect("read the stored revision");
    assert_eq!(
        tree,
        git(repo, &["rev-parse", &format!("{base}^{{tree}}")]).trim(),
        "the stored revision is bound to the exact tree of its commit"
    );
}

#[test]
fn a_stored_revision_still_answers_after_the_database_is_reopened() {
    let (repo, base) = fixture();
    let repo = repo.path();
    let sources = sources(repo, &base);
    let graph = StructuralGraph::from_sources(&sources).expect("index");
    let expected = graph
        .direct_callers("src/api.ts", "target")
        .expect("in-memory query");
    let counts = counts_of(&graph);
    {
        let mut database = Database::open(repo).expect("open store");
        database
            .store_graph(repo, &graph)
            .expect("store the revision graph");
    }

    let database = Database::open(repo).expect("reopen store");
    assert_eq!(
        database
            .direct_callers(&base, "src/api.ts", "target")
            .expect("stored query"),
        expected
    );
    assert_eq!(
        database.graph_counts(&base).expect("read counts"),
        Some(counts)
    );
    assert_matches_memory(&database, &graph, &base);
}

#[test]
fn storing_the_same_revision_twice_leaves_the_same_row_counts() {
    let (repo, base) = fixture();
    let repo = repo.path();
    let sources = sources(repo, &base);
    let graph = StructuralGraph::from_sources(&sources).expect("index");
    let mut database = Database::open(repo).expect("open store");

    database
        .store_graph(repo, &graph)
        .expect("store the revision graph");
    let first = database.graph_counts(&base).expect("read counts");
    let first_answers = assert_matches_memory(&database, &graph, &base);

    database
        .store_graph(repo, &graph)
        .expect("store the same revision again");

    assert_eq!(database.graph_counts(&base).expect("read counts"), first);
    assert_eq!(
        assert_matches_memory(&database, &graph, &base),
        first_answers
    );
}

#[test]
fn two_revisions_keep_separate_definitions_and_edges() {
    let (repo, base) = fixture();
    let repo = repo.path();
    write(
        repo,
        "src/caller.ts",
        "import { leaf, target } from './api';\nexport function first() { target(); leaf(); }\nexport function second() { target(); }\n",
    );
    let head = commit(repo, "second caller");
    assert_ne!(head, base);

    let base_sources = sources(repo, &base);
    let base_graph = StructuralGraph::from_sources(&base_sources).expect("index base");
    let head_sources = sources(repo, &head);
    let head_graph = StructuralGraph::from_sources(&head_sources).expect("index head");
    let mut database = Database::open(repo).expect("open store");

    database
        .store_graph(repo, &base_graph)
        .expect("store the base revision");
    let base_answers = assert_matches_memory(&database, &base_graph, &base);

    database
        .store_graph(repo, &head_graph)
        .expect("store the head revision");

    assert_ne!(
        counts_of(&base_graph).definitions,
        counts_of(&head_graph).definitions
    );
    assert_ne!(
        counts_of(&base_graph).resolved_calls,
        counts_of(&head_graph).resolved_calls
    );
    assert_eq!(
        database.graph_counts(&base).expect("base counts"),
        Some(counts_of(&base_graph))
    );
    assert_eq!(
        database.graph_counts(&head).expect("head counts"),
        Some(counts_of(&head_graph))
    );
    assert_eq!(
        assert_matches_memory(&database, &base_graph, &base),
        base_answers,
        "storing a second revision does not change the first revision's answers"
    );
    assert_eq!(
        database
            .direct_callers(&head, "src/api.ts", "target")
            .expect("stored head query"),
        vec![
            Caller {
                file: "src/caller.ts".into(),
                symbol: "first".into(),
                line: 2,
            },
            Caller {
                file: "src/caller.ts".into(),
                symbol: "second".into(),
                line: 3,
            },
        ]
    );
    assert_matches_memory(&database, &head_graph, &head);
}

#[test]
fn a_stored_revision_keeps_answering_after_the_branch_head_moves() {
    let (repo, base) = fixture();
    let repo = repo.path();
    let sources = sources(repo, &base);
    let graph = StructuralGraph::from_sources(&sources).expect("index");
    let mut database = Database::open(repo).expect("open store");
    database
        .store_graph(repo, &graph)
        .expect("store the revision graph");
    let stored = database
        .direct_callers(&base, "src/api.ts", "target")
        .expect("stored query");
    let counts = database.graph_counts(&base).expect("read counts");

    write(repo, "src/api.ts", "export function leaf() {}\n");
    let advanced = commit(repo, "target removed at the head");
    assert_ne!(advanced, base);
    assert_eq!(git(repo, &["rev-parse", "HEAD"]).trim(), advanced);

    assert_eq!(
        database
            .direct_callers(&base, "src/api.ts", "target")
            .expect("stored query after the head moved"),
        stored
    );
    assert_eq!(database.graph_counts(&base).expect("read counts"), counts);
    assert_matches_memory(&database, &graph, &base);
}

#[test]
fn an_absent_symbol_at_the_stored_revision_is_an_error_not_an_empty_list() {
    let (repo, base) = fixture();
    let repo = repo.path();
    let sources = sources(repo, &base);
    let graph = StructuralGraph::from_sources(&sources).expect("index");
    let mut database = Database::open(repo).expect("open store");

    assert_eq!(
        database
            .graph_counts(&base)
            .expect("no revision is stored yet"),
        None
    );
    database
        .store_graph(repo, &graph)
        .expect("store the revision graph");

    let memory = graph
        .direct_callers("src/api.ts", "absent")
        .expect_err("the in-memory query rejects an absent symbol");
    match database.direct_callers(&base, "src/api.ts", "absent") {
        Err(Error::Graph(error)) => {
            assert!(
                matches!(error, CoreError::TargetNotFound { .. }),
                "expected a missing target, got {error:?}"
            );
            assert_eq!(error.to_string(), memory.to_string());
        }
        other => panic!("expected a missing target error, got {other:?}"),
    }

    match database.direct_callers("no-such-commit", "src/api.ts", "target") {
        Err(Error::GraphRevisionNotFound { commit }) => assert_eq!(commit, "no-such-commit"),
        other => panic!("expected an unknown revision error, got {other:?}"),
    }
}

#[test]
fn an_ambiguous_symbol_at_the_stored_revision_is_the_same_error_as_in_memory() {
    let repo = tempfile::tempdir().expect("create fixture directory");
    let repo = repo.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "dup.ts",
        "export function target() {}\nexport class Holder { target() {} }\n",
    );
    let base = commit(repo, "ambiguous target");

    let sources = sources(repo, &base);
    let graph = StructuralGraph::from_sources(&sources).expect("index");
    let memory = graph
        .direct_callers("dup.ts", "target")
        .expect_err("the in-memory query rejects an ambiguous symbol");
    let mut database = Database::open(repo).expect("open store");
    database
        .store_graph(repo, &graph)
        .expect("store the revision graph");

    match database.direct_callers(&base, "dup.ts", "target") {
        Err(Error::Graph(error)) => {
            assert!(
                matches!(error, CoreError::AmbiguousTarget { matches: 2, .. }),
                "expected an ambiguous target, got {error:?}"
            );
            assert_eq!(error.to_string(), memory.to_string());
        }
        other => panic!("expected an ambiguous target error, got {other:?}"),
    }
    assert_eq!(
        database
            .direct_callers(&base, "dup.ts", "Holder")
            .expect("the class itself has no callers"),
        vec![]
    );
}

#[test]
fn a_graph_carries_the_commit_it_was_built_from() {
    let (dir, base) = fixture();
    let repo = dir.path();
    let mut database = Database::open(repo).unwrap();

    let base_sources = read_committed_sources(repo, &base, &["ts"]).unwrap();
    let base_graph = StructuralGraph::from_sources(&base_sources).unwrap();
    assert_eq!(base_graph.source_commit(), base);
    database.store_graph(repo, &base_graph).unwrap();
    let base_counts = database.graph_counts(&base).unwrap().unwrap();

    write(
        repo,
        "src/caller.ts",
        "export function second() { return 0; }\n",
    );
    let head = commit(repo, "candidate");
    let head_sources = read_committed_sources(repo, &head, &["ts"]).unwrap();
    let head_graph = StructuralGraph::from_sources(&head_sources).unwrap();
    assert_eq!(head_graph.source_commit(), head);
    database.store_graph(repo, &head_graph).unwrap();

    // Storing the candidate graph leaves the base revision untouched, and each
    // stored revision answers with its own code.
    assert_eq!(database.graph_counts(&base).unwrap().unwrap(), base_counts);
    assert_eq!(
        database
            .direct_callers(&base, "src/api.ts", "target")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        database
            .direct_callers(&head, "src/api.ts", "target")
            .unwrap()
            .len(),
        0
    );
}
