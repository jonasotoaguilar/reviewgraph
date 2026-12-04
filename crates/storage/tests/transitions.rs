//! FR-27 step 3 and 4: the daemon validates and applies a reviewer's proposed
//! operations, records every proposal applied or refused, and keeps stale ones as
//! history without letting them overwrite a newer reconciliation.
//!
//! Every fixture is a real Git repository whose two committed revisions are what
//! the related selection is computed from, so a proposal is validated against the
//! same engine rule the reviewer was answered with.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use reviewgraph_core::contract::Document;
use reviewgraph_core::reconcile::{
    DUPLICATE_OF_PREFIX, EVIDENCE_ALREADY_ATTACHED_REASON, EVIDENCE_NOT_AT_COMMIT_REASON,
    INVALID_STATE_REASON, MISSING_EVIDENCE_REASON, MISSING_REASON_REASON, NOT_RELATED_REASON,
    STALE_REASON, UNKNOWN_FINDING_REASON, evidence_fingerprint, symbol_id,
};
use reviewgraph_storage::{
    Candidate, Claim, Database, Error, Finding, Job, NewFinding, OpenCandidate, SCHEMA_VERSION,
    database_path,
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

fn write(repo: &Path, path: &str, contents: &str) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    fs::write(path, contents).expect("write fixture file");
}

/// The base revision: `target` changes at the head, `other` does not.
const API_BASE: &str =
    "export function target() { return 1; }\nexport function other() { return 2; }\n";
/// The reviewed head: only `target`'s own definition text changes.
const API_HEAD: &str =
    "export function target() { return 9; }\nexport function other() { return 2; }\n";
/// A definition no changed symbol reaches.
const LOOSE: &str = "export function loose() { return 3; }\n";

/// A repository with a candidate, a claimed reviewer job and both revisions.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: Candidate,
    head: String,
    job: Job,
    token: String,
}

impl Fixture {
    fn repo(&self) -> &Path {
        self.dir.path()
    }

    fn database(&self) -> Database {
        Database::open(self.repo()).expect("open store")
    }
}

fn fixture() -> Fixture {
    fixture_of("review.security")
}

fn fixture_of(kind: &str) -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
    write(repo, "src/loose.ts", LOOSE);
    let base = commit(repo, "base");

    let mut database = Database::open(repo).expect("open store");
    let candidate = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &base,
                branch: None,
                intent: None,
            },
        )
        .expect("open candidate");
    write(repo, "src/api.ts", API_HEAD);
    let head = commit(repo, "head");
    let submitted = database
        .submit_job(&candidate.id, &head, kind)
        .expect("submit the job");
    let (job, token) = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job")
    {
        Claim::Claimed { job, token } => {
            assert_eq!(job.id, submitted.job.id);
            (job, token)
        }
        other => panic!("expected a claimed job, got {other:?}"),
    };
    Fixture {
        dir,
        candidate,
        head,
        job,
        token,
    }
}

/// A validated `rg_analysis` payload.
fn analysis_payload() -> Document<'static> {
    Document::Object(vec![
        (
            "checks",
            Document::Array(vec![Document::Object(vec![
                ("id", Document::Text("security/authorization")),
                ("status", Document::Text("passed")),
            ])]),
        ),
        ("findings", Document::Array(Vec::new())),
    ])
}

/// One operation on an existing finding.
fn operation<'a>(
    kind: &'a str,
    target: &'a str,
    fingerprint: &'a str,
    evidence: &[&'a str],
    reason: Option<&'a str>,
) -> Document<'a> {
    let mut fields = vec![
        ("operation", Document::Text(kind)),
        ("finding", Document::Text(target)),
        ("fingerprint", Document::Text(fingerprint)),
        (
            "evidence_ids",
            Document::Array(evidence.iter().map(|id| Document::Text(id)).collect()),
        ),
    ];
    if let Some(reason) = reason {
        fields.push(("reason", Document::Text(reason)));
    }
    Document::Object(fields)
}

/// One `create` operation, stating the finding it proposes.
fn create_operation<'a>(
    key: &'a str,
    path: &'a str,
    symbol: &'a str,
    evidence: &[&'a str],
) -> Document<'a> {
    Document::Object(vec![
        ("operation", Document::Text("create")),
        ("deduplication_key", Document::Text(key)),
        ("check_id", Document::Text("security/authorization")),
        ("category", Document::Text("authorization")),
        ("severity", Document::Text("high")),
        ("confidence", Document::Text("high")),
        ("symbol_id", Document::Text(symbol)),
        ("path", Document::Text(path)),
        ("line_start", Document::Number(1.0)),
        ("line_end", Document::Number(2.0)),
        ("title", Document::Text("Missing ownership check")),
        (
            "evidence_ids",
            Document::Array(evidence.iter().map(|id| Document::Text(id)).collect()),
        ),
        ("causal_explanation", Document::Text("The sink runs first")),
        ("suggestion", Document::Text("Validate ownership")),
    ])
}

/// An `rg_submit` payload carrying exactly `operations`.
fn submission<'a>(operations: Vec<Document<'a>>) -> Document<'a> {
    Document::Object(vec![
        ("verdict", Document::Text("passed")),
        ("operations", Document::Array(operations)),
    ])
}

/// Create one finding through the store's own entry point.
fn finding(
    database: &mut Database,
    fixture: &Fixture,
    key: &str,
    state: &str,
    file: &str,
    name: &str,
) -> Finding {
    let scope = symbol_id(file, name);
    let fingerprint = format!("fingerprint-{key}");
    let title = format!("{key} finding");
    let detail = format!("evidence for {key}");
    database
        .record_finding(&NewFinding {
            candidate: &fixture.candidate.id,
            deduplication_key: key,
            state,
            first_seen_commit: &fixture.head,
            evidence_fingerprint: &fingerprint,
            title: &title,
            detail: &detail,
            symbols: &[&scope],
        })
        .expect("record the finding")
}

/// Record the analysis and read the related set, as a reviewer must before it
/// may propose anything.
fn read_history(database: &mut Database, fixture: &Fixture) {
    database
        .record_analysis(&fixture.job.id, &fixture.token, &analysis_payload())
        .expect("record the analysis");
    database
        .related_findings(fixture.repo(), &fixture.job.id, &fixture.token)
        .expect("read the related history");
}

fn count(path: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

fn finding_state(path: &Path, id: &str) -> (String, String) {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(
            "SELECT state, evidence_fingerprint FROM findings WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read the finding row")
}

fn stored_finding(path: &Path, key: &str) -> Finding {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(
            "SELECT id, candidate_id, deduplication_key, state, first_seen_commit,
                    evidence_fingerprint, title, detail
               FROM findings WHERE deduplication_key = ?1",
            [key],
            |row| {
                Ok(Finding {
                    id: row.get(0)?,
                    candidate_id: row.get(1)?,
                    deduplication_key: row.get(2)?,
                    state: row.get(3)?,
                    first_seen_commit: row.get(4)?,
                    evidence_fingerprint: row.get(5)?,
                    title: row.get(6)?,
                    detail: row.get(7)?,
                    symbols: Vec::new(),
                })
            },
        )
        .expect("read the finding")
}

fn violation_rows(path: &Path) -> Vec<(String, String, String)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare("SELECT job_id, tool, reason FROM protocol_violations ORDER BY id")
        .expect("prepare the violation query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the violations")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the violations")
}

/// The evidence attached to one finding, in attachment order.
fn attached_evidence(path: &Path, id: &str) -> Vec<String> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare("SELECT evidence_id FROM finding_evidence WHERE finding_id = ?1 ORDER BY rowid")
        .expect("prepare the evidence query")
        .query_map([id], |row| row.get(0))
        .expect("query the evidence")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the evidence")
}

/// Every row of every table this slice touches, as text, in insertion order.
fn dump(path: &Path) -> Vec<String> {
    let tables = [
        "analyses",
        "reconciliations",
        "finding_transitions",
        "finding_evidence",
        "findings",
        "finding_symbols",
        "protocol_violations",
        "jobs",
        "candidates",
        "repositories",
    ];
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    let mut dump = Vec::new();
    for table in tables {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .expect("prepare the table dump");
        let columns = statement.column_count();
        let mut rows = statement.query([]).expect("query the table");
        while let Some(row) = rows.next().expect("read the row") {
            let mut values = Vec::with_capacity(columns);
            for index in 0..columns {
                values.push(format!("{:?}", row.get_ref(index).expect("read the value")));
            }
            dump.push(format!("{table}: {}", values.join(" | ")));
        }
    }
    dump
}

/// The bytes of the store file and the sidecars SQLite keeps beside it.
fn store_bytes(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    for candidate in [
        path.to_path_buf(),
        PathBuf::from(format!("{}-wal", path.display())),
        PathBuf::from(format!("{}-shm", path.display())),
    ] {
        bytes.extend_from_slice(candidate.display().to_string().as_bytes());
        if candidate.exists() {
            bytes.extend_from_slice(&fs::read(&candidate).expect("read the store file"));
        }
    }
    bytes
}

/// End the job's lease without waiting for the clock.
fn expire_lease(path: &Path, job: &str) {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .execute(
            "UPDATE jobs SET lease_expires_at = datetime('now', '-1 second') WHERE id = ?1",
            [job],
        )
        .expect("expire the lease");
}

/// Claim the same job again, as a later reviewer attempt does.
fn next_claim(database: &mut Database, fixture: &Fixture) -> String {
    expire_lease(database.path(), &fixture.job.id);
    match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job again")
    {
        Claim::Claimed { job, token } => {
            assert_eq!(job.id, fixture.job.id);
            token
        }
        other => panic!("expected a replacement claim, got {other:?}"),
    }
}

#[test]
fn applied_operations_change_their_finding_and_leave_an_unnamed_one_untouched() {
    // S5: a finding no operation names is not transitioned by being absent from
    // the submission.
    let fixture = fixture();
    let mut database = fixture.database();
    let named = finding(
        &mut database,
        &fixture,
        "named",
        "open",
        "src/api.ts",
        "target",
    );
    let untouched = finding(
        &mut database,
        &fixture,
        "untouched",
        "open",
        "src/api.ts",
        "target",
    );
    let before = stored_finding(database.path(), "untouched");
    read_history(&mut database, &fixture);

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                operation(
                    "enrich",
                    "named",
                    "fingerprint-named",
                    &["evidence-1"],
                    None,
                ),
                create_operation("new-key", "src/api.ts", "target", &["evidence-2"]),
            ]),
        )
        .expect("apply the operations");
    assert!(!reconciliation.duplicate);
    assert_eq!(reconciliation.attempt, 1);
    assert_eq!(reconciliation.commit, fixture.head);
    assert_eq!(
        (
            reconciliation.applied,
            reconciliation.refused,
            reconciliation.stale
        ),
        (2, 0, 0)
    );
    assert_eq!(reconciliation.transitions.len(), 2);

    // An applied enrich keeps the finding open and moves its fingerprint with
    // the evidence it attached.
    assert_eq!(
        finding_state(database.path(), &named.id),
        (
            "open".to_owned(),
            evidence_fingerprint("fingerprint-named", &["evidence-1".to_owned()])
        )
    );
    assert_eq!(
        attached_evidence(database.path(), &named.id),
        ["evidence-1"]
    );

    // The created finding enters `open` at the job's pinned commit.
    let created = stored_finding(database.path(), "new-key");
    assert_eq!(created.state, "open");
    assert_eq!(created.first_seen_commit, fixture.head);
    assert_eq!(
        created.evidence_fingerprint,
        evidence_fingerprint("", &["evidence-2".to_owned()])
    );
    let created_transition = reconciliation
        .transitions
        .iter()
        .find(|transition| transition.operation == "create")
        .expect("the create transition is recorded");
    assert_eq!(
        created_transition.finding_id.as_deref(),
        Some(created.id.as_str())
    );
    assert_eq!(created_transition.from_state, None);
    assert_eq!(created_transition.to_state.as_deref(), Some("open"));
    assert!(created_transition.applied);

    // The finding no operation named is exactly as it was.
    assert_eq!(stored_finding(database.path(), "untouched"), before);
    assert!(
        database
            .transitions(&untouched.id)
            .expect("read the untouched finding's history")
            .is_empty(),
        "absence from a submission is not a transition"
    );
}

#[test]
fn a_delayed_result_with_an_old_fingerprint_is_stale_and_overwrites_nothing() {
    let fixture = fixture();
    let mut database = fixture.database();
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "enrich",
                "target",
                "fingerprint-target",
                &["evidence-1"],
                None,
            )]),
        )
        .expect("apply the first reconciliation");
    let newer = evidence_fingerprint("fingerprint-target", &["evidence-1".to_owned()]);

    // A second reviewer claim saw the finding before that enrichment landed, so
    // its resolve echoes the fingerprint it was shown then.
    let delayed_token = next_claim(&mut database, &fixture);
    database
        .record_analysis(&fixture.job.id, &delayed_token, &analysis_payload())
        .expect("record the delayed analysis");
    database
        .related_findings(fixture.repo(), &fixture.job.id, &delayed_token)
        .expect("read the delayed history");
    let delayed = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &delayed_token,
            &submission(vec![operation(
                "resolve",
                "target",
                "fingerprint-target",
                &["evidence-2"],
                Some("the guard is in place now"),
            )]),
        )
        .expect("a stale proposal is processed, not refused");
    assert_eq!((delayed.applied, delayed.refused, delayed.stale), (0, 0, 1));
    let transition = &delayed.transitions[0];
    assert_eq!(
        transition.rejection_reason.as_deref(),
        Some(STALE_REASON),
        "the stale proposal is recorded with its reason"
    );
    assert!(!transition.applied);
    assert_eq!(
        transition.fingerprint_seen.as_deref(),
        Some("fingerprint-target")
    );
    assert_eq!(
        transition.fingerprint_current.as_deref(),
        Some(newer.as_str())
    );
    assert_eq!(
        finding_state(database.path(), &target.id),
        ("open".to_owned(), newer.clone()),
        "the stale resolve never overwrote the newer reconciliation"
    );
    assert_eq!(
        attached_evidence(database.path(), &target.id),
        ["evidence-1"]
    );

    // A later claim attempt may reconcile again, now that it has seen the newer
    // fingerprint.
    let later_token = next_claim(&mut database, &fixture);
    database
        .record_analysis(&fixture.job.id, &later_token, &analysis_payload())
        .expect("record the later analysis");
    database
        .related_findings(fixture.repo(), &fixture.job.id, &later_token)
        .expect("read the later history");
    let applied = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &later_token,
            &submission(vec![operation(
                "resolve",
                "target",
                &newer,
                &["evidence-3"],
                Some("the guard is in place now"),
            )]),
        )
        .expect("a later attempt reconciles again");
    assert_eq!((applied.applied, applied.refused, applied.stale), (1, 0, 0));
    assert_eq!(
        finding_state(database.path(), &target.id).0,
        "resolved",
        "the later attempt applies once it has seen the current fingerprint"
    );
}

#[test]
fn resolve_and_obsolete_need_evidence_and_a_reason() {
    let fixture = fixture();
    let mut database = fixture.database();
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                operation(
                    "resolve",
                    "target",
                    "fingerprint-target",
                    &[],
                    Some("the guard is in place now"),
                ),
                operation(
                    "obsolete",
                    "target",
                    "fingerprint-target",
                    &[],
                    Some("nothing calls it any more"),
                ),
            ]),
        )
        .expect("both refusals are data");
    assert_eq!(
        (
            reconciliation.applied,
            reconciliation.refused,
            reconciliation.stale
        ),
        (0, 2, 0)
    );
    assert_eq!(
        reconciliation
            .transitions
            .iter()
            .map(|transition| transition.rejection_reason.as_deref())
            .collect::<Vec<_>>(),
        [Some(MISSING_EVIDENCE_REASON), Some(MISSING_EVIDENCE_REASON)],
        "an empty evidence list justifies neither closing operation"
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");

    // Evidence without a reason is equally unjustified: the transition would
    // record no explanation of what closed the finding. A later claim attempt
    // proposes it, because one attempt reconciles once.
    let token = next_claim(&mut database, &fixture);
    database
        .record_analysis(&fixture.job.id, &token, &analysis_payload())
        .expect("record the analysis");
    database
        .related_findings(fixture.repo(), &fixture.job.id, &token)
        .expect("read the related history");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                "fingerprint-target",
                &["evidence-correction"],
                None,
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(reconciliation.refused, 1);
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(MISSING_REASON_REASON)
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");
}

#[test]
fn evidence_of_another_commit_is_refused() {
    let fixture = fixture();
    let mut database = fixture.database();
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    let elsewhere = "b".repeat(40);

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "target",
                "fingerprint-target",
                &[elsewhere.as_str()],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(reconciliation.refused, 1);
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_NOT_AT_COMMIT_REASON)
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");
}

#[test]
fn a_duplicate_create_is_refused_with_the_finding_it_duplicates() {
    let fixture = fixture();
    let mut database = fixture.database();
    let existing = finding(
        &mut database,
        &fixture,
        "already-open",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![create_operation(
                "already-open",
                "src/api.ts",
                "target",
                &["evidence-1"],
            )]),
        )
        .expect("a duplicate is a refusal, not an error");
    assert_eq!((reconciliation.applied, reconciliation.refused), (0, 1));
    let transition = &reconciliation.transitions[0];
    let expected = format!("{DUPLICATE_OF_PREFIX}{}", existing.id);
    assert_eq!(
        transition.rejection_reason.as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(
        transition.duplicate_of.as_deref(),
        Some(existing.id.as_str())
    );
    assert_eq!(
        transition.finding_id, None,
        "a refused create names no finding"
    );
    assert_eq!(
        count(database.path(), "findings"),
        1,
        "no second finding was written"
    );
    assert_eq!(
        stored_finding(database.path(), "already-open").id,
        existing.id
    );
}

#[test]
fn enrich_with_evidence_already_attached_is_refused() {
    let fixture = fixture();
    let mut database = fixture.database();
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "enrich",
                "target",
                "fingerprint-target",
                &["evidence-1"],
                None,
            )]),
        )
        .expect("apply the first enrichment");
    let current = evidence_fingerprint("fingerprint-target", &["evidence-1".to_owned()]);

    let token = next_claim(&mut database, &fixture);
    database
        .record_analysis(&fixture.job.id, &token, &analysis_payload())
        .expect("record the analysis");
    database
        .related_findings(fixture.repo(), &fixture.job.id, &token)
        .expect("read the related history");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "enrich",
                "target",
                &current,
                &["evidence-1"],
                None,
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        (
            reconciliation.applied,
            reconciliation.refused,
            reconciliation.stale
        ),
        (0, 1, 0)
    );
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_ALREADY_ATTACHED_REASON),
        "evidence already attached is not new evidence"
    );
    assert_eq!(
        finding_state(database.path(), &target.id),
        ("open".to_owned(), current)
    );
    assert_eq!(
        attached_evidence(database.path(), &target.id),
        ["evidence-1"]
    );
}

#[test]
fn reopen_from_open_is_refused_and_from_resolved_applies() {
    let fixture = fixture();
    let mut database = fixture.database();
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    let open = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "reopen",
                "target",
                "fingerprint-target",
                &["evidence-returned"],
                None,
            )]),
        )
        .expect("a reopen from open is a refusal, not an error");
    assert_eq!(open.refused, 1);
    assert_eq!(
        open.transitions[0].rejection_reason.as_deref(),
        Some(INVALID_STATE_REASON)
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");

    // Once the finding is resolved, the same operation is what the reviewer said
    // it was: reactivation with evidence of the returned condition.
    let token = next_claim(&mut database, &fixture);
    database
        .record_analysis(&fixture.job.id, &token, &analysis_payload())
        .expect("record the analysis");
    database
        .related_findings(fixture.repo(), &fixture.job.id, &token)
        .expect("read the related history");
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                "fingerprint-target",
                &["evidence-correction"],
                Some("the guard is in place now"),
            )]),
        )
        .expect("resolve the finding");
    let resolved = finding_state(database.path(), &target.id).1;

    let token = next_claim(&mut database, &fixture);
    database
        .record_analysis(&fixture.job.id, &token, &analysis_payload())
        .expect("record the analysis");
    database
        .related_findings(fixture.repo(), &fixture.job.id, &token)
        .expect("read the related history");
    let reopened = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "reopen",
                "target",
                &resolved,
                &["evidence-returned"],
                Some("the guard was removed again"),
            )]),
        )
        .expect("reopen the resolved finding");
    assert_eq!((reopened.applied, reopened.refused), (1, 0));
    assert_eq!(finding_state(database.path(), &target.id).0, "open");
    assert_eq!(
        reopened.transitions[0].from_state.as_deref(),
        Some("resolved")
    );
    assert_eq!(reopened.transitions[0].to_state.as_deref(), Some("open"));
}

#[test]
fn an_operation_outside_the_related_set_is_refused_and_recorded_as_a_violation() {
    let fixture = fixture();
    let mut database = fixture.database();
    finding(
        &mut database,
        &fixture,
        "related",
        "open",
        "src/api.ts",
        "target",
    );
    let outside = finding(
        &mut database,
        &fixture,
        "outside",
        "open",
        "src/loose.ts",
        "loose",
    );
    read_history(&mut database, &fixture);

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                operation("retain", "outside", "fingerprint-outside", &[], None),
                operation("retain", "no-such-finding", "fingerprint", &[], None),
            ]),
        )
        .expect("both refusals are data");
    assert_eq!((reconciliation.applied, reconciliation.refused), (0, 2));
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(NOT_RELATED_REASON),
        "history the engine did not select may not be operated on"
    );
    assert_eq!(
        reconciliation.transitions[1].rejection_reason.as_deref(),
        Some(UNKNOWN_FINDING_REASON),
        "an identifier that names no finding is refused, not guessed at"
    );
    assert_eq!(
        violation_rows(database.path()),
        vec![(
            fixture.job.id.clone(),
            "rg_submit".to_owned(),
            NOT_RELATED_REASON.to_owned()
        )],
        "the out-of-scope finding is one protocol violation"
    );
    assert_eq!(finding_state(database.path(), &outside.id).0, "open");
}

#[test]
fn one_bad_operation_does_not_drop_the_good_ones() {
    let fixture = fixture();
    let mut database = fixture.database();
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                create_operation("new-key", "src/api.ts", "target", &["evidence-created"]),
                operation(
                    "resolve",
                    "target",
                    "fingerprint-target",
                    &[],
                    Some("the guard is in place now"),
                ),
                operation(
                    "enrich",
                    "target",
                    "fingerprint-target",
                    &["evidence-1"],
                    None,
                ),
            ]),
        )
        .expect("the good operations are applied beside the refused one");
    assert_eq!(
        (
            reconciliation.applied,
            reconciliation.refused,
            reconciliation.stale
        ),
        (2, 1, 0)
    );
    assert_eq!(
        reconciliation
            .transitions
            .iter()
            .map(|transition| transition.operation.as_str())
            .collect::<Vec<_>>(),
        ["create", "resolve", "enrich"],
        "every proposal is recorded in submission order"
    );
    assert_eq!(
        reconciliation
            .transitions
            .iter()
            .map(|transition| transition.applied)
            .collect::<Vec<_>>(),
        [true, false, true]
    );
    assert_eq!(
        count(database.path(), "findings"),
        2,
        "the create still wrote its finding"
    );
    assert_eq!(stored_finding(database.path(), "new-key").state, "open");
    assert_eq!(
        finding_state(database.path(), &target.id),
        (
            "open".to_owned(),
            evidence_fingerprint("fingerprint-target", &["evidence-1".to_owned()])
        )
    );
}

#[test]
fn an_identical_replay_writes_nothing_and_a_different_payload_is_refused() {
    let fixture = fixture();
    let mut database = fixture.database();
    finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    let payload = submission(vec![operation(
        "enrich",
        "target",
        "fingerprint-target",
        &["evidence-1"],
        None,
    )]);
    let first = database
        .reconcile(fixture.repo(), &fixture.job.id, &fixture.token, &payload)
        .expect("apply the reconciliation");
    assert!(!first.duplicate);
    let rows = dump(database.path());
    let bytes = store_bytes(database.path());

    let replay = database
        .reconcile(fixture.repo(), &fixture.job.id, &fixture.token, &payload)
        .expect("an identical payload is a replay");
    assert!(replay.duplicate);
    assert_eq!(replay.recorded_at, first.recorded_at);
    assert_eq!(replay.transitions, first.transitions);
    assert_eq!(dump(database.path()), rows, "a replay writes nothing");
    assert_eq!(
        store_bytes(database.path()),
        bytes,
        "a replay leaves the store byte-identical"
    );

    let different = submission(vec![operation(
        "enrich",
        "target",
        "fingerprint-target",
        &["evidence-2"],
        None,
    )]);
    match database.reconcile(fixture.repo(), &fixture.job.id, &fixture.token, &different) {
        Err(Error::ReconcileReplayMismatch { id }) => assert_eq!(id, fixture.job.id),
        other => panic!("expected a replay refusal, got {other:?}"),
    }
    assert_eq!(
        dump(database.path()),
        rows,
        "a different payload for one attempt is refused and leaves the rows as they were"
    );
    assert_eq!(
        store_bytes(database.path()),
        bytes,
        "a refused payload leaves the store byte-identical"
    );
}

#[test]
fn a_newer_candidate_generation_makes_the_proposal_stale() {
    let fixture = fixture();
    let mut database = fixture.database();
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    connection
        .execute("UPDATE candidates SET generation = generation + 1", [])
        .expect("supersede the candidate generation");
    drop(connection);

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "target",
                "fingerprint-target",
                &["evidence-1"],
                Some("the guard is in place now"),
            )]),
        )
        .expect("a superseded generation is recorded, not refused");
    assert_eq!((reconciliation.applied, reconciliation.stale), (0, 1));
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(STALE_REASON)
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");
}

#[test]
fn the_whole_submission_is_atomic_when_an_operation_fails_midway() {
    let fixture = fixture();
    let mut database = fixture.database();
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    connection
        .execute_batch(
            "CREATE TRIGGER inject_failure BEFORE INSERT ON finding_transitions
             WHEN NEW.operation = 'resolve'
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .expect("install the injected failure");
    drop(connection);

    let failure = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                create_operation("new-key", "src/api.ts", "target", &["evidence-created"]),
                operation(
                    "resolve",
                    "target",
                    "fingerprint-target",
                    &["evidence-1"],
                    Some("the guard is in place now"),
                ),
            ]),
        )
        .expect_err("the injected failure aborts the submission");
    assert!(
        failure.to_string().contains("injected failure"),
        "{failure}"
    );

    assert_eq!(count(database.path(), "reconciliations"), 0);
    assert_eq!(count(database.path(), "finding_transitions"), 0);
    assert_eq!(
        count(database.path(), "findings"),
        1,
        "the finding the create wrote is rolled back with the rest"
    );
    assert_eq!(count(database.path(), "finding_evidence"), 0);
    assert_eq!(
        finding_state(database.path(), &target.id),
        ("open".to_owned(), "fingerprint-target".to_owned())
    );
}

#[test]
fn reconciliation_needs_the_analysis_and_the_history_read_of_this_claim() {
    let fixture = fixture();
    let mut database = fixture.database();
    finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    let payload = submission(vec![operation(
        "retain",
        "target",
        "fingerprint-target",
        &[],
        None,
    )]);

    // No analysis: the reviewer has not judged the change yet, so its proposals
    // are not a reconciliation of anything.
    match database.reconcile(fixture.repo(), &fixture.job.id, &fixture.token, &payload) {
        Err(Error::AnalysisNotRecorded { id }) => assert_eq!(id, fixture.job.id),
        other => panic!("expected the analysis gate, got {other:?}"),
    }
    assert_eq!(count(database.path(), "reconciliations"), 0);

    // An analysis alone is not enough: the reviewer must have read the history it
    // proposes to change.
    database
        .record_analysis(&fixture.job.id, &fixture.token, &analysis_payload())
        .expect("record the analysis");
    match database.reconcile(fixture.repo(), &fixture.job.id, &fixture.token, &payload) {
        Err(Error::RelatedNotRead { id }) => assert_eq!(id, fixture.job.id),
        other => panic!("expected the history-read gate, got {other:?}"),
    }
    assert_eq!(count(database.path(), "reconciliations"), 0);

    // A token nobody minted speaks for no claim.
    read_history(&mut database, &fixture);
    match database.reconcile(fixture.repo(), &fixture.job.id, "not-the-token", &payload) {
        Err(Error::JobLeaseExpired { id }) => assert_eq!(id, fixture.job.id),
        other => panic!("expected a lease refusal, got {other:?}"),
    }
    assert_eq!(count(database.path(), "reconciliations"), 0);
}

#[test]
fn a_non_reviewer_job_cannot_reconcile() {
    // Router work holds no `rg_submit`, so it may neither record an analysis nor
    // propose operations.
    let fixture = fixture_of("route");
    let mut database = fixture.database();
    match database.reconcile(
        fixture.repo(),
        &fixture.job.id,
        &fixture.token,
        &submission(vec![create_operation(
            "new-key",
            "src/api.ts",
            "target",
            &["evidence-1"],
        )]),
    ) {
        Err(Error::JobNotReviewer { id, kind }) => {
            assert_eq!(id, fixture.job.id);
            assert_eq!(kind, "route");
        }
        other => panic!("expected a role refusal, got {other:?}"),
    }
    assert_eq!(count(database.path(), "reconciliations"), 0);
    assert_eq!(count(database.path(), "finding_transitions"), 0);
}

#[test]
fn the_lease_token_is_never_stored_with_a_reconciliation() {
    let fixture = fixture();
    let mut database = fixture.database();
    finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "enrich",
                "target",
                "fingerprint-target",
                &["evidence-1"],
                None,
            )]),
        )
        .expect("apply the enrichment");
    let stored = stored_text(database.path());
    assert!(
        stored.iter().any(|value| value == "enrich"),
        "the reconciliation tables really were read: {stored:?}"
    );
    assert!(
        stored.iter().all(|value| !value.contains(&fixture.token)),
        "a token proves a claim; it is never part of what the claim recorded"
    );
}

/// Every text value stored in the reconciliation tables.
///
/// The row dump escapes text as bytes, so a value a caller can read back is
/// collected here by decoding the text columns themselves.
fn stored_text(path: &Path) -> Vec<String> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    let mut values = Vec::new();
    for table in ["reconciliations", "finding_transitions", "finding_evidence"] {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {table}"))
            .expect("prepare the table read");
        let columns = statement.column_count();
        let mut rows = statement.query([]).expect("query the table");
        while let Some(row) = rows.next().expect("read the row") {
            for index in 0..columns {
                if let rusqlite::types::ValueRef::Text(bytes) =
                    row.get_ref(index).expect("read the value")
                {
                    values.push(String::from_utf8_lossy(bytes).into_owned());
                }
            }
        }
    }
    values
}

#[test]
fn transitions_are_listed_by_identifier_or_deduplication_key_in_order() {
    let fixture = fixture();
    let mut database = fixture.database();
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                operation(
                    "enrich",
                    "target",
                    "fingerprint-target",
                    &["evidence-1"],
                    None,
                ),
                operation(
                    "resolve",
                    "target",
                    "fingerprint-target",
                    &[],
                    Some("the guard is in place now"),
                ),
            ]),
        )
        .expect("record both proposals");

    for identifier in [target.id.as_str(), "target"] {
        let history = database.transitions(identifier).expect("read the history");
        assert_eq!(
            history
                .iter()
                .map(|transition| transition.operation.as_str())
                .collect::<Vec<_>>(),
            ["enrich", "resolve"],
            "`{identifier}` lists the finding's proposals in order"
        );
        assert_eq!(history[0].evidence, r#"["evidence-1"]"#);
        assert_eq!(
            history[1].rejection_reason.as_deref(),
            Some(MISSING_EVIDENCE_REASON)
        );
        assert_eq!(
            history[1].reason.as_deref(),
            Some("the guard is in place now")
        );
        assert_eq!(history[1].commit, fixture.head);
    }
    assert!(
        database
            .transitions("no-such-finding")
            .expect("an unknown identifier lists nothing")
            .is_empty()
    );
}

#[test]
fn a_schema_eleven_store_migrates_with_every_row_intact() {
    let fixture = fixture();
    let mut database = fixture.database();
    finding(
        &mut database,
        &fixture,
        "before-migration",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    let path = database.path().to_path_buf();
    let previous = {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        connection
            .execute_batch(
                "DROP TABLE finding_transitions;
                 DROP TABLE finding_evidence;
                 DROP TABLE reconciliations;
                 ALTER TABLE analyses DROP COLUMN related_at;
                 PRAGMA user_version = 11;",
            )
            .expect("rewind the schema to version eleven");
        legacy_rows(&connection)
    };

    let database = Database::open(fixture.repo()).expect("open the migrated store");
    assert_eq!(database.path(), path);
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the schema version");
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    assert_eq!(version, 12);
    assert_eq!(
        legacy_rows(&connection),
        previous,
        "every row of the schema-eleven store survives the migration"
    );
    for table in ["reconciliations", "finding_transitions", "finding_evidence"] {
        let rows: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count the migrated table");
        assert_eq!(rows, 0, "`{table}` is created empty");
    }
    let related: Option<String> = connection
        .query_row("SELECT related_at FROM analyses", [], |row| row.get(0))
        .expect("read the migrated analysis row");
    assert_eq!(
        related, None,
        "a schema-eleven analysis recorded no history read"
    );
    drop(connection);

    // The migrated store answers the new queries instead of failing on a missing
    // table.
    let mut database = Database::open(fixture.repo()).expect("open the migrated store");
    assert_eq!(
        database
            .related_findings(fixture.repo(), &fixture.job.id, &fixture.token)
            .expect("the migrated store answers history")
            .findings
            .len(),
        1
    );
}

/// How many rows every table of the schema-eleven store holds.
fn legacy_rows(connection: &rusqlite::Connection) -> Vec<(String, i64)> {
    [
        "repositories",
        "refs",
        "graph_revisions",
        "definitions",
        "resolved_calls",
        "unresolved_call_sites",
        "candidates",
        "jobs",
        "job_results",
        "events",
        "daemon",
        "routing_decisions",
        "analyses",
        "findings",
        "finding_symbols",
        "protocol_violations",
    ]
    .into_iter()
    .map(|table| {
        let count: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count the table");
        (table.to_owned(), count)
    })
    .collect()
}

#[test]
fn a_refused_payload_is_invalid_usage_and_writes_nothing() {
    let fixture = fixture();
    let mut database = fixture.database();
    finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture);
    let rows = dump(database.path());

    let malformed = Document::Object(vec![
        ("verdict", Document::Text("passed")),
        (
            "operations",
            Document::Array(vec![Document::Object(vec![
                ("operation", Document::Text("supersede")),
                ("finding", Document::Text("target")),
                ("fingerprint", Document::Text("fingerprint-target")),
            ])]),
        ),
    ]);
    match database.reconcile(fixture.repo(), &fixture.job.id, &fixture.token, &malformed) {
        Err(Error::ReconcilePayload(error)) => {
            let message = error.to_string();
            assert!(message.contains("operations[0].operation"), "{message}");
            for operation in [
                "create",
                "retain",
                "enrich",
                "resolve",
                "obsolete",
                "reopen",
                "inconclusive",
            ] {
                assert!(message.contains(operation), "`{message}` names {operation}");
            }
        }
        other => panic!("expected a payload refusal, got {other:?}"),
    }
    assert_eq!(dump(database.path()), rows);
    assert!(
        database_path(fixture.repo())
            .expect("resolve the database path")
            .exists(),
        "a refused payload leaves the store it refused to write"
    );
}
