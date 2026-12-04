//! Read-only definition and resolved-call views over a committed graph.
//!
//! The views are what a caller persists, so they must be deterministic, carry
//! the exact committed byte span of each definition, and expose the same
//! resolved-call rule the in-memory query applies.

use std::fs;
use std::path::Path;
use std::process::Command;

use reviewgraph_core::{
    Callee, DefinitionView, ResolvedCall, StructuralGraph, is_query_target_kind, is_resolved_tier,
    read_committed_sources,
};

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
const LOOSE: &str = "export function loose() { missing(); }\n";

/// A repository whose only resolved calls are `first -> target` and
/// `first -> leaf`, plus one unresolved call site.
fn fixture() -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("create fixture directory");
    git(repo.path(), &["init", "-q", "-b", "base"]);
    write(repo.path(), "src/api.ts", API);
    write(repo.path(), "src/caller.ts", CALLER);
    write(repo.path(), "src/loose.ts", LOOSE);
    commit(repo.path(), "views");
    repo
}

fn graph_of(repo: &Path) -> StructuralGraph {
    let sources = read_committed_sources(repo, "HEAD", &["ts"]).expect("read committed sources");
    StructuralGraph::from_sources(&sources).expect("index committed sources")
}

fn identities(views: &[DefinitionView]) -> Vec<(String, String, String, u32)> {
    views
        .iter()
        .map(|view| {
            (
                view.file.clone(),
                view.name.clone(),
                view.kind.clone(),
                view.line,
            )
        })
        .collect()
}

#[test]
fn reports_every_definition_in_a_deterministic_order_with_its_committed_span() {
    let repo = fixture();
    let graph = graph_of(repo.path());

    let definitions = graph.definitions();
    assert_eq!(
        identities(&definitions),
        vec![
            (
                "src/api.ts".to_owned(),
                "api".to_owned(),
                "module".to_owned(),
                1
            ),
            (
                "src/api.ts".to_owned(),
                "leaf".to_owned(),
                "function".to_owned(),
                1
            ),
            (
                "src/api.ts".to_owned(),
                "target".to_owned(),
                "function".to_owned(),
                2
            ),
            (
                "src/caller.ts".to_owned(),
                "caller".to_owned(),
                "module".to_owned(),
                1
            ),
            (
                "src/caller.ts".to_owned(),
                "first".to_owned(),
                "function".to_owned(),
                2
            ),
            (
                "src/loose.ts".to_owned(),
                "loose".to_owned(),
                "function".to_owned(),
                1
            ),
            (
                "src/loose.ts".to_owned(),
                "loose".to_owned(),
                "module".to_owned(),
                1
            ),
        ]
    );
    assert!(
        definitions.windows(2).all(|pair| pair[0] <= pair[1]),
        "definitions are sorted: {definitions:?}"
    );
    assert_eq!(graph.definitions(), definitions, "the view is repeatable");

    for view in &definitions {
        let source = match view.file.as_str() {
            "src/api.ts" => API,
            "src/caller.ts" => CALLER,
            "src/loose.ts" => LOOSE,
            other => panic!("unexpected file {other}"),
        };
        let text = source
            .get(view.span_start..view.span_end)
            .unwrap_or_else(|| panic!("span of {view:?} fits its committed source"));
        if view.kind == "module" {
            continue;
        }
        assert!(
            text.starts_with(&format!("export function {}", view.name)),
            "span of {view:?} covers the definition, got {text:?}"
        );
    }
}

#[test]
fn reports_only_resolved_call_edges_with_their_confidence_tier() {
    let repo = fixture();
    let graph = graph_of(repo.path());

    let calls = graph.resolved_calls();
    assert_eq!(
        calls,
        vec![
            ResolvedCall {
                caller_file: "src/caller.ts".to_owned(),
                caller_name: "first".to_owned(),
                caller_line: 2,
                callee_file: "src/api.ts".to_owned(),
                callee_name: "leaf".to_owned(),
                confidence: "exact".to_owned(),
            },
            ResolvedCall {
                caller_file: "src/caller.ts".to_owned(),
                caller_name: "first".to_owned(),
                caller_line: 2,
                callee_file: "src/api.ts".to_owned(),
                callee_name: "target".to_owned(),
                confidence: "exact".to_owned(),
            },
        ]
    );
    assert_eq!(graph.resolved_calls(), calls, "the view is repeatable");
    assert!(
        calls.iter().all(|call| is_resolved_tier(&call.confidence)),
        "every reported call is a resolved one: {calls:?}"
    );
}

#[test]
fn exposes_the_resolved_call_and_query_target_rules_once() {
    assert!(is_resolved_tier("scoped"));
    assert!(is_resolved_tier("exact"));
    assert!(!is_resolved_tier("name_only"));
    assert!(!is_resolved_tier("heuristic"));
    assert!(!is_resolved_tier("unknown"));

    assert!(is_query_target_kind("function"));
    assert!(is_query_target_kind("const"));
    assert!(!is_query_target_kind("module"));
}

#[test]
fn reports_the_resolved_callees_of_a_definition() {
    let repo = fixture();
    let graph = graph_of(repo.path());

    assert_eq!(
        graph
            .direct_callees("src/caller.ts", "first")
            .expect("callees"),
        vec![
            Callee {
                file: "src/api.ts".to_owned(),
                symbol: "leaf".to_owned(),
                line: 1,
            },
            Callee {
                file: "src/api.ts".to_owned(),
                symbol: "target".to_owned(),
                line: 2,
            },
        ],
        "both calls of `first` are dependencies, ordered by file and name"
    );
    assert_eq!(
        graph
            .direct_callees("src/api.ts", "target")
            .expect("callees"),
        vec![],
        "a definition that calls nothing has no dependency"
    );
    // A target the graph cannot identify is an error, never an empty list.
    assert!(graph.direct_callees("src/api.ts", "missing").is_err());
}
