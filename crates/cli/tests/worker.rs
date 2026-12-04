//! End-to-end behaviour of `reviewgraph worker roles` against real repositories.
//!
//! The report is the only way to inspect the worker role table without reading
//! code, so it must list every role's tools and prohibitions, stay byte-stable
//! across runs and leave the repository untouched.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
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

fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create fixture directory");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    dir
}

fn tool_set(role: &Value) -> BTreeSet<&str> {
    role["tools"]
        .as_array()
        .expect("a role reports its tools")
        .iter()
        .map(|tool| tool.as_str().expect("a tool name is text"))
        .collect()
}

#[test]
fn the_report_lists_every_role_with_its_tools_and_prohibitions() {
    let repo = repository();
    let output = run(repo.path(), &["worker", "roles", "--json"]);

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let envelope = envelope(&output);
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["error"], Value::Null);
    assert_eq!(envelope["warnings"], serde_json::json!([]));
    assert_eq!(
        envelope["data"]["repository"],
        git(
            repo.path(),
            &["rev-parse", "--path-format=absolute", "--git-common-dir"]
        )
        .trim_end_matches(['\n', '\r'])
    );

    let roles = envelope["data"]["roles"]
        .as_array()
        .expect("the report lists the roles");
    let names = roles
        .iter()
        .map(|role| role["role"].as_str().expect("a role name is text"))
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "rg-router",
            "lens-reviewer",
            "rg-map",
            "rg-hunt",
            "rg-verify"
        ]
    );

    // The router's allowlist is exactly its one tool, compared as sets.
    assert_eq!(tool_set(&roles[0]), BTreeSet::from(["rg_start"]));
    for (index, expected) in [
        BTreeSet::from(["rg_analysis", "rg_related", "rg_submit"]),
        BTreeSet::from(["rg_map_submit", "rg_evidence"]),
        BTreeSet::from(["rg_submit", "rg_evidence"]),
        BTreeSet::from(["rg_verify_submit", "rg_evidence"]),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(tool_set(&roles[index + 1]), expected, "role {index}");
    }

    let prohibitions = serde_json::json!([
        "developer_tools",
        "direct_database_writes",
        "arbitrary_command_execution",
        "unrestricted_delegation",
    ]);
    for (role, name) in roles.iter().zip(names) {
        assert_eq!(role["prohibitions"], prohibitions, "role {name}");
    }
}

#[test]
fn the_report_is_stable_across_runs() {
    let repo = repository();
    let first = envelope(&run(repo.path(), &["worker", "roles", "--json"]));
    let second = envelope(&run(repo.path(), &["worker", "roles", "--json"]));

    assert_eq!(first["data"], second["data"]);
}

#[test]
fn the_human_report_lists_each_roles_tools_and_prohibitions() {
    let repo = repository();
    let output = run(repo.path(), &["worker", "roles"]);

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let human = stdout(&output);
    for line in [
        "role rg-router tools rg_start",
        "role lens-reviewer tools rg_analysis rg_related rg_submit",
        "role rg-map tools rg_map_submit rg_evidence",
        "role rg-hunt tools rg_submit rg_evidence",
        "role rg-verify tools rg_verify_submit rg_evidence",
    ] {
        assert!(human.contains(line), "missing `{line}` in:\n{human}");
    }
    for prohibition in [
        "developer_tools",
        "direct_database_writes",
        "arbitrary_command_execution",
        "unrestricted_delegation",
    ] {
        assert!(human.contains(prohibition), "{prohibition} in:\n{human}");
    }
}

#[test]
fn the_report_names_the_repository_it_is_given() {
    let repo = repository();
    let elsewhere = tempfile::tempdir().expect("create scratch directory");
    let output = Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .current_dir(elsewhere.path())
        .args([
            "worker",
            "roles",
            "--repo",
            repo.path().to_str().expect("the path is UTF-8"),
            "--json",
        ])
        .output()
        .expect("reviewgraph binary runs");

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let expected = std::fs::canonicalize(repo.path().join(".git")).expect("canonical git dir");
    assert_eq!(
        envelope(&output)["data"]["repository"],
        expected.display().to_string()
    );
}

#[test]
fn the_report_writes_no_store() {
    let repo = repository();
    let output = run(repo.path(), &["worker", "roles", "--json"]);

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let common = git(repo.path(), &["rev-parse", "--git-common-dir"]);
    let store = PathBuf::from(common.trim_end()).join("reviewgraph");
    let store = if store.is_absolute() {
        store
    } else {
        repo.path().join(store)
    };
    assert!(!store.exists(), "the report created {}", store.display());
}
