//! FR-24's edge set over the persisted structural graph: the traversal bounds.

use std::path::Path;
use std::process::Command;

use reviewgraph_core::native::edges::{self, Call, Definition, Direction, Rows};
use reviewgraph_core::native::surface::{
    self, Inventory, Lane, LaneView, NodeKind, Provenance, Unit,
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

/// One inventory holding a single entry unit, with no check and no lane beyond its own.
fn inventory(commit: &str, path: &str, symbol: &str) -> Inventory {
    let unit = Unit {
        lane: Lane::EntryPoints,
        kind: NodeKind::HandlerExport,
        family: None,
        subsystem: ".".to_owned(),
        path: path.to_owned(),
        line_start: Some(1),
        line_end: Some(1),
        shape: "a line carrying `export ` beside `function f0(`".to_owned(),
        symbol: Some(symbol.to_owned()),
        rule: None,
        check: None,
        checks: Vec::new(),
        path_kinds: vec!["source"],
        provenance: Provenance::RepositoryMapping,
        evidence: "entry-unit".to_owned(),
    };
    Inventory {
        reference: "HEAD".to_owned(),
        commit: commit.to_owned(),
        scope: None,
        provenance: Provenance::RepositoryMapping,
        provenance_reason: "a test inventory".to_owned(),
        lanes: vec![LaneView {
            lane: Lane::EntryPoints,
            units: vec![unit],
            reason: None,
        }],
        unknowns: Vec::new(),
        limits: surface::LIMITS,
    }
}

/// Defect 4: the node cap holds exactly, and the truncation says which bound bit.
///
/// One definition calls `LEAVES` others in its own file, so the walk meets them all at distance
/// 1 — before the depth bound and inside it — and the node cap is what it runs into.
#[test]
fn the_node_bound_holds_exactly() {
    const LEAVES: usize = 2_500;
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("chain.ts"), "export function f0() {}\n").expect("write the file");
    let commit = commit(repo, "the fan-out");

    let mut definitions = Vec::with_capacity(LEAVES + 1);
    let mut calls = Vec::with_capacity(LEAVES);
    for index in 0..=LEAVES {
        definitions.push(Definition {
            path: "chain.ts".to_owned(),
            name: format!("f{index}"),
            kind: "function".to_owned(),
            line: 1,
            span_start: 0,
            span_end: 4,
        });
        if index > 0 {
            calls.push(Call {
                caller_path: "chain.ts".to_owned(),
                caller_name: "f0".to_owned(),
                caller_line: 1,
                callee_path: "chain.ts".to_owned(),
                callee_name: format!("f{index}"),
                confidence: "exact".to_owned(),
            });
        }
    }
    let rows = Rows {
        commit: commit.clone(),
        definitions,
        calls,
        unresolved: Vec::new(),
        truncated: Vec::new(),
    };
    let graph = edges::project(
        repo,
        &inventory(&commit, "chain.ts", "chain.ts#f0"),
        Some(rows),
        24,
    )
    .expect("project the edges");
    let forward = graph
        .traces
        .iter()
        .find(|trace| trace.direction == Direction::Forward)
        .expect("the entry unit is traced forward");

    assert_eq!(
        forward.steps.len(),
        edges::MAX_TRACE_NODES,
        "the cap holds exactly, never above it"
    );
    assert!(forward.partial, "the walk stopped at the cap: {forward:?}");
    assert!(
        forward
            .stopped_at
            .as_deref()
            .is_some_and(|stopped| stopped.contains("node bound")),
        "the truncation names the bound that bit: {:?}",
        forward.stopped_at
    );
    assert!(
        forward.dropped > 0,
        "the edges left unexpanded are counted: {forward:?}"
    );
    assert!(
        graph.unknowns.iter().any(|unknown| {
            unknown.kind == edges::TRACE_BOUND && unknown.node.as_deref() == Some("chain.ts#f0")
        }),
        "the truncation is an explicit unknown: {:?}",
        graph.unknowns
    );
}
