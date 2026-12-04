//! Behaviour of the committed-tree reader and the structural impact queries.

use reviewgraph_core::{
    Caller, ChangeImpact, ChangedSymbol, CommittedSources, Error, StructuralGraph, SymbolChange,
    SymbolKind, UnresolvedCall, read_committed_sources,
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

    let impact = ChangeImpact::between(&sources(repo, &base), &sources(repo, &head))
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
                    callers: vec![],
                    lost_callers: vec![],
                },
                ChangedSymbol {
                    file: "src/api.ts".into(),
                    name: "added".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Added,
                    callers: vec![Caller {
                        file: "src/added-caller.ts".into(),
                        symbol: "newCaller".into(),
                        line: 2,
                    }],
                    lost_callers: vec![],
                },
                ChangedSymbol {
                    file: "src/api.ts".into(),
                    name: "kept".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Modified,
                    callers: vec![Caller {
                        file: "src/kept-caller.ts".into(),
                        symbol: "keptCaller".into(),
                        line: 2,
                    }],
                    lost_callers: vec![],
                },
                ChangedSymbol {
                    file: "src/api.ts".into(),
                    name: "removed".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Removed,
                    callers: vec![],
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
                    callers: vec![
                        Caller {
                            file: "src/added-caller.ts".into(),
                            symbol: "newCaller".into(),
                            line: 2,
                        },
                        Caller {
                            file: "src/target-caller.ts".into(),
                            symbol: "targetCaller".into(),
                            line: 2,
                        },
                    ],
                    lost_callers: vec![],
                },
                ChangedSymbol {
                    file: "src/removed-caller.ts".into(),
                    name: "oldCaller".into(),
                    kind: SymbolKind::Function,
                    change: SymbolChange::Removed,
                    callers: vec![],
                    lost_callers: vec![],
                },
            ],
            unresolved: vec![UnresolvedCall {
                file: "src/added-caller.ts".into(),
                name: "kept".into(),
                line: 2,
            }],
        }
    );
}
