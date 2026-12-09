//! FR-27 step 1 and step 2: an analysis is recorded before related history
//! unlocks, and the selected findings are the ones the persisted graph says
//! intersect the reviewed commit.
//!
//! Every fixture is a real Git repository in a temporary directory whose two
//! revisions are persisted with `store_graph`, so the selection is computed from
//! the stored graph and never from a stub.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use reviewgraph_core::contract::Document;
use reviewgraph_core::reconcile::{ANALYSIS_MISSING_REASON, RELATED_TOOL, symbol_id};
use reviewgraph_core::{StructuralGraph, read_committed_sources};
use reviewgraph_storage::{
    Candidate, Claim, Database, Error, FINDING_STATES, Finding, Job, NewFinding, OpenCandidate,
    RECONCILIATION_APPLIED, RECONCILIATION_SKIPPED, SCHEMA_VERSION, database_path,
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

/// The base revision: `target` is modified at the head, `other` is untouched
/// beside it in the same file, so only a symbol-granular diff separates them.
const API_BASE: &str = "import { helper } from './dependency';\nexport function target() { return helper(); }\nexport function other() { return 2; }\n";
/// The reviewed head: only `target`'s own definition text changes.
const API_HEAD: &str = "import { helper } from './dependency';\nexport function target() { return helper() + 1; }\nexport function other() { return 2; }\n";
/// A dependency chain: the change calls `helper`, `helper` calls `deep`, and
/// `deep` calls `deeper`, so the chain is one, two and three edges long.
const DEPENDENCY: &str = "export function helper() { return deep(); }\nexport function deep() { return deeper(); }\nexport function deeper() { return 8; }\n";
/// A caller of `target`, so the commit's impact reaches `first` too.
const CALLER: &str = "import { target } from './api';\nexport function first() { target(); }\n";
/// A definition no changed symbol reaches.
const LOOSE: &str = "export function loose() { return 3; }\n";

/// A validated `rg_analysis` payload, with one judged check.
fn payload(status: &'static str) -> Document<'static> {
    Document::Object(vec![
        (
            "checks",
            Document::Array(vec![Document::Object(vec![
                ("id", Document::Text("security/authorization")),
                ("status", Document::Text(status)),
            ])]),
        ),
        ("findings", Document::Array(Vec::new())),
    ])
}

/// A repository with a candidate, a persisted base and head graph and a claimed job.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: Candidate,
    head: String,
    job: Job,
    token: String,
}

fn fixture(kind: &str, lease_seconds: u64) -> Fixture {
    build_fixture(kind, lease_seconds, true)
}

/// A fixture whose revisions were never indexed into the store.
///
/// The store indexes a revision only when asked, and nothing in production asks
/// yet, so related history must answer from Git instead of a persisted graph.
fn unindexed_reviewer_fixture() -> Fixture {
    build_fixture("review.security", 300, false)
}

fn build_fixture(kind: &str, lease_seconds: u64, store_graphs: bool) -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
    write(repo, "src/dependency.ts", DEPENDENCY);
    write(repo, "src/caller.ts", CALLER);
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
    if store_graphs {
        for revision in [&base, &head] {
            let sources =
                read_committed_sources(repo, revision, &["ts"]).expect("read committed sources");
            let graph = StructuralGraph::from_sources(&sources).expect("index the revision");
            database
                .store_graph(repo, &graph)
                .expect("store the revision graph");
        }
    }

    let submitted = database
        .submit_job(&candidate.id, &head, kind)
        .expect("submit the job");
    let (job, token) = match database
        .claim_job(Duration::from_secs(lease_seconds))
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

fn reviewer_fixture() -> Fixture {
    fixture("review.security", 300)
}

/// Create one finding through the store's own entry point.
fn finding(
    database: &mut Database,
    fixture: &Fixture,
    key: &str,
    state: &str,
    symbols: &[String],
) -> Finding {
    let fingerprint = format!("fingerprint-{key}");
    let title = format!("{key} finding");
    let detail = format!("evidence for {key}");
    let scopes: Vec<&str> = symbols.iter().map(String::as_str).collect();
    database
        .record_finding(&NewFinding {
            candidate: &fixture.candidate.id,
            deduplication_key: key,
            state,
            first_seen_commit: &fixture.head,
            evidence_fingerprint: &fingerprint,
            title: &title,
            detail: &detail,
            symbols: &scopes,
        })
        .expect("record the finding")
}

fn count(path: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

/// The stored protocol violations, as the store wrote them.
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

/// The bytes of the store file and the sidecars SQLite keeps beside it.
///
/// A refused call must leave every one of them exactly as it found it.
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

/// Every row of every table this slice touches, as text, in insertion order.
///
/// Two equal dumps mean a call wrote nothing: comparing rows covers exactly what
/// the store persists, where raw file bytes also carry SQLite's own bookkeeping.
fn dump(path: &Path) -> Vec<String> {
    let tables = [
        "analyses",
        "findings",
        "finding_symbols",
        "protocol_violations",
        "jobs",
        "job_results",
        "graph_revisions",
        "definitions",
        "resolved_calls",
        "unresolved_call_sites",
        "candidates",
        "refs",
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

#[test]
fn related_before_analysis_is_refused_and_records_exactly_one_violation() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");

    match database.related_findings(fixture.dir.path(), &fixture.job.id, &fixture.token) {
        Err(Error::AnalysisNotRecorded { id }) => assert_eq!(id, fixture.job.id),
        other => panic!("expected a refused related query, got {other:?}"),
    }
    assert_eq!(
        count(database.path(), "analyses"),
        0,
        "the refusal records no analysis"
    );
    assert_eq!(
        violation_rows(database.path()),
        vec![(
            fixture.job.id.clone(),
            RELATED_TOOL.to_owned(),
            ANALYSIS_MISSING_REASON.to_owned()
        )],
        "the refused query is one violation, with the tool and the reason"
    );
    assert!(
        database.jobs().expect("list jobs")[0].state == "claimed",
        "a refused related query does not fail the job"
    );
}

#[test]
fn related_after_analysis_returns_only_the_intersecting_finding() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("record the analysis");

    let changed = finding(
        &mut database,
        &fixture,
        "changed-target",
        "open",
        &[symbol_id("src/api.ts", "target")],
    );
    let impacted = finding(
        &mut database,
        &fixture,
        "impacted-caller",
        "resolved",
        &[symbol_id("src/caller.ts", "first")],
    );
    let unrelated = finding(
        &mut database,
        &fixture,
        "unrelated-loose",
        "open",
        &[symbol_id("src/loose.ts", "loose")],
    );

    let related = database
        .related_findings(fixture.dir.path(), &fixture.job.id, &fixture.token)
        .expect("read the related findings");
    assert_eq!(related.reconciliation, RECONCILIATION_APPLIED);
    let mut ids: Vec<&str> = related
        .findings
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    ids.sort_unstable();
    let mut expected = vec![changed.id.as_str(), impacted.id.as_str()];
    expected.sort_unstable();
    assert_eq!(ids, expected, "{:?}", related.findings);
    assert!(
        !related
            .findings
            .iter()
            .any(|entry| entry.id == unrelated.id),
        "a symbol outside the changed and impacted set is never related"
    );
    assert_eq!(
        related
            .findings
            .iter()
            .find(|entry| entry.id == impacted.id)
            .expect("the resolved finding is history and is still returned")
            .state,
        "resolved"
    );
    assert_eq!(
        related.findings[0].symbols.len() + related.findings[1].symbols.len(),
        2,
        "the returned findings carry the scope they were recorded with"
    );
}

#[test]
fn the_complete_candidate_history_is_not_returned_when_one_finding_intersects() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("record the analysis");
    let related_entry = finding(
        &mut database,
        &fixture,
        "the-one",
        "open",
        &[symbol_id("src/api.ts", "target")],
    );
    for key in ["second", "third", "fourth"] {
        finding(
            &mut database,
            &fixture,
            key,
            "open",
            &[symbol_id("src/loose.ts", "loose")],
        );
    }
    assert_eq!(count(database.path(), "findings"), 4);

    let related = database
        .related_findings(fixture.dir.path(), &fixture.job.id, &fixture.token)
        .expect("read the related findings");
    assert_eq!(related.findings.len(), 1, "{:?}", related.findings);
    assert_eq!(related.findings[0], related_entry);
}

#[test]
fn a_finding_of_another_repository_is_never_returned() {
    let fixture = reviewer_fixture();
    let other = reviewer_fixture();
    {
        let mut foreign = Database::open(other.dir.path()).expect("open the other store");
        foreign
            .record_analysis(&other.job.id, &other.token, &payload("passed"))
            .expect("record the other analysis");
        finding(
            &mut foreign,
            &other,
            "foreign-target",
            "open",
            &[symbol_id("src/api.ts", "target")],
        );
    }

    let mut database = Database::open(fixture.dir.path()).expect("open store");
    database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("record the analysis");
    let own = finding(
        &mut database,
        &fixture,
        "own-target",
        "open",
        &[symbol_id("src/api.ts", "target")],
    );

    let related = database
        .related_findings(fixture.dir.path(), &fixture.job.id, &fixture.token)
        .expect("read the related findings");
    assert_eq!(
        related
            .findings
            .iter()
            .map(|entry| entry.deduplication_key.as_str())
            .collect::<Vec<_>>(),
        ["own-target"]
    );
    assert_eq!(related.findings[0].id, own.id);
}

#[test]
fn an_empty_intersection_returns_skipped_and_fails_nothing() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("record the analysis");
    finding(
        &mut database,
        &fixture,
        "unrelated",
        "open",
        &[symbol_id("src/loose.ts", "loose")],
    );
    let before = database.jobs().expect("list jobs");

    let related = database
        .related_findings(fixture.dir.path(), &fixture.job.id, &fixture.token)
        .expect("an empty selection is not an error");
    assert_eq!(related.reconciliation, RECONCILIATION_SKIPPED);
    assert!(related.findings.is_empty());
    assert_eq!(database.jobs().expect("list jobs"), before);
    assert_eq!(
        count(database.path(), "job_results"),
        0,
        "an empty selection never fails the job"
    );
    assert_eq!(count(database.path(), "protocol_violations"), 0);
}

#[test]
fn an_identical_analysis_repeat_writes_nothing_and_a_different_one_is_refused() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let first = database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("record the analysis");
    assert!(!first.duplicate);
    assert_eq!(first.commit, fixture.head);
    assert_eq!(first.attempt, 1);
    assert_eq!(first.generation, fixture.job.generation);
    let before = dump(database.path());
    let bytes_before = store_bytes(database.path());

    let repeat = database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("an identical repeat is a replay");
    assert!(repeat.duplicate);
    assert_eq!(repeat.recorded_at, first.recorded_at);
    assert_eq!(dump(database.path()), before, "a replay writes nothing");
    assert_eq!(
        store_bytes(database.path()),
        bytes_before,
        "a replay leaves the store byte-identical"
    );

    match database.record_analysis(&fixture.job.id, &fixture.token, &payload("failed")) {
        Err(Error::AnalysisReplayMismatch { id }) => assert_eq!(id, fixture.job.id),
        other => panic!("expected a replay refusal, got {other:?}"),
    }
    assert_eq!(
        dump(database.path()),
        before,
        "a different payload is refused and leaves the store as it was"
    );
    assert_eq!(
        store_bytes(database.path()),
        bytes_before,
        "a refused payload leaves the store byte-identical"
    );
    assert_eq!(count(database.path(), "analyses"), 1);
}

#[test]
fn analysis_is_refused_before_any_write_without_a_live_lease_or_reviewer_role() {
    // A token nobody minted cannot speak for the job.
    let reviewer = reviewer_fixture();
    let mut database = Database::open(reviewer.dir.path()).expect("open store");
    match database.record_analysis(&reviewer.job.id, "not-the-token", &payload("passed")) {
        Err(Error::JobLeaseExpired { id }) => assert_eq!(id, reviewer.job.id),
        other => panic!("expected a lease refusal, got {other:?}"),
    }
    assert_eq!(count(database.path(), "analyses"), 0);
    assert_eq!(count(database.path(), "protocol_violations"), 0);

    // A lease that already ended cannot record an analysis either.
    let expired = fixture("review.security", 0);
    let mut database = Database::open(expired.dir.path()).expect("open store");
    match database.record_analysis(&expired.job.id, &expired.token, &payload("passed")) {
        Err(Error::JobLeaseExpired { id }) => assert_eq!(id, expired.job.id),
        other => panic!("expected a lease refusal, got {other:?}"),
    }
    assert_eq!(count(database.path(), "analyses"), 0);

    // Router work is not reviewer-class, so it neither records nor reads history.
    let router = fixture("route", 300);
    let mut database = Database::open(router.dir.path()).expect("open store");
    match database.record_analysis(&router.job.id, &router.token, &payload("passed")) {
        Err(Error::JobNotReviewer { id, kind }) => {
            assert_eq!(id, router.job.id);
            assert_eq!(kind, "route");
        }
        other => panic!("expected a role refusal, got {other:?}"),
    }
    match database.related_findings(router.dir.path(), &router.job.id, &router.token) {
        Err(Error::JobNotReviewer { .. }) => {}
        other => panic!("expected a role refusal, got {other:?}"),
    }
    assert_eq!(count(database.path(), "analyses"), 0);
    assert_eq!(
        count(database.path(), "protocol_violations"),
        0,
        "only a missing analysis is a violation"
    );
}

#[test]
fn a_finding_state_outside_the_lifecycle_is_refused() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    assert_eq!(
        FINDING_STATES,
        ["open", "resolved", "obsolete", "needs_revalidation"]
    );
    let scopes = [symbol_id("src/api.ts", "target")];
    let references: Vec<&str> = scopes.iter().map(String::as_str).collect();
    match database.record_finding(&NewFinding {
        candidate: &fixture.candidate.id,
        deduplication_key: "invalid",
        state: "closed",
        first_seen_commit: &fixture.head,
        evidence_fingerprint: "fingerprint",
        title: "title",
        detail: "detail",
        symbols: &references,
    }) {
        Err(Error::InvalidFindingState { state }) => assert_eq!(state, "closed"),
        other => panic!("expected a state refusal, got {other:?}"),
    }
    assert_eq!(count(database.path(), "findings"), 0);
}

#[test]
fn a_schema_ten_store_keeps_every_row_when_it_is_migrated() {
    let fixture = reviewer_fixture();
    let repo = fixture.dir.path();
    finding(
        &mut Database::open(repo).expect("open store"),
        &fixture,
        "before-migration",
        "open",
        &[symbol_id("src/api.ts", "target")],
    );
    let path = database_path(repo).expect("resolve the database path");
    let previous = {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        connection
            .execute_batch(
                "DROP TABLE verification_runs;
                 DROP TABLE verification_targets;
                 DROP TABLE analysis_modules;
                 DROP TABLE finding_symbols;
                 DROP TABLE findings;
                 DROP TABLE analyses;
                 DROP TABLE protocol_violations;
                 DROP TABLE related_shown;
                 DROP TABLE finding_evidence;
                 DROP TABLE finding_transitions;
                 DROP TABLE reconciliations;
                 DROP TABLE routing_observations;
                 DROP TABLE routing_refusals;
                 DROP TABLE coverage_dependencies;
                 DROP TABLE coverage_evidence;
                 DROP TABLE coverage_units;
                 DROP TABLE coverage_history_dependencies;
                 DROP TABLE coverage_history_evidence;
                 DROP TABLE coverage_history;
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
                 PRAGMA user_version = 10;",
            )
            .expect("rewind the schema to version ten");
        legacy_rows(&connection)
    };

    let database = Database::open(repo).expect("open the migrated store");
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
        "every row of the schema-ten store survives the migration"
    );
    for table in [
        "analyses",
        "findings",
        "finding_symbols",
        "protocol_violations",
    ] {
        let count: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count the migrated table");
        assert_eq!(count, 0, "`{table}` is created empty");
    }
}

/// How many rows every table of the schema-ten store holds.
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

/// End the job's lease without waiting for the clock, so the queue hands it out again.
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
fn a_replacement_claimant_must_record_its_own_analysis() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let first = database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("record the first claimant's analysis");
    assert_eq!(first.attempt, 1);

    expire_lease(database.path(), &fixture.job.id);
    let (replacement_job, replacement_token) = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job again")
    {
        Claim::Claimed { job, token } => (job, token),
        other => panic!("expected a replacement claim, got {other:?}"),
    };
    assert_eq!(replacement_job.id, fixture.job.id);
    assert_eq!(replacement_job.attempts, 2);
    assert_ne!(replacement_token, fixture.token);

    // The previous claimant's unlock is not the replacement's: the new attempt
    // must record its own analysis before history opens for it.
    match database.related_findings(fixture.dir.path(), &fixture.job.id, &replacement_token) {
        Err(Error::AnalysisNotRecorded { id }) => assert_eq!(id, fixture.job.id),
        other => panic!("expected the replacement's history to stay locked, got {other:?}"),
    }
    assert_eq!(violation_rows(database.path()).len(), 1);

    // The previous claim's token cannot speak for the job any more either, and
    // that refusal writes nothing.
    match database.related_findings(fixture.dir.path(), &fixture.job.id, &fixture.token) {
        Err(Error::JobLeaseExpired { id }) => assert_eq!(id, fixture.job.id),
        other => panic!("expected the previous token to be refused, got {other:?}"),
    }
    assert_eq!(violation_rows(database.path()).len(), 1);

    // Earlier attempts stay as history: a different payload from the new attempt
    // is not a replay of it, and the identical repeat within it still is.
    let replacement = database
        .record_analysis(&replacement_job.id, &replacement_token, &payload("failed"))
        .expect("record the replacement's own analysis");
    assert_eq!(replacement.attempt, 2);
    assert!(!replacement.duplicate);
    let repeat = database
        .record_analysis(&replacement_job.id, &replacement_token, &payload("failed"))
        .expect("an identical repeat within one attempt is a replay");
    assert!(repeat.duplicate);
    assert_eq!(count(database.path(), "analyses"), 2);
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    let attempts: Vec<i64> = connection
        .prepare("SELECT attempt FROM analyses WHERE job_id = ?1 ORDER BY attempt")
        .expect("prepare the analysis query")
        .query_map([&fixture.job.id], |row| row.get(0))
        .expect("query the analyses")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the analyses");
    assert_eq!(attempts, [1, 2], "every attempt keeps its own analysis");

    let related = database
        .related_findings(fixture.dir.path(), &fixture.job.id, &replacement_token)
        .expect("history unlocks for the attempt that recorded its analysis");
    assert_eq!(related.reconciliation, RECONCILIATION_SKIPPED);
}

#[test]
fn an_untouched_neighbour_of_a_changed_symbol_is_never_related() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("record the analysis");
    // `other` shares its file with the changed `target` but is not itself changed.
    finding(
        &mut database,
        &fixture,
        "untouched-neighbour",
        "open",
        &[symbol_id("src/api.ts", "other")],
    );

    let related = database
        .related_findings(fixture.dir.path(), &fixture.job.id, &fixture.token)
        .expect("read the related findings");
    assert_eq!(related.reconciliation, RECONCILIATION_SKIPPED);
    assert!(
        related.findings.is_empty(),
        "a symbol that merely shares a changed file is not related: {:?}",
        related.findings
    );
}

#[test]
fn dependencies_and_callers_of_a_changed_symbol_are_related() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("record the analysis");
    let direct = finding(
        &mut database,
        &fixture,
        "dependency",
        "open",
        &[symbol_id("src/dependency.ts", "helper")],
    );
    let indirect = finding(
        &mut database,
        &fixture,
        "indirect-dependency",
        "open",
        &[symbol_id("src/dependency.ts", "deep")],
    );
    let too_far = finding(
        &mut database,
        &fixture,
        "third-dependency",
        "open",
        &[symbol_id("src/dependency.ts", "deeper")],
    );
    let caller = finding(
        &mut database,
        &fixture,
        "impacted-caller",
        "open",
        &[symbol_id("src/caller.ts", "first")],
    );

    let related = database
        .related_findings(fixture.dir.path(), &fixture.job.id, &fixture.token)
        .expect("read the related findings");
    let mut returned: Vec<&str> = related
        .findings
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    returned.sort_unstable();
    let mut expected = vec![direct.id.as_str(), indirect.id.as_str(), caller.id.as_str()];
    expected.sort_unstable();
    assert_eq!(returned, expected, "{:?}", related.findings);
    assert!(
        !related.findings.iter().any(|entry| entry.id == too_far.id),
        "the dependency bound stops the chain"
    );
}

#[test]
fn related_history_needs_no_persisted_graph() {
    let fixture = unindexed_reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("record the analysis");
    let changed = finding(
        &mut database,
        &fixture,
        "changed-target",
        "open",
        &[symbol_id("src/api.ts", "target")],
    );

    let related = database
        .related_findings(fixture.dir.path(), &fixture.job.id, &fixture.token)
        .expect("a repository with no persisted graph still answers");
    assert_eq!(related.reconciliation, RECONCILIATION_APPLIED);
    assert_eq!(related.findings, vec![changed]);
}

#[test]
fn a_commit_git_cannot_read_is_an_error_and_not_a_skip() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    database
        .record_analysis(&fixture.job.id, &fixture.token, &payload("passed"))
        .expect("record the analysis");
    // A job can name a commit Git no longer has. History must say so instead of
    // looking like an empty selection.
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    connection
        .execute(
            "UPDATE jobs SET commit_sha = ?1 WHERE id = ?2",
            rusqlite::params!["0000000000000000000000000000000000000001", fixture.job.id],
        )
        .expect("point the job at a commit Git does not have");
    drop(connection);

    match database.related_findings(fixture.dir.path(), &fixture.job.id, &fixture.token) {
        Err(error) => assert!(
            error.to_string().contains("does not resolve to a commit"),
            "a missing commit is a committed-tree failure, got: {error}"
        ),
        Ok(related) => panic!("expected an error, got {related:?}"),
    }
}

/// Store one analysis row directly, as a build that allowed a symbolic commit did.
fn record_analysis_directly(path: &Path, job: &Job, commit: &str) {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    let repository_id: i64 = connection
        .query_row("SELECT id FROM repositories", [], |row| row.get(0))
        .expect("read the repository row");
    connection
        .execute(
            "INSERT INTO analyses
                (job_id, attempt, repository_id, candidate_id, commit_sha, generation,
                 payload, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, datetime('now'))",
            rusqlite::params![
                job.id,
                job.attempts,
                repository_id,
                job.candidate_id,
                commit,
                job.generation,
                "{}"
            ],
        )
        .expect("store the analysis an older build recorded");
}

/// Submit and claim one job whose stored commit is exactly `commit`.
///
/// A job whose commit is symbolic, or an id Git does not have, is a row an **older build** stored:
/// this build refuses such a submission, so no command can produce one. The row is therefore
/// written at a real commit of the candidate's branch and moved afterwards, the way
/// [`record_analysis_directly`] stores an analysis an older build recorded.
fn claimed_job_with_commit(
    database: &mut Database,
    fixture: &Fixture,
    commit: &str,
) -> (Job, String) {
    let submitted = database
        .submit_job(
            &fixture.candidate.id,
            &fixture.candidate.base_revision,
            "review.security",
        )
        .expect("store a job for a commit of the candidate's branch");
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    connection
        .execute(
            "UPDATE jobs SET commit_sha = ?1 WHERE id = ?2",
            rusqlite::params![commit, submitted.job.id],
        )
        .expect("point the job at the commit an older build stored");
    drop(connection);
    match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the stored job")
    {
        Claim::Claimed { job, token } => (job, token),
        other => panic!("expected a claimed job, got {other:?}"),
    }
}

#[test]
fn analysis_of_a_symbolic_commit_is_refused_and_writes_nothing() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let (job, token) = claimed_job_with_commit(&mut database, &fixture, "HEAD");
    assert_eq!(job.commit, "HEAD");

    match database.record_analysis(&job.id, &token, &payload("passed")) {
        Err(error) => assert!(
            error.to_string().contains("pinned"),
            "a symbolic stored commit is a pinned-id refusal, got: {error}"
        ),
        Ok(analysis) => panic!("recorded an analysis for a symbolic commit: {analysis:?}"),
    }
    assert_eq!(count(database.path(), "analyses"), 0);
}

#[test]
fn related_of_a_symbolic_commit_is_refused_before_the_unlock_is_checked() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let (job, token) = claimed_job_with_commit(&mut database, &fixture, "HEAD");

    // Without an analysis this is still the pinned-id refusal, not a protocol
    // violation: the job cannot be judged at all, so no reviewer breached order.
    match database.related_findings(fixture.dir.path(), &job.id, &token) {
        Err(error) => assert!(
            error.to_string().contains("pinned"),
            "a symbolic stored commit is a pinned-id refusal, got: {error}"
        ),
        Ok(related) => panic!("related a symbolic commit: {related:?}"),
    }
    assert_eq!(count(database.path(), "protocol_violations"), 0);

    // A row an older build recorded does not unlock it either, and the stored
    // rows are not rewritten.
    record_analysis_directly(database.path(), &job, "HEAD");
    let jobs_before = dump(database.path());
    match database.related_findings(fixture.dir.path(), &job.id, &token) {
        Err(error) => assert!(
            error.to_string().contains("pinned"),
            "the recorded analysis does not make a symbolic commit queryable, got: {error}"
        ),
        Ok(related) => panic!("related a symbolic commit: {related:?}"),
    }
    assert_eq!(dump(database.path()), jobs_before);
}

#[test]
fn a_sixty_four_hex_commit_passes_the_pinned_id_gate() {
    let fixture = reviewer_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let future = "a".repeat(64);
    let (job, token) = claimed_job_with_commit(&mut database, &fixture, &future);

    // A pinned id is accepted as an analysis; reading it is the related query's
    // problem, and its failure is a committed read, not a pinned-id refusal.
    let analysis = database
        .record_analysis(&job.id, &token, &payload("passed"))
        .expect("a 64-hex commit id is pinned");
    assert_eq!(analysis.commit, future);
    match database.related_findings(fixture.dir.path(), &job.id, &token) {
        Err(error) => assert!(
            !error.to_string().contains("pinned"),
            "a 64-hex commit id passes the format gate, got: {error}"
        ),
        Ok(related) => panic!("expected the commit read to fail, got {related:?}"),
    }
}
