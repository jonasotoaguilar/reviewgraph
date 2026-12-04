//! End-to-end behaviour of the reviewer analysis and related-history commands:
//! `reviewgraph job analysis`, `job related` and `job violations`.
//!
//! Every fixture is a real Git repository whose base and head revisions are
//! persisted with `store_graph`, so the selection the CLI reports is the one the
//! store computed from the persisted graph, never a stub.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use reviewgraph_core::reconcile::symbol_id;
use reviewgraph_core::{StructuralGraph, read_committed_sources};
use reviewgraph_storage::{Database, NewFinding};
use serde_json::{Value, json};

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

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .expect("value is an object")
        .keys()
        .map(String::as_str)
        .collect()
}

/// The base revision: `target` is modified at the head, `other` is untouched.
const API_BASE: &str =
    "export function target() { return 1; }\nexport function other() { return 2; }\n";
/// The reviewed head: only `target`'s own definition text changes.
const API_HEAD: &str =
    "export function target() { return 9; }\nexport function other() { return 2; }\n";
/// A caller of `target`, so the commit's impact reaches `first` too.
const CALLER: &str = "import { target } from './api';\nexport function first() { target(); }\n";
/// A definition no changed symbol reaches.
const LOOSE: &str = "export function loose() { return 3; }\n";

/// A repository with a candidate, two persisted revisions and a claimed job.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: String,
    commit: String,
    job: String,
    token: String,
}

fn fixture(kind: &str) -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
    write(repo, "src/caller.ts", CALLER);
    write(repo, "src/loose.ts", LOOSE);
    let base = commit(repo, "base");

    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let opened = envelope(&opened);
    let candidate = opened["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();

    write(repo, "src/api.ts", API_HEAD);
    let head = commit(repo, "head");
    {
        let mut database = Database::open(repo).expect("open store");
        for revision in [&base, &head] {
            let sources =
                read_committed_sources(repo, revision, &["ts"]).expect("read committed sources");
            let graph = StructuralGraph::from_sources(&sources).expect("index the revision");
            database
                .store_graph(repo, &graph)
                .expect("store the revision graph");
        }
    }

    let submitted = run(
        repo,
        &[
            "job",
            "submit",
            "--candidate",
            &candidate,
            "--commit",
            &head,
            "--kind",
            kind,
            "--json",
        ],
    );
    assert_eq!(submitted.status.code(), Some(0), "{}", stderr(&submitted));
    let job = envelope(&submitted)["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(claimed.status.code(), Some(0), "{}", stderr(&claimed));
    let token = envelope(&claimed)["data"]["lease_token"]
        .as_str()
        .expect("lease token")
        .to_owned();
    assert_eq!(
        envelope(&claimed)["data"]["job"]["id"].as_str(),
        Some(job.as_str())
    );

    Fixture {
        dir,
        candidate,
        commit: head,
        job,
        token,
    }
}

/// A valid `rg_analysis` payload, written beside the repository.
fn payload_file(fixture: &Fixture, status: &str) -> PathBuf {
    let path = fixture.dir.path().join("analysis.json");
    let document = json!({
        "checks": [{ "id": "security/authorization", "status": status }],
        "findings": [],
    });
    fs::write(&path, document.to_string()).expect("write the analysis payload");
    path
}

/// One finding document, written beside the repository.
fn document_file(fixture: &Fixture, contents: &str) -> PathBuf {
    let path = fixture.dir.path().join("invalid-analysis.json");
    fs::write(&path, contents).expect("write the analysis payload");
    path
}

fn analysis(fixture: &Fixture, payload: &Path) -> Output {
    run(
        fixture.dir.path(),
        &[
            "job",
            "analysis",
            "--job",
            &fixture.job,
            "--lease-token",
            &fixture.token,
            "--file",
            payload.to_str().expect("payload path is UTF-8"),
            "--json",
        ],
    )
}

fn related(fixture: &Fixture) -> Output {
    run(
        fixture.dir.path(),
        &[
            "job",
            "related",
            "--job",
            &fixture.job,
            "--lease-token",
            &fixture.token,
            "--json",
        ],
    )
}

/// Create findings through the store's own entry point, as the finding slice will.
fn findings(fixture: &Fixture, entries: &[(&str, &str, &str)]) {
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    for (key, file, name) in entries {
        let scope = symbol_id(file, name);
        let fingerprint = format!("fingerprint-{key}");
        let title = format!("{key} finding");
        let detail = format!("evidence for {key}");
        database
            .record_finding(&NewFinding {
                candidate: &fixture.candidate,
                deduplication_key: key,
                state: "open",
                first_seen_commit: &fixture.commit,
                evidence_fingerprint: &fingerprint,
                title: &title,
                detail: &detail,
                symbols: &[&scope],
            })
            .expect("record the finding");
    }
}

fn database_path(fixture: &Fixture) -> PathBuf {
    let listed = run(fixture.dir.path(), &["job", "list", "--json"]);
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    PathBuf::from(
        envelope(&listed)["data"]["database"]
            .as_str()
            .expect("database path"),
    )
}

fn count(database: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(database).expect("open the store directly");
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

fn violation_rows(database: &Path) -> Vec<(String, String, String)> {
    let connection = rusqlite::Connection::open(database).expect("open the store directly");
    connection
        .prepare("SELECT job_id, tool, reason FROM protocol_violations ORDER BY id")
        .expect("prepare the violation query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the violations")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the violations")
}

#[test]
fn related_before_analysis_exits_five_and_records_exactly_one_violation() {
    let fixture = fixture("review.security");
    let output = related(&fixture);

    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(
        keys(&body),
        BTreeSet::from([
            "schema_version",
            "ok",
            "data",
            "warnings",
            "error",
            "request_id",
        ])
    );
    assert_eq!(body["ok"], false);
    assert_eq!(body["data"], Value::Null);
    assert_eq!(body["error"]["kind"], "analysis_not_recorded");
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(message.contains(&fixture.job), "{message}");
    assert!(!stdout(&output).contains(&fixture.token));
    assert!(!stderr(&output).contains(&fixture.token));

    let database = database_path(&fixture);
    assert_eq!(
        violation_rows(&database),
        vec![(
            fixture.job.clone(),
            "rg_related".to_owned(),
            "analysis_not_recorded".to_owned()
        )],
        "the refused query is one recorded violation"
    );
    assert_eq!(count(&database, "analyses"), 0);
    assert_eq!(
        count(&database, "job_results"),
        0,
        "the refusal does not fail the job"
    );

    // The breach is visible through its own report, with the tool and the reason.
    let listed_output = run(
        fixture.dir.path(),
        &["job", "violations", "--job", &fixture.job, "--json"],
    );
    assert_eq!(
        listed_output.status.code(),
        Some(0),
        "{}",
        stderr(&listed_output)
    );
    let listed = envelope(&listed_output);
    assert_eq!(listed["data"]["violations"].as_array().unwrap().len(), 1);
    assert_eq!(listed["data"]["violations"][0]["job_id"], fixture.job);
    assert_eq!(listed["data"]["violations"][0]["tool"], "rg_related");
    assert_eq!(
        listed["data"]["violations"][0]["reason"],
        "analysis_not_recorded"
    );
    assert!(!stdout(&listed_output).contains(&fixture.token));
}

#[test]
fn analysis_unlocks_only_the_intersecting_finding() {
    let fixture = fixture("review.security");
    let output = analysis(&fixture, &payload_file(&fixture, "passed"));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], true);
    assert_eq!(body["data"]["duplicate"], false);
    assert_eq!(body["data"]["job_id"], fixture.job);
    assert_eq!(body["data"]["commit"], fixture.commit);
    assert_eq!(body["data"]["generation"], 1);
    assert!(!stdout(&output).contains(&fixture.token));

    findings(
        &fixture,
        &[
            ("changed-target", "src/api.ts", "target"),
            ("unrelated-loose", "src/loose.ts", "loose"),
        ],
    );

    let output = related(&fixture);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["data"]["reconciliation"], "applied");
    let found = body["data"]["findings"].as_array().expect("findings");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["deduplication_key"], "changed-target");
    assert_eq!(found[0]["symbols"], json!(["src/api.ts#target"]));
    assert!(!stdout(&output).contains(&fixture.token));
}

#[test]
fn an_empty_intersection_is_skipped_and_exits_zero() {
    let fixture = fixture("review.security");
    let output = analysis(&fixture, &payload_file(&fixture, "passed"));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    findings(&fixture, &[("unrelated-loose", "src/loose.ts", "loose")]);

    let output = related(&fixture);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], true);
    assert_eq!(body["data"]["reconciliation"], "skipped");
    assert_eq!(body["data"]["findings"], json!([]));
    assert_eq!(count(&database_path(&fixture), "job_results"), 0);
}

#[test]
fn an_invalid_analysis_payload_is_invalid_usage_and_records_nothing() {
    let fixture = fixture("review.security");
    let database = database_path(&fixture);
    let before = count(&database, "jobs");

    for document in [
        // A status outside the documented outcomes.
        r#"{"checks":[{"id":"security/authorization","status":"nope"}]}"#,
        // A field the contract does not accept.
        r#"{"checks":[],"surprise":true}"#,
        // Not an object at all.
        r#"[]"#,
    ] {
        let output = analysis(&fixture, &document_file(&fixture, document));
        assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
        let body = envelope(&output);
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"]["kind"], "invalid_usage");
    }
    assert_eq!(count(&database, "analyses"), 0);
    assert_eq!(count(&database, "jobs"), before, "no job was written");
}

#[test]
fn an_identical_analysis_repeat_is_a_replay_that_records_one_analysis() {
    let fixture = fixture("review.security");
    let payload = payload_file(&fixture, "passed");
    let first = analysis(&fixture, &payload);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let database = database_path(&fixture);
    assert_eq!(count(&database, "analyses"), 1);

    let repeat = analysis(&fixture, &payload);
    assert_eq!(repeat.status.code(), Some(0), "{}", stderr(&repeat));
    assert_eq!(envelope(&repeat)["data"]["duplicate"], true);
    assert_eq!(
        envelope(&repeat)["data"]["recorded_at"],
        envelope(&first)["data"]["recorded_at"]
    );
    assert_eq!(count(&database, "analyses"), 1);

    let changed = analysis(&fixture, &payload_file(&fixture, "failed"));
    assert_eq!(changed.status.code(), Some(2), "{}", stderr(&changed));
    assert_eq!(
        envelope(&changed)["error"]["kind"],
        "invalid_usage",
        "a different payload for the same job is refused, not recorded"
    );
    assert_eq!(count(&database, "analyses"), 1);
}

#[test]
fn a_non_reviewer_job_cannot_record_or_read_history() {
    let fixture = fixture("route");
    let output = analysis(&fixture, &payload_file(&fixture, "passed"));
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert_eq!(envelope(&output)["error"]["kind"], "invalid_usage");
    assert_eq!(count(&database_path(&fixture), "analyses"), 0);
}
