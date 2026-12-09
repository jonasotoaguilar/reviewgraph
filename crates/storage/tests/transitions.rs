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
    CODE_UNCHANGED_REASON, CONDITION_NOT_RETURNED_REASON, DUPLICATE_OF_PREFIX,
    EVIDENCE_ALREADY_ATTACHED_REASON, EVIDENCE_NOT_AT_COMMIT_REASON, EVIDENCE_NOT_IN_SCOPE_REASON,
    EVIDENCE_NOT_VERIFIABLE_REASON, EVIDENCE_PATH_NOT_FOUND_REASON, FINDING_NOT_SHOWN_REASON,
    FINDING_OTHER_CANDIDATE_REASON, FINGERPRINT_NOT_SHOWN_REASON, INVALID_STATE_REASON,
    MISSING_EVIDENCE_REASON, MISSING_REASON_REASON, NO_BASELINE_REASON,
    OBSOLESCENCE_NOT_EVIDENT_REASON, RESOLVE_TARGET_GONE_REASON, STALE_REASON,
    SYMBOL_NOT_FOUND_REASON, finding_fingerprint, symbol_id,
};
use reviewgraph_storage::{
    Candidate, Claim, Database, Error, Finding, Job, NewFinding, OpenCandidate, RelatedFindings,
    SCHEMA_VERSION, VerificationStatus, database_path,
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

/// A citation of a source path the fixture's change shows.
fn changed(fixture: &Fixture) -> String {
    format!("{}:src/api.ts", fixture.head)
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

/// The same create, judged by `check` instead of the security default.
fn create_under<'a>(
    key: &'a str,
    check: &'a str,
    path: &'a str,
    symbol: &'a str,
    evidence: &[&'a str],
) -> Document<'a> {
    match create_operation(key, path, symbol, evidence) {
        Document::Object(mut fields) => {
            for (name, value) in fields.iter_mut() {
                if *name == "check_id" {
                    *value = Document::Text(check);
                }
            }
            Document::Object(fields)
        }
        other => other,
    }
}

/// A commit-path citation of `path` at `commit`: the only form a closure accepts.
fn citation(commit: &str, path: &str) -> String {
    format!("{commit}:{path}")
}

/// A `create` that also gives a reason, which an opaque evidence id needs.
fn create_operation_with_reason<'a>(
    key: &'a str,
    path: &'a str,
    symbol: &'a str,
    evidence: &[&'a str],
    reason: &'a str,
) -> Document<'a> {
    let mut operation = create_operation(key, path, symbol, evidence);
    if let Document::Object(fields) = &mut operation {
        fields.push(("reason", Document::Text(reason)));
    }
    operation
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
        &fixture.base,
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
    record_finding_with(
        database,
        candidate,
        commit,
        key,
        state,
        &[&symbol_id(file, name)],
    )
}

/// Record one finding carrying exactly `scopes` at the given commit.
fn record_finding_with(
    database: &mut Database,
    candidate: &str,
    commit: &str,
    key: &str,
    state: &str,
    scopes: &[&str],
) -> Finding {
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
            symbols: scopes,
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

/// How many stored findings carry one deduplication key.
fn stored_keys(path: &Path, key: &str) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(
            "SELECT count(*) FROM findings WHERE deduplication_key = ?1",
            [key],
            |row| row.get(0),
        )
        .expect("count the findings")
}

fn stored_finding(path: &Path, key: &str) -> Finding {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(
            "SELECT id, candidate_id, deduplication_key, state, first_seen_commit,
                    evidence_fingerprint, title, detail, revision, verification_status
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
                    verification_status: VerificationStatus::parse(&row.get::<_, String>(9)?)
                        .expect("a stored verification status is one of the seven"),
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
                create_operation(
                    "new-key",
                    "src/api.ts",
                    "target",
                    &["identity-paths", &changed(&fixture)],
                ),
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
        finding_fingerprint(
            &created.id,
            0,
            "open",
            &["identity-paths".to_owned(), changed(&fixture)]
        )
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
                &[&citation(&fixture.head, "src/api.ts")],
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
                &[&citation(&fixture.head, "src/api.ts")],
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
fn evidence_is_a_citation_and_the_findings_own_code_decides() {
    let fixture = fixture();
    let mut database = fixture.database();
    // One finding whose code changed since it was seen, and one seen at the pin
    // itself so its code is exactly what the pin holds.
    let changed = finding(
        &mut database,
        &fixture,
        "changed",
        "open",
        "src/api.ts",
        "target",
    );
    let unchanged = record_finding_with(
        &mut database,
        &fixture.candidate.id,
        &fixture.head,
        "unchanged",
        "open",
        &[&symbol_id("src/api.ts", "target")],
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let changed_shown = fingerprint_of(&read, "changed");

    // A commit reference that is not the pin is refused: it cites another commit.
    let other = git(fixture.repo(), &["rev-parse", "HEAD~1"])
        .trim()
        .to_owned();
    assert_ne!(other, fixture.head);
    let abbreviated = other[..8].to_owned();
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "changed",
                &changed_shown,
                &[&abbreviated],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_NOT_AT_COMMIT_REASON),
        "an abbreviated id of another commit is not the pinned commit"
    );

    // An opaque identifier beside a reason is a citation, and here a verifiable one
    // accompanies it. The finding's own code still decides, and this finding's code
    // is unchanged.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "unchanged");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "unchanged",
                &shown,
                &[&citation(&fixture.head, "src/api.ts"), "source-fragment-7"],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(CODE_UNCHANGED_REASON),
        "the citation is accepted, and the unchanged code is what refuses"
    );
    assert_eq!(finding_state(database.path(), &unchanged.id).0, "open");

    // A path at the pinned commit is the other form of citation that binds there.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "changed");
    let path_at_commit = format!("{}:src/api.ts", fixture.head);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "changed",
                &shown,
                &[&path_at_commit],
                Some("the guard is in place now"),
            )]),
        )
        .expect("a path the pin carries is a citation of this finding");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));
    assert_eq!(finding_state(database.path(), &changed.id).0, "resolved");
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
                    &[&citation(&fixture.head, "src/api.ts")],
                    Some("the symbol no longer exists at this commit"),
                ),
                operation(
                    "obsolete",
                    "kept",
                    &kept_shown,
                    &[&citation(&fixture.head, "src/loose.ts")],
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
                &["identity-paths", &changed(&fixture)],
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
fn a_reopen_needs_the_original_condition_back() {
    // base: `target` returns 1 and `other` returns 2. First pin: `target` returns 9.
    // Second pin: `target` returns 1 again while `other` moved on, so the finding is
    // still read there and the code it is about is back.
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
    // Both scopes move at the first pin, so the original condition cannot be read
    // back from the one that stayed put.
    write(
        repo,
        "src/api.ts",
        "export function target() { return 9; }\nexport function other() { return 7; }\n",
    );
    let first = commit(repo, "first pin");
    database
        .submit_job(&candidate.id, &first, "review.security")
        .expect("submit the first job");
    let (job, token) = claim_of(&mut database);
    let target = record_finding_with(
        &mut database,
        &candidate.id,
        &base,
        "target",
        "open",
        &[
            &symbol_id("src/api.ts", "target"),
            &symbol_id("src/api.ts", "other"),
        ],
    );
    let read = read_history(&mut database, repo, &job, &token);
    let shown = fingerprint_of(&read, "target");

    let reconciliation = database
        .reconcile(
            repo,
            &job.id,
            &token,
            &submission(vec![operation("reopen", "target", &shown, &[&first], None)]),
        )
        .expect("a reopen from open is a refusal, not an error");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(INVALID_STATE_REASON)
    );

    let token = next_claim(&mut database, &job);
    let read = read_history(&mut database, repo, &job, &token);
    let shown = fingerprint_of(&read, "target");
    let resolved = database
        .reconcile(
            repo,
            &job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&citation(&first, "src/api.ts")],
                Some("the guard is in place now"),
            )]),
        )
        .expect("resolve the changed code");
    assert_eq!((resolved.applied, resolved.refused), (1, 0));

    // At the same pin the code is still the changed one, so the original condition
    // has not returned and the reopen is refused.
    let token = next_claim(&mut database, &job);
    let read = read_history(&mut database, repo, &job, &token);
    let current = fingerprint_of(&read, "target");
    let reconciliation = database
        .reconcile(
            repo,
            &job.id,
            &token,
            &submission(vec![operation(
                "reopen",
                "target",
                &current,
                &[&first],
                Some("the guard was removed again"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(CONDITION_NOT_RETURNED_REASON)
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "resolved");

    // The next pin restores `target` while `other` stays where the first pin put
    // it: the finding is still read there and the original condition is back.
    write(
        repo,
        "src/api.ts",
        "export function target() { return 1; }\nexport function other() { return 7; }\n",
    );
    let restored = commit(repo, "restore the original body");
    database
        .submit_job(&candidate.id, &restored, "review.correctness")
        .expect("submit the job at the restored pin");
    let (job, token) = claim_of(&mut database);
    let read = read_history(&mut database, repo, &job, &token);
    let current = fingerprint_of(&read, "target");
    let reopened = database
        .reconcile(
            repo,
            &job.id,
            &token,
            &submission(vec![operation(
                "reopen",
                "target",
                &current,
                &[&restored],
                Some("the guard was removed again"),
            )]),
        )
        .expect("reopen the resolved finding");
    assert_eq!(
        (reopened.applied, reopened.refused),
        (1, 0),
        "{:#?}",
        reopened.transitions
    );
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
    // An identifier that names nothing is refused exactly as a finding this claim
    // was not shown: same string, same shape, so a proposal cannot be used to learn
    // whether a finding exists.
    assert_eq!(
        reconciliation.transitions[1].rejection_reason,
        reconciliation.transitions[0]
            .rejection_reason
            .as_deref()
            .map(|reason| reason.replace(":outside", ":no-such-finding")),
        "the two refusals are byte-identical but for the identifier the proposal wrote"
    );
    assert_eq!(
        reconciliation.transitions[1].rejection_reason.as_deref(),
        Some(format!("{FINDING_NOT_SHOWN_REASON}:no-such-finding").as_str())
    );
    assert_eq!(reconciliation.transitions[1].finding_id, None);
    assert_eq!(reconciliation.transitions[1].fingerprint_current, None);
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
                FINDING_NOT_SHOWN_REASON.to_owned()
            )
        ],
        "naming an unshown finding, or one that does not exist, is one protocol violation each"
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
                create_operation(
                    "new-key",
                    "src/api.ts",
                    "target",
                    &["identity-paths", &changed(&fixture)],
                ),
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
                &[&citation(&fixture.head, "src/api.ts")],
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
                create_operation(
                    "new-key",
                    "src/api.ts",
                    "target",
                    &["identity-paths", &changed(&fixture)],
                ),
                operation(
                    "resolve",
                    "target",
                    &shown,
                    &[&citation(&fixture.head, "src/api.ts")],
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
                create_operation("target", "src/api.ts", "target", &[&changed(&fixture)]),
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
    rewind_to_schema_eleven(&path);
    let previous = {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        legacy_rows(&connection)
    };

    let database = Database::open(fixture.repo()).expect("open the migrated store");
    assert_eq!(database.path(), path);
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the schema version");
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    assert_eq!(version, 20);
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
    let seen: Vec<(String, Option<String>, Option<String>, String)> = connection
        .prepare(
            "SELECT symbol_id, seen_commit, seen_hash, origin FROM finding_symbols
              ORDER BY position",
        )
        .expect("prepare the scope query")
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("query the scopes")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the scopes");
    assert_eq!(
        seen,
        [(
            symbol_id("src/api.ts", "target"),
            Some(fixture.base.clone()),
            None,
            "primary".to_owned()
        )],
        "a migrated scope keeps the commit its finding was first seen at, carries no \
         inferred source hash, and belongs to the finding itself"
    );
}

/// Rewind one store to the schema eleven shape, as a store created before this slice.
fn rewind_to_schema_eleven(path: &Path) {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .execute_batch(
            "DROP TABLE verification_runs;
             DROP TABLE verification_targets;
             ALTER TABLE findings DROP COLUMN verification_status;
             DROP TABLE finding_transitions;
             DROP TABLE finding_evidence;
             DROP TABLE reconciliations;
             DROP TABLE related_shown;
             ALTER TABLE findings DROP COLUMN revision;
             ALTER TABLE finding_symbols DROP COLUMN seen_commit;
             ALTER TABLE finding_symbols DROP COLUMN seen_hash;
             ALTER TABLE finding_symbols DROP COLUMN origin;
             ALTER TABLE analyses DROP COLUMN related_at;
             DROP TABLE routing_observations;
             DROP TABLE routing_refusals;
             DROP TABLE coverage_dependencies;
             DROP TABLE coverage_evidence;
             DROP TABLE coverage_units;
             DROP TABLE coverage_history_dependencies;
             DROP TABLE coverage_history_evidence;
             DROP TABLE coverage_history;
             DROP TABLE analysis_modules;
             DROP TABLE annotation_gaps;
             DROP TABLE annotation_evidence;
             DROP TABLE annotation_checks;
             DROP TABLE annotation_edges;
             DROP TABLE annotation_nodes;
             DROP INDEX scans_identity;
             DROP INDEX scan_units_identity;
             DROP TABLE scan_promotions;
             DROP TABLE scan_evidence;
             DROP TABLE scan_units;
             DROP TABLE scan_tasks;
             DROP TABLE scans;
             DROP TABLE annotations;
             PRAGMA user_version = 11;",
        )
        .expect("rewind the schema to version eleven");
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
fn seen_commits(path: &Path, finding_id: &str) -> Vec<(String, Option<String>, Option<bool>)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare(
            "SELECT symbol_id, seen_commit, seen_hash IS NOT NULL FROM finding_symbols
              WHERE finding_id = ?1 ORDER BY position",
        )
        .expect("prepare the symbol query")
        .query_map([finding_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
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
                &[&format!("{mixed_case}:src/api.ts")],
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
                &[&citation(&fixture.head, "src/api.ts")],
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
                &["identity-paths", &changed(&fixture)],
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
                &["identity-paths", &changed(&fixture)],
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
            Some(fixture.head.clone()),
            Some(true)
        )],
        "a created finding records the commit and the source hash it verified"
    );
}

#[test]
fn an_obsolete_needs_the_findings_own_code_gone_not_a_renamed_neighbour() {
    // Two pins above the base. The first changes `target` and defines `helper`; the
    // second renames `helper` and leaves `target` alone. The finding is about
    // `target`, so nothing about `helper` — enriched or renamed — can close it.
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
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
    let (job, token) = claim_of(&mut database);
    let target = record_finding_with(
        &mut database,
        &candidate.id,
        &base,
        "target",
        "open",
        &[
            &symbol_id("src/api.ts", "target"),
            &symbol_id("src/loose.ts", "loose"),
        ],
    );
    let read = read_history(&mut database, repo, &job, &token);
    let shown = fingerprint_of(&read, "target");
    let helper = symbol_id("src/extra.ts", "helper");
    let enriched = database
        .reconcile(
            repo,
            &job.id,
            &token,
            &submission(vec![enrichment(
                "target",
                &shown,
                &["evidence-1"],
                "extra reaches the sink",
                &[&helper],
                "external callers only",
            )]),
        )
        .expect("a symbol the pin defines can be enriched");
    assert_eq!(
        (enriched.applied, enriched.refused),
        (1, 0),
        "{:#?}",
        enriched.transitions
    );
    assert_eq!(
        seen_commits(database.path(), &target.id),
        [
            (
                symbol_id("src/api.ts", "target"),
                Some(base.clone()),
                Some(true)
            ),
            (
                symbol_id("src/loose.ts", "loose"),
                Some(base.clone()),
                Some(true)
            ),
            (helper.clone(), Some(first.clone()), Some(true)),
        ],
        "the enrichment records the pinned commit it verified the symbol at"
    );

    // The second pin renames the helper and leaves `target` alone.
    write(
        repo,
        "src/extra.ts",
        "export function helperRenamed() { return 5; }\n",
    );
    let second = commit(repo, "second pin");
    database
        .submit_job(&candidate.id, &second, "review.correctness")
        .expect("submit the second job");
    let (job, token) = claim_of(&mut database);
    let read = read_history(&mut database, repo, &job, &token);
    let shown = fingerprint_of(&read, "target");
    let reconciliation = database
        .reconcile(
            repo,
            &job.id,
            &token,
            &submission(vec![operation(
                "obsolete",
                "target",
                &shown,
                &[&citation(&second, "src/api.ts")],
                Some("helper no longer exists at this commit"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(OBSOLESCENCE_NOT_EVIDENT_REASON),
        "an enriched symbol never justifies closing the finding it was added to"
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");
}

#[test]
fn an_obsolete_needs_a_seeing_commit_on_the_pins_history() {
    let fixture = removal_fixture();
    let repo = fixture.repo();
    // A sibling line of history: the symbol exists there, but that commit is not an
    // ancestor of the pin, so it says nothing about what the pin lost.
    git(repo, &["branch", "side", &fixture.base]);
    git(repo, &["checkout", "-q", "side"]);
    write(
        repo,
        "src/elsewhere.ts",
        "export function elsewhere() { return 1; }\n",
    );
    let sibling = commit(repo, "sibling");
    git(repo, &["checkout", "-q", "main"]);

    let mut database = fixture.database();
    let gone = record_finding_at(
        &mut database,
        &fixture.candidate.id,
        &sibling,
        "gone",
        "open",
        "src/api.ts",
        "target",
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "gone");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "obsolete",
                "gone",
                &shown,
                &[&citation(&fixture.head, "src/api.ts")],
                Some("the symbol no longer exists at this commit"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(OBSOLESCENCE_NOT_EVIDENT_REASON),
        "a commit off the pin's history proves no disappearance at the pin"
    );
    assert_eq!(finding_state(database.path(), &gone.id).0, "open");
}

#[test]
fn a_scope_without_a_source_hash_has_no_baseline() {
    let fixture = removal_fixture();
    let mut database = fixture.database();
    // The seam read an unreadable commit, so the scope records where it was seen but
    // not what it was: nothing about its code can be said.
    let gone = record_finding_at(
        &mut database,
        &fixture.candidate.id,
        "0000000000000000000000000000000000000000",
        "gone",
        "open",
        "src/api.ts",
        "target",
    );
    assert_eq!(
        seen_commits(database.path(), &gone.id),
        [(
            symbol_id("src/api.ts", "target"),
            Some("0000000000000000000000000000000000000000".to_owned()),
            Some(false)
        )],
        "an unreadable commit leaves the source hash unset"
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "gone");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "obsolete",
                "gone",
                &shown,
                &[&citation(&fixture.head, "src/api.ts")],
                Some("the symbol no longer exists at this commit"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(NO_BASELINE_REASON),
        "a scope with no source hash is unknown, not absent"
    );
    assert_eq!(finding_state(database.path(), &gone.id).0, "open");

    // The same row refuses a resolve, whatever the pin holds.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "gone");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "gone",
                &shown,
                &[&citation(&fixture.head, "src/api.ts")],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(NO_BASELINE_REASON)
    );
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
fn a_create_deduplicates_against_what_the_claim_was_shown() {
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
    // One finding of the other candidate shares this claim's scope, so the reviewer
    // sees it; another is scoped to a file this claim's change never reaches.
    let shown_foreign = side_finding(&mut database, &fixture, &side, "side-key");
    let hidden_foreign = record_finding_at(
        &mut database,
        &side.id,
        &fixture.head,
        "hidden-key",
        "open",
        "src/loose.ts",
        "loose",
    );
    {
        // One create per claim attempt, so the job is allowed enough of them.
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute("UPDATE jobs SET max_attempts = 1000", [])
            .expect("widen the attempt limit");
    }
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    assert!(
        read.findings
            .iter()
            .any(|candidate| candidate.id == shown_foreign.id),
        "the foreign finding this claim shares a scope with is read as context"
    );
    assert!(
        !read
            .findings
            .iter()
            .any(|candidate| candidate.id == hidden_foreign.id),
        "the foreign finding outside this claim's scope is not read"
    );

    // This candidate's own finding is what its key duplicates.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![create_operation(
                "own-key",
                "src/api.ts",
                "target",
                &["identity-paths", &changed(&fixture)],
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(format!("{DUPLICATE_OF_PREFIX}{}", own.id).as_str())
    );

    // A key this claim was shown names a finding the reviewer already knows, even
    // when it belongs to another candidate: nothing is created, and the refusal
    // points at the finding it names so the transition can cite it.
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
                &["identity-paths", &changed(&fixture)],
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(format!("{DUPLICATE_OF_PREFIX}{}", shown_foreign.id).as_str()),
        "a shown foreign key is refused against the finding it names"
    );
    assert_eq!(
        count(database.path(), "findings"),
        3,
        "nothing was created for the key this claim was shown"
    );
    let keyed: i64 = {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .query_row(
                "SELECT count(*) FROM findings WHERE deduplication_key = 'side-key'",
                [],
                |row| row.get(0),
            )
            .expect("count the key")
    };
    assert_eq!(
        keyed, 1,
        "exactly one finding carries the key this claim was shown"
    );

    // This candidate's own finding is still a duplicate when its scope kept it out
    // of this claim's read, but the refusal may name only the key the proposal wrote:
    // its id, state, fingerprint and symbols were never read by this claim.
    let hidden_own = record_finding_at(
        &mut database,
        &fixture.candidate.id,
        &fixture.base,
        "hidden-own",
        "resolved",
        "src/loose.ts",
        "loose",
    );
    let token = next_claim(&mut database, &fixture.job);
    read_history(&mut database, &fixture, &fixture.job, &token);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![create_operation(
                "hidden-own",
                "src/loose.ts",
                "loose",
                &["identity-paths", &changed(&fixture)],
            )]),
        )
        .expect("the refusal is data");
    let refusal = &reconciliation.transitions[0];
    assert_eq!(
        refusal.rejection_reason.as_deref(),
        Some(format!("{DUPLICATE_OF_PREFIX}hidden-own").as_str()),
        "an unshown duplicate is named by the key the proposal wrote"
    );
    assert_eq!(refusal.duplicate_of.as_deref(), Some("hidden-own"));
    assert_eq!(refusal.finding_id, None);
    assert_eq!(refusal.from_state, None);
    let rendered = format!("{refusal:?}");
    for leaked in [
        hidden_own.id.as_str(),
        hidden_own.evidence_fingerprint.as_str(),
        hidden_own.state.as_str(),
        symbol_id("src/loose.ts", "loose").as_str(),
    ] {
        assert!(
            !rendered.contains(leaked),
            "`{leaked}` is stored state this claim was not shown: {rendered}"
        );
    }

    // A foreign key this claim was never shown cannot be deduplicated against, so
    // the create makes this candidate's own finding with that key.
    let token = next_claim(&mut database, &fixture.job);
    read_history(&mut database, &fixture, &fixture.job, &token);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![create_operation(
                "hidden-key",
                "src/loose.ts",
                "loose",
                &["identity-paths", &changed(&fixture)],
            )]),
        )
        .expect("apply the create");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (1, 0),
        "{:#?}",
        reconciliation.transitions
    );
    let connection = rusqlite::Connection::open(database.path()).expect("open the store");
    let candidates: Vec<String> = connection
        .prepare(
            "SELECT candidate_id FROM findings WHERE deduplication_key = 'hidden-key'
              ORDER BY rowid",
        )
        .expect("prepare the candidate query")
        .query_map([], |row| row.get(0))
        .expect("query the candidates")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the candidates");
    assert_eq!(
        candidates,
        [
            hidden_foreign.candidate_id.clone(),
            fixture.candidate.id.clone()
        ],
        "one finding per candidate, the foreign one untouched"
    );
}

#[test]
fn resolve_refuses_citations_that_are_not_the_findings_code() {
    // The finding was seen at the pin's own body, so its code is unchanged whatever
    // a citation points at. The five ways an attacker dressed up a citation before
    // are all refused, and the finding stays open.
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
    // A directory, a gitlink and a dangling symlink all exist in the pin's tree.
    let pin = commit(repo, "pin with a directory");
    git(
        repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{pin},vendor/sub"),
        ],
    );
    std::os::unix::fs::symlink("missing-target.ts", repo.join("dangling.ts"))
        .expect("create a dangling symlink");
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
            "pin with a gitlink and a symlink",
        ],
    );
    let pin = git(repo, &["rev-parse", "HEAD"]).trim().to_owned();
    database
        .submit_job(&candidate.id, &pin, "review.security")
        .expect("submit the job");
    let (job, token) = claim_of(&mut database);
    {
        // One citation per claim attempt, so the job is allowed enough of them.
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute("UPDATE jobs SET max_attempts = 1000", [])
            .expect("widen the attempt limit");
    }
    let target = record_finding_with(
        &mut database,
        &candidate.id,
        &pin,
        "target",
        "open",
        &[&symbol_id("src/api.ts", "target")],
    );

    let cases = [
        // Only the bare pin: a commit citation, but it names no path, so it cannot
        // stand as the evidence a closure needs.
        (pin.clone(), EVIDENCE_NOT_VERIFIABLE_REASON),
        // An existing file the finding is not about.
        (format!("{pin}:src/loose.ts"), EVIDENCE_NOT_IN_SCOPE_REASON),
        // A directory: the entry is a tree, not the file a citation names.
        (format!("{pin}:src"), EVIDENCE_PATH_NOT_FOUND_REASON),
        // A gitlink: the pin's tree has the entry, the commit has no file there.
        (format!("{pin}:vendor/sub"), EVIDENCE_PATH_NOT_FOUND_REASON),
        // A dangling symlink is a link target, never the file it names.
        (format!("{pin}:dangling.ts"), EVIDENCE_PATH_NOT_FOUND_REASON),
        // The same citation with the sha in upper case is the same citation.
        (
            format!("{}:src/loose.ts", pin.to_uppercase()),
            EVIDENCE_NOT_IN_SCOPE_REASON,
        ),
        (pin.to_uppercase(), EVIDENCE_NOT_VERIFIABLE_REASON),
    ];
    for (index, (evidence, expected)) in cases.iter().enumerate() {
        let (job, token) = if index == 0 {
            (job.clone(), token.clone())
        } else {
            let token = next_claim(&mut database, &job);
            (job.clone(), token)
        };
        let read = read_history(&mut database, repo, &job, &token);
        let shown = fingerprint_of(&read, "target");
        let reconciliation = database
            .reconcile(
                repo,
                &job.id,
                &token,
                &submission(vec![operation(
                    "resolve",
                    "target",
                    &shown,
                    &[evidence],
                    Some("the guard is in place now"),
                )]),
            )
            .expect("the refusal is data");
        assert_eq!(
            reconciliation.transitions[0].rejection_reason.as_deref(),
            Some(*expected),
            "citation `{evidence}` is refused"
        );
        assert_eq!(
            finding_state(database.path(), &target.id),
            ("open".to_owned(), "fingerprint-target".to_owned(), 0),
            "citation `{evidence}` changes nothing"
        );
    }
}

#[test]
fn a_resolve_needs_the_code_to_exist() {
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
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "gone",
                &shown,
                &[&citation(&fixture.head, "src/api.ts")],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(RESOLVE_TARGET_GONE_REASON),
        "there is no changed code to resolve when the code is gone"
    );
    assert_eq!(finding_state(database.path(), &gone.id).0, "open");
}

#[test]
fn an_obsolete_needs_the_code_gone_not_renamed() {
    // The pin renames the symbol and keeps its body: the code did not disappear, so
    // the finding cannot be closed as obsolete.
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
    write(
        repo,
        "src/api.ts",
        "export function targetRenamed() { return 1; }\nexport function other() { return 2; }\n",
    );
    let pin = commit(repo, "rename the symbol");
    database
        .submit_job(&candidate.id, &pin, "review.security")
        .expect("submit the job");
    let (job, token) = claim_of(&mut database);
    let target = record_finding_with(
        &mut database,
        &candidate.id,
        &base,
        "target",
        "open",
        &[
            &symbol_id("src/api.ts", "target"),
            &symbol_id("src/api.ts", "other"),
        ],
    );
    let read = read_history(&mut database, repo, &job, &token);
    let shown = fingerprint_of(&read, "target");
    let reconciliation = database
        .reconcile(
            repo,
            &job.id,
            &token,
            &submission(vec![operation(
                "obsolete",
                "target",
                &shown,
                &[&citation(&pin, "src/api.ts")],
                Some("the symbol is gone from this commit"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(OBSOLESCENCE_NOT_EVIDENT_REASON),
        "the same body under another name is a rename, not a disappearance"
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");
}

#[test]
fn a_foreign_finding_is_judged_by_fingerprint_before_ownership() {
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
    let shown = fingerprint_of(&read, "foreign");

    // An invented fingerprint is a breach before ownership is considered, and the
    // refusal hands back nothing the proposal did not write.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "retain",
                "foreign",
                "not-a-shown-fingerprint",
                &[],
                None,
            )]),
        )
        .expect("the refusal is data");
    let refusal = &reconciliation.transitions[0];
    assert_eq!(
        refusal.rejection_reason.as_deref(),
        Some(format!("{FINGERPRINT_NOT_SHOWN_REASON}:foreign").as_str())
    );
    assert_eq!(refusal.finding_id, None);
    assert_eq!(refusal.from_state, None);
    assert_eq!(refusal.fingerprint_current, None);
    assert_eq!(
        refusal.fingerprint_seen.as_deref(),
        Some("not-a-shown-fingerprint")
    );

    // The other candidate moves its own finding on after this claim's read, so the
    // delayed proposal holds a value the finding has passed: stale, not foreign.
    let mut side_database = fixture.database();
    // The row this rule is about: a job recorded against another branch's commit is what a store
    // written before branch membership was checked still holds, and this build refuses to write
    // one. It is moved here rather than submitted, so the reconciliation rule below is exercised
    // against a legacy row and not against a submission this build accepts.
    let submitted = side_database
        .submit_job(&side.id, &side.base_revision, "review.correctness")
        .expect("store the other candidate's job at its own branch");
    {
        let connection =
            rusqlite::Connection::open(side_database.path()).expect("open the store directly");
        connection
            .execute(
                "UPDATE jobs SET commit_sha = ?1 WHERE id = ?2",
                rusqlite::params![fixture.head, submitted.job.id],
            )
            .expect("point the other candidate's job at this branch's commit");
    }
    let (side_job, side_token) = claim_of(&mut side_database);
    let side_read = read_history(&mut side_database, fixture.repo(), &side_job, &side_token);
    let side_shown = {
        let value = side_read
            .findings
            .iter()
            .find(|candidate| candidate.id == foreign.id)
            .expect("the foreign finding is read by its own candidate");
        value.evidence_fingerprint.clone()
    };
    assert_eq!(side_shown, shown, "the same claim reads the same value");
    let moved = side_database
        .reconcile(
            fixture.repo(),
            &side_job.id,
            &side_token,
            &submission(vec![operation("retain", "foreign", &side_shown, &[], None)]),
        )
        .expect("apply the other candidate's retain");
    assert_eq!((moved.applied, moved.refused), (1, 0));
    let newer = finding_state(database.path(), &foreign.id).1;
    assert_ne!(newer, shown);

    // This claim reads the moved value, and then the other candidate moves its
    // finding again before the proposal is validated.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let delayed_shown = fingerprint_of(&read, "foreign");
    assert_eq!(delayed_shown, newer);
    let side_token = next_claim(&mut side_database, &side_job);
    let side_read = read_history(&mut side_database, fixture.repo(), &side_job, &side_token);
    let side_current = {
        let value = side_read
            .findings
            .iter()
            .find(|candidate| candidate.id == foreign.id)
            .expect("the foreign finding is read by its own candidate");
        value.evidence_fingerprint.clone()
    };
    let moved_again = side_database
        .reconcile(
            fixture.repo(),
            &side_job.id,
            &side_token,
            &submission(vec![operation(
                "retain",
                "foreign",
                &side_current,
                &[],
                None,
            )]),
        )
        .expect("apply the second retain");
    assert_eq!((moved_again.applied, moved_again.refused), (1, 0));
    let newest = finding_state(database.path(), &foreign.id).1;
    assert_ne!(newest, newer);
    let shown = delayed_shown;
    let newer = newest;

    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation("retain", "foreign", &shown, &[], None)]),
        )
        .expect("the refusal is data");
    let delayed = &reconciliation.transitions[0];
    assert!(!delayed.applied);
    assert_eq!(delayed.rejection_reason.as_deref(), Some(STALE_REASON));
    assert_eq!(
        delayed.fingerprint_seen.as_deref(),
        Some(shown.as_str()),
        "the proposal's own value is what the stale record keeps for it"
    );
    assert_eq!(delayed.fingerprint_current.as_deref(), Some(newer.as_str()));
    assert_eq!(finding_state(database.path(), &foreign.id).1, newer);
}

#[test]
fn a_migrated_scope_without_a_definition_is_still_unknown() {
    // A legacy row whose scope no commit ever defined: the migration backfilled the
    // seeing commit but has no source hash, so the store refuses to infer anything.
    let fixture = removal_fixture();
    let mut database = fixture.database();
    let ghost = record_finding_with(
        &mut database,
        &fixture.candidate.id,
        &fixture.head,
        "ghost",
        "open",
        &[
            &symbol_id("src/api.ts", "target"),
            &symbol_id("src/api.ts", "ghost"),
        ],
    );
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    rewind_to_schema_eleven(database.path());
    let mut database = Database::open(fixture.repo()).expect("open the migrated store");
    assert_eq!(
        seen_commits(database.path(), &ghost.id),
        [
            (
                symbol_id("src/api.ts", "target"),
                Some(fixture.head.clone()),
                Some(false)
            ),
            (
                symbol_id("src/api.ts", "ghost"),
                Some(fixture.head.clone()),
                Some(false)
            )
        ],
        "the migrated scopes carry the commit they were seen at and no source hash"
    );
    // `related_shown` is part of schema twelve, so the claim reads again.
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "ghost");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "obsolete",
                "ghost",
                &shown,
                &[&citation(&fixture.head, "src/api.ts")],
                Some("nothing defines it at this commit"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(NO_BASELINE_REASON),
        "a migrated scope is unknown, never absent, whatever its seeing commit says"
    );
    assert_eq!(finding_state(database.path(), &ghost.id).0, "open");

    // A reopen finds no original condition to compare with either, so it is
    // unknown rather than not returned.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let current = fingerprint_of(&read, "ghost");
    {
        // The state check is a different rule, so the finding is resolved first to
        // reach the code rules at all.
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute(
                "UPDATE findings SET state = 'resolved' WHERE id = ?1",
                [&ghost.id],
            )
            .expect("mark the finding resolved");
    }
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "reopen",
                "ghost",
                &current,
                &[&fixture.head],
                Some("the condition came back"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(NO_BASELINE_REASON)
    );
}

#[test]
fn a_migrated_scope_is_conservative_until_it_is_verified_again() {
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
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    rewind_to_schema_eleven(database.path());
    let mut database = Database::open(fixture.repo()).expect("open the migrated store");
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");

    // The migrated row has no source hash, so the engine will not claim the code
    // changed — nor that it stayed, nor that it is gone.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&citation(&fixture.head, "src/api.ts")],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(NO_BASELINE_REASON)
    );

    // An enrichment naming the scope verifies it at the pinned commit, which is the
    // only way a legacy row gains a baseline; it then behaves like any other.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let current = fingerprint_of(&read, "target");
    let enriched = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![enrichment(
                "target",
                &current,
                &["evidence-1"],
                "the sink is reached twice",
                &[&symbol_id("src/api.ts", "target")],
                "external callers only",
            )]),
        )
        .expect("apply the enrichment");
    assert_eq!((enriched.applied, enriched.refused), (1, 0));
    assert_eq!(
        seen_commits(database.path(), &target.id),
        [(
            symbol_id("src/api.ts", "target"),
            Some(fixture.head.clone()),
            Some(true)
        )],
        "the verified scope records the commit and the hash of what it read"
    );
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let current = fingerprint_of(&read, "target");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &current,
                &[&citation(&fixture.head, "src/api.ts")],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(CODE_UNCHANGED_REASON),
        "a verified scope is judged against the code it recorded"
    );
}

/// Commit what is already staged, without restaging the worktree.
fn commit_staged(repo: &Path, message: &str) -> String {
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

#[test]
fn an_evidence_citation_always_names_the_pin_and_a_regular_file() {
    // A pin whose scope paths are a regular file, a directory, a symlink and a gitlink.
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
    write(repo, "src/odd.ts/inner.ts", "export const inner = 1;\n");
    std::os::unix::fs::symlink("api.ts", repo.join("src/link.ts")).expect("create a symlink");
    let pin = commit(repo, "pin with a directory and a symlink");
    git(
        repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{pin},src/sub"),
        ],
    );
    let pin = commit_staged(repo, "pin with a gitlink");
    database
        .submit_job(&candidate.id, &pin, "review.security")
        .expect("submit the job");
    let (job, token) = claim_of(&mut database);
    {
        // One citation per claim attempt, so the job is allowed enough of them.
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute("UPDATE jobs SET max_attempts = 1000", [])
            .expect("widen the attempt limit");
    }
    // Seen at the base, so its code changed at the pin: a citation that is accepted
    // would let the resolve apply.
    let target = record_finding_with(
        &mut database,
        &candidate.id,
        &base,
        "target",
        "open",
        &[
            &symbol_id("src/api.ts", "target"),
            &symbol_id("src/odd.ts", "ghost"),
            &symbol_id("src/link.ts", "ghost"),
            &symbol_id("src/sub", "ghost"),
        ],
    );
    // Seen at the pin itself, so a valid citation still leaves its code unchanged.
    let unchanged = record_finding_with(
        &mut database,
        &candidate.id,
        &pin,
        "unchanged",
        "open",
        &[&symbol_id("src/api.ts", "target")],
    );

    let cases = [
        // The shape names a commit, so a commit that is not the pin is refused even
        // though it is a real commit of this repository.
        (
            "target",
            format!("{base}:src/api.ts"),
            EVIDENCE_NOT_AT_COMMIT_REASON,
        ),
        (
            "target",
            format!("{}:src/api.ts", base.to_uppercase()),
            EVIDENCE_NOT_AT_COMMIT_REASON,
        ),
        // An empty path names no file.
        ("target", format!("{pin}:"), EVIDENCE_PATH_NOT_FOUND_REASON),
        // A directory, a symlink and a gitlink are not the file a citation names.
        (
            "target",
            format!("{pin}:src/odd.ts"),
            EVIDENCE_PATH_NOT_FOUND_REASON,
        ),
        (
            "target",
            format!("{pin}:src/link.ts"),
            EVIDENCE_PATH_NOT_FOUND_REASON,
        ),
        (
            "target",
            format!("{pin}:src/sub"),
            EVIDENCE_PATH_NOT_FOUND_REASON,
        ),
        // A regular file of the finding's scope is a citation, and the code decides.
        ("target", format!("{pin}:src/api.ts"), ""),
        (
            "unchanged",
            format!("{pin}:src/api.ts"),
            CODE_UNCHANGED_REASON,
        ),
    ];
    for (index, (key, evidence, expected)) in cases.iter().enumerate() {
        let token = if index == 0 {
            token.clone()
        } else {
            next_claim(&mut database, &job)
        };
        let read = read_history(&mut database, repo, &job, &token);
        let shown = fingerprint_of(&read, key);
        let reconciliation = database
            .reconcile(
                repo,
                &job.id,
                &token,
                &submission(vec![operation(
                    "resolve",
                    key,
                    &shown,
                    &[evidence],
                    Some("the guard is in place now"),
                )]),
            )
            .expect("the refusal is data");
        let transition = &reconciliation.transitions[0];
        if expected.is_empty() {
            assert_eq!(
                (reconciliation.applied, reconciliation.refused),
                (1, 0),
                "`{evidence}` is a citation of this finding: {:#?}",
                reconciliation.transitions
            );
            continue;
        }
        assert_eq!(
            transition.rejection_reason.as_deref(),
            Some(*expected),
            "`{evidence}` is refused"
        );
        assert!(
            !transition.applied,
            "`{evidence}` changes nothing: {transition:#?}"
        );
    }
    assert_eq!(finding_state(database.path(), &target.id).0, "resolved");
    assert_eq!(finding_state(database.path(), &unchanged.id).0, "open");
}

/// Every row of the reconciliation tables and the stored finding, for a before/after
/// comparison around one refusal.
fn refusal_baseline(path: &Path, finding_id: &str) -> (String, String, i64, i64, i64, i64) {
    let state = finding_state(path, finding_id);
    (
        state.0,
        state.1,
        state.2,
        count(path, "finding_transitions"),
        count(path, "finding_evidence"),
        count(path, "reconciliations"),
    )
}

#[test]
fn an_evidence_id_with_a_colon_is_always_a_commit_path_citation() {
    let fixture = fixture();
    let mut database = fixture.database();
    {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute("UPDATE jobs SET max_attempts = 1000", [])
            .expect("widen the attempt limit");
    }
    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let first_shown = fingerprint_of(&read, "target");
    let cases = [
        // The sha half names no commit at all.
        (":src/api.ts".to_owned(), EVIDENCE_NOT_AT_COMMIT_REASON),
        (":".to_owned(), EVIDENCE_NOT_AT_COMMIT_REASON),
        // The pin, and nothing to cite at it.
        (format!("{}:", fixture.head), EVIDENCE_PATH_NOT_FOUND_REASON),
        // Another commit, and nothing to cite at it.
        (format!("{}:", fixture.base), EVIDENCE_NOT_AT_COMMIT_REASON),
    ];
    for (index, (evidence, expected)) in cases.iter().enumerate() {
        let (token, shown) = if index == 0 {
            (fixture.token.clone(), first_shown.clone())
        } else {
            let token = next_claim(&mut database, &fixture.job);
            let read = read_history(&mut database, &fixture, &fixture.job, &token);
            let shown = fingerprint_of(&read, "target");
            (token, shown)
        };
        let before = refusal_baseline(database.path(), &target.id);
        let reconciliation = database
            .reconcile(
                fixture.repo(),
                &fixture.job.id,
                &token,
                &submission(vec![operation(
                    "resolve",
                    "target",
                    &shown,
                    &[evidence],
                    Some("the guard is in place now"),
                )]),
            )
            .expect("the refusal is data");
        assert_eq!(
            reconciliation.transitions[0].rejection_reason.as_deref(),
            Some(*expected),
            "`{evidence}` is a citation that names no usable commit and path"
        );
        let (state, fingerprint, revision, transitions, evidence_rows, reconciliations) =
            refusal_baseline(database.path(), &target.id);
        assert_eq!(
            (state.as_str(), fingerprint.as_str(), revision),
            (before.0.as_str(), before.1.as_str(), before.2),
            "`{evidence}` changes nothing about the finding"
        );
        assert_eq!(
            (transitions, evidence_rows, reconciliations),
            (before.3 + 1, before.4, before.5 + 1),
            "`{evidence}` leaves only its own refusal history"
        );
    }
}

#[test]
fn an_obsolete_needs_a_citation_that_names_a_commit_and_path() {
    let fixture = removal_fixture();
    let mut database = fixture.database();
    {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute("UPDATE jobs SET max_attempts = 1000", [])
            .expect("widen the attempt limit");
    }
    let gone = finding(
        &mut database,
        &fixture,
        "gone",
        "open",
        "src/api.ts",
        "target",
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let first_shown = fingerprint_of(&read, "gone");
    let cases = [
        (":src/api.ts".to_owned(), EVIDENCE_NOT_AT_COMMIT_REASON),
        (":".to_owned(), EVIDENCE_NOT_AT_COMMIT_REASON),
        (format!("{}:", fixture.head), EVIDENCE_PATH_NOT_FOUND_REASON),
        (format!("{}:", fixture.base), EVIDENCE_NOT_AT_COMMIT_REASON),
    ];
    for (index, (evidence, expected)) in cases.iter().enumerate() {
        let (token, shown) = if index == 0 {
            (fixture.token.clone(), first_shown.clone())
        } else {
            let token = next_claim(&mut database, &fixture.job);
            let read = read_history(&mut database, &fixture, &fixture.job, &token);
            let shown = fingerprint_of(&read, "gone");
            (token, shown)
        };
        let before = refusal_baseline(database.path(), &gone.id);
        let reconciliation = database
            .reconcile(
                fixture.repo(),
                &fixture.job.id,
                &token,
                &submission(vec![operation(
                    "obsolete",
                    "gone",
                    &shown,
                    &[evidence],
                    Some("the symbol no longer exists at this commit"),
                )]),
            )
            .expect("the refusal is data");
        assert_eq!(
            reconciliation.transitions[0].rejection_reason.as_deref(),
            Some(*expected),
            "`{evidence}` is a citation that names no usable commit and path"
        );
        let (state, fingerprint, revision, transitions, evidence_rows, reconciliations) =
            refusal_baseline(database.path(), &gone.id);
        assert_eq!(
            (state.as_str(), fingerprint.as_str(), revision),
            (before.0.as_str(), before.1.as_str(), before.2)
        );
        assert_eq!(
            (transitions, evidence_rows, reconciliations),
            (before.3 + 1, before.4, before.5 + 1)
        );
    }
}

#[test]
fn a_closure_needs_a_citation_the_engine_can_verify() {
    let fixture = fixture();
    let mut database = fixture.database();
    {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute("UPDATE jobs SET max_attempts = 1000", [])
            .expect("widen the attempt limit");
    }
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

    // An opaque identifier beside a reason is a citation, but it can never be the
    // only evidence for closing a finding.
    let before = refusal_baseline(database.path(), &target.id);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &["source-fragment-7"],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_NOT_VERIFIABLE_REASON),
        "an opaque citation alone cannot close a finding"
    );
    assert_eq!(
        refusal_baseline(database.path(), &target.id),
        (
            before.0,
            before.1,
            before.2,
            before.3 + 1,
            before.4,
            before.5 + 1
        )
    );

    // Beside a verifiable citation it is accepted, and the code rule decides.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    let citation = format!("{}:src/api.ts", fixture.head);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&citation, "source-fragment-7"],
                Some("the guard is in place now"),
            )]),
        )
        .expect("a verifiable citation beside an opaque one is accepted");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (1, 0),
        "{:#?}",
        reconciliation.transitions
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "resolved");

    // A create rests on evidence that touches the reviewed change: an opaque
    // identifier is refused even beside a reason, and a malformed citation is still a
    // malformed citation for every operation.
    let token = next_claim(&mut database, &fixture.job);
    read_history(&mut database, &fixture, &fixture.job, &token);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![create_operation_with_reason(
                "opaque-key",
                "src/api.ts",
                "target",
                &["source-fragment-7"],
                "the sink runs before the check in this new code",
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (0, 1),
        "{:#?}",
        reconciliation.transitions
    );
    let reason = reconciliation.transitions[0]
        .rejection_reason
        .as_deref()
        .expect("the create is refused with a reason");
    assert!(
        reason.starts_with("evidence_not_in_change:source-fragment-7"),
        "an identifier recorded at another revision touches nothing this change shows: {reason}"
    );
    assert_eq!(
        stored_keys(database.path(), "opaque-key"),
        0,
        "no finding becomes pending from opaque evidence"
    );

    let token = next_claim(&mut database, &fixture.job);
    read_history(&mut database, &fixture, &fixture.job, &token);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![create_operation(
                "malformed-citation",
                "src/api.ts",
                "target",
                &[":src/api.ts"],
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(format!("{EVIDENCE_NOT_AT_COMMIT_REASON}::src/api.ts").as_str()),
        "a colon makes a citation, this one names no commit, and the refusal names it"
    );
}

#[test]
fn a_create_with_a_partial_evidence_set_records_no_finding() {
    let fixture = fixture();
    let mut database = fixture.database();
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    // The finding's own text admits callers and dynamic dispatch were never checked,
    // and its evidence matches: reachability is one requirement of its check, not the
    // whole set that check asks for.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![create_under(
                "dead-key",
                "maintainability/dead_code",
                "src/api.ts",
                "target",
                &["reachability", &changed(&fixture)],
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (0, 1),
        "{:#?}",
        reconciliation.transitions
    );
    let reason = reconciliation.transitions[0]
        .rejection_reason
        .as_deref()
        .expect("the create is refused with a reason");
    assert_eq!(
        reason,
        "evidence_required_missing:maintainability/dead_code: missing entrypoints-exports, dynamic-dispatch",
        "the refusal names the check and every requirement still missing"
    );
    assert_eq!(
        stored_keys(database.path(), "dead-key"),
        0,
        "a partial evidence set never writes a finding"
    );
    let finalization = database
        .finalization(&fixture.candidate.id)
        .expect("read the finalization");
    assert!(
        finalization.pending.is_empty(),
        "a partial evidence set never reaches finalization as pending: {:?}",
        finalization.pending
    );

    // The check's whole set is what writes the finding.
    let complete = self::fixture();
    let mut database = complete.database();
    read_history(&mut database, &complete, &complete.job, &complete.token);
    let reconciliation = database
        .reconcile(
            complete.repo(),
            &complete.job.id,
            &complete.token,
            &submission(vec![create_under(
                "dead-key",
                "maintainability/dead_code",
                "src/api.ts",
                "target",
                &[
                    "reachability",
                    "entrypoints-exports",
                    "dynamic-dispatch",
                    &changed(&complete),
                ],
            )]),
        )
        .expect("the complete create is applied");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (1, 0),
        "{:#?}",
        reconciliation.transitions
    );
    assert_eq!(stored_keys(database.path(), "dead-key"), 1);
}

#[test]
fn a_bare_commit_citation_cannot_create_a_finding() {
    let fixture = fixture();
    let mut database = fixture.database();
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    // The reviewed revision alone says where to look, not what to read, so it cannot
    // be the evidence a new finding rests on.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![create_operation(
                "bare-head",
                "src/api.ts",
                "target",
                &[&fixture.head],
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (0, 1),
        "{:#?}",
        reconciliation.transitions
    );
    let reason = reconciliation.transitions[0]
        .rejection_reason
        .as_deref()
        .expect("the create is refused with a reason");
    assert!(
        reason.starts_with("evidence_no_path:") && reason.contains("names no path"),
        "the refusal names the citation and why it is not evidence: {reason}"
    );
    assert_eq!(
        stored_keys(database.path(), "bare-head"),
        0,
        "a bare revision never writes a finding"
    );
    let finalization = database
        .finalization(&fixture.candidate.id)
        .expect("read the finalization");
    assert!(
        finalization.pending.is_empty(),
        "a bare revision never reaches finalization as pending: {:?}",
        finalization.pending
    );
}

#[test]
fn a_style_only_create_with_an_opaque_id_never_becomes_pending() {
    let fixture = fixture();
    let mut database = fixture.database();
    read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    // The reviewer's only evidence is its own word: no citation of the change, no
    // catalog label its check declares and no stored identifier the change shows.
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![create_operation_with_reason(
                "style-only",
                "src/api.ts",
                "target",
                &["local-proof"],
                "the style is inconsistent with its neighbours",
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (0, 1),
        "{:#?}",
        reconciliation.transitions
    );
    let reason = reconciliation.transitions[0]
        .rejection_reason
        .as_deref()
        .expect("the create is refused with a reason");
    assert!(
        reason.starts_with("evidence_not_found:local-proof"),
        "the refusal names the identifier that touches nothing: {reason}"
    );
    assert_eq!(
        stored_keys(database.path(), "style-only"),
        0,
        "an opaque label never writes a finding"
    );
    let finalization = database
        .finalization(&fixture.candidate.id)
        .expect("read the finalization");
    assert!(
        finalization.pending.is_empty(),
        "a style preference never reaches finalization as pending: {:?}",
        finalization.pending
    );
}

#[test]
fn an_obsolete_without_a_verifiable_citation_is_refused() {
    let fixture = removal_fixture();
    let mut database = fixture.database();
    {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute("UPDATE jobs SET max_attempts = 1000", [])
            .expect("widen the attempt limit");
    }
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
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "obsolete",
                "gone",
                &shown,
                &["source-fragment-7"],
                Some("the symbol no longer exists at this commit"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_NOT_VERIFIABLE_REASON)
    );
    assert_eq!(finding_state(database.path(), &gone.id).0, "open");

    // With a verifiable citation of its own scope file the code rule decides, and the
    // symbol really is gone from this pin.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "gone");
    let citation = format!("{}:src/api.ts", fixture.head);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "obsolete",
                "gone",
                &shown,
                &[&citation],
                Some("the symbol no longer exists at this commit"),
            )]),
        )
        .expect("a verifiable citation is what a closure needs");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (1, 0),
        "{:#?}",
        reconciliation.transitions
    );
    assert_eq!(finding_state(database.path(), &gone.id).0, "obsolete");
}

/// Import blobs into this repository in one `git fast-import` stream, so a large
/// batch costs one process.
fn import_blobs(repo: &Path, from: usize, count: usize) {
    use std::io::Write;
    use std::process::Stdio;
    let mut stream = String::new();
    for index in from..from + count {
        let content = format!("rg-collision-{index}");
        stream.push_str(&format!("blob\ndata {}\n{}\n", content.len(), content));
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("start git fast-import");
    child
        .stdin
        .as_mut()
        .expect("the import stream")
        .write_all(stream.as_bytes())
        .expect("write the import stream");
    let status = child.wait().expect("finish git fast-import");
    assert!(status.success(), "git fast-import failed");
}

/// The id of a blob in this repository that shares `prefix` with another object.
///
/// Git resolves an object prefix of four or more hex digits, so a four-digit prefix
/// of the pin that a blob also matches makes the prefix ambiguous across object
/// kinds — the case a commit-only listing answered as if it were unique. Blobs are
/// imported in batches until one shares the prefix; each batch is one process.
fn blob_sharing(repo: &Path, prefix: &str) -> String {
    let mut imported = 0usize;
    for _ in 0..8 {
        import_blobs(repo, imported, 1 << 16);
        imported += 1 << 16;
        let listing = git(repo, &["cat-file", "--batch-all-objects", "--batch-check"]);
        for line in listing.lines() {
            let mut fields = line.split(' ');
            let (Some(id), Some(kind)) = (fields.next(), fields.next()) else {
                continue;
            };
            if kind == "blob" && id.starts_with(prefix) {
                return id.to_owned();
            }
        }
    }
    panic!("no blob shares `{prefix}` after eight batches");
}

#[test]
fn an_abbreviated_id_shared_by_the_pin_and_a_blob_names_no_single_object() {
    // `loose` changes too, so a finding seen at the pin for it is shown and its code
    // is unchanged.
    let fixture = build_fixture(API_HEAD, LOOSE_CHANGED);
    let mut database = fixture.database();
    {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute("UPDATE jobs SET max_attempts = 1000", [])
            .expect("widen the attempt limit");
    }
    let prefix = fixture.head[..4].to_owned();
    let blob = blob_sharing(fixture.repo(), &prefix);
    let named = git(
        fixture.repo(),
        &["rev-parse", &format!("--disambiguate={prefix}")],
    );
    assert!(
        named.lines().any(|line| line.trim() == fixture.head),
        "the prefix names the pin: {named}"
    );
    assert!(
        named.lines().any(|line| line.trim() == blob),
        "the prefix names a blob too: {named}"
    );

    let target = finding(
        &mut database,
        &fixture,
        "target",
        "open",
        "src/api.ts",
        "target",
    );
    // Seen at the pin, so its code is exactly what the pin holds.
    let steady = record_finding_at(
        &mut database,
        &fixture.candidate.id,
        &fixture.head,
        "steady",
        "open",
        "src/loose.ts",
        "loose",
    );
    let read = read_history(&mut database, &fixture, &fixture.job, &fixture.token);
    let shown = fingerprint_of(&read, "target");
    let ambiguous = format!("{prefix}:src/api.ts");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&ambiguous],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_NOT_AT_COMMIT_REASON),
        "a prefix a blob also matches names no single object"
    );
    assert_eq!(finding_state(database.path(), &target.id).0, "open");

    // A prefix that names only the pin is still a citation, and so is the full id.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "target");
    let unique = format!("{}:src/api.ts", &fixture.head[..9]);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "target",
                &shown,
                &[&unique],
                Some("the guard is in place now"),
            )]),
        )
        .expect("a unique prefix is a citation");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));

    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "steady");
    let full = format!("{}:src/loose.ts", fixture.head);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "steady",
                &shown,
                &[&full],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the full id is a citation");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(CODE_UNCHANGED_REASON),
        "the full pin id is accepted, and the unchanged code is what refuses"
    );
    assert_eq!(finding_state(database.path(), &steady.id).0, "open");
}

#[test]
fn an_obsolete_does_not_close_on_an_ambiguous_citation() {
    let fixture = removal_fixture();
    let mut database = fixture.database();
    {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute("UPDATE jobs SET max_attempts = 1000", [])
            .expect("widen the attempt limit");
    }
    let prefix = fixture.head[..4].to_owned();
    let blob = blob_sharing(fixture.repo(), &prefix);
    assert_ne!(blob, fixture.head);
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
    let ambiguous = format!("{prefix}:src/api.ts");
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![operation(
                "obsolete",
                "gone",
                &shown,
                &[&ambiguous],
                Some("the symbol no longer exists at this commit"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_NOT_AT_COMMIT_REASON),
        "a citation that names no single object cannot close a finding"
    );
    assert_eq!(finding_state(database.path(), &gone.id).0, "open");

    // The same pin, cited by a prefix that names only it, still closes the finding.
    let token = next_claim(&mut database, &fixture.job);
    let read = read_history(&mut database, &fixture, &fixture.job, &token);
    let shown = fingerprint_of(&read, "gone");
    let unique = format!("{}:src/api.ts", &fixture.head[..9]);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &token,
            &submission(vec![operation(
                "obsolete",
                "gone",
                &shown,
                &[&unique],
                Some("the symbol no longer exists at this commit"),
            )]),
        )
        .expect("an unambiguous citation is what a closure needs");
    assert_eq!((reconciliation.applied, reconciliation.refused), (1, 0));
    assert_eq!(finding_state(database.path(), &gone.id).0, "obsolete");
}

#[test]
fn an_obsolete_may_cite_the_file_that_held_its_scope_before_it_disappeared() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
    write(repo, "src/loose.ts", LOOSE);
    write(repo, "src/odd.ts/inner.ts", "export const inner = 1;\n");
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
    // The pin deletes the files that held the scopes, which is exactly the change an
    // obsolete reports.
    fs::remove_file(repo.join("src/api.ts")).expect("delete the file");
    fs::remove_file(repo.join("src/odd.ts/inner.ts")).expect("delete the directory entry");
    write(repo, "src/loose.ts", LOOSE_CHANGED);
    let head = commit(repo, "delete the files the scopes were seen in");
    database
        .submit_job(&candidate.id, &head, "review.security")
        .expect("submit the job");
    let (job, token) = claim_of(&mut database);
    {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute("UPDATE jobs SET max_attempts = 1000", [])
            .expect("widen the attempt limit");
    }
    let gone = record_finding_with(
        &mut database,
        &candidate.id,
        &base,
        "gone",
        "open",
        &[&symbol_id("src/api.ts", "target")],
    );
    let ghostly = record_finding_with(
        &mut database,
        &candidate.id,
        &base,
        "ghostly",
        "open",
        &[
            &symbol_id("src/ghost.ts", "ghost"),
            &symbol_id("src/odd.ts", "ghost"),
            // One scope this change reaches, so the read shows the finding at all.
            &symbol_id("src/loose.ts", "loose"),
        ],
    );
    let citation = format!("{head}:src/api.ts");

    // A resolve has to read the code at the pin, so a file the pin no longer has is
    // no citation for it.
    let read = read_history(&mut database, repo, &job, &token);
    let shown = fingerprint_of(&read, "gone");
    let reconciliation = database
        .reconcile(
            repo,
            &job.id,
            &token,
            &submission(vec![operation(
                "resolve",
                "gone",
                &shown,
                &[&citation],
                Some("the guard is in place now"),
            )]),
        )
        .expect("the refusal is data");
    assert_eq!(
        reconciliation.transitions[0].rejection_reason.as_deref(),
        Some(EVIDENCE_PATH_NOT_FOUND_REASON),
        "a resolve needs a regular file at the pin"
    );
    assert_eq!(finding_state(database.path(), &gone.id).0, "open");

    // An obsolete claims the absence, so it may cite the file as it was seen, and the
    // disappearing code is what closes the finding.
    let token = next_claim(&mut database, &job);
    let read = read_history(&mut database, repo, &job, &token);
    let shown = fingerprint_of(&read, "gone");
    let reconciliation = database
        .reconcile(
            repo,
            &job.id,
            &token,
            &submission(vec![operation(
                "obsolete",
                "gone",
                &shown,
                &[&citation],
                Some("the symbol no longer exists at this commit"),
            )]),
        )
        .expect("the file that held the scope is a citation for an obsolete");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (1, 0),
        "{:#?}",
        reconciliation.transitions
    );
    assert_eq!(finding_state(database.path(), &gone.id).0, "obsolete");

    // A path no commit ever carried as a regular file is no citation, and neither is
    // a path that was a directory when the scope was seen.
    for path in ["src/ghost.ts", "src/odd.ts"] {
        let token = next_claim(&mut database, &job);
        let read = read_history(&mut database, repo, &job, &token);
        let shown = fingerprint_of(&read, "ghostly");
        let absent = format!("{head}:{path}");
        let reconciliation = database
            .reconcile(
                repo,
                &job.id,
                &token,
                &submission(vec![operation(
                    "obsolete",
                    "ghostly",
                    &shown,
                    &[&absent],
                    Some("the symbol no longer exists at this commit"),
                )]),
            )
            .expect("the refusal is data");
        assert_eq!(
            reconciliation.transitions[0].rejection_reason.as_deref(),
            Some(EVIDENCE_PATH_NOT_FOUND_REASON),
            "`{path}` was never a regular file at the commit that saw the scope"
        );
        assert_eq!(finding_state(database.path(), &ghostly.id).0, "open");
    }
}
