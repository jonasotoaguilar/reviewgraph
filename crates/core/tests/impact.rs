//! Behaviour of the committed-tree reader and the structural impact queries.

use reviewgraph_core::{
    Caller, ChangeImpact, ChangedSymbol, CommittedSources, Error, MovedDefinition, Reach, ReachGap,
    ReachGapReason, ReachableCaller, StructuralGraph, SymbolChange, SymbolKind, UnresolvedCall,
    read_committed_sources,
};
use std::fs;
use std::path::Path;
use std::process::Command;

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

/// Commit a caller chain `leaf <- alpha <- bravo <- carlo <- delta`.
fn caller_chain(repo: &Path) -> String {
    write(repo, "src/api.ts", "export function leaf() {}\n");
    write(
        repo,
        "src/first.ts",
        "import { leaf } from './api';\nexport function alpha() { leaf(); }\n",
    );
    write(
        repo,
        "src/second.ts",
        "import { alpha } from './first';\nexport function bravo() { alpha(); }\n",
    );
    write(
        repo,
        "src/third.ts",
        "import { bravo } from './second';\nexport function carlo() { bravo(); }\n",
    );
    write(
        repo,
        "src/fourth.ts",
        "import { carlo } from './third';\nexport function delta() { carlo(); }\n",
    );
    commit(repo, "caller chain")
}

fn reachable(distance: u32, file: &str, symbol: &str, line: u32) -> ReachableCaller {
    ReachableCaller {
        distance,
        caller: Caller {
            file: file.into(),
            symbol: symbol.into(),
            line,
        },
    }
}

fn reach_gap(
    distance: u32,
    file: &str,
    symbol: &str,
    line: u32,
    reason: ReachGapReason,
) -> ReachGap {
    ReachGap {
        distance,
        caller: Caller {
            file: file.into(),
            symbol: symbol.into(),
            line,
        },
        reason,
    }
}

#[test]
fn reads_exact_committed_blob_text_and_returns_sorted_direct_callers() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(
        repo,
        "src/target.ts",
        "export function target() {}\nexport function wrapper() { target(); }\n",
    );
    write(
        repo,
        "src/caller.ts",
        "import { target } from './target';\nexport function first() { target(); }\n",
    );
    write(repo, "notes.md", "# notes\n");
    write(repo, "src/script.js", "export function first() {}\n");
    let base = commit(repo, "base");

    let sources = sources(repo, &base);
    assert_eq!(sources.commit(), base);
    assert_eq!(
        sources
            .files()
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (
                "src/caller.ts",
                "import { target } from './target';\nexport function first() { target(); }\n"
            ),
            (
                "src/target.ts",
                "export function target() {}\nexport function wrapper() { target(); }\n"
            ),
        ]
    );

    let graph = StructuralGraph::from_sources(&sources).unwrap();
    assert_eq!(
        graph.direct_callers("src/target.ts", "target").unwrap(),
        vec![
            Caller {
                file: "src/caller.ts".into(),
                symbol: "first".into(),
                line: 2,
            },
            Caller {
                file: "src/target.ts".into(),
                symbol: "wrapper".into(),
                line: 2,
            },
        ]
    );
    assert_eq!(
        graph.direct_callers("src/target.ts", "wrapper").unwrap(),
        vec![]
    );
    assert_eq!(graph.unresolved_calls(), vec![]);
}

#[test]
fn staged_worktree_edits_never_change_the_answer() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "api.ts", "export function target() {}\n");
    write(
        repo,
        "caller.ts",
        "import { target } from './api';\nexport function caller() { target(); }\n",
    );
    let rev = commit(repo, "committed caller");

    write(repo, "caller.ts", "export function caller() {}\n");
    git(repo, &["add", "--", "caller.ts"]);
    assert_eq!(
        git(repo, &["diff", "--cached", "--name-only"]).trim(),
        "caller.ts"
    );
    let index = fs::read(repo.join(".git/index")).unwrap();
    let worktree_caller = fs::read(repo.join("caller.ts")).unwrap();

    let sources = sources(repo, &rev);
    assert_eq!(
        sources.files()["caller.ts"],
        "import { target } from './api';\nexport function caller() { target(); }\n"
    );
    let graph = StructuralGraph::from_sources(&sources).unwrap();
    assert_eq!(
        graph.direct_callers("api.ts", "target").unwrap(),
        vec![Caller {
            file: "caller.ts".into(),
            symbol: "caller".into(),
            line: 2,
        }]
    );
    assert_eq!(graph.unresolved_calls(), vec![]);
    assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(repo.join("caller.ts")).unwrap(), worktree_caller);
}

#[test]
fn indexing_candidate_heads_leaves_the_base_graph_unchanged() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "target.ts", "export function target() {}\n");
    write(
        repo,
        "caller.ts",
        "import { target } from './target';\nexport function first() { target(); }\n",
    );
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate-a"]);
    write(
        repo,
        "added.ts",
        "import { target } from './target';\nexport function second() { target(); }\n",
    );
    write(
        repo,
        "ambiguous.ts",
        "export function unknown() { target(); }\n",
    );
    let candidate_a = commit(repo, "add caller and unresolved call");

    git(repo, &["switch", "-qc", "candidate-b", &base]);
    fs::rename(repo.join("target.ts"), repo.join("renamed.ts")).unwrap();
    write(repo, "caller.ts", "export function first() {}\n");
    let candidate_b = commit(repo, "rename target and remove call/import");

    assert_ne!(base, candidate_a);
    assert_ne!(base, candidate_b);
    assert_ne!(candidate_a, candidate_b);

    let base_sources = sources(repo, &base);
    let base_graph = StructuralGraph::from_sources(&base_sources).unwrap();
    assert_eq!(base_sources.commit(), base);
    let expected_base_callers = vec![Caller {
        file: "caller.ts".into(),
        symbol: "first".into(),
        line: 2,
    }];
    assert_eq!(
        base_graph.direct_callers("target.ts", "target").unwrap(),
        expected_base_callers
    );
    assert_eq!(base_graph.unresolved_calls(), vec![]);

    let candidate_a_sources = sources(repo, &candidate_a);
    let candidate_a_graph = StructuralGraph::from_sources(&candidate_a_sources).unwrap();
    assert_eq!(candidate_a_sources.commit(), candidate_a);
    assert_eq!(
        candidate_a_graph
            .direct_callers("target.ts", "target")
            .unwrap(),
        vec![
            Caller {
                file: "added.ts".into(),
                symbol: "second".into(),
                line: 2,
            },
            Caller {
                file: "caller.ts".into(),
                symbol: "first".into(),
                line: 2,
            },
        ]
    );
    assert_eq!(
        candidate_a_graph.unresolved_calls(),
        vec![UnresolvedCall {
            file: "ambiguous.ts".into(),
            name: "target".into(),
            line: 1,
        }]
    );

    let candidate_b_sources = sources(repo, &candidate_b);
    let candidate_b_graph = StructuralGraph::from_sources(&candidate_b_sources).unwrap();
    assert_eq!(candidate_b_sources.commit(), candidate_b);
    assert_eq!(
        candidate_b_graph
            .direct_callers("renamed.ts", "target")
            .unwrap(),
        vec![]
    );
    assert_eq!(candidate_b_graph.unresolved_calls(), vec![]);

    assert_eq!(
        base_graph.direct_callers("target.ts", "target").unwrap(),
        expected_base_callers
    );
    assert_eq!(base_graph.unresolved_calls(), vec![]);
}

#[test]
fn reports_calls_without_a_resolved_definition_as_unresolved() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "lib.ts", "export function target() {}\n");
    write(
        repo,
        "loose.ts",
        "export function loose() {\n  target();\n  missing();\n}\n",
    );
    let base = commit(repo, "unimported calls");

    let graph = graph(repo, &base);
    assert_eq!(graph.direct_callers("lib.ts", "target").unwrap(), vec![]);
    assert_eq!(
        graph.unresolved_calls(),
        vec![
            UnresolvedCall {
                file: "loose.ts".into(),
                name: "missing".into(),
                line: 3,
            },
            UnresolvedCall {
                file: "loose.ts".into(),
                name: "target".into(),
                line: 2,
            },
        ]
    );
}

#[test]
fn rejects_an_ambiguous_target() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(
        repo,
        "dup.ts",
        "export function target() {}\nexport class A { target() {} }\n",
    );
    write(
        repo,
        "caller.ts",
        "import { target } from './dup';\nexport function first() { target(); }\n",
    );
    let base = commit(repo, "ambiguous target");

    let graph = graph(repo, &base);
    match graph.direct_callers("dup.ts", "target") {
        Err(Error::AmbiguousTarget {
            file,
            name,
            matches,
        }) => {
            assert_eq!(file, "dup.ts");
            assert_eq!(name, "target");
            assert_eq!(matches, 2);
        }
        other => panic!("expected an ambiguous target error, got {other:?}"),
    }
    assert_eq!(
        graph
            .direct_callers("dup.ts", "target")
            .unwrap_err()
            .to_string(),
        "2 symbols named `target` in `dup.ts`"
    );
}

#[test]
fn rejects_a_missing_target() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "target.ts", "export function target() {}\n");
    let base = commit(repo, "one symbol");

    let graph = graph(repo, &base);
    match graph.direct_callers("target.ts", "absent") {
        Err(Error::TargetNotFound { file, name }) => {
            assert_eq!(file, "target.ts");
            assert_eq!(name, "absent");
        }
        other => panic!("expected a missing target error, got {other:?}"),
    }
    assert_eq!(
        graph
            .direct_callers("nowhere.ts", "target")
            .unwrap_err()
            .to_string(),
        "no symbol named `target` in `nowhere.ts`"
    );
}

#[test]
fn rejects_revisions_that_do_not_resolve_to_a_commit() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "api.ts", "export function target() {}\n");
    write(
        repo,
        "caller.ts",
        "import { target } from './api';\nexport function caller() { target(); }\n",
    );
    let rev = commit(repo, "committed caller");
    write(repo, "caller.ts", "export function caller() {}\n");
    git(repo, &["add", "--", "caller.ts"]);
    let tree = git(repo, &["write-tree"]).trim().to_owned();
    let index = fs::read(repo.join(".git/index")).unwrap();
    let worktree_caller = fs::read(repo.join("caller.ts")).unwrap();

    assert_eq!(sources(repo, &rev).files().len(), 2);
    match read_committed_sources(repo, &tree, &["ts"]) {
        Err(Error::RevisionNotCommit { rev: rejected }) => assert_eq!(rejected, tree),
        other => panic!("expected a non-commit rejection for a tree id, got {other:?}"),
    }
    assert_eq!(
        read_committed_sources(repo, &tree, &["ts"])
            .unwrap_err()
            .to_string(),
        format!("revision `{tree}` does not resolve to a commit")
    );
    match read_committed_sources(repo, "no-such-revision", &["ts"]) {
        Err(Error::RevisionNotCommit { rev: rejected }) => {
            assert_eq!(rejected, "no-such-revision");
        }
        other => panic!("expected a rejection for a missing revision, got {other:?}"),
    }
    assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(repo.join("caller.ts")).unwrap(), worktree_caller);
}

#[test]
fn reports_every_unresolved_call_site_separately() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(
        repo,
        "loose.ts",
        "export function caller() { target(); absent(); absent(); }\n",
    );
    let base = commit(repo, "repeated undefined calls");

    let graph = graph(repo, &base);
    assert_eq!(
        graph.unresolved_calls(),
        vec![
            UnresolvedCall {
                file: "loose.ts".into(),
                name: "absent".into(),
                line: 1,
            },
            UnresolvedCall {
                file: "loose.ts".into(),
                name: "absent".into(),
                line: 1,
            },
            UnresolvedCall {
                file: "loose.ts".into(),
                name: "target".into(),
                line: 1,
            },
        ]
    );
}

#[test]
fn reports_changed_symbols_and_their_caller_delta_against_the_candidate_head() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(
        repo,
        "src/api.ts",
        "export function stable() { return 0; }\nexport function kept() { return 1; }\nexport function target() { return 1; }\nexport function removed() {}\n",
    );
    write(
        repo,
        "src/target-caller.ts",
        "import { target } from './api';\nexport function targetCaller() { target(); }\n",
    );
    write(
        repo,
        "src/kept-caller.ts",
        "import { kept } from './api';\nexport function keptCaller() { kept(); }\n",
    );
    write(
        repo,
        "src/removed-caller.ts",
        "import { removed } from './api';\nexport function oldCaller() { removed(); }\n",
    );
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    write(
        repo,
        "src/api.ts",
        "export function added() {}\nexport function stable() { return 0; }\nexport function kept() { return 2; }\nexport function target() { return 2; }\n",
    );
    write(
        repo,
        "src/added-caller.ts",
        "import { target, added } from './api';\nexport function newCaller() { target(); added(); kept(); }\n",
    );
    fs::remove_file(repo.join("src/removed-caller.ts")).unwrap();
    let head = commit(repo, "candidate");

    let impact = ChangeImpact::between(&sources(repo, &base), &sources(repo, &head), 3)
        .expect("compare committed candidates");
    assert_eq!(
        impact,
        ChangeImpact {
            changed: vec![
                ChangedSymbol {
                    file: "src/added-caller.ts".into(),
                    name: "newCaller".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Added,
                    reach: Reach {
                        callers: vec![],
                        gaps: vec![],
                    },
                    lost_callers: vec![],
                },
                ChangedSymbol {
                    file: "src/api.ts".into(),
                    name: "added".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Added,
                    reach: Reach {
                        callers: vec![reachable(1, "src/added-caller.ts", "newCaller", 2)],
                        gaps: vec![],
                    },
                    lost_callers: vec![],
                },
                ChangedSymbol {
                    file: "src/api.ts".into(),
                    name: "kept".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Modified,
                    reach: Reach {
                        callers: vec![reachable(1, "src/kept-caller.ts", "keptCaller", 2)],
                        gaps: vec![],
                    },
                    lost_callers: vec![],
                },
                ChangedSymbol {
                    file: "src/api.ts".into(),
                    name: "removed".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Removed,
                    reach: Reach {
                        callers: vec![],
                        gaps: vec![],
                    },
                    lost_callers: vec![Caller {
                        file: "src/removed-caller.ts".into(),
                        symbol: "oldCaller".into(),
                        line: 2,
                    }],
                },
                ChangedSymbol {
                    file: "src/api.ts".into(),
                    name: "target".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Modified,
                    reach: Reach {
                        callers: vec![
                            reachable(1, "src/added-caller.ts", "newCaller", 2),
                            reachable(1, "src/target-caller.ts", "targetCaller", 2),
                        ],
                        gaps: vec![],
                    },
                    lost_callers: vec![],
                },
                ChangedSymbol {
                    file: "src/removed-caller.ts".into(),
                    name: "oldCaller".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Removed,
                    reach: Reach {
                        callers: vec![],
                        gaps: vec![],
                    },
                    lost_callers: vec![],
                },
            ],
            unresolved: vec![UnresolvedCall {
                file: "src/added-caller.ts".into(),
                name: "kept".into(),
                line: 2,
            }],
            // `removed` and `added` both have empty bodies: a trivial body shared
            // by two different names is not evidence that they are one definition.
            moved: vec![],
            orphaned: vec![],
        }
    );
}

#[test]
fn reports_reach_at_each_distance_within_the_bound() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    let base = caller_chain(repo);

    let graph = graph(repo, &base);
    assert_eq!(
        graph.reach("src/api.ts", "leaf", 1).unwrap(),
        Reach {
            callers: vec![reachable(1, "src/first.ts", "alpha", 2)],
            gaps: vec![],
        }
    );
    assert_eq!(
        graph.reach("src/api.ts", "leaf", 3).unwrap(),
        Reach {
            callers: vec![
                reachable(1, "src/first.ts", "alpha", 2),
                reachable(2, "src/second.ts", "bravo", 2),
                reachable(3, "src/third.ts", "carlo", 2),
            ],
            gaps: vec![],
        }
    );
}

#[test]
fn stops_reach_at_the_depth_bound() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    let base = caller_chain(repo);

    let graph = graph(repo, &base);
    assert_eq!(
        graph.reach("src/api.ts", "leaf", 2).unwrap(),
        Reach {
            callers: vec![
                reachable(1, "src/first.ts", "alpha", 2),
                reachable(2, "src/second.ts", "bravo", 2),
            ],
            gaps: vec![],
        }
    );
    assert_eq!(
        graph.reach("src/api.ts", "leaf", 5).unwrap(),
        Reach {
            callers: vec![
                reachable(1, "src/first.ts", "alpha", 2),
                reachable(2, "src/second.ts", "bravo", 2),
                reachable(3, "src/third.ts", "carlo", 2),
                reachable(4, "src/fourth.ts", "delta", 2),
            ],
            gaps: vec![],
        }
    );
}

#[test]
fn terminates_a_cycle_without_duplicating_a_caller() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(
        repo,
        "src/mutual.ts",
        "export function alpha() { alpha(); }\nexport function bravo() { alpha(); carlo(); }\nexport function carlo() { bravo(); }\n",
    );
    let base = commit(repo, "caller cycle");

    let graph = graph(repo, &base);
    assert_eq!(
        graph.reach("src/mutual.ts", "alpha", 10).unwrap(),
        Reach {
            callers: vec![
                reachable(1, "src/mutual.ts", "bravo", 2),
                reachable(2, "src/mutual.ts", "carlo", 3),
            ],
            gaps: vec![],
        }
    );
}

#[test]
fn reports_a_gap_when_an_intermediate_symbol_is_ambiguous() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "src/api.ts", "export function target() {}\n");
    write(
        repo,
        "src/dup.ts",
        "import { target } from './api';\nexport function wrapper() { target(); }\nexport class Holder { wrapper() {} }\n",
    );
    let base = commit(repo, "ambiguous intermediate");

    let graph = graph(repo, &base);
    assert_eq!(
        graph.reach("src/api.ts", "target", 2).unwrap(),
        Reach {
            callers: vec![reachable(1, "src/dup.ts", "wrapper", 2)],
            gaps: vec![reach_gap(
                1,
                "src/dup.ts",
                "wrapper",
                2,
                ReachGapReason::Ambiguous { matches: 2 },
            )],
        }
    );
}

#[test]
fn reports_a_gap_when_an_intermediate_symbol_is_missing() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "src/api.ts", "export function target() {}\n");
    write(
        repo,
        "src/top.ts",
        "import { target } from './api';\ntarget();\n",
    );
    let base = commit(repo, "module-level call");

    let graph = graph(repo, &base);
    assert_eq!(
        graph.reach("src/api.ts", "target", 2).unwrap(),
        Reach {
            callers: vec![reachable(1, "src/top.ts", "top", 1)],
            gaps: vec![reach_gap(
                1,
                "src/top.ts",
                "top",
                1,
                ReachGapReason::Missing,
            )],
        }
    );
}

#[test]
fn rejects_a_reach_depth_below_one() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "src/api.ts", "export function target() {}\n");
    let base = commit(repo, "one symbol");

    let graph = graph(repo, &base);
    match graph.reach("src/api.ts", "target", 0) {
        Err(Error::InvalidDepth { depth }) => assert_eq!(depth, 0),
        other => panic!("expected an invalid depth error, got {other:?}"),
    }
    assert_eq!(
        graph
            .reach("src/api.ts", "target", 0)
            .unwrap_err()
            .to_string(),
        "reach depth must be at least 1, got 0"
    );
    assert_eq!(
        graph.reach("src/api.ts", "target", 1).unwrap(),
        Reach {
            callers: vec![],
            gaps: vec![],
        }
    );
    match graph.reach("src/api.ts", "absent", 3) {
        Err(Error::TargetNotFound { file, name }) => {
            assert_eq!(file, "src/api.ts");
            assert_eq!(name, "absent");
        }
        other => panic!("expected a missing target error, got {other:?}"),
    }
}

#[test]
fn reports_bounded_reach_and_gaps_for_each_changed_symbol() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    caller_chain(repo);
    write(
        repo,
        "src/target-api.ts",
        "export function target() { return 0; }\n",
    );
    write(
        repo,
        "src/dup.ts",
        "import { target } from './target-api';\nexport function wrapper() { target(); }\nexport class Holder { wrapper() {} }\n",
    );
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    write(repo, "src/api.ts", "export function leaf() { return 1; }\n");
    write(
        repo,
        "src/target-api.ts",
        "export function target() { return 2; }\n",
    );
    let head = commit(repo, "candidate");

    let impact = ChangeImpact::between(&sources(repo, &base), &sources(repo, &head), 3)
        .expect("compare committed candidates");
    assert_eq!(
        impact,
        ChangeImpact {
            changed: vec![
                ChangedSymbol {
                    file: "src/api.ts".into(),
                    name: "leaf".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Modified,
                    reach: Reach {
                        callers: vec![
                            reachable(1, "src/first.ts", "alpha", 2),
                            reachable(2, "src/second.ts", "bravo", 2),
                            reachable(3, "src/third.ts", "carlo", 2),
                        ],
                        gaps: vec![],
                    },
                    lost_callers: vec![],
                },
                ChangedSymbol {
                    file: "src/target-api.ts".into(),
                    name: "target".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Modified,
                    reach: Reach {
                        callers: vec![reachable(1, "src/dup.ts", "wrapper", 2)],
                        gaps: vec![reach_gap(
                            1,
                            "src/dup.ts",
                            "wrapper",
                            2,
                            ReachGapReason::Ambiguous { matches: 2 },
                        )],
                    },
                    lost_callers: vec![],
                },
            ],
            unresolved: vec![],
            moved: vec![],
            orphaned: vec![],
        }
    );
}

#[test]
fn resolves_member_calls_on_a_locally_typed_receiver() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(
        repo,
        "store.ts",
        "export class Store {\n  load(): number { return 1; }\n}\n",
    );
    write(
        repo,
        "runner.ts",
        "import { Store } from './store';\nexport function run(): number {\n  const store = new Store();\n  return store.load();\n}\n",
    );
    let base = commit(repo, "typed receiver call");

    let graph = graph(repo, &base);
    assert_eq!(
        graph.direct_callers("store.ts", "load").unwrap(),
        vec![Caller {
            file: "runner.ts".into(),
            symbol: "run".into(),
            line: 2,
        }]
    );
}

#[test]
fn identical_bodies_swapped_between_files_pair_by_name() {
    let body = "{ const total = attempts.length; return total * baseDelay; }";
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(
        repo,
        "src/a.ts",
        &format!("export function alpha() {body}\n"),
    );
    write(
        repo,
        "src/b.ts",
        &format!("export function beta() {body}\n"),
    );
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    // The two definitions swap files with their bodies untouched.
    write(
        repo,
        "src/a.ts",
        &format!("export function beta() {body}\n"),
    );
    write(
        repo,
        "src/b.ts",
        &format!("export function alpha() {body}\n"),
    );
    let head = commit(repo, "swap");

    let impact = ChangeImpact::between(&sources(repo, &base), &sources(repo, &head), 1)
        .expect("compare committed candidates");
    assert_eq!(
        impact.moved,
        vec![
            MovedDefinition {
                from_file: "src/a.ts".into(),
                from_name: "alpha".into(),
                to_file: "src/b.ts".into(),
                to_name: "alpha".into(),
                signature_changed: false,
                identical: true,
            },
            MovedDefinition {
                from_file: "src/b.ts".into(),
                from_name: "beta".into(),
                to_file: "src/a.ts".into(),
                to_name: "beta".into(),
                signature_changed: false,
                identical: true,
            },
        ],
        "the name pairs the bodies, not the file they sit in"
    );
}

#[test]
fn identical_bodies_on_both_sides_stay_unpaired() {
    let body = "{ const total = attempts.length; return total * baseDelay; }";
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(
        repo,
        "src/one.ts",
        &format!("export function first() {body}\n"),
    );
    write(
        repo,
        "src/two.ts",
        &format!("export function second() {body}\n"),
    );
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    // Two definitions go and two arrive with different names, whatever their bodies
    // say: the name is the only evidence, and none of them shares one.
    fs::remove_file(repo.join("src/one.ts")).unwrap();
    fs::remove_file(repo.join("src/two.ts")).unwrap();
    write(
        repo,
        "src/three.ts",
        &format!("export function third() {body}\n"),
    );
    write(
        repo,
        "src/four.ts",
        &format!("export function fourth() {body}\n"),
    );
    let head = commit(repo, "replace both");

    let impact = ChangeImpact::between(&sources(repo, &base), &sources(repo, &head), 1)
        .expect("compare committed candidates");
    assert!(
        impact.moved.is_empty(),
        "different names are never paired, identical bodies or not: {:?}",
        impact.moved
    );
}

#[test]
fn a_pair_reports_whether_the_two_texts_are_byte_identical() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(
        repo,
        "src/old.ts",
        "export function target() { return 1; }\n",
    );
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    fs::remove_file(repo.join("src/old.ts")).unwrap();
    // The name and kind survive; not one byte of the definition does.
    write(
        repo,
        "src/new.ts",
        "export function target() { return 2; }\n",
    );
    let head = commit(repo, "move and rewrite");

    let impact = ChangeImpact::between(&sources(repo, &base), &sources(repo, &head), 1)
        .expect("compare committed candidates");
    assert_eq!(
        impact.moved,
        vec![MovedDefinition {
            from_file: "src/old.ts".into(),
            from_name: "target".into(),
            to_file: "src/new.ts".into(),
            to_name: "target".into(),
            signature_changed: false,
            identical: false,
        }],
        "the pair is reported and the text difference with it"
    );
}
