//! End-to-end behaviour of `reviewgraph impact` against real Git repositories.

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

/// A modified target with two direct callers, one of which cannot expand.
///
/// `src/dup.ts` defines `wrapper` twice, so expanding the reach through it stops
/// with an ambiguous gap while the caller row itself stays visible.
struct Fixture {
    dir: tempfile::TempDir,
    base: String,
    head: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(
        repo,
        "src/api.ts",
        "export function target() { return 1; }\n",
    );
    write(
        repo,
        "src/caller.ts",
        "import { target } from './api';\nexport function caller() { target(); }\n",
    );
    write(
        repo,
        "src/dup.ts",
        "import { target } from './api';\nexport function wrapper() { target(); }\nexport class Holder { wrapper() {} }\n",
    );
    let base = commit(repo, "base");

    git(repo, &["switch", "-qc", "candidate"]);
    write(
        repo,
        "src/api.ts",
        "export function added() { return 1; }\nexport function target() { return 2; }\n",
    );
    let head = commit(repo, "candidate");

    Fixture { dir, base, head }
}

#[test]
fn prints_a_report_with_changed_symbols_reach_rows_and_a_gap() {
    let fixture = fixture();
    let output = run(
        fixture.dir.path(),
        &["impact", "--base", &fixture.base, "--head", &fixture.head],
    );

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout(&output),
        format!(
            "base {} head {}\n\
             added src/api.ts added\n\
             modified src/api.ts target\n\
             \x20 reach 1 src/caller.ts caller:2\n\
             \x20 reach 1 src/dup.ts wrapper:2\n\
             \x20 gap 1 src/dup.ts wrapper:2 ambiguous (2)\n",
            fixture.base, fixture.head
        )
    );
    assert_eq!(stderr(&output), "");
}

#[test]
fn prints_the_same_report_as_a_versioned_json_envelope() {
    let fixture = fixture();
    let args = [
        "impact",
        "--base",
        &fixture.base,
        "--head",
        &fixture.head,
        "--json",
    ];
    let output = run(fixture.dir.path(), &args);

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stderr(&output), "");
    let envelope: Value =
        serde_json::from_str(&stdout(&output)).expect("stdout is one JSON object");
    let object = envelope.as_object().expect("envelope is an object");
    assert_eq!(
        object.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "schema_version",
            "ok",
            "data",
            "warnings",
            "error",
            "request_id",
        ])
    );
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["error"], Value::Null);
    assert_eq!(
        envelope["warnings"],
        serde_json::json!([{ "kind": "reach_gap", "reason": "ambiguous", "count": 1 }])
    );

    let data = &envelope["data"];
    assert_eq!(data["base"], fixture.base.as_str());
    assert_eq!(data["head"], fixture.head.as_str());
    let changed = data["changed_symbols"]
        .as_array()
        .expect("changed symbols are an array");
    assert_eq!(changed.len(), 2);
    assert_eq!(changed[0]["change"], "added");
    assert_eq!(changed[0]["file"], "src/api.ts");
    assert_eq!(changed[0]["name"], "added");
    assert_eq!(changed[0]["reach"], serde_json::json!([]));
    assert_eq!(changed[1]["change"], "modified");
    assert_eq!(changed[1]["name"], "target");
    assert_eq!(
        changed[1]["reach"],
        serde_json::json!([
            { "distance": 1, "file": "src/caller.ts", "symbol": "caller", "line": 2 },
            { "distance": 1, "file": "src/dup.ts", "symbol": "wrapper", "line": 2 },
        ])
    );
    assert_eq!(
        changed[1]["gaps"],
        serde_json::json!([{
            "distance": 1,
            "file": "src/dup.ts",
            "symbol": "wrapper",
            "line": 2,
            "reason": "ambiguous",
            "matches": 2,
        }])
    );

    let request_id = envelope["request_id"]
        .as_str()
        .expect("request id is a string");
    assert!(!request_id.is_empty());

    let second: Value = serde_json::from_str(&stdout(&run(fixture.dir.path(), &args)))
        .expect("second run is one JSON object");
    assert_ne!(request_id, second["request_id"].as_str().unwrap());
}

#[test]
fn rejects_depth_zero_as_invalid_usage_on_stderr_and_json() {
    let fixture = fixture();
    let message = "reach depth must be at least 1, got 0";

    let plain = run(
        fixture.dir.path(),
        &["impact", "--base", &fixture.base, "--depth", "0"],
    );
    assert_eq!(plain.status.code(), Some(2));
    assert_eq!(stdout(&plain), "");
    assert_eq!(stderr(&plain), format!("{message}\n"));

    let json = run(
        fixture.dir.path(),
        &["impact", "--base", &fixture.base, "--depth", "0", "--json"],
    );
    assert_eq!(json.status.code(), Some(2));
    assert_eq!(stderr(&json), format!("{message}\n"));
    let envelope: Value = serde_json::from_str(&stdout(&json)).expect("stdout is one JSON object");
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["data"], Value::Null);
    assert_eq!(envelope["error"]["kind"], "invalid_usage");
    assert_eq!(envelope["error"]["message"], message);
}

#[test]
fn emits_a_json_envelope_for_parse_level_invalid_usage() {
    let fixture = fixture();
    let output = run(fixture.dir.path(), &["impact", "--json"]);

    assert_eq!(output.status.code(), Some(2));
    let message = stderr(&output);
    assert!(
        message.contains("--base"),
        "stderr names the missing option"
    );
    let envelope: Value =
        serde_json::from_str(&stdout(&output)).expect("stdout is one JSON object");
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["data"], Value::Null);
    assert_eq!(envelope["error"]["kind"], "invalid_usage");
    assert_eq!(
        envelope["error"]["message"].as_str().unwrap(),
        message.trim_end()
    );
}

#[test]
fn exits_five_for_an_unknown_revision() {
    let fixture = fixture();
    let output = run(
        fixture.dir.path(),
        &[
            "impact",
            "--base",
            "does-not-exist",
            "--head",
            &fixture.head,
            "--json",
        ],
    );

    assert_eq!(output.status.code(), Some(5));
    let message = "revision `does-not-exist` does not resolve to a commit";
    assert_eq!(stderr(&output), format!("{message}\n"));
    let envelope: Value =
        serde_json::from_str(&stdout(&output)).expect("stdout is one JSON object");
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["data"], Value::Null);
    assert_eq!(envelope["warnings"], serde_json::json!([]));
    assert_eq!(envelope["error"]["kind"], "runtime_failure");
    assert_eq!(envelope["error"]["message"], message);
}

#[test]
fn reports_lost_callers_and_unattributed_calls() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "base"]);
    write(repo, "lib.ts", "export function target() { return 1; }\n");
    write(
        repo,
        "caller.ts",
        "import { target } from './lib';\nexport function first() { return target(); }\n",
    );
    write(
        repo,
        "loose.ts",
        "export function loose() { return missing(); }\n",
    );
    let base = commit(repo, "base");
    git(repo, &["switch", "-qc", "candidate"]);
    write(repo, "lib.ts", "export function target() { return 2; }\n");
    write(repo, "caller.ts", "export function first() { return 0; }\n");
    let head = commit(repo, "drop the call and change the body");

    let output = run(repo, &["impact", "--base", &base, "--head", &head]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout(&output),
        format!(
            "base {base} head {head}\n\
             modified caller.ts first\n\
             modified lib.ts target\n\
             \x20 lost caller.ts first:2\n\
             unresolved loose.ts missing:1\n"
        )
    );
    assert_eq!(stderr(&output), "");

    let json = run(
        repo,
        &["impact", "--base", &base, "--head", &head, "--json"],
    );
    assert_eq!(json.status.code(), Some(0));
    let envelope: Value = serde_json::from_str(&stdout(&json)).expect("one JSON object");
    assert_eq!(envelope["ok"], Value::Bool(true));
    assert!(envelope["warnings"].as_array().is_some_and(|warnings| {
        warnings.iter().any(|warning| {
            warning["kind"] == Value::String("unresolved_call".into())
                && warning["count"] == Value::from(1)
        })
    }));
    assert_eq!(
        envelope["data"]["unresolved"],
        serde_json::json!([{ "file": "loose.ts", "name": "missing", "line": 1 }])
    );
    assert_eq!(
        envelope["data"]["changed_symbols"][1]["lost_callers"],
        serde_json::json!([{ "file": "caller.ts", "symbol": "first", "line": 2 }])
    );
}

#[test]
fn cli_depth_bounds_committed_reach_and_ignores_dirty_sources() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "leaf.ts", "export function leaf() { return 1; }\n");
    write(
        repo,
        "retired.ts",
        "export function retired() { return 0; }\n",
    );
    for (n, prev) in [(1, "leaf"), (2, "layer1"), (3, "layer2"), (4, "layer3")] {
        write(
            repo,
            &format!("layer{n}.ts"),
            &format!(
                "import {{ {prev} }} from './{prev}';\n\
                 export function layer{n}() {{ return {prev}(); }}\n"
            ),
        );
    }
    let base = commit(repo, "base");
    write(repo, "leaf.ts", "export function leaf() { return 2; }\n");
    fs::remove_file(repo.join("retired.ts")).unwrap();
    write(repo, "extra.ts", "export function extra() { return 3; }\n");
    let head = commit(repo, "candidate");

    write(repo, "leaf.ts", "export function stagedOnly() {}\n");
    git(repo, &["add", "leaf.ts"]);
    write(repo, "leaf.ts", "export function worktreeOnly() {}\n");
    write(repo, "untracked.ts", "export function untrackedOnly() {}\n");

    let plain = run(repo, &["impact", "--base", &base]);
    assert_eq!(plain.status.code(), Some(0));
    assert_eq!(stderr(&plain), "");
    assert_eq!(
        stdout(&plain),
        format!(
            "base {base} head {head}\nadded extra.ts extra\nmodified leaf.ts leaf\n\
             \x20 reach 1 layer1.ts layer1:2\n\
             \x20 reach 2 layer2.ts layer2:2\n\
             \x20 reach 3 layer3.ts layer3:2\nremoved retired.ts retired\n"
        )
    );

    for (depth, count) in [("1", 1), ("4", 4)] {
        let output = run(
            repo,
            &["impact", "--base", &base, "--depth", depth, "--json"],
        );
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(stderr(&output), "");
        let envelope: Value = serde_json::from_str(&stdout(&output)).unwrap();
        assert_eq!(envelope["schema_version"], 1);
        assert_eq!(envelope["ok"], true);
        let reach = envelope["data"]["changed_symbols"][1]["reach"]
            .as_array()
            .unwrap();
        assert_eq!(reach.len(), count);
        for (i, row) in reach.iter().enumerate() {
            assert_eq!(row["distance"], i + 1);
            assert_eq!(row["symbol"], format!("layer{}", i + 1));
        }
    }
}
