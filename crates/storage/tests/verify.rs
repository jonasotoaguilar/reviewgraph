//! FR-23 S3 to S6, D1, D2, D5 and D6: one verifier decision, judged against the
//! verify job that was handed the hypothesis.
//!
//! Every fixture is a real Git repository in a temporary directory. A finding is
//! created through the store's own `create` reconciliation, so a target row and a
//! verify job exist before a decision is submitted, and every assertion reads
//! either the rows the store wrote or the values it reads back.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use reviewgraph_core::contract::Document;
use reviewgraph_core::reconcile::{
    CANDIDATE_CLOSED_REASON, EVIDENCE_NOT_AT_COMMIT_REASON, EVIDENCE_PATH_NOT_FOUND_REASON,
    MISSING_EVIDENCE_REASON, STALE_REASON, symbol_id,
};
use reviewgraph_storage::{
    ALREADY_DECIDED_REASON, BATCH_TOO_LARGE_REASON, CONFLICTING_RESUBMISSION_REASON,
    COUNTEREVIDENCE_NOT_CODE_REASON, Candidate, Claim, DUPLICATE_HYPOTHESIS_REASON, Database,
    EVIDENCE_BARE_COMMIT_REASON, EVIDENCE_NOT_ATTACHED_REASON, Error, HYPOTHESIS_NOT_TARGET_REASON,
    JOB_NOT_VERIFY_REASON, Job, MISSING_COUNTEREVIDENCE_REASON, OpenCandidate, Reconciliation,
    Verification, VerificationError, VerificationOutcome, VerificationStatus, database_path,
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

fn symlink(repo: &Path, path: &str, target: &str) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    std::os::unix::fs::symlink(target, path).expect("write fixture symlink");
}

/// The reviewed change's base: `target` changes at the head, `other` does not.
const REVIEW_BASE: &str =
    "export function target() { return 1; }\nexport function other() { return 2; }\n";
/// The reviewed head: only `target`'s own definition text changes.
const REVIEW_HEAD: &str =
    "export function target() { return 9; }\nexport function other() { return 2; }\n";
/// A file the reviewed change does not touch, present at both pinned commits.
const MIDDLEWARE: &str = "export function authorize() { return true; }\n";
/// The symlink target, present at both pinned commits.
const LINK_TARGET: &str = "api.ts";

/// A repository whose candidate reviews a committed change, with one claimed
/// reviewer job that has recorded its analysis and read its related history.
struct Review {
    dir: tempfile::TempDir,
    candidate: Candidate,
    base: String,
    head: String,
    job: Job,
    token: String,
}

impl Review {
    fn repo(&self) -> &Path {
        self.dir.path()
    }
}

fn review() -> Review {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", REVIEW_BASE);
    write(repo, "src/middleware.ts", MIDDLEWARE);
    symlink(repo, "src/link.ts", LINK_TARGET);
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
    write(repo, "src/api.ts", REVIEW_HEAD);
    let head = commit(repo, "head");
    let (job, token) = claim_lens(&mut database, repo, &candidate.id, &head, "review.security");
    Review {
        dir,
        candidate,
        base,
        head,
        job,
        token,
    }
}

/// A validated `rg_analysis` payload, with one judged check.
fn judged_analysis() -> Document<'static> {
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

/// Submit and claim one lens's review job, then record the analysis and read the
/// related history a reconciliation is gated on.
fn claim_lens(
    database: &mut Database,
    repo: &Path,
    candidate: &str,
    commit: &str,
    lens: &str,
) -> (Job, String) {
    let submitted = database
        .submit_job(candidate, commit, lens)
        .expect("submit the review job");
    let (job, token) = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job")
    {
        Claim::Claimed { job, token } => (job, token),
        other => panic!("expected a claimed job, got {other:?}"),
    };
    assert_eq!(job.id, submitted.job.id);
    database
        .record_analysis(&job.id, &token, &judged_analysis())
        .expect("record the analysis");
    database
        .related_findings(repo, &job.id, &token)
        .expect("read the related history");
    (job, token)
}

/// Claim the next due job, refusing anything but a claim.
fn claim_of(database: &mut Database) -> (Job, String) {
    match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job")
    {
        Claim::Claimed { job, token } => (job, token),
        other => panic!("expected a claimed job, got {other:?}"),
    }
}

/// One `create` operation, stating the finding it proposes.
fn create<'a>(key: &'a str, symbol: &'a str, citation: &'a str) -> Document<'a> {
    Document::Object(vec![
        ("operation", Document::Text("create")),
        ("deduplication_key", Document::Text(key)),
        ("check_id", Document::Text("security/authorization")),
        ("category", Document::Text("authorization")),
        ("severity", Document::Text("high")),
        ("confidence", Document::Text("high")),
        ("symbol_id", Document::Text(symbol)),
        ("path", Document::Text("src/api.ts")),
        ("line_start", Document::Number(1.0)),
        ("line_end", Document::Number(2.0)),
        ("title", Document::Text("Missing ownership check")),
        (
            "evidence_ids",
            Document::Array(vec![
                Document::Text("identity-paths"),
                Document::Text(citation),
            ]),
        ),
        ("causal_explanation", Document::Text("The sink runs first")),
        ("suggestion", Document::Text("Validate ownership")),
    ])
}

/// An `rg_submit` payload carrying exactly `operations`.
fn submission(operations: Vec<Document<'_>>) -> Document<'_> {
    Document::Object(vec![
        ("verdict", Document::Text("passed")),
        ("operations", Document::Array(operations)),
    ])
}

fn reconcile(
    database: &mut Database,
    review: &Review,
    operations: Vec<Document<'_>>,
) -> Reconciliation {
    reconcile_as(
        database,
        review.repo(),
        &review.job,
        &review.token,
        operations,
    )
}

fn reconcile_as(
    database: &mut Database,
    repo: &Path,
    job: &Job,
    token: &str,
    operations: Vec<Document<'_>>,
) -> Reconciliation {
    database
        .reconcile(repo, &job.id, token, &submission(operations))
        .expect("apply the reconciliation")
}

/// A `<commit>:<path>` citation.
fn citation(commit: &str, path: &str) -> String {
    format!("{commit}:{path}")
}

/// A finder that created findings through `create`, with its claimed verify job.
struct Prepared {
    review: Review,
    /// Deduplication key to the stored finding id.
    ids: BTreeMap<String, String>,
    job: Job,
    token: String,
}

impl Prepared {
    fn id(&self, key: &str) -> String {
        self.ids.get(key).expect("the key was created").clone()
    }
}

/// Create one finding per key and claim the verify job they were handed to.
fn prepare(keys: &[&str]) -> Prepared {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head, "src/api.ts");
    {
        let mut database = Database::open(review.repo()).expect("open store");
        let operations = keys
            .iter()
            .map(|key| create(key, &symbol, &cited))
            .collect();
        reconcile(&mut database, &review, operations);
    }
    let path = database_path(review.repo()).expect("resolve the database path");
    let ids: BTreeMap<String, String> = keys
        .iter()
        .map(|key| ((*key).to_owned(), stored_by_key(&path, key).id))
        .collect();
    let (job, token) = {
        let mut database = Database::open(review.repo()).expect("reopen the store");
        let (job, token) = claim_of(&mut database);
        assert_eq!(job.kind, "verify", "the next due job is the verify job");
        (job, token)
    };
    assert_eq!(
        targets(&path)
            .iter()
            .filter(|target| target.job == job.id)
            .count(),
        keys.len(),
        "the claimed job holds exactly the created findings"
    );
    Prepared {
        review,
        ids,
        job,
        token,
    }
}

/// The payload a verifier submits, naming a batch.
fn batch<'a>(
    hypotheses: &'a [String],
    decision: &'a str,
    evidence: &'a [String],
    counterevidence: &'a [String],
    rationale: &'a str,
) -> Document<'a> {
    Document::Object(vec![
        (
            "hypothesis_ids",
            Document::Array(
                hypotheses
                    .iter()
                    .map(|hypothesis| Document::Text(hypothesis.as_str()))
                    .collect(),
            ),
        ),
        ("decision", Document::Text(decision)),
        (
            "evidence_ids",
            Document::Array(
                evidence
                    .iter()
                    .map(|id| Document::Text(id.as_str()))
                    .collect(),
            ),
        ),
        (
            "counterevidence",
            Document::Array(
                counterevidence
                    .iter()
                    .map(|id| Document::Text(id.as_str()))
                    .collect(),
            ),
        ),
        ("rationale", Document::Text(rationale)),
    ])
}

/// Submit one document to the prepared verify job on a freshly opened store.
fn attempt(prepared: &Prepared, payload: &Document<'_>) -> Result<Verification, VerificationError> {
    let mut database = Database::open(prepared.review.repo()).expect("reopen the store");
    database.verify(
        prepared.review.repo(),
        &prepared.job.id,
        &prepared.token,
        payload,
    )
}

/// The finding keyed `key`, exactly as its own row holds it.
#[derive(Debug, PartialEq, Eq)]
struct Stored {
    id: String,
    revision: i64,
    fingerprint: String,
    state: String,
    verification: String,
}

fn stored_by_key(path: &Path, key: &str) -> Stored {
    let connection = read_only(path);
    connection
        .query_row(
            "SELECT id, revision, evidence_fingerprint, state, verification_status
               FROM findings WHERE deduplication_key = ?1",
            [key],
            |row| {
                Ok(Stored {
                    id: row.get(0)?,
                    revision: row.get(1)?,
                    fingerprint: row.get(2)?,
                    state: row.get(3)?,
                    verification: row.get(4)?,
                })
            },
        )
        .expect("read the finding row")
}

/// One `verification_targets` row.
#[derive(Debug, PartialEq, Eq)]
struct Target {
    job: String,
    finding: String,
    revision: i64,
    fingerprint: String,
}

fn targets(path: &Path) -> Vec<Target> {
    let connection = read_only(path);
    connection
        .prepare(
            "SELECT job_id, finding_id, revision, evidence_fingerprint
               FROM verification_targets ORDER BY rowid",
        )
        .expect("prepare the target query")
        .query_map([], |row| {
            Ok(Target {
                job: row.get(0)?,
                finding: row.get(1)?,
                revision: row.get(2)?,
                fingerprint: row.get(3)?,
            })
        })
        .expect("query the targets")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the targets")
}

/// One `verification_runs` row, as the columns hold it.
#[derive(Debug, PartialEq, Eq)]
struct Run {
    finding: String,
    decision: String,
    evidence: String,
    preconditions: String,
    counterevidence: String,
    rationale: Option<String>,
    commit: String,
    revision_seen: Option<i64>,
    fingerprint_seen: Option<String>,
    revision_current: Option<i64>,
    fingerprint_current: Option<String>,
    applied: bool,
    rejection_reason: Option<String>,
}

fn runs(path: &Path) -> Vec<Run> {
    let connection = read_only(path);
    connection
        .prepare(
            "SELECT finding_id, decision, evidence, preconditions, counterevidence,
                    rationale, commit_sha, revision_seen, fingerprint_seen,
                    revision_current, fingerprint_current, applied, rejection_reason
               FROM verification_runs ORDER BY id",
        )
        .expect("prepare the run query")
        .query_map([], |row| {
            Ok(Run {
                finding: row.get(0)?,
                decision: row.get(1)?,
                evidence: row.get(2)?,
                preconditions: row.get(3)?,
                counterevidence: row.get(4)?,
                rationale: row.get(5)?,
                commit: row.get(6)?,
                revision_seen: row.get(7)?,
                fingerprint_seen: row.get(8)?,
                revision_current: row.get(9)?,
                fingerprint_current: row.get(10)?,
                applied: row.get(11)?,
                rejection_reason: row.get(12)?,
            })
        })
        .expect("query the runs")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the runs")
}

/// Open the store as a reader when nobody holds it open.
fn read_only(path: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        format!("file:{}?immutable=1", path.display()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("open the closed store read-only")
}

/// Every row count and a hash over every row this slice could write.
#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    findings: i64,
    findings_evidence: i64,
    targets: i64,
    runs: i64,
    transitions: i64,
    coverage: i64,
    hash: u64,
}

fn snapshot(path: &Path) -> Snapshot {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let connection = read_only(path);
    let count = |table: &str| {
        connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("count the rows")
    };
    let coverage: i64 = [
        "coverage_units",
        "coverage_dependencies",
        "coverage_evidence",
        "coverage_history",
        "coverage_history_dependencies",
        "coverage_history_evidence",
    ]
    .iter()
    .map(|table| count(table))
    .sum();
    let tables = [
        "findings",
        "finding_symbols",
        "finding_evidence",
        "verification_targets",
        "verification_runs",
        "finding_transitions",
        "coverage_units",
        "coverage_dependencies",
        "coverage_evidence",
        "coverage_history",
        "coverage_history_dependencies",
        "coverage_history_evidence",
    ];
    let mut hasher = DefaultHasher::new();
    for table in tables {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .expect("prepare the table read");
        let columns = statement.column_count();
        let mut rows = statement.query([]).expect("query the table");
        while let Some(row) = rows.next().expect("read the row") {
            table.hash(&mut hasher);
            for index in 0..columns {
                format!("{:?}", row.get_ref(index).expect("read the value")).hash(&mut hasher);
            }
        }
    }
    Snapshot {
        findings: count("findings"),
        findings_evidence: count("finding_evidence"),
        targets: count("verification_targets"),
        runs: count("verification_runs"),
        transitions: count("finding_transitions"),
        coverage,
        hash: hasher.finish(),
    }
}

/// Apply one decision to the prepared finding.
fn decide(
    prepared: &Prepared,
    payload: &Document<'_>,
    expected: VerificationOutcome,
    status: VerificationStatus,
) -> Verification {
    let verification = attempt(prepared, payload).expect("the decision is accepted");
    assert_eq!(verification.outcomes.len(), 1, "{verification:?}");
    assert_eq!(verification.outcomes[0].outcome, expected);
    assert_eq!(verification.outcomes[0].verification_status, status);
    verification
}

#[test]
fn a_confirmed_decision_moves_pending_to_static_verified_and_nothing_else() {
    let prepared = prepare(&["confirmed-key"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let finding = prepared.id("confirmed-key");
    let before = stored_by_key(&path, "confirmed-key");
    let before_snapshot = snapshot(&path);
    assert_eq!(before.state, "open");
    assert_eq!(before.verification, "pending");

    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![finding.clone()];
    let payload = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present at the judged commit",
    );
    let verification = decide(
        &prepared,
        &payload,
        VerificationOutcome::Applied,
        VerificationStatus::StaticVerified,
    );
    assert!(!verification.duplicate);
    assert_eq!(verification.outcomes[0].finding_id, finding);

    let after = stored_by_key(&path, "confirmed-key");
    assert_eq!(after.verification, "static_verified");
    // D5: verification is not lifecycle.
    assert_eq!(after.state, "open");
    // D3: the finding's own revision and fingerprint are untouched.
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.fingerprint, before.fingerprint);

    let recorded = runs(&path);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert!(recorded[0].applied);
    assert_eq!(recorded[0].decision, "confirmed");
    assert_eq!(recorded[0].commit, prepared.review.head);
    assert_eq!(recorded[0].revision_seen, Some(before.revision));
    assert_eq!(
        recorded[0].fingerprint_seen,
        Some(before.fingerprint.clone())
    );
    assert_eq!(recorded[0].revision_current, Some(before.revision));
    assert_eq!(
        recorded[0].fingerprint_current,
        Some(before.fingerprint.clone())
    );

    let after_snapshot = snapshot(&path);
    assert_eq!(after_snapshot.transitions, before_snapshot.transitions);
    assert_eq!(after_snapshot.coverage, before_snapshot.coverage);
    assert_eq!(
        after_snapshot.findings_evidence,
        before_snapshot.findings_evidence
    );
    assert_eq!(after_snapshot.targets, before_snapshot.targets);
    assert_eq!(after_snapshot.runs, before_snapshot.runs + 1);
}

#[test]
fn a_rejection_cites_code_the_change_did_not_touch_and_leaves_coverage_alone() {
    let prepared = prepare(&["rejected-key"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let before = stored_by_key(&path, "rejected-key");
    let before_snapshot = snapshot(&path);

    // The middleware file is present at both pinned commits and the change does
    // not touch it: D2's presence rule is what makes it citable.
    let counterevidence = vec![citation(&prepared.review.head, "src/middleware.ts")];
    let hypotheses = vec![prepared.id("rejected-key")];
    let payload = batch(
        &hypotheses,
        "rejected",
        &[],
        &counterevidence,
        "the global middleware enforces ownership",
    );
    decide(
        &prepared,
        &payload,
        VerificationOutcome::Applied,
        VerificationStatus::Rejected,
    );

    let after = stored_by_key(&path, "rejected-key");
    assert_eq!(after.verification, "rejected");
    assert_eq!(after.state, before.state);
    let recorded = runs(&path);
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].applied);
    assert!(
        recorded[0].counterevidence.contains("src/middleware.ts"),
        "the decisive counterevidence is stored: {recorded:?}"
    );
    let after_snapshot = snapshot(&path);
    assert_eq!(
        after_snapshot.coverage, before_snapshot.coverage,
        "a rejection passes no check (D5)"
    );
    assert_eq!(after_snapshot.transitions, before_snapshot.transitions);
}

#[test]
fn an_inconclusive_decision_states_what_is_missing() {
    let prepared = prepare(&["inconclusive-key"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let hypotheses = vec![prepared.id("inconclusive-key")];
    let payload = batch(
        &hypotheses,
        "inconclusive",
        &[],
        &[],
        "no isolation backend is configured, so the runtime path cannot be tested",
    );
    decide(
        &prepared,
        &payload,
        VerificationOutcome::Applied,
        VerificationStatus::Inconclusive,
    );
    assert_eq!(
        stored_by_key(&path, "inconclusive-key").verification,
        "inconclusive"
    );
    let recorded = runs(&path);
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].applied);
    assert_eq!(recorded[0].decision, "inconclusive");
    assert!(
        recorded[0]
            .rationale
            .as_deref()
            .is_some_and(|text| text.contains("runtime path")),
        "the gap is stored: {recorded:?}"
    );
}

#[test]
fn a_job_not_leased_by_this_token_writes_nothing() {
    let prepared = prepare(&["lease-key"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let before = snapshot(&path);
    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![prepared.id("lease-key")];
    let payload = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present",
    );

    let refused = {
        let mut database = Database::open(prepared.review.repo()).expect("reopen the store");
        database.verify(
            prepared.review.repo(),
            &prepared.job.id,
            "not-the-token",
            &payload,
        )
    };
    match refused {
        Err(VerificationError::Store(Error::JobLeaseExpired { id })) => {
            assert_eq!(id, prepared.job.id);
        }
        other => panic!("expected the lease gate to refuse, got {other:?}"),
    }
    assert_eq!(snapshot(&path), before, "a refused lease writes nothing");
}

#[test]
fn a_reviewer_token_cannot_verify() {
    let prepared = prepare(&["reviewer-key"]);
    let repo = prepared.review.repo();
    // A reviewer job this test holds, separate from the ready verify job.
    let (job, token) = {
        let mut database = Database::open(repo).expect("reopen the store");
        claim_lens(
            &mut database,
            repo,
            &prepared.review.candidate.id,
            &prepared.review.head,
            "review.correctness",
        )
    };
    let path = database_path(repo).expect("resolve the database path");
    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![prepared.id("reviewer-key")];
    let payload = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present",
    );
    let before = snapshot(&path);
    let refused = {
        let mut database = Database::open(repo).expect("reopen the store");
        database.verify(repo, &job.id, &token, &payload)
    };
    match refused {
        Err(VerificationError::Refused { reason }) => {
            assert_eq!(reason, JOB_NOT_VERIFY_REASON);
        }
        other => panic!("expected the kind gate to refuse, got {other:?}"),
    }
    assert_eq!(snapshot(&path), before, "a refused kind writes nothing");
}

#[test]
fn a_hypothesis_of_another_verify_job_is_refused_and_the_good_one_writes_nothing() {
    let prepared = prepare(&["good-key"]);
    let repo = prepared.review.repo();
    // A second finding at the same commit opens the next batch, because the
    // first verify job is already claimed and cannot take another target.
    let foreign = {
        let (job, token) = {
            let mut database = Database::open(repo).expect("reopen the store");
            claim_lens(
                &mut database,
                repo,
                &prepared.review.candidate.id,
                &prepared.review.head,
                "review.correctness",
            )
        };
        let symbol = symbol_id("src/api.ts", "target");
        let cited = citation(&prepared.review.head, "src/api.ts");
        let mut database = Database::open(repo).expect("reopen the store");
        reconcile_as(
            &mut database,
            repo,
            &job,
            &token,
            vec![create("foreign-key", &symbol, &cited)],
        );
        drop(database);
        let path = database_path(repo).expect("resolve the database path");
        let foreign = stored_by_key(&path, "foreign-key").id;
        let foreign_job = targets(&path)
            .into_iter()
            .find(|target| target.finding == foreign)
            .expect("the foreign finding is handed over")
            .job;
        assert_ne!(foreign_job, prepared.job.id, "it belongs to another job");
        foreign
    };

    let path = database_path(repo).expect("resolve the database path");
    let before = snapshot(&path);
    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![prepared.id("good-key"), foreign];
    let payload = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present",
    );
    match attempt(&prepared, &payload) {
        Err(VerificationError::Refused { reason }) => {
            assert_eq!(reason, HYPOTHESIS_NOT_TARGET_REASON);
        }
        other => panic!("expected the foreign hypothesis to be refused, got {other:?}"),
    }
    assert_eq!(
        snapshot(&path),
        before,
        "the good hypothesis of a refused batch is untouched"
    );
}

#[test]
fn a_batch_above_the_configured_limit_is_refused() {
    let prepared = prepare(&["one", "two", "three"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let before = snapshot(&path);
    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![prepared.id("one"), prepared.id("two"), prepared.id("three")];
    let payload = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present",
    );
    let refused = {
        let mut database = Database::open(prepared.review.repo()).expect("reopen the store");
        database.set_verification_batch_limit(2);
        database.verify(
            prepared.review.repo(),
            &prepared.job.id,
            &prepared.token,
            &payload,
        )
    };
    match refused {
        Err(VerificationError::Refused { reason }) => {
            assert_eq!(reason, BATCH_TOO_LARGE_REASON);
        }
        other => panic!("expected the batch limit to refuse, got {other:?}"),
    }
    assert_eq!(snapshot(&path), before, "a refused batch writes nothing");
}

/// Every payload-level class A refusal, against one prepared verify job.
#[test]
fn every_payload_refusal_writes_nothing() {
    let prepared = prepare(&["payload-key"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let finding = prepared.id("payload-key");
    let head = prepared.review.head.clone();
    let base = prepared.review.base.clone();
    let valid = citation(&head, "src/api.ts");
    let evidence = vec![valid.clone()];
    let hypotheses = vec![finding.clone()];
    let no_evidence: Vec<String> = Vec::new();
    let other_revision = citation(&base, "src/api.ts");
    let missing_path = citation(&head, "src/missing.ts");
    let directory = citation(&head, "src");
    let link = citation(&head, "src/link.ts");
    // The evidence lists are bound before the cases so every document borrows a
    // value that lives as long as the table it is checked from.
    let attached_only = vec!["identity-paths".to_owned()];
    let bare_commit = vec![head.clone()];
    let other_revision_ids = vec![other_revision];
    let missing_path_ids = vec![missing_path];
    let directory_ids = vec![directory];
    let link_ids = vec![link];
    let unattached = vec!["not-attached".to_owned()];

    let mut cases: Vec<(&str, Document<'_>, &str)> = vec![
        (
            "confirmed without a citation",
            batch(&hypotheses, "confirmed", &no_evidence, &[], "because"),
            MISSING_EVIDENCE_REASON,
        ),
        (
            "rejected without counterevidence",
            batch(
                &hypotheses,
                "rejected",
                &evidence,
                &no_evidence,
                "the guard is absent",
            ),
            MISSING_COUNTEREVIDENCE_REASON,
        ),
        (
            "rejected with counterevidence that is not code",
            batch(
                &hypotheses,
                "rejected",
                &evidence,
                &attached_only,
                "the guard is absent",
            ),
            COUNTEREVIDENCE_NOT_CODE_REASON,
        ),
        (
            "a bare commit citation",
            batch(
                &hypotheses,
                "confirmed",
                &bare_commit,
                &[],
                "the guard is present",
            ),
            EVIDENCE_BARE_COMMIT_REASON,
        ),
        (
            "a citation of another revision",
            batch(
                &hypotheses,
                "confirmed",
                &other_revision_ids,
                &[],
                "the guard is present",
            ),
            EVIDENCE_NOT_AT_COMMIT_REASON,
        ),
        (
            "a citation of a missing path",
            batch(
                &hypotheses,
                "confirmed",
                &missing_path_ids,
                &[],
                "the guard is present",
            ),
            EVIDENCE_PATH_NOT_FOUND_REASON,
        ),
        (
            "a citation of a directory",
            batch(
                &hypotheses,
                "confirmed",
                &directory_ids,
                &[],
                "the guard is present",
            ),
            EVIDENCE_PATH_NOT_FOUND_REASON,
        ),
        (
            "a citation of a symlink",
            batch(
                &hypotheses,
                "confirmed",
                &link_ids,
                &[],
                "the guard is present",
            ),
            EVIDENCE_PATH_NOT_FOUND_REASON,
        ),
        (
            "an unattached opaque identifier",
            batch(
                &hypotheses,
                "confirmed",
                &unattached,
                &[],
                "the guard is present",
            ),
            EVIDENCE_NOT_ATTACHED_REASON,
        ),
        (
            "an empty rationale",
            batch(&hypotheses, "confirmed", &evidence, &[], ""),
            "empty string",
        ),
        (
            "a document naming neither target field",
            Document::Object(vec![
                ("decision", Document::Text("confirmed")),
                (
                    "evidence_ids",
                    Document::Array(vec![Document::Text("identity-paths")]),
                ),
                ("rationale", Document::Text("because")),
            ]),
            "names no hypothesis",
        ),
        (
            "a document naming both target fields",
            Document::Object(vec![
                ("hypothesis_id", Document::Text(finding.as_str())),
                (
                    "hypothesis_ids",
                    Document::Array(vec![Document::Text(finding.as_str())]),
                ),
                ("decision", Document::Text("confirmed")),
                (
                    "evidence_ids",
                    Document::Array(vec![Document::Text(valid.as_str())]),
                ),
                ("rationale", Document::Text("because")),
            ]),
            "must not be combined",
        ),
        (
            "an empty batch",
            Document::Object(vec![
                ("hypothesis_ids", Document::Array(Vec::new())),
                ("decision", Document::Text("confirmed")),
                (
                    "evidence_ids",
                    Document::Array(vec![Document::Text(valid.as_str())]),
                ),
                ("rationale", Document::Text("because")),
            ]),
            "is empty",
        ),
        (
            "a runtime decision",
            batch(&hypotheses, "runtime_confirmed", &evidence, &[], "because"),
            "D6",
        ),
    ];

    for (name, payload, expected) in cases.drain(..) {
        let before = snapshot(&path);
        match attempt(&prepared, &payload) {
            Err(error) => {
                let message = error.to_string();
                assert!(
                    message.contains(expected),
                    "case `{name}`: expected `{expected}` in `{message}`"
                );
            }
            Ok(verification) => panic!("case `{name}` was accepted: {verification:?}"),
        }
        assert_eq!(snapshot(&path), before, "case `{name}` wrote something");
    }
}

#[test]
fn a_stale_decision_is_recorded_and_the_finding_stays_pending() {
    let prepared = prepare(&["stale-key"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let target = targets(&path)
        .into_iter()
        .find(|target| target.finding == prepared.id("stale-key"))
        .expect("the finding is handed over");
    let moved = enrich(&prepared, "stale-key");
    assert_eq!(moved.revision, target.revision + 1);
    assert_eq!(moved.verification, "pending");

    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![prepared.id("stale-key")];
    let payload = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present",
    );
    decide(
        &prepared,
        &payload,
        VerificationOutcome::Stale,
        VerificationStatus::Pending,
    );

    assert_eq!(stored_by_key(&path, "stale-key").verification, "pending");
    let recorded = runs(&path);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert!(!recorded[0].applied);
    assert_eq!(recorded[0].rejection_reason.as_deref(), Some(STALE_REASON));
    assert_eq!(recorded[0].revision_seen, Some(target.revision));
    assert_eq!(recorded[0].revision_current, Some(moved.revision));
    assert_eq!(
        recorded[0].fingerprint_seen.as_deref(),
        Some(target.fingerprint.as_str())
    );
    assert_eq!(
        recorded[0].fingerprint_current.as_deref(),
        Some(moved.fingerprint.as_str())
    );
}

/// Move one finding's revision and fingerprint through an `enrich`.
fn enrich(prepared: &Prepared, key: &str) -> Stored {
    let repo = prepared.review.repo();
    let finding = prepared.id(key);
    let (job, token, fingerprint) = {
        let mut database = Database::open(repo).expect("reopen the store");
        let (job, token) = claim_lens(
            &mut database,
            repo,
            &prepared.review.candidate.id,
            &prepared.review.head,
            "review.correctness",
        );
        let related = database
            .related_findings(repo, &job.id, &token)
            .expect("read the related history");
        let fingerprint = related
            .findings
            .iter()
            .find(|shown| shown.id == finding)
            .expect("the finding intersects the change")
            .evidence_fingerprint
            .clone();
        (job, token, fingerprint)
    };
    let operation = Document::Object(vec![
        ("operation", Document::Text("enrich")),
        ("finding", Document::Text(finding.as_str())),
        ("fingerprint", Document::Text(fingerprint.as_str())),
        (
            "evidence_ids",
            Document::Array(vec![Document::Text("more-evidence")]),
        ),
        ("reason", Document::Text("the condition is still present")),
    ]);
    {
        let mut database = Database::open(repo).expect("reopen the store");
        reconcile_as(&mut database, repo, &job, &token, vec![operation]);
    }
    stored_by_key(
        &database_path(repo).expect("resolve the database path"),
        key,
    )
}

#[test]
fn a_later_different_decision_never_overwrites_a_decided_finding() {
    let prepared = prepare(&["decided-key"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![prepared.id("decided-key")];
    let confirmed = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present",
    );
    decide(
        &prepared,
        &confirmed,
        VerificationOutcome::Applied,
        VerificationStatus::StaticVerified,
    );

    // A reclaimed job is a new attempt, so the same-attempt conflict gate does not
    // apply. The finding already left `pending`, so the different decision is
    // history, not an overwrite.
    let (job, token) = {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        connection
            .execute(
                "UPDATE jobs SET lease_expires_at = datetime('now', '-1 second') WHERE id = ?1",
                [&prepared.job.id],
            )
            .expect("expire the verify lease");
        let mut database = Database::open(prepared.review.repo()).expect("reopen the store");
        claim_of(&mut database)
    };
    assert_eq!(job.id, prepared.job.id);
    let counterevidence = vec![citation(&prepared.review.head, "src/middleware.ts")];
    let rejected = batch(
        &hypotheses,
        "rejected",
        &[],
        &counterevidence,
        "the guard is present",
    );
    let verification = {
        let mut database = Database::open(prepared.review.repo()).expect("reopen the store");
        database
            .verify(prepared.review.repo(), &job.id, &token, &rejected)
            .expect("the decision is recorded")
    };
    assert_eq!(
        verification.outcomes[0].outcome,
        VerificationOutcome::AlreadyDecided
    );
    assert_eq!(
        verification.outcomes[0].verification_status,
        VerificationStatus::StaticVerified
    );
    assert_eq!(
        stored_by_key(&path, "decided-key").verification,
        "static_verified"
    );
    let recorded = runs(&path);
    assert_eq!(recorded.len(), 2);
    assert!(recorded[0].applied);
    assert!(!recorded[1].applied);
    assert_eq!(
        recorded[1].rejection_reason.as_deref(),
        Some(ALREADY_DECIDED_REASON)
    );
    assert_eq!(recorded[1].decision, "rejected");
}

#[test]
fn an_identical_repeat_is_a_replay_and_a_different_payload_is_a_conflict() {
    let prepared = prepare(&["replayed-key"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![prepared.id("replayed-key")];
    let payload = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present",
    );
    let first = decide(
        &prepared,
        &payload,
        VerificationOutcome::Applied,
        VerificationStatus::StaticVerified,
    );
    assert!(!first.duplicate);
    let after_first = snapshot(&path);

    let replay = attempt(&prepared, &payload).expect("an identical repeat is a replay");
    assert!(replay.duplicate, "{replay:?}");
    assert_eq!(replay.outcomes[0].outcome, VerificationOutcome::Replayed);
    assert_eq!(
        replay.outcomes[0].verification_status,
        VerificationStatus::StaticVerified
    );
    assert_eq!(
        snapshot(&path),
        after_first,
        "a replay adds no run and changes nothing"
    );

    // Same attempt, different decision: a conflicting resubmission, refused whole.
    let counterevidence = vec![citation(&prepared.review.head, "src/middleware.ts")];
    let conflicting = batch(
        &hypotheses,
        "rejected",
        &[],
        &counterevidence,
        "the guard is absent",
    );
    match attempt(&prepared, &conflicting) {
        Err(VerificationError::Refused { reason }) => {
            assert_eq!(reason, CONFLICTING_RESUBMISSION_REASON);
        }
        other => panic!("expected the conflict to be refused, got {other:?}"),
    }
    assert_eq!(
        snapshot(&path),
        after_first,
        "a conflicting resubmission writes nothing"
    );
}

#[test]
fn a_batch_naming_one_hypothesis_twice_is_refused_and_writes_nothing() {
    let prepared = prepare(&["twice-key"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let finding = prepared.id("twice-key");
    let before = snapshot(&path);
    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![finding.clone(), finding];
    let payload = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present",
    );
    match attempt(&prepared, &payload) {
        Err(error) => {
            let message = error.to_string();
            assert!(
                message.contains(DUPLICATE_HYPOTHESIS_REASON),
                "expected `{DUPLICATE_HYPOTHESIS_REASON}` in `{message}`"
            );
        }
        Ok(verification) => panic!("a duplicated target was accepted: {verification:?}"),
    }
    assert_eq!(
        snapshot(&path),
        before,
        "a duplicated target writes no finding, run or transition"
    );
}

#[test]
fn a_batch_extending_an_earlier_decision_replays_the_decided_member() {
    let prepared = prepare(&["decided-first", "decided-later"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let first = prepared.id("decided-first");
    let later = prepared.id("decided-later");
    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];

    // One claim decides its hypotheses over several calls, because the contract
    // carries one decision per call.
    let single = vec![first.clone()];
    let decided = batch(&single, "confirmed", &evidence, &[], "the guard is present");
    let first_call = decide(
        &prepared,
        &decided,
        VerificationOutcome::Applied,
        VerificationStatus::StaticVerified,
    );
    assert!(!first_call.duplicate);
    assert_eq!(runs(&path).len(), 1);

    let both = vec![first.clone(), later.clone()];
    let extended = batch(&both, "confirmed", &evidence, &[], "the guard is present");
    let verification = attempt(&prepared, &extended).expect("the batch is accepted");
    assert_eq!(verification.outcomes.len(), 2, "{verification:?}");
    assert!(
        !verification.duplicate,
        "only the members that were replayed make a whole call a duplicate: {verification:?}"
    );
    assert_eq!(verification.outcomes[0].finding_id, first);
    assert_eq!(
        verification.outcomes[0].outcome,
        VerificationOutcome::Replayed,
        "the decided member was not written again"
    );
    assert_eq!(
        verification.outcomes[0].verification_status,
        VerificationStatus::StaticVerified
    );
    assert_eq!(verification.outcomes[1].finding_id, later);
    assert_eq!(
        verification.outcomes[1].outcome,
        VerificationOutcome::Applied
    );
    assert_eq!(
        verification.outcomes[1].verification_status,
        VerificationStatus::StaticVerified
    );

    let recorded = runs(&path);
    assert_eq!(
        recorded.len(),
        2,
        "the replay adds no run row: {recorded:?}"
    );
    assert_eq!(
        stored_by_key(&path, "decided-later").verification,
        "static_verified"
    );
    assert_eq!(
        stored_by_key(&path, "decided-first").verification,
        "static_verified"
    );
}

#[test]
fn a_batch_changing_a_decided_members_payload_is_refused_with_its_new_member() {
    let prepared = prepare(&["unchanged-member", "pending-member"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let unchanged = prepared.id("unchanged-member");
    let pending = prepared.id("pending-member");
    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let single = vec![unchanged.clone()];
    let decided = batch(&single, "confirmed", &evidence, &[], "the guard is present");
    decide(
        &prepared,
        &decided,
        VerificationOutcome::Applied,
        VerificationStatus::StaticVerified,
    );
    let after_first = snapshot(&path);

    // The same attempt would now mean two things for the first member, so the
    // whole call is refused, including the member it newly names.
    let counterevidence = vec![citation(&prepared.review.head, "src/middleware.ts")];
    let both = vec![unchanged, pending.clone()];
    let conflicting = batch(
        &both,
        "rejected",
        &[],
        &counterevidence,
        "the guard is absent",
    );
    match attempt(&prepared, &conflicting) {
        Err(VerificationError::Refused { reason }) => {
            assert_eq!(reason, CONFLICTING_RESUBMISSION_REASON);
        }
        other => panic!("expected the conflict to be refused, got {other:?}"),
    }
    assert_eq!(
        snapshot(&path),
        after_first,
        "a conflicting resubmission writes nothing, including the new member"
    );
    assert_eq!(
        stored_by_key(&path, "pending-member").verification,
        "pending"
    );
    assert_eq!(runs(&path).len(), 1);
}

#[test]
fn a_closed_candidate_records_refused_rows_and_changes_nothing_else() {
    let prepared = prepare(&["closed-key"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let before = stored_by_key(&path, "closed-key");
    let before_snapshot = snapshot(&path);
    {
        let mut database = Database::open(prepared.review.repo()).expect("reopen the store");
        database
            .close_candidate(&prepared.review.candidate.id, Some("finalizing"))
            .expect("close the candidate");
    }

    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![prepared.id("closed-key")];
    let payload = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present",
    );
    decide(
        &prepared,
        &payload,
        VerificationOutcome::Closed,
        VerificationStatus::Pending,
    );

    let after = stored_by_key(&path, "closed-key");
    assert_eq!(after, before, "a closed candidate's finding is untouched");
    let after_snapshot = snapshot(&path);
    assert_eq!(after_snapshot.runs, before_snapshot.runs + 1);
    assert_eq!(after_snapshot.transitions, before_snapshot.transitions);
    assert_eq!(after_snapshot.coverage, before_snapshot.coverage);
    assert_eq!(after_snapshot.targets, before_snapshot.targets);
    let recorded = runs(&path);
    assert_eq!(recorded.len(), 1);
    assert!(!recorded[0].applied);
    assert_eq!(
        recorded[0].rejection_reason.as_deref(),
        Some(CANDIDATE_CLOSED_REASON)
    );
}

#[test]
fn a_batch_applies_every_pending_member_and_records_one_stale_member() {
    let prepared = prepare(&["first", "second", "third"]);
    let path = database_path(prepared.review.repo()).expect("resolve the database path");
    let moved = enrich(&prepared, "second");
    assert_eq!(moved.verification, "pending");

    let evidence = vec![citation(&prepared.review.head, "src/api.ts")];
    let hypotheses = vec![
        prepared.id("first"),
        prepared.id("second"),
        prepared.id("third"),
    ];
    let payload = batch(
        &hypotheses,
        "confirmed",
        &evidence,
        &[],
        "the guard is present",
    );
    let verification = attempt(&prepared, &payload).expect("the batch is accepted");
    assert_eq!(verification.outcomes.len(), 3, "{verification:?}");
    let outcomes: Vec<VerificationOutcome> = verification
        .outcomes
        .iter()
        .map(|outcome| outcome.outcome)
        .collect();
    assert_eq!(
        outcomes,
        [
            VerificationOutcome::Applied,
            VerificationOutcome::Stale,
            VerificationOutcome::Applied,
        ]
    );
    assert_eq!(
        stored_by_key(&path, "first").verification,
        "static_verified"
    );
    assert_eq!(stored_by_key(&path, "second").verification, "pending");
    assert_eq!(
        stored_by_key(&path, "third").verification,
        "static_verified"
    );
    let recorded = runs(&path);
    assert_eq!(recorded.len(), 3, "{recorded:?}");
    assert_eq!(recorded.iter().filter(|run| run.applied).count(), 2);
    let stale = recorded
        .iter()
        .find(|run| !run.applied)
        .expect("the stale member was recorded");
    assert_eq!(stale.rejection_reason.as_deref(), Some(STALE_REASON));
}

#[test]
fn a_rejected_finding_still_blocks_a_create_of_the_same_key() {
    let prepared = prepare(&["shared-key"]);
    let repo = prepared.review.repo();
    let counterevidence = vec![citation(&prepared.review.head, "src/middleware.ts")];
    let hypotheses = vec![prepared.id("shared-key")];
    let payload = batch(
        &hypotheses,
        "rejected",
        &[],
        &counterevidence,
        "the global middleware enforces ownership",
    );
    decide(
        &prepared,
        &payload,
        VerificationOutcome::Applied,
        VerificationStatus::Rejected,
    );

    let (job, token) = {
        let mut database = Database::open(repo).expect("reopen the store");
        claim_lens(
            &mut database,
            repo,
            &prepared.review.candidate.id,
            &prepared.review.head,
            "review.correctness",
        )
    };
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&prepared.review.head, "src/api.ts");
    let reconciliation = {
        let mut database = Database::open(repo).expect("reopen the store");
        reconcile_as(
            &mut database,
            repo,
            &job,
            &token,
            vec![create("shared-key", &symbol, &cited)],
        )
    };
    assert_eq!((reconciliation.applied, reconciliation.refused), (0, 1));
    let reason = reconciliation.transitions[0]
        .rejection_reason
        .as_deref()
        .expect("the refusal states why");
    assert!(
        reason.starts_with("duplicate_of:"),
        "the named limit still refuses the duplicate: {reason}"
    );
    let path = database_path(repo).expect("resolve the database path");
    assert_eq!(
        stored_by_key(&path, "shared-key").verification,
        "rejected",
        "a refused create leaves the rejected finding as it was"
    );
}
