//! End-to-end behaviour of `reviewgraph job reconcile` and `job transitions`:
//! the daemon-side half of FR-27 step 3 and 4.
//!
//! Every fixture is a real Git repository whose committed base and head are what
//! the related selection is computed from, so a proposal is validated against the
//! same engine rule the reviewer was answered with, never a stub.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use reviewgraph_core::reconcile::NOT_RELATED_REASON;
use reviewgraph_core::reconcile::symbol_id;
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

/// The base revision: `target` changes at the head, `other` does not.
const API_BASE: &str =
    "export function target() { return 1; }\nexport function other() { return 2; }\n";
/// The reviewed head: only `target`'s own definition text changes.
const API_HEAD: &str =
    "export function target() { return 9; }\nexport function other() { return 2; }\n";
/// A definition no changed symbol reaches.
const LOOSE: &str = "export function loose() { return 3; }\n";

/// A repository with a candidate, a committed base and head, and a claimed job.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: String,
    commit: String,
    job: String,
    token: String,
}

impl Fixture {
    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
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
            "review.security",
            "--json",
        ],
    );
    assert_eq!(submitted.status.code(), Some(0), "{}", stderr(&submitted));
    let job = envelope(&submitted)["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let token = claim(repo, 300);

    Fixture {
        dir,
        candidate,
        commit: head,
        job,
        token,
    }
}

fn claim(repo: &Path, lease_seconds: u64) -> String {
    let claimed = run(
        repo,
        &[
            "job",
            "claim",
            "--lease-seconds",
            &lease_seconds.to_string(),
            "--json",
        ],
    );
    assert_eq!(claimed.status.code(), Some(0), "{}", stderr(&claimed));
    envelope(&claimed)["data"]["lease_token"]
        .as_str()
        .expect("lease token")
        .to_owned()
}

fn analysis_payload(fixture: &Fixture) -> PathBuf {
    let path = fixture.path().join("analysis.json");
    fs::write(
        &path,
        json!({
            "checks": [{ "id": "security/authorization", "status": "passed" }],
            "findings": [],
        })
        .to_string(),
    )
    .expect("write the analysis payload");
    path
}

fn analysis(fixture: &Fixture, token: &str) -> Output {
    run(
        fixture.path(),
        &[
            "job",
            "analysis",
            "--job",
            &fixture.job,
            "--lease-token",
            token,
            "--file",
            analysis_payload(fixture).to_str().expect("path is UTF-8"),
            "--json",
        ],
    )
}

fn related(fixture: &Fixture, token: &str) -> Output {
    run(
        fixture.path(),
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

/// Read the history, as a reviewer must before it may propose anything.
fn read_history(fixture: &Fixture) -> Output {
    let recorded = analysis(fixture, &fixture.token);
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    let related = related(fixture, &fixture.token);
    assert_eq!(related.status.code(), Some(0), "{}", stderr(&related));
    related
}

/// Write a submission document beside the repository and reconcile with it.
fn reconcile(fixture: &Fixture, token: &str, document: &Value) -> Output {
    let path = fixture.path().join("submission.json");
    fs::write(&path, document.to_string()).expect("write the submission");
    run(
        fixture.path(),
        &[
            "job",
            "reconcile",
            "--job",
            &fixture.job,
            "--lease-token",
            token,
            "--file",
            path.to_str().expect("path is UTF-8"),
            "--json",
        ],
    )
}

/// One operation on an existing finding.
fn operation(
    kind: &str,
    target: &str,
    fingerprint: &str,
    evidence: &[&str],
    reason: Option<&str>,
) -> Value {
    let mut value = json!({
        "operation": kind,
        "finding": target,
        "fingerprint": fingerprint,
        "evidence_ids": evidence,
    });
    if let Some(reason) = reason {
        value["reason"] = json!(reason);
    }
    value
}

/// A create operation, stating the finding it proposes.
fn create(key: &str, file: &str, symbol: &str, evidence: &[&str]) -> Value {
    json!({
        "operation": "create",
        "deduplication_key": key,
        "check_id": "security/authorization",
        "category": "authorization",
        "severity": "high",
        "confidence": "high",
        "symbol_id": symbol,
        "path": file,
        "line_start": 1,
        "line_end": 2,
        "title": "Missing ownership check",
        "evidence_ids": evidence,
        "causal_explanation": "The sink runs first",
        "suggestion": "Validate ownership",
    })
}

/// Create findings through the store's own entry point.
fn findings(fixture: &Fixture, entries: &[(&str, &str, &str)]) {
    let mut database = Database::open(fixture.path()).expect("open store");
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

/// The finding id behind one related report, by deduplication key.
fn related_finding(output: &Output, key: &str) -> Value {
    envelope(output)["data"]["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .find(|finding| finding["deduplication_key"] == key)
        .unwrap_or_else(|| panic!("no related finding keyed {key}"))
        .clone()
}

/// End the job's lease without waiting for the clock.
fn expire_lease(database: &Path, job: &str) {
    let connection = rusqlite::Connection::open(database).expect("open the store directly");
    connection
        .execute(
            "UPDATE jobs SET lease_expires_at = datetime('now', '-1 second') WHERE id = ?1",
            [job],
        )
        .expect("expire the lease");
}

fn database_path(fixture: &Fixture) -> PathBuf {
    let listed = run(fixture.path(), &["job", "list", "--json"]);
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

/// The outcome of each operation in one reconcile report, in submission order.
fn outcomes(output: &Output) -> Vec<(String, String)> {
    envelope(output)["data"]["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .map(|operation| {
            (
                operation["operation"]
                    .as_str()
                    .expect("operation name")
                    .to_owned(),
                operation["outcome"]
                    .as_str()
                    .expect("operation outcome")
                    .to_owned(),
            )
        })
        .collect()
}

#[test]
fn reconcile_applies_what_holds_and_reports_what_does_not() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let read = read_history(&fixture);
    let target = related_finding(&read, "changed-target");
    let target_id = target["id"].as_str().expect("finding id");
    // The report carries the fingerprint an operation echoes back.
    assert_eq!(target["fingerprint"], "fingerprint-changed-target");

    let output = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "operations": [
                operation(
                    "enrich",
                    "changed-target",
                    "fingerprint-changed-target",
                    &["evidence-1"],
                    None,
                ),
                create("new-key", "src/api.ts", "target", &["evidence-2"]),
                operation(
                    "resolve",
                    "changed-target",
                    "fingerprint-changed-target",
                    &[],
                    Some("the guard is in place now"),
                ),
            ],
        }),
    );

    // A refused proposal is data, not a failure of the submission.
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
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
    assert_eq!(body["ok"], true);
    assert_eq!(body["data"]["job"], fixture.job);
    assert_eq!(body["data"]["commit"], fixture.commit);
    assert_eq!(body["data"]["attempt"], 1);
    assert_eq!(body["data"]["duplicate"], false);
    assert_eq!(
        outcomes(&output),
        [
            ("enrich".to_owned(), "applied".to_owned()),
            ("create".to_owned(), "applied".to_owned()),
            ("resolve".to_owned(), "refused".to_owned()),
        ]
    );
    assert_eq!(
        body["data"]["counts"],
        json!({"applied": 2, "refused": 1, "stale": 0})
    );
    let refused = &body["data"]["operations"][2];
    assert_eq!(refused["rejection_reason"], "missing_evidence");
    assert_eq!(refused["to_state"], "resolved");
    assert_eq!(refused["evidence_ids"], json!([]));
    assert_eq!(refused["reason"], "the guard is in place now");
    assert!(!stdout(&output).contains(&fixture.token));
    assert!(!stderr(&output).contains(&fixture.token));

    // The applied create entered the store at the job's commit, and `job
    // transitions` lists the applied and the refused proposal in order.
    let history = run(
        fixture.path(),
        &["job", "transitions", "--finding", target_id, "--json"],
    );
    assert_eq!(history.status.code(), Some(0), "{}", stderr(&history));
    let history = envelope(&history);
    assert_eq!(history["data"]["finding"], target_id);
    let listed = history["data"]["transitions"]
        .as_array()
        .expect("transitions");
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed[0]["operation"], "enrich");
    assert_eq!(listed[0]["outcome"], "applied");
    assert_eq!(listed[0]["evidence_ids"], json!(["evidence-1"]));
    assert_eq!(listed[0]["from_state"], "open");
    assert_eq!(listed[0]["to_state"], "open");
    assert_eq!(listed[1]["operation"], "resolve");
    assert_eq!(listed[1]["outcome"], "refused");
    assert_eq!(listed[1]["reason"], "the guard is in place now");
    assert_eq!(listed[1]["commit"], fixture.commit);

    // The same history answers to the deduplication key.
    let by_key = run(
        fixture.path(),
        &[
            "job",
            "transitions",
            "--finding",
            "changed-target",
            "--json",
        ],
    );
    assert_eq!(by_key.status.code(), Some(0), "{}", stderr(&by_key));
    assert_eq!(
        envelope(&by_key)["data"]["transitions"],
        history["data"]["transitions"]
    );
}

#[test]
fn a_stale_result_is_reported_as_stale_and_kept_in_the_history() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let read = read_history(&fixture);
    let target_id = related_finding(&read, "changed-target")["id"]
        .as_str()
        .expect("finding id")
        .to_owned();
    let first = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "operations": [operation(
                "enrich",
                "changed-target",
                "fingerprint-changed-target",
                &["evidence-1"],
                None,
            )],
        }),
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    // The enrichment moved the fingerprint; a fresh read shows what a reviewer
    // arriving now would be given.
    let after = related(&fixture, &fixture.token);
    assert_eq!(after.status.code(), Some(0), "{}", stderr(&after));
    let newer = related_finding(&after, "changed-target")["fingerprint"]
        .as_str()
        .expect("the fingerprint after the enrichment")
        .to_owned();

    // A second claim reads the history again and then replays the resolve it
    // judged before the enrichment landed.
    expire_lease(&database_path(&fixture), &fixture.job);
    let token = claim(fixture.path(), 300);
    assert_eq!(analysis(&fixture, &token).status.code(), Some(0));
    assert_eq!(related(&fixture, &token).status.code(), Some(0));
    let delayed = reconcile(
        &fixture,
        &token,
        &json!({
            "verdict": "passed",
            "operations": [operation(
                "resolve",
                "changed-target",
                "fingerprint-changed-target",
                &["evidence-2"],
                Some("the guard is in place now"),
            )],
        }),
    );
    assert_eq!(delayed.status.code(), Some(0), "{}", stderr(&delayed));
    let body = envelope(&delayed);
    assert_eq!(
        body["data"]["counts"],
        json!({"applied": 0, "refused": 0, "stale": 1})
    );
    let stale = &body["data"]["operations"][0];
    assert_eq!(stale["outcome"], "stale");
    assert_eq!(stale["rejection_reason"], "stale");
    assert_eq!(stale["fingerprint_seen"], "fingerprint-changed-target");
    assert_eq!(stale["fingerprint_current"], newer);

    // It stays in the history and the newer reconciliation is not overwritten.
    let history = run(
        fixture.path(),
        &["job", "transitions", "--finding", &target_id, "--json"],
    );
    assert_eq!(history.status.code(), Some(0), "{}", stderr(&history));
    let listed = envelope(&history)["data"]["transitions"]
        .as_array()
        .expect("transitions")
        .clone();
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed[0]["outcome"], "applied");
    assert_eq!(
        listed[0]["fingerprint_current"],
        "fingerprint-changed-target"
    );
    assert_eq!(listed[1]["outcome"], "stale");
    assert_eq!(listed[1]["fingerprint_current"], newer);
}

#[test]
fn an_operation_outside_the_related_set_is_refused_with_a_recorded_violation() {
    let fixture = fixture();
    findings(
        &fixture,
        &[
            ("changed-target", "src/api.ts", "target"),
            ("unrelated-loose", "src/loose.ts", "loose"),
        ],
    );
    read_history(&fixture);

    let output = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "operations": [operation(
                "retain",
                "unrelated-loose",
                "fingerprint-unrelated-loose",
                &[],
                None,
            )],
        }),
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["data"]["operations"][0]["outcome"], "refused");
    assert_eq!(
        body["data"]["operations"][0]["rejection_reason"],
        NOT_RELATED_REASON
    );

    let listed = run(
        fixture.path(),
        &["job", "violations", "--job", &fixture.job, "--json"],
    );
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    assert_eq!(
        envelope(&listed)["data"]["violations"][0]["tool"],
        "rg_submit"
    );
    assert_eq!(
        envelope(&listed)["data"]["violations"][0]["reason"],
        NOT_RELATED_REASON
    );
}

#[test]
fn an_invalid_submission_is_invalid_usage_and_writes_nothing() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    read_history(&fixture);
    let database = database_path(&fixture);
    let before = count(&database, "reconciliations");

    for document in [
        // An operation outside the seven FR-27 names.
        json!({"verdict": "passed", "operations": [{"operation": "supersede",
            "finding": "changed-target", "fingerprint": "fingerprint-changed-target"}]}),
        // An operation on an existing finding with no fingerprint to validate.
        json!({"verdict": "passed", "operations": [{"operation": "retain",
            "finding": "changed-target"}]}),
        // A field the operation does not accept.
        json!({"verdict": "passed", "operations": [{"operation": "retain",
            "finding": "changed-target", "fingerprint": "f", "surprise": true}]}),
        // Not an object at all.
        json!(["retain"]),
    ] {
        let output = reconcile(&fixture, &fixture.token, &document);
        assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
        let body = envelope(&output);
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"]["kind"], "invalid_usage");
        assert!(!stdout(&output).contains(&fixture.token));
    }
    assert_eq!(count(&database, "reconciliations"), before);
    assert_eq!(count(&database, "finding_transitions"), 0);
}

#[test]
fn reconciliation_needs_the_analysis_and_the_history_read_of_this_claim() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let payload = json!({
        "verdict": "passed",
        "operations": [operation(
            "retain",
            "changed-target",
            "fingerprint-changed-target",
            &[],
            None,
        )],
    });

    let output = reconcile(&fixture, &fixture.token, &payload);
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    assert_eq!(envelope(&output)["error"]["kind"], "analysis_not_recorded");

    let recorded = analysis(&fixture, &fixture.token);
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    let output = reconcile(&fixture, &fixture.token, &payload);
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    assert_eq!(envelope(&output)["error"]["kind"], "related_not_recorded");
    let body = envelope(&output);
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(message.contains(&fixture.job), "{message}");

    // A token nobody minted speaks for no claim.
    assert_eq!(related(&fixture, &fixture.token).status.code(), Some(0));
    let output = reconcile(&fixture, "not-the-token", &payload);
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    assert_eq!(envelope(&output)["error"]["kind"], "runtime_failure");
    assert_eq!(count(&database_path(&fixture), "reconciliations"), 0);
}

#[test]
fn a_reconciled_proposal_changes_the_finding_history_reports() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let read = read_history(&fixture);
    let fingerprint = related_finding(&read, "changed-target")["fingerprint"]
        .as_str()
        .expect("the fingerprint the related report carries")
        .to_owned();

    let output = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "operations": [operation(
                "resolve",
                "changed-target",
                &fingerprint,
                &[&fixture.commit],
                Some("the guard is in place at this commit"),
            )],
        }),
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(
        body["data"]["counts"],
        json!({"applied": 1, "refused": 0, "stale": 0})
    );
    assert_eq!(body["data"]["operations"][0]["outcome"], "applied");
    assert_eq!(body["data"]["operations"][0]["from_state"], "open");
    assert_eq!(body["data"]["operations"][0]["to_state"], "resolved");
    assert_eq!(
        body["data"]["operations"][0]["evidence_ids"],
        json!([fixture.commit])
    );
}

#[test]
fn a_missing_store_is_refused_without_creating_one() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
    commit(repo, "base");
    let database = reviewgraph_storage::database_path(repo).expect("resolve the database path");
    let store = reviewgraph_storage::store_directory(repo).expect("resolve the store directory");
    assert!(!database.exists());

    let path = dir.path().join("submission.json");
    fs::write(&path, json!({"verdict": "passed"}).to_string()).expect("write the submission");
    let output = run(
        repo,
        &[
            "job",
            "reconcile",
            "--job",
            "00000000-0000-4000-8000-000000000000",
            "--lease-token",
            "not-a-token",
            "--file",
            path.to_str().expect("path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    assert_eq!(envelope(&output)["ok"], false);
    assert!(
        !database.exists() && !store.exists(),
        "a refused reconciliation creates no store"
    );

    let history = run(
        repo,
        &[
            "job",
            "transitions",
            "--finding",
            "00000000-0000-4000-8000-000000000000",
            "--json",
        ],
    );
    assert_eq!(history.status.code(), Some(5), "{}", stderr(&history));
    assert_eq!(envelope(&history)["ok"], false);
    assert!(
        !database.exists() && !store.exists(),
        "a refused history query creates no store"
    );
}

#[test]
fn related_still_reports_the_selection_it_reported_before() {
    // The related report gained the `fingerprint` an operation echoes. Everything
    // else it reported it must still report, unchanged.
    let fixture = fixture();
    findings(
        &fixture,
        &[
            ("changed-target", "src/api.ts", "target"),
            ("unrelated-loose", "src/loose.ts", "loose"),
        ],
    );
    let first = read_history(&fixture);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let body = envelope(&first);
    assert_eq!(body["data"]["reconciliation"], "applied");
    let listed = body["data"]["findings"].as_array().expect("findings");
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["deduplication_key"], "changed-target");
    assert_eq!(listed[0]["state"], "open");
    assert_eq!(listed[0]["title"], "changed-target finding");
    assert_eq!(listed[0]["detail"], "evidence for changed-target");
    assert_eq!(listed[0]["symbols"], json!(["src/api.ts#target"]));
    assert_eq!(
        listed[0]["evidence_fingerprint"],
        "fingerprint-changed-target"
    );
    assert_eq!(listed[0]["first_seen_commit"], fixture.commit);
    assert!(
        !stdout(&first).contains(&fixture.token),
        "a report never carries the lease token"
    );

    // Reading again reports exactly the same selection.
    let second = related(&fixture, &fixture.token);
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    assert_eq!(envelope(&second)["data"], body["data"]);
}
