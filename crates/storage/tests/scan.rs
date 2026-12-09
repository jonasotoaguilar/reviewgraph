//! The scan ledger's own guarantees: the five tables of schema 19, the constraints the schema
//! itself enforces, and the two guarantees it **cannot** enforce, which the writer holds instead.
//!
//! The split matters more than either half. The schema refuses a delta without a baseline, a
//! `complete` state, and a `not_applicable` without a rationale, because each is a statement about
//! one row. It cannot refuse a unit judged at a commit other than its scan's, or a promotion of a
//! scan whose commit is not the candidate's head, because both compare two rows. A reader who
//! assumed the schema covered those would be reading a guarantee that is not there, so those two
//! are tested here through the writer that does hold them.

use std::fs;
use std::path::Path;
use std::process::Command;

use reviewgraph_storage::{Database, Error, NewScan, NewScanUnit, OpenCandidate, SCHEMA_VERSION};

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

fn write(repo: &Path, path: &str, contents: &str) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    fs::write(path, contents).expect("write fixture file");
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

fn repository() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/query.ts",
        "export function load(id: string) { return id; }\n",
    );
    let head = commit(repo, "base");
    (dir, head)
}

fn table_names(connection: &rusqlite::Connection) -> Vec<String> {
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .expect("read the schema");
    statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query the table names")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect the table names")
}

/// The store reaches the current version, and the five scan tables are part of it.
#[test]
fn the_store_reaches_the_scan_schema() {
    let (dir, _) = repository();
    let path = {
        let database = Database::open(dir.path()).expect("open the store");
        database.path().to_path_buf()
    };
    assert_eq!(SCHEMA_VERSION, 20);
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the schema version");
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    let names = table_names(&connection);
    for table in [
        "scans",
        "scan_tasks",
        "scan_units",
        "scan_evidence",
        "scan_promotions",
    ] {
        assert!(
            names.iter().any(|name| name == table),
            "`{table}` is part of schema {SCHEMA_VERSION}: {names:?}"
        );
    }
}

/// A store at 18 upgrades to 19, keeps every row, and gains the scan tables empty.
#[test]
fn an_upgrade_from_eighteen_keeps_every_row() {
    let (dir, _) = repository();
    let before = {
        let database = Database::open(dir.path()).expect("open the store");
        database.path().to_path_buf()
    };
    let connection = rusqlite::Connection::open(&before).expect("open the store directly");
    connection
        .execute(
            "INSERT INTO events (repository_id, kind, reference, recorded_at)
             VALUES (1, 'test', 'kept', '2026-01-01T00:00:00Z')",
            [],
        )
        .expect("insert a row at eighteen");
    // The store a schema-18 build left behind: the scan tables did not exist yet, so dropping
    // them here recreates that shape rather than faking a version over this build's tables.
    connection
        .execute_batch(
            "DROP INDEX scans_identity;
             DROP INDEX scan_units_identity;
             DROP TABLE scan_promotions;
             DROP TABLE scan_evidence;
             DROP TABLE scan_units;
             DROP TABLE scan_tasks;
             DROP TABLE scans;
             PRAGMA user_version = 18;",
        )
        .expect("claim eighteen without the scan tables");
    drop(connection);

    let database = Database::open(dir.path()).expect("the store upgrades");
    let path = database.path().to_path_buf();
    drop(database);
    let connection = rusqlite::Connection::open(&path).expect("open the upgraded store");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the schema version");
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    let kept: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'test' AND reference = 'kept'",
            [],
            |row| row.get(0),
        )
        .expect("count the kept row");
    assert_eq!(kept, 1, "the upgrade keeps every row");
    let scans: i64 = connection
        .query_row("SELECT COUNT(*) FROM scans", [], |row| row.get(0))
        .expect("count scans");
    assert_eq!(scans, 0, "an upgrade adds no scan");
}

/// A scan the fixture starts, with one planned unit and one task.
fn new_scan(commit: &str, tree: &str) -> NewScan {
    NewScan {
        reference: commit.to_owned(),
        commit: commit.to_owned(),
        tree: tree.to_owned(),
        lens: "security".to_owned(),
        lens_version: "lens".to_owned(),
        rules_version: "rules".to_owned(),
        catalog_version: 1,
        scope: None,
        mode: "full".to_owned(),
        baseline_scan_id: None,
        budget_tokens: 1000,
        budget_seconds: None,
        concurrency: 2,
        stop_reason: Some("no worker runs in this build".to_owned()),
        inventory_provenance: "repository_mapping".to_owned(),
        inventory_unknowns: 0,
        inventory_reason: "the pass read every in-scope source file".to_owned(),
        inventory_truncated: false,
        inventory_limit: None,
        tasks: vec![("src".to_owned(), "map".to_owned())],
        units: vec![NewScanUnit {
            path: "src/query.ts".to_owned(),
            name: Some("load".to_owned()),
            check: "security/sql_injection".to_owned(),
            evidence: "fingerprint".to_owned(),
            ..NewScanUnit::default()
        }],
    }
}

/// Schema rule: a delta scan cannot exist without a baseline, and a full scan cannot carry one.
#[test]
fn the_schema_refuses_a_delta_without_a_baseline() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let database = Database::open(dir.path()).expect("open the store");
    let path = database.path().to_path_buf();
    let repository_id = database.repository().common_dir().to_path_buf();
    let _ = repository_id;
    drop(database);
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let insert = |mode: &str, baseline: Option<&str>| {
        connection.execute(
            "INSERT INTO scans (id, repository_id, reference, commit_sha, tree_sha, lens,
                                lens_version, rules_version, catalog_version, scope, mode,
                                baseline_scan_id, budget_tokens, budget_seconds, concurrency,
                                state, stop_reason, inventory_provenance, inventory_unknowns,
                                created_at, updated_at)
             VALUES ('s', 1, 'HEAD', ?1, ?2, 'security', 'lens', 'rules', 1, NULL, ?3, ?4, 10,
                     NULL, 2, 'stopped', NULL, 'repository_mapping', 0,
                     datetime('now'), datetime('now'))",
            rusqlite::params![head, tree, mode, baseline],
        )
    };
    let refused = insert("delta", None).expect_err("a delta needs a baseline");
    assert!(
        refused.to_string().contains("CHECK"),
        "the schema states the rule: {refused}"
    );
    connection
        .execute("DELETE FROM scans", [])
        .expect("clear the attempted row");
    let refused = insert("full", Some("some-scan")).expect_err("a full scan carries no baseline");
    assert!(
        refused.to_string().contains("CHECK"),
        "the schema states the rule: {refused}"
    );
}

/// Schema rule: `complete` is not a state a row can be set to, because completion is derived.
#[test]
fn the_schema_has_no_complete_state() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let database = Database::open(dir.path()).expect("open the store");
    let path = database.path().to_path_buf();
    drop(database);
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let refused = connection
        .execute(
            "INSERT INTO scans (id, repository_id, reference, commit_sha, tree_sha, lens,
                                lens_version, rules_version, catalog_version, scope, mode,
                                baseline_scan_id, budget_tokens, budget_seconds, concurrency,
                                state, stop_reason, inventory_provenance, inventory_unknowns,
                                created_at, updated_at)
             VALUES ('s', 1, 'HEAD', ?1, ?2, 'security', 'lens', 'rules', 1, NULL, 'full', NULL,
                     10, NULL, 2, 'complete', NULL, 'repository_mapping', 0,
                     datetime('now'), datetime('now'))",
            rusqlite::params![head, tree],
        )
        .expect_err("there is no complete state");
    assert!(
        refused.to_string().contains("CHECK"),
        "the schema states the rule: {refused}"
    );
}

/// Schema rule: a `not_applicable` without a rationale is not stored, and neither is a blank one.
#[test]
fn the_schema_refuses_not_applicable_without_a_rationale() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let mut database = Database::open(dir.path()).expect("open the store");
    let (scan, _) = database
        .create_scan(&new_scan(&head, &tree))
        .expect("create the scan");
    let path = database.path().to_path_buf();
    drop(database);
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let judge = |reason: Option<&str>| {
        connection.execute(
            "UPDATE scan_units SET outcome = 'not_applicable', reason = ?1 WHERE scan_id = ?2",
            rusqlite::params![reason, scan.id],
        )
    };
    let refused = judge(None).expect_err("excluded scope needs a rationale");
    assert!(refused.to_string().contains("CHECK"), "{refused}");
    let refused = judge(Some("   ")).expect_err("a blank rationale is not one");
    assert!(refused.to_string().contains("CHECK"), "{refused}");
    let accepted = judge(Some("the file declares no query sink")).expect("a rationale is stored");
    assert_eq!(accepted, 1, "one unit was judged");
}

/// Writer guarantee one: a unit is judged at the scan's own commit.
///
/// The schema stores `judged_commit` on every unit row but cannot compare it with the scan's
/// `commit_sha` — that is another row. The writer takes no commit parameter at all: the value is
/// the scan's, so a worker cannot judge one tree and have it stored as another.
#[test]
fn the_writer_judges_a_unit_at_the_scan_commit() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    // A second commit: the tree the scan does not pin.
    write(dir.path(), "src/later.ts", "export const later = 1;\n");
    let later = commit(dir.path(), "a later commit");
    assert_ne!(later, head);

    let mut database = Database::open(dir.path()).expect("open the store");
    let created = new_scan(&head, &tree);
    let (scan, _) = database.create_scan(&created).expect("create the scan");
    database
        .record_scan_unit(
            &scan.id,
            &NewScanUnit {
                path: "src/query.ts".to_owned(),
                name: Some("load".to_owned()),
                check: "security/sql_injection".to_owned(),
                evidence: "fingerprint".to_owned(),
                outcome: Some("passed".to_owned()),
                ..NewScanUnit::default()
            },
        )
        .expect("record the judgement");
    let view = database
        .scan_view(&scan.id)
        .expect("read the view")
        .expect("the scan");
    let unit = view
        .units
        .iter()
        .find(|unit| unit.outcome.is_some())
        .expect("the judged unit");
    assert_eq!(
        unit.judged_commit, head,
        "the writer stamps the scan's commit, not the later one"
    );
}

/// Writer guarantee one, second half: a unit the plan did not select cannot be judged.
#[test]
fn the_writer_refuses_a_unit_the_plan_did_not_select() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let mut database = Database::open(dir.path()).expect("open the store");
    let (scan, _) = database
        .create_scan(&new_scan(&head, &tree))
        .expect("create the scan");
    let error = database
        .record_scan_unit(
            &scan.id,
            &NewScanUnit {
                path: "src/not-planned.ts".to_owned(),
                check: "security/sql_injection".to_owned(),
                evidence: "fingerprint".to_owned(),
                outcome: Some("passed".to_owned()),
                ..NewScanUnit::default()
            },
        )
        .expect_err("an unplanned unit is refused");
    assert!(
        matches!(error, Error::ScanUnitNotPlanned { .. }),
        "the refusal names the rule: {error}"
    );
    let view = database
        .scan_view(&scan.id)
        .expect("read the view")
        .expect("the scan");
    assert!(
        view.units.iter().all(|unit| unit.outcome.is_none()),
        "a refused judgement writes nothing"
    );
}

/// Writer guarantee two: a promotion is admitted only when the scan's commit is the head.
#[test]
fn the_writer_promotes_only_when_the_candidates_head_is_the_scan_commit() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let mut database = Database::open(dir.path()).expect("open the store");
    let (scan, _) = database
        .create_scan(&new_scan(&head, &tree))
        .expect("create the scan");
    database
        .record_scan_unit(
            &scan.id,
            &NewScanUnit {
                path: "src/query.ts".to_owned(),
                name: Some("load".to_owned()),
                check: "security/sql_injection".to_owned(),
                evidence: "fingerprint".to_owned(),
                outcome: Some("passed".to_owned()),
                ..NewScanUnit::default()
            },
        )
        .expect("record the judgement");

    // The candidate's head moves past the scan's commit: the promotion is refused and recorded.
    write(dir.path(), "src/later.ts", "export const later = 1;\n");
    let later = commit(dir.path(), "a later head");
    let candidate = database
        .open_candidate(
            dir.path(),
            &OpenCandidate {
                base: &head,
                branch: None,
                intent: None,
            },
        )
        .expect("open the candidate");
    let refused = database
        .promote_scan(&scan.id, &candidate.id)
        .expect("the decision is recorded");
    assert_eq!(refused.outcome, "refused");
    assert_eq!(refused.units, 0, "nothing is admitted");
    assert_eq!(refused.validated_commit, later, "the head is named");
    assert!(
        refused.reason.as_deref().expect("a reason").contains(&head),
        "the scan's commit is named too: {:?}",
        refused.reason
    );
    assert!(
        database
            .promoted_scan_units(&candidate.id)
            .expect("read the overlay")
            .is_empty(),
        "a refused promotion projects nothing"
    );

    // A scan of the commit the head now reads is admitted, and it is the only one admitted: the
    // refused attempt stays recorded beside it.
    let later_tree = git(dir.path(), &["rev-parse", &format!("{later}^{{tree}}")])
        .trim()
        .to_owned();
    let (second, _) = database
        .create_scan(&new_scan(&later, &later_tree))
        .expect("create the later scan");
    database
        .record_scan_unit(
            &second.id,
            &NewScanUnit {
                path: "src/query.ts".to_owned(),
                name: Some("load".to_owned()),
                check: "security/sql_injection".to_owned(),
                evidence: "fingerprint".to_owned(),
                outcome: Some("passed".to_owned()),
                ..NewScanUnit::default()
            },
        )
        .expect("record the judgement");
    let promoted = database
        .promote_scan(&second.id, &candidate.id)
        .expect("the decision is recorded");
    assert_eq!(promoted.outcome, "promoted");
    assert_eq!(promoted.units, 1);
    assert_eq!(promoted.validated_commit, later);
    let overlay = database
        .promoted_scan_units(&candidate.id)
        .expect("read the overlay");
    assert_eq!(overlay.len(), 1, "the judged unit is projected");
    assert_eq!(overlay[0].judged_commit, later);
}

/// A resume widens the budget and never narrows it, and the pin never moves.
#[test]
fn a_resume_widens_the_budget_and_never_narrows_it() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let mut database = Database::open(dir.path()).expect("open the store");
    let (scan, _) = database
        .create_scan(&new_scan(&head, &tree))
        .expect("create the scan");
    // A declared wall-clock budget is a bound like the token one: zero is not a limit a run can
    // honour, so it is refused where the scan is created.
    let mut unbounded = new_scan(&head, &tree);
    unbounded.budget_seconds = Some(0);
    let refused = database
        .create_scan(&unbounded)
        .expect_err("a zero-second budget is refused");
    assert!(matches!(refused, Error::ScanSeconds { .. }), "{refused}");
    let narrowed = database
        .widen_scan_budget(&scan.id, Some(10), None)
        .expect_err("a budget never narrows");
    assert!(
        matches!(narrowed, Error::ScanBudgetNotWidened { .. }),
        "{narrowed}"
    );
    let widened = database
        .widen_scan_budget(&scan.id, Some(5_000), None)
        .expect("a wider budget is recorded");
    assert_eq!(widened.budget_tokens, 5_000);
    assert_eq!(widened.commit, head, "the pin does not move");
    assert_eq!(widened.tree, tree, "the tree does not move");
}

/// Rule: a late task result records the task and never moves a cancelled scan.
///
/// Cancellation is a state a task may not leave: the only path out of it is a resume, which moves
/// a budget and nothing else. Without this, a worker that reports after the operator stopped the
/// scan would reopen it and completion could then be derived for a scan nobody is running.
#[test]
fn a_late_task_never_moves_a_cancelled_scan() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let mut database = Database::open(dir.path()).expect("open the store");
    let (scan, _) = database
        .create_scan(&new_scan(&head, &tree))
        .expect("create the scan");
    database
        .cancel_scan(&scan.id, "operator-stop")
        .expect("cancel the scan");
    let task = database
        .scan_view(&scan.id)
        .expect("read the view")
        .expect("the scan")
        .tasks
        .first()
        .expect("a task")
        .id
        .clone();

    let view = database
        .scan_task(&scan.id, &task, "finished", None, Some(500))
        .expect("a late result is recorded");
    assert_eq!(
        view.tasks[0].state, "finished",
        "the task's own state is kept"
    );
    assert_eq!(view.scan.state, "cancelled", "the scan stays cancelled");
    assert_eq!(view.scan.stop_reason.as_deref(), Some("operator-stop"));
}

/// Rule: a duplicate start whose explicit limits differ from the recorded scan is refused.
///
/// The scan identity does not include the budget, so a second request for the same tree finds the
/// recorded scan. Reusing it while reporting the new limits would describe a run nobody started,
/// so the difference is refused and the recorded scan is left exactly as it was.
#[test]
fn a_duplicate_start_with_different_limits_is_refused() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let mut database = Database::open(dir.path()).expect("open the store");
    let (scan, duplicate) = database
        .create_scan(&new_scan(&head, &tree))
        .expect("create the scan");
    assert!(!duplicate, "the fixture created a new scan");

    // The same request is the same scan.
    let (again, duplicate) = database
        .create_scan(&new_scan(&head, &tree))
        .expect("the identical request is reused");
    assert!(duplicate, "the identical request reuses it");
    assert_eq!(again.id, scan.id);

    let mut offered = new_scan(&head, &tree);
    offered.budget_tokens = 1_100;
    offered.budget_seconds = Some(8);
    offered.concurrency = 3;
    let refused = database
        .create_scan(&offered)
        .expect_err("different limits are a different request");
    match &refused {
        Error::ScanLimitsDiffer {
            scan: refused_id, ..
        } => {
            assert_eq!(refused_id, &scan.id, "the refusal names the recorded scan")
        }
        other => panic!("the refusal names the difference: {other}"),
    }
    let message = refused.to_string();
    for named in ["1100", "1000", "8", "3"] {
        assert!(
            message.contains(named),
            "the refusal names `{named}`: {message}"
        );
    }
    let stored = database.scan(&scan.id).expect("read").expect("the scan");
    assert_eq!(stored.budget_tokens, 1000, "the recorded scan is unchanged");
    assert_eq!(stored.budget_seconds, None);
    assert_eq!(stored.concurrency, 2);
}

/// Rule: a resume widens a budget and never narrows one — and no cap is unbounded.
///
/// A scan that declares no wall-clock cap is unbounded there, so writing one narrows the budget,
/// and a zero-second cap is not a bound at all. Both are refused and the column stays absent; the
/// token budget is the only limit such a scan can widen.
#[test]
fn a_resume_cannot_add_a_wall_clock_cap() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let mut database = Database::open(dir.path()).expect("open the store");
    let (scan, _) = database
        .create_scan(&new_scan(&head, &tree))
        .expect("create the scan");
    assert_eq!(scan.budget_seconds, None, "the fixture declares no cap");

    for offered in [0, 8] {
        let refused = database
            .widen_scan_budget(&scan.id, None, Some(offered))
            .expect_err("a cap on an unbounded budget is a narrowing");
        assert!(
            matches!(refused, Error::ScanSecondsUnbounded { .. }),
            "the refusal names the rule: {refused}"
        );
        assert!(
            refused.to_string().contains("token"),
            "the refusal says what can be widened: {refused}"
        );
    }
    let stored = database.scan(&scan.id).expect("read").expect("the scan");
    assert_eq!(stored.budget_seconds, None, "no cap was written");

    let widened = database
        .widen_scan_budget(&scan.id, Some(5_000), None)
        .expect("the token budget widens");
    assert_eq!(widened.budget_tokens, 5_000);
    assert_eq!(widened.budget_seconds, None);
}

/// The store reaches the scan-report schema, and the three uncertainty columns are part of it.
///
/// The inventory's uncertainty is carried, not recomputed: a report reads what the plan read,
/// including the bound it stopped at, so a later build with another bound cannot rewrite it.
#[test]
fn the_store_reaches_the_scan_report_schema() {
    let (dir, _) = repository();
    let path = {
        let database = Database::open(dir.path()).expect("open the store");
        database.path().to_path_buf()
    };
    assert_eq!(SCHEMA_VERSION, 20);
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the schema version");
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    let mut statement = connection
        .prepare("SELECT name FROM pragma_table_info('scans') ORDER BY name")
        .expect("read the columns");
    let columns: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query the columns")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect the columns");
    for column in ["inventory_reason", "inventory_truncated", "inventory_limit"] {
        assert!(
            columns.iter().any(|name| name == column),
            "`{column}` is part of schema {SCHEMA_VERSION}: {columns:?}"
        );
    }
}

/// A store at 19 upgrades in place, keeps every scan, and defaults the new columns.
#[test]
fn an_upgrade_from_nineteen_keeps_every_scan() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let (id, path) = {
        let mut database = Database::open(dir.path()).expect("open the store");
        let (scan, _) = database
            .create_scan(&new_scan(&head, &tree))
            .expect("create the scan");
        (scan.id, database.path().to_path_buf())
    };
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    // The store a schema-19 build left behind: the three columns did not exist yet.
    connection
        .execute_batch(
            "ALTER TABLE scans DROP COLUMN inventory_reason;
             ALTER TABLE scans DROP COLUMN inventory_truncated;
             ALTER TABLE scans DROP COLUMN inventory_limit;
             PRAGMA user_version = 19;",
        )
        .expect("claim nineteen without the uncertainty columns");
    drop(connection);

    let database = Database::open(dir.path()).expect("the store upgrades");
    let scan = database
        .scan(&id)
        .expect("read the scan")
        .expect("the scan is kept");
    assert_eq!(scan.budget_tokens, 1_000, "the scan keeps its limits");
    assert!(
        !scan.inventory_truncated,
        "the column defaults to false rather than claiming a whole-tree read"
    );
    assert_eq!(scan.inventory_limit, None);
    assert_eq!(
        scan.inventory_reason, "",
        "a store that never recorded the reason reads empty, not invented"
    );
}

/// Rule: the plan's uncertainty is stored with the scan, not recomputed on read.
#[test]
fn the_writer_carries_the_inventory_uncertainty_the_plan_read() {
    let (dir, head) = repository();
    let tree = git(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")])
        .trim()
        .to_owned();
    let mut database = Database::open(dir.path()).expect("open the store");
    let mut planned = new_scan(&head, &tree);
    planned.inventory_provenance = "partial_scan".to_owned();
    planned.inventory_reason =
        "the pass left 3 committed source files unread at its 2000-file bound".to_owned();
    planned.inventory_truncated = true;
    planned.inventory_limit = Some(2_000);
    planned.inventory_unknowns = 3;
    let (scan, _) = database.create_scan(&planned).expect("create the scan");

    let stored = database
        .scan(&scan.id)
        .expect("read the scan")
        .expect("the scan");
    assert_eq!(stored.inventory_provenance, "partial_scan");
    assert!(stored.inventory_truncated);
    assert_eq!(stored.inventory_limit, Some(2_000));
    assert_eq!(stored.inventory_unknowns, 3);
    assert!(
        stored.inventory_reason.contains("2000-file bound"),
        "the reason names the bound it read under: {}",
        stored.inventory_reason
    );
}
