//! FR-23 S2, S4 and D3, D7: a finding's verification state is separate from its
//! reconciliation lifecycle, a verify job's hand-over is durable, and every
//! decision attempt is kept whether it was applied or not.
//!
//! Every fixture is a real Git repository in a temporary directory, and every
//! assertion reads either the rows the store wrote or the row it reads back.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use reviewgraph_core::contract::Document;
use reviewgraph_core::reconcile::symbol_id;
use reviewgraph_storage::{
    Candidate, CandidateFinalization, Claim, Database, Error, Finding, Job, NewFinding,
    OpenCandidate, Reconciliation, SCHEMA_VERSION, VerificationStatus, database_path,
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

/// The seven verification states FR-23 S2 names, in the order it names them.
const STATUSES: [&str; 7] = [
    "proposed",
    "pending",
    "static_verified",
    "rejected",
    "inconclusive",
    "runtime_confirmed",
    "runtime_refuted",
];

/// A repository whose one candidate reviews the commit it was opened at.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: Candidate,
    commit: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/api.ts",
        "export function target() { return 1; }\n",
    );
    let base = commit(repo, "base");
    let candidate = {
        let mut database = Database::open(repo).expect("open store");
        database
            .open_candidate(
                repo,
                &OpenCandidate {
                    base: &base,
                    branch: None,
                    intent: None,
                },
            )
            .expect("open candidate")
    };
    Fixture {
        dir,
        candidate,
        commit: base,
    }
}

/// Create one finding through the store's own entry point.
fn finding(database: &mut Database, fixture: &Fixture, key: &str) -> Finding {
    let fingerprint = format!("fingerprint-{key}");
    let title = format!("{key} finding");
    let detail = format!("evidence for {key}");
    let symbol = symbol_id("src/api.ts", "target");
    database
        .record_finding(&NewFinding {
            candidate: &fixture.candidate.id,
            deduplication_key: key,
            state: "open",
            first_seen_commit: &fixture.commit,
            evidence_fingerprint: &fingerprint,
            title: &title,
            detail: &detail,
            symbols: &[symbol.as_str()],
        })
        .expect("record the finding")
}

/// One stored finding row exactly as its own columns hold it, with its scopes.
///
/// The verification column is deliberately absent: this is what a schema-fourteen
/// store keeps, so comparing the tuple before and after the upgrade proves the
/// migration added a column instead of rewriting the finding.
fn stored_row(path: &Path, key: &str) -> StoredRow {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    let row = connection
        .query_row(
            "SELECT id, repository_id, candidate_id, deduplication_key, state,
                    first_seen_commit, evidence_fingerprint, title, detail, revision
               FROM findings WHERE deduplication_key = ?1",
            [key],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, i64>(9)?,
                ))
            },
        )
        .expect("read the finding row");
    let mut statement = connection
        .prepare(
            "SELECT symbol_id, seen_commit, seen_hash, origin FROM finding_symbols
              WHERE finding_id = ?1 ORDER BY position",
        )
        .expect("prepare the scope query");
    let symbols = statement
        .query_map([&row.0], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .expect("query the scopes")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect the scopes");
    StoredRow { row, symbols }
}

/// The mutable part of a finding, held apart so a rewind can compare it whole.
#[derive(Debug, PartialEq, Eq)]
struct StoredRow {
    row: (
        String,
        i64,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
    ),
    symbols: Vec<(String, Option<String>, Option<String>, String)>,
}

/// Whether one table exists in the store.
fn table_exists(path: &Path, table: &str) -> bool {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    let count: i64 = connection
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )
        .expect("count the table");
    count == 1
}

#[test]
fn a_fresh_store_reaches_schema_seventeen_and_stores_the_three_additions() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    finding(&mut database, &fixture, "fresh");
    let path = database.path().to_path_buf();
    drop(database);

    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the schema version");
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    assert_eq!(version, 19);
    let columns: Vec<String> = connection
        .prepare("SELECT name FROM pragma_table_info('findings')")
        .expect("prepare the column query")
        .query_map([], |row| row.get(0))
        .expect("query the columns")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the columns");
    assert!(
        columns.contains(&"verification_status".to_owned()),
        "a finding carries its verification state: {columns:?}"
    );

    assert!(table_exists(&path, "verification_targets"));
    assert!(table_exists(&path, "verification_runs"));

    // The enum the schema is the authority for spells exactly those seven values,
    // and every one of them parses back to itself.
    let spelled: Vec<&str> = [
        VerificationStatus::Proposed,
        VerificationStatus::Pending,
        VerificationStatus::StaticVerified,
        VerificationStatus::Rejected,
        VerificationStatus::Inconclusive,
        VerificationStatus::RuntimeConfirmed,
        VerificationStatus::RuntimeRefuted,
    ]
    .iter()
    .map(|status| status.as_str())
    .collect();
    assert_eq!(spelled, STATUSES);
    for name in STATUSES {
        let parsed = VerificationStatus::parse(name).expect("a schema value parses");
        assert_eq!(parsed.as_str(), name, "`{name}` round-trips");
    }
    assert_eq!(
        VerificationStatus::parse("static_verified"),
        Some(VerificationStatus::StaticVerified)
    );
    assert_eq!(VerificationStatus::parse("approved"), None);
}

#[test]
fn a_schema_fourteen_store_upgrades_in_place_and_proposes_its_legacy_findings() {
    let fixture = fixture();
    let path = {
        let mut database = Database::open(fixture.dir.path()).expect("open store");
        finding(&mut database, &fixture, "legacy");
        database.path().to_path_buf()
    };
    // There is no way for a test to build a schema-fourteen store from code this
    // tree no longer holds — a test may not read an earlier commit — so the
    // fourteen store is the store this build just wrote with exactly the schema
    // fifteen additions removed. That is the same rewind `gc` and the schema-ten
    // migration test use, and it leaves a store that is schema fourteen in every
    // column and row it holds.
    let before = {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        connection
            .execute_batch(
                "DROP TABLE verification_runs;
                 DROP TABLE verification_targets;
                 DROP TABLE analysis_modules;
                 ALTER TABLE findings DROP COLUMN verification_status;
                 ALTER TABLE coverage_units DROP COLUMN module_version;
                 ALTER TABLE coverage_units DROP COLUMN module_invalidated_reason;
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
                 PRAGMA user_version = 14;",
            )
            .expect("rewind the schema to version fourteen");
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("read the rewound version");
        assert_eq!(version, 14, "the fixture really is a schema-fourteen store");
        stored_row(&path, "legacy")
    };

    let database = Database::open(fixture.dir.path()).expect("open the migrated store");
    let after = stored_row(&path, "legacy");
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the migrated version");
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    assert_eq!(
        after, before,
        "the finding's own columns survive the upgrade"
    );
    assert_eq!(
        database.path(),
        database_path(fixture.dir.path()).expect("resolve the database path"),
        "the store was upgraded where it lives instead of being replaced"
    );

    // D7: a finding nobody challenged is `proposed`, never `static_verified`, and the
    // report shows it as unverified because it is not a published finding.
    let status: String = connection
        .query_row(
            "SELECT verification_status FROM findings WHERE deduplication_key = 'legacy'",
            [],
            |row| row.get(0),
        )
        .expect("read the verification status");
    assert_eq!(status, "proposed");
    let report = database
        .finalization(&fixture.candidate.id)
        .expect("read the finalization report");
    assert_eq!(report.unverified.len(), 1);
    assert_eq!(
        report.unverified[0].finding.verification_status,
        VerificationStatus::Proposed,
        "the read type carries the status the migration gave the legacy row"
    );
    assert!(
        report.pending.is_empty(),
        "an unchallenged finding is never one of the published ones"
    );
}

#[test]
fn the_check_constraints_refuse_an_unknown_status_and_an_unknown_decision() {
    let fixture = fixture();
    let stored = {
        let mut database = Database::open(fixture.dir.path()).expect("open store");
        let stored = finding(&mut database, &fixture, "guarded");
        database
            .submit_job(&fixture.candidate.id, &fixture.commit, "verify")
            .expect("submit a verify job");
        stored
    };

    let connection = rusqlite::Connection::open(database_path(fixture.dir.path()).unwrap())
        .expect("open the store directly");
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .expect("enable foreign keys");

    let refused = connection.execute(
        "UPDATE findings SET verification_status = 'approved' WHERE id = ?1",
        [&stored.id],
    );
    let failure = refused.expect_err("the status outside the seven is refused");
    assert!(
        failure.to_string().contains("CHECK"),
        "the refusal is the column's check: {failure}"
    );
    let status: String = connection
        .query_row(
            "SELECT verification_status FROM findings WHERE id = ?1",
            [&stored.id],
            |row| row.get(0),
        )
        .expect("read the unchanged status");
    assert_eq!(status, "proposed", "a refused write changes nothing");

    let job: String = connection
        .query_row("SELECT id FROM jobs WHERE kind = 'verify'", [], |row| {
            row.get(0)
        })
        .expect("read the verify job");
    let refused = connection.execute(
        "INSERT INTO verification_runs
            (job_id, claim_attempt, finding_id, decision, evidence, preconditions,
             counterevidence, commit_sha, applied, recorded_at)
         VALUES (?1, 1, ?2, 'accepted', '[]', '[]', '[]', ?3, 0, 'now')",
        rusqlite::params![job, stored.id, fixture.commit],
    );
    let failure = refused.expect_err("the decision outside the three is refused");
    assert!(
        failure.to_string().contains("CHECK"),
        "the refusal is the decision's check: {failure}"
    );
    let runs: i64 = connection
        .query_row("SELECT count(*) FROM verification_runs", [], |row| {
            row.get(0)
        })
        .expect("count the runs");
    assert_eq!(runs, 0, "a refused decision writes no run");
}

#[test]
fn record_finding_stores_a_new_finding_proposed() {
    let fixture = fixture();

    let stored = {
        let mut database = Database::open(fixture.dir.path()).expect("open store");
        finding(&mut database, &fixture, "new")
    };
    assert_eq!(stored.verification_status, VerificationStatus::Proposed);
    assert_eq!(stored.verification_status.as_str(), "proposed");

    let connection = rusqlite::Connection::open(database_path(fixture.dir.path()).unwrap())
        .expect("open the store directly");
    let recorded: String = connection
        .query_row(
            "SELECT verification_status FROM findings WHERE id = ?1",
            [&stored.id],
            |row| row.get(0),
        )
        .expect("read the recorded status");
    assert_eq!(
        recorded, "proposed",
        "the column's default is what wrote it"
    );
}

/// The reviewed change's base: `target` changes at the head, `other` does not.
const REVIEW_BASE: &str =
    "export function target() { return 1; }\nexport function other() { return 2; }\n";
/// The reviewed head: only `target`'s own definition text changes.
const REVIEW_HEAD: &str =
    "export function target() { return 9; }\nexport function other() { return 2; }\n";
/// A second reviewed head, for the commit boundary a batch never crosses.
const REVIEW_HEAD_AGAIN: &str =
    "export function target() { return 10; }\nexport function other() { return 2; }\n";

/// A repository whose candidate reviews a committed change, with one claimed
/// reviewer job that has recorded its analysis and read its related history.
struct Review {
    dir: tempfile::TempDir,
    candidate: Candidate,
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
    build_review(REVIEW_HEAD)
}

fn build_review(head_api: &str) -> Review {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", REVIEW_BASE);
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
    let head = commit(repo, "head");
    let (job, token) = claim_lens(&mut database, repo, &candidate.id, &head, "review.security");
    Review {
        dir,
        candidate,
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
    assert_eq!(
        job.id, submitted.job.id,
        "the job this lens submitted is the one claimed"
    );
    database
        .record_analysis(&job.id, &token, &judged_analysis())
        .expect("record the analysis");
    database
        .related_findings(repo, &job.id, &token)
        .expect("read the related history");
    (job, token)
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

/// A `<commit>:<path>` citation of the reviewed file.
fn citation(commit: &str) -> String {
    format!("{commit}:src/api.ts")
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

/// Open the store as a reader when nobody holds it open.
///
/// `immutable=1` is what makes a read-only reader possible at all: the store keeps
/// its contents in WAL mode, and a read-only connection may neither recover a log
/// nor create the shared-memory file a live one needs. The flag is the promise
/// that the file nobody holds open is complete, which is exactly the state these
/// assertions measure.
fn read_only(path: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        format!("file:{}?immutable=1", path.display()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("open the closed store read-only")
}

/// How many findings, hand-overs and jobs a store holds.
#[derive(Debug, PartialEq, Eq)]
struct Counts {
    findings: i64,
    targets: i64,
    jobs: i64,
}

fn counts(path: &Path) -> Counts {
    let connection = read_only(path);
    let count = |table: &str| {
        connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("count the rows")
    };
    Counts {
        findings: count("findings"),
        targets: count("verification_targets"),
        jobs: count("jobs"),
    }
}

/// The finding keyed `key`, exactly as its own row holds it.
#[derive(Debug, PartialEq, Eq)]
struct Stored {
    id: String,
    revision: i64,
    fingerprint: String,
    verification: String,
}

fn stored(path: &Path, key: &str) -> Stored {
    let connection = read_only(path);
    connection
        .query_row(
            "SELECT id, revision, evidence_fingerprint, verification_status
               FROM findings WHERE deduplication_key = ?1",
            [key],
            |row| {
                Ok(Stored {
                    id: row.get(0)?,
                    revision: row.get(1)?,
                    fingerprint: row.get(2)?,
                    verification: row.get(3)?,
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

/// One verify job, with how many findings it holds.
#[derive(Debug, PartialEq, Eq)]
struct VerifyJob {
    id: String,
    kind: String,
    state: String,
    candidate: String,
    commit: String,
    generation: i64,
    targets: i64,
}

fn verify_jobs(path: &Path) -> Vec<VerifyJob> {
    let connection = read_only(path);
    connection
        .prepare(
            "SELECT jobs.id, jobs.kind, jobs.state, jobs.candidate_id, jobs.commit_sha,
                    jobs.generation,
                    (SELECT count(*) FROM verification_targets
                      WHERE verification_targets.job_id = jobs.id)
               FROM jobs
              WHERE jobs.kind = 'verify' OR jobs.kind LIKE 'verify:%'
              ORDER BY jobs.created_at, jobs.rowid",
        )
        .expect("prepare the job query")
        .query_map([], |row| {
            Ok(VerifyJob {
                id: row.get(0)?,
                kind: row.get(1)?,
                state: row.get(2)?,
                candidate: row.get(3)?,
                commit: row.get(4)?,
                generation: row.get(5)?,
                targets: row.get(6)?,
            })
        })
        .expect("query the verify jobs")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the verify jobs")
}

/// A hash over every finding, hand-over and job row of a store nobody holds open.
fn state_hash(path: &Path) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let connection = read_only(path);
    let mut hasher = DefaultHasher::new();
    for table in ["findings", "verification_targets", "jobs"] {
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
    hasher.finish()
}

/// Run `attempt` against a freshly opened store, reporting what the store held
/// when it was opened and what it holds once it is closed again.
fn closed_store_effect<F>(repo: &Path, attempt: F) -> (Counts, Counts, u64, u64)
where
    F: FnOnce(&mut Database),
{
    let path = database_path(repo).expect("resolve the database path");
    let before = counts(&path);
    let before_hash = state_hash(&path);
    {
        let mut database = Database::open(repo).expect("reopen the store");
        attempt(&mut database);
    }
    (before, counts(&path), before_hash, state_hash(&path))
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

#[test]
fn a_create_is_pending_and_hands_the_finding_to_one_queued_verify_job() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let path = {
        let mut database = Database::open(review.repo()).expect("open store");
        let reconciliation = reconcile(
            &mut database,
            &review,
            vec![create("new-key", &symbol, &citation(&review.head))],
        );
        assert_eq!(
            (
                reconciliation.applied,
                reconciliation.refused,
                reconciliation.stale
            ),
            (1, 0, 0)
        );
        database.path().to_path_buf()
    };

    // The finding is staged, not proposed: nobody has challenged it yet.
    let created = stored(&path, "new-key");
    assert_eq!(created.verification, "pending");
    assert_eq!(created.revision, 0);

    // One hand-over, carrying the revision and the fingerprint the finding holds.
    let hand_overs = targets(&path);
    assert_eq!(hand_overs.len(), 1, "{hand_overs:?}");
    assert_eq!(hand_overs[0].finding, created.id);
    assert_eq!(hand_overs[0].revision, created.revision);
    assert_eq!(hand_overs[0].fingerprint, created.fingerprint);

    // One queued verify job for the reviewer job's own candidate, commit, generation.
    let jobs = verify_jobs(&path);
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert_eq!(
        jobs[0].id, hand_overs[0].job,
        "the target points at that job"
    );
    assert_eq!(jobs[0].kind, "verify");
    assert_eq!(jobs[0].state, "queued");
    assert_eq!(jobs[0].candidate, review.candidate.id);
    assert_eq!(jobs[0].commit, review.head);
    assert_eq!(jobs[0].generation, review.job.generation);
    assert_eq!(jobs[0].targets, 1);
}

#[test]
fn two_creates_in_one_reconciliation_share_one_verify_job() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let path = {
        let mut database = Database::open(review.repo()).expect("open store");
        reconcile(
            &mut database,
            &review,
            vec![
                create("first-key", &symbol, &cited),
                create("second-key", &symbol, &cited),
            ],
        );
        database.path().to_path_buf()
    };

    let jobs = verify_jobs(&path);
    assert_eq!(jobs.len(), 1, "one snapshot batch is one job: {jobs:?}");
    assert_eq!(jobs[0].targets, 2);
    let hand_overs = targets(&path);
    assert_eq!(hand_overs.len(), 2);
    assert!(
        hand_overs.iter().all(|target| target.job == jobs[0].id),
        "both findings were handed to that one job: {hand_overs:?}"
    );
    let keys: Vec<Stored> = ["first-key", "second-key"]
        .iter()
        .map(|key| stored(&path, key))
        .collect();
    assert!(
        keys.iter().all(|row| row.verification == "pending"),
        "{keys:?}"
    );
}

#[test]
fn the_batch_holds_exactly_the_limit_and_the_limit_is_configurable() {
    /// Six creates at one commit, over the jobs they are handed to.
    fn six_creates(limit: Option<usize>) -> Vec<VerifyJob> {
        let review = review();
        let symbol = symbol_id("src/api.ts", "target");
        let cited = citation(&review.head);
        let keys: Vec<String> = (1..=6).map(|n| format!("key-{n}")).collect();
        let path = {
            let mut database = Database::open(review.repo()).expect("open store");
            if let Some(limit) = limit {
                database.set_verification_batch_limit(limit);
            }
            let operations = keys
                .iter()
                .map(|key| create(key, &symbol, &cited))
                .collect();
            reconcile(&mut database, &review, operations);
            database.path().to_path_buf()
        };
        assert_eq!(targets(&path).len(), 6, "every create is handed over once");
        verify_jobs(&path)
    }

    // The default batch is five (FR-23 S7), so six creates are two jobs.
    let jobs = six_creates(None);
    assert_eq!(
        jobs.iter().map(|job| job.kind.as_str()).collect::<Vec<_>>(),
        ["verify", "verify:2"],
        "{jobs:?}"
    );
    assert_eq!(
        jobs.iter().map(|job| job.targets).collect::<Vec<_>>(),
        [5, 1],
        "the first batch holds exactly the limit: {jobs:?}"
    );

    // A store configured with a smaller target reads it instead of the default.
    let jobs = six_creates(Some(2));
    assert_eq!(
        jobs.iter().map(|job| job.kind.as_str()).collect::<Vec<_>>(),
        ["verify", "verify:2", "verify:3"],
        "{jobs:?}"
    );
    assert_eq!(
        jobs.iter().map(|job| job.targets).collect::<Vec<_>>(),
        [2, 2, 2],
        "the configured limit decides the batch: {jobs:?}"
    );
}

#[test]
fn a_create_after_the_verify_job_was_claimed_opens_a_new_job() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let path = {
        let mut database = Database::open(review.repo()).expect("open store");
        reconcile(
            &mut database,
            &review,
            vec![create("first-key", &symbol, &cited)],
        );
        // The verify job is the only work left in the queue, and its claimant
        // holds the finding it was handed.
        let (claimed, _token) = claim_of(&mut database);
        assert_eq!(claimed.kind, "verify");
        assert_eq!(claimed.state, "claimed");

        let (job, token) = claim_lens(
            &mut database,
            review.repo(),
            &review.candidate.id,
            &review.head,
            "review.correctness",
        );
        reconcile_as(
            &mut database,
            review.repo(),
            &job,
            &token,
            vec![create("second-key", &symbol, &cited)],
        );
        database.path().to_path_buf()
    };

    let jobs = verify_jobs(&path);
    assert_eq!(jobs.len(), 2, "a claimed batch cannot take another finding");
    assert_eq!(jobs[0].state, "claimed");
    assert_eq!(
        jobs[0].targets, 1,
        "the claimed job never gains a target: {jobs:?}"
    );
    assert_eq!(jobs[1].kind, "verify:2");
    assert_eq!(jobs[1].state, "queued");
    assert_eq!(jobs[1].targets, 1);
    let hand_overs = targets(&path);
    assert_eq!(
        hand_overs
            .iter()
            .find(|target| target.job == jobs[1].id)
            .expect("the second finding was handed to the new job")
            .finding,
        stored(&path, "second-key").id
    );
}

#[test]
fn a_batch_never_crosses_the_commit_it_was_opened_at() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let path = {
        let mut database = Database::open(review.repo()).expect("open store");
        reconcile(
            &mut database,
            &review,
            vec![create("first-key", &symbol, &citation(&review.head))],
        );

        // A second commit the same candidate is reviewed at.
        write(review.repo(), "src/api.ts", REVIEW_HEAD_AGAIN);
        let head = commit(review.repo(), "second head");
        // The queued verify job of the first commit is the next due job; claim it
        // so the lens job of the second commit is the one this test claims.
        let (first, _token) = claim_of(&mut database);
        assert_eq!(first.kind, "verify");
        assert_eq!(first.commit, review.head);

        let (job, token) = claim_lens(
            &mut database,
            review.repo(),
            &review.candidate.id,
            &head,
            "review.correctness",
        );
        reconcile_as(
            &mut database,
            review.repo(),
            &job,
            &token,
            vec![create("second-key", &symbol, &citation(&head))],
        );
        database.path().to_path_buf()
    };

    let jobs = verify_jobs(&path);
    assert_eq!(jobs.len(), 2, "a second commit opens its own job: {jobs:?}");
    assert_eq!(jobs[0].commit, review.head);
    assert_ne!(jobs[0].commit, jobs[1].commit, "one job per commit");
    assert_eq!(jobs[0].targets, 1);
    assert_eq!(jobs[1].targets, 1);
    let hand_overs = targets(&path);
    assert_eq!(hand_overs.len(), 2);
    // Neither finding crosses to the other commit's job.
    assert_eq!(
        hand_overs
            .iter()
            .find(|target| target.finding == stored(&path, "first-key").id)
            .expect("the first finding was handed over")
            .job,
        jobs[0].id
    );
    assert_eq!(
        hand_overs
            .iter()
            .find(|target| target.finding == stored(&path, "second-key").id)
            .expect("the second finding was handed over")
            .job,
        jobs[1].id
    );
}

#[test]
fn a_refused_create_writes_no_finding_target_or_verify_job() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let repo = review.repo().to_path_buf();
    let path = database_path(&repo).expect("resolve the database path");
    let applied = {
        let mut database = Database::open(&repo).expect("open store");
        reconcile(
            &mut database,
            &review,
            vec![create("shared", &symbol, &cited)],
        );
        // The first finding's verify job is the next due job; claim it so the lens
        // job this test submits is the one claimed next.
        let (verify, _token) = claim_of(&mut database);
        assert_eq!(verify.kind, "verify");
        claim_lens(
            &mut database,
            &repo,
            &review.candidate.id,
            &review.head,
            "review.correctness",
        )
    };

    // A key this candidate already holds is refused as a duplicate.
    let (job, token) = applied;
    let (before, after, _, _) = closed_store_effect(&repo, |database| {
        let refused = reconcile_as(
            database,
            &repo,
            &job,
            &token,
            vec![create("shared", &symbol, &cited)],
        );
        assert_eq!((refused.applied, refused.refused), (0, 1));
        assert!(
            refused.transitions[0]
                .rejection_reason
                .as_deref()
                .expect("the refusal states why")
                .starts_with("duplicate_of:"),
            "{refused:?}"
        );
    });
    assert_eq!(
        after, before,
        "a duplicate create writes no finding, target or verify job"
    );

    // A create whose claim generation is no longer current is stale.
    let (job, token) = {
        let mut database = Database::open(&repo).expect("open store");
        claim_lens(
            &mut database,
            &repo,
            &review.candidate.id,
            &review.head,
            "review.resilience",
        )
    };
    {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        connection
            .execute("UPDATE candidates SET generation = generation + 1", [])
            .expect("supersede the candidate generation");
    }
    let (before, after, _, _) = closed_store_effect(&repo, |database| {
        let refused = reconcile_as(
            database,
            &repo,
            &job,
            &token,
            vec![create("stale-key", &symbol, &cited)],
        );
        assert_eq!(refused.stale, 1, "{refused:?}");
    });
    assert_eq!(
        after, before,
        "a stale create writes no finding, target or verify job"
    );
}

#[test]
fn a_create_on_a_closed_candidate_leaves_the_closed_store_unchanged() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let repo = review.repo().to_path_buf();
    let (job, token) = {
        let mut database = Database::open(&repo).expect("open store");
        reconcile(
            &mut database,
            &review,
            vec![create("first-key", &symbol, &cited)],
        );
        // The first finding's verify job is the next due job; claim it so the lens
        // job this test submits is the one claimed next.
        let (verify, _token) = claim_of(&mut database);
        assert_eq!(verify.kind, "verify");
        let (job, token) = claim_lens(
            &mut database,
            &repo,
            &review.candidate.id,
            &review.head,
            "review.correctness",
        );
        database
            .close_candidate(&review.candidate.id, Some("finalizing"))
            .expect("close the candidate");
        (job, token)
    };

    let (before, after, before_hash, after_hash) = closed_store_effect(&repo, |database| {
        let refused = reconcile_as(
            database,
            &repo,
            &job,
            &token,
            vec![create("late-key", &symbol, &cited)],
        );
        assert_eq!((refused.applied, refused.refused), (0, 1));
        assert_eq!(
            refused.transitions[0].rejection_reason.as_deref(),
            Some(reviewgraph_core::reconcile::CANDIDATE_CLOSED_REASON)
        );
    });
    assert_eq!(
        after, before,
        "a create on a closed candidate writes no finding, target or verify job"
    );
    assert_eq!(
        after_hash, before_hash,
        "the closed store's findings, hand-overs and jobs are untouched"
    );
}

#[test]
fn a_create_before_the_analysis_gate_is_refused_and_writes_nothing() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let repo = review.repo().to_path_buf();
    // A second claim that has not recorded its own analysis yet.
    let (job, token) = {
        let mut database = Database::open(&repo).expect("open store");
        database
            .submit_job(&review.candidate.id, &review.head, "review.correctness")
            .expect("submit the review job");
        claim_of(&mut database)
    };

    let (before, after, _, _) = closed_store_effect(&repo, |database| {
        match database.reconcile(
            &repo,
            &job.id,
            &token,
            &submission(vec![create("gated-key", &symbol, &cited)]),
        ) {
            Err(Error::AnalysisNotRecorded { id }) => assert_eq!(id, job.id),
            other => panic!("expected the analysis gate to refuse, got {other:?}"),
        }
    });
    assert_eq!(
        after, before,
        "a gated create writes no finding, target or verify job"
    );
}

#[test]
fn an_identical_replay_adds_no_job_and_no_target() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    {
        let mut database = Database::open(review.repo()).expect("open store");
        reconcile(
            &mut database,
            &review,
            vec![create("replayed-key", &symbol, &cited)],
        );
    }
    let path = database_path(review.repo()).expect("resolve the database path");
    let after_first = counts(&path);
    assert_eq!(
        after_first,
        Counts {
            findings: 1,
            targets: 1,
            jobs: 2,
        },
        "one finding, one hand-over and the reviewer's own job plus the verify job"
    );

    {
        let mut database = Database::open(review.repo()).expect("reopen the store");
        let replay = database
            .reconcile(
                review.repo(),
                &review.job.id,
                &review.token,
                &submission(vec![create("replayed-key", &symbol, &cited)]),
            )
            .expect("an identical replay is a replay");
        assert!(replay.duplicate, "the second submission is a replay");
    }
    assert_eq!(
        counts(&path),
        after_first,
        "a replay adds no finding, no target and no verify job"
    );
}

#[test]
fn a_legacy_recorded_finding_stays_proposed_with_no_target() {
    let fixture = fixture();
    let path = {
        let mut database = Database::open(fixture.dir.path()).expect("open store");
        let recorded = finding(&mut database, &fixture, "legacy-path");
        assert_eq!(recorded.verification_status, VerificationStatus::Proposed);
        database.path().to_path_buf()
    };

    assert_eq!(stored(&path, "legacy-path").verification, "proposed");
    assert!(
        targets(&path).is_empty(),
        "a finding nobody challenged was never handed to a job"
    );
    assert!(verify_jobs(&path).is_empty());
}

/// One `rg_verify_submit` document stating one decision about one hypothesis.
fn decision<'a>(
    hypothesis: &'a str,
    settled: &'a str,
    evidence: &[&'a str],
    counterevidence: &[&'a str],
    rationale: &'a str,
) -> Document<'a> {
    Document::Object(vec![
        ("hypothesis_id", Document::Text(hypothesis)),
        ("decision", Document::Text(settled)),
        (
            "evidence_ids",
            Document::Array(evidence.iter().map(|id| Document::Text(id)).collect()),
        ),
        ("preconditions", Document::Array(Vec::new())),
        (
            "counterevidence",
            Document::Array(
                counterevidence
                    .iter()
                    .map(|id| Document::Text(id))
                    .collect(),
            ),
        ),
        ("rationale", Document::Text(rationale)),
    ])
}

/// One `resolve` of an existing finding, echoing the fingerprint it was shown.
fn resolve<'a>(finding: &'a str, fingerprint: &'a str, evidence: &'a str) -> Document<'a> {
    Document::Object(vec![
        ("operation", Document::Text("resolve")),
        ("finding", Document::Text(finding)),
        ("fingerprint", Document::Text(fingerprint)),
        (
            "evidence_ids",
            Document::Array(vec![Document::Text(evidence)]),
        ),
        ("reason", Document::Text("the guard is in place now")),
    ])
}

/// Claim the next due job — the verify job a create queued — and check it is one.
fn claim_verify(database: &mut Database) -> (Job, String) {
    let (job, token) = claim_of(database);
    assert_eq!(job.kind.split(':').next(), Some("verify"), "{job:?}");
    (job, token)
}

/// Submit one decision about one hypothesis to the claimed verify job.
fn submit_decision(
    database: &mut Database,
    review: &Review,
    job: &Job,
    token: &str,
    document: &Document<'_>,
) -> reviewgraph_storage::Verification {
    database
        .verify(review.repo(), &job.id, token, document)
        .expect("apply the verifier decision")
}

/// The deduplication keys one finalization section holds, in report order.
fn keys_of(report: &CandidateFinalization, section: &str) -> Vec<String> {
    let entries = match section {
        "pending" => &report.pending,
        "unverified" => &report.unverified,
        "triage" => &report.triage,
        "resolved" => &report.resolved,
        other => panic!("no finalization section `{other}`"),
    };
    entries
        .iter()
        .map(|entry| entry.finding.deduplication_key.clone())
        .collect()
}

#[test]
fn a_created_finding_is_unverified_until_a_verifier_confirms_it() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let mut database = Database::open(review.repo()).expect("open store");
    reconcile(
        &mut database,
        &review,
        vec![create("hypothesis", &symbol, &cited)],
    );

    // D4: a finding nobody has challenged yet is not published, so it is not one of
    // the report's `pending` findings either.
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert!(report.pending.is_empty(), "{:?}", report.pending);
    assert_eq!(keys_of(&report, "unverified"), ["hypothesis"]);
    assert_eq!(
        report.unverified[0].finding.verification_status,
        VerificationStatus::Pending,
        "a created finding is queued for its verify job"
    );
    assert!(report.triage.is_empty());
    assert_eq!(report.rejected_count, 0);

    // The real verify path is what publishes it.
    let published = report.unverified[0].finding.id.clone();
    let (job, token) = claim_verify(&mut database);
    let verification = submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &published,
            "confirmed",
            &[&cited],
            &[],
            "the ownership check covers every path the change reaches",
        ),
    );
    assert_eq!(
        verification.outcomes[0].outcome,
        reviewgraph_storage::VerificationOutcome::Applied
    );

    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization again");
    assert_eq!(keys_of(&report, "pending"), ["hypothesis"]);
    assert_eq!(report.pending[0].finding.id, published);
    assert_eq!(
        report.pending[0].finding.verification_status,
        VerificationStatus::StaticVerified
    );
    assert!(report.unverified.is_empty(), "{:?}", report.unverified);
    assert!(report.triage.is_empty());
    assert_eq!(report.rejected_count, 0);
}

#[test]
fn an_inconclusive_challenge_is_reported_as_triage() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let mut database = Database::open(review.repo()).expect("open store");
    reconcile(
        &mut database,
        &review,
        vec![create("undecided", &symbol, &cited)],
    );
    let finding = database
        .finalization(&review.candidate.id)
        .expect("read the finalization")
        .unverified[0]
        .finding
        .id
        .clone();
    let (job, token) = claim_verify(&mut database);
    submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &finding,
            "inconclusive",
            &[],
            &[],
            "no runtime harness exists, so the guard cannot be observed",
        ),
    );

    // FR-23 S6: an inconclusive hypothesis is triage, never a confirmed finding.
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(keys_of(&report, "triage"), ["undecided"]);
    assert_eq!(
        report.triage[0].finding.verification_status,
        VerificationStatus::Inconclusive
    );
    assert!(report.pending.is_empty(), "{:?}", report.pending);
    assert!(report.unverified.is_empty(), "{:?}", report.unverified);
    assert_eq!(report.rejected_count, 0);
}

#[test]
fn a_rejected_or_runtime_refuted_finding_is_counted_and_shown_nowhere() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let mut database = Database::open(review.repo()).expect("open store");
    reconcile(
        &mut database,
        &review,
        vec![create("refused", &symbol, &cited)],
    );
    let rejected = database
        .finalization(&review.candidate.id)
        .expect("read the finalization")
        .unverified[0]
        .finding
        .id
        .clone();
    let (job, token) = claim_verify(&mut database);
    submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &rejected,
            "rejected",
            &[],
            &[&cited],
            "the global middleware enforces ownership before this handler",
        ),
    );

    // D4: a rejected finding stays in the store with its counterevidence and is
    // shown in no section; only its count is reported.
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(report.rejected_count, 1);
    assert!(report.pending.is_empty(), "{:?}", report.pending);
    assert!(report.unverified.is_empty(), "{:?}", report.unverified);
    assert!(report.triage.is_empty(), "{:?}", report.triage);
    assert!(report.resolved.is_empty(), "{:?}", report.resolved);
    assert_eq!(
        stored_status(&database, &rejected),
        VerificationStatus::Rejected,
        "the refused hypothesis is retained, not deleted"
    );

    // `runtime_refuted` is the runtime form of a rejection. D6 keeps the engine from
    // writing it, so the report's read of it is measured through the column itself.
    let refuted = database
        .record_finding(&NewFinding {
            candidate: &review.candidate.id,
            deduplication_key: "refuted-at-runtime",
            state: "open",
            first_seen_commit: &review.head,
            evidence_fingerprint: "fingerprint-refuted-at-runtime",
            title: "refuted at runtime finding",
            detail: "evidence for refuted-at-runtime",
            symbols: &[symbol.as_str()],
        })
        .expect("record the finding");
    {
        let connection = rusqlite::Connection::open(database.path()).expect("open the store");
        connection
            .execute(
                "UPDATE findings SET verification_status = 'runtime_refuted' WHERE id = ?1",
                [&refuted.id],
            )
            .expect("set the runtime state the engine cannot write yet");
    }
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(
        report.rejected_count, 2,
        "a runtime refutation is counted with a rejection and shown nowhere"
    );
    assert!(report.pending.is_empty(), "{:?}", report.pending);
    assert!(report.unverified.is_empty(), "{:?}", report.unverified);
    assert!(report.triage.is_empty(), "{:?}", report.triage);
}

/// The verification state one finding row holds.
fn stored_status(database: &Database, finding: &str) -> VerificationStatus {
    let connection = rusqlite::Connection::open(database.path()).expect("open the store");
    let verification: String = connection
        .query_row(
            "SELECT verification_status FROM findings WHERE id = ?1",
            [finding],
            |row| row.get(0),
        )
        .expect("read the finding row");
    VerificationStatus::parse(&verification).expect("a schema value parses")
}

#[test]
fn a_recorded_finding_nobody_challenged_is_unverified() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let mut database = Database::open(review.repo()).expect("open store");
    // D7: a finding stored without a challenge was never verified, so it is shown
    // as unverified with the state the store recorded for it.
    let recorded = database
        .record_finding(&NewFinding {
            candidate: &review.candidate.id,
            deduplication_key: "legacy",
            state: "open",
            first_seen_commit: &review.head,
            evidence_fingerprint: "fingerprint-legacy",
            title: "legacy finding",
            detail: "evidence for legacy",
            symbols: &[symbol.as_str()],
        })
        .expect("record the finding");
    assert_eq!(recorded.verification_status, VerificationStatus::Proposed);

    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(keys_of(&report, "unverified"), ["legacy"]);
    assert_eq!(
        report.unverified[0].finding.verification_status,
        VerificationStatus::Proposed
    );
    assert!(report.pending.is_empty(), "{:?}", report.pending);
    assert!(report.triage.is_empty(), "{:?}", report.triage);
    assert_eq!(report.rejected_count, 0);
}

#[test]
fn a_verified_finding_a_reconciliation_resolves_stays_in_the_resolved_section() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let mut database = Database::open(review.repo()).expect("open store");
    reconcile(
        &mut database,
        &review,
        vec![create("settled", &symbol, &cited)],
    );
    let settled = database
        .finalization(&review.candidate.id)
        .expect("read the finalization")
        .unverified[0]
        .finding
        .id
        .clone();
    let (job, token) = claim_verify(&mut database);
    submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &settled,
            "confirmed",
            &[&cited],
            &[],
            "the ownership check covers every path the change reaches",
        ),
    );

    // A later reviewer resolves the finding the read showed it, at a commit that
    // moved the definition the finding was recorded against.
    write(review.repo(), "src/api.ts", REVIEW_HEAD_AGAIN);
    let head = commit(review.repo(), "second head");
    let closing = citation(&head);
    let (job, token) = claim_lens(
        &mut database,
        review.repo(),
        &review.candidate.id,
        &head,
        "review.correctness",
    );
    let related = database
        .related_findings(review.repo(), &job.id, &token)
        .expect("read the related history");
    let shown = related
        .findings
        .iter()
        .find(|finding| finding.deduplication_key == "settled")
        .expect("the verified finding is history this read shows")
        .evidence_fingerprint
        .clone();
    let reconciliation = reconcile_as(
        &mut database,
        review.repo(),
        &job,
        &token,
        vec![resolve("settled", &shown, &closing)],
    );
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (1, 0),
        "{:#?}",
        reconciliation.transitions
    );

    // The resolved section keeps exactly the logic it had: lifecycle closure is
    // reported as itself, and the verification state rides along unread.
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(keys_of(&report, "resolved"), ["settled"]);
    assert_eq!(report.resolved[0].finding.state, "resolved");
    assert_eq!(
        report.resolved[0].finding.verification_status,
        VerificationStatus::StaticVerified
    );
    assert_eq!(
        report.resolved[0]
            .transition
            .as_ref()
            .expect("the closure transition")
            .operation,
        "resolve"
    );
    assert!(report.pending.is_empty(), "{:?}", report.pending);
    assert!(report.unverified.is_empty(), "{:?}", report.unverified);
    assert!(report.triage.is_empty(), "{:?}", report.triage);
    assert_eq!(report.rejected_count, 0);
}

#[test]
fn each_finalization_section_is_ordered_by_deduplication_key() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let mut database = Database::open(review.repo()).expect("open store");
    let id_of = |database: &Database, key: &str| {
        database
            .finalization(&review.candidate.id)
            .expect("read the finalization")
            .unverified
            .iter()
            .find(|entry| entry.finding.deduplication_key == key)
            .unwrap_or_else(|| panic!("no unverified finding keyed `{key}`"))
            .finding
            .id
            .clone()
    };

    // Every decision is submitted in an order that is not the key order.
    reconcile(
        &mut database,
        &review,
        vec![
            create("zeta", &symbol, &cited),
            create("alpha", &symbol, &cited),
        ],
    );
    let (zeta, alpha) = (id_of(&database, "zeta"), id_of(&database, "alpha"));
    let (job, token) = claim_verify(&mut database);
    submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &zeta,
            "confirmed",
            &[&cited],
            &[],
            "the ownership check covers every path the change reaches",
        ),
    );
    submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &alpha,
            "inconclusive",
            &[],
            &[],
            "no runtime harness exists, so the guard cannot be observed",
        ),
    );

    let (job, token) = claim_lens(
        &mut database,
        review.repo(),
        &review.candidate.id,
        &review.head,
        "review.correctness",
    );
    reconcile_as(
        &mut database,
        review.repo(),
        &job,
        &token,
        vec![
            create("mike", &symbol, &cited),
            create("bravo", &symbol, &cited),
        ],
    );
    let (mike, bravo) = (id_of(&database, "mike"), id_of(&database, "bravo"));
    let (job, token) = claim_verify(&mut database);
    submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &mike,
            "confirmed",
            &[&cited],
            &[],
            "the ownership check covers every path the change reaches",
        ),
    );
    submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &bravo,
            "rejected",
            &[],
            &[&cited],
            "the global middleware enforces ownership before this handler",
        ),
    );

    let (job, token) = claim_lens(
        &mut database,
        review.repo(),
        &review.candidate.id,
        &review.head,
        "review.resilience",
    );
    reconcile_as(
        &mut database,
        review.repo(),
        &job,
        &token,
        vec![
            create("echo", &symbol, &cited),
            create("delta", &symbol, &cited),
        ],
    );

    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(keys_of(&report, "pending"), ["mike", "zeta"]);
    assert_eq!(keys_of(&report, "unverified"), ["delta", "echo"]);
    assert_eq!(keys_of(&report, "triage"), ["alpha"]);
    assert_eq!(report.rejected_count, 1);
}

/// Whether the report says every challenge is decided, and how many are not.
fn completeness(report: &CandidateFinalization) -> (bool, usize) {
    (
        report.verification_complete,
        report.outstanding_verifications,
    )
}

#[test]
fn a_hypothesis_nobody_decided_leaves_the_report_incomplete() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let mut database = Database::open(review.repo()).expect("open store");
    reconcile(
        &mut database,
        &review,
        vec![create("undecided", &symbol, &citation(&review.head))],
    );

    // S8: a hypothesis handed to a verifier and not yet decided is outstanding, so
    // the report is incomplete and says how many challenges remain.
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert!(
        !report.verification_complete,
        "a hypothesis nobody decided is not a clean report"
    );
    assert_eq!(report.outstanding_verifications, 1);
}

#[test]
fn a_decided_hypothesis_completes_the_report() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let mut database = Database::open(review.repo()).expect("open store");
    reconcile(
        &mut database,
        &review,
        vec![create("decided", &symbol, &cited)],
    );
    let finding = database
        .finalization(&review.candidate.id)
        .expect("read the finalization")
        .unverified[0]
        .finding
        .id
        .clone();
    let (job, token) = claim_verify(&mut database);
    submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &finding,
            "confirmed",
            &[&cited],
            &[],
            "the ownership check covers every path the change reaches",
        ),
    );

    // The decided hypothesis is no longer outstanding. The job that decided it is
    // still claimed with a live lease, so the job's own state is what the report
    // must not read as unfinished work.
    let jobs = database.jobs().expect("list the jobs");
    assert_eq!(
        jobs.iter()
            .filter(|job| job.kind.split(':').next() == Some("verify"))
            .map(|job| (job.kind.as_str(), job.state.as_str()))
            .collect::<Vec<_>>(),
        [("verify", "claimed")],
        "the deciding job keeps its claim until it is finished: {jobs:?}"
    );
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(completeness(&report), (true, 0));
    assert_eq!(
        report.pending[0].finding.verification_status,
        VerificationStatus::StaticVerified
    );
}

#[test]
fn a_verify_job_holding_nothing_undecided_leaves_the_report_complete() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let mut database = Database::open(review.repo()).expect("open store");
    reconcile(
        &mut database,
        &review,
        vec![
            create("first", &symbol, &cited),
            create("second", &symbol, &cited),
        ],
    );
    let ids: Vec<String> = database
        .finalization(&review.candidate.id)
        .expect("read the finalization")
        .unverified
        .iter()
        .map(|entry| entry.finding.id.clone())
        .collect();
    assert_eq!(ids.len(), 2, "both hypotheses share one verify job");
    let (job, token) = claim_verify(&mut database);
    for finding in &ids {
        submit_decision(
            &mut database,
            &review,
            &job,
            &token,
            &decision(
                finding,
                "confirmed",
                &[&cited],
                &[],
                "the ownership check covers every path the change reaches",
            ),
        );
    }
    // A verify job nobody was ever handed a hypothesis for is queued work with
    // nothing to decide, so it cannot make the report incomplete either.
    database
        .submit_job(&review.candidate.id, &review.head, "verify:2")
        .expect("submit a verify batch with no hypothesis");

    let jobs = database.jobs().expect("list the jobs");
    assert_eq!(
        jobs.iter()
            .filter(|job| job.kind.split(':').next() == Some("verify"))
            .map(|job| (job.kind.as_str(), job.state.as_str()))
            .collect::<Vec<_>>(),
        [("verify", "claimed"), ("verify:2", "queued")],
        "the decided batch keeps its claim and the empty one waits: {jobs:?}"
    );
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(completeness(&report), (true, 0));
}

#[test]
fn an_expired_verify_lease_with_no_result_still_reports_incomplete() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let mut database = Database::open(review.repo()).expect("open store");
    reconcile(
        &mut database,
        &review,
        vec![create("waiting", &symbol, &cited)],
    );

    // A verifier claims the job and never answers; the lease runs out.
    let (job, _token) = match database
        .claim_job(Duration::from_secs(1))
        .expect("claim the verify job")
    {
        Claim::Claimed { job, token } => (job, token),
        other => panic!("expected a claimed verify job, got {other:?}"),
    };
    assert_eq!(job.kind, "verify");
    std::thread::sleep(Duration::from_secs(2));

    // S8: a lease that expired without a result leaves the hypothesis outstanding,
    // never clean.
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert!(
        !report.verification_complete,
        "an expired lease is never a pass"
    );
    assert_eq!(report.outstanding_verifications, 1);

    // The next claimant decides it, and only then is the report complete.
    let (reclaimed, token) = claim_verify(&mut database);
    assert_eq!(reclaimed.id, job.id);
    assert_eq!(reclaimed.attempts, 2);
    let finding = database
        .finalization(&review.candidate.id)
        .expect("read the finalization")
        .unverified[0]
        .finding
        .id
        .clone();
    submit_decision(
        &mut database,
        &review,
        &reclaimed,
        &token,
        &decision(
            &finding,
            "confirmed",
            &[&cited],
            &[],
            "the ownership check covers every path the change reaches",
        ),
    );
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(completeness(&report), (true, 0));
}

#[test]
fn a_rejected_and_an_inconclusive_hypothesis_do_not_make_the_report_incomplete() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let mut database = Database::open(review.repo()).expect("open store");
    reconcile(
        &mut database,
        &review,
        vec![
            create("refuted", &symbol, &cited),
            create("undecided", &symbol, &cited),
        ],
    );
    let ids: Vec<String> = database
        .finalization(&review.candidate.id)
        .expect("read the finalization")
        .unverified
        .iter()
        .map(|entry| entry.finding.id.clone())
        .collect();
    let (job, token) = claim_verify(&mut database);
    submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &ids[0],
            "rejected",
            &[],
            &[&cited],
            "the global middleware enforces ownership before this handler",
        ),
    );
    submit_decision(
        &mut database,
        &review,
        &job,
        &token,
        &decision(
            &ids[1],
            "inconclusive",
            &[],
            &[],
            "no runtime harness exists, so the guard cannot be observed",
        ),
    );

    // A rejection and an inconclusive answer are decisions: they are not work a
    // verifier still owes, so neither leaves the report incomplete.
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(report.rejected_count, 1);
    assert_eq!(keys_of(&report, "triage"), ["undecided"]);
    assert_eq!(completeness(&report), (true, 0));
}

#[test]
fn a_candidate_with_no_findings_reports_complete() {
    let review = review();
    let database = Database::open(review.repo()).expect("open store");

    // Nothing was proposed, so no verifier owes anything: the report is complete and
    // counts nothing, and a queued verify job of its own would not change that.
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert!(report.pending.is_empty(), "{:?}", report.pending);
    assert!(report.unverified.is_empty(), "{:?}", report.unverified);
    assert_eq!(completeness(&report), (true, 0));
}

#[test]
fn a_live_verify_job_holding_a_closed_hypothesis_keeps_the_report_incomplete() {
    let review = review();
    let symbol = symbol_id("src/api.ts", "target");
    let cited = citation(&review.head);
    let mut database = Database::open(review.repo()).expect("open store");
    reconcile(
        &mut database,
        &review,
        vec![create("closed-while-unchallenged", &symbol, &cited)],
    );
    // A verifier claims the hand-over and answers nothing, so the job holds the
    // hypothesis under a live lease while its finding is closed by a reviewer.
    let (verify_job, _token) = claim_verify(&mut database);
    assert_eq!(verify_job.kind, "verify");
    // The closure has to be justified by code that moved, so the reviewer reads and
    // reconciles at the commit after the finding was recorded.
    write(review.repo(), "src/api.ts", REVIEW_HEAD_AGAIN);
    let head = commit(review.repo(), "second head");
    let closing = citation(&head);
    let (job, token) = claim_lens(
        &mut database,
        review.repo(),
        &review.candidate.id,
        &head,
        "review.correctness",
    );
    let related = database
        .related_findings(review.repo(), &job.id, &token)
        .expect("read the related history");
    let shown = related
        .findings
        .iter()
        .find(|finding| finding.deduplication_key == "closed-while-unchallenged")
        .expect("the pending finding is history this read shows")
        .evidence_fingerprint
        .clone();
    let reconciliation = reconcile_as(
        &mut database,
        review.repo(),
        &job,
        &token,
        vec![resolve("closed-while-unchallenged", &shown, &closing)],
    );
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (1, 0),
        "{:#?}",
        reconciliation.transitions
    );

    // The closure is reported as itself (D5), but the verifier still owes this
    // hypothesis a decision, so the report is not clean while the job is live. The
    // lifecycle state is what the finding's own section reads; it does not decide
    // whether the work is outstanding.
    let report = database
        .finalization(&review.candidate.id)
        .expect("read the finalization");
    assert_eq!(keys_of(&report, "resolved"), ["closed-while-unchallenged"]);
    assert_eq!(
        report.resolved[0].finding.verification_status,
        VerificationStatus::Pending
    );
    assert_eq!(completeness(&report), (false, 1));
}
