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

/// A repository with a candidate, a committed base and head, and a claimed job.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: String,
    base: String,
    commit: String,
    job: String,
    token: String,
}

fn fixture(kind: &str) -> Fixture {
    build_fixture(kind, true)
}

/// The same repository with its job still queued, for a test that claims it.
fn unclaimed_fixture(kind: &str) -> Fixture {
    build_fixture(kind, false)
}

/// The same repository with its queued job submitted for the symbolic ref `HEAD`.
fn unclaimed_symbolic_fixture(kind: &str) -> Fixture {
    build_fixture_submitted_as(kind, false, Some("HEAD"))
}

/// A repository with a candidate and its two committed revisions, without a job.
struct Repo {
    dir: tempfile::TempDir,
    candidate: String,
    base: String,
    head: String,
}

impl Repo {
    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn submit(&self, kind: &str, commit: &str) -> Output {
        run(
            self.path(),
            &[
                "job",
                "submit",
                "--candidate",
                &self.candidate,
                "--commit",
                commit,
                "--kind",
                kind,
                "--json",
            ],
        )
    }

    fn claim(&self, lease_seconds: u64) -> Output {
        run(
            self.path(),
            &[
                "job",
                "claim",
                "--lease-seconds",
                &lease_seconds.to_string(),
                "--json",
            ],
        )
    }
}

fn repository() -> Repo {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
    write(repo, "src/caller.ts", CALLER);
    write(repo, "src/loose.ts", LOOSE);
    let base = commit(repo, "base");

    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();

    write(repo, "src/api.ts", API_HEAD);
    let head = commit(repo, "head");
    Repo {
        dir,
        candidate,
        base,
        head,
    }
}

fn build_fixture(kind: &str, claimed: bool) -> Fixture {
    build_fixture_submitted_as(kind, claimed, None)
}

/// Build the fixture, submitting the job for `commit_ref` when one is named.
fn build_fixture_submitted_as(kind: &str, claimed: bool, commit_ref: Option<&str>) -> Fixture {
    let repo = repository();
    let commit = commit_ref.unwrap_or(&repo.head);
    let submitted = repo.submit(kind, commit);
    assert_eq!(submitted.status.code(), Some(0), "{}", stderr(&submitted));
    let job = envelope(&submitted)["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let token = if claimed {
        let claimed = repo.claim(300);
        assert_eq!(claimed.status.code(), Some(0), "{}", stderr(&claimed));
        let body = envelope(&claimed);
        assert_eq!(body["data"]["job"]["id"].as_str(), Some(job.as_str()));
        body["data"]["lease_token"]
            .as_str()
            .expect("lease token")
            .to_owned()
    } else {
        String::new()
    };

    Fixture {
        dir: repo.dir,
        candidate: repo.candidate,
        base: repo.base,
        commit: repo.head,
        job,
        token,
    }
}

/// Store the persisted graph of both revisions, as an indexed repository has it.
///
/// Related history must not depend on these rows, so a test that stores them
/// proves the gate and the selection are not read from the index.
fn store_graphs(fixture: &Fixture) {
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    for revision in [&fixture.base, &fixture.commit] {
        let sources =
            read_committed_sources(repo, revision, &["ts"]).expect("read committed sources");
        let graph = StructuralGraph::from_sources(&sources).expect("index the revision");
        database
            .store_graph(repo, &graph)
            .expect("store the revision graph");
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
    related_with(fixture, &fixture.token)
}

fn related_with(fixture: &Fixture, token: &str) -> Output {
    run(
        fixture.dir.path(),
        &[
            "job",
            "related",
            "--job",
            &fixture.job,
            "--lease-token",
            token,
            "--json",
        ],
    )
}

fn analysis_with(fixture: &Fixture, token: &str, payload: &Path) -> Output {
    run(
        fixture.dir.path(),
        &[
            "job",
            "analysis",
            "--job",
            &fixture.job,
            "--lease-token",
            token,
            "--file",
            payload.to_str().expect("payload path is UTF-8"),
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

/// The commit string one stored job holds.
fn stored_commit(database: &Path, job: &str) -> String {
    let connection = rusqlite::Connection::open(database).expect("open the store directly");
    connection
        .query_row("SELECT commit_sha FROM jobs WHERE id = ?1", [job], |row| {
            row.get(0)
        })
        .expect("read the stored job commit")
}

/// The deduplication keys of one related report, sorted.
fn related_keys(output: &Output) -> Vec<String> {
    let body = envelope(output);
    let mut keys: Vec<String> = body["data"]["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .map(|finding| {
            finding["deduplication_key"]
                .as_str()
                .expect("finding key")
                .to_owned()
        })
        .collect();
    keys.sort();
    keys
}

fn count(database: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(database).expect("open the store directly");
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

/// Every file the store keeps for one database, by name, with its bytes.
fn store_files(database: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    for candidate in [
        database.to_path_buf(),
        PathBuf::from(format!("{}-wal", database.display())),
        PathBuf::from(format!("{}-shm", database.display())),
    ] {
        if candidate.exists() {
            files.insert(
                candidate.display().to_string(),
                fs::read(&candidate).expect("read the store file"),
            );
        }
    }
    files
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
    assert_eq!(body["data"]["attempt"], 1);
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

#[test]
fn a_replacement_claimant_cannot_inherit_the_unlock() {
    let fixture = unclaimed_fixture("review.security");
    let repo = fixture.dir.path();
    store_graphs(&fixture);
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);

    let first = run(repo, &["job", "claim", "--lease-seconds", "2", "--json"]);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let first_token = envelope(&first)["data"]["lease_token"]
        .as_str()
        .expect("lease token")
        .to_owned();
    let analysis = analysis_with(&fixture, &first_token, &payload_file(&fixture, "passed"));
    assert_eq!(analysis.status.code(), Some(0), "{}", stderr(&analysis));
    assert_eq!(envelope(&analysis)["data"]["attempt"], 1);

    // The two-second lease ends, and the next claimant takes the same job.
    std::thread::sleep(std::time::Duration::from_secs(3));
    let second = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    let second = envelope(&second);
    let second_token = second["data"]["lease_token"]
        .as_str()
        .expect("lease token")
        .to_owned();
    assert_eq!(second["data"]["job"]["id"], fixture.job);
    assert_eq!(second["data"]["job"]["attempts"], 2);

    // The replacement has not recorded its own analysis: history stays locked.
    let output = related_with(&fixture, &second_token);
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "analysis_not_recorded");
    assert!(!stdout(&output).contains(&second_token));

    let database = database_path(&fixture);
    assert_eq!(
        violation_rows(&database),
        vec![(
            fixture.job.clone(),
            "rg_related".to_owned(),
            "analysis_not_recorded".to_owned()
        )],
        "the replacement's refused query is the one new violation"
    );

    // The previous claim's token is refused and writes nothing.
    let output = related_with(&fixture, &first_token);
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    assert_eq!(
        envelope(&output)["error"]["kind"],
        "runtime_failure",
        "the previous token is not the lock failure"
    );
    assert_eq!(violation_rows(&database).len(), 1);
}

#[test]
fn a_missing_store_is_refused_without_creating_one() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
    commit(repo, "base");
    let payload = dir.path().join("analysis.json");
    fs::write(
        &payload,
        json!({
            "checks": [{ "id": "security/authorization", "status": "passed" }],
            "findings": [],
        })
        .to_string(),
    )
    .expect("write the analysis payload");
    let database_path =
        reviewgraph_storage::database_path(repo).expect("resolve the database path");
    let store_directory =
        reviewgraph_storage::store_directory(repo).expect("resolve the store directory");
    assert!(!database_path.exists());

    let analysis = run(
        repo,
        &[
            "job",
            "analysis",
            "--job",
            "00000000-0000-4000-8000-000000000000",
            "--lease-token",
            "not-a-token",
            "--file",
            payload.to_str().expect("payload path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(analysis.status.code(), Some(5), "{}", stderr(&analysis));
    assert_eq!(envelope(&analysis)["ok"], false);
    assert!(
        !database_path.exists() && !store_directory.exists(),
        "a refused analysis creates no store"
    );

    let related = run(
        repo,
        &[
            "job",
            "related",
            "--job",
            "00000000-0000-4000-8000-000000000000",
            "--lease-token",
            "not-a-token",
            "--json",
        ],
    );
    assert_eq!(related.status.code(), Some(5), "{}", stderr(&related));
    assert_eq!(envelope(&related)["ok"], false);
    assert!(
        !database_path.exists() && !store_directory.exists(),
        "a refused related query creates no store"
    );
}

#[test]
fn a_refusal_on_an_initialized_store_leaves_it_byte_identical() {
    let fixture = fixture("review.security");
    let database = database_path(&fixture);
    let before = store_files(&database);

    let unknown = run(
        fixture.dir.path(),
        &[
            "job",
            "analysis",
            "--job",
            "00000000-0000-4000-8000-000000000000",
            "--lease-token",
            "not-a-token",
            "--file",
            payload_file(&fixture, "passed")
                .to_str()
                .expect("payload path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(unknown.status.code(), Some(5), "{}", stderr(&unknown));
    assert_eq!(envelope(&unknown)["ok"], false);
    assert_eq!(
        store_files(&database),
        before,
        "an unknown job writes nothing"
    );

    let wrong_token = related_with(&fixture, "not-the-token");
    assert_eq!(
        wrong_token.status.code(),
        Some(5),
        "{}",
        stderr(&wrong_token)
    );
    assert_eq!(
        store_files(&database),
        before,
        "a refused related query with no live lease writes nothing"
    );
    assert_eq!(violation_rows(&database).len(), 0);
}

#[test]
fn a_commit_git_cannot_read_is_a_runtime_failure_not_a_skip() {
    let fixture = fixture("review.security");
    let output = analysis(&fixture, &payload_file(&fixture, "passed"));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let database = database_path(&fixture);
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    connection
        .execute(
            "UPDATE jobs SET commit_sha = ?1 WHERE id = ?2",
            rusqlite::params!["0000000000000000000000000000000000000001", fixture.job],
        )
        .expect("point the job at a commit Git does not have");
    drop(connection);

    let output = related(&fixture);
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "runtime_failure");
}

#[test]
fn a_symbolic_commit_is_pinned_when_the_job_is_submitted() {
    let fixture = unclaimed_symbolic_fixture("review.security");
    let repo = fixture.dir.path();
    let database = database_path(&fixture);

    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(claimed.status.code(), Some(0), "{}", stderr(&claimed));
    let token = envelope(&claimed)["data"]["lease_token"]
        .as_str()
        .expect("lease token")
        .to_owned();
    let analysis = analysis_with(&fixture, &token, &payload_file(&fixture, "passed"));
    assert_eq!(analysis.status.code(), Some(0), "{}", stderr(&analysis));

    findings(
        &fixture,
        &[
            ("changed-target", "src/api.ts", "target"),
            ("unrelated-loose", "src/loose.ts", "loose"),
        ],
    );
    let first = related_with(&fixture, &token);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    assert_eq!(related_keys(&first), ["changed-target"]);

    // Another commit moves HEAD and changes a symbol this job never reviewed.
    write(
        repo,
        "src/loose.ts",
        "export function loose() { return 4; }\n",
    );
    let moved = commit(repo, "unrelated change");
    assert_ne!(moved, fixture.commit);
    assert_eq!(
        git(repo, &["rev-parse", "HEAD"]).trim(),
        moved,
        "HEAD now names the newer commit"
    );

    let second = related_with(&fixture, &token);
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    assert_eq!(
        related_keys(&second),
        related_keys(&first),
        "the same job, commit and analysis answer the same after HEAD moves"
    );
    assert_eq!(
        stored_commit(&database, &fixture.job),
        fixture.commit,
        "the job stores the full commit id, not the ref it was submitted as, and a query never rewrites it"
    );
}

#[test]
fn a_symbolic_ref_and_its_commit_id_are_one_job() {
    let repo = repository();
    let symbolic = repo.submit("review.security", "HEAD");
    assert_eq!(symbolic.status.code(), Some(0), "{}", stderr(&symbolic));
    let symbolic = envelope(&symbolic);
    let id = symbolic["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    assert_eq!(symbolic["data"]["duplicate"], false);
    assert_eq!(symbolic["data"]["job"]["commit"], repo.head);

    let explicit = repo.submit("review.security", &repo.head);
    assert_eq!(explicit.status.code(), Some(0), "{}", stderr(&explicit));
    let explicit = envelope(&explicit);
    assert_eq!(
        explicit["data"]["job"]["id"].as_str(),
        Some(id.as_str()),
        "the full id names the job `HEAD` already submitted"
    );
    assert_eq!(explicit["data"]["duplicate"], true);
    assert_eq!(count(&database_path_of(&repo), "jobs"), 1);
}

#[test]
fn an_unresolvable_revision_is_refused_without_writing() {
    let repo = repository();
    let database = database_path_of(&repo);
    let before = store_files(&database);

    let output = repo.submit("review.security", "does-not-exist");
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert_eq!(envelope(&output)["error"]["kind"], "invalid_usage");
    assert_eq!(
        store_files(&database),
        before,
        "a refused submission writes nothing"
    );
    assert_eq!(count(&database, "jobs"), 0);
}

#[test]
fn a_stored_symbolic_commit_is_refused_with_a_stable_kind() {
    let fixture = fixture("review.security");
    let database = database_path(&fixture);
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    connection
        .execute(
            "UPDATE jobs SET commit_sha = 'HEAD' WHERE id = ?1",
            [&fixture.job],
        )
        .expect("store a symbolic commit as an older build did");
    drop(connection);
    let before = store_files(&database);

    let analysis = analysis(&fixture, &payload_file(&fixture, "passed"));
    assert_eq!(analysis.status.code(), Some(5), "{}", stderr(&analysis));
    let body = envelope(&analysis);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "job_commit_not_pinned");
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(message.contains("pinned"), "{message}");
    assert_eq!(count(&database, "analyses"), 0);

    let related = related(&fixture);
    assert_eq!(related.status.code(), Some(5), "{}", stderr(&related));
    let body = envelope(&related);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "job_commit_not_pinned");
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(message.contains("pinned"), "{message}");
    assert_eq!(count(&database, "protocol_violations"), 0);

    assert_eq!(stored_commit(&database, &fixture.job), "HEAD");
    assert_eq!(
        store_files(&database),
        before,
        "neither refusal rewrites the rows it refused to use"
    );
}

/// The database path of a repository built without a job.
fn database_path_of(repo: &Repo) -> PathBuf {
    reviewgraph_storage::database_path(repo.path()).expect("resolve the database path")
}
