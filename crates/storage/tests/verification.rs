//! FR-23 S2, S4 and D3, D7: a finding's verification state is separate from its
//! reconciliation lifecycle, a verify job's hand-over is durable, and every
//! decision attempt is kept whether it was applied or not.
//!
//! Every fixture is a real Git repository in a temporary directory, and every
//! assertion reads either the rows the store wrote or the row it reads back.

use std::fs;
use std::path::Path;
use std::process::Command;

use reviewgraph_core::reconcile::symbol_id;
use reviewgraph_storage::{
    Candidate, Database, Finding, NewFinding, OpenCandidate, SCHEMA_VERSION, VerificationStatus,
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
fn a_fresh_store_reaches_schema_fifteen_and_stores_the_three_additions() {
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
    assert_eq!(version, 15);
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
                 ALTER TABLE findings DROP COLUMN verification_status;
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

    // D7: a finding nobody challenged is `proposed`, never `static_verified`.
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
    assert_eq!(report.pending.len(), 1);
    assert_eq!(
        report.pending[0].finding.verification_status,
        VerificationStatus::Proposed,
        "the read type carries the status the migration gave the legacy row"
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
