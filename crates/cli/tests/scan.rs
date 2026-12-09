//! End-to-end behaviour of `reviewgraph scan`: the Deep Scan run of FR-25.
//!
//! A scan pins one committed tree, plans the surface units it must judge and reports whether it is
//! complete. Completion is derived from the units and the plan, never from the tasks: a task that
//! finished says a worker submitted something, not that a unit was judged (S17). Nothing here
//! starts a model or launches a worker, so every run reports its semantic half as not attempted
//! (S14) while the native ledger decides completeness on its own.
//!
//! Every fixture is a real Git repository with its own store. Expectations read the envelope a
//! command printed.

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

fn envelope(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("stdout is one JSON object")
}

/// A repository with one route, one guard and one query sink, and a store beside it.
fn fixture() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/api/routes.ts",
        "import { load } from \"../db/query\";\nexport const app = express();\nrouter.get(\"/orders\", (request, response) => {\n  requireAuth(request);\n  response.send(load(request.query.id));\n});\n",
    );
    write(
        repo,
        "src/db/query.ts",
        "export function load(id: string) {\n  return client.query(`select * from orders where id = ${id}`);\n}\n",
    );
    write(repo, "README.md", "# fixture\n");
    let head = commit(repo, "base");
    // A store is required: a scan is recorded beside the repository's other rows.
    reviewgraph_storage::Database::open(repo).expect("open the store");
    (dir, head)
}

fn scan(repo: &Path, args: &[&str]) -> Output {
    let mut arguments = vec!["scan"];
    arguments.extend_from_slice(args);
    run(repo, &arguments)
}

/// Start a scan and return its report's data.
fn start(repo: &Path, reference: &str) -> Value {
    let output = scan(
        repo,
        &[
            "start",
            "--ref",
            reference,
            "--max-tokens",
            "1000",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], true, "{body}");
    body["data"].clone()
}

fn status(repo: &Path, id: &str) -> Value {
    let output = scan(repo, &["status", id, "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    envelope(&output)["data"].clone()
}

fn task_state(repo: &Path, id: &str, task: &str, state: &str, extra: &[&str]) -> Value {
    let mut arguments = vec!["task", "--scan", id, "--task", task, "--state", state];
    arguments.extend_from_slice(extra);
    arguments.push("--json");
    let output = scan(repo, &arguments);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    envelope(&output)["data"].clone()
}

/// Every evidence fingerprint the plan holds for a path and check, sorted.
fn fingerprints(view: &Value, path: &str, check: &str) -> Vec<String> {
    let mut found: Vec<String> = view["units"]["items"]
        .as_array()
        .expect("the plan's units")
        .iter()
        .filter(|unit| unit["path"] == path && unit["check"] == check)
        .map(|unit| {
            unit["evidence"]
                .as_str()
                .expect("an evidence fingerprint")
                .to_owned()
        })
        .collect();
    found.sort();
    found
}

/// Judge one planned unit, naming the plan's own identity for the row it judged.
fn judge(repo: &Path, id: &str, view: &Value, path: &str, check: &str, outcome: &str) -> Value {
    let candidates = fingerprints(view, path, check);
    assert!(
        !candidates.is_empty(),
        "the plan selected `{path}` with `{check}`: {view}"
    );
    let evidence = candidates[0].as_str();
    let output = scan(
        repo,
        &[
            "unit",
            "--scan",
            id,
            "--path",
            path,
            "--check",
            check,
            "--fingerprint",
            evidence,
            "--outcome",
            outcome,
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    envelope(&output)["data"].clone()
}

fn table_count(repo: &Path, table: &str) -> i64 {
    let path = reviewgraph_storage::database_path(repo).expect("resolve the store");
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

/// Rule: installing hooks and reconciling starts no scan (S15).
///
/// The only automatic work in this build is the commit-review pipeline. A scan is an explicit
/// request, so nothing installed, nothing observed and nothing reconciled may create one.
#[test]
fn installing_hooks_and_reconciling_starts_no_scan() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let installed = run(repo, &["hooks", "install", "--json"]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));

    write(repo, "src/api/extra.ts", "export const extra = 1;\n");
    commit(repo, "a commit the hooks observe");
    let synced = run(repo, &["sync", "--json"]);
    assert!(
        synced.status.code().is_some(),
        "sync runs: {}",
        stderr(&synced)
    );
    let daemon = run(repo, &["daemon", "reconcile", "--once", "--json"]);
    assert!(
        daemon.status.code().is_some(),
        "a daemon pass runs: {}",
        stderr(&daemon)
    );

    assert_eq!(
        table_count(repo, "scans"),
        0,
        "installing, committing and reconciling created no scan"
    );
    assert_eq!(
        table_count(repo, "scan_tasks"),
        0,
        "no scan task was planned without a request"
    );
}

/// Rule: a scan pins the committed tree, and its plan is that tree's.
#[test]
fn a_scan_pins_the_committed_tree() {
    let (dir, head) = fixture();
    let repo = dir.path();
    // A worktree-only route: an inventory that read the worktree would show it.
    write(
        repo,
        "src/api/routes.ts",
        "import { load } from \"../db/query\";\nexport const app = express();\nrouter.get(\"/orders\", (request, response) => {\n  requireAuth(request);\n  response.send(load(request.query.id));\n});\nrouter.post(\"/uncommitted\", (request, response) => response.send(\"x\"));\n",
    );
    let data = start(repo, "HEAD");
    assert_eq!(data["commit"], head, "the scan pins the commit");
    assert_eq!(
        data["tree"],
        git(repo, &["rev-parse", &format!("{head}^{{tree}}")])
            .trim()
            .to_owned(),
        "the scan pins that commit's tree"
    );
    assert_eq!(data["reference"], "HEAD");
    assert_eq!(data["mode"], "full");
    assert_eq!(
        data["baseline"],
        Value::Null,
        "a full scan measures against nothing"
    );
    assert!(
        data.get("origin").is_none(),
        "there is no second field restating the mode: {data}"
    );
    assert!(
        data["plan"]["units"].as_u64().expect("a unit count") > 0,
        "the plan selects units from the committed tree: {data}"
    );
    assert_eq!(
        data["plan"]["paths"][0], "src/api/routes.ts",
        "the plan reads the committed file, and its units are the inventory's"
    );
}

/// Rule: no ref means the configured base, and nothing else.
#[test]
fn a_scan_without_a_ref_requires_a_configured_base() {
    let (dir, head) = fixture();
    let repo = dir.path();

    let refused = scan(repo, &["start", "--max-tokens", "1000", "--json"]);
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    let err = stderr(&refused);
    assert!(
        err.contains("reviewgraph.scan.base") && err.contains("--ref") && err.contains("HEAD"),
        "the refusal names the key, the flag and why HEAD is not a default: {err}"
    );
    assert_eq!(table_count(repo, "scans"), 0, "a refusal creates no scan");

    git(repo, &["config", "reviewgraph.scan.base", &head]);
    let output = scan(repo, &["start", "--max-tokens", "1000", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let data = envelope(&output)["data"].clone();
    assert_eq!(
        data["commit"], head,
        "the configured base is what the scan pins"
    );
}

/// Rule (S17): a started task finishing is not a judged unit.
///
/// RED for the sentence itself: every task may reach `finished` and the scan must still report an
/// incomplete baseline that names the units it never judged.
#[test]
fn a_finished_task_that_judged_nothing_leaves_the_scan_incomplete() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let tasks: Vec<String> = started["tasks"]["items"]
        .as_array()
        .expect("the plan's tasks")
        .iter()
        .map(|task| task["id"].as_str().expect("a task id").to_owned())
        .collect();
    assert!(!tasks.is_empty(), "the plan has tasks: {started}");

    let mut data = started.clone();
    for task in &tasks {
        data = task_state(repo, &id, task, "finished", &[]);
    }
    assert_eq!(
        data["tasks"]["finished"].as_u64(),
        Some(tasks.len() as u64),
        "every task finished"
    );
    assert_eq!(
        data["complete"], false,
        "a finished task is not a judged unit"
    );
    assert_eq!(
        data["units"]["judged"].as_u64(),
        Some(0),
        "no unit was judged"
    );
    assert!(
        data["units"]["incomplete"].as_u64().expect("incomplete") > 0,
        "the unjudged units are counted: {data}"
    );
    let reason = data["incomplete_reason"]
        .as_str()
        .expect("the report says why it is incomplete");
    assert!(
        reason.contains("never judged") && reason.contains("finishing every started task"),
        "the reason states the rule it breaks: {reason}"
    );
    // `status` reads the same ledger the write reported: one derivation, not a second one.
    let reread = status(repo, &id);
    for field in [
        "complete",
        "state",
        "units",
        "tasks",
        "semantic_tasks",
        "cost",
    ] {
        assert_eq!(
            reread[field], data[field],
            "`status` reports the same `{field}` the write did: {reread}"
        );
    }
}

/// Rule: a failed task leaves the baseline incomplete, and the failure is named.
#[test]
fn a_failed_task_leaves_the_scan_incomplete() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let task = started["tasks"]["items"][0]["id"]
        .as_str()
        .expect("a task id")
        .to_owned();

    let data = task_state(
        repo,
        &id,
        &task,
        "failed",
        &["--reason", "the worker ran out of time"],
    );
    assert_eq!(data["complete"], false);
    assert_eq!(data["tasks"]["failed"].as_u64(), Some(1));
    assert_eq!(
        data["tasks"]["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["id"] == task.as_str())
            .expect("the failed task")["reason"],
        "the worker ran out of time"
    );
    let reason = data["incomplete_reason"].as_str().expect("a reason");
    assert!(
        reason.contains("failed") && reason.contains("not a judged unit"),
        "the reason names the failed task as a cause: {reason}"
    );
}

/// Rule: a declared budget that reported usage reached leaves the rest of the plan unstarted.
#[test]
fn an_exhausted_budget_leaves_the_remainder_planned() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let output = scan(
        repo,
        &["start", "--ref", "HEAD", "--max-tokens", "10", "--json"],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let started = envelope(&output)["data"].clone();
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let tasks: Vec<String> = started["tasks"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|task| task["id"].as_str().expect("a task id").to_owned())
        .collect();
    assert!(tasks.len() > 1, "the fixture plans more than one task");

    let data = task_state(repo, &id, &tasks[0], "finished", &["--tokens", "10"]);
    assert_eq!(
        data["state"], "exhausted",
        "reported usage reached the declared budget: {data}"
    );
    assert_eq!(data["complete"], false);
    assert!(
        data["tasks"]["planned"].as_u64().expect("planned") > 0,
        "the remainder stays planned: {data}"
    );
    let reason = data["incomplete_reason"].as_str().expect("a reason");
    assert!(
        reason.contains("budget") && reason.contains("work remaining"),
        "the reason names the budget and the work left: {reason}"
    );
    assert_eq!(
        data["cost"], "unmeasured",
        "cost is not measured, and 0 would be a lie"
    );
}

/// Rule: a delta scan names its baseline and never reports as a full one.
#[test]
fn a_delta_scan_without_a_baseline_is_refused_and_never_reports_as_full() {
    let (dir, _) = fixture();
    let repo = dir.path();

    let refused = scan(
        repo,
        &[
            "start",
            "--ref",
            "HEAD",
            "--mode",
            "delta",
            "--max-tokens",
            "1000",
            "--json",
        ],
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    let err = stderr(&refused);
    assert!(
        err.contains("--baseline") && err.contains("delta"),
        "the refusal names what a delta needs: {err}"
    );
    assert_eq!(table_count(repo, "scans"), 0, "a refusal creates no scan");

    let full = start(repo, "HEAD");
    let baseline = full["scan"].as_str().expect("a scan id").to_owned();
    assert_eq!(full["mode"], "full");
    assert_eq!(full["baseline"], Value::Null);

    // A full scan may not carry a baseline either.
    let mixed = scan(
        repo,
        &[
            "start",
            "--ref",
            "HEAD",
            "--baseline",
            &baseline,
            "--max-tokens",
            "1000",
            "--json",
        ],
    );
    assert_eq!(mixed.status.code(), Some(2), "{}", stderr(&mixed));

    let output = scan(
        repo,
        &[
            "start",
            "--ref",
            "HEAD",
            "--mode",
            "delta",
            "--baseline",
            &baseline,
            "--max-tokens",
            "1000",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let delta = envelope(&output)["data"].clone();
    assert_eq!(delta["mode"], "delta");
    assert_eq!(
        delta["mode"], "delta",
        "a delta never reports as a full scan"
    );
    assert_eq!(delta["baseline"]["scan"], baseline.as_str());
    assert_eq!(delta["commit"], full["commit"]);
}

/// Rule: a delta plan targets what changed and what the baseline left unsettled.
#[test]
fn a_delta_plan_targets_changed_files_and_unjudged_units() {
    let (dir, _) = fixture();
    let repo = dir.path();
    // A second source file the change will not touch.
    write(repo, "src/other/stable.ts", "export const stable = 1;\n");
    let first = commit(repo, "a second module");
    let full = start(repo, &first);
    let baseline = full["scan"].as_str().expect("a scan id").to_owned();
    let full_paths = full["plan"]["paths"]
        .as_array()
        .expect("the full plan's paths")
        .clone();
    assert!(
        full_paths.len() > 1,
        "the full plan covers more than one path: {full_paths:?}"
    );

    // Change one route, leaving the other module untouched, then scan the delta.
    write(
        repo,
        "src/api/routes.ts",
        "import { load } from \"../db/query\";\nexport const app = express();\nrouter.get(\"/orders\", (request, response) => {\n  requireAuth(request);\n  response.send(load(request.query.id));\n});\nrouter.get(\"/orders/:id\", (request, response) => response.send(\"x\"));\n",
    );
    let second = commit(repo, "another route");
    let output = scan(
        repo,
        &[
            "start",
            "--ref",
            &second,
            "--mode",
            "delta",
            "--baseline",
            &baseline,
            "--max-tokens",
            "1000",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let delta = envelope(&output)["data"].clone();
    let delta_paths: Vec<String> = delta["plan"]["paths"]
        .as_array()
        .expect("the delta plan's paths")
        .iter()
        .map(|path| path.as_str().expect("a path").to_owned())
        .collect();
    let full_paths: Vec<String> = full_paths
        .iter()
        .map(|path| path.as_str().expect("a path").to_owned())
        .collect();
    assert!(
        delta_paths.iter().all(|path| full_paths.contains(path)),
        "a delta plans paths of the same inventory: {delta_paths:?} against {full_paths:?}"
    );
    // The callee of the changed file is replanned: a change to a caller is a change to what the
    // callee's judgement read.
    assert!(
        delta_paths.iter().any(|path| path == "src/api/routes.ts"),
        "the changed path is replanned: {delta_paths:?}"
    );
    // The untouched module is either absent or present only because the baseline left its units
    // unjudged: nothing changed in it, and that is the statement the plan makes.
    assert!(
        !delta_paths.iter().any(|path| path == "src/other/stable.ts"),
        "an untouched, judged path is not replanned: {delta_paths:?}"
    );
}

/// Rule: a promotion of a scan on another tree is refused and recorded, admitting nothing.
#[test]
fn a_promotion_on_another_tree_is_refused_and_recorded() {
    let (dir, head) = fixture();
    let repo = dir.path();
    write(repo, "src/base.ts", "export const base = 1;\n");
    let base = commit(repo, "a base");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let before = run(repo, &["coverage", "--candidate", &candidate, "--json"]);
    let before = envelope(&before)["data"].clone();

    // The scan is of the first commit; the candidate's head is the later one.
    let full = start(repo, &head);
    let scan_id = full["scan"].as_str().expect("a scan id").to_owned();
    // Judge one unit so the promotion is about evidence, not about an empty plan.
    judge(
        repo,
        &scan_id,
        &full,
        "src/api/routes.ts",
        "security/authentication",
        "passed",
    );

    let output = scan(
        repo,
        &[
            "promote",
            "--scan",
            &scan_id,
            "--candidate",
            &candidate,
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let promotion = envelope(&output)["data"].clone();
    assert_eq!(promotion["outcome"], "refused");
    assert_eq!(promotion["units"].as_u64(), Some(0), "nothing was admitted");
    let reason = promotion["reason"].as_str().expect("a reason");
    assert!(
        reason.contains(&head) && reason.contains("another tree"),
        "the refusal names both commits and the rule: {reason}"
    );
    let after = run(repo, &["coverage", "--candidate", &candidate, "--json"]);
    assert_eq!(
        envelope(&after)["data"],
        before,
        "a refused promotion writes no coverage"
    );
    assert_eq!(
        table_count(repo, "scan_promotions"),
        1,
        "the refusal is recorded"
    );
}

/// Rule: a promoted unit is overlay evidence with its own provenance, never a native pass.
#[test]
fn a_promoted_scan_unit_is_overlay_evidence() {
    let (dir, head) = fixture();
    let repo = dir.path();
    let opened = run(repo, &["candidate", "open", "--base", &head, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let native_before = run(repo, &["coverage", "--candidate", &candidate, "--json"]);
    let native_before = envelope(&native_before)["data"].clone();

    let full = start(repo, &head);
    let scan_id = full["scan"].as_str().expect("a scan id").to_owned();
    let path = "src/api/routes.ts";
    let check = "security/authentication";
    let judged = fingerprints(&full, path, check)[0].clone();
    judge(repo, &scan_id, &full, path, check, "passed");
    let output = scan(
        repo,
        &[
            "promote",
            "--scan",
            &scan_id,
            "--candidate",
            &candidate,
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let promotion = envelope(&output)["data"].clone();
    assert_eq!(promotion["outcome"], "promoted", "{promotion}");
    assert_eq!(promotion["units"].as_u64(), Some(1));

    // The candidate's own coverage is untouched: the scan's evidence is projected beside it.
    let native_after = run(repo, &["coverage", "--candidate", &candidate, "--json"]);
    assert_eq!(
        envelope(&native_after)["data"],
        native_before,
        "promotion writes no coverage row"
    );

    let surface = run(repo, &["surface", "--candidate", &candidate, "--json"]);
    assert_eq!(surface.status.code(), Some(0), "{}", stderr(&surface));
    let data = envelope(&surface)["data"].clone();
    let mut found = 0;
    for lane in data["lanes"].as_array().expect("lanes") {
        for unit in lane["units"].as_array().expect("units") {
            for row in unit["coverage"]["rows"].as_array().expect("rows") {
                if row["check"] != check {
                    continue;
                }
                if row["evidence"] == judged.as_str() {
                    assert_eq!(row["provenance"], "scan", "the row is scan evidence: {row}");
                    assert_eq!(row["state"], "current");
                    assert_eq!(row["outcome"], "passed");
                    found += 1;
                } else {
                    // A sibling unit of the same path and check is a different unit.
                    assert_eq!(row["provenance"], "native", "{row}");
                    assert_eq!(row["label"], "unverified", "{row}");
                }
            }
        }
    }
    assert!(
        found > 0,
        "the promoted unit is a row of the overlay: {data}"
    );
}

/// Rule: scan evidence of another tree, or under a moved check, reads stale and never verified.
#[test]
fn promoted_scan_evidence_of_another_tree_reads_stale() {
    let (dir, head) = fixture();
    let repo = dir.path();
    let opened = run(repo, &["candidate", "open", "--base", &head, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let full = start(repo, &head);
    let scan_id = full["scan"].as_str().expect("a scan id").to_owned();
    let check = "security/authentication";
    judge(repo, &scan_id, &full, "src/api/routes.ts", check, "passed");
    let promoted = scan(
        repo,
        &[
            "promote",
            "--scan",
            &scan_id,
            "--candidate",
            &candidate,
            "--json",
        ],
    );
    assert_eq!(promoted.status.code(), Some(0), "{}", stderr(&promoted));

    // The candidate's head is its branch's tip, so a new commit on that branch is what moves it.
    // The scan's evidence is now about another tree.
    write(repo, "src/api/later.ts", "export const later = 1;\n");
    let moved = commit(repo, "a later head");
    assert_ne!(moved, head);

    let surface = run(repo, &["surface", "--candidate", &candidate, "--json"]);
    assert_eq!(surface.status.code(), Some(0), "{}", stderr(&surface));
    let data = envelope(&surface)["data"].clone();
    let mut found = 0;
    for lane in data["lanes"].as_array().expect("lanes") {
        for unit in lane["units"].as_array().expect("units") {
            for row in unit["coverage"]["rows"].as_array().expect("rows") {
                if row["provenance"] == "scan" {
                    found += 1;
                    assert_eq!(
                        row["state"], "stale",
                        "scan evidence of another tree is historical: {row}"
                    );
                    assert_ne!(row["label"], "verified", "and never verified: {row}");
                    assert!(
                        row["stale_reason"]
                            .as_str()
                            .expect("a stale reason")
                            .contains("another tree")
                            || row["stale_reason"]
                                .as_str()
                                .expect("a stale reason")
                                .contains("not at this inventory's commit"),
                        "the reason names the tree: {row}"
                    );
                }
            }
        }
    }
    assert!(found > 0, "the promoted row is still reported: {data}");
}

/// Rule (S14): an AI-disabled run attempts no semantic task, and that neither completes the scan
/// nor stops it completing on the native ledger alone.
#[test]
fn an_ai_disabled_run_reports_semantic_tasks_not_attempted() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    assert_eq!(started["semantic_tasks"], "not_attempted");
    assert_eq!(started["findings"]["attempted"], false);
    assert_eq!(started["findings"]["by_severity"], "not_attempted");
    assert_eq!(started["cost"], "unmeasured");
    assert_eq!(started["complete"], false, "nothing was judged yet");
    assert!(
        started["semantic_reason"]
            .as_str()
            .expect("a reason")
            .contains("no worker is launched"),
        "the report says why nothing semantic ran: {started}"
    );

    // Completing the native ledger completes the scan: the semantic half neither adds to nor
    // subtracts from that statement.
    let mut data = started.clone();
    let planned: Vec<(String, Option<String>, String, String)> = data["units"]["items"]
        .as_array()
        .expect("the plan's units")
        .iter()
        .map(|unit| {
            (
                unit["path"].as_str().expect("a path").to_owned(),
                unit["name"].as_str().map(|name| name.to_owned()),
                unit["check"].as_str().expect("a check").to_owned(),
                unit["evidence"].as_str().expect("a fingerprint").to_owned(),
            )
        })
        .collect();
    assert!(!planned.is_empty(), "the plan selects units: {data}");
    for (path, name, check, evidence) in &planned {
        let mut arguments = vec![
            "unit",
            "--scan",
            &id,
            "--path",
            path,
            "--check",
            check,
            "--fingerprint",
            evidence,
            "--outcome",
            "passed",
            "--json",
        ];
        if let Some(name) = name {
            arguments.insert(5, name);
            arguments.insert(5, "--name");
        }
        let output = scan(repo, &arguments);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        data = envelope(&output)["data"].clone();
    }
    let tasks: Vec<String> = data["tasks"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|task| task["id"].as_str().expect("a task id").to_owned())
        .collect();
    for task in &tasks {
        data = task_state(repo, &id, task, "finished", &[]);
    }
    assert_eq!(
        data["units"]["incomplete"].as_u64(),
        Some(0),
        "every planned unit is judged: {data}"
    );
    assert_eq!(
        data["complete"], true,
        "a fully judged plan is complete even though no semantic task ran: {data}"
    );
    assert_eq!(data["semantic_tasks"], "not_attempted");
}

/// Rule: a late task result records the task and never reopens a cancelled scan.
///
/// Cancelling is an operator's decision: a worker that reports afterwards is reporting work it
/// already held, and the scan it belongs to stays cancelled with the reason the operator gave.
/// Completion is therefore never derived for a cancelled scan, whatever its tasks and units say.
#[test]
fn a_late_task_result_does_not_clear_cancellation() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let task = started["tasks"]["items"][0]["id"]
        .as_str()
        .expect("a task id")
        .to_owned();

    let cancelled = scan(
        repo,
        &["cancel", &id, "--reason", "operator-stop", "--json"],
    );
    assert_eq!(cancelled.status.code(), Some(0), "{}", stderr(&cancelled));
    let data = envelope(&cancelled)["data"].clone();
    assert_eq!(data["state"], "cancelled");
    assert_eq!(data["stop_reason"], "operator-stop");

    // The worker reports its task after the operator stopped the scan.
    let late = task_state(repo, &id, &task, "finished", &[]);
    assert_eq!(
        late["tasks"]["finished"].as_u64(),
        Some(1),
        "the task is recorded"
    );
    let data = status(repo, &id);
    assert_eq!(
        data["state"], "cancelled",
        "the scan stays cancelled: {data}"
    );
    assert_eq!(data["stop_reason"], "operator-stop", "{data}");
    assert_eq!(
        data["complete"], false,
        "a cancelled scan is never complete: {data}"
    );
}

/// Rule: a duplicate start that names different limits is refused, naming the difference.
///
/// The scan identity is the tree, the lens, the scope, the mode and the baseline — not the
/// budget. A second `start` therefore finds the recorded scan, and a request whose explicit
/// limits are not the recorded ones is a different request about the same scan: reusing it
/// silently would report limits the caller never had, so it is refused instead.
#[test]
fn duplicate_start_cannot_silently_ignore_explicit_limits() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let first = start(repo, "HEAD");
    assert_eq!(first["duplicate"], false);
    assert_eq!(first["budget"]["tokens"].as_i64(), Some(1000));

    let output = scan(
        repo,
        &[
            "start",
            "--ref",
            "HEAD",
            "--max-tokens",
            "1100",
            "--max-seconds",
            "8",
            "--concurrency",
            "3",
            "--json",
        ],
    );
    match output.status.code() {
        Some(0) => {
            let data = envelope(&output)["data"].clone();
            assert_eq!(
                data["budget"]["tokens"].as_i64(),
                Some(1100),
                "a success reports the limits it was given: {data}"
            );
            assert_eq!(data["budget"]["seconds"].as_i64(), Some(8), "{data}");
            assert_eq!(data["budget"]["concurrency"].as_i64(), Some(3), "{data}");
        }
        Some(2) => {
            let err = stderr(&output);
            assert!(
                err.contains("1100") && err.contains("1000"),
                "the refusal names both the offered and the recorded limit: {err}"
            );
        }
        other => panic!("unexpected exit {other:?}: {}", stderr(&output)),
    }
}

/// Rule: a resume widens a budget; it never adds a wall-clock cap where the scan has none.
///
/// A scan that declares no wall-clock cap is unbounded there, so adding one narrows the budget,
/// and a zero-second cap is not a bound at all. Both are refused, and the stored cap stays absent.
#[test]
fn resume_cannot_add_a_zero_seconds_limit() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    assert_eq!(started["budget"]["seconds"], Value::Null);

    let refused = scan(repo, &["resume", &id, "--max-seconds", "0", "--json"]);
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    let err = stderr(&refused);
    assert!(
        err.contains("wall-clock") && err.contains("token"),
        "the refusal says only the token budget can be widened: {err}"
    );
    let data = status(repo, &id);
    assert_eq!(
        data["budget"]["seconds"],
        Value::Null,
        "the stored cap stays absent: {data}"
    );
    assert_eq!(data["budget"]["tokens"].as_i64(), Some(1000), "{data}");
}

/// Rule: a delta's baseline is the scan it references, and its own plan is delta work.
///
/// One word, one object: an incomplete delta says which of its own units are unjudged, and never
/// describes its progress as "the baseline" — that is the scan it measures against, which may be
/// complete while the delta is not.
#[test]
fn an_incomplete_delta_does_not_describe_its_progress_as_a_baseline() {
    let (dir, head) = fixture();
    let repo = dir.path();
    let full = start(repo, &head);
    let baseline = full["scan"].as_str().expect("a scan id").to_owned();

    // The baseline is judged through, so it is complete while the delta is not.
    let mut judged = start(repo, &head);
    let planned: Vec<(String, Option<String>, String, String)> = judged["units"]["items"]
        .as_array()
        .expect("the plan's units")
        .iter()
        .map(|unit| {
            (
                unit["path"].as_str().expect("a path").to_owned(),
                unit["name"].as_str().map(|name| name.to_owned()),
                unit["check"].as_str().expect("a check").to_owned(),
                unit["evidence"].as_str().expect("a fingerprint").to_owned(),
            )
        })
        .collect();
    for (path, name, check, evidence) in &planned {
        let mut arguments = vec![
            "unit",
            "--scan",
            &baseline,
            "--path",
            path,
            "--check",
            check,
            "--fingerprint",
            evidence,
            "--outcome",
            "passed",
            "--json",
        ];
        if let Some(name) = name {
            arguments.insert(5, name);
            arguments.insert(5, "--name");
        }
        let output = scan(repo, &arguments);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        judged = envelope(&output)["data"].clone();
    }
    let tasks: Vec<String> = judged["tasks"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|task| task["id"].as_str().expect("a task id").to_owned())
        .collect();
    let mut done = judged.clone();
    for task in &tasks {
        done = task_state(repo, &baseline, task, "finished", &[]);
    }
    assert_eq!(
        done["complete"], true,
        "the baseline scan is complete: {done}"
    );

    // A change the delta must plan, which the delta has not judged.
    write(
        repo,
        "src/api/routes.ts",
        "import { load } from \"../db/query\";\nexport const app = express();\nrouter.get(\"/orders\", (request, response) => {\n  requireAuth(request);\n  response.send(load(request.query.id));\n});\nrouter.get(\"/orders/:id\", (request, response) => response.send(\"x\"));\n",
    );
    let moved = commit(repo, "another route");
    let output = scan(
        repo,
        &[
            "start",
            "--ref",
            &moved,
            "--mode",
            "delta",
            "--baseline",
            &baseline,
            "--max-tokens",
            "1000",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let delta = envelope(&output)["data"].clone();
    assert_eq!(delta["mode"], "delta", "{delta}");
    assert_eq!(delta["baseline"]["scan"], baseline.as_str(), "{delta}");
    assert!(
        delta["units"]["incomplete"].as_u64().expect("incomplete") > 0,
        "the delta has judged nothing: {delta}"
    );
    assert_eq!(delta["complete"], false);
    let reason = delta["incomplete_reason"]
        .as_str()
        .expect("an incomplete delta says why");
    assert!(
        !reason.contains("the baseline"),
        "a delta's own progress is not its baseline's: {reason}"
    );
}

/// Rule: a judgement is about the fingerprint it names, so it never covers a sibling unit.
///
/// Two shapes at one path under one check are two units with two fingerprints. Judging one and
/// promoting the scan admits that unit alone: the sibling reads unverified, because nothing was
/// judged about it.
#[test]
fn evidence_of_one_fingerprint_does_not_cover_a_sibling_route() {
    let (dir, head) = fixture();
    let repo = dir.path();
    let opened = run(repo, &["candidate", "open", "--base", &head, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();

    let path = "src/api/routes.ts";
    let check = "security/authentication";
    let full = start(repo, &head);
    let id = full["scan"].as_str().expect("a scan id").to_owned();
    let siblings = fingerprints(&full, path, check);
    assert_eq!(
        siblings.len(),
        2,
        "the fixture holds two shapes at one path under one check: {full}"
    );
    let judged = siblings[0].clone();
    let output = scan(
        repo,
        &[
            "unit",
            "--scan",
            &id,
            "--path",
            path,
            "--check",
            check,
            "--fingerprint",
            &judged,
            "--outcome",
            "passed",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    let promoted = scan(
        repo,
        &[
            "promote",
            "--scan",
            &id,
            "--candidate",
            &candidate,
            "--json",
        ],
    );
    assert_eq!(promoted.status.code(), Some(0), "{}", stderr(&promoted));
    let promotion = envelope(&promoted)["data"].clone();
    assert_eq!(
        promotion["units"].as_u64(),
        Some(1),
        "one fingerprinted unit is admitted, not the file: {promotion}"
    );

    let surface = run(repo, &["surface", "--candidate", &candidate, "--json"]);
    assert_eq!(surface.status.code(), Some(0), "{}", stderr(&surface));
    let data = envelope(&surface)["data"].clone();
    let mut current = 0;
    let mut unverified = 0;
    for lane in data["lanes"].as_array().expect("lanes") {
        for unit in lane["units"].as_array().expect("units") {
            if unit["path"] != path {
                continue;
            }
            for row in unit["coverage"]["rows"].as_array().expect("rows") {
                if row["check"] != check {
                    continue;
                }
                if row["provenance"] == "scan" {
                    assert_eq!(row["state"], "current", "{row}");
                    assert_eq!(
                        row["evidence"].as_str(),
                        Some(judged.as_str()),
                        "the scan row is the unit that was judged: {row}"
                    );
                    current += 1;
                } else {
                    assert_eq!(
                        row["label"], "unverified",
                        "the sibling was not judged: {row}"
                    );
                    unverified += 1;
                }
            }
        }
    }
    assert_eq!(current, 1, "exactly one unit is scan evidence: {data}");
    assert_eq!(unverified, 1, "its sibling stays unverified: {data}");
}

/// Rule: a spent budget with work left is `exhausted`, even when no task is left to run.
///
/// A task that finished having spent the declared budget says the run cannot continue under that
/// budget. Unjudged units are work the plan still owes, so the scan is exhausted and names it —
/// never merely incomplete by default.
#[test]
fn cap_reached_with_unjudged_units_still_reports_exhaustion() {
    let (dir, _) = fixture();
    let repo = dir.path();
    // One subsystem, so the plan holds one task: finishing it leaves no task to run while the
    // plan's units are still unjudged.
    let output = scan(
        repo,
        &[
            "start",
            "--ref",
            "HEAD",
            "--scope",
            "src/db",
            "--max-tokens",
            "10",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let started = envelope(&output)["data"].clone();
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let tasks: Vec<String> = started["tasks"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|task| task["id"].as_str().expect("a task id").to_owned())
        .collect();
    assert_eq!(tasks.len(), 1, "the scoped plan holds one task: {started}");
    assert!(
        started["units"]["incomplete"].as_u64().expect("incomplete") > 0,
        "the scoped plan holds units to judge: {started}"
    );

    // The one task finishes, reporting the whole declared budget.
    let data = task_state(repo, &id, &tasks[0], "finished", &["--tokens", "10"]);
    assert!(
        data["units"]["incomplete"].as_u64().expect("incomplete") > 0,
        "the plan still owes units: {data}"
    );
    assert_eq!(data["complete"], false, "{data}");
    assert_eq!(
        data["state"], "exhausted",
        "a spent budget with work left is exhaustion, not a silent default: {data}"
    );
    let reason = data["incomplete_reason"].as_str().expect("a reason");
    assert!(
        reason.contains("budget"),
        "the reason names the budget: {reason}"
    );
}

/// A repository whose committed tree holds `count` source files, one of them a route.
///
/// The inventory's read is bounded, so a tree past that bound is how a bounded read is observed.
fn large_fixture(count: usize) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    for index in 0..count {
        write(
            repo,
            &format!("src/many/file{index}.ts"),
            &format!("export const value{index} = {index};\n"),
        );
    }
    let head = commit(repo, "a large tree");
    reviewgraph_storage::Database::open(repo).expect("open the store");
    (dir, head)
}

/// Print one scan's report and return its data.
fn report(repo: &Path, id: &str) -> Value {
    let output = scan(repo, &["report", id, "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    envelope(&output)["data"].clone()
}

/// Rule: a report names every incomplete item with its reason, and never rounds it to complete.
///
/// S18 asks for planned, completed and incomplete counts. A failed task is incomplete whatever its
/// worker did, so the report carries it, names why, and keeps the scan incomplete — a report that
/// rounded it away would read as a baseline that is done.
#[test]
fn a_report_names_an_incomplete_item_and_never_rounds_it_to_complete() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let task = started["tasks"]["items"][0]["id"]
        .as_str()
        .expect("a task id")
        .to_owned();
    let failure = "the worker ran out of time before reading the guard";
    task_state(repo, &id, &task, "failed", &["--reason", failure]);

    let data = report(repo, &id);
    assert_eq!(data["complete"], false, "{data}");
    assert_eq!(data["tasks"]["completed"].as_u64(), Some(0));
    assert!(
        data["tasks"]["incomplete"].as_u64().expect("incomplete") >= 1,
        "the failed task is incomplete: {data}"
    );
    let item = data["tasks"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["id"] == task.as_str())
        .expect("the failed task");
    assert_eq!(item["state"], "failed");
    assert_eq!(item["reason"], failure, "the reason is carried: {item}");
    assert_eq!(
        item["incomplete_reason"], failure,
        "the item states why it is incomplete: {item}"
    );

    let human = scan(repo, &["report", &id]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(
        text.contains(failure),
        "the human report names the failed task's reason: {text}"
    );
    assert!(
        text.contains("complete false"),
        "and never rounds it to complete: {text}"
    );
}

/// Rule: the uncertainty block is empty when the inventory read the whole tree.
#[test]
fn the_uncertainty_block_is_empty_when_the_inventory_was_whole() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let data = report(repo, &id);
    let uncertainty = &data["uncertainty"];
    assert_eq!(uncertainty["truncated"], false, "{uncertainty}");
    assert_eq!(
        uncertainty["unknown_count"].as_i64(),
        Some(0),
        "{uncertainty}"
    );
    assert_eq!(uncertainty["limit"], Value::Null, "{uncertainty}");
    assert!(
        !uncertainty["inventory_provenance"]
            .as_str()
            .expect("a provenance")
            .is_empty(),
        "the block still states what the read was: {uncertainty}"
    );
    assert!(
        !uncertainty["reason"].as_str().expect("a reason").is_empty(),
        "and why it is what it is: {uncertainty}"
    );
}

/// Rule: the uncertainty block states truncation when the bounded read stopped.
///
/// The bound is the inventory's, and the plan carries the fact and the bound it read under: the
/// report never recomputes the inventory, so what it says is what the scan planned against.
#[test]
fn the_uncertainty_block_states_truncation_when_the_bounded_read_stopped() {
    let (dir, head) = large_fixture(2005);
    let repo = dir.path();
    let output = scan(
        repo,
        &["start", "--ref", &head, "--max-tokens", "1000", "--json"],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let started = envelope(&output)["data"].clone();
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let data = report(repo, &id);
    let uncertainty = &data["uncertainty"];
    assert_eq!(uncertainty["truncated"], true, "{uncertainty}");
    assert_eq!(
        uncertainty["limit"].as_i64(),
        Some(2000),
        "the bound the plan read under is carried: {uncertainty}"
    );
    assert!(
        uncertainty["unknown_count"].as_i64().expect("a count") >= 1,
        "the paths left over are counted: {uncertainty}"
    );
    assert_eq!(
        uncertainty["inventory_provenance"], "partial_scan",
        "a bounded read is a partial scan: {uncertainty}"
    );
}

/// Rule: a delta report names its baseline and never presents its counts as the whole tree.
#[test]
fn a_delta_report_names_its_baseline_and_never_counts_the_whole_tree() {
    let (dir, head) = fixture();
    let repo = dir.path();
    let full = start(repo, &head);
    let baseline = full["scan"].as_str().expect("a scan id").to_owned();

    // Judge the baseline through, so the report can compare the two without guessing.
    let mut judged = full.clone();
    for (path, name, check, evidence) in planned_units(&full) {
        let mut arguments = vec![
            "unit",
            "--scan",
            &baseline,
            "--path",
            &path,
            "--check",
            &check,
            "--fingerprint",
            &evidence,
            "--outcome",
            "passed",
            "--json",
        ];
        if let Some(name) = &name {
            arguments.insert(5, name);
            arguments.insert(5, "--name");
        }
        let output = scan(repo, &arguments);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        judged = envelope(&output)["data"].clone();
    }
    let tasks: Vec<String> = judged["tasks"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|task| task["id"].as_str().expect("a task id").to_owned())
        .collect();
    for task in &tasks {
        task_state(repo, &baseline, task, "finished", &[]);
    }
    let baseline_report = report(repo, &baseline);
    assert_eq!(baseline_report["complete"], true, "{baseline_report}");
    assert_eq!(
        baseline_report["baseline"],
        Value::Null,
        "a full scan has none"
    );

    write(
        repo,
        "src/api/routes.ts",
        "import { load } from \"../db/query\";\nexport const app = express();\nrouter.get(\"/orders\", (request, response) => {\n  requireAuth(request);\n  response.send(load(request.query.id));\n});\nrouter.get(\"/orders/:id\", (request, response) => response.send(\"x\"));\n",
    );
    let moved = commit(repo, "another route");
    let output = scan(
        repo,
        &[
            "start",
            "--ref",
            &moved,
            "--mode",
            "delta",
            "--baseline",
            &baseline,
            "--max-tokens",
            "1000",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let id = envelope(&output)["data"]["scan"]
        .as_str()
        .expect("a scan id")
        .to_owned();
    let data = report(repo, &id);
    assert_eq!(
        data["baseline"]["scan"],
        baseline.as_str(),
        "the delta names the scan it measures against: {data}"
    );
    assert_eq!(
        data["baseline"]["commit"],
        head.as_str(),
        "and that scan's commit: {data}"
    );
    assert_eq!(data["baseline"]["complete"], true, "{data}");
    let statement = data["scope_statement"].as_str().expect("a statement");
    assert!(
        statement.contains("delta") && statement.contains("not the whole tree"),
        "the report says its counts are the delta's: {statement}"
    );
    assert!(
        data["plan"]["paths"]
            .as_array()
            .expect("the delta's paths")
            .len()
            < baseline_report["plan"]["paths"]
                .as_array()
                .expect("the baseline's paths")
                .len(),
        "a delta covers fewer paths than the whole tree: {data}"
    );
}

/// Rule: cost is a value, never a zero this cut did not measure.
#[test]
fn a_report_never_prints_cost_as_zero() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let data = report(repo, &id);
    assert_eq!(data["cost"], "unmeasured", "{data}");
    let human = scan(repo, &["report", &id]);
    let text = stdout(&human);
    assert!(
        text.contains("cost unmeasured"),
        "the human report says the cost was not measured: {text}"
    );
    assert!(!text.contains("cost 0"), "and never prints a zero: {text}");
}

/// Rule: the coverage counts are one partition of the planned units, checkable from the report.
#[test]
fn the_coverage_counts_reconcile_with_the_units() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let planned = planned_units(&started);
    assert!(planned.len() >= 4, "the fixture plans several units");

    // One of each outcome the catalog names.
    for (index, (path, name, check, evidence)) in planned.iter().enumerate() {
        let outcome = match index % 4 {
            0 => "passed",
            1 => "failed",
            2 => "not_applicable",
            _ => "inconclusive",
        };
        let mut arguments = vec![
            "unit",
            "--scan",
            &id,
            "--path",
            path.as_str(),
            "--check",
            check.as_str(),
            "--fingerprint",
            evidence.as_str(),
            "--outcome",
            outcome,
        ];
        if index % 4 == 2 {
            arguments.push("--reason");
            arguments.push("the file declares no control");
        }
        if index % 4 == 3 {
            arguments.push("--missing");
            arguments.push("the guard is ambiguous");
        }
        arguments.push("--json");
        if let Some(name) = name {
            arguments.insert(5, name.as_str());
            arguments.insert(5, "--name");
        }
        let output = scan(repo, &arguments);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    }
    let data = report(repo, &id);
    let coverage = &data["coverage"];
    let number = |key: &str| coverage[key].as_u64().expect("a count");
    assert_eq!(
        number("planned"),
        number("unjudged") + number("stale") + number("excluded") + number("evaluated"),
        "every planned unit is in exactly one of these: {coverage}"
    );
    assert_eq!(
        number("evaluated"),
        number("clean") + number("failed") + number("inconclusive"),
        "and every evaluated unit is exactly one of these: {coverage}"
    );
    assert_eq!(
        data["exclusions"].as_array().expect("exclusions").len() as u64,
        number("excluded"),
        "the exclusions are the excluded units, with their rationales: {data}"
    );
    assert_eq!(
        data["unknowns"]["inconclusive"]
            .as_array()
            .expect("unknowns")
            .len() as u64,
        number("inconclusive"),
        "an inconclusive judgement is stated as an unknown, with what it lacked: {data}"
    );
    assert!(
        data["coverage"]["stale"].as_u64().expect("stale") == 0,
        "no check definition moved in this fixture: {coverage}"
    );
}

/// Rule: a scan row says which scan its evidence came from, so two scans never blur into one.
#[test]
fn a_scan_row_names_the_scan_that_produced_it() {
    let (dir, head) = fixture();
    let repo = dir.path();
    let opened = run(repo, &["candidate", "open", "--base", &head, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let full = start(repo, &head);
    let id = full["scan"].as_str().expect("a scan id").to_owned();
    let plan = planned_units(&full);
    let (path, _, check, evidence) = plan[0].clone();
    let judged = scan(
        repo,
        &[
            "unit",
            "--scan",
            &id,
            "--path",
            &path,
            "--check",
            &check,
            "--fingerprint",
            &evidence,
            "--outcome",
            "passed",
            "--json",
        ],
    );
    assert_eq!(judged.status.code(), Some(0), "{}", stderr(&judged));
    let promoted = scan(
        repo,
        &[
            "promote",
            "--scan",
            &id,
            "--candidate",
            &candidate,
            "--json",
        ],
    );
    assert_eq!(promoted.status.code(), Some(0), "{}", stderr(&promoted));

    let surface = run(repo, &["surface", "--candidate", &candidate, "--json"]);
    assert_eq!(surface.status.code(), Some(0), "{}", stderr(&surface));
    let data = envelope(&surface)["data"].clone();
    let mut attributed = 0;
    let mut native = 0;
    for lane in data["lanes"].as_array().expect("lanes") {
        for unit in lane["units"].as_array().expect("units") {
            for row in unit["coverage"]["rows"].as_array().expect("rows") {
                if row["provenance"] == "scan" {
                    assert_eq!(
                        row["scan"],
                        id.as_str(),
                        "the row names the scan it came from: {row}"
                    );
                    attributed += 1;
                } else {
                    assert_eq!(row["scan"], Value::Null, "a native row has no scan: {row}");
                    native += 1;
                }
            }
        }
    }
    assert_eq!(attributed, 1, "one promoted unit carries a scan id: {data}");
    assert!(native > 0, "and the native rows carry none: {data}");
}

/// Rule: findings are not attempted, with the reason, and severity and verification say so too.
#[test]
fn a_report_says_findings_are_not_attempted_and_why() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id").to_owned();
    let data = report(repo, &id);
    let findings = &data["findings"];
    assert_eq!(findings["attempted"], false, "{findings}");
    assert_eq!(findings["by_severity"], "not_attempted", "{findings}");
    assert_eq!(findings["by_verification"], "not_attempted", "{findings}");
    let reason = findings["reason"].as_str().expect("a reason");
    assert!(
        reason.contains("hunter") || reason.contains("candidate"),
        "the reason says what a finding would have needed: {reason}"
    );
}

/// The plan's units as `(path, name, check, evidence)`.
fn planned_units(view: &Value) -> Vec<(String, Option<String>, String, String)> {
    view["units"]["items"]
        .as_array()
        .expect("the plan's units")
        .iter()
        .map(|unit| {
            (
                unit["path"].as_str().expect("a path").to_owned(),
                unit["name"].as_str().map(|name| name.to_owned()),
                unit["check"].as_str().expect("a check").to_owned(),
                unit["evidence"].as_str().expect("a fingerprint").to_owned(),
            )
        })
        .collect()
}

/// Rule: a report whose plan stopped at the inventory's bound never claims the whole tree.
///
/// Two statements in one report contradict when a bounded read is called the whole tree: the
/// uncertainty block says the read stopped and five paths went unread, while the scope sentence
/// says the plan is the tree's. One predicate decides both halves of that sentence, so a truncated
/// scan says which paths it read and which bound stopped it, and a whole read may still say it
/// covered the tree.
#[test]
fn a_bounded_unscoped_report_does_not_claim_the_whole_tree() {
    let (dir, _) = large_fixture(2005);
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id");
    let data = report(repo, id);
    assert_eq!(data["uncertainty"]["truncated"], true);
    assert_eq!(data["uncertainty"]["limit"], 2000);
    assert!(
        data["uncertainty"]["unknown_count"]
            .as_u64()
            .expect("a count")
            > 0
    );
    let scope = data["scope_statement"].as_str().expect("a statement");
    assert!(!scope.contains("every in-scope unit"), "{scope}");
    assert!(!scope.contains("are the whole tree's"), "{scope}");
    assert!(
        scope.contains("2000") && scope.contains("unread"),
        "the sentence names the bound and what it left unread: {scope}"
    );
    let human = scan(repo, &["report", id]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(!text.contains("are the whole tree's"), "{text}");
}

/// Rule: a stale judgement is stale, and appears in exactly one section.
///
/// Coverage counts a judgement under a moved check definition as `stale` and in none of its
/// current buckets, so the detail lists must count the same way: a stale `not_applicable` is not an
/// exclusion and a stale `inconclusive` is not a current unknown. The unit row itself carries the
/// statement, so the two lists cannot quietly restate a historical judgement as a current one.
#[test]
fn stale_outcomes_do_not_populate_current_coverage_details() {
    let (dir, _) = fixture();
    let repo = dir.path();
    let started = start(repo, "HEAD");
    let id = started["scan"].as_str().expect("a scan id");
    let path = reviewgraph_storage::database_path(repo).expect("the store path");
    let db = rusqlite::Connection::open(path).expect("open the store directly");
    for (offset, outcome) in [(0_i64, "not_applicable"), (1, "inconclusive")] {
        assert_eq!(
            db.execute(
                "UPDATE scan_units SET outcome=?1, reason='prior judgement',
                    missing='missing prior evidence', check_version='earlier-definition'
                 WHERE id=(SELECT id FROM scan_units WHERE scan_id=?2 ORDER BY id LIMIT 1 OFFSET ?3)",
                rusqlite::params![outcome, id, offset],
            )
            .expect("write the stale judgement"),
            1
        );
    }
    drop(db);
    let data = report(repo, id);
    assert_eq!(data, status(repo, id));
    assert_eq!(data["coverage"]["stale"], 2);
    assert_eq!(data["coverage"]["excluded"], 0);
    assert_eq!(data["coverage"]["inconclusive"], 0);
    assert_eq!(data["coverage"]["denominator"], data["coverage"]["planned"]);
    assert!(
        data["exclusions"]
            .as_array()
            .expect("exclusions")
            .is_empty()
    );
    assert!(
        data["unknowns"]["inconclusive"]
            .as_array()
            .expect("unknowns")
            .is_empty()
    );
    let units = data["units"]["items"].as_array().expect("units");
    for outcome in ["not_applicable", "inconclusive"] {
        assert!(
            units.iter().any(|unit| unit["outcome"] == outcome),
            "the judgement is still the unit's own row: {outcome}"
        );
    }
    let stale: Vec<&Value> = units.iter().filter(|unit| unit["stale"] == true).collect();
    assert_eq!(
        stale.len(),
        2,
        "the place that names staleness is the unit row: {stale:?}"
    );
}

/// Rule: the count a truncated report states and the list it points at are the same set.
///
/// A scoped scan's unread paths are the ones its scope left over, not the repository's, so the
/// command the sentence names must read the same scope. One value supplies both the number and the
/// pointer, which is what makes the two statements about one set rather than two about two.
#[test]
fn a_bounded_scoped_report_points_to_its_own_unread_paths() {
    let (dir, _) = large_fixture(2005);
    let repo = dir.path();
    write(repo, "src/early/first.ts", "export const first = 1;\n");
    let head = commit(repo, "an out-of-scope file sorts first");
    let start = scan(
        repo,
        &[
            "start",
            "--ref",
            &head,
            "--scope",
            "src/many",
            "--max-tokens",
            "1000",
            "--json",
        ],
    );
    assert_eq!(start.status.code(), Some(0), "{}", stderr(&start));
    let start = envelope(&start);
    let data = report(repo, start["data"]["scan"].as_str().expect("a scan id"));
    assert_eq!(data["uncertainty"]["unknown_count"], 5);
    let statement = data["scope_statement"].as_str().expect("a statement");
    let lookup = statement
        .split('`')
        .find(|part| part.starts_with("surface --ref "))
        .expect("the sentence names the command that lists the paths");
    let mut args: Vec<_> = lookup.split_whitespace().collect();
    args.push("--json");
    let linked = run(repo, &args);
    let scoped = run(
        repo,
        &["surface", "--ref", &head, "--scope", "src/many", "--json"],
    );
    let unread = |output: &Output| {
        assert_eq!(output.status.code(), Some(0), "{}", stderr(output));
        let output = envelope(output);
        let mut paths: Vec<_> = output["data"]["unknowns"]
            .as_array()
            .expect("unknowns")
            .iter()
            .filter(|unknown| unknown["kind"] == "unread_budget")
            .map(|unknown| unknown["path"].as_str().expect("a path").to_owned())
            .collect();
        paths.sort();
        paths
    };
    let expected = unread(&scoped);
    assert_eq!(expected.len(), 5);
    assert_eq!(unread(&linked), expected, "{statement}");
}
