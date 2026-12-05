//! FR-27 step 3 and 4: the daemon validates and applies a reviewer's proposed
//! operations, records every proposal applied or refused, and keeps stale ones as
//! history without letting them overwrite a newer reconciliation.
//!
//! Every fixture is a real Git repository whose two committed revisions are what
//! the related selection is computed from, so a proposal is validated against the
//! same engine rule the reviewer was answered with. A finding's fingerprint is
//! read back from the related report, never computed by a test: what a reviewer
//! can see is what a reviewer may echo.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use reviewgraph_core::contract::Document;
use reviewgraph_core::reconcile::{
    DUPLICATE_OF_PREFIX, EVIDENCE_ALREADY_ATTACHED_REASON, EVIDENCE_NOT_AT_COMMIT_REASON,
    EVIDENCE_PATH_NOT_FOUND_REASON, FINDING_NOT_SHOWN_REASON, FINDING_OTHER_CANDIDATE_REASON,
    FINGERPRINT_NOT_SHOWN_REASON, INVALID_STATE_REASON, MISSING_EVIDENCE_REASON,
    MISSING_REASON_REASON, OBSOLESCENCE_NOT_EVIDENT_REASON, STALE_REASON, SYMBOL_NOT_FOUND_REASON,
    UNKNOWN_FINDING_REASON, finding_fingerprint, symbol_id,
};
use reviewgraph_storage::{
    Candidate, Claim, Database, Error, Finding, Job, NewFinding, OpenCandidate, RelatedFindings,
    SCHEMA_VERSION, database_path,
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
/// The head that no longer defines `target` at all.
const API_REMOVED: &str = "export function other() { return 2; }\n";
/// A definition no changed symbol reaches.
const LOOSE: &str = "export function loose() { return 3; }\n";
/// `loose` changed, so its symbol is in scope while it still exists.
const LOOSE_CHANGED: &str = "export function loose() { return 4; }\n";

/// A repository with a candidate, a claimed reviewer job and both revisions.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: Candidate,
    base: String,
    head: String,
    job: Job,
    token: String,
}

/// The one fact the shared read helper needs from a fixture.
trait HasRepo {
    fn repo(&self) -> &Path;
}

impl HasRepo for Fixture {
    fn repo(&self) -> &Path {
        self.dir.path()
    }
}

impl HasRepo for Path {
    fn repo(&self) -> &Path {
        self
    }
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
    build_fixture(API_HEAD, LOOSE)
}

/// A fixture whose head deletes `target` while keeping `loose`, so one finding's
/// symbol has disappeared at the pinned commit and another's has not.
fn removal_fixture() -> Fixture {
    build_fixture(API_REMOVED, LOOSE_CHANGED)
}

fn build_fixture(head_api: &str, head_loose: &str) -> Fixture {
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
    write(repo, "src/api.ts", head_api);
    write(repo, "src/loose.ts", head_loose);
    let head = commit(repo, "head");
    let submitted = database
        .submit_job(&candidate.id, &head, "review.security")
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
        base,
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

/// One `enrich` that adds detail, symbols and impact beside its evidence.
fn enrichment<'a>(
    target: &'a str,
    fingerprint: &'a str,
    evidence: &[&'a str],
    detail: &'a str,
    symbols: &[&'a str],
    impact: &'a str,
) -> Document<'a> {
    Document::Object(vec![
        ("operation", Document::Text("enrich")),
        ("finding", Document::Text(target)),
        ("fingerprint", Document::Text(fingerprint)),
        (
            "evidence_ids",
            Document::Array(evidence.iter().map(|id| Document::Text(id)).collect()),
        ),
        ("detail", Document::Text(detail)),
        (
            "symbols",
            Document::Array(symbols.iter().map(|id| Document::Text(id)).collect()),
        ),
        ("impact", Document::Text(impact)),
        // The evidence is an engine identifier, which the grammar accepts only
        // beside the reviewer's reason.
        ("reason", Document::Text("the sink is reachable twice")),
    ])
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
    record_finding_at(
        database,
        &fixture.candidate.id,
        &fixture.head,
        key,
        state,
        file,
        name,
    )
}

/// Record one finding of the given candidate at the given commit.
fn record_finding_at(
    database: &mut Database,
    candidate: &str,
    commit: &str,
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
            candidate,
            deduplication_key: key,
            state,
            first_seen_commit: commit,
            evidence_fingerprint: &fingerprint,
            title: &title,
            detail: &detail,
            symbols: &[&scope],
        })
        .expect("record the finding")
}

/// Claim the next due job of this store.
fn claim_of(database: &mut Database) -> (Job, String) {
    match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job")
    {
        Claim::Claimed { job, token } => (job, token),
        other => panic!("expected a claimed job, got {other:?}"),
    }
}

/// Record the analysis and read the related snapshot, as a reviewer must before
/// it may propose anything. The report is what the reviewer was shown.
fn read_history<R: HasRepo + ?Sized>(
    database: &mut Database,
    fixture: &R,
    job: &Job,
    token: &str,
) -> RelatedFindings {
    database
        .record_analysis(&job.id, token, &analysis_payload())
        .expect("record the analysis");
    database
        .related_findings(fixture.repo(), &job.id, token)
        .expect("read the related history")
}

/// The fingerprint one related report showed for the finding keyed `key`.
fn fingerprint_of(related: &RelatedFindings, key: &str) -> String {
    related
        .findings
        .iter()
        .find(|finding| finding.deduplication_key == key)
        .unwrap_or_else(|| panic!("no related finding keyed `{key}`"))
        .evidence_fingerprint
        .clone()
}

/// Claim the same job again, as a later reviewer attempt does.
fn next_claim(database: &mut Database, job: &Job) -> String {
    expire_lease(database.path(), &job.id);
    match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job again")
    {
        Claim::Claimed {
            job: claimed,
            token,
        } => {
            assert_eq!(claimed.id, job.id);
            token
        }
        other => panic!("expected a replacement claim, got {other:?}"),
    }
}

/// Submit one more review job for the same commit and claim it.
fn another_claim(fixture: &Fixture, kind: &str) -> (Job, String) {
    let mut database = fixture.database();
    database
        .submit_job(&fixture.candidate.id, &fixture.head, kind)
        .expect("submit a second review job");
    match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the second review job")
    {
        Claim::Claimed { job, token } => (job, token),
        other => panic!("expected a claimed job, got {other:?}"),
    }
}

fn count(path: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

/// One finding's state, fingerprint and revision, as the store holds them.
fn finding_state(path: &Path, id: &str) -> (String, String, i64) {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(
            "SELECT state, evidence_fingerprint, revision FROM findings WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read the finding row")
}

fn finding_detail(path: &Path, id: &str) -> String {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row("SELECT detail FROM findings WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .expect("read the finding detail")
}

fn finding_symbols(path: &Path, id: &str) -> Vec<String> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare("SELECT symbol_id FROM finding_symbols WHERE finding_id = ?1 ORDER BY position")
        .expect("prepare the symbol query")
        .query_map([id], |row| row.get(0))
        .expect("query the symbols")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the symbols")
}

fn stored_finding(path: &Path, key: &str) -> Finding {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(
            "SELECT id, candidate_id, deduplication_key, state, first_seen_commit,
                    evidence_fingerprint, title, detail, revision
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
                    revision: row.get(8)?,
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
        "related_shown",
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

/// Every text value stored in the reconciliation tables.
///
/// The row dump escapes text as bytes, so a value a caller can read back is
/// collected here by decoding the text columns themselves.
fn stored_text(path: &Path) -> Vec<String> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    let mut values = Vec::new();
    for table in [
        "reconciliations",
        "finding_transitions",
        "finding_evidence",
        "related_shown",
    ] {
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
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);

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
                    Some("the sink is reachable twice"),
                ),
                create_operation("new-key", "src/api.ts", "target", &[&fixture.head]),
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

    // An applied enrich keeps the finding open, moves its revision and recomputes
    // the fingerprint from the finding, its revision, its state and its evidence.
    assert_eq!(
        finding_state(database.path(), &named.id),
        (
            "open".to_owned(),
            finding_fingerprint(&named.id, 1, "open", &["evidence-1".to_owned()]),
            1
        )
    );
    assert_eq!(
        attached_evidence(database.path(), &named.id),
        ["evidence-1"]
    );

    // The created finding enters `open` at the job's pinned commit.
    let created = stored_finding(database.path(), "new-key");
    assert_eq!(created.state, "open");
    assert_eq!(created.revision, 0);
    assert_eq!(created.first_seen_commit, fixture.head);
    assert_eq!(
        created.evidence_fingerprint,
        finding_fingerprint(&created.id, 0, "open", std::slice::from_ref(&fixture.head))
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
    // Two lenses review the same commit, so both claims can be shown the same
    // finding at the same fingerprint before either reconciles.
    let (first, first_token) = another_claim(&fixture, "review.correctness");
    let first_read = read_history(&mut database, &fixture, &first, &first_token);
    let shown = fingerprint_of(&first_read, "target");
    let (delayed, delayed_token) = another_claim(&fixture, "review.resilience");
    let delayed_read = read_history(&mut database, &fixture, &delayed, &delayed_token);
    assert_eq!(fingerprint_of(&delayed_read, "target"), shown);

    database
        .reconcile(
            fixture.repo(),
            &first.id,
            &first_token,
            &submission(vec![operation(
                "enrich",
                "target",
                &shown,
                &["evidence-1"],
                Some("the sink is reachable twice"),
            )]),
        )
        .expect("apply the first reconciliation");
    let newer = finding_state(database.path(), &target.id).1;
    assert_ne!(newer, shown);

    // The delayed reviewer proposes the resolve it judged before the enrichment
    // landed, so its proposal describes state the finding has moved past.
    let delayed = database
        .reconcile(
            fixture.repo(),
            &delayed.id,
            &delayed_token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&fixture.head],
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
    assert_eq!(transition.fingerprint_seen.as_deref(), Some(shown.as_str()));
    assert_eq!(
        transition.fingerprint_current.as_deref(),
        Some(newer.as_str())
    );
    assert_eq!(
        finding_state(database.path(), &target.id),
        ("open".to_owned(), newer.clone(), 1),
        "the stale resolve never overwrote the newer reconciliation"
    );
    assert_eq!(
        attached_evidence(database.path(), &target.id),
        ["evidence-1"]
    );

    // A later claim attempt may reconcile again, now that it has seen the newer
    // fingerprint for itself.
    let later_token = next_claim(&mut database, &first);
    let later_read = read_history(&mut database, &fixture, &first, &later_token);
    let current = fingerprint_of(&later_read, "target");
    assert_eq!(current, newer);
    let applied = database
        .reconcile(
            fixture.repo(),
            &first.id,
            &later_token,
            &submission(vec![operation(
                "resolve",
                "target",
                &current,
                &[&fixture.head],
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
fn a_fingerprint_shown_for_another_finding_is_refused_as_a_violation() {
    let fixture = fixture();
    let mut database = fixture.database();
    let first = finding(
        &mut database,
        &fixture,
        "first",
        "open",
        "src/api.ts",
        "target",
    );
    finding(
        &mut database,
        &fixture,
        "second",
        "open",
        "src/api.ts",
        "target",
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let borrowed = fingerprint_of(&read, "second");

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "first",
                &borrowed,
                &[&fixture.head],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!((reconciliation.applied, reconciliation.refused), (0, 1));
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(format!("{FINGERPRINT_NOT_SHOWN_REASON}:first").as_str()),
        "the refusal names the proposal's own identifier and no stored state"
    );
    assert_eq!(reconciliation.transitions[0].finding_id, None);
    assert_eq!(reconciliation.transitions[0].fingerprint_current, None);
    assert_eq!(
        finding_state(database.path(), &first.id),
        ("open".to_owned(), "fingerprint-first".to_owned(), 0)
    );
    assert_eq!(
        violation_rows(database.path()),
        vec![(
            fixture.job.id.clone(),
            "rg_submit".to_owned(),
            FINGERPRINT_NOT_SHOWN_REASON.to_owned()
        )],
        "a borrowed fingerprint is a protocol breach, not a mistake to accept"
    );
}

#[test]
fn a_finding_recorded_after_the_read_is_not_operable() {
    // The snapshot is what the claim was shown. A finding recorded after that read
    // is history the reviewer never saw, so a proposal about it is refused — the
    // store never recomputes the set from live findings.
    let fixture = fixture();
    let mut database = fixture.database();
    finding(
        &mut database,
        &fixture,
        "shown",
        "open",
        "src/api.ts",
        "target",
    );
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let late = finding(
        &mut database,
        &fixture,
        "late",
        "open",
        "src/api.ts",
        "target",
    );

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "retain",
                "late",
                "fingerprint-late",
                &[],
                None,
            )]),
        )
        .expect("the refusal is data");
    assert_eq!((reconciliation.applied, reconciliation.refused), (0, 1));
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(format!("{FINDING_NOT_SHOWN_REASON}:late").as_str())
    );
    assert_eq!(
        finding_state(database.path(), &late.id),
        ("open".to_owned(), "fingerprint-late".to_owned(), 0)
    );
    assert_eq!(
        violation_rows(database.path()),
        vec![(
            fixture.job.id.clone(),
            "rg_submit".to_owned(),
            FINDING_NOT_SHOWN_REASON.to_owned()
        )]
    );
}

#[test]
fn a_state_only_change_moves_the_fingerprint_and_the_revision() {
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");

    // `retain` changes no state and attaches no evidence, and still moves the
    // revision and the fingerprint: two reviewers holding the same value cannot
    // both act on the finding.
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation("retain", "target", &shown, &[], None)]),
        )
        .expect("apply the retain");
    let after_retain = finding_state(database.path(), &target.id);
    assert_eq!(after_retain.0, "open");
    assert_eq!(
        after_retain.2, 1,
        "every applied transition bumps the revision"
    );
    assert_eq!(
        after_retain.1,
        finding_fingerprint(&target.id, 1, "open", &[])
    );
    assert_ne!(after_retain.1, shown, "a state-only change moves the value");

    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let current = fingerprint_of(&read, "target");
    assert_eq!(current, after_retain.1);
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation("retain", "target", &current, &[], None)]),
        )
        .expect("apply the second retain");
    assert_eq!(finding_state(database.path(), &target.id).2, 2);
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
    let other = finding(
        &mut database,
        &fixture,
        "other",
        "open",
        "src/api.ts",
        "target",
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    let other_shown = fingerprint_of(&read, "other");

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                operation(
                    "resolve",
                    "target",
                    &shown,
                    &[],
                    Some("the guard is in place now"),
                ),
                operation(
                    "obsolete",
                    "other",
                    &other_shown,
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
    assert_eq!(finding_state(database.path(), &other.id).0, "open");

    // Evidence without a reason is equally unjustified: the transition would
    // record no explanation of what closed the finding. A later claim attempt
    // proposes it, because one attempt reconciles once.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&fixture.head],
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
fn evidence_must_name_the_pinned_commit() {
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    // A real commit of this repository that is not the one the job is judged at.
    let other = read;
    let other_commit = git(fixture.repo(), &["rev-parse", "HEAD~1"])
        .trim()
        .to_owned();
    let abbreviated = other_commit[..8].to_owned();
    assert_ne!(other_commit, fixture.head);
    let _ = other;

    // An abbreviated id of another commit is a commit reference, and it names the
    // wrong commit even though its shape looks fine.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&abbreviated],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(reconciliation.refused, 1);
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_NOT_AT_COMMIT_REASON),
        "an abbreviated id of another commit is not the pinned commit"
    );

    // Text-only evidence binds nothing to a commit, so a resolve resting on it is
    // refused however plausible the reason reads.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &["source-fragment-7"],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(reconciliation.refused, 1);
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_NOT_AT_COMMIT_REASON),
        "a resolve needs evidence bound to the pinned commit"
    );

    // A path at the pinned commit is the other form that binds evidence there.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    let path_at_commit = format!("{}:src/api.ts", fixture.head);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&path_at_commit],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the path form binds the evidence to the commit");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));
    assert_eq!(finding_state(database.path(), &target.id).0, "resolved");
}

#[test]
fn an_opaque_evidence_id_needs_a_reason() {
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");

    // An opaque engine identifier is accepted beside a reason and refused alone:
    // nothing about it binds it to anything a reader can check.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "retain",
                "target",
                &shown,
                &["source-fragment-7"],
                None,
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(reconciliation.refused, 1);
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(MISSING_REASON_REASON)
    );
}

#[test]
fn obsolete_needs_a_symbol_that_disappeared_at_the_pinned_commit() {
    let fixture = removal_fixture();
    let mut database = fixture.database();
    let gone = finding(
        &mut database,
        &fixture,
        "gone",
        "open",
        "src/api.ts",
        "target",
    );
    let kept = finding(
        &mut database,
        &fixture,
        "kept",
        "open",
        "src/loose.ts",
        "loose",
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let gone_shown = fingerprint_of(&read, "gone");
    let kept_shown = fingerprint_of(&read, "kept");

    // `target` is gone from the pinned commit, so closing that finding is what the
    // committed code says. `loose` still exists there, so the same claim about it
    // is only an absence of a later report.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                operation(
                    "obsolete",
                    "gone",
                    &gone_shown,
                    &[&fixture.head],
                    Some("the symbol no longer exists at this commit"),
                ),
                operation(
                    "obsolete",
                    "kept",
                    &kept_shown,
                    &[&fixture.head],
                    Some("nothing calls it any more"),
                ),
            ]),
        )
        .expect("the refusal is data");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 1));
    assert_eq!(finding_state(database.path(), &gone.id).0, "obsolete");
    assert_eq!(
        reconciliation.transitions[1].rejection_reason.as_deref(),
        Some(OBSOLESCENCE_NOT_EVIDENT_REASON)
    );
    assert_eq!(finding_state(database.path(), &kept.id).0, "open");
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
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![create_operation(
                "already-open",
                "src/api.ts",
                "target",
                &[&fixture.head],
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "enrich",
                "target",
                &shown,
                &["evidence-1"],
                Some("the sink is reachable twice"),
            )]),
        )
        .expect("apply the first enrichment");
    let current = finding_state(database.path(), &target.id).1;

    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    assert_eq!(fingerprint_of(&read, "target"), current);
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
                Some("the sink is reachable twice"),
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
        ("open".to_owned(), current, 1)
    );
    assert_eq!(
        attached_evidence(database.path(), &target.id),
        ["evidence-1"]
    );
}

#[test]
fn enrich_merges_detail_impact_and_symbols() {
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    let added = symbol_id("src/loose.ts", "loose");

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![enrichment(
                "target",
                &shown,
                &["evidence-1"],
                "the sink is reached twice",
                &[&added],
                "external callers only",
            )]),
        )
        .expect("apply the enrichment");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));

    let detail = finding_detail(database.path(), &target.id);
    assert!(detail.contains("evidence for target"), "{detail}");
    assert!(detail.contains("the sink is reached twice"), "{detail}");
    assert!(detail.contains("external callers only"), "{detail}");
    assert_eq!(
        finding_symbols(database.path(), &target.id),
        [symbol_id("src/api.ts", "target"), added],
        "the enrichment adds its scope without losing the finding's own"
    );
    assert_eq!(finding_state(database.path(), &target.id).2, 1);

    // Enriching with a scope the finding already has does not duplicate it.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let current = fingerprint_of(&read, "target");
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![enrichment(
                "target",
                &current,
                &["evidence-2"],
                "again",
                &[&symbol_id("src/api.ts", "target")],
                "again",
            )]),
        )
        .expect("apply the second enrichment");
    assert_eq!(
        finding_symbols(database.path(), &target.id).len(),
        2,
        "a scope the finding already carries is not written twice"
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    let open = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "reopen",
                "target",
                &shown,
                &[&fixture.head],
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
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&fixture.head],
                Some("the guard is in place now"),
            )]),
        )
        .expect("resolve the finding");
    let resolved = finding_state(database.path(), &target.id).1;

    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    assert_eq!(fingerprint_of(&read, "target"), resolved);
    let reopened = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "reopen",
                "target",
                &resolved,
                &[&fixture.head],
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
fn an_operation_on_a_finding_the_claim_was_not_shown_is_a_violation() {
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
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);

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
        Some(format!("{FINDING_NOT_SHOWN_REASON}:outside").as_str()),
        "history the engine did not send may not be operated on, and its stored state is not read back"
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
            FINDING_NOT_SHOWN_REASON.to_owned()
        )],
        "the unshown finding is one protocol violation"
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                create_operation("new-key", "src/api.ts", "target", &[&fixture.head]),
                operation(
                    "resolve",
                    "target",
                    &shown,
                    &[],
                    Some("the guard is in place now"),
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
        (1, 1, 0)
    );
    assert_eq!(
        reconciliation
            .transitions
            .iter()
            .map(|transition| transition.operation.as_str())
            .collect::<Vec<_>>(),
        ["create", "resolve"],
        "every proposal is recorded in submission order"
    );
    assert_eq!(
        reconciliation
            .transitions
            .iter()
            .map(|transition| transition.applied)
            .collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!(
        count(database.path(), "findings"),
        2,
        "the create still wrote its finding"
    );
    assert_eq!(stored_finding(database.path(), "new-key").state, "open");
    assert_eq!(finding_state(database.path(), &target.id).0, "open");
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    let payload = submission(vec![operation(
        "enrich",
        "target",
        &shown,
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
        &shown,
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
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
                &shown,
                &[&fixture.head],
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
fn a_top_level_commit_or_job_id_that_disagrees_refuses_the_submission() {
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    let rows = dump(database.path());
    let other_commit = git(fixture.repo(), &["rev-parse", "HEAD~1"])
        .trim()
        .to_owned();

    // FR-20 has the daemon derive these from the claim, so a caller that repeats
    // them must repeat them exactly; a disagreement is refused before any write.
    for (field, value) in [
        ("commit", other_commit.as_str()),
        ("job_id", "00000000-0000-4000-8000-000000000000"),
    ] {
        let mut fields = vec![
            ("verdict", Document::Text("passed")),
            (
                "operations",
                Document::Array(vec![operation("retain", "target", &shown, &[], None)]),
            ),
        ];
        if field == "commit" {
            fields.push(("commit", Document::Text(value)));
        } else {
            fields.push(("job_id", Document::Text(value)));
        }
        match database.reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &Document::Object(fields),
        ) {
            Err(Error::ReconcileMismatch { field: named, .. }) => assert_eq!(named, field),
            other => panic!("expected a `{field}` refusal, got {other:?}"),
        }
        assert_eq!(dump(database.path()), rows, "nothing is written");
    }

    // Repeating the claim's own values is accepted.
    let accepted = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &Document::Object(vec![
                ("verdict", Document::Text("passed")),
                ("job_id", Document::Text(&fixture.job.id)),
                ("commit", Document::Text(&fixture.head)),
                (
                    "operations",
                    Document::Array(vec![operation("retain", "target", &shown, &[], None)]),
                ),
            ]),
        )
        .expect("the claim's own values are accepted");
    assert_eq!(accepted.applied, 1);
}

#[test]
fn two_operations_for_one_finding_make_the_submission_invalid() {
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    let rows = dump(database.path());

    // One operation names the finding by its key and the other by its id: the
    // contract cannot see that they are one finding, so the store must.
    match database.reconcile(
        fixture.repo(),
        &fixture.job.id,
        &fixture.token,
        &submission(vec![
            operation("retain", "target", &shown, &[], None),
            operation("retain", &target.id, &shown, &[], None),
        ]),
    ) {
        Err(Error::DuplicateReconcileOperation { identifier }) => {
            assert_eq!(identifier, target.id)
        }
        other => panic!("expected the submission to be invalid, got {other:?}"),
    }
    assert_eq!(dump(database.path()), rows, "nothing is written");
    assert_eq!(
        finding_state(database.path(), &target.id),
        ("open".to_owned(), shown, 0)
    );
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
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
                create_operation("new-key", "src/api.ts", "target", &[&fixture.head]),
                operation(
                    "resolve",
                    "target",
                    &shown,
                    &[&fixture.head],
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
        ("open".to_owned(), shown, 0)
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
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);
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
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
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
    database
        .submit_job(&candidate.id, &head, "route")
        .expect("submit the router job");
    let (job, token) = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job")
    {
        Claim::Claimed { job, token } => (job, token),
        other => panic!("expected a claimed job, got {other:?}"),
    };
    match database.reconcile(
        repo,
        &job.id,
        &token,
        &submission(vec![create_operation(
            "new-key",
            "src/api.ts",
            "target",
            &[&head],
        )]),
    ) {
        Err(Error::JobNotReviewer { id, kind }) => {
            assert_eq!(id, job.id);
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "enrich",
                "target",
                &shown,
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

#[test]
fn transitions_are_listed_by_identifier_key_and_job() {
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "enrich",
                "target",
                &shown,
                &["evidence-1"],
                Some("the sink is reachable twice"),
            )]),
        )
        .expect("apply the enrichment");

    // A later attempt proposes a resolve that holds no evidence, so its refused
    // transition sits beside the applied one in the same finding's history.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let current = fingerprint_of(&read, "target");
    database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![
                operation(
                    "resolve",
                    "target",
                    &current,
                    &[],
                    Some("the guard is in place now"),
                ),
                // A create the same candidate already has: refused, and named by
                // no finding, so only the job history can show it.
                create_operation("target", "src/api.ts", "target", &[&fixture.head]),
            ]),
        )
        .expect("record the refused proposals");

    for history in [
        database.transitions(&target.id).expect("by identifier"),
        database.transitions("target").expect("by key"),
        database.key_transitions("target").expect("by key alone"),
    ] {
        assert_eq!(
            history
                .iter()
                .map(|transition| transition.operation.as_str())
                .collect::<Vec<_>>(),
            ["enrich", "resolve"],
            "a finding's own history lists its proposals in order"
        );
        assert_eq!(history[0].evidence, r#"["evidence-1"]"#);
        assert_eq!(history[0].attempt, 1, "every transition names its attempt");
        assert_eq!(
            history[1].rejection_reason.as_deref(),
            Some(MISSING_EVIDENCE_REASON)
        );
        assert_eq!(
            history[1].reason.as_deref(),
            Some("the guard is in place now")
        );
        assert_eq!(history[1].commit, fixture.head);
        assert_eq!(history[1].attempt, 2);
    }

    let job_history = database.job_transitions(&fixture.job.id).expect("by job");
    assert_eq!(
        job_history
            .iter()
            .map(|transition| transition.operation.as_str())
            .collect::<Vec<_>>(),
        ["enrich", "resolve", "create"],
        "a job's history lists every proposal, including a create no finding owns"
    );
    let refused_create = &job_history[2];
    assert_eq!(refused_create.finding_id, None);
    assert!(!refused_create.applied);
    assert_eq!(
        refused_create.duplicate_of.as_deref(),
        Some(target.id.as_str())
    );
    assert_eq!(refused_create.attempt, 2);
    assert!(
        database
            .transitions("no-such-finding")
            .expect("an unknown identifier lists nothing")
            .is_empty()
    );
}

#[test]
fn concurrent_reviewers_holding_one_fingerprint_apply_once() {
    // Two lenses reviewing one commit are two claims that can be shown the same
    // finding at the same fingerprint. FR-27 lets exactly one of them change it:
    // both submissions run in one immediate transaction, so the second sees the
    // revision the first wrote and is stale.
    let fixture = fixture();
    let mut database = fixture.database();
    let (first, _) = another_claim(&fixture, "review.correctness");
    let (second, _) = another_claim(&fixture, "review.resilience");
    // The queue's attempt budget is not what this test measures.
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    connection
        .execute("UPDATE jobs SET max_attempts = 1000", [])
        .expect("widen the attempt budget");
    drop(connection);

    for iteration in 0..20 {
        let key = format!("race-{iteration}");
        let target = finding(
            &mut database,
            &fixture,
            &key,
            "open",
            "src/api.ts",
            "target",
        );
        // Each lens claims again on its own job, so both hold a live lease.
        expire_lease(database.path(), &first.id);
        expire_lease(database.path(), &second.id);
        let first_token = match database
            .claim_job(Duration::from_secs(300))
            .expect("claim the first job")
        {
            Claim::Claimed { job, token } => {
                assert_eq!(job.id, first.id);
                token
            }
            other => panic!("expected the first job, got {other:?}"),
        };
        let first_read = read_history(&mut database, &fixture, &first, &first_token);
        let shown = fingerprint_of(&first_read, &key);
        let second_token = match database
            .claim_job(Duration::from_secs(300))
            .expect("claim the second job")
        {
            Claim::Claimed { job, token } => {
                assert_eq!(job.id, second.id);
                token
            }
            other => panic!("expected the second job, got {other:?}"),
        };
        let second_read = read_history(&mut database, &fixture, &second, &second_token);
        assert_eq!(
            fingerprint_of(&second_read, &key),
            shown,
            "both claims were shown the same state"
        );

        let repo = fixture.repo();
        let first_job = first.id.clone();
        let second_job = second.id.clone();
        // `inconclusive` changes the state and attaches no evidence, so nothing
        // but the revision and the recomputed fingerprint can distinguish the two
        // proposals.
        let response = submission(vec![operation(
            "inconclusive",
            &key,
            &shown,
            &[],
            Some("the runtime evidence is missing"),
        )]);
        let (first_result, second_result) = std::thread::scope(|scope| {
            let first_attempt = scope.spawn(|| {
                let mut database = Database::open(repo).expect("open the store");
                database.reconcile(repo, &first_job, &first_token, &response)
            });
            let second_attempt = scope.spawn(|| {
                let mut database = Database::open(repo).expect("open the store");
                database.reconcile(repo, &second_job, &second_token, &response)
            });
            (
                first_attempt.join().expect("first reviewer finished"),
                second_attempt.join().expect("second reviewer finished"),
            )
        });
        let applied = [&first_result, &second_result]
            .into_iter()
            .filter(|result| {
                result
                    .as_ref()
                    .is_ok_and(|reconciliation| reconciliation.applied == 1)
            })
            .count();
        let stale = [&first_result, &second_result]
            .into_iter()
            .filter(|result| {
                result
                    .as_ref()
                    .is_ok_and(|reconciliation| reconciliation.stale == 1)
            })
            .count();
        assert_eq!(
            (applied, stale),
            (1, 1),
            "iteration {iteration}: exactly one reviewer applies and the other is stale: {first_result:?} / {second_result:?}"
        );
        assert_eq!(
            finding_state(database.path(), &target.id),
            (
                "needs_revalidation".to_owned(),
                finding_fingerprint(&target.id, 1, "needs_revalidation", &[]),
                1
            ),
            "the winning transition landed exactly once"
        );
    }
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
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let path = database.path().to_path_buf();
    let previous = {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        connection
            .execute_batch(
                "DROP TABLE finding_transitions;
                 DROP TABLE finding_evidence;
                 DROP TABLE reconciliations;
                 DROP TABLE related_shown;
                 ALTER TABLE findings DROP COLUMN revision;
                 ALTER TABLE finding_symbols DROP COLUMN seen_commit;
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
    for table in [
        "reconciliations",
        "finding_transitions",
        "finding_evidence",
        "related_shown",
    ] {
        let rows: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count the migrated table");
        assert_eq!(rows, 0, "`{table}` is created empty");
    }
    let revisions: Vec<i64> = connection
        .prepare("SELECT revision FROM findings")
        .expect("prepare the revision query")
        .query_map([], |row| row.get(0))
        .expect("query the revisions")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the revisions");
    assert_eq!(
        revisions,
        [0],
        "an existing finding starts at revision zero, stated as its own state"
    );
    let seen: Vec<(String, Option<String>)> = connection
        .prepare("SELECT symbol_id, seen_commit FROM finding_symbols ORDER BY position")
        .expect("prepare the seen-commit query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query the seen commits")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the seen commits");
    assert_eq!(
        seen,
        [(
            symbol_id("src/api.ts", "target"),
            Some(fixture.head.clone())
        )],
        "a migrated scope cites the commit its finding was first seen at"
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
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);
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

/// The commit each of one finding's symbols was last verified to exist at.
fn seen_commits(path: &Path, finding_id: &str) -> Vec<(String, Option<String>)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare(
            "SELECT symbol_id, seen_commit FROM finding_symbols
              WHERE finding_id = ?1 ORDER BY position",
        )
        .expect("prepare the symbol query")
        .query_map([finding_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query the symbols")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the symbols")
}

/// A second candidate of the same repository, on its own branch at the base.
fn side_candidate(fixture: &Fixture) -> Candidate {
    let repo = fixture.repo();
    git(repo, &["branch", "side", &fixture.base]);
    let mut database = fixture.database();
    database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &fixture.base,
                branch: Some("side"),
                intent: None,
            },
        )
        .expect("open the side candidate")
}

/// One finding of the side candidate, scoped to the same symbol as the main one.
fn side_finding(
    database: &mut Database,
    fixture: &Fixture,
    side: &Candidate,
    key: &str,
) -> Finding {
    let scope = symbol_id("src/api.ts", "target");
    let fingerprint = format!("fingerprint-{key}");
    let title = format!("{key} finding");
    let detail = format!("evidence for {key}");
    database
        .record_finding(&NewFinding {
            candidate: &side.id,
            deduplication_key: key,
            state: "open",
            first_seen_commit: &fixture.head,
            evidence_fingerprint: &fingerprint,
            title: &title,
            detail: &detail,
            symbols: &[&scope],
        })
        .expect("record the side finding")
}

#[test]
fn evidence_citing_a_path_the_pin_does_not_have_cannot_resolve() {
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");

    // The path form binds evidence to the pin only when the pin carries the path:
    // a file the reviewer names and the commit does not have cites nothing.
    let missing = format!("{}:missing/nonexistent.ts", fixture.head);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&missing],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!((reconciliation.applied, reconciliation.refused), (0, 1));
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_PATH_NOT_FOUND_REASON),
        "a path the pinned commit does not have is not evidence"
    );
    assert_eq!(
        finding_state(database.path(), &target.id),
        ("open".to_owned(), "fingerprint-target".to_owned(), 0)
    );

    // A path that leaves the repository is not a repository path at all, and the
    // refusal is the same one: nothing is looked up outside the commit.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    let escaping = format!("{}:../escape.ts", fixture.head);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&escaping],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_PATH_NOT_FOUND_REASON)
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");

    // The pin's own path is the form that holds, so the same resolution applies.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    let present = format!("{}:src/api.ts", fixture.head);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&present],
                Some("the guard is in place now"),
            )]),
        )
        .expect("a path the pin does have binds the evidence");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));
    assert_eq!(finding_state(database.path(), &target.id).0, "resolved");
}

#[test]
fn a_branch_or_tag_named_like_the_pin_is_not_a_commit_reference() {
    let fixture = fixture();
    // Both a branch and a tag whose short name is hex digits and points at the
    // pin: resolving the id as a revision would accept them.
    git(fixture.repo(), &["branch", "deadbee", &fixture.head]);
    git(fixture.repo(), &["tag", "deadbee", &fixture.head]);
    let mut database = fixture.database();
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &["deadbee"],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_NOT_AT_COMMIT_REASON),
        "a ref named like a hex prefix names no object and so no commit"
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");

    // The same ref-only name in upper case is still no object prefix.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &["DEADBEE"],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_NOT_AT_COMMIT_REASON)
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");

    // The pin's own abbreviation is an object prefix in either case, so it still
    // names the pinned commit.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    let mixed_case = fixture.head[..7].to_uppercase();
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&mixed_case],
                Some("the guard is in place now"),
            )]),
        )
        .expect("hex digits are case-insensitive");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));
    assert_eq!(finding_state(database.path(), &target.id).0, "resolved");
}

#[test]
fn an_enrichment_cannot_plant_a_symbol_the_pin_never_defined() {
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
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    let ghost = symbol_id("src/loose.ts", "ghost");

    // A symbol the pinned commit does not define is not a scope the finding gains,
    // so the whole enrichment is refused and writes none of what it carried.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![enrichment(
                "target",
                &shown,
                &["evidence-1"],
                "the sink is reached twice",
                &[&ghost],
                "external callers only",
            )]),
        )
        .expect("the refusal is data");
    assert_eq!((reconciliation.applied, reconciliation.refused), (0, 1));
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(SYMBOL_NOT_FOUND_REASON)
    );
    assert_eq!(
        finding_symbols(database.path(), &target.id),
        [symbol_id("src/api.ts", "target")],
        "nothing was planted"
    );
    assert_eq!(
        finding_detail(database.path(), &target.id),
        "evidence for target",
        "a refused enrichment writes no detail"
    );
    assert_eq!(
        finding_state(database.path(), &target.id),
        ("open".to_owned(), "fingerprint-target".to_owned(), 0)
    );

    // A second reviewer cannot then rest an obsolete on that absence: the planted
    // symbol never entered the finding's scope, and the scope it does carry still
    // exists at the pin.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "obsolete",
                "target",
                &shown,
                &["source-fragment-7"],
                Some("the behavior no longer exists"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(OBSOLESCENCE_NOT_EVIDENT_REASON),
        "absence of a symbol that was never seen is not a disappearance"
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");
}

#[test]
fn a_create_needs_a_symbol_the_pinned_commit_defines() {
    // This head removed `target`, so a create that proposes it cites a symbol the
    // pin does not define, while `loose` still exists there.
    let fixture = removal_fixture();
    let mut database = fixture.database();
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![create_operation(
                "gone-key",
                "src/api.ts",
                "target",
                &[&fixture.head],
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(SYMBOL_NOT_FOUND_REASON)
    );
    assert_eq!(
        count(database.path(), "findings"),
        0,
        "no finding was created"
    );

    let token = next_claim(&mut database, &fixture.job);
    read_history(&mut database, &fixture, &fixture.job, &token);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![create_operation(
                "kept-key",
                "src/loose.ts",
                "loose",
                &[&fixture.head],
            )]),
        )
        .expect("a symbol the pin defines is a finding's scope");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));
    assert_eq!(count(database.path(), "findings"), 1);
    assert_eq!(
        seen_commits(
            database.path(),
            &stored_finding(database.path(), "kept-key").id
        ),
        [(
            symbol_id("src/loose.ts", "loose"),
            Some(fixture.head.clone())
        )],
        "a created finding records the commit its symbol was verified at"
    );
}

#[test]
fn an_obsolete_needs_a_symbol_that_was_seen_then_gone() {
    // `src/extra.ts#extra` exists at the first pin and is gone from the second: a
    // symbol that was verified to exist and then disappeared, which is what
    // obsolescence means.
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
    // The extractor also reports a file-stem symbol (`src/extra.ts#extra` would
    // survive any content), so the symbol that disappears is a named one.
    write(
        repo,
        "src/extra.ts",
        "export function helper() { return 5; }\n",
    );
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
    let first = commit(repo, "first pin");
    database
        .submit_job(&candidate.id, &first, "review.security")
        .expect("submit the first job");
    let (first_job, first_token) = claim_of(&mut database);
    let target = record_finding_at(
        &mut database,
        &candidate.id,
        &first,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    let read = read_history(&mut database, repo, &first_job, &first_token);
    let shown = fingerprint_of(&read, "target");
    let extra = symbol_id("src/extra.ts", "helper");
    let reconciliation = database
        .reconcile(
            repo,
            &first_job.id,
            &first_token,
            &submission(vec![enrichment(
                "target",
                &shown,
                &["evidence-1"],
                "extra reaches the sink",
                &[&extra],
                "external callers only",
            )]),
        )
        .expect("apply the enrichment");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));
    assert_eq!(
        seen_commits(database.path(), &target.id),
        [
            (symbol_id("src/api.ts", "target"), Some(first.clone())),
            (extra.clone(), Some(first.clone())),
        ],
        "the enrichment records the commit it verified the symbol at"
    );

    // The second pin keeps the file but no longer defines the symbol.
    write(repo, "src/extra.ts", "export const unrelated = 1;\n");
    let second = commit(repo, "second pin");
    assert_ne!(first, second);
    database
        .submit_job(&candidate.id, &second, "review.correctness")
        .expect("submit the second job");
    let (second_job, second_token) = claim_of(&mut database);
    let read = read_history(&mut database, repo, &second_job, &second_token);
    let shown = fingerprint_of(&read, "target");
    let reconciliation = database
        .reconcile(
            repo,
            &second_job.id,
            &second_token,
            &submission(vec![operation(
                "obsolete",
                "target",
                &shown,
                &["source-fragment-7"],
                Some("extra no longer exists at this commit"),
            )]),
        )
        .expect("a seen symbol that is gone justifies obsolescence");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (1, 0),
        "{:#?}",
        reconciliation.transitions
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "obsolete");
    assert_eq!(second_job.commit, second);
}

#[test]
fn an_obsolete_needs_a_symbol_whose_seeing_commit_is_recorded() {
    let fixture = removal_fixture();
    let mut database = fixture.database();
    let gone = finding(
        &mut database,
        &fixture,
        "gone",
        "open",
        "src/api.ts",
        "target",
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "gone");
    // A row whose seeing commit was never recorded witnesses nothing, so the same
    // absence cannot justify the same transition.
    {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute(
                "UPDATE finding_symbols SET seen_commit = NULL WHERE finding_id = ?1",
                [&gone.id],
            )
            .expect("forget the seeing commit");
    }
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "obsolete",
                "gone",
                &shown,
                &[&fixture.head],
                Some("the symbol no longer exists at this commit"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(OBSOLESCENCE_NOT_EVIDENT_REASON)
    );
    assert_eq!(finding_state(database.path(), &gone.id).0, "open");

    // With the commit it was seen at recorded, the same disappearance holds.
    {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute(
                "UPDATE finding_symbols SET seen_commit = ?2 WHERE finding_id = ?1",
                rusqlite::params![gone.id, fixture.head],
            )
            .expect("record the seeing commit");
    }
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "gone");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "obsolete",
                "gone",
                &shown,
                &[&fixture.head],
                Some("the symbol no longer exists at this commit"),
            )]),
        )
        .expect("a recorded seeing commit carries the disappearance");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));
    assert_eq!(finding_state(database.path(), &gone.id).0, "obsolete");
}

#[test]
fn an_unshown_target_is_refused_without_naming_its_stored_state() {
    let fixture = fixture();
    let mut database = fixture.database();
    let first = finding(
        &mut database,
        &fixture,
        "first",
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
    finding(
        &mut database,
        &fixture,
        "second",
        "open",
        "src/api.ts",
        "target",
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let borrowed = fingerprint_of(&read, "second");

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                operation("retain", "outside", "not-a-shown-fingerprint", &[], None),
                operation(
                    "resolve",
                    "first",
                    &borrowed,
                    &[&fixture.head],
                    Some("the guard is in place now"),
                ),
            ]),
        )
        .expect("both refusals are data");
    assert_eq!((reconciliation.applied, reconciliation.refused), (0, 2));

    // The refusal names the proposal's own identifier and none of the stored state
    // of the finding it named: the claim was not shown that finding.
    let unshown = &reconciliation.transitions[0];
    assert_eq!(
        unshown.rejection_reason.as_deref(),
        Some(format!("{FINDING_NOT_SHOWN_REASON}:outside").as_str())
    );
    assert_eq!(unshown.finding_id, None);
    assert_eq!(unshown.from_state, None);
    assert_eq!(unshown.to_state, None);
    assert_eq!(unshown.fingerprint_current, None);
    assert_eq!(
        unshown.fingerprint_seen.as_deref(),
        Some("not-a-shown-fingerprint"),
        "the value the proposal wrote is its own"
    );
    let borrowed_row = &reconciliation.transitions[1];
    assert_eq!(
        borrowed_row.rejection_reason.as_deref(),
        Some(format!("{FINGERPRINT_NOT_SHOWN_REASON}:first").as_str())
    );
    assert_eq!(borrowed_row.finding_id, None);
    assert_eq!(borrowed_row.from_state, None);
    assert_eq!(borrowed_row.to_state, None);
    assert_eq!(borrowed_row.fingerprint_current, None);

    let rendered = format!("{:?}", &reconciliation.transitions[..2]);
    for leaked in [
        outside.id.as_str(),
        first.id.as_str(),
        outside.evidence_fingerprint.as_str(),
        first.evidence_fingerprint.as_str(),
    ] {
        assert!(
            !rendered.contains(leaked),
            "`{leaked}` is stored state the claim was not shown: {rendered}"
        );
    }
    assert_eq!(finding_state(database.path(), &outside.id).0, "open");
    assert_eq!(finding_state(database.path(), &first.id).0, "open");
    assert_eq!(
        violation_rows(database.path()),
        vec![
            (
                fixture.job.id.clone(),
                "rg_submit".to_owned(),
                FINDING_NOT_SHOWN_REASON.to_owned()
            ),
            (
                fixture.job.id.clone(),
                "rg_submit".to_owned(),
                FINGERPRINT_NOT_SHOWN_REASON.to_owned()
            ),
        ],
        "both refusals are still protocol breaches, recorded without stored state"
    );
}

#[test]
fn an_operation_on_another_candidates_finding_is_refused_but_not_a_violation() {
    let fixture = fixture();
    let side = side_candidate(&fixture);
    let mut database = fixture.database();
    finding(
        &mut database,
        &fixture,
        "own",
        "open",
        "src/api.ts",
        "target",
    );
    let foreign = side_finding(&mut database, &fixture, &side, "foreign");
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    assert!(
        read.findings.iter().any(|finding| finding.id == foreign.id),
        "another candidate's finding is read-only context for this one"
    );
    let shown = fingerprint_of(&read, "foreign");

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation("retain", "foreign", &shown, &[], None)]),
        )
        .expect("the refusal is data");
    assert_eq!((reconciliation.applied, reconciliation.refused), (0, 1));
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(FINDING_OTHER_CANDIDATE_REASON)
    );
    assert_eq!(
        reconciliation.transitions[0].finding_id.as_deref(),
        Some(foreign.id.as_str()),
        "the refusal is history of the finding it named"
    );
    assert_eq!(
        finding_state(database.path(), &foreign.id),
        ("open".to_owned(), "fingerprint-foreign".to_owned(), 0)
    );
    assert!(
        violation_rows(database.path()).is_empty(),
        "the reviewer was shown it, so naming it is not a protocol breach"
    );
}

#[test]
fn a_create_for_another_candidates_key_makes_this_candidates_finding() {
    let fixture = fixture();
    let side = side_candidate(&fixture);
    let mut database = fixture.database();
    let own = finding(
        &mut database,
        &fixture,
        "own-key",
        "open",
        "src/api.ts",
        "target",
    );
    let foreign = side_finding(&mut database, &fixture, &side, "side-key");
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);

    // The deduplication key is per candidate: this candidate's own finding is what
    // a create for its key duplicates.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![create_operation(
                "own-key",
                "src/api.ts",
                "target",
                &[&fixture.head],
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(format!("{DUPLICATE_OF_PREFIX}{}", own.id).as_str())
    );

    // Another candidate's key is not this candidate's duplicate, so the create
    // makes this candidate's own finding with that key.
    let token = next_claim(&mut database, &fixture.job);
    read_history(&mut database, &fixture, &fixture.job, &token);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![create_operation(
                "side-key",
                "src/api.ts",
                "target",
                &[&fixture.head],
            )]),
        )
        .expect("apply the create");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));
    let connection = rusqlite::Connection::open(database.path()).expect("open the store");
    let candidates: Vec<String> = connection
        .prepare(
            "SELECT candidate_id FROM findings WHERE deduplication_key = 'side-key' ORDER BY rowid",
        )
        .expect("prepare the candidate query")
        .query_map([], |row| row.get(0))
        .expect("query the candidates")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the candidates");
    assert_eq!(
        candidates,
        [foreign.candidate_id.clone(), fixture.candidate.id.clone()],
        "one finding per candidate, the side one untouched"
    );

    // Now that this candidate has its own finding under that key, its claim
    // reaches that one: a key is per candidate, and the older finding of the other
    // candidate is not what this candidate's reviewer is operating on.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let own = read
        .findings
        .iter()
        .find(|candidate| {
            candidate.deduplication_key == "side-key"
                && candidate.candidate_id == fixture.candidate.id
        })
        .expect("this candidate's own finding is in the read");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "retain",
                "side-key",
                &own.evidence_fingerprint,
                &[],
                None,
            )]),
        )
        .expect("operate on this candidate's own finding");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));
    assert_eq!(
        reconciliation.transitions[0].finding_id.as_deref(),
        Some(own.id.as_str()),
        "the key names this candidate's finding, not the other candidate's"
    );
    assert_eq!(
        finding_state(database.path(), &foreign.id),
        ("open".to_owned(), "fingerprint-side-key".to_owned(), 0),
        "the other candidate's finding is untouched"
    );
}
