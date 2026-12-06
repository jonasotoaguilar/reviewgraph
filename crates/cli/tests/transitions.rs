//! End-to-end behaviour of `reviewgraph job reconcile` and `job transitions`:
//! the daemon-side half of FR-27 step 3 and 4.
//!
//! Every fixture is a real Git repository whose committed base and head are what
//! the related selection is computed from, so a proposal is validated against the
//! same engine rule the reviewer was answered with, never a stub. A fingerprint a
//! test echoes is always one the related report showed: nothing here computes what
//! only the store owns.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use reviewgraph_core::reconcile::FINDING_NOT_SHOWN_REASON;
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
    base: String,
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
        base,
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

/// Submit and claim one more review job for the same commit.
fn another_claim(fixture: &Fixture, kind: &str) -> (String, String) {
    let submitted = run(
        fixture.path(),
        &[
            "job",
            "submit",
            "--candidate",
            &fixture.candidate,
            "--commit",
            &fixture.commit,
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
    (job, claim(fixture.path(), 300))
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

fn analysis(fixture: &Fixture, job: &str, token: &str) -> Output {
    run(
        fixture.path(),
        &[
            "job",
            "analysis",
            "--job",
            job,
            "--lease-token",
            token,
            "--file",
            analysis_payload(fixture).to_str().expect("path is UTF-8"),
            "--json",
        ],
    )
}

fn related(fixture: &Fixture, job: &str, token: &str) -> Output {
    run(
        fixture.path(),
        &[
            "job",
            "related",
            "--job",
            job,
            "--lease-token",
            token,
            "--json",
        ],
    )
}

/// Read the history, as a reviewer must before it may propose anything.
fn read_history(fixture: &Fixture, job: &str, token: &str) -> Value {
    let recorded = analysis(fixture, job, token);
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    let related = related(fixture, job, token);
    assert_eq!(related.status.code(), Some(0), "{}", stderr(&related));
    envelope(&related)
}

/// The fingerprint one related report showed for the finding keyed `key`.
fn fingerprint_of(related: &Value, key: &str) -> String {
    related["data"]["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .find(|finding| finding["deduplication_key"] == key)
        .unwrap_or_else(|| panic!("no related finding keyed `{key}`"))["fingerprint"]
        .as_str()
        .expect("the related report carries the fingerprint")
        .to_owned()
}

/// Write a submission document beside the repository and reconcile with it.
fn reconcile(fixture: &Fixture, token: &str, document: &Value) -> Output {
    reconcile_for(fixture, &fixture.job, token, document)
}

fn reconcile_for(fixture: &Fixture, job: &str, token: &str, document: &Value) -> Output {
    let path = fixture.path().join("submission.json");
    fs::write(&path, document.to_string()).expect("write the submission");
    run(
        fixture.path(),
        &[
            "job",
            "reconcile",
            "--job",
            job,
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
                first_seen_commit: &fixture.base,
                evidence_fingerprint: &fingerprint,
                title: &title,
                detail: &detail,
                symbols: &[&scope],
            })
            .expect("record the finding");
    }
}

/// The finding id behind one related report, by deduplication key.
fn related_finding(output: &Value, key: &str) -> Value {
    output["data"]["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .find(|finding| finding["deduplication_key"] == key)
        .unwrap_or_else(|| panic!("no related finding keyed {key}"))
        .clone()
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
    findings(
        &fixture,
        &[
            ("changed-target", "src/api.ts", "target"),
            ("second-target", "src/api.ts", "target"),
        ],
    );
    let read = read_history(&fixture, &fixture.job, &fixture.token);
    let target = related_finding(&read, "changed-target");
    let target_id = target["id"].as_str().expect("finding id");
    let shown = fingerprint_of(&read, "changed-target");
    let second_shown = fingerprint_of(&read, "second-target");

    let output = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "operations": [
                operation(
                    "enrich",
                    "changed-target",
                    &shown,
                    &["evidence-1"],
                    Some("the sink is reachable twice"),
                ),
                create(
                    "new-key",
                    "src/api.ts",
                    "target",
                    &[
                        "identity-paths",
                        &format!("{}:src/api.ts", fixture.commit),
                    ],
                ),
                operation(
                    "resolve",
                    "second-target",
                    &second_shown,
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
    assert_eq!(refused["claim_attempt"], 1);
    assert!(!stdout(&output).contains(&fixture.token));
    assert!(!stderr(&output).contains(&fixture.token));

    // `job transitions` lists the applied and the refused proposal in order.
    let history = run(
        fixture.path(),
        &["job", "transitions", "--finding", target_id, "--json"],
    );
    assert_eq!(history.status.code(), Some(0), "{}", stderr(&history));
    let history = envelope(&history);
    assert_eq!(history["data"]["selector"], "finding");
    assert_eq!(history["data"]["target"], target_id);
    let listed = history["data"]["transitions"]
        .as_array()
        .expect("transitions");
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["operation"], "enrich");
    assert_eq!(listed[0]["outcome"], "applied");
    assert_eq!(listed[0]["evidence_ids"], json!(["evidence-1"]));
    assert_eq!(listed[0]["from_state"], "open");
    assert_eq!(listed[0]["to_state"], "open");
    assert_eq!(listed[0]["claim_attempt"], 1);
    assert_eq!(listed[0]["reason"], "the sink is reachable twice");

    // The refused resolve belongs to the finding it named, in its own history.
    let second = related_finding(&read, "second-target");
    let second_history = run(
        fixture.path(),
        &[
            "job",
            "transitions",
            "--finding",
            second["id"].as_str().expect("finding id"),
            "--json",
        ],
    );
    assert_eq!(
        second_history.status.code(),
        Some(0),
        "{}",
        stderr(&second_history)
    );
    let listed = envelope(&second_history)["data"]["transitions"]
        .as_array()
        .expect("transitions")
        .clone();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["operation"], "resolve");
    assert_eq!(listed[0]["outcome"], "refused");
    assert_eq!(listed[0]["reason"], "the guard is in place now");
    assert_eq!(listed[0]["commit"], fixture.commit);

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
    // Two lenses review the same commit, so both can be shown the finding before
    // either reconciles.
    let (first_job, first_token) = another_claim(&fixture, "review.correctness");
    let read = read_history(&fixture, &first_job, &first_token);
    let target_id = related_finding(&read, "changed-target")["id"]
        .as_str()
        .expect("finding id")
        .to_owned();
    let shown = fingerprint_of(&read, "changed-target");
    let (delayed_job, delayed_token) = another_claim(&fixture, "review.resilience");
    let delayed_read = read_history(&fixture, &delayed_job, &delayed_token);
    assert_eq!(fingerprint_of(&delayed_read, "changed-target"), shown);

    let first = reconcile_for(
        &fixture,
        &first_job,
        &first_token,
        &json!({
            "verdict": "passed",
            "operations": [operation(
                "enrich",
                "changed-target",
                &shown,
                &["evidence-1"],
                Some("the sink is reachable twice"),
            )],
        }),
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    // The enrichment moved the fingerprint; a fresh read shows what a reviewer
    // arriving now would be given.
    let after = read_history(&fixture, &first_job, &first_token);
    let newer = fingerprint_of(&after, "changed-target");
    assert_ne!(newer, shown);

    let delayed = reconcile_for(
        &fixture,
        &delayed_job,
        &delayed_token,
        &json!({
            "verdict": "passed",
            "operations": [operation(
                "resolve",
                "changed-target",
                &shown,
                &[&fixture.commit],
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
    assert_eq!(stale["fingerprint_seen"], shown);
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
    assert_eq!(listed[0]["claim_attempt"], 1);
    assert_eq!(listed[1]["outcome"], "stale");
    assert_eq!(listed[1]["fingerprint_current"], newer);
    assert_eq!(listed[1]["claim_attempt"], 1);
}

#[test]
fn an_operation_outside_the_shown_snapshot_is_refused_with_a_recorded_violation() {
    let fixture = fixture();
    findings(
        &fixture,
        &[
            ("changed-target", "src/api.ts", "target"),
            ("unrelated-loose", "src/loose.ts", "loose"),
        ],
    );
    read_history(&fixture, &fixture.job, &fixture.token);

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
        format!("{FINDING_NOT_SHOWN_REASON}:unrelated-loose")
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
        FINDING_NOT_SHOWN_REASON
    );
}

#[test]
fn an_invalid_submission_is_invalid_usage_and_writes_nothing() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let read = read_history(&fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "changed-target");
    let database = database_path(&fixture);
    let before = count(&database, "reconciliations");

    for document in [
        // An operation outside the seven FR-27 names.
        json!({"verdict": "passed", "operations": [{"operation": "supersede",
            "finding": "changed-target", "fingerprint": shown}]}),
        // An operation on an existing finding with no fingerprint to validate.
        json!({"verdict": "passed", "operations": [{"operation": "retain",
            "finding": "changed-target"}]}),
        // A field the operation does not accept.
        json!({"verdict": "passed", "operations": [{"operation": "retain",
            "finding": "changed-target", "fingerprint": shown, "surprise": true}]}),
        // Enrichment fields belong to `enrich` alone.
        json!({"verdict": "passed", "operations": [{"operation": "retain",
            "finding": "changed-target", "fingerprint": shown, "detail": "a detail"}]}),
        // A symbol scope is `{file}#{name}`.
        json!({"verdict": "passed", "operations": [{"operation": "enrich",
            "finding": "changed-target", "fingerprint": shown, "symbols": ["src/api.ts"]}]}),
        // One finding, two operations.
        json!({"verdict": "passed", "operations": [
            {"operation": "retain", "finding": "changed-target", "fingerprint": shown},
            {"operation": "enrich", "finding": "changed-target", "fingerprint": shown,
             "evidence_ids": ["evidence-1"], "reason": "more evidence"},
        ]}),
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
fn a_top_level_commit_or_job_id_that_disagrees_is_invalid_usage() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let read = read_history(&fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "changed-target");
    let database = database_path(&fixture);

    for (field, value) in [
        (
            "commit",
            "0000000000000000000000000000000000000000".to_owned(),
        ),
        ("job_id", "00000000-0000-4000-8000-000000000000".to_owned()),
    ] {
        let mut document = json!({
            "verdict": "passed",
            "operations": [operation("retain", "changed-target", &shown, &[], None)],
        });
        document[field] = json!(value);
        let output = reconcile(&fixture, &fixture.token, &document);
        assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
        let body = envelope(&output);
        assert_eq!(body["error"]["kind"], "invalid_usage");
        let message = body["error"]["message"].as_str().expect("message");
        assert!(message.contains(field), "{message}");
    }
    assert_eq!(count(&database, "reconciliations"), 0);
    assert_eq!(count(&database, "finding_transitions"), 0);

    // Repeating the claim's own values is accepted.
    let accepted = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "job_id": fixture.job,
            "commit": fixture.commit,
            "operations": [operation("retain", "changed-target", &shown, &[], None)],
        }),
    );
    assert_eq!(accepted.status.code(), Some(0), "{}", stderr(&accepted));
    assert_eq!(envelope(&accepted)["data"]["counts"]["applied"], 1);
}

#[test]
fn one_finding_named_twice_by_key_and_identifier_is_invalid_usage() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let read = read_history(&fixture, &fixture.job, &fixture.token);
    let target_id = related_finding(&read, "changed-target")["id"]
        .as_str()
        .expect("finding id")
        .to_owned();
    let shown = fingerprint_of(&read, "changed-target");
    let database = database_path(&fixture);

    let output = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "operations": [
                operation("retain", "changed-target", &shown, &[], None),
                operation("retain", &target_id, &shown, &[], None),
            ],
        }),
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let message = body["error"]["message"].as_str().expect("message");
    assert!(message.contains(&target_id), "{message}");
    assert_eq!(count(&database, "reconciliations"), 0);
    assert_eq!(count(&database, "finding_transitions"), 0);
}

#[test]
fn reconcile_applies_an_enrichment_of_detail_symbols_and_impact() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let read = read_history(&fixture, &fixture.job, &fixture.token);
    let target_id = related_finding(&read, "changed-target")["id"]
        .as_str()
        .expect("finding id")
        .to_owned();
    let shown = fingerprint_of(&read, "changed-target");

    let output = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "operations": [{
                "operation": "enrich",
                "finding": "changed-target",
                "fingerprint": shown,
                "evidence_ids": ["evidence-1"],
                "reason": "the sink is reachable twice",
                "detail": "the second call skips the guard",
                "symbols": [symbol_id("src/loose.ts", "loose")],
                "impact": "external callers only",
            }],
        }),
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["data"]["operations"][0]["outcome"], "applied");

    let database = database_path(&fixture);
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    let detail: String = connection
        .query_row(
            "SELECT detail FROM findings WHERE id = ?1",
            [&target_id],
            |row| row.get(0),
        )
        .expect("read the finding detail");
    assert!(
        detail.contains("the second call skips the guard"),
        "{detail}"
    );
    assert!(detail.contains("external callers only"), "{detail}");
    let symbols: Vec<String> = connection
        .prepare("SELECT symbol_id FROM finding_symbols WHERE finding_id = ?1 ORDER BY position")
        .expect("prepare the symbol query")
        .query_map([&target_id], |row| row.get(0))
        .expect("query the symbols")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the symbols");
    assert_eq!(
        symbols,
        [
            symbol_id("src/api.ts", "target"),
            symbol_id("src/loose.ts", "loose")
        ]
    );
}

#[test]
fn job_transitions_lists_every_proposal_of_a_job_and_of_a_key() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let read = read_history(&fixture, &fixture.job, &fixture.token);
    let target_id = related_finding(&read, "changed-target")["id"]
        .as_str()
        .expect("finding id")
        .to_owned();
    let shown = fingerprint_of(&read, "changed-target");
    // One enrich that applies and one create the candidate already has: the
    // refused create names no finding, so only the job's history lists it.
    let output = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "operations": [
                operation(
                    "enrich",
                    "changed-target",
                    &shown,
                    &["evidence-1"],
                    Some("the sink is reachable twice"),
                ),
                create("changed-target", "src/api.ts", "target", &[&fixture.commit]),
            ],
        }),
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    let by_job = run(
        fixture.path(),
        &["job", "transitions", "--job", &fixture.job, "--json"],
    );
    assert_eq!(by_job.status.code(), Some(0), "{}", stderr(&by_job));
    let body = envelope(&by_job);
    assert_eq!(body["data"]["selector"], "job");
    assert_eq!(body["data"]["target"], fixture.job);
    let listed = body["data"]["transitions"].as_array().expect("transitions");
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed[0]["operation"], "enrich");
    assert_eq!(listed[1]["operation"], "create");
    assert_eq!(listed[1]["outcome"], "refused");
    assert_eq!(listed[1]["finding_id"], Value::Null);
    assert_eq!(listed[1]["duplicate_of"], target_id);
    assert_eq!(listed[1]["claim_attempt"], 1);

    let by_key = run(
        fixture.path(),
        &["job", "transitions", "--key", "changed-target", "--json"],
    );
    assert_eq!(by_key.status.code(), Some(0), "{}", stderr(&by_key));
    let body = envelope(&by_key);
    assert_eq!(body["data"]["selector"], "key");
    assert_eq!(body["data"]["target"], "changed-target");
    assert_eq!(
        body["data"]["transitions"]
            .as_array()
            .expect("transitions")
            .len(),
        1,
        "the finding's own history holds the enrich and not the refused create"
    );

    // An identifier that names no finding is an empty history, not an error.
    let unknown = run(
        fixture.path(),
        &[
            "job",
            "transitions",
            "--finding",
            "no-such-finding",
            "--json",
        ],
    );
    assert_eq!(unknown.status.code(), Some(0), "{}", stderr(&unknown));
    assert_eq!(envelope(&unknown)["data"]["transitions"], json!([]));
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

    let recorded = analysis(&fixture, &fixture.job, &fixture.token);
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    let output = reconcile(&fixture, &fixture.token, &payload);
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    assert_eq!(envelope(&output)["error"]["kind"], "related_not_recorded");
    let body = envelope(&output);
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(message.contains(&fixture.job), "{message}");

    // A token nobody minted speaks for no claim.
    assert_eq!(
        related(&fixture, &fixture.job, &fixture.token)
            .status
            .code(),
        Some(0)
    );
    let output = reconcile(&fixture, "not-the-token", &payload);
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    assert_eq!(envelope(&output)["error"]["kind"], "runtime_failure");
    assert_eq!(count(&database_path(&fixture), "reconciliations"), 0);
}

#[test]
fn a_reconciled_proposal_changes_the_finding_history_reports() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let read = read_history(&fixture, &fixture.job, &fixture.token);
    let fingerprint = fingerprint_of(&read, "changed-target");

    let output = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "operations": [operation(
                "resolve",
                "changed-target",
                &fingerprint,
                &[&format!("{}:src/api.ts", fixture.commit)],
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
        json!([format!("{}:src/api.ts", fixture.commit)])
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

    for selector in [["--finding"], ["--job"], ["--key"]] {
        let history = run(
            repo,
            &[
                "job",
                "transitions",
                selector[0],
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
}

#[test]
fn related_reports_every_field_it_reported_before_plus_the_fingerprint() {
    // FR-27 needs the fingerprint, so `job related` reports it beside the
    // evidence fingerprint it always carried. It is the only added field: every
    // other field is byte-identical.
    let fixture = fixture();
    findings(
        &fixture,
        &[
            ("changed-target", "src/api.ts", "target"),
            ("unrelated-loose", "src/loose.ts", "loose"),
        ],
    );
    let first = read_history(&fixture, &fixture.job, &fixture.token);
    assert_eq!(first["data"]["reconciliation"], "applied");
    let listed = first["data"]["findings"].as_array().expect("findings");
    assert_eq!(listed.len(), 1, "{listed:?}");
    let finding = &listed[0];
    assert_eq!(
        keys(finding),
        BTreeSet::from([
            "id",
            "candidate_id",
            "deduplication_key",
            "state",
            "first_seen_commit",
            "evidence_fingerprint",
            "fingerprint",
            "title",
            "detail",
            "symbols",
        ]),
        "the fingerprint is the only added field"
    );
    // Every pre-existing field keeps the value the stored finding carries.
    assert_eq!(finding["deduplication_key"], "changed-target");
    assert_eq!(finding["candidate_id"], fixture.candidate);
    assert_eq!(finding["state"], "open");
    assert_eq!(finding["title"], "changed-target finding");
    assert_eq!(finding["detail"], "evidence for changed-target");
    assert_eq!(finding["symbols"], json!(["src/api.ts#target"]));
    assert_eq!(finding["first_seen_commit"], fixture.base);
    assert_eq!(
        finding["evidence_fingerprint"],
        "fingerprint-changed-target"
    );
    assert_eq!(
        finding["fingerprint"], finding["evidence_fingerprint"],
        "the added field repeats the value the reviewer echoes"
    );

    // Reading again reports exactly the same selection.
    let second = related(&fixture, &fixture.job, &fixture.token);
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    assert_eq!(envelope(&second)["data"], first["data"]);
}

#[test]
fn an_unshown_target_is_refused_without_revealing_the_finding() {
    let fixture = fixture();
    findings(
        &fixture,
        &[
            ("changed-target", "src/api.ts", "target"),
            ("unrelated-loose", "src/loose.ts", "loose"),
        ],
    );
    read_history(&fixture, &fixture.job, &fixture.token);
    let database = database_path(&fixture);
    let hidden = {
        let connection = rusqlite::Connection::open(&database).expect("open the store directly");
        connection
            .query_row(
                "SELECT id FROM findings WHERE deduplication_key = 'unrelated-loose'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("read the finding id")
    };

    let document = json!({
        "verdict": "passed",
        "operations": [operation(
            "retain",
            "unrelated-loose",
            "not-a-shown-fingerprint",
            &[],
            None,
        )],
    });
    let output = reconcile(&fixture, &fixture.token, &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    let refusal = &body["data"]["operations"][0];
    assert_eq!(refusal["outcome"], "refused");
    assert_eq!(
        refusal["rejection_reason"],
        format!("{FINDING_NOT_SHOWN_REASON}:unrelated-loose"),
        "the refusal names the proposal's own identifier"
    );
    for field in [
        "finding_id",
        "from_state",
        "to_state",
        "fingerprint_current",
    ] {
        assert!(
            refusal[field].is_null(),
            "`{field}` is stored state the claim was not shown: {refusal}"
        );
    }
    assert!(
        !stdout(&output).contains(&hidden),
        "the refusal does not hand back the finding's identifier"
    );

    // The same refusal reads the same way in the stored history, and the breach is
    // still recorded as one.
    let history = run(
        fixture.path(),
        &["job", "transitions", "--job", &fixture.job, "--json"],
    );
    assert_eq!(history.status.code(), Some(0), "{}", stderr(&history));
    let row = &envelope(&history)["data"]["transitions"][0];
    assert!(row["finding_id"].is_null());
    assert!(row["from_state"].is_null());
    assert!(row["to_state"].is_null());
    assert!(row["fingerprint_current"].is_null());
    assert_eq!(
        row["rejection_reason"],
        format!("{FINDING_NOT_SHOWN_REASON}:unrelated-loose")
    );
    let violations = run(
        fixture.path(),
        &["job", "violations", "--job", &fixture.job, "--json"],
    );
    assert_eq!(violations.status.code(), Some(0), "{}", stderr(&violations));
    assert_eq!(
        envelope(&violations)["data"]["violations"][0]["reason"],
        FINDING_NOT_SHOWN_REASON
    );

    // The human report says the same and reveals no more than the JSON one.
    let path = fixture.path().join("submission.json");
    fs::write(&path, document.to_string()).expect("write the submission");
    let human = run(
        fixture.path(),
        &[
            "job",
            "reconcile",
            "--job",
            &fixture.job,
            "--lease-token",
            &fixture.token,
            "--file",
            path.to_str().expect("path is UTF-8"),
        ],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    assert!(
        !stdout(&human).contains(&hidden),
        "the human report does not name the finding either: {}",
        stdout(&human)
    );
}

#[test]
fn an_evidence_id_that_could_reach_a_command_line_is_invalid_usage() {
    let fixture = fixture();
    findings(&fixture, &[("changed-target", "src/api.ts", "target")]);
    let read = read_history(&fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "changed-target");
    let database = database_path(&fixture);

    // 140000 characters and a NUL never reach the store, Git or `argv`: the
    // contract refuses them, and nothing is written.
    for evidence in [
        "a".repeat(140000),
        "a".repeat(257),
        format!("{}{}", "a".repeat(8), '\0'),
    ] {
        let document = json!({
            "verdict": "passed",
            "operations": [{
                "operation": "resolve",
                "finding": "changed-target",
                "fingerprint": shown,
                "evidence_ids": [evidence],
                "reason": "the guard is in place",
            }],
        });
        let output = reconcile(&fixture, &fixture.token, &document);
        assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
        let body = envelope(&output);
        assert_eq!(body["error"]["kind"], "invalid_usage");
        let message = body["error"]["message"].as_str().expect("message");
        assert!(
            message.contains("evidence_ids[0]"),
            "the refusal names the field: {message}"
        );
        assert_eq!(count(&database, "reconciliations"), 0);
        assert_eq!(count(&database, "finding_transitions"), 0);
    }

    // A 256-byte id is a citation the contract accepts; closing a finding still
    // needs one the engine can verify, so the operation is refused for that reason
    // rather than for its length.
    let output = reconcile(
        &fixture,
        &fixture.token,
        &json!({
            "verdict": "passed",
            "operations": [{
                "operation": "resolve",
                "finding": "changed-target",
                "fingerprint": shown,
                "evidence_ids": ["a".repeat(256)],
                "reason": "the guard is in place",
            }],
        }),
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["data"]["operations"][0]["outcome"], "refused");
    assert_eq!(
        body["data"]["operations"][0]["rejection_reason"],
        "evidence_not_verifiable"
    );
}

#[test]
fn an_unshown_duplicate_is_refused_without_revealing_the_finding() {
    let fixture = fixture();
    findings(
        &fixture,
        &[
            ("changed-target", "src/api.ts", "target"),
            // Scoped to a file this claim's change never reaches, so the reviewer is
            // not shown it.
            ("hidden-own", "src/loose.ts", "loose"),
        ],
    );
    // A state the create's own proposal never mentions, so its appearance in an
    // output could only come from stored state.
    {
        let database = database_path(&fixture);
        let connection = rusqlite::Connection::open(&database).expect("open the store");
        connection
            .execute(
                "UPDATE findings SET state = 'obsolete' WHERE deduplication_key = 'hidden-own'",
                [],
            )
            .expect("store a distinct state");
    }
    read_history(&fixture, &fixture.job, &fixture.token);
    let database = database_path(&fixture);
    let hidden = {
        let connection = rusqlite::Connection::open(&database).expect("open the store");
        connection
            .query_row(
                "SELECT id FROM findings WHERE deduplication_key = 'hidden-own'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("read the finding id")
    };
    let document = json!({
        "verdict": "passed",
        "operations": [create("hidden-own", "src/loose.ts", "loose", &[&fixture.commit])],
    });

    let output = reconcile(&fixture, &fixture.token, &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    let refusal = &body["data"]["operations"][0];
    assert_eq!(refusal["outcome"], "refused");
    assert_eq!(refusal["rejection_reason"], "duplicate_of:hidden-own");
    assert_eq!(refusal["duplicate_of"], "hidden-own");
    assert!(refusal["finding_id"].is_null());
    assert!(refusal["from_state"].is_null());
    for leaked in [
        &hidden,
        &"fingerprint-hidden-own".to_owned(),
        &"obsolete".to_owned(),
        &symbol_id("src/loose.ts", "loose"),
    ] {
        assert!(
            !stdout(&output).contains(leaked),
            "`{leaked}` is stored state the claim was not shown: {}",
            stdout(&output)
        );
    }
    // Nothing was created for the key.
    assert_eq!(count(&database, "findings"), 2);

    // The human report says the same and reveals no more than the JSON one.
    let path = fixture.path().join("submission.json");
    fs::write(&path, document.to_string()).expect("write the submission");
    let human = run(
        fixture.path(),
        &[
            "job",
            "reconcile",
            "--job",
            &fixture.job,
            "--lease-token",
            &fixture.token,
            "--file",
            path.to_str().expect("path is UTF-8"),
        ],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    for leaked in [
        &hidden,
        &"fingerprint-hidden-own".to_owned(),
        &"obsolete".to_owned(),
    ] {
        assert!(
            !stdout(&human).contains(leaked),
            "the human report reveals no stored state either: {}",
            stdout(&human)
        );
    }
    assert!(
        stdout(&human).contains("duplicate_of:hidden-own"),
        "{}",
        stdout(&human)
    );
}
