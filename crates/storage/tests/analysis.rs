//! The native analysis module registry: schema seventeen, the D5 defaults per
//! repository, the enable/disable lifecycle and the staleness a module version move
//! puts on the checks that module owns.
//!
//! Every fixture is a real Git repository in a temporary directory and every
//! assertion reads what the store wrote: a module that did not run records no
//! judgement, so its checks stay `unreviewed` instead of passing.

use std::fs;
use std::path::Path;
use std::process::Command;

use reviewgraph_core::native::{MODULES, ModuleId, ModuleStatus};
use reviewgraph_storage::{
    Candidate, CoverageState, CoverageSubmission, Database, Error, OpenCandidate, Staleness,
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

/// A repository whose candidate is pinned at a change that modified one symbol.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: Candidate,
    head: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "lib.ts",
        "export function value() { return 1; }\nexport function helper() { return 2; }\n",
    );
    let base = commit(repo, "base");
    write(
        repo,
        "lib.ts",
        "export function value() { return 3; }\nexport function helper() { return 2; }\n",
    );
    let head = commit(repo, "change value");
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
        head,
    }
}

impl Fixture {
    fn repo(&self) -> &Path {
        self.dir.path()
    }
}

/// The `(module_id, enabled, version)` rows of the registry, in module order.
fn registry_rows(path: &Path) -> Vec<(String, i64, i64)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare("SELECT module_id, enabled, version FROM analysis_modules ORDER BY module_id")
        .expect("prepare the registry query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the registry")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the registry")
}

/// The version the registry records for one module.
fn registry_version(path: &Path, module: &str) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(
            "SELECT version FROM analysis_modules WHERE module_id = ?1",
            [module],
            |row| row.get(0),
        )
        .expect("read the recorded module version")
}

/// The last result one module recorded, as `(status, reason)`.
fn recorded_result(path: &Path, module: &str) -> (Option<String>, Option<String>) {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(
            "SELECT last_status, last_reason FROM analysis_modules WHERE module_id = ?1",
            [module],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read the recorded result")
}

/// How many rows `table` holds, read directly from the store.
fn count(path: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

fn schema_version(path: &Path) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the schema version")
}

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
fn a_fresh_store_reaches_schema_sixteen_and_registers_the_modules_at_their_defaults() {
    let fixture = fixture();
    let path = {
        let database = Database::open(fixture.repo()).expect("open store");
        database.path().to_path_buf()
    };
    assert_eq!(
        path,
        database_path(fixture.repo()).expect("resolve the database path"),
        "the registry lives in this repository's own store"
    );
    assert!(table_exists(&path, "analysis_modules"));
    assert_eq!(
        schema_version(&path),
        19,
        "a fresh store is schema nineteen"
    );

    let expected: Vec<(String, i64, i64)> = MODULES
        .iter()
        .map(|definition| {
            (
                definition.id().as_str().to_owned(),
                i64::from(definition.enabled_by_default()),
                i64::from(definition.version()),
            )
        })
        .collect();
    let mut sorted = expected.clone();
    sorted.sort();
    assert_eq!(
        registry_rows(&path),
        sorted,
        "every module is registered at its documented default, D5"
    );

    let database = Database::open(fixture.repo()).expect("open the store again");
    let results = database.analysis().expect("read the module results");
    assert_eq!(
        results
            .iter()
            .map(|result| result.module)
            .collect::<Vec<_>>(),
        ModuleId::ALL.to_vec(),
        "the results are reported for every module, in reporting order"
    );
    for result in &results {
        let definition = MODULES
            .iter()
            .find(|definition| definition.id() == result.module)
            .expect("every result names a module");
        assert_eq!(result.enabled, definition.enabled_by_default());
        assert_eq!(result.version, definition.version());
        assert!(
            result.judgements.is_empty(),
            "no analyzer exists yet, so no module produced a judgement"
        );
        if !definition.enabled_by_default() {
            // D5 comes first: a module nobody enabled is skipped, with or without an
            // analyzer, and no row claims a result.
            assert_eq!(
                result.status,
                ModuleStatus::Skipped,
                "`{}` is opted out by default",
                definition.id().as_str()
            );
            let reason = result.reason.as_deref().unwrap_or_default();
            assert!(reason.contains("disabled"), "{reason}");
        } else if definition.has_analyzer() {
            // A module whose analyzer this build ships has not run for this repository
            // yet, so it states that instead of claiming the build has none.
            assert_eq!(result.status, ModuleStatus::Unsupported);
            let reason = result.reason.as_deref().unwrap_or_default();
            assert!(reason.contains("has not run"), "{reason}");
        } else {
            assert_eq!(
                result.status,
                ModuleStatus::Unsupported,
                "`{}` has no analyzer yet",
                definition.id().as_str()
            );
            let reason = result.reason.as_deref().unwrap_or_default();
            assert!(reason.contains("no analyzer"), "{reason}");
        }
    }
}

#[test]
fn a_schema_fifteen_store_upgrades_in_place_and_registers_every_module() {
    let fixture = fixture();
    let mut database = Database::open(fixture.repo()).expect("open store");
    database
        .record_coverage(
            &fixture.candidate.id,
            "resilience/slo_compliance",
            &fixture.head,
            CoverageSubmission {
                outcome: "inconclusive",
                evidence: &[],
                reason: None,
                missing: Some("the repository declares no SLO definition"),
                historical: false,
            },
        )
        .expect("record one judgement");
    let path = database.path().to_path_buf();
    drop(database);

    // There is no way for a test to build a schema-fifteen store from code this tree
    // no longer holds, so the fifteen store is the store this build just wrote with
    // the one table this version added removed. The candidate, its graph revisions and
    // its coverage rows are untouched by that rewind.
    let before = {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        connection
            .execute_batch(
                "DROP TABLE analysis_modules;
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
                 PRAGMA user_version = 15;",
            )
            .expect("rewind the schema to version fifteen");
        assert_eq!(
            schema_version(&path),
            15,
            "the fixture is a schema-fifteen store"
        );
        assert!(!table_exists(&path, "analysis_modules"));
        let tables = [
            "repositories",
            "refs",
            "graph_revisions",
            "candidates",
            "coverage_units",
        ];
        tables
            .iter()
            .map(|table| ((*table).to_owned(), count(&path, table)))
            .collect::<Vec<(String, i64)>>()
    };

    let database = Database::open(fixture.repo()).expect("open the migrated store");
    assert_eq!(
        database.path(),
        path,
        "the store is upgraded where it lives"
    );
    assert_eq!(
        schema_version(&path),
        19,
        "the ladder reaches nineteen, so the opt-in column arrives with the rest"
    );
    assert_eq!(
        before
            .iter()
            .map(|(table, _)| (table.clone(), count(&path, table)))
            .collect::<Vec<(String, i64)>>(),
        before,
        "every row the schema-fifteen store held survives the upgrade"
    );

    // The migration registers every module at the D5 defaults and seeds the version each
    // module declared when schema sixteen was written. The tests module's analyzer shipped
    // after that, so its row carries version one while this build declares two: the move
    // is what the store reports (D7), and because the module is opted out by default the
    // status it reports first is `skipped`. Every other module's seeded version is the one
    // this build declares, or was moved by the migration that added the network column.
    let mut expected: Vec<(String, i64, i64)> = MODULES
        .iter()
        .map(|definition| {
            let seeded = if definition.id() == ModuleId::Tests {
                1
            } else {
                i64::from(definition.version())
            };
            (
                definition.id().as_str().to_owned(),
                i64::from(definition.enabled_by_default()),
                seeded,
            )
        })
        .collect();
    expected.sort();
    assert_eq!(
        registry_rows(&path),
        expected,
        "no repository is left without a registry entry"
    );
    let results = database.analysis().expect("read the module results");
    let mut statuses: Vec<(&str, ModuleStatus)> = results
        .iter()
        .map(|result| (result.module.as_str(), result.status))
        .collect();
    statuses.sort_by_key(|(module, _)| *module);
    assert_eq!(
        statuses,
        [
            ("dependencies", ModuleStatus::Unsupported),
            ("documentation", ModuleStatus::Skipped),
            ("rules", ModuleStatus::Unsupported),
            ("secrets", ModuleStatus::Unsupported),
            ("tests", ModuleStatus::Skipped),
        ],
        "an upgraded store starts with no module result, on the documented defaults"
    );
}

#[test]
fn disabling_a_module_records_it_and_leaves_its_checks_unreviewed() {
    let fixture = fixture();
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let disabled = database
        .set_module_enabled("secrets", false)
        .expect("disable the secrets module");
    assert!(disabled.changed, "the first disable changes the row");
    assert!(!disabled.module.enabled);
    assert_eq!(disabled.module.status, ModuleStatus::Skipped);
    let reason = disabled.module.reason.as_deref().unwrap_or_default();
    assert!(reason.contains("secrets"), "{reason}");
    assert!(reason.contains("disabled"), "{reason}");
    assert_eq!(
        recorded_result(&path, "secrets"),
        (None, None),
        "a disabled module is not a module that ran"
    );

    let repeated = database
        .set_module_enabled("secrets", false)
        .expect("disable the secrets module again");
    assert!(!repeated.changed, "the second disable writes nothing");
    assert_eq!(repeated.module.status, ModuleStatus::Skipped);

    let results = database.analysis().expect("read the module results");
    let secrets = results
        .iter()
        .find(|result| result.module == ModuleId::Secrets)
        .expect("the secrets module is reported");
    assert_eq!(secrets.status, ModuleStatus::Skipped);
    assert!(!secrets.enabled);

    // D1: the checks the module owns keep the state they had, which is nothing, so
    // they are unreviewed instead of passing.
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    assert!(
        units.is_empty(),
        "a module that did not run records no coverage: {units:?}"
    );

    let enabled = database
        .set_module_enabled("secrets", true)
        .expect("enable the secrets module");
    assert!(enabled.changed);
    assert!(enabled.module.enabled);
    assert_eq!(enabled.module.status, ModuleStatus::Unsupported);
    assert_eq!(
        registry_rows(&path)
            .iter()
            .find(|(module, _, _)| module == "secrets")
            .map(|(_, enabled, _)| *enabled),
        Some(1),
        "enable records the change for this repository"
    );
}

#[test]
fn an_unknown_module_or_an_unknown_status_is_refused_and_writes_nothing() {
    let fixture = fixture();
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    let before = registry_rows(&path);

    let error = database
        .set_module_enabled("sast", false)
        .expect_err("`sast` is the PRD's row name, not a module id");
    assert!(
        matches!(&error, Error::UnknownAnalysisModule { module } if module == "sast"),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("sast"), "{message}");
    assert!(
        message.contains("secrets"),
        "the refusal lists the set: {message}"
    );

    let error = database
        .record_analysis_result("made_up", "failed", Some("what failed"))
        .expect_err("an unknown module cannot record a result");
    assert!(
        matches!(&error, Error::UnknownAnalysisModule { module } if module == "made_up"),
        "{error:?}"
    );

    let error = database
        .record_analysis_result("secrets", "passed", Some("not a module status"))
        .expect_err("a check's outcome is not a module status");
    assert!(
        matches!(&error, Error::UnknownAnalysisStatus { module, status }
            if module == "secrets" && status == "passed"),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("passed"), "{message}");
    assert!(
        message.contains("unsupported"),
        "the refusal lists the set: {message}"
    );

    let error = database
        .record_analysis_result("secrets", "failed", None)
        .expect_err("a module that is not completed states why");
    assert!(
        matches!(&error, Error::AnalysisReasonRequired { module, status }
            if module == "secrets" && *status == "failed"),
        "{error:?}"
    );
    assert!(
        database
            .record_analysis_result("secrets", "failed", Some("   "))
            .is_err(),
        "a blank reason states nothing"
    );

    assert_eq!(
        registry_rows(&path),
        before,
        "every refusal leaves the registry as it was found"
    );
    assert_eq!(recorded_result(&path, "secrets"), (None, None));

    // A result inside the closed set is recorded and reported as itself.
    let recorded = database
        .record_analysis_result(
            "secrets",
            "failed",
            Some("the pinned tree carries no readable blob"),
        )
        .expect("record a failed result");
    assert_eq!(recorded.status, ModuleStatus::Failed);
    assert_eq!(
        recorded.reason.as_deref(),
        Some("the pinned tree carries no readable blob")
    );
    assert_eq!(
        recorded_result(&path, "secrets"),
        (
            Some("failed".to_owned()),
            Some("the pinned tree carries no readable blob".to_owned())
        )
    );
    let completed = database
        .record_analysis_result("secrets", "completed", None)
        .expect("a completed module needs no reason");
    assert_eq!(completed.status, ModuleStatus::Completed);
    assert_eq!(completed.reason, None);
}

#[test]
fn a_module_version_moved_stales_the_units_of_the_checks_it_owns() {
    let fixture = fixture();
    let mut database = Database::open(fixture.repo()).expect("open store");
    database
        .record_coverage(
            &fixture.candidate.id,
            "security/secret_exposure",
            &fixture.head,
            CoverageSubmission {
                outcome: "inconclusive",
                evidence: &[],
                reason: None,
                missing: Some("the scan needs a credential rule set this build does not ship"),
                historical: false,
            },
        )
        .expect("record a judgement of a module-owned check");
    database
        .record_coverage(
            &fixture.candidate.id,
            "resilience/slo_compliance",
            &fixture.head,
            CoverageSubmission {
                outcome: "inconclusive",
                evidence: &[],
                reason: None,
                missing: Some("the repository declares no SLO definition"),
                historical: false,
            },
        )
        .expect("record a judgement of a check no module owns");
    let path = database.path().to_path_buf();

    let current = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    assert_eq!(current.len(), 2);
    assert!(
        current
            .iter()
            .all(|unit| unit.state == CoverageState::Current),
        "a judgement at the head of the module's own version is current: {current:?}"
    );

    // A store outliving its build: the unit was judged under an earlier module version.
    // The registry row already carries the version this build declares, which is what a
    // run in another candidate of the same repository leaves behind, so the unit's own
    // row is the evidence a reader has and nothing about the registry revives it.
    let judged = {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        connection
            .execute_batch(
                "UPDATE coverage_units SET module_version = module_version - 1
                  WHERE check_id = 'security/secret_exposure';",
            )
            .expect("age the version the unit was judged under");
        connection
            .query_row(
                "SELECT module_version FROM coverage_units
                  WHERE check_id = 'security/secret_exposure'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .expect("read the judged version")
    };
    let secrets_version = MODULES
        .iter()
        .find(|definition| definition.id() == ModuleId::Secrets)
        .expect("the secrets module")
        .version();
    assert_ne!(judged, secrets_version, "the fixture really moved it");
    assert_eq!(
        registry_version(&path, "secrets"),
        i64::from(secrets_version),
        "the registry row already carries the declared version, as a run in another \
         candidate leaves it"
    );

    let results = database.analysis().expect("read the module results");
    let secrets = results
        .iter()
        .find(|result| result.module == ModuleId::Secrets)
        .expect("the secrets module is reported");
    assert_ne!(
        secrets.status,
        ModuleStatus::Completed,
        "a unit judged under another version is not a completed run: {secrets:?}"
    );
    let others = results
        .iter()
        .find(|result| result.module == ModuleId::Dependencies)
        .expect("the dependencies module is reported");
    assert_ne!(
        others.status,
        ModuleStatus::Stale,
        "only the module whose version moved is stale"
    );

    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    let owned = units
        .iter()
        .find(|unit| unit.judgement.check == "security/secret_exposure")
        .expect("the module-owned check is reported");
    assert_eq!(owned.state, CoverageState::Stale);
    match owned.staleness.as_ref().expect("a stale unit states why") {
        Staleness::ModuleVersion {
            module,
            recorded: judged_under,
            declared,
        } => {
            assert_eq!(module, "secrets");
            assert_eq!(*judged_under, judged);
            assert_eq!(*declared, secrets_version);
        }
        other => panic!("the unit is stale through the module version, not {other:?}"),
    }
    let unowned = units
        .iter()
        .find(|unit| unit.judgement.check == "resilience/slo_compliance")
        .expect("the check no module owns is reported");
    assert_eq!(
        unowned.state,
        CoverageState::Current,
        "a check no module owns is not moved by a module version"
    );
}

// ---------------------------------------------------------------------------
// The secrets module against one committed change: S4, S5, D3 and D4.
// ---------------------------------------------------------------------------

const FAKE_AWS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
const FAKE_PRIVATE_KEY_BODY: &str = "MIIEowIBAAKCAQEA0fakeprivatematerial0notarealkey0example";

fn env_file() -> String {
    format!("AWS_ACCESS_KEY_ID={FAKE_AWS_KEY}\n")
}

fn pem_file() -> String {
    format!(
        "-----BEGIN RSA PRIVATE KEY-----\n{FAKE_PRIVATE_KEY_BODY}\n-----END RSA PRIVATE KEY-----\n"
    )
}

/// A repository whose base carries `base` and whose change is exactly `changed`.
///
/// Each fixture path is force-added: a developer's global Git ignore may rule out a
/// credential-shaped name (`*.pem`, `*.key`, `.env*`), and what a fixture commits must
/// not depend on the machine it runs on.
fn repository(base: &[(&str, &str)], changed: &[(&str, &str)]) -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    for (path, contents) in base {
        write(repo, path, contents);
        git(repo, &["add", "-f", "--", path]);
    }
    let base = commit(repo, "base");
    for (path, contents) in changed {
        write(repo, path, contents);
        git(repo, &["add", "-f", "--", path]);
    }
    let head = commit(repo, "change");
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
        head,
    }
}

/// `(deduplication_key, title, detail, verification_status, first_seen_commit)` for
/// every stored finding, ordered by key.
fn finding_rows(path: &Path) -> Vec<(String, String, String, String, String)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare(
            "SELECT deduplication_key, title, detail, verification_status, first_seen_commit
               FROM findings ORDER BY deduplication_key",
        )
        .expect("prepare the finding query")
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .expect("query the findings")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the findings")
}

/// Every value of every row of every table, read directly from the store.
fn every_stored_text(path: &Path) -> String {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    let tables: Vec<String> = connection
        .prepare(
            "SELECT name FROM sqlite_master
              WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .expect("prepare the table query")
        .query_map([], |row| row.get(0))
        .expect("query the tables")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the tables");
    let mut text = String::new();
    for table in tables {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM \"{table}\""))
            .expect("prepare a whole-table query");
        let columns = statement.column_count();
        let mut rows = statement.query([]).expect("query a table");
        while let Some(row) = rows.next().expect("read a row") {
            for index in 0..columns {
                match row.get_ref(index).expect("read a value") {
                    rusqlite::types::ValueRef::Text(bytes)
                    | rusqlite::types::ValueRef::Blob(bytes) => {
                        text.push_str(&String::from_utf8_lossy(bytes));
                        text.push('\n');
                    }
                    rusqlite::types::ValueRef::Integer(value) => {
                        text.push_str(&value.to_string());
                        text.push('\n');
                    }
                    rusqlite::types::ValueRef::Real(value) => {
                        text.push_str(&value.to_string());
                        text.push('\n');
                    }
                    rusqlite::types::ValueRef::Null => {}
                }
            }
        }
    }
    text
}

/// The bytes of the store file and its write-ahead log, which is part of the store.
fn store_bytes(path: &Path) -> Vec<u8> {
    let mut bytes = fs::read(path).expect("read the store file");
    for suffix in ["-wal", "-shm"] {
        let sidecar = format!("{}{suffix}", path.display());
        if let Ok(more) = fs::read(&sidecar) {
            bytes.extend_from_slice(&more);
        }
    }
    bytes
}

fn run_of(
    runs: &[reviewgraph_storage::NativeAnalysisRun],
    module: ModuleId,
) -> &reviewgraph_storage::NativeAnalysisRun {
    runs.iter()
        .find(|run| run.module.module == module)
        .unwrap_or_else(|| panic!("`{}` is reported", module.as_str()))
}

#[test]
fn the_secrets_module_reads_the_committed_change_and_stores_a_redacted_finding() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            ("lib.ts", "export function value() { return 3; }\n"),
            ("config/prod.env", &env_file()),
            ("certs/server.pem", &pem_file()),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Completed);
    assert_eq!(secrets.module.version, 4);
    assert_eq!(secrets.commit, fixture.head);
    let scan = secrets
        .scan
        .as_ref()
        .expect("a completed run states what it read");
    assert_eq!(
        (
            scan.files_read,
            scan.source_files,
            scan.config_files,
            scan.artifact_files
        ),
        (3, 1, 1, 1),
        "the change's source, config and artifact files are read"
    );
    assert_eq!((scan.findings, scan.new_findings), (2, 2));
    let reason = secrets
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("scanned 3 file(s) (1 source, 1 config, 1 artifact)"),
        "{reason}"
    );
    assert!(reason.contains("2 finding(s), 2 new"), "{reason}");
    assert_eq!(secrets.findings.len(), 2, "both hits are reported");
    assert_eq!(
        secrets
            .module
            .judgements
            .iter()
            .map(|judgement| (judgement.check.as_str(), judgement.outcome.as_str()))
            .collect::<Vec<_>>(),
        [("security/secret_exposure", "failed")],
        "a completed run reports the judgement it recorded"
    );

    // D2: a native finding is `proposed`, so it never skips the challenge.
    let rows = finding_rows(&path);
    assert_eq!(rows.len(), 2, "one finding per hit: {rows:?}");
    for (key, title, detail, status, first_seen) in &rows {
        assert_eq!(status, "proposed", "{key}");
        assert_eq!(first_seen, &fixture.head, "{key}");
        assert!(detail.contains("origin: native"), "{detail}");
        assert!(detail.contains("rule_set: 4"), "{detail}");
        assert!(
            !title.contains(FAKE_AWS_KEY) && !detail.contains(FAKE_AWS_KEY),
            "no finding field carries the value"
        );
    }
    let aws = rows
        .iter()
        .find(|(key, ..)| key.contains("secrets/aws_access_key_id"))
        .expect("the AWS key is one finding");
    assert!(aws.0.contains("config/prod.env"), "{}", aws.0);
    for line in [
        "rule: secrets/aws_access_key_id",
        "path: config/prod.env",
        "lines: 1-1",
        "file_kind: config",
        "identifier: aws_access_key_id#",
        "severity: critical",
        "confidence: high",
    ] {
        assert!(aws.2.contains(line), "`{}` carries `{line}`", aws.2);
    }
    let key = rows
        .iter()
        .find(|(key, ..)| key.contains("secrets/private_key_block"))
        .expect("the private key block is one finding");
    assert!(key.0.contains("certs/server.pem"), "{}", key.0);
    assert!(key.2.contains("lines: 1-3"), "{}", key.2);
    assert!(!key.2.contains(FAKE_PRIVATE_KEY_BODY), "{}", key.2);

    // D3: the value is in no stored row and in no byte of the store.
    let stored = every_stored_text(&path);
    assert!(
        stored.contains("secrets/aws_access_key_id"),
        "the rows were read"
    );
    let bytes = store_bytes(&path);
    for secret in [FAKE_AWS_KEY, FAKE_PRIVATE_KEY_BODY] {
        assert!(!stored.contains(secret), "a stored row carries the value");
        assert!(
            !bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()),
            "a byte of the store carries the value"
        );
    }
    assert!(!stored.contains("AKIA"), "no stored prefix of the value");

    // D1: the module's judgement is a coverage unit, through the same gate.
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    let unit = units
        .iter()
        .find(|unit| unit.judgement.check == "security/secret_exposure")
        .expect("the module judged its own check");
    assert_eq!(
        unit.judgement.outcome.map(|outcome| outcome.as_str()),
        Some("failed")
    );
    assert_eq!(unit.judgement.evidence, ["assets-and-config".to_owned()]);
    assert_eq!(unit.state, CoverageState::Current);

    let reported = database
        .analysis()
        .expect("read the module results")
        .into_iter()
        .find(|result| result.module == ModuleId::Secrets)
        .expect("the secrets module is reported");
    assert_eq!(reported.status, ModuleStatus::Completed);
    assert_eq!(reported.reason, secrets.module.reason);
}

#[test]
fn the_scan_reads_the_pinned_commit_and_never_the_worktree() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            ("lib.ts", "export function value() { return 3; }\n"),
            ("config/prod.env", &env_file()),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    // The worktree copy loses the credential; the pinned commit still carries it.
    write(
        fixture.repo(),
        "config/prod.env",
        "AWS_ACCESS_KEY_ID=redacted-in-the-worktree\n",
    );
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Completed);
    assert_eq!(
        secrets.findings.len(),
        1,
        "the committed blob is read, not the dirty worktree"
    );

    // And a credential that only exists in the worktree is not read at all.
    let clean = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[("lib.ts", "export function value() { return 3; }\n")],
    );
    let mut database = Database::open(clean.repo()).expect("open the clean store");
    write(clean.repo(), "config/prod.env", &env_file());
    let runs = database
        .run_analysis(&clean.candidate.id)
        .expect("run the analysis");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Completed);
    assert!(
        secrets.findings.is_empty(),
        "an untracked worktree file never participates (D4): {:?}",
        secrets.findings
    );
}

#[test]
fn an_unchanged_credential_is_not_reported_again() {
    let fixture = repository(
        &[
            ("lib.ts", "export function value() { return 1; }\n"),
            ("config/prod.env", &env_file()),
        ],
        &[("lib.ts", "export function value() { return 3; }\n")],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Completed);
    let scan = secrets
        .scan
        .as_ref()
        .expect("a completed run states what it read");
    assert_eq!((scan.files_read, scan.findings), (1, 0));
    assert!(secrets.findings.is_empty());
    assert!(
        finding_rows(&path).is_empty(),
        "the unchanged file is not scanned, so it reports nothing"
    );
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    let unit = units
        .iter()
        .find(|unit| unit.judgement.check == "security/secret_exposure")
        .expect("a clean scan is still a judgement");
    assert_eq!(
        unit.judgement.outcome.map(|outcome| outcome.as_str()),
        Some("passed")
    );
}

#[test]
fn a_disabled_module_reports_skipped_and_records_nothing() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            ("lib.ts", "export function value() { return 3; }\n"),
            ("config/prod.env", &env_file()),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    database
        .set_module_enabled("secrets", false)
        .expect("disable the secrets module");

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Skipped);
    assert!(secrets.scan.is_none(), "a skipped module did not scan");
    assert!(secrets.findings.is_empty());
    assert!(finding_rows(&path).is_empty(), "no finding appears");
    assert_eq!(recorded_result(&path, "secrets"), (None, None));
    assert!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage units")
            .iter()
            .all(|unit| unit.judgement.check != "security/secret_exposure"),
        "the disabled module's check stays unreviewed"
    );
}

#[test]
fn a_change_with_no_scannable_kind_reports_unsupported_and_names_it() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[("README.md", "# notes\n")],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Unsupported);
    let reason = secrets
        .module
        .reason
        .as_deref()
        .expect("an unsupported module states why");
    assert!(
        reason.contains("source") && reason.contains("config") && reason.contains("artifact"),
        "the reason names the kinds it reads: {reason}"
    );
    assert_eq!(secrets.scan.as_ref().map(|scan| scan.files_read), Some(0));
    assert!(finding_rows(&path).is_empty());
    assert!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage units")
            .is_empty(),
        "nothing was judged, so nothing passes by silence"
    );
    assert_eq!(
        recorded_result(&path, "secrets").0.as_deref(),
        Some("unsupported"),
        "the result is recorded so the close report shows it"
    );
}

#[test]
fn a_rerun_at_the_same_commit_adds_no_finding_and_states_what_it_did() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            ("lib.ts", "export function value() { return 3; }\n"),
            ("config/prod.env", &env_file()),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    let first = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let first = run_of(&first, ModuleId::Secrets).clone();
    assert_eq!(first.scan.as_ref().map(|scan| scan.new_findings), Some(1));

    let second = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis again");
    let second = run_of(&second, ModuleId::Secrets).clone();
    assert_eq!(second.module.status, ModuleStatus::Completed);
    assert_eq!(
        second
            .scan
            .as_ref()
            .map(|scan| (scan.findings, scan.new_findings)),
        Some((1, 0)),
        "the second run finds the same hit and writes nothing"
    );
    assert_eq!(finding_rows(&path).len(), 1, "the key deduplicates it");
    let reason = second.module.reason.as_deref().unwrap_or_default();
    assert!(reason.contains("0 new"), "the outcome is honest: {reason}");
    assert_eq!(
        first.findings[0].identifier, second.findings[0].identifier,
        "the masked identifier is stable for the same value at the same place"
    );
}

/// Bytes that are not UTF-8 text, so the committed-tree reader cannot read the file.
const NOT_TEXT: &[u8] = b"\x00\x01\x02binary\xff\xfe";

/// One file a change commits: text, raw bytes the module cannot read, or the
/// deletion of a path the base carried.
enum Change<'a> {
    Text(&'a str, &'a str),
    Bytes(&'a str, &'a [u8]),
    Deleted(&'a str),
}

fn write_bytes(repo: &Path, path: &str, contents: &[u8]) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    fs::write(path, contents).expect("write fixture file");
}

/// Commit `changed` on top of the current head, and report the new head.
fn commit_changes(repo: &Path, changed: &[Change<'_>]) -> String {
    for change in changed {
        match change {
            Change::Text(path, contents) => {
                write(repo, path, contents);
                git(repo, &["add", "-f", "--", path]);
            }
            Change::Bytes(path, contents) => {
                write_bytes(repo, path, contents);
                git(repo, &["add", "-f", "--", path]);
            }
            Change::Deleted(path) => {
                fs::remove_file(repo.join(path)).expect("remove the fixture file");
                git(repo, &["add", "-f", "--", path]);
            }
        }
    }
    commit(repo, "change")
}

/// A repository whose base carries `base` and whose change commits exactly `changed`.
fn repository_of(base: &[(&str, &str)], changed: &[Change<'_>]) -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    for (path, contents) in base {
        write(repo, path, contents);
        git(repo, &["add", "-f", "--", path]);
    }
    let base = commit(repo, "base");
    let head = commit_changes(repo, changed);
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
        head,
    }
}

#[test]
fn a_change_whose_only_scannable_file_is_unreadable_reports_unsupported_and_names_it() {
    let fixture = repository_of(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[Change::Bytes("data.bin", NOT_TEXT)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("an unreadable file is reported, not a runtime failure");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Unsupported);
    let reason = secrets
        .module
        .reason
        .as_deref()
        .expect("an unsupported module states why");
    assert!(
        reason.contains("data.bin"),
        "the reason names the unreadable path: {reason}"
    );
    assert!(reason.contains("no readable text"), "{reason}");
    assert_eq!(secrets.scan.as_ref().map(|scan| scan.files_read), Some(0));
    assert!(
        secrets.module.judgements.is_empty(),
        "nothing was read, so nothing is judged"
    );
    assert!(finding_rows(&path).is_empty());
    assert!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage units")
            .is_empty(),
        "an unreadable path keeps its check unreviewed instead of passing it"
    );
    assert_eq!(
        recorded_result(&path, "secrets").0.as_deref(),
        Some("unsupported"),
        "the result is recorded so the close report shows it"
    );
}

/// A: the secrets module re-runs its own scan, so a credential it re-finds at a new head
/// is judged again there — presence (this candidate's finding, still open) plus contact
/// (this scan produced its key) — instead of leaving the unit stale for a credential the
/// engine can still see.
#[test]
fn a_rescan_at_a_new_head_re_judges_the_credential_its_own_scan_re_found() {
    // The credential arrives with the first change and the branch moves on: the next
    // run still hits it, and this time the hit is a finding the scan re-found.
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    let credential = commit_changes(
        repo,
        &[
            Change::Text(
                "lib.ts",
                "export function value() { return 1; }\n// one more line\n",
            ),
            Change::Text("config/prod.env", &env_file()),
        ],
    );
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
    let mut database = Database::open(repo).expect("open store");
    let path = database.path().to_path_buf();
    let first = database
        .run_analysis(&candidate.id)
        .expect("run the analysis at the first change");
    let first = run_of(&first, ModuleId::Secrets);
    assert_eq!(
        first.scan.as_ref().map(|scan| scan.new_findings),
        Some(1),
        "the credential is reported at the commit that added it"
    );

    // The branch moves on and the change grows a file the reader cannot read.
    let head = commit_changes(
        repo,
        &[
            Change::Text(
                "lib.ts",
                "export function value() { return 1; }\n// two more lines\n",
            ),
            Change::Bytes("data.bin", NOT_TEXT),
        ],
    );
    let runs = database
        .run_analysis(&candidate.id)
        .expect("the run reports instead of refusing its own judgement");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Completed);
    assert_eq!(secrets.commit, head);
    let scan = secrets
        .scan
        .as_ref()
        .expect("a completed run states what it read");
    assert_eq!(
        (scan.findings, scan.new_findings),
        (1, 0),
        "the credential is still hit and is not reported again"
    );
    let reason = secrets
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("data.bin"),
        "the reason names the unreadable path: {reason}"
    );
    assert!(
        !reason.contains("judges nothing"),
        "the rerun judges the hit it re-found: {reason}"
    );
    assert_eq!(
        secrets
            .module
            .judgements
            .iter()
            .map(|judgement| (judgement.check.as_str(), judgement.outcome.as_str()))
            .collect::<Vec<_>>(),
        [("security/secret_exposure", "failed")],
        "the re-found hit is judged at the head it was re-found at"
    );

    // The finding is unchanged: it still belongs to the commit that introduced it, and
    // the rerun recorded no second one.
    let rows = finding_rows(&path);
    assert_eq!(rows.len(), 1, "one finding per hit: {rows:?}");
    assert_eq!(rows[0].4, credential, "the finding keeps its first commit");
    // The unit is the fresh judgement, and it describes the pinned head.
    let units = database
        .coverage_state(&candidate.id)
        .expect("read the coverage units");
    let unit = units
        .iter()
        .find(|unit| unit.judgement.check == "security/secret_exposure")
        .expect("the re-judged unit is reported");
    assert_eq!(
        unit.judgement.outcome.map(|outcome| outcome.as_str()),
        Some("failed")
    );
    assert_eq!(unit.judgement.judged_commit, head);
    assert_eq!(
        unit.state,
        CoverageState::Current,
        "the fresh judgement describes the pinned head: {:?}",
        unit.staleness
    );
}

/// A: presence is not only a key. A finding this candidate no longer holds open is not a
/// finding a failure may rest on, so a scan whose every re-found hit is closed states that
/// and claims no failure.
#[test]
fn a_scan_whose_re_found_hit_is_no_longer_open_does_not_claim_a_failure() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    commit_changes(
        repo,
        &[
            Change::Text(
                "lib.ts",
                "export function value() { return 1; }\n// one more line\n",
            ),
            Change::Text("config/prod.env", &env_file()),
        ],
    );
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
    let mut database = Database::open(repo).expect("open store");
    let path = database.path().to_path_buf();
    database
        .run_analysis(&candidate.id)
        .expect("run the analysis at the first change");
    let key = finding_rows(&path)[0].0.clone();
    // W7 lets a reviewer resolve a finding; the state a resolve leaves is what this
    // stands in for, so the scan re-finds a hit whose finding is no longer open.
    resolve_finding(&path, &key);

    let head = commit_changes(
        repo,
        &[Change::Text(
            "lib.ts",
            "export function value() { return 1; }\n// two more lines\n",
        )],
    );
    let runs = database
        .run_analysis(&candidate.id)
        .expect("the run states a result instead of refusing its own judgement");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Completed);
    assert_eq!(secrets.commit, head);
    assert_eq!(
        secrets.scan.as_ref().map(|scan| scan.new_findings),
        Some(0),
        "the hit is re-found and is not reported again"
    );
    let reason = secrets
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("judges nothing"),
        "the reason states why no judgement was recorded: {reason}"
    );
    assert!(
        reason.contains("no longer holds open"),
        "the reason names the shape that stopped it: {reason}"
    );
    assert!(
        secrets.module.judgements.is_empty(),
        "a failure the store cannot rest on is not claimed"
    );
    let unit = database
        .coverage_state(&candidate.id)
        .expect("read the coverage units")
        .into_iter()
        .find(|unit| unit.judgement.check == "security/secret_exposure")
        .expect("the earlier judgement is still the unit");
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "nothing was re-judged, so the unit still does not describe the pinned head"
    );
}

/// Mark one stored finding resolved, which is the state a reviewer's resolve leaves.
fn resolve_finding(path: &Path, key: &str) {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .execute(
            "UPDATE findings SET state = 'resolved' WHERE deduplication_key = ?1",
            [key],
        )
        .expect("resolve the finding");
}

#[test]
fn a_credential_beside_an_unreadable_file_is_still_reported_unchanged() {
    let fixture = repository_of(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            Change::Text("lib.ts", "export function value() { return 3; }\n"),
            Change::Text("config/prod.env", &env_file()),
            Change::Bytes("data.bin", NOT_TEXT),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("an unreadable file never fails the run");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Completed);
    let reason = secrets
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("scanned 2 file(s) (1 source, 1 config, 0 artifact): 1 finding(s), 1 new"),
        "{reason}"
    );
    assert!(
        reason.contains("data.bin"),
        "the reason names the unreadable path: {reason}"
    );
    assert_eq!(
        secrets.findings.len(),
        1,
        "the credential is still reported"
    );
    assert_eq!(
        secrets
            .module
            .judgements
            .iter()
            .map(|judgement| (judgement.check.as_str(), judgement.outcome.as_str()))
            .collect::<Vec<_>>(),
        [("security/secret_exposure", "failed")]
    );

    let rows = finding_rows(&path);
    assert_eq!(rows.len(), 1, "one finding per hit: {rows:?}");
    let (key, _title, detail, status, first_seen) = &rows[0];
    assert!(key.contains("secrets/aws_access_key_id"), "{key}");
    assert!(key.contains("config/prod.env"), "{key}");
    assert_eq!(status, "proposed");
    assert_eq!(first_seen, &fixture.head);
    for line in [
        "rule: secrets/aws_access_key_id",
        "path: config/prod.env",
        "lines: 1-1",
        "identifier: aws_access_key_id#",
    ] {
        assert!(detail.contains(line), "`{detail}` carries `{line}`");
    }
    assert!(!detail.contains(FAKE_AWS_KEY), "{detail}");
}

#[test]
fn a_module_whose_scanned_configuration_moved_reports_stale() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            ("lib.ts", "export function value() { return 3; }\n"),
            ("config/prod.env", &env_file()),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(
        run_of(&runs, ModuleId::Secrets).module.status,
        ModuleStatus::Completed,
        "the run judged the change it read"
    );
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    assert_eq!(
        units
            .iter()
            .find(|unit| unit.judgement.check == "security/secret_exposure")
            .expect("the module-owned check is reported")
            .state,
        CoverageState::Current
    );

    // The very configuration file the scan read changes, and the branch moves with it.
    let moved = commit_changes(
        fixture.repo(),
        &[Change::Text("config/prod.env", "AWS_ACCESS_KEY_ID=\n")],
    );
    assert_ne!(moved, fixture.head, "the fixture really committed");

    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the moved units");
    let unit = units
        .iter()
        .find(|unit| unit.judgement.check == "security/secret_exposure")
        .expect("the module-owned check is reported");
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "the scan no longer describes the pinned head"
    );

    let results = database.analysis().expect("read the module results");
    let secrets = results
        .iter()
        .find(|result| result.module == ModuleId::Secrets)
        .expect("the secrets module is reported");
    assert_eq!(
        secrets.status,
        ModuleStatus::Stale,
        "a module whose scan is stale reports stale, not completed: {secrets:?}"
    );
    let reason = secrets
        .reason
        .as_deref()
        .expect("a stale module states why");
    assert!(reason.contains("security/secret_exposure"), "{reason}");
    assert!(
        reason.contains("config/prod.env"),
        "the reason names the file that moved: {reason}"
    );
    assert!(reason.contains("configuration"), "{reason}");

    // The recorded scan stays readable: it is what the module ran, and the derived
    // status is the honest statement about it.
    let (status, recorded) = recorded_result(&path, "secrets");
    assert_eq!(status.as_deref(), Some("completed"));
    assert!(
        recorded.unwrap_or_default().contains("1 finding(s)"),
        "the recorded scan keeps its counts"
    );
}

/// A native judgement depends on every file class its module declares it reads, not
/// only on the class its catalog check declares (D7). The secrets module reads source,
/// configuration and artifact files, so removing the very source or artifact file the
/// scan hit stales the unit and the module, naming the path that moved.
#[test]
fn a_module_whose_scanned_source_or_artifact_file_was_removed_reports_stale() {
    for (path, contents) in [
        (
            "src/main.ts",
            format!("export const key = \"{FAKE_AWS_KEY}\";\n"),
        ),
        (
            "data/app.json",
            format!("{{\"aws_access_key_id\":\"{FAKE_AWS_KEY}\"}}\n"),
        ),
    ] {
        let fixture = repository_of(
            &[("lib.ts", "export function value() { return 1; }\n")],
            &[Change::Text(path, &contents)],
        );
        let mut database = Database::open(fixture.repo()).expect("open store");
        let runs = database
            .run_analysis(&fixture.candidate.id)
            .expect("run the analysis");
        let secrets = run_of(&runs, ModuleId::Secrets);
        assert_eq!(
            secrets.module.status,
            ModuleStatus::Completed,
            "`{path}`: {secrets:?}"
        );
        assert_eq!(
            secrets.scan.as_ref().map(|scan| scan.findings),
            Some(1),
            "`{path}` carries one hit"
        );
        let current = database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage units");
        assert_eq!(
            current
                .iter()
                .find(|unit| unit.judgement.check == "security/secret_exposure")
                .expect("the module-owned check is reported")
                .state,
            CoverageState::Current,
            "`{path}`: the run judged the commit it read"
        );

        // The branch removes the file the scan read, and the judgement moves with it.
        fs::remove_file(fixture.repo().join(path)).expect("remove the scanned file");
        let removed = commit(fixture.repo(), "remove the scanned file");
        assert_ne!(removed, fixture.head, "the fixture really committed");

        let units = database
            .coverage_state(&fixture.candidate.id)
            .expect("read the moved units");
        let unit = units
            .iter()
            .find(|unit| unit.judgement.check == "security/secret_exposure")
            .expect("the module-owned check is reported");
        assert_eq!(
            unit.state,
            CoverageState::Stale,
            "`{path}`: the scan no longer describes the pinned head: {:?}",
            unit.staleness
        );
        let reason = unit
            .staleness
            .as_ref()
            .expect("a stale unit states why")
            .message();
        assert!(
            reason.contains(path),
            "`{path}`: the reason names the path that moved: {reason}"
        );

        let results = database.analysis().expect("read the module results");
        let secrets = results
            .iter()
            .find(|result| result.module == ModuleId::Secrets)
            .expect("the secrets module is reported");
        assert_eq!(
            secrets.status,
            ModuleStatus::Stale,
            "`{path}`: a module whose scan is stale reports stale, not completed: {secrets:?}"
        );
        let reason = secrets
            .reason
            .as_deref()
            .expect("a stale module states why");
        assert!(
            reason.contains("security/secret_exposure"),
            "`{path}`: {reason}"
        );
        assert!(
            reason.contains(path),
            "`{path}`: the reason names the path that moved: {reason}"
        );
    }
}

#[test]
fn disabling_a_module_invalidates_the_judgement_it_made_until_the_next_run() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            ("lib.ts", "export function value() { return 3; }\n"),
            ("config/prod.env", &env_file()),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let current = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    assert_eq!(
        current
            .iter()
            .find(|unit| unit.judgement.check == "security/secret_exposure")
            .expect("the module-owned check is reported")
            .state,
        CoverageState::Current
    );

    let disabled = database
        .set_module_enabled("secrets", false)
        .expect("disable the module");
    assert!(disabled.changed);
    assert_eq!(
        disabled.module.status,
        ModuleStatus::Skipped,
        "a disabled module reports skipped"
    );

    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the invalidated units");
    let unit = units
        .iter()
        .find(|unit| unit.judgement.check == "security/secret_exposure")
        .expect("the module-owned check is reported");
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "a module that never runs again must not keep passing by inheritance"
    );
    match unit.staleness.as_ref().expect("a stale unit states why") {
        Staleness::ModuleInvalidated {
            module,
            status,
            reason,
        } => {
            assert_eq!(module, "secrets");
            assert_eq!(*status, ModuleStatus::Skipped);
            assert!(reason.contains("disabled"), "{reason}");
        }
        other => panic!("the unit is stale through the disablement, not {other:?}"),
    }

    // Re-enabling restores the module, not the judgement it made before.
    let enabled = database
        .set_module_enabled("secrets", true)
        .expect("enable the module");
    assert!(enabled.changed);
    assert_eq!(
        enabled.module.status,
        ModuleStatus::Stale,
        "re-enabling does not resurrect the old result"
    );
    let reason = enabled
        .module
        .reason
        .as_deref()
        .expect("a stale module states why");
    assert!(reason.contains("disabled"), "{reason}");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the units after re-enabling");
    let unit = units
        .iter()
        .find(|unit| unit.judgement.check == "security/secret_exposure")
        .expect("the module-owned check is reported");
    assert_eq!(unit.state, CoverageState::Stale);
    assert!(
        matches!(
            unit.staleness.as_ref().expect("a stale unit states why"),
            Staleness::ModuleInvalidated { status, .. } if *status == ModuleStatus::Stale
        ),
        "{:?}",
        unit.staleness
    );

    // The next run judges again, and only then is the unit current.
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis again");
    assert_eq!(
        run_of(&runs, ModuleId::Secrets).module.status,
        ModuleStatus::Completed,
        "the run re-judges the check"
    );
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the re-judged units");
    assert_eq!(
        units
            .iter()
            .find(|unit| unit.judgement.check == "security/secret_exposure")
            .expect("the module-owned check is reported")
            .state,
        CoverageState::Current
    );
    let results = database.analysis().expect("read the module results");
    assert_eq!(
        results
            .iter()
            .find(|result| result.module == ModuleId::Secrets)
            .expect("the secrets module is reported")
            .status,
        ModuleStatus::Completed
    );
}

/// The `security/secret_exposure` unit of one candidate and the state it reports now.
fn secret_exposure_unit(database: &Database, candidate: &str) -> reviewgraph_storage::CoverageUnit {
    database
        .coverage_state(candidate)
        .expect("read the coverage units")
        .into_iter()
        .find(|unit| unit.judgement.check == "security/secret_exposure")
        .unwrap_or_else(|| panic!("`{candidate}` carries the module-owned check"))
}

/// The two branches of the fixture below: one carries a credential, one is clean, and
/// both are pinned at the same base commit.
struct TwoCandidates {
    dir: tempfile::TempDir,
    a: Candidate,
    b: Candidate,
    a_head: String,
    b_head: String,
}

impl TwoCandidates {
    fn repo(&self) -> &Path {
        self.dir.path()
    }
}

fn two_candidates() -> TwoCandidates {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");

    git(repo, &["checkout", "-q", "-b", "feat/a"]);
    write(repo, "lib.ts", "export function value() { return 3; }\n");
    write(repo, "config/prod.env", &env_file());
    git(repo, &["add", "-f", "--", "config/prod.env"]);
    let a_head = commit(repo, "add a credential");

    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["checkout", "-q", "-b", "feat/b"]);
    write(
        repo,
        "lib.ts",
        "export function value() { return 1; }\nexport function helper() { return 2; }\n",
    );
    let b_head = commit(repo, "a clean change");

    let (a, b) = {
        let mut database = Database::open(repo).expect("open store");
        let a = database
            .open_candidate(
                repo,
                &OpenCandidate {
                    base: &base,
                    branch: Some("feat/a"),
                    intent: None,
                },
            )
            .expect("open candidate A");
        let b = database
            .open_candidate(
                repo,
                &OpenCandidate {
                    base: &base,
                    branch: Some("feat/b"),
                    intent: None,
                },
            )
            .expect("open candidate B");
        (a, b)
    };
    TwoCandidates {
        dir,
        a,
        b,
        a_head,
        b_head,
    }
}

#[test]
fn a_run_in_another_candidate_does_not_revive_an_invalidated_judgement() {
    let fixture = two_candidates();
    let mut database = Database::open(fixture.repo()).expect("open store");

    let runs = database.run_analysis(&fixture.a.id).expect("run A");
    assert_eq!(
        run_of(&runs, ModuleId::Secrets).module.status,
        ModuleStatus::Completed,
        "A's change carries a credential"
    );
    assert_eq!(
        secret_exposure_unit(&database, &fixture.a.id).state,
        CoverageState::Current
    );

    database
        .set_module_enabled("secrets", false)
        .expect("disable the module");
    database
        .set_module_enabled("secrets", true)
        .expect("enable the module");
    let unit = secret_exposure_unit(&database, &fixture.a.id);
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "re-enabling does not resurrect the judgement a disable invalidated"
    );
    assert!(
        matches!(
            unit.staleness.as_ref().expect("a stale unit states why"),
            Staleness::ModuleInvalidated { status, .. } if *status == ModuleStatus::Stale
        ),
        "{:?}",
        unit.staleness
    );

    // A clean candidate on another branch from the same base, judged afterwards.
    let runs = database.run_analysis(&fixture.b.id).expect("run B");
    assert_eq!(
        run_of(&runs, ModuleId::Secrets).module.status,
        ModuleStatus::Completed,
        "B's change carries no credential"
    );
    assert_eq!(
        secret_exposure_unit(&database, &fixture.b.id).state,
        CoverageState::Current,
        "B was judged by the run in B"
    );
    let unit = secret_exposure_unit(&database, &fixture.a.id);
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "a run in another candidate is not a judgement of A, and this unit's evidence is \
         A's own judgement: {:?} ({}) ({})",
        unit.staleness,
        fixture.a_head,
        fixture.b_head
    );
    assert!(
        matches!(
            unit.staleness.as_ref().expect("a stale unit states why"),
            Staleness::ModuleInvalidated { status, .. } if *status == ModuleStatus::Stale
        ),
        "{:?}",
        unit.staleness
    );

    // A itself re-judges it, and only then is it current again.
    let runs = database.run_analysis(&fixture.a.id).expect("run A again");
    assert_eq!(
        run_of(&runs, ModuleId::Secrets).module.status,
        ModuleStatus::Completed
    );
    assert_eq!(
        secret_exposure_unit(&database, &fixture.a.id).state,
        CoverageState::Current,
        "the candidate that was invalidated judged again"
    );
    assert_eq!(
        secret_exposure_unit(&database, &fixture.b.id).state,
        CoverageState::Current,
        "A's re-judgement says nothing about B"
    );
}

/// One module's result as it stands for one candidate, with the repository's beside it.
fn candidate_module(
    database: &Database,
    candidate: &str,
    module: ModuleId,
) -> reviewgraph_storage::CandidateAnalysis {
    database
        .candidate_analysis(candidate)
        .expect("read the candidate's module results")
        .into_iter()
        .find(|result| result.candidate.module == module)
        .unwrap_or_else(|| panic!("`{}` is reported", module.as_str()))
}

#[test]
fn a_candidate_report_states_its_own_verdict_after_another_candidate_runs() {
    let fixture = two_candidates();
    let mut database = Database::open(fixture.repo()).expect("open store");

    let runs = database.run_analysis(&fixture.a.id).expect("run A");
    assert_eq!(
        run_of(&runs, ModuleId::Secrets).module.status,
        ModuleStatus::Completed,
        "A's change carries a credential"
    );
    database
        .set_module_enabled("secrets", false)
        .expect("disable the module");
    database
        .set_module_enabled("secrets", true)
        .expect("enable the module");
    database.run_analysis(&fixture.b.id).expect("run B");

    let a = candidate_module(&database, &fixture.a.id, ModuleId::Secrets);
    assert_eq!(
        a.candidate.status,
        ModuleStatus::Stale,
        "A's own judgement is what the disable invalidated, and no run since judged A"
    );
    let reason = a
        .candidate
        .reason
        .as_deref()
        .expect("a stale module states why");
    assert!(reason.contains("secrets"), "{reason}");
    assert!(reason.contains("disabled"), "{reason}");
    assert_eq!(
        a.repository.status,
        ModuleStatus::Completed,
        "the repository's newest judgement is B's, and it is stated beside A's verdict instead \
         of in place of it"
    );

    let b = candidate_module(&database, &fixture.b.id, ModuleId::Secrets);
    assert_eq!(b.candidate.status, ModuleStatus::Completed);
    assert_eq!(b.repository.status, ModuleStatus::Completed);
}

#[test]
fn a_candidate_nothing_judged_holds_no_completed_run_of_its_own() {
    let fixture = two_candidates();
    let mut database = Database::open(fixture.repo()).expect("open store");
    database.run_analysis(&fixture.b.id).expect("run B");

    // A third candidate from the same base that no run judged, opened while the run's
    // candidate is still open.
    let base = git(fixture.repo(), &["rev-parse", "HEAD~1"])
        .trim()
        .to_owned();
    git(fixture.repo(), &["checkout", "-q", "-b", "feat/c"]);
    write(
        fixture.repo(),
        "lib.ts",
        "export function value() { return 7; }\n",
    );
    commit(fixture.repo(), "an unjudged change");
    let unjudged = database
        .open_candidate(
            fixture.repo(),
            &OpenCandidate {
                base: &base,
                branch: Some("feat/c"),
                intent: None,
            },
        )
        .expect("open the third candidate");

    let c = candidate_module(&database, &unjudged.id, ModuleId::Secrets);
    assert_eq!(
        c.candidate.status,
        ModuleStatus::Unsupported,
        "no run judged this candidate, so no completed run is claimed for it"
    );
    let reason = c
        .candidate
        .reason
        .as_deref()
        .expect("an unsupported module states why");
    assert!(reason.contains("this candidate"), "{reason}");
    assert_eq!(
        c.repository.status,
        ModuleStatus::Completed,
        "the repository's own result is what B recorded, stated beside nothing of C's"
    );
}

#[test]
fn a_failed_result_stays_visible_without_becoming_the_candidates_verdict() {
    let fixture = two_candidates();
    let mut database = Database::open(fixture.repo()).expect("open store");
    database
        .record_analysis_result(
            "secrets",
            "failed",
            Some("the committed-tree reader failed"),
        )
        .expect("record a failed result");

    // A failed run records no judgement, so nothing attributes it to B. It is still the
    // repository's result and stays visible beside B's verdict instead of vanishing (S2,
    // D1).
    let b = candidate_module(&database, &fixture.b.id, ModuleId::Secrets);
    assert_eq!(b.candidate.status, ModuleStatus::Unsupported);
    let reason = b
        .candidate
        .reason
        .as_deref()
        .expect("an unsupported module states why");
    assert!(reason.contains("this candidate"), "{reason}");
    assert_eq!(b.repository.status, ModuleStatus::Failed);
    assert_eq!(
        b.repository.reason.as_deref(),
        Some("the committed-tree reader failed")
    );
}

#[test]
fn a_unit_that_predates_the_module_facts_is_stale_until_it_is_judged_again() {
    let fixture = fixture();
    let mut database = Database::open(fixture.repo()).expect("open store");
    let submission = CoverageSubmission {
        outcome: "inconclusive",
        evidence: &[],
        reason: None,
        missing: Some("the scan needs a credential rule set this build does not ship"),
        historical: false,
    };
    database
        .record_coverage(
            &fixture.candidate.id,
            "security/secret_exposure",
            &fixture.head,
            submission,
        )
        .expect("record a judgement of a module-owned check");
    assert_eq!(
        secret_exposure_unit(&database, &fixture.candidate.id).state,
        CoverageState::Current,
        "a judgement that recorded the module version it was made under reads as before"
    );
    let path = database.path().to_path_buf();

    // A store upgraded from schema fifteen holds the unit without the module facts this
    // version keeps there: the row is exactly what a judgement made before them holds.
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    connection
        .execute_batch(
            "UPDATE coverage_units SET module_version = NULL
              WHERE check_id = 'security/secret_exposure';",
        )
        .expect("drop the recorded module facts");
    drop(connection);

    let unit = secret_exposure_unit(&database, &fixture.candidate.id);
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "a unit that predates the module facts is not a current judgement: {:?}",
        unit.staleness
    );
    match unit.staleness.as_ref().expect("a stale unit states why") {
        Staleness::ModuleUntracked { module } => assert_eq!(module, "secrets"),
        other => panic!("the unit is stale because it predates the facts, not {other:?}"),
    }
    let message = unit.staleness.as_ref().expect("stale").message();
    assert!(message.contains("predates"), "{message}");
    assert!(message.contains("secrets"), "{message}");

    // The next judgement of the unit records the facts again and stands.
    database
        .record_coverage(
            &fixture.candidate.id,
            "security/secret_exposure",
            &fixture.head,
            submission,
        )
        .expect("judge the check again");
    assert_eq!(
        secret_exposure_unit(&database, &fixture.candidate.id).state,
        CoverageState::Current,
        "a later judgement records the module facts and stands"
    );
}

/// Rewind a store this build just wrote to the shape an earlier build of the same
/// schema version left behind.
///
/// Schema sixteen was written in place while it was unmerged, so a store created by an
/// earlier build advertises sixteen and lacks the module columns this build adds to
/// `coverage_units`, and — since seventeen is a later version — it lacks
/// `analysis_modules.network` too. That build is not in this tree, so the rewind is the
/// store this build just wrote with exactly those parts taken back out. The column cannot
/// be dropped from the table the CHECK constraint names, so the table is rebuilt in its
/// sixteen shape and the rows are moved across.
fn rewind_to_an_earlier_build_of_sixteen(path: &Path) {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .execute_batch(
            "ALTER TABLE analysis_modules RENAME TO analysis_modules_seventeen;
             CREATE TABLE analysis_modules (
                 repository_id INTEGER NOT NULL REFERENCES repositories (id),
                 module_id TEXT NOT NULL CHECK (module_id IN (
                     'secrets', 'dependencies', 'rules', 'documentation', 'tests'
                 )),
                 enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
                 version INTEGER NOT NULL,
                 last_status TEXT CHECK (last_status IS NULL OR last_status IN (
                     'completed', 'skipped', 'unsupported', 'failed', 'stale'
                 )),
                 last_reason TEXT,
                 updated_at TEXT NOT NULL,
                 PRIMARY KEY (repository_id, module_id)
             );
             INSERT INTO analysis_modules
                 (repository_id, module_id, enabled, version, last_status, last_reason,
                  updated_at)
                 SELECT repository_id, module_id, enabled, version, last_status,
                        last_reason, updated_at
                   FROM analysis_modules_seventeen;
             DROP TABLE analysis_modules_seventeen;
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
             PRAGMA user_version = 16;",
        )
        .expect("rewind the store to the shape an earlier build wrote");
}

/// Rewind a store this build just wrote to the one the previous version left behind.
fn rewind_to_schema_fifteen(path: &Path) {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .execute_batch(
            "DROP TABLE analysis_modules;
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
             PRAGMA user_version = 15;",
        )
        .expect("rewind the schema to version fifteen");
}

#[test]
fn a_store_from_an_earlier_build_of_sixteen_is_refused_at_open_with_the_remedy() {
    let fixture = fixture();
    let path = {
        let database = Database::open(fixture.repo()).expect("open store");
        database.path().to_path_buf()
    };
    rewind_to_an_earlier_build_of_sixteen(&path);
    assert_eq!(
        schema_version(&path),
        16,
        "the fixture is what an earlier build of schema sixteen advertises"
    );

    // The refusal is the store's own, raised while it opens: no command's query runs,
    // so no SQL failure is what a later reader has to interpret.
    let error = match Database::open(fixture.repo()) {
        Ok(_) => panic!("a store missing a column this build reads opened"),
        Err(error) => error,
    };
    let (missing, version, named) = match &error {
        Error::SchemaShape {
            missing,
            version,
            path,
        } => (missing.clone(), *version, path.clone()),
        other => panic!("the refusal is the store's shape, not {other:?}"),
    };
    assert_eq!(
        missing, "coverage_units.module_version",
        "the missing column is named as the table and column a reader has to find"
    );
    assert_eq!(
        version, 16,
        "the version the store claims is named, not the version this build writes"
    );
    assert_eq!(named, path, "the store that has to be recreated is named");

    let message = error.to_string();
    assert!(
        message.contains("coverage_units.module_version"),
        "the message names the missing column: {message}"
    );
    assert!(
        message.contains("schema version 16"),
        "the message names the version the store claims: {message}"
    );
    assert!(
        message.contains("recreated"),
        "the message states the remedy: {message}"
    );
    assert!(
        message.contains("deleting"),
        "the remedy says what recreating means: {message}"
    );
    assert!(
        message.contains("derived"),
        "the remedy says why deleting it loses nothing the repository cannot rebuild: {message}"
    );

    // The refusal wrote nothing: the store still claims sixteen and still lacks the
    // column, so a second attempt reports the same thing instead of a half-upgrade.
    assert_eq!(
        schema_version(&path),
        16,
        "the refusal rolled the ladder back, so the store still records sixteen"
    );
    assert!(
        matches!(
            Database::open(fixture.repo()),
            Err(Error::SchemaShape { .. })
        ),
        "a second open is refused the same way"
    );
}

#[test]
fn a_fresh_store_and_a_schema_fifteen_store_still_open_and_read_coverage() {
    let fresh = fixture();
    let database = Database::open(fresh.repo()).expect("a fresh store opens");
    assert_eq!(schema_version(database.path()), 19);
    assert!(
        database
            .coverage_state(&fresh.candidate.id)
            .expect("read a fresh candidate's coverage")
            .is_empty(),
        "a fresh store carries no judgement yet"
    );
    drop(database);

    // A store from the previous version upgrades in place, and the shape check has to
    // leave that path alone.
    let fixture = fixture();
    let mut database = Database::open(fixture.repo()).expect("open store");
    database
        .record_coverage(
            &fixture.candidate.id,
            "resilience/slo_compliance",
            &fixture.head,
            CoverageSubmission {
                outcome: "inconclusive",
                evidence: &[],
                reason: None,
                missing: Some("the repository declares no SLO definition"),
                historical: false,
            },
        )
        .expect("record one judgement");
    let path = database.path().to_path_buf();
    drop(database);
    rewind_to_schema_fifteen(&path);
    assert_eq!(schema_version(&path), 15, "the fixture is schema fifteen");

    let database = Database::open(fixture.repo()).expect("a schema fifteen store opens");
    assert_eq!(
        schema_version(&path),
        19,
        "the store is upgraded in place through nineteen"
    );
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the upgraded store's coverage");
    assert_eq!(
        units.len(),
        1,
        "the judgement the fifteen store held is read"
    );
    assert_eq!(units[0].judgement.check, "resilience/slo_compliance");
}

// ---------------------------------------------------------------------------
// The dependencies module: S6, D4 and D6.
// ---------------------------------------------------------------------------

use std::time::SystemTime;

use reviewgraph_core::native::dependencies::{CACHE_FILE, MAX_AGE_DAYS, day_text, utc_day_number};
use reviewgraph_storage::store_directory;

/// A `Cargo.lock` whose resolved `openssl` is `version`.
fn cargo_lock(version: &str) -> String {
    format!(
        "# This file is automatically @generated by Cargo.\n\
         version = 3\n\
         \n\
         [[package]]\n\
         name = \"app\"\n\
         version = \"0.1.0\"\n\
         \n\
         [[package]]\n\
         name = \"openssl\"\n\
         version = \"{version}\"\n"
    )
}

/// One cargo advisory for `openssl` at `version`, in the documented cache schema.
fn openssl_advisory(version: &str) -> String {
    format!(
        "{{\"ecosystem\": \"cargo\", \"package\": \"openssl\", \"id\": \"RUSTSEC-2023-0071\", \
         \"severity\": \"medium\", \"published\": \"2023-11-01\", \"affected\": [\"{version}\"]}}"
    )
}

/// The advisory cache path of one fixture's store.
fn cache_of(fixture: &Fixture) -> std::path::PathBuf {
    store_directory(fixture.repo())
        .expect("resolve the store directory")
        .join(CACHE_FILE)
}

/// Write an advisory cache the engine reads on `fetched_at`.
fn write_cache(fixture: &Fixture, fetched_at: &str, advisories: &str) {
    let path = cache_of(fixture);
    fs::create_dir_all(path.parent().expect("the store directory")).expect("create the store dir");
    fs::write(
        &path,
        format!("{{\"fetched_at\": \"{fetched_at}\", \"advisories\": [{advisories}]}}"),
    )
    .expect("write the advisory cache");
}

/// The UTC date a cache filled today would state.
fn today() -> String {
    day_text(utc_day_number(SystemTime::now()))
}

/// A repository whose change moves `Cargo.toml` and `Cargo.lock`.
fn cargo_change(version: &str) -> Fixture {
    repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
            ),
            ("Cargo.lock", &cargo_lock(version)),
        ],
    )
}

#[test]
fn the_dependencies_module_matches_a_locked_version_and_stores_a_proposed_finding() {
    let fixture = cargo_change("0.10.55");
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Completed);
    assert_eq!(dependencies.module.version, 3);
    assert_eq!(dependencies.commit, fixture.head);
    let scan = dependencies
        .scan
        .as_ref()
        .expect("a completed run states what it read");
    assert_eq!(
        (scan.files_read, scan.config_files, scan.source_files),
        (2, 2, 0),
        "the manifest and the lockfile are both configuration paths"
    );
    assert_eq!((scan.findings, scan.new_findings), (1, 1));
    let reason = dependencies
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    for expected in [
        "read 1 manifest(s) and 1 lockfile(s)",
        "checked 2 resolved package(s)",
        "1 advisory hit(s), 1 new",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }
    assert!(
        reason.contains(&today()),
        "the reason states the cache date: {reason}"
    );

    assert_eq!(dependencies.findings.len(), 1);
    let finding = &dependencies.findings[0];
    assert_eq!(finding.rule, "RUSTSEC-2023-0071");
    assert_eq!(finding.path, "Cargo.lock");
    assert_eq!((finding.line_start, finding.line_end), (9, 10));
    assert_eq!(finding.identifier, "openssl@0.10.55");
    assert_eq!(finding.severity, "medium");
    assert!(finding.new);

    // D2: a native finding is `proposed`, so it never skips the challenge.
    let rows = finding_rows(&path);
    assert_eq!(
        rows.len(),
        1,
        "one finding for the one advisory hit: {rows:?}"
    );
    let (key, title, detail, status, first_seen) = &rows[0];
    assert_eq!(status, "proposed", "{key}");
    assert_eq!(first_seen, &fixture.head, "{key}");
    assert!(title.contains("openssl@0.10.55"), "{title}");
    for line in [
        "origin: native",
        "module: dependencies version 3",
        "rule_set: 3",
        "ecosystem: cargo",
        "package: openssl",
        "version: 0.10.55",
        "advisory: RUSTSEC-2023-0071",
        "severity: medium",
        "published: 2023-11-01",
        "path: Cargo.lock",
        "lines: 9-10",
    ] {
        assert!(detail.contains(line), "`{detail}` carries `{line}`");
    }

    // D1: the module's judgement is a coverage unit, through the same gate.
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    let unit = units
        .iter()
        .find(|unit| unit.judgement.check == "security/dependency_risk")
        .expect("the module judged its own check");
    assert_eq!(
        unit.judgement.outcome.map(|outcome| outcome.as_str()),
        Some("failed")
    );
    assert_eq!(unit.judgement.evidence, ["assets-and-config".to_owned()]);
    assert_eq!(unit.state, CoverageState::Current);
    assert_eq!(unit.judgement.module_version, Some(3));
    assert_eq!(
        dependencies
            .module
            .judgements
            .iter()
            .map(|judgement| (judgement.check.as_str(), judgement.outcome.as_str()))
            .collect::<Vec<_>>(),
        [("security/dependency_risk", "failed")]
    );

    let reported = database
        .analysis()
        .expect("read the module results")
        .into_iter()
        .find(|result| result.module == ModuleId::Dependencies)
        .expect("the dependencies module is reported");
    assert_eq!(reported.status, ModuleStatus::Completed);
}

#[test]
fn a_fresh_cache_with_no_matching_entry_completes_and_stores_no_finding() {
    let fixture = cargo_change("0.10.55");
    write_cache(
        &fixture,
        &today(),
        "{\"ecosystem\": \"npm\", \"package\": \"left-pad\", \"id\": \"GHSA-0000\", \
         \"severity\": \"high\", \"published\": \"2021-01-01\", \"affected\": [\"1.0.0\"]}",
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(
        dependencies.module.status,
        ModuleStatus::Completed,
        "a fresh cache with no match is a completed run, never stale: {dependencies:?}"
    );
    assert!(dependencies.findings.is_empty());
    assert_eq!(
        dependencies.scan.as_ref().map(|scan| scan.findings),
        Some(0)
    );
    let reason = dependencies
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(reason.contains("0 advisory hit(s), 0 new"), "{reason}");
    assert!(
        finding_rows(&path).is_empty(),
        "nothing was found, so nothing is stored"
    );

    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    let unit = units
        .iter()
        .find(|unit| unit.judgement.check == "security/dependency_risk")
        .expect("the clean check is judged, not left unreviewed");
    assert_eq!(
        unit.judgement.outcome.map(|outcome| outcome.as_str()),
        Some("passed")
    );
    assert_eq!(unit.state, CoverageState::Current);
}

#[test]
fn an_absent_advisory_cache_reports_stale_and_names_the_path_it_looked_for() {
    let fixture = cargo_change("0.10.55");
    let mut database = Database::open(fixture.repo()).expect("open store");

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("an absent cache is a stated result, not a runtime failure");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(
        dependencies.module.status,
        ModuleStatus::Stale,
        "an absent cache is never a silent pass (S6): {dependencies:?}"
    );
    let reason = dependencies
        .module
        .reason
        .as_deref()
        .expect("a stale module states why");
    assert!(
        reason.contains(&cache_of(&fixture).display().to_string()),
        "the reason names the path it looked for: {reason}"
    );
    assert!(reason.contains("absent"), "{reason}");
    assert!(
        dependencies.findings.is_empty(),
        "nothing was checked, so nothing is claimed"
    );
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    assert!(
        units
            .iter()
            .all(|unit| unit.judgement.check != "security/dependency_risk"),
        "the check stays unreviewed: {units:?}"
    );
}

#[test]
fn a_cache_older_than_the_age_limit_reports_stale_and_states_its_age() {
    let fixture = cargo_change("0.10.55");
    let fetched = day_text(utc_day_number(SystemTime::now()) - (MAX_AGE_DAYS + 15));
    write_cache(&fixture, &fetched, &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("an aged cache is a stated result");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Stale);
    let reason = dependencies
        .module
        .reason
        .as_deref()
        .expect("a stale module states why");
    assert!(
        reason.contains(&format!("{} day(s) ago", MAX_AGE_DAYS + 15)),
        "the reason names the age: {reason}"
    );
    assert!(
        reason.contains(&fetched),
        "the reason names the date: {reason}"
    );
    assert!(
        reason.contains(&MAX_AGE_DAYS.to_string()),
        "the reason names the limit: {reason}"
    );
    assert!(dependencies.findings.is_empty());
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units");
    assert!(
        units
            .iter()
            .all(|unit| unit.judgement.check != "security/dependency_risk"),
        "an aged cache leaves the check unreviewed: {units:?}"
    );
}

#[test]
fn a_change_with_no_dependency_file_reports_unsupported_and_names_what_it_reads() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[("lib.ts", "export function value() { return 3; }\n")],
    );
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Unsupported);
    let reason = dependencies
        .module
        .reason
        .as_deref()
        .expect("an unsupported module states why");
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        "package.json",
        "package-lock.json",
    ] {
        assert!(
            reason.contains(file),
            "the reason names the file it reads: `{reason}` is missing `{file}`"
        );
    }
    assert!(
        units_of(&database, &fixture)
            .iter()
            .all(|unit| unit.judgement.check != "security/dependency_risk"),
        "nothing was checked, so the check stays unreviewed"
    );

    // A manifest alone names requirements, never a resolved version, so it cannot
    // answer for one either.
    let manifest_only = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = { openssl = \"0.10.55\" }\n",
        )],
    );
    write_cache(&manifest_only, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(manifest_only.repo()).expect("open store");
    let runs = database
        .run_analysis(&manifest_only.candidate.id)
        .expect("run the analysis");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Unsupported);
    let reason = dependencies
        .module
        .reason
        .as_deref()
        .expect("an unsupported module states why");
    assert!(reason.contains("1 manifest(s)"), "{reason}");
    assert!(reason.contains("no resolved version"), "{reason}");
    assert!(dependencies.findings.is_empty());
}

#[test]
fn an_unreadable_lockfile_states_the_reason_it_could_not_be_read() {
    // A refusal that names only the path leaves a person guessing which of the many
    // ways a lockfile can be malformed this build tripped over. The cause travels in
    // the same place an unsupported dependency run states why.
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            ("lib.ts", "export function value() { return 3; }\n"),
            (
                "package-lock.json",
                "{\"lockfileVersion\": 3, \"packages\": {}, \"packages\": {}}\n",
            ),
        ],
    );
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("an unreadable lockfile is a stated result, not a runtime failure");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Unsupported);
    let reason = dependencies
        .module
        .reason
        .as_deref()
        .expect("an unsupported module states why");
    assert!(
        reason.contains("package-lock.json"),
        "the reason names the path: {reason}"
    );
    assert!(
        reason.contains("`packages`") && reason.contains("twice"),
        "the reason names the key it refused and why: {reason}"
    );
    assert!(dependencies.findings.is_empty());
}

/// D: a lockfile this build cannot read states nothing about the change, so the module
/// reports `unsupported` with the path named. Reading it as a lockfile with no packages
/// would be a clean pass on a file nobody understood.
#[test]
fn a_lockfile_this_build_cannot_read_is_unsupported_and_never_a_clean_pass() {
    for (path, contents) in [
        ("Cargo.lock", ""),
        ("Cargo.lock", "version = 3\n"),
        (
            "Cargo.lock",
            "[[package]]\nname = \"open\\\"ssl\"\nversion = \"0.10.55\"\n",
        ),
        (
            "package-lock.json",
            "{\"lockfileVersion\": 3, \"packages\": []}",
        ),
    ] {
        let fixture = repository(
            &[("lib.ts", "export function value() { return 1; }\n")],
            &[
                ("lib.ts", "export function value() { return 3; }\n"),
                (path, contents),
            ],
        );
        write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
        let mut database = Database::open(fixture.repo()).expect("open store");
        let runs = database
            .run_analysis(&fixture.candidate.id)
            .expect("an unreadable lockfile is a stated result, not a runtime failure");
        let dependencies = run_of(&runs, ModuleId::Dependencies);
        assert_eq!(
            dependencies.module.status,
            ModuleStatus::Unsupported,
            "`{path}` with `{contents}` is no lockfile this build understands: {dependencies:?}"
        );
        let reason = dependencies
            .module
            .reason
            .as_deref()
            .expect("an unsupported module states why");
        assert!(
            reason.contains(path),
            "the reason names the path it could not read: {reason}"
        );
        assert!(dependencies.findings.is_empty());
        assert!(
            units_of(&database, &fixture)
                .iter()
                .all(|unit| unit.judgement.check != "security/dependency_risk"),
            "no judgement is recorded for a lockfile nobody read"
        );
    }
}

/// The `security/dependency_risk` unit one fixture's candidate holds.
fn dependency_unit(
    database: &Database,
    fixture: &Fixture,
) -> Option<reviewgraph_storage::CoverageUnit> {
    units_of(database, fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == "security/dependency_risk")
}

/// A `Cargo.toml` that moves the manifest without moving the resolved lockfile.
const MOVED_MANIFEST: &str =
    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nopenssl = \"0.10.55\"\n";

/// A: a rerun at a new head re-finds the hit this candidate already reported, so it
/// judges it again and the unit describes the pinned head. The finding is not
/// duplicated, and a rescan of the unchanged head still writes nothing.
#[test]
fn a_rescan_at_a_new_head_re_judges_the_hit_its_own_scan_re_found() {
    let fixture = cargo_change("0.10.55");
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(
        run_of(&runs, ModuleId::Dependencies).module.status,
        ModuleStatus::Completed
    );
    assert_eq!(finding_rows(&path).len(), 1);
    let unit = dependency_unit(&database, &fixture).expect("the module judged its own check");
    assert_eq!(unit.state, CoverageState::Current);
    assert_eq!(unit.judgement.judged_commit, fixture.head);

    // The branch moves on: the manifest changes and the lockfile, with its hit, does
    // not. The judgement no longer describes the pinned head.
    let moved = commit_changes(
        fixture.repo(),
        &[Change::Text("Cargo.toml", MOVED_MANIFEST)],
    );
    assert_ne!(moved, fixture.head);
    assert_eq!(
        dependency_unit(&database, &fixture).map(|unit| unit.state),
        Some(CoverageState::Stale),
        "the manifest move invalidates the judgement"
    );

    // The rerun re-finds the same hit in its own scan, so it judges it again: the
    // finding is this candidate's own and still open, and this scan produced its key.
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("the rerun judges the hit it re-found");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Completed);
    assert_eq!(
        dependencies.module.judgements.len(),
        1,
        "the rerun records a judgement: {dependencies:?}"
    );
    assert_eq!(dependencies.module.judgements[0].outcome.as_str(), "failed");
    assert_eq!(
        dependencies
            .findings
            .iter()
            .map(|finding| (finding.identifier.as_str(), finding.new))
            .collect::<Vec<_>>(),
        [("openssl@0.10.55", false)],
        "the hit is re-found, not recorded again"
    );
    let rows = finding_rows(&path);
    assert_eq!(rows.len(), 1, "no duplicate finding: {rows:?}");
    assert_eq!(
        rows[0].4, fixture.head,
        "the finding keeps the commit that first saw it"
    );

    let unit = dependency_unit(&database, &fixture).expect("the module judged its own check");
    assert_eq!(
        unit.judgement.outcome.map(|outcome| outcome.as_str()),
        Some("failed")
    );
    assert_eq!(unit.judgement.judged_commit, moved);
    assert_eq!(
        unit.state,
        CoverageState::Current,
        "the fresh judgement describes the pinned head: {:?}",
        unit.staleness
    );
    let reported = database
        .analysis()
        .expect("read the module results")
        .into_iter()
        .find(|result| result.module == ModuleId::Dependencies)
        .expect("the dependencies module is reported");
    assert_eq!(reported.status, ModuleStatus::Completed);

    // A rescan of the same, unchanged head is the same judgement again, so it writes
    // nothing: no unit row, no history row and no finding.
    let history = count(&path, "coverage_history");
    let units = units_of(&database, &fixture).len();
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("rescan the unchanged head");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Completed);
    assert_eq!(
        dependencies.scan.as_ref().map(|scan| scan.new_findings),
        Some(0)
    );
    assert!(
        !dependencies.module.judgements.is_empty(),
        "the stored judgement is the one the run states"
    );
    assert_eq!(count(&path, "coverage_history"), history, "no history row");
    assert_eq!(units_of(&database, &fixture).len(), units, "no new unit");
    assert_eq!(finding_rows(&path).len(), 1, "no new finding");
}

/// A: the weaker rule is a property of a native scan, stated explicitly and reachable
/// only through it. A reviewer's failure still has to rest on a finding first seen at the
/// judged commit, and a native judgement cannot rest on a key its own scan did not produce,
/// nor on a finding this candidate no longer holds open.
#[test]
fn only_a_native_scan_may_rest_on_the_hit_it_re_found() {
    let fixture = cargo_change("0.10.55");
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let key = finding_rows(&path)[0].0.clone();
    let moved = commit_changes(
        fixture.repo(),
        &[Change::Text("Cargo.toml", MOVED_MANIFEST)],
    );
    let check = "security/dependency_risk";
    let submission = CoverageSubmission {
        outcome: "failed",
        evidence: &["assets-and-config"],
        reason: None,
        missing: None,
        historical: false,
    };
    let history = count(&path, "coverage_history");

    // A reviewer's failure at the new head rests on no finding first seen there.
    let refused = database
        .record_coverage(&fixture.candidate.id, check, &moved, submission)
        .expect_err("a reviewer's failure keeps the stricter rule");
    assert!(
        matches!(refused, Error::CoverageRefused { .. }),
        "{refused:?}"
    );

    // A native judgement may not rest on a key its own scan did not produce.
    let foreign = ["native:dependencies:no-scan-produced-this".to_owned()];
    let refused = database
        .record_native_coverage(&fixture.candidate.id, check, &moved, submission, &foreign)
        .expect_err("a key no scan produced is no contact");
    assert!(
        matches!(refused, Error::CoverageRefused { .. }),
        "{refused:?}"
    );

    // Nor on a finding this candidate no longer holds open.
    resolve_finding(&path, &key);
    let keys = [key.clone()];
    let refused = database
        .record_native_coverage(&fixture.candidate.id, check, &moved, submission, &keys)
        .expect_err("a resolved finding is not presence");
    assert!(
        matches!(refused, Error::CoverageRefused { .. }),
        "{refused:?}"
    );
    assert_eq!(
        count(&path, "coverage_history"),
        history,
        "every refusal writes nothing"
    );

    // The one support the native path accepts: an open finding whose key this candidate
    // holds and the scan produced.
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    connection
        .execute(
            "UPDATE findings SET state = 'open' WHERE deduplication_key = ?1",
            [&key],
        )
        .expect("reopen the finding");
    drop(connection);
    let recorded = database
        .record_native_coverage(&fixture.candidate.id, check, &moved, submission, &keys)
        .expect("the scan re-found the hit its judgement rests on");
    assert!(!recorded.duplicate);
    assert_eq!(recorded.judgement.judged_commit, moved);
    assert_eq!(recorded.state, CoverageState::Current);
}

/// The `security/secret_exposure` unit one fixture's candidate holds.
fn secret_unit(
    database: &Database,
    fixture: &Fixture,
) -> Option<reviewgraph_storage::CoverageUnit> {
    units_of(database, fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == "security/secret_exposure")
}

/// Every stored finding whose deduplication key one module minted.
fn findings_of(path: &Path, module: &str) -> Vec<(String, String, String, String, String)> {
    let prefix = format!("native:{module}:");
    finding_rows(path)
        .into_iter()
        .filter(|row| row.0.starts_with(&prefix))
        .collect()
}

/// Put one stored finding back to `open`, which is what a later challenge leaves.
fn reopen_finding(path: &Path, key: &str) {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .execute(
            "UPDATE findings SET state = 'open' WHERE deduplication_key = ?1",
            [key],
        )
        .expect("reopen the finding");
}

/// A: the defect the second round of independent verification found. A dependency hit is
/// resolved; a manifest edit alone leaves the module stale and saying it judges nothing;
/// then a commit adds only a credential, whose finding is first seen at the new head. That
/// finding belongs to the secrets module and this module's own scan re-found only its
/// resolved hit, so the dependencies module must not become current off it.
#[test]
fn a_native_judgement_never_rests_on_another_modules_finding() {
    let fixture = cargo_change("0.10.55");
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let dependency_key = findings_of(&path, "dependencies")
        .first()
        .map(|row| row.0.clone())
        .expect("the advisory hit is a dependency finding");
    assert_eq!(findings_of(&path, "dependencies").len(), 1);
    assert_eq!(findings_of(&path, "secrets").len(), 0);
    let unit = dependency_unit(&database, &fixture).expect("the module judged its own check");
    assert_eq!(
        unit.judgement.outcome.map(|outcome| outcome.as_str()),
        Some("failed")
    );
    assert_eq!(unit.state, CoverageState::Current);

    // A reviewer resolves the hit this candidate holds.
    resolve_finding(&path, &dependency_key);

    // A manifest edit alone: the scan re-finds the resolved hit, so the module judges
    // nothing and its earlier judgement no longer describes the pinned head.
    let manifest_only = commit_changes(
        fixture.repo(),
        &[Change::Text("Cargo.toml", MOVED_MANIFEST)],
    );
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Completed);
    let reason = dependencies
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(reason.contains("judges nothing"), "{reason}");
    assert!(
        dependencies.module.judgements.is_empty(),
        "a resolved hit leaves nothing to judge: {:?}",
        dependencies.module.judgements
    );
    let unit = dependency_unit(&database, &fixture).expect("the unit is still there");
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "no judgement describes it"
    );
    assert_eq!(unit.judgement.judged_commit, fixture.head);

    // Then a commit that adds only a credential. Its finding is first seen at the new
    // head, and it is the secrets module's: it is no contact for the dependencies
    // module's own check, which re-finds only the resolved hit.
    let credential = commit_changes(
        fixture.repo(),
        &[Change::Text("config/prod.env", &env_file())],
    );
    assert_ne!(credential, manifest_only);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Completed);
    let reason = dependencies
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("judges nothing"),
        "another module's hit is not this module's contact: {reason}"
    );
    assert!(
        dependencies.module.judgements.is_empty(),
        "no judgement may rest on a sibling module's finding: {:?}",
        dependencies.module.judgements
    );
    let unit = dependency_unit(&database, &fixture).expect("the unit is still there");
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "the credential commit judges nothing about this check: {:?}",
        unit.staleness
    );
    assert_eq!(
        unit.judgement.judged_commit, fixture.head,
        "the module recorded no judgement at the credential commit"
    );
    assert_eq!(
        findings_of(&path, "dependencies").len(),
        1,
        "no new dependency finding: {:?}",
        finding_rows(&path)
    );
    let reported = database
        .analysis()
        .expect("read the module results")
        .into_iter()
        .find(|result| result.module == ModuleId::Dependencies)
        .expect("the dependencies module is reported");
    assert_eq!(
        reported.status,
        ModuleStatus::Stale,
        "the module reports what its only judgement says: {reported:?}"
    );

    // The honest positive: the hit is open again and this module's own scan re-finds it at
    // the pinned head, so the judgement is renewed there.
    reopen_finding(&path, &dependency_key);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("the rerun judges the hit its own scan re-found");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(
        dependencies.module.judgements.len(),
        1,
        "the rerun records a judgement: {dependencies:?}"
    );
    assert_eq!(dependencies.module.judgements[0].outcome.as_str(), "failed");
    let unit = dependency_unit(&database, &fixture).expect("the module judged again");
    assert_eq!(unit.judgement.judged_commit, credential);
    assert_eq!(unit.state, CoverageState::Current);
}

/// A: the same scenario with the modules swapped. The credential is judged first and
/// resolved, a source edit leaves the module judging nothing, and then a commit adds only
/// a dependency advisory. The credentials module must not become current off the
/// dependencies module's finding. The dependencies module records its advisory after the
/// credentials module in one pass, so the next pass at the same head is where the sibling
/// finding is visible.
#[test]
fn a_native_judgement_never_rests_on_a_sibling_modules_finding_the_other_way_round() {
    let fixture = repository_of(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            Change::Text("lib.ts", "export function value() { return 3; }\n"),
            Change::Text("config/prod.env", &env_file()),
        ],
    );
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let secret_key = findings_of(&path, "secrets")
        .first()
        .map(|row| row.0.clone())
        .expect("the credential is a secrets finding");
    assert_eq!(findings_of(&path, "secrets").len(), 1);
    let unit = secret_unit(&database, &fixture).expect("the module judged its own check");
    assert_eq!(
        unit.judgement.outcome.map(|outcome| outcome.as_str()),
        Some("failed")
    );
    assert_eq!(unit.state, CoverageState::Current);

    resolve_finding(&path, &secret_key);

    // A source edit alone: the credential is re-found, the finding is resolved, so the
    // module judges nothing and its judgement no longer describes the pinned head.
    let source_only = commit_changes(
        fixture.repo(),
        &[Change::Text(
            "lib.ts",
            "export function value() { return 5; }\n",
        )],
    );
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Completed);
    let reason = secrets
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(reason.contains("judges nothing"), "{reason}");
    assert!(secrets.module.judgements.is_empty());
    let unit = secret_unit(&database, &fixture).expect("the unit is still there");
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "no judgement describes it"
    );
    assert_eq!(unit.judgement.judged_commit, fixture.head);

    // Then a commit that adds only a dependency advisory. The dependencies module runs
    // after this one in the same pass, so on this pass the advisory finding does not
    // exist yet.
    let advisory = commit_changes(
        fixture.repo(),
        &[
            Change::Text(
                "Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
            ),
            Change::Text("Cargo.lock", &cargo_lock("0.10.55")),
        ],
    );
    assert_ne!(advisory, source_only);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Completed);
    let rows = findings_of(&path, "dependencies");
    assert_eq!(rows.len(), 1, "the advisory is a dependency finding");
    assert_eq!(
        rows[0].4, advisory,
        "the sibling finding is first seen at the head this module is judging"
    );

    // The next pass at the same head sees the sibling finding that pass recorded. It is
    // open and first seen at the judged commit, and it is still not this module's contact.
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(secrets.module.status, ModuleStatus::Completed);
    let reason = secrets
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("judges nothing"),
        "another module's hit is not this module's contact: {reason}"
    );
    assert!(
        secrets.module.judgements.is_empty(),
        "no judgement may rest on a sibling module's finding: {:?}",
        secrets.module.judgements
    );
    let unit = secret_unit(&database, &fixture).expect("the unit is still there");
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "the advisory commit judges nothing about this check: {:?}",
        unit.staleness
    );
    assert_eq!(
        unit.judgement.judged_commit, fixture.head,
        "the module recorded no judgement at the advisory commit"
    );
    assert_eq!(
        findings_of(&path, "secrets").len(),
        1,
        "no new secrets finding: {:?}",
        finding_rows(&path)
    );

    // The honest positive: the credential is open again and this module's own scan
    // re-finds it at the pinned head.
    reopen_finding(&path, &secret_key);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("the rerun judges the hit its own scan re-found");
    let secrets = run_of(&runs, ModuleId::Secrets);
    assert_eq!(
        secrets.module.judgements.len(),
        1,
        "the rerun records a judgement: {secrets:?}"
    );
    assert_eq!(secrets.module.judgements[0].outcome.as_str(), "failed");
    let unit = secret_unit(&database, &fixture).expect("the module judged again");
    assert_eq!(unit.judgement.judged_commit, advisory);
    assert_eq!(unit.state, CoverageState::Current);
}

/// A: the gate itself refuses a sibling module's finding, even when it is open and first
/// seen at the judged commit. The key a native module mints names the module, so the
/// attribution is mechanical rather than a convention the caller keeps.
#[test]
fn a_native_judgement_refuses_a_sibling_modules_key_at_the_gate() {
    let fixture = repository_of(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            Change::Text(
                "Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
            ),
            Change::Text("Cargo.lock", &cargo_lock("0.10.55")),
            Change::Text("config/prod.env", &env_file()),
        ],
    );
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let dependency_key = findings_of(&path, "dependencies")
        .first()
        .map(|row| row.0.clone())
        .expect("the advisory hit is a dependency finding");
    let secret_key = findings_of(&path, "secrets")
        .first()
        .map(|row| row.0.clone())
        .expect("the credential is a secrets finding");
    let submission = CoverageSubmission {
        outcome: "failed",
        evidence: &["assets-and-config"],
        reason: None,
        missing: None,
        historical: false,
    };
    let history = count(&path, "coverage_history");

    // Both findings are open and first seen at the judged commit, so each is presence
    // under the old rule; attribution is what refuses them.
    let refused = database
        .record_native_coverage(
            &fixture.candidate.id,
            "security/dependency_risk",
            &fixture.head,
            submission,
            std::slice::from_ref(&secret_key),
        )
        .expect_err("a sibling module's hit is not this check's support");
    assert!(
        matches!(refused, Error::CoverageRefused { .. }),
        "{refused:?}"
    );
    let refused = database
        .record_native_coverage(
            &fixture.candidate.id,
            "security/secret_exposure",
            &fixture.head,
            submission,
            std::slice::from_ref(&dependency_key),
        )
        .expect_err("a sibling module's hit is not this check's support");
    assert!(
        matches!(refused, Error::CoverageRefused { .. }),
        "{refused:?}"
    );
    assert_eq!(
        count(&path, "coverage_history"),
        history,
        "every refusal writes nothing"
    );

    // The honest support still works: this module's own open hit, re-found by its scan.
    let recorded = database
        .record_native_coverage(
            &fixture.candidate.id,
            "security/dependency_risk",
            &fixture.head,
            submission,
            std::slice::from_ref(&dependency_key),
        )
        .expect("this module's own hit supports its own failure");
    assert_eq!(recorded.state, CoverageState::Current);
}

/// The coverage units of one fixture's candidate.
fn units_of(database: &Database, fixture: &Fixture) -> Vec<reviewgraph_storage::CoverageUnit> {
    database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage units")
}

#[test]
fn a_disabled_dependencies_module_reports_skipped_and_its_check_stays_unreviewed() {
    let fixture = cargo_change("0.10.55");
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    database
        .set_module_enabled("dependencies", false)
        .expect("disable the dependencies module");

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Skipped);
    let reason = dependencies
        .module
        .reason
        .as_deref()
        .expect("a skipped module states why");
    assert!(reason.contains("disabled"), "{reason}");
    assert!(dependencies.findings.is_empty());
    assert!(
        units_of(&database, &fixture)
            .iter()
            .all(|unit| unit.judgement.check != "security/dependency_risk"),
        "a disabled module records no judgement"
    );
    assert_eq!(
        recorded_result(database.path(), "dependencies"),
        (None, None),
        "a skipped module is not a module that ran"
    );
}

#[test]
fn a_manifest_or_lockfile_change_stales_the_dependencies_judgement() {
    for (path, moved) in [
        ("Cargo.lock", cargo_lock("0.10.56").as_str()),
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nopenssl = \"0.10.55\"\n",
        ),
    ] {
        let fixture = cargo_change("0.10.55");
        write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
        let mut database = Database::open(fixture.repo()).expect("open store");
        let runs = database
            .run_analysis(&fixture.candidate.id)
            .expect("run the analysis");
        assert_eq!(
            run_of(&runs, ModuleId::Dependencies).module.status,
            ModuleStatus::Completed,
            "`{path}`: the run judged the change it read"
        );
        assert_eq!(
            units_of(&database, &fixture)
                .iter()
                .find(|unit| unit.judgement.check == "security/dependency_risk")
                .expect("the module-owned check is reported")
                .state,
            CoverageState::Current,
            "`{path}`: the judgement describes the pinned head"
        );

        let moved_to = commit_changes(fixture.repo(), &[Change::Text(path, moved)]);
        assert_ne!(moved_to, fixture.head, "the fixture really committed");

        let units = units_of(&database, &fixture);
        let unit = units
            .iter()
            .find(|unit| unit.judgement.check == "security/dependency_risk")
            .expect("the module-owned check is reported");
        assert_eq!(
            unit.state,
            CoverageState::Stale,
            "`{path}`: the judgement no longer describes the pinned head"
        );
        let reason = unit
            .staleness
            .as_ref()
            .expect("a stale unit states why")
            .message();
        assert!(reason.contains(path), "`{path}`: {reason}");
        assert!(reason.contains("configuration"), "`{path}`: {reason}");

        let results = database.analysis().expect("read the module results");
        let dependencies = results
            .iter()
            .find(|result| result.module == ModuleId::Dependencies)
            .expect("the dependencies module is reported");
        assert_eq!(
            dependencies.status,
            ModuleStatus::Stale,
            "`{path}`: a module whose judgement moved reports stale: {dependencies:?}"
        );
        let reason = dependencies
            .reason
            .as_deref()
            .expect("a stale module states why");
        assert!(reason.contains(path), "`{path}`: {reason}");
    }
}

#[test]
fn a_rescan_at_the_same_head_adds_no_duplicate_finding() {
    let fixture = cargo_change("0.10.55");
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(finding_rows(&path).len(), 1);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("rescan the same commit");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Completed);
    assert_eq!(dependencies.findings.len(), 1);
    assert!(!dependencies.findings[0].new, "the store already held it");
    assert_eq!(
        dependencies.scan.as_ref().map(|scan| scan.new_findings),
        Some(0)
    );
    assert_eq!(finding_rows(&path).len(), 1, "a rescan adds no duplicate");
}

#[test]
fn the_dependency_scan_reads_the_pinned_commit_and_never_the_worktree() {
    let fixture = cargo_change("0.10.55");
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    // The worktree copy is upgraded; the pinned commit still resolves the vulnerable
    // version.
    write(fixture.repo(), "Cargo.lock", &cargo_lock("0.10.56"));
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(
        run_of(&runs, ModuleId::Dependencies).findings.len(),
        1,
        "the committed blob is read, not the dirty worktree"
    );

    // And a lockfile that only exists in the worktree is not read at all.
    let clean = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[("lib.ts", "export function value() { return 3; }\n")],
    );
    write_cache(&clean, &today(), &openssl_advisory("0.10.55"));
    write(clean.repo(), "Cargo.lock", &cargo_lock("0.10.55"));
    let mut database = Database::open(clean.repo()).expect("open the clean store");
    let runs = database
        .run_analysis(&clean.candidate.id)
        .expect("run the analysis");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert!(
        dependencies.findings.is_empty(),
        "an uncommitted lockfile is not part of the change"
    );
    assert_eq!(dependencies.module.status, ModuleStatus::Unsupported);
}

/// D7: a stale module invalidates the judgement it made earlier, and a later run that
/// can check again judges the check again. A cache that disappears must not leave the
/// dependency check passing from a judgement the engine can no longer reproduce.
#[test]
fn a_cache_that_goes_absent_invalidates_the_judgement_the_module_made() {
    let fixture = cargo_change("0.10.55");
    let cache = cache_of(&fixture);
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let mut database = Database::open(fixture.repo()).expect("open store");
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(
        units_of(&database, &fixture)
            .iter()
            .find(|unit| unit.judgement.check == "security/dependency_risk")
            .expect("the module-owned check is judged")
            .state,
        CoverageState::Current
    );

    fs::remove_file(&cache).expect("remove the cache");
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("rescan with no cache");
    assert_eq!(
        run_of(&runs, ModuleId::Dependencies).module.status,
        ModuleStatus::Stale
    );
    let units = units_of(&database, &fixture);
    let unit = units
        .iter()
        .find(|unit| unit.judgement.check == "security/dependency_risk")
        .expect("the module-owned check is reported");
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "the judgement no longer stands: {:?}",
        unit.staleness
    );
    let reason = unit
        .staleness
        .as_ref()
        .expect("a stale unit states why")
        .message();
    assert!(reason.contains("dependencies"), "{reason}");
    assert!(reason.contains("advisory cache is absent"), "{reason}");

    // The declaration is not a permanent verdict: a cache that is fresh again judges
    // the check again.
    write_cache(&fixture, &today(), &openssl_advisory("0.10.55"));
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("rescan with a fresh cache");
    assert_eq!(
        run_of(&runs, ModuleId::Dependencies).module.status,
        ModuleStatus::Completed
    );
    assert_eq!(
        units_of(&database, &fixture)
            .iter()
            .find(|unit| unit.judgement.check == "security/dependency_risk")
            .expect("the module-owned check is reported")
            .state,
        CoverageState::Current,
        "the re-judged unit describes the pinned head again"
    );
}

/// The corpus this project reviews is TypeScript, so the module reads the npm
/// ecosystem end to end and not only in the parser: a `package-lock.json` entry the
/// cache names is a finding, exactly as a `Cargo.lock` entry is.
#[test]
fn a_javascript_lockfile_is_read_and_matched_the_same_way() {
    let lockfile = "{\n\
\x20 \"name\": \"app\",\n\
\x20 \"lockfileVersion\": 3,\n\
\x20 \"packages\": {\n\
\x20   \"node_modules/lodash\": {\n\
\x20     \"version\": \"4.17.20\"\n\
\x20   }\n\
\x20 }\n\
}\n";
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            (
                "package.json",
                "{\"name\": \"app\", \"dependencies\": {\"lodash\": \"^4.17.0\"}}\n",
            ),
            ("package-lock.json", lockfile),
        ],
    );
    write_cache(
        &fixture,
        &today(),
        "{\"ecosystem\": \"npm\", \"package\": \"lodash\", \"id\": \"GHSA-35jh-r3h4-6jhm\", \
         \"severity\": \"high\", \"published\": \"2021-05-01\", \"affected\": [\"4.17.20\"]}",
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let dependencies = run_of(&runs, ModuleId::Dependencies);
    assert_eq!(dependencies.module.status, ModuleStatus::Completed);
    assert_eq!(dependencies.findings.len(), 1);
    let finding = &dependencies.findings[0];
    assert_eq!(finding.rule, "GHSA-35jh-r3h4-6jhm");
    assert_eq!(finding.path, "package-lock.json");
    assert_eq!((finding.line_start, finding.line_end), (5, 6));
    assert_eq!(finding.identifier, "lodash@4.17.20");
    assert_eq!(finding.severity, "high");
    let rows = finding_rows(database.path());
    assert!(
        rows[0].2.contains("ecosystem: npm"),
        "the stored detail pins the ecosystem: {}",
        rows[0].2
    );
}

// ---------------------------------------------------------------------------
// The rules module: S7's rule matches, their before/after baseline and the
// languages the rule set does not cover.
// ---------------------------------------------------------------------------

use reviewgraph_core::native::module;

/// A line the `security/sql_injection` rule matches: a `query(` beside a
/// template-interpolation fragment.
const INTERPOLATED_QUERY: &str = "export function find(req) { return db.query(`SELECT * FROM users WHERE id = ${req.query.id}`); }\n";

/// A line the `security/command_injection` rule matches: an `exec(` beside a
/// template-interpolation fragment.
const INTERPOLATED_COMMAND: &str =
    "export function run(req) { return exec(`ls ${req.query.dir}`); }\n";

/// One line two rules match: the `input_validation` rule's `Number(` beside `req.`, and
/// the `sql_injection` rule's `query(` beside a template-interpolation fragment. The
/// catalog order decides which one is minted.
const TWO_RULES_ONE_LINE: &str = "const limit = Number(req.query.limit); const rows = db.query(`SELECT * FROM t LIMIT ${limit}`);\n";

/// A second line the `security/sql_injection` rule matches whose text is its own: the same
/// shape over a different statement.
const INTERPOLATED_QUERY_BY_KEY: &str = "export function findById(req) { return db.query(`SELECT * FROM users WHERE key = ${req.query.key}`); }\n";

/// A line the `security/xss` rule matches: `innerHTML` beside `=`.
const INNER_HTML_ASSIGNMENT: &str =
    "export function render(node, label) { node.innerHTML = label; }\n";

/// Rust source no rule of the catalog matches.
const PLAIN_RUST: &str = "pub fn answer() -> u32 {\n    41 + 1\n}\n";

/// The module-owned checks the rule set has a Rust rule for, in module order.
const RUST_CHECKS: &[&str] = &[
    "security/command_injection",
    "security/path_traversal",
    "security/sql_injection",
    "security/unsafe_deserialization",
];

/// The module-owned checks a Rust-only change cannot judge: the catalog has no rule for
/// them in that language.
const RUST_UNJUDGED: &[&str] = &["security/input_validation", "security/ssrf", "security/xss"];

/// The judgement one check holds, when the candidate holds one.
fn judged_outcome(
    database: &Database,
    fixture: &Fixture,
    check: &str,
) -> Option<(String, CoverageState)> {
    units_of(database, fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == check)
        .map(|unit| {
            (
                unit.judgement
                    .outcome
                    .map(|outcome| outcome.as_str().to_owned())
                    .unwrap_or_default(),
                unit.state,
            )
        })
}

#[test]
fn an_introduced_rule_match_is_one_proposed_finding_with_its_rule_check_and_lines() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[("query.ts", INTERPOLATED_QUERY)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert_eq!(rules.module.version, 4);
    assert_eq!(rules.commit, fixture.head);
    let scan = rules.scan.expect("a completed run states what it read");
    assert_eq!(
        (
            scan.files_read,
            scan.source_files,
            scan.config_files,
            scan.artifact_files
        ),
        (1, 1, 0, 0),
        "the one changed source file is what the rules module reads"
    );
    assert_eq!((scan.findings, scan.new_findings), (1, 1));
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    for expected in [
        "scanned 1 source file(s) (1 typescript)",
        "1 rule match(es) introduced",
        "0 pre-existing match(es) at the base",
        "1 new finding(s)",
        "judged 7 of 7 check(s)",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }

    assert_eq!(rules.findings.len(), 1);
    let finding = &rules.findings[0];
    assert_eq!(finding.rule, "rules/js/sql_injection/interpolated_query");
    assert_eq!(finding.path, "query.ts");
    assert_eq!((finding.line_start, finding.line_end), (1, 1));
    assert_eq!(finding.identifier, "security/sql_injection");
    assert!(!finding.severity.is_empty());
    assert!(finding.new);
    assert_eq!(
        finding.deduplication_key,
        "native:rules:rules/js/sql_injection/interpolated_query:query.ts:1-1",
        "the key names the module, the rule, the path and the line range"
    );

    // D2: a rule match becomes a finding through the same record path, so it is
    // `proposed` and never skips the challenge.
    let rows = finding_rows(&path);
    assert_eq!(rows.len(), 1, "one match is one finding: {rows:?}");
    let (key, title, detail, status, first_seen) = &rows[0];
    assert_eq!(key, &finding.deduplication_key);
    assert_eq!(status, "proposed");
    assert_eq!(first_seen, &fixture.head);
    assert!(title.contains("query.ts:1"), "{title}");
    for line in [
        "origin: native",
        "module: rules version 4",
        "rule_set: 4",
        "rule: rules/js/sql_injection/interpolated_query",
        "check: security/sql_injection",
        "path: query.ts",
        "lines: 1-1",
        "language: typescript",
        "matched: query( and ${",
        "baseline: absent at the base commit",
        "note: a rule match states the shape is present, not that the value is \
         untrusted, unsanitized or reachable",
    ] {
        assert!(detail.contains(line), "`{detail}` carries `{line}`");
    }

    // The judgement is the check the rule maps to, through the same gate.
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == "security/sql_injection")
        .expect("the rule's check is judged");
    assert_eq!(
        unit.judgement.outcome.map(|outcome| outcome.as_str()),
        Some("failed")
    );
    assert_eq!(unit.judgement.evidence, ["source-to-sink".to_owned()]);
    assert_eq!(unit.state, CoverageState::Current);
    assert_eq!(unit.judgement.module_version, Some(4));
    assert_eq!(
        rules
            .module
            .judgements
            .iter()
            .map(|judgement| judgement.check.as_str())
            .collect::<Vec<_>>(),
        module(ModuleId::Rules).checks().to_vec(),
        "a TypeScript change is covered by a rule for every check the module owns"
    );
}

#[test]
fn a_match_the_base_commit_already_held_is_not_a_finding_and_a_new_one_beside_it_is() {
    let changed = format!("{INTERPOLATED_QUERY}{INTERPOLATED_COMMAND}");
    let fixture = repository(&[("lib.ts", INTERPOLATED_QUERY)], &[("lib.ts", &changed)]);
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert_eq!(
        rules
            .findings
            .iter()
            .map(|finding| finding.rule.as_str())
            .collect::<Vec<_>>(),
        ["rules/js/command_injection/dynamic_shell"],
        "only the match the change introduced is a finding"
    );
    let finding = &rules.findings[0];
    assert_eq!((finding.line_start, finding.line_end), (2, 2));
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("1 rule match(es) introduced")
            && reason.contains("1 pre-existing match(es) at the base"),
        "the reason states both ends of the baseline: {reason}"
    );

    let rows = finding_rows(&path);
    assert_eq!(rows.len(), 1, "the pre-existing match is not a finding");
    assert!(
        !rows[0].0.contains("sql_injection"),
        "no finding is minted for a rule that matched at the base too: {}",
        rows[0].0
    );

    // The check whose rule matched only at the base is judged `passed` for this change,
    // and the reason says which match was already there.
    assert_eq!(
        judged_outcome(&database, &fixture, "security/sql_injection"),
        Some(("passed".to_owned(), CoverageState::Current))
    );
    assert_eq!(
        judged_outcome(&database, &fixture, "security/command_injection"),
        Some(("failed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn a_second_different_match_of_a_rule_the_base_already_carried_is_a_finding_of_its_own_line() {
    // The base already holds one interpolated query and the change adds a second one
    // whose line is its own. The rule was present before; the occurrence was not, and a
    // review engine that hides a second sink behind an older one of the same shape is
    // silent about the sink the change introduced.
    let changed = format!("{INTERPOLATED_QUERY}{INTERPOLATED_QUERY_BY_KEY}");
    let fixture = repository(
        &[("query.ts", INTERPOLATED_QUERY)],
        &[("query.ts", changed.as_str())],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    for expected in [
        "1 rule match(es) introduced",
        "1 pre-existing match(es) at the base",
        "1 new finding(s)",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }
    assert_eq!(
        rules
            .findings
            .iter()
            .map(|finding| (finding.rule.as_str(), finding.line_start))
            .collect::<Vec<_>>(),
        [("rules/js/sql_injection/interpolated_query", 2)],
        "the second occurrence is a finding at its own line, and the first is not"
    );
    assert!(rules.findings[0].new);

    let rows = finding_rows(&path);
    assert_eq!(
        rows.len(),
        1,
        "the pre-existing occurrence is not a finding"
    );
    assert_eq!(
        rows[0].0, "native:rules:rules/js/sql_injection/interpolated_query:query.ts:2-2",
        "the finding names the line of the occurrence the change introduced"
    );
    assert!(
        rows[0].2.contains("baseline: absent at the base commit"),
        "the line the change introduced was not at the base: {}",
        rows[0].2
    );
    assert_eq!(
        judged_outcome(&database, &fixture, "security/sql_injection"),
        Some(("failed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn a_pre_existing_match_that_moved_is_not_an_introduced_match() {
    // The matched line is the same text at the base and at the head; the change moved it
    // and edited another line of the same file. A moved pre-existing match is not an
    // introduction, so nothing is reported and the base occurrence is counted.
    let base = format!("{INTERPOLATED_QUERY}export const value = 1;\n");
    let head = format!("export const value = 2;\n{INTERPOLATED_QUERY}");
    let fixture = repository(&[("lib.ts", base.as_str())], &[("lib.ts", head.as_str())]);
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert!(
        rules.findings.is_empty(),
        "a moved pre-existing match is not introduced: {:?}",
        rules.findings
    );
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    for expected in [
        "0 rule match(es) introduced",
        "1 pre-existing match(es) at the base",
        "0 new finding(s)",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }
    assert!(finding_rows(&path).is_empty(), "nothing is stored");
    assert_eq!(
        judged_outcome(&database, &fixture, "security/sql_injection"),
        Some(("passed".to_owned(), CoverageState::Current)),
        "the check is judged for the match it re-found at the base"
    );
}

#[test]
fn three_identical_matches_against_one_at_the_base_are_two_findings_in_document_order() {
    // Three identical occurrences at the head against one at the base: exactly two of them
    // exceed what the base held. The base occurrences consume the earliest head ones, so
    // the surplus is the later ones, reported in document order.
    let changed = format!("{INTERPOLATED_QUERY}{INTERPOLATED_QUERY}{INTERPOLATED_QUERY}");
    let fixture = repository(
        &[("query.ts", INTERPOLATED_QUERY)],
        &[("query.ts", changed.as_str())],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert_eq!(
        rules
            .findings
            .iter()
            .map(|finding| (finding.rule.as_str(), finding.line_start))
            .collect::<Vec<_>>(),
        [
            ("rules/js/sql_injection/interpolated_query", 2),
            ("rules/js/sql_injection/interpolated_query", 3),
        ],
        "head count 3 against base count 1 is two findings, in document order"
    );
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    for expected in [
        "2 rule match(es) introduced",
        "1 pre-existing match(es) at the base",
        "2 new finding(s)",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }

    let rows = finding_rows(&path);
    assert_eq!(
        rows.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
        [
            "native:rules:rules/js/sql_injection/interpolated_query:query.ts:2-2",
            "native:rules:rules/js/sql_injection/interpolated_query:query.ts:3-3",
        ],
        "each surplus occurrence is stored at its own line"
    );
    for row in &rows {
        assert!(
            row.2
                .contains("baseline: 1 occurrence(s) of this same line at the base commit")
                && row.2.contains("the change holds more"),
            "a surplus finding states how many occurrences the base held: {}",
            row.2
        );
    }
}

#[test]
fn a_rule_match_only_the_base_carried_is_not_a_finding() {
    // The change drops the shape: the rule matched at the base and nothing at the head, so
    // there is no occurrence to report and the check is judged on what the run read.
    let parameterized = "export function find(req) { return db.query(\"SELECT * FROM users WHERE id = ?\", [req.query.id]); }\n";
    let fixture = repository(
        &[("query.ts", INTERPOLATED_QUERY)],
        &[("query.ts", parameterized)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert!(rules.findings.is_empty(), "a base-only match is no finding");
    assert_eq!(finding_rows(&path).len(), 0);
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    for expected in [
        "0 rule match(es) introduced",
        "0 pre-existing match(es) at the base",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }
    assert_eq!(
        judged_outcome(&database, &fixture, "security/sql_injection"),
        Some(("passed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn an_added_file_yields_every_match_it_holds() {
    // A file the change adds has no base version, so no occurrence of it is pre-existing
    // and every match is a finding.
    let added = format!("{INTERPOLATED_QUERY}{INNER_HTML_ASSIGNMENT}{INTERPOLATED_QUERY_BY_KEY}");
    let fixture = repository(
        &[("lib.ts", "export const value = 1;\n")],
        &[("added.ts", added.as_str())],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert_eq!(
        rules
            .findings
            .iter()
            .map(|finding| (finding.rule.as_str(), finding.line_start))
            .collect::<Vec<_>>(),
        [
            ("rules/js/sql_injection/interpolated_query", 1),
            ("rules/js/xss/inner_html", 2),
            ("rules/js/sql_injection/interpolated_query", 3),
        ],
        "every match of an added file is a finding"
    );
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    for expected in [
        "3 rule match(es) introduced",
        "0 pre-existing match(es) at the base",
        "3 new finding(s)",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }
    assert_eq!(finding_rows(&path).len(), 3);
    assert_eq!(
        judged_outcome(&database, &fixture, "security/xss"),
        Some(("failed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn a_deleted_file_yields_no_finding() {
    let fixture = repository_of(
        &[
            ("lib.ts", INTERPOLATED_QUERY),
            ("keep.ts", "export const keep = 1;\n"),
        ],
        &[
            Change::Deleted("lib.ts"),
            Change::Text("keep.ts", "export const keep = 2;\n"),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert!(rules.findings.is_empty(), "a deleted file is not scanned");
    assert_eq!(finding_rows(&path).len(), 0);
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        !reason.contains("lib.ts"),
        "the deleted path is neither read nor reported: {reason}"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, "security/sql_injection"),
        Some(("passed".to_owned(), CoverageState::Current)),
        "the check is judged for the source the run did read"
    );
}

#[test]
fn a_change_with_no_covered_source_is_unsupported_and_names_the_language_it_found() {
    let fixture = repository(
        &[("README.md", "# fixture\n")],
        &[("app.py", "import os\n")],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Unsupported);
    assert!(rules.findings.is_empty());
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("an unsupported module states why");
    assert!(
        reason.contains("`app.py` (python)"),
        "the reason names the uncovered file and its language: {reason}"
    );
    for covered in ["typescript", "rust"] {
        assert!(
            reason.contains(covered),
            "the reason names what the rule set covers: {reason}"
        );
    }
    assert_eq!(
        recorded_result(&path, "rules"),
        (Some("unsupported".to_owned()), Some(reason.to_owned()))
    );
    let units = units_of(&database, &fixture);
    for check in module(ModuleId::Rules).checks() {
        assert!(
            units.iter().all(|unit| unit.judgement.check != *check),
            "`{check}` stays unreviewed when the run cannot judge it"
        );
    }
}

#[test]
fn a_mixed_change_runs_on_the_covered_files_and_names_the_uncovered_ones() {
    let fixture = repository_of(
        &[("README.md", "# fixture\n")],
        &[
            Change::Text("query.ts", INTERPOLATED_QUERY),
            Change::Text("app.py", "import os\n"),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert_eq!(rules.findings.len(), 1);
    assert_eq!(rules.findings[0].path, "query.ts");
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("`app.py` (python)"),
        "an uncovered file is named in the reason, never silently skipped: {reason}"
    );
    assert!(
        reason.contains("does not cover"),
        "the reason states that the rule set does not cover it: {reason}"
    );
}

#[test]
fn a_disabled_rules_module_is_skipped_and_its_checks_stay_unreviewed() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[("query.ts", INTERPOLATED_QUERY)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    database
        .set_module_enabled("rules", false)
        .expect("disable the rules module");

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Skipped);
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a skipped module states why");
    assert!(reason.contains("disabled"), "{reason}");
    assert!(rules.findings.is_empty());
    let units = units_of(&database, &fixture);
    for check in module(ModuleId::Rules).checks() {
        assert!(
            units.iter().all(|unit| unit.judgement.check != *check),
            "`{check}` stays unreviewed when the module is disabled"
        );
    }
    assert_eq!(
        recorded_result(database.path(), "rules"),
        (None, None),
        "a skipped module is not a module that ran"
    );
}

#[test]
fn a_source_change_stales_the_rules_judgement_and_a_rescan_adds_no_duplicate() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[("query.ts", INTERPOLATED_QUERY)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(finding_rows(&path).len(), 1);
    assert_eq!(
        judged_outcome(&database, &fixture, "security/sql_injection"),
        Some(("failed".to_owned(), CoverageState::Current))
    );

    // A source file the module read moves: the judgement no longer describes the pinned
    // head, so the module declares `ModuleRead::Source` and the unit goes stale.
    let moved_to = commit_changes(
        fixture.repo(),
        &[Change::Text(
            "query.ts",
            &format!("{INTERPOLATED_QUERY}// moved\n"),
        )],
    );
    assert_ne!(moved_to, fixture.head);
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == "security/sql_injection")
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);
    let reason = unit
        .staleness
        .as_ref()
        .expect("a stale unit states why")
        .message();
    assert!(
        reason.contains("source") && reason.contains("query.ts"),
        "the reason names the source change: {reason}"
    );
    let results = database.analysis().expect("read the module results");
    let rules = results
        .iter()
        .find(|result| result.module == ModuleId::Rules)
        .expect("the rules module is reported");
    assert_eq!(rules.status, ModuleStatus::Stale);

    // A rescan at the new head re-judges the checks and adds no duplicate finding.
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("rescan the new head");
    let rescanned = run_of(&runs, ModuleId::Rules);
    assert_eq!(rescanned.module.status, ModuleStatus::Completed);
    assert_eq!(rescanned.findings.len(), 1);
    assert!(
        !rescanned.findings[0].new,
        "the store already held the same match"
    );
    assert_eq!(finding_rows(&path).len(), 1, "a rescan adds no duplicate");
    assert_eq!(
        judged_outcome(&database, &fixture, "security/sql_injection"),
        Some(("failed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn two_rules_matching_one_span_yield_one_finding_and_fail_both_checks() {
    let fixture = repository(
        &[("lib.ts", "export const value = 1;\n")],
        &[("query.ts", TWO_RULES_ONE_LINE)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert_eq!(
        rules.findings.len(),
        1,
        "one span is one finding: {:?}",
        rules.findings
    );
    let finding = &rules.findings[0];
    assert_eq!(
        finding.rule, "rules/js/input_validation/unvalidated_request_value",
        "the earlier rule in catalog order wins"
    );
    assert_eq!((finding.line_start, finding.line_end), (1, 1));
    let rows = finding_rows(&path);
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0]
            .2
            .contains("also_matched: rules/js/sql_injection/interpolated_query"),
        "the finding states the rule the precedence passed over: {}",
        rows[0].2
    );
    assert_eq!(
        judged_outcome(&database, &fixture, "security/input_validation"),
        Some(("failed".to_owned(), CoverageState::Current))
    );
    // Precedence decided which finding was written, never what the checks found: a rule of
    // `security/sql_injection` matched this very line, so that check is failed too, from
    // the one finding the other check also rests on.
    assert_eq!(
        judged_outcome(&database, &fixture, "security/sql_injection"),
        Some(("failed".to_owned(), CoverageState::Current)),
        "a check whose own rule matched the line is never passed because another rule was minted"
    );
}

#[test]
fn a_one_rule_match_fails_its_own_check_and_passes_only_the_checks_whose_rules_matched_nothing() {
    let fixture = repository(
        &[("lib.ts", "export const value = 1;\n")],
        &[("query.ts", INTERPOLATED_QUERY), ("src/lib.rs", PLAIN_RUST)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert_eq!(
        rules
            .findings
            .iter()
            .map(|finding| finding.rule.as_str())
            .collect::<Vec<_>>(),
        ["rules/js/sql_injection/interpolated_query"],
        "the change holds one match, of one rule"
    );

    // One check's rule matched, so it is failed; every other check of the module has a
    // rule that read one of the two languages present and matched nothing, so it is
    // passed. Being passed rests on having read, never on precedence.
    let mut judged = Vec::new();
    for unit in units_of(&database, &fixture) {
        let check = unit.judgement.check.as_str();
        if !module(ModuleId::Rules).checks().contains(&check) {
            continue;
        }
        judged.push(check.to_owned());
        let expected = if check == "security/sql_injection" {
            "failed"
        } else {
            "passed"
        };
        assert_eq!(
            unit.judgement.outcome.map(|outcome| outcome.as_str()),
            Some(expected),
            "`{check}` is judged from what its own rules matched"
        );
        assert_eq!(unit.state, CoverageState::Current, "`{check}` is current");
    }
    judged.sort();
    let mut owned = module(ModuleId::Rules).checks().to_vec();
    owned.sort();
    assert_eq!(
        judged, owned,
        "a TypeScript and a Rust file together give every check a rule to read"
    );
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("judged 7 of 7 check(s)"),
        "the reason states what it judged: {reason}"
    );
}

#[test]
fn no_check_reads_passed_when_one_of_its_rules_matched_a_line_the_change_introduced() {
    // The general form of the precedence defect: a check whose own rules matched a line of
    // the change is never `passed`, whatever the precedence minted for that line. Each
    // shape is its own change, so a rule the precedence passes over is never rescued by a
    // finding another check's rule minted elsewhere in the same delta. Every path here is
    // added, so the base commit accounts for no occurrence and every match at the head is
    // one the change introduced.
    let owned = module(ModuleId::Rules).checks();
    for (path, source) in [
        ("a_sql.ts", INTERPOLATED_QUERY),
        ("b_command.ts", INTERPOLATED_COMMAND),
        ("c_two_rules.ts", TWO_RULES_ONE_LINE),
        ("d_xss.ts", INNER_HTML_ASSIGNMENT),
        ("e_ssrf.ts", FETCH_WITH_LITERAL_URL),
        ("f_parse.ts", PARSE_OF_PARAMETER),
        ("g_path.ts", READ_FILE_INTERPOLATED),
        ("h_command.rs", FORMATTED_COMMAND),
    ] {
        let language = RuleLanguage::of_path(path).expect("the fixture is covered source");
        let fixture = repository(
            &[("lib.ts", "export const value = 1;\n")],
            &[(path, source)],
        );
        let mut database = Database::open(fixture.repo()).expect("open store");
        let runs = database
            .run_analysis(&fixture.candidate.id)
            .expect("run the analysis");
        assert_eq!(
            run_of(&runs, ModuleId::Rules).module.status,
            ModuleStatus::Completed,
            "`{path}` is a covered file"
        );

        let mut judged = 0;
        let mut matched_a_check = 0;
        for unit in units_of(&database, &fixture) {
            let check = unit.judgement.check.as_str();
            if !owned.contains(&check) {
                continue;
            }
            judged += 1;
            // Every rule of this check, against every line of the change it reads.
            let matched = RULE_CATALOG.iter().any(|rule| {
                rule.check == check
                    && rule.reads(language)
                    && source.lines().any(|line| rule.matches(line).is_some())
            });
            let outcome = unit.judgement.outcome.map(|outcome| outcome.as_str());
            if matched {
                matched_a_check += 1;
                assert_eq!(
                    outcome,
                    Some("failed"),
                    "`{check}` has a rule that matched `{path}`, so it is never a pass"
                );
            } else {
                assert_eq!(
                    outcome,
                    Some("passed"),
                    "`{check}` is passed only because none of its rules matched `{path}`"
                );
            }
        }
        let evaluable = owned
            .iter()
            .filter(|check| {
                RULE_CATALOG
                    .iter()
                    .any(|rule| rule.check == **check && rule.reads(language))
            })
            .count();
        assert_eq!(
            judged, evaluable,
            "every check with a rule for `{path}` is judged, and no other"
        );
        assert!(
            matched_a_check > 0,
            "the change of `{path}` holds a match, so the case is meaningful"
        );
        if path == "c_two_rules.ts" {
            // The two-rule line is the case that used to read one failure and one false
            // clean: the precedence mints one finding and both checks are failed from it.
            let rules = run_of(&runs, ModuleId::Rules);
            assert_eq!(
                rules.findings.len(),
                1,
                "one span is one finding: {:?}",
                rules.findings
            );
            assert_eq!(
                matched_a_check, 2,
                "both rules of the line count for their check"
            );
        }
    }
}

#[test]
fn a_rules_judgement_recorded_under_an_earlier_rule_set_reports_stale_with_the_remedy() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[("query.ts", INTERPOLATED_QUERY)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");

    // A store that outlived its build recorded the version it judged under, in the
    // registry and on the units that hold the judgements.
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    connection
        .execute_batch(
            "UPDATE analysis_modules SET version = 1 WHERE module_id = 'rules';
             UPDATE coverage_units SET module_version = 1
              WHERE check_id IN ('security/command_injection', 'security/input_validation',
                                 'security/path_traversal', 'security/sql_injection',
                                 'security/ssrf', 'security/unsafe_deserialization',
                                 'security/xss');",
        )
        .expect("move the recorded rule set version");
    drop(connection);

    let results = database.analysis().expect("read the module results");
    let rules = results
        .iter()
        .find(|result| result.module == ModuleId::Rules)
        .expect("the rules module is reported");
    assert_eq!(rules.status, ModuleStatus::Stale);
    assert_eq!(rules.version, 4);
    let reason = rules.reason.as_deref().expect("a stale module states why");
    assert!(
        reason.contains("moved from 1 to 4"),
        "the reason states the move: {reason}"
    );
    assert!(
        reason.contains("run analysis again"),
        "the reason states the remedy: {reason}"
    );
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == "security/sql_injection")
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);
    let moved = unit
        .staleness
        .as_ref()
        .expect("a stale unit states why")
        .message();
    assert!(
        moved.contains("rules") && moved.contains("version 4"),
        "the unit states the module version move: {moved}"
    );
}

#[test]
fn a_run_judges_the_checks_it_evaluated_and_leaves_the_rest_unreviewed() {
    let fixture = repository(
        &[("lib.ts", "export const value = 1;\n")],
        &[("src/lib.rs", PLAIN_RUST)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(rules.module.status, ModuleStatus::Completed);
    assert!(
        rules.findings.is_empty(),
        "the rule set matched nothing in this change"
    );
    // The rule the module follows: a check whose rule this run evaluated is judged, and
    // one it had no rule for in the languages present stays unreviewed. A match nothing
    // produced is therefore never a pass.
    for check in RUST_CHECKS {
        assert_eq!(
            judged_outcome(&database, &fixture, check),
            Some(("passed".to_owned(), CoverageState::Current)),
            "`{check}` has a Rust rule, so the run judged it"
        );
    }
    let units = units_of(&database, &fixture);
    for check in RUST_UNJUDGED {
        assert!(
            units.iter().all(|unit| unit.judgement.check != *check),
            "`{check}` has no Rust rule, so it stays unreviewed"
        );
    }
    let reason = rules
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("judged 4 of 7 check(s)"),
        "the reason states what it judged: {reason}"
    );
    for check in RUST_UNJUDGED {
        assert!(
            reason.contains(check),
            "the reason names the unreviewed check `{check}`: {reason}"
        );
    }
    assert_eq!(
        rules
            .module
            .judgements
            .iter()
            .map(|judgement| judgement.check.as_str())
            .collect::<Vec<_>>(),
        RUST_CHECKS.to_vec()
    );
}

#[test]
fn a_file_whose_base_version_cannot_be_read_is_not_baselined_and_says_so() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write_bytes(repo, "query.ts", NOT_TEXT);
    git(repo, &["add", "-f", "--", "query.ts"]);
    let base = commit(repo, "base");
    write(repo, "query.ts", INTERPOLATED_QUERY);
    git(repo, &["add", "-f", "--", "query.ts"]);
    let head = commit(repo, "change");

    // The predicate needs the base version to say the same rule did not match it, so an
    // unreadable base version establishes nothing. The scan therefore reports the path
    // instead of reading the missing baseline as a clean one.
    let scan = reviewgraph_core::native::rules::scan_change(repo, &base, &head)
        .expect("scan the committed change");
    assert_eq!(scan.commit(), head);
    assert!(
        scan.files().is_empty(),
        "a file with no readable baseline is not read"
    );
    assert_eq!(scan.unbaselined(), ["query.ts".to_owned()]);
    assert!(scan.hits().is_empty(), "nothing in it becomes a finding");
    let reason = scan.unsupported_reason();
    assert!(
        reason.contains("query.ts") && reason.contains("base commit"),
        "the reason names the file and the baseline it could not read: {reason}"
    );
}

// ---------------------------------------------------------------------------
// The stored detail (D1): it states the shape that matched and never the value.
// ---------------------------------------------------------------------------

use std::collections::BTreeMap;

use reviewgraph_core::native::rules::{Language as RuleLanguage, RULES as RULE_CATALOG};

/// One line of the `security/ssrf` rule whose URL is a literal: the `fetch(` and the
/// `req.` fragment are on one line, and the request field is a header, not the URL.
const FETCH_WITH_LITERAL_URL: &str = "export async function load(req) {\n  const response = await fetch(\"/status\", { headers: { cookie: req.headers.cookie } });\n  return response.json();\n}\n";

/// One line the `security/unsafe_deserialization` rule matches over a plain parameter:
/// the argument is the text `input`, which says nothing about where the value came from.
const PARSE_OF_PARAMETER: &str =
    "export function read(input) {\n  return JSON.parse(input).value;\n}\n";

/// One line the `security/input_validation` rule matches beside an explicit guard: the
/// coercion is guarded by `Number.isFinite` on the next line.
const GUARDED_COERCION: &str = "export function limit(req) {\n  const value = Number(req.query.limit);\n  if (!Number.isFinite(value)) { return 0; }\n  return value;\n}\n";

/// One line the `security/path_traversal` rule matches: a file read whose path carries a
/// template-interpolation fragment.
const READ_FILE_INTERPOLATED: &str =
    "export function read(name) { return fs.readFile(`/tmp/${name}`, \"utf8\"); }\n";

/// One Rust line the `security/command_injection` rule matches.
const FORMATTED_COMMAND: &str = "pub fn run(value: &str) { let out = Command::new(\"sh\").arg(\"-c\").arg(format!(\"ls {}\", value)).output(); }\n";

/// The words a rule match may never state about a value.
///
/// A rule is a set of literal fragments on one line. It establishes that the shape is
/// present, and nothing about where a value came from, whether it is safe, or whether
/// anything reaches it. The list lives in one helper, used by every stored detail and by
/// every catalog summary, so a new rule or a new detail line cannot quietly reintroduce
/// the wording a pattern cannot support.
const OVERREACH: &[&str] = &[
    "request",
    "user",
    "input",
    "untrusted",
    "unvalidated",
    "instead of being validated",
    "unescaped",
    "unsanitized",
    "reachable",
    "flows to",
];

/// The standing note every stored detail carries, verbatim.
const STANDING_NOTE: &str = "a rule match states the shape is present, not that the value is \
                             untrusted, unsanitized or reachable";

/// Assert `what` states none of the [`OVERREACH`] wording.
fn assert_no_overreach(stated: &str, what: &str) {
    let lowered = stated.to_lowercase();
    for word in OVERREACH {
        assert!(
            !lowered.contains(word),
            "{what} states `{word}`, which the fragments a rule matched do not establish: \
             {stated}"
        );
    }
}

/// Assert a stored detail states what the scan established and nothing about the value,
/// and return its lines by key.
///
/// Three kinds of line are data rather than prose, so they are verified instead of being
/// searched for words: `rule:` must name a catalog rule, `check:` must be that rule's
/// check, and `matched:` must be exactly the fragments of one of that rule's shapes joined
/// with ` and ` — a rule cannot smuggle a claim into the identifiers or the fragments it
/// declares. `also_matched:` names catalog rules. `path:`, `lines:`, `language:` and the
/// provenance lines quote what the scan read. Every other line — the rule's summary, the
/// baseline, the standing note and any line a future build adds — is prose: the note must
/// be the standing note verbatim, and the rest is held to [`OVERREACH`].
fn detail_lines(detail: &str) -> BTreeMap<&str, &str> {
    let mut lines = BTreeMap::new();
    for line in detail.lines() {
        let (key, value) = line
            .split_once(": ")
            .unwrap_or_else(|| panic!("`{detail}` states every line as `key: value`"));
        lines.insert(key, value);
    }
    let rule_id = *lines
        .get("rule")
        .unwrap_or_else(|| panic!("`{detail}` names the rule that matched"));
    let rule = RULE_CATALOG
        .iter()
        .find(|rule| rule.id == rule_id)
        .unwrap_or_else(|| panic!("`{rule_id}` is a catalog rule"));
    assert_eq!(
        lines.get("check"),
        Some(&rule.check),
        "`{detail}` names the check the rule maps to"
    );
    let matched = *lines
        .get("matched")
        .unwrap_or_else(|| panic!("`{detail}` states the fragments that matched"));
    assert!(
        rule.shapes
            .iter()
            .any(|shape| shape.join(" and ") == matched),
        "`{detail}` states the fragments of one of `{rule_id}`'s shapes"
    );
    for also in lines
        .get("also_matched")
        .map(|ids| ids.split(", ").collect::<Vec<_>>())
        .unwrap_or_default()
    {
        assert!(
            RULE_CATALOG.iter().any(|rule| rule.id == also),
            "`{detail}` names catalog rules in `also_matched`: `{also}`"
        );
    }
    assert_eq!(
        lines.get("note").copied(),
        Some(STANDING_NOTE),
        "`{detail}` carries the standing note verbatim"
    );
    // The lines that quote the catalog or the scan itself, rather than describing a value.
    const DATA: &[&str] = &[
        "rule",
        "check",
        "matched",
        "also_matched",
        "path",
        "lines",
        "language",
        "origin",
        "module",
        "rule_set",
        "severity",
        "confidence",
        "note",
    ];
    for (key, value) in &lines {
        if DATA.contains(key) {
            continue;
        }
        assert_no_overreach(value, &format!("`{key}` in `{detail}`"));
    }
    lines
}

/// The stored detail of the one finding the run wrote for `changed`.
fn only_stored_detail(base: &[(&str, &str)], changed: &[(&str, &str)]) -> String {
    let fixture = repository(base, changed);
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let rules = run_of(&runs, ModuleId::Rules);
    assert_eq!(
        rules.findings.len(),
        1,
        "the change holds one match: {:?}",
        rules.findings
    );
    let rows = finding_rows(&path);
    assert_eq!(rows.len(), 1, "the match is one stored finding: {rows:?}");
    rows[0].2.clone()
}

#[test]
fn a_match_beside_a_finite_guard_states_the_fragments_and_never_a_validation_claim() {
    let detail = only_stored_detail(
        &[("lib.ts", "export const value = 1;\n")],
        &[("guard.ts", GUARDED_COERCION)],
    );
    let stated = detail_lines(&detail);
    assert_eq!(
        stated["matched"], "Number( and req.",
        "the detail names the fragments that matched: {detail}"
    );
    assert!(
        stated["matched"].contains("Number(") && stated["matched"].contains("req."),
        "both fragments of the shape are named: {detail}"
    );
    assert_eq!(stated["path"], "guard.ts", "{detail}");
    assert_eq!(stated["lines"], "2-2", "{detail}");
    assert!(
        !detail.contains("being validated"),
        "the line carries an explicit guard, so the detail claims no validation gap: {detail}"
    );
}

#[test]
fn a_fetch_with_a_literal_url_states_the_fragments_and_never_a_request_value_claim() {
    let detail = only_stored_detail(
        &[("lib.ts", "export const value = 1;\n")],
        &[("fetch.ts", FETCH_WITH_LITERAL_URL)],
    );
    let stated = detail_lines(&detail);
    assert_eq!(
        stated["matched"], "fetch( and req.",
        "the detail names the fragments that matched: {detail}"
    );
    assert_eq!(stated["path"], "fetch.ts", "{detail}");
    assert_eq!(stated["lines"], "2-2", "{detail}");
    assert!(
        !detail.contains("request value"),
        "the URL on the line is a literal, so the detail names no request value: {detail}"
    );
}

#[test]
fn a_parse_of_a_plain_parameter_states_the_fragments_and_never_request_data() {
    let detail = only_stored_detail(
        &[("lib.ts", "export const value = 1;\n")],
        &[("parse.ts", PARSE_OF_PARAMETER)],
    );
    let stated = detail_lines(&detail);
    assert_eq!(
        stated["matched"], "JSON.parse( and input",
        "the detail names the fragments that matched: {detail}"
    );
    assert_eq!(stated["path"], "parse.ts", "{detail}");
    assert_eq!(stated["lines"], "2-2", "{detail}");
    assert!(
        !detail.contains("request data"),
        "the argument is a plain parameter, so the detail names no request data: {detail}"
    );
}

#[test]
fn every_rule_summary_states_the_shape_and_never_the_value() {
    // The catalog's summaries are published beside every finding and travel into a stored
    // detail, so they are held to the wording rule the detail is held to.
    for rule in RULE_CATALOG {
        assert!(
            !rule.description.trim().is_empty(),
            "`{}` states what it matches",
            rule.id
        );
        assert_no_overreach(rule.description, &format!("`{}`'s summary", rule.id));
    }
}

// ---------------------------------------------------------------------------
// The documentation module: S8, D4 and D6.
// ---------------------------------------------------------------------------

use reviewgraph_core::native::documentation::{
    MAX_DOC_FILES, MAX_SNIPPET_CHARS, MAX_SNIPPETS, UNVERIFIABLE,
};

/// The one check the documentation module judges.
const DOCUMENTATION_CONTRACT: &str = "maintainability/documentation_contract";

/// An exported function, and the same one with a second parameter: a change that keeps
/// the item external.
const EXPORTED_ADD: &str = "export function add(a: number) { return a; }\n";
const EXPORTED_ADD_CHANGED: &str = "export function add(a: number, b: number) { return a + b; }\n";

/// A documentation file naming `add`.
const DOCS_NAMING_ADD: &str = "# API\n\nThe `add` function adds two numbers.\n";

/// Enable the documentation module, which D5 leaves opted out.
fn enable_documentation(database: &mut Database) {
    database
        .set_module_enabled("documentation", true)
        .expect("enable the documentation module");
}

/// The UTC instant one association states, read out of the module's reason.
fn retrieved_instant(reason: &str) -> String {
    let start = reason
        .find("retrieved ")
        .unwrap_or_else(|| panic!("`{reason}` states no retrieval time"))
        + "retrieved ".len();
    reason[start..]
        .chars()
        .take_while(|character| !matches!(character, ' ' | ',' | ')'))
        .collect()
}

#[test]
fn a_documented_external_item_yields_no_finding_and_states_the_association() {
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
            (
                "package.json",
                "{\n  \"name\": \"demo\",\n  \"version\": \"1.2.0\"\n}\n",
            ),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_documentation(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(documentation.module.status, ModuleStatus::Completed);
    assert_eq!(documentation.module.version, 4);
    assert_eq!(documentation.commit, fixture.head);
    assert!(
        documentation.findings.is_empty(),
        "a documented item is not a finding: {:?}",
        documentation.findings
    );
    let scan = documentation
        .scan
        .expect("a completed run states what it read");
    assert_eq!(
        (
            scan.files_read,
            scan.source_files,
            scan.config_files,
            scan.artifact_files
        ),
        (1, 1, 0, 0),
        "the one changed source file is what the module reads for items"
    );
    assert_eq!((scan.findings, scan.new_findings), (0, 0));

    let reason = documentation
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    for expected in [
        "read 1 documentation file(s) of 1 the commit carries",
        "1 external item(s)",
        "1 association(s)",
        "`add` declared at src/add.ts:1-1 is documented at docs/api.md:3-3",
        "origin local",
        "version 1.2.0 (declared by package.json)",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }
    let instant = retrieved_instant(reason);
    assert_eq!(instant.len(), 20, "a UTC instant: {instant}");
    assert!(
        instant.ends_with('Z') && instant.as_bytes()[10] == b'T',
        "the retrieval time is one UTC instant: {instant}"
    );
    assert!(
        reason.contains(&format!("retrieved {instant}")),
        "the association states the run's instant: {reason}"
    );

    assert!(
        finding_rows(&path).is_empty(),
        "a documented item stores no finding"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("passed".to_owned(), CoverageState::Current)),
        "a change whose external items are documented passes its check"
    );
}

#[test]
fn an_undocumented_external_item_is_one_proposed_finding_that_states_what_was_searched() {
    let fixture = repository(
        &[
            ("lib.ts", EXPORTED_ADD),
            ("docs/guide.md", "# Guide\n\nNothing about the renderer.\n"),
        ],
        &[(
            "src/render.ts",
            "export function render(node, label) { node.textContent = label; }\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_documentation(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(documentation.module.status, ModuleStatus::Completed);
    assert_eq!(documentation.findings.len(), 1);
    let finding = &documentation.findings[0];
    assert_eq!(finding.rule, "documentation/undocumented_external_api");
    assert_eq!(finding.path, "src/render.ts");
    assert_eq!((finding.line_start, finding.line_end), (1, 1));
    assert_eq!(finding.identifier, "render");
    assert_eq!(
        finding.deduplication_key, "native:documentation:render:src/render.ts:1-1",
        "the key names the module, the item, the path and the declaration's range"
    );
    assert!(finding.new);

    let rows = finding_rows(&path);
    assert_eq!(
        rows.len(),
        1,
        "one undocumented item is one finding: {rows:?}"
    );
    let (key, title, detail, status, first_seen) = &rows[0];
    assert_eq!(key, &finding.deduplication_key);
    assert!(
        title.contains("render") && title.contains("src/render.ts:1"),
        "{title}"
    );
    assert_eq!(status, "proposed", "D2: a native finding is proposed");
    assert_eq!(first_seen, &fixture.head);
    for expected in [
        "origin: native",
        "module: documentation version 4",
        "rule_set: 4",
        "rule: documentation/undocumented_external_api",
        "item: render",
        "path: src/render.ts",
        "lines: 1-1",
        "language: typescript",
        "searched:",
        "docs/guide.md",
        "version: unverifiable",
        "retrieved:",
        "note: a name appearing nowhere in the repository's documentation is not proof \
         that the change is wrong",
    ] {
        assert!(detail.contains(expected), "`{detail}` carries `{expected}`");
    }
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("failed".to_owned(), CoverageState::Current)),
        "the proposed finding is what its check's failure rests on"
    );
}

#[test]
fn a_documented_internal_helper_is_not_the_subject_and_is_never_reported() {
    let fixture = repository(
        &[
            ("lib.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
            (
                "README.md",
                "# Demo\n\nThe `helper` function is internal.\n",
            ),
        ],
        &[(
            "lib.ts",
            "export function add(a: number) { return a + 0; }\nfunction helper() { return 2; }\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_documentation(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(documentation.module.status, ModuleStatus::Completed);
    assert!(
        documentation.findings.is_empty(),
        "an internal helper is not the external API: {:?}",
        documentation.findings
    );
    assert_eq!(
        documentation
            .module
            .judgements
            .iter()
            .map(|judgement| (judgement.check.as_str(), judgement.outcome.as_str()))
            .collect::<Vec<_>>(),
        [(DOCUMENTATION_CONTRACT, "passed")],
        "the check is judged from the external API alone"
    );
    let reason = documentation
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(reason.contains("`add`"), "{reason}");
    assert!(
        !reason.contains("helper"),
        "the internal helper is never a subject, so no association names it: {reason}"
    );
    assert!(
        finding_rows(&path).is_empty(),
        "an internal helper never becomes a finding, however little it is documented"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("passed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn only_a_declaration_the_change_adds_or_modifies_is_the_subject() {
    // The observed defect: the body line moved and the export line did not. An item that
    // already existed and was already undocumented is not what this change did.
    let body_only = "export function render(node) {\n  return node;\n}\n";
    let body_moved = "export function render(node) {\n  return node ?? null;\n}\n";
    let fixture = repository(
        &[("src/render.ts", body_only), ("lib.ts", EXPORTED_ADD)],
        &[("src/render.ts", body_moved)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert!(
        documentation.findings.is_empty(),
        "an item on an unchanged declaration line is not the subject: {:?}",
        documentation.findings
    );
    assert!(
        documentation.module.judgements.is_empty(),
        "nothing is judged off an item this change did not touch: {:?}",
        documentation.module.judgements
    );
    assert_eq!(documentation.module.status, ModuleStatus::Unsupported);
    let reason = documentation
        .module
        .reason
        .as_deref()
        .expect("an unsupported module states why");
    assert!(reason.contains("no external declaration"), "{reason}");
    assert!(
        finding_rows(&path).is_empty(),
        "the pre-existing item stores no finding either"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        None,
        "the check stays unreviewed"
    );

    // The declaration line itself changed — its signature — so the item is the subject,
    // and the association states it.
    let fixture = repository(
        &[
            (
                "src/add.ts",
                "export function add(a: number) {\n  return a;\n}\n",
            ),
            ("docs/api.md", DOCS_NAMING_ADD),
        ],
        &[(
            "src/add.ts",
            "export function add(a: number, b: number) {\n  return a + b;\n}\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(documentation.module.status, ModuleStatus::Completed);
    let reason = documentation
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("`add` declared at src/add.ts:1-1 is documented at docs/api.md:3-3"),
        "a declaration the change modified is the subject: {reason}"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("passed".to_owned(), CoverageState::Current))
    );

    // A file the change adds declares every item it holds: nothing in it pre-existed.
    let fixture = repository(
        &[("lib.ts", EXPORTED_ADD)],
        &[(
            "src/api.ts",
            "export function first() { return 1; }\nexport const SECOND = 2;\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(
        documentation
            .findings
            .iter()
            .map(|finding| finding.identifier.as_str())
            .collect::<Vec<_>>(),
        ["first", "SECOND"],
        "every declaration an added file holds is the subject: {:?}",
        documentation.findings
    );
}

#[test]
fn a_change_with_no_external_item_is_unsupported_and_names_the_classes_it_read() {
    // A change that touches documentation only, and a change that touches source whose
    // declarations are not external: neither gives the module a subject.
    for changed in [
        Change::Text("docs/guide.md", "# Guide\n\nA note.\n"),
        Change::Text(
            "src/helper.ts",
            "function helper() { return 2; }\nconst cache = 1;\n",
        ),
    ] {
        let fixture = repository_of(&[("lib.ts", EXPORTED_ADD)], &[changed]);
        let mut database = Database::open(fixture.repo()).expect("open store");
        enable_documentation(&mut database);

        let runs = database
            .run_analysis(&fixture.candidate.id)
            .expect("run the analysis");
        let documentation = run_of(&runs, ModuleId::Documentation);
        assert_eq!(documentation.module.status, ModuleStatus::Unsupported);
        let reason = documentation
            .module
            .reason
            .as_deref()
            .expect("an unsupported module states why");
        for expected in ["no external declaration", "source", "documentation"] {
            assert!(reason.contains(expected), "`{reason}` states `{expected}`");
        }
        assert!(
            documentation.module.judgements.is_empty(),
            "no judgement rests on a change with no external item"
        );
        assert_eq!(
            judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
            None,
            "the check stays unreviewed instead of passing by silence"
        );
    }
}

#[test]
fn a_disabled_documentation_module_is_skipped_until_a_person_enables_it() {
    let fixture = repository(
        &[("lib.ts", EXPORTED_ADD)],
        &[(
            "src/render.ts",
            "export function render(node) { return node; }\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    // D5: nobody asked, so the module is off and its checks stay unreviewed.
    let results = database.analysis().expect("read the module results");
    let documentation = results
        .iter()
        .find(|result| result.module == ModuleId::Documentation)
        .expect("the documentation module is reported");
    assert!(!documentation.enabled);
    assert!(!documentation.enabled_by_default);
    assert_eq!(documentation.status, ModuleStatus::Skipped);
    assert!(
        documentation
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("disabled"),
        "{:?}",
        documentation.reason
    );

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(documentation.module.status, ModuleStatus::Skipped);
    assert!(documentation.findings.is_empty());
    assert!(
        documentation.scan.is_none(),
        "a skipped module reads nothing"
    );
    assert!(
        finding_rows(&path).is_empty(),
        "a disabled module records no judgement to rest on"
    );
    assert_eq!(
        recorded_result(&path, "documentation"),
        (None, None),
        "a skipped module is not a module that ran"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        None,
        "its check stays unreviewed"
    );

    // After `analysis enable documentation` the same run judges.
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis again");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert!(documentation.module.enabled);
    assert_eq!(documentation.module.status, ModuleStatus::Completed);
    assert_eq!(documentation.findings.len(), 1);
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("failed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn every_documentation_budget_is_visible_in_the_reason_with_what_it_left_unread() {
    // The file budget: one item, twenty documentation files, sixteen of them read.
    let mut base: Vec<(String, String)> = vec![("src/add.ts".to_owned(), EXPORTED_ADD.to_owned())];
    for index in 1..=20 {
        base.push((
            format!("docs/note-{index:02}.md"),
            format!("# Note {index}\n\nNothing about the API.\n"),
        ));
    }
    let base: Vec<(&str, &str)> = base
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let fixture = repository(&base, &[("src/add.ts", EXPORTED_ADD_CHANGED)]);
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let reason = run_of(&runs, ModuleId::Documentation)
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(
        reason.contains(&format!(
            "4 documentation file(s) left unread after the {MAX_DOC_FILES}-file budget"
        )),
        "the file budget is stated: {reason}"
    );
    for left in [
        "docs/note-17.md",
        "docs/note-18.md",
        "docs/note-19.md",
        "docs/note-20.md",
    ] {
        assert!(reason.contains(left), "`{reason}` names `{left}` as unread");
    }

    // The snippet budget: thirty-three documented items, thirty-two associations.
    let mut source = String::new();
    let mut documentation = String::from("# API\n");
    for index in 1..=33 {
        source.push_str(&format!("export const item{index} = {index};\n"));
        documentation.push_str(&format!("`item{index}` is number {index}.\n"));
    }
    let fixture = repository(
        &[("lib.ts", EXPORTED_ADD)],
        &[("src/items.ts", source.as_str())],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    // The documentation has to be carried by the commit, so the fixture commits it as
    // part of the change.
    write(fixture.repo(), "docs/api.md", &documentation);
    git(fixture.repo(), &["add", "-f", "--", "docs/api.md"]);
    let head = commit(fixture.repo(), "document the items");
    assert_ne!(head, fixture.head);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let reason = run_of(&runs, ModuleId::Documentation)
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(
        reason.contains(&format!(
            "1 association(s) left unrecorded after the {MAX_SNIPPETS}-snippet budget"
        )),
        "the snippet budget is stated: {reason}"
    );
    assert!(
        reason.contains("`item33` in docs/api.md"),
        "`{reason}` names the association it left out"
    );
    assert!(
        run_of(&runs, ModuleId::Documentation).findings.is_empty(),
        "an item the budget left unrecorded is documented, never reported as undocumented"
    );

    // The character budget: one documentation line longer than a snippet may carry.
    let long_line = format!(
        "{}. `add` is documented here at length.\n",
        "word ".repeat(80)
    );
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", long_line.as_str()),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let reason = run_of(&runs, ModuleId::Documentation)
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(
        reason.contains(&format!(
            "1 snippet(s) cut at the {MAX_SNIPPET_CHARS}-character budget"
        )),
        "the character budget is stated: {reason}"
    );
    assert!(
        reason.contains("docs/api.md:1-1"),
        "`{reason}` names the document and line to read the rest from"
    );
}

#[test]
fn a_file_budget_that_leaves_documents_unread_mints_no_undocumented_finding() {
    // Nineteen documents the commit carries, sixteen read and three left unread, and an
    // item no read document names. The engine cannot claim nothing documents it when it
    // knows it did not read the documentation that exists.
    let mut base: Vec<(String, String)> = vec![(
        "src/render.ts".to_owned(),
        "export function render(node) {\n  return node;\n}\n".to_owned(),
    )];
    for index in 1..=19 {
        base.push((
            format!("docs/note-{index:02}.md"),
            format!("# Note {index}\n\nNothing about the API.\n"),
        ));
    }
    let base: Vec<(&str, &str)> = base
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let fixture = repository(
        &base,
        &[(
            "src/render.ts",
            "export function render(node, label) {\n  return label;\n}\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert!(
        documentation.findings.is_empty(),
        "no undocumented-item finding may be minted when documents went unread: {:?}",
        documentation.findings
    );
    assert!(
        documentation.module.judgements.is_empty(),
        "the run judged nothing about missing documentation: {:?}",
        documentation.module.judgements
    );
    assert_eq!(documentation.module.status, ModuleStatus::Completed);
    let reason = documentation
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    for expected in [
        "3 documentation file(s) left unread after the 16-file budget",
        "docs/note-17.md",
        "docs/note-18.md",
        "docs/note-19.md",
        "judged nothing about missing documentation",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }
    assert!(
        !reason.contains("with no local documentation"),
        "a count of undocumented items is exactly what the run cannot state: {reason}"
    );
    assert!(
        finding_rows(&path).is_empty(),
        "nothing was stored as undocumented either"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        None,
        "the check stays unreviewed rather than passing or failing on an unread budget"
    );

    // The same item under the cap: two documents, both read, and the item is reported.
    let fixture = repository(
        &[
            (
                "src/render.ts",
                "export function render(node) {\n  return node;\n}\n",
            ),
            ("docs/note-01.md", "# Note\n\nNothing about the API.\n"),
            (
                "docs/note-02.md",
                "# Note\n\nNothing about the API either.\n",
            ),
        ],
        &[(
            "src/render.ts",
            "export function render(node, label) {\n  return label;\n}\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(
        documentation
            .findings
            .iter()
            .map(|finding| finding.identifier.as_str())
            .collect::<Vec<_>>(),
        ["render"],
        "a run that read every document reports the item nothing names"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("failed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn the_recorded_version_is_the_one_the_repository_declares_or_unverifiable() {
    // A package manifest declares one.
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
            (
                "package.json",
                "{\n  \"name\": \"demo\",\n  \"version\": \"1.2.0\"\n}\n",
            ),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let reason = run_of(&runs, ModuleId::Documentation)
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("version 1.2.0 (declared by package.json)"),
        "the declared version is recorded: {reason}"
    );

    // A Cargo manifest declares one for a Rust item.
    let fixture = repository(
        &[
            (
                "src/lib.rs",
                "/// Adds one.\n///\npub fn add(a: u32) -> u32 {\n    a + 1\n}\n",
            ),
            (
                "Cargo.toml",
                "[package]\nname = \"demo\"\nversion = \"0.3.0\"\n",
            ),
        ],
        &[(
            "src/lib.rs",
            "/// Adds one.\n///\n/// # Examples\npub fn add(a: u32, b: u32) -> u32 {\n    a + b\n}\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    let reason = documentation
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("version 0.3.0 (declared by Cargo.toml [package] version)"),
        "a Rust item reads the version its manifest declares, and the section it read: {reason}"
    );
    assert!(
        reason.contains("`add` declared at src/lib.rs:4-4 is documented at src/lib.rs:1-3"),
        "the item's own doc comment is the documentation: {reason}"
    );

    // A repository that declares none states that, and never a guessed number.
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    let reason = documentation
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(
        reason.contains(&format!("version {UNVERIFIABLE}")),
        "the association states the version is unverifiable: {reason}"
    );
    assert!(
        !reason.contains("declared by"),
        "nothing is guessed when the repository declares none: {reason}"
    );
}

#[test]
fn a_manifest_that_is_not_readable_text_is_unverifiable_and_never_absent() {
    // A committed manifest the head carries but this build cannot read as text is not an
    // absent manifest: the file is there, and saying it is missing would misdescribe the
    // commit.
    const DOCUMENTED_ADD_RS: &str = "/// Adds one.\npub fn add(a: u32) -> u32 {\n    a + 1\n}\n";
    const DOCUMENTED_ADD_RS_CHANGED: &str =
        "/// Adds one.\npub fn add(a: u32, b: u32) -> u32 {\n    a + b\n}\n";
    for (manifest, other, item, base_item, changed_item, docs) in [
        (
            "package.json",
            "{\n  \"name\": \"demo\",\n  \"version\": \"1.2.0\"\n}\n",
            "src/add.ts",
            EXPORTED_ADD,
            "export function add(a: number, b: number) {\n  return a + b;\n}\n",
            Some(DOCS_NAMING_ADD),
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.3.0\"\n",
            "src/add.rs",
            DOCUMENTED_ADD_RS,
            DOCUMENTED_ADD_RS_CHANGED,
            None,
        ),
    ] {
        let mut base: Vec<(&str, &str)> = vec![(item, base_item), (manifest, other)];
        if let Some(docs) = docs {
            base.push(("docs/api.md", docs));
        }
        let fixture = repository(&base, &[(item, changed_item)]);
        let head = commit_changes(fixture.repo(), &[Change::Bytes(manifest, NOT_TEXT)]);
        let mut database = Database::open(fixture.repo()).expect("open store");
        enable_documentation(&mut database);
        let runs = database
            .run_analysis(&fixture.candidate.id)
            .expect("run the analysis");
        let documentation = run_of(&runs, ModuleId::Documentation);
        assert_eq!(documentation.commit, head);
        let reason = documentation
            .module
            .reason
            .as_deref()
            .expect("a completed run states what it did");
        assert!(
            reason.contains(&format!(
                "version {UNVERIFIABLE} (the manifest at {manifest} is not readable text)"
            )),
            "`{reason}` states the manifest is unreadable rather than absent"
        );
        assert!(
            !reason.contains("carries no `"),
            "an unreadable manifest is not called absent: {reason}"
        );
    }
}

#[test]
fn a_source_or_documentation_change_stales_the_judgement_and_a_rescan_adds_no_duplicate() {
    let fixture = repository(
        &[("lib.ts", EXPORTED_ADD)],
        &[(
            "src/render.ts",
            "export function render(node) { return node; }\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_documentation(&mut database);
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(finding_rows(&path).len(), 1);
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("failed".to_owned(), CoverageState::Current))
    );

    // A rescan at the same head names the same finding instead of writing another.
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis again");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(documentation.findings.len(), 1);
    assert!(
        !documentation.findings[0].new,
        "the store already held this finding"
    );
    assert_eq!(finding_rows(&path).len(), 1, "no duplicate row was written");

    // The documentation the module read moves: the judgement no longer describes the
    // pinned head, because documentation is a class it declares.
    let moved_to = commit_changes(
        fixture.repo(),
        &[Change::Text("docs/api.md", DOCS_NAMING_ADD)],
    );
    assert_ne!(moved_to, fixture.head);
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == DOCUMENTATION_CONTRACT)
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);
    let moved = unit
        .staleness
        .as_ref()
        .expect("a stale unit states why")
        .message();
    assert!(
        moved.contains("documentation") && moved.contains("docs/api.md"),
        "the unit states the class and the file that moved: {moved}"
    );

    // A source change stales it too: the item itself is read from source.
    let source_moved = repository(
        &[
            ("docs/api.md", DOCS_NAMING_ADD),
            ("src/add.ts", EXPORTED_ADD),
        ],
        &[(
            "src/render.ts",
            "export function render(node) { return node; }\n",
        )],
    );
    let mut database = Database::open(source_moved.repo()).expect("open store");
    enable_documentation(&mut database);
    database
        .run_analysis(&source_moved.candidate.id)
        .expect("run the analysis");
    let moved_to = commit_changes(
        source_moved.repo(),
        &[Change::Text(
            "src/render.ts",
            "export function render(node, label) { return node ?? label; }\n",
        )],
    );
    assert_ne!(moved_to, source_moved.head);
    let unit = units_of(&database, &source_moved)
        .into_iter()
        .find(|unit| unit.judgement.check == DOCUMENTATION_CONTRACT)
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);
    let moved = unit
        .staleness
        .as_ref()
        .expect("a stale unit states why")
        .message();
    assert!(
        moved.contains("src/render.ts"),
        "the unit names the source file that moved: {moved}"
    );
}

#[test]
fn a_documentation_judgement_recorded_under_an_earlier_rule_set_reports_stale_with_the_remedy() {
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_documentation(&mut database);
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");

    // A store that outlived its build recorded the version it judged under, in the
    // registry and on the unit that holds the judgement.
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    connection
        .execute_batch(&format!(
            "UPDATE analysis_modules SET version = 1 WHERE module_id = 'documentation';
             UPDATE coverage_units SET module_version = 1
              WHERE check_id = '{DOCUMENTATION_CONTRACT}';"
        ))
        .expect("move the recorded rule set version");
    drop(connection);

    let results = database.analysis().expect("read the module results");
    let documentation = results
        .iter()
        .find(|result| result.module == ModuleId::Documentation)
        .expect("the documentation module is reported");
    assert_eq!(documentation.status, ModuleStatus::Stale);
    assert_eq!(documentation.version, 4);
    let reason = documentation
        .reason
        .as_deref()
        .expect("a stale module states why");
    assert!(
        reason.contains("moved from 1 to 4"),
        "the reason states the move: {reason}"
    );
    assert!(
        reason.contains("run analysis again"),
        "the reason states the remedy: {reason}"
    );
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == DOCUMENTATION_CONTRACT)
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);
    let moved = unit
        .staleness
        .as_ref()
        .expect("a stale unit states why")
        .message();
    assert!(
        moved.contains("documentation") && moved.contains("version 4"),
        "the unit states the module version move: {moved}"
    );
}

#[test]
fn a_manifest_change_stales_the_judgement_that_recorded_its_version() {
    // The version an association records is read from the commit's manifest, so the
    // manifest is an input of the judgement: a version bump after the run means the
    // recorded version no longer describes the pinned head.
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
            (
                "package.json",
                "{\n  \"name\": \"demo\",\n  \"version\": \"1.2.0\"\n}\n",
            ),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let reason = run_of(&runs, ModuleId::Documentation)
        .module
        .reason
        .clone()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("version 1.2.0 (declared by package.json)"),
        "the first run records the version it read: {reason}"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("passed".to_owned(), CoverageState::Current))
    );

    let bumped = commit_changes(
        fixture.repo(),
        &[Change::Text(
            "package.json",
            "{\n  \"name\": \"demo\",\n  \"version\": \"1.3.0\"\n}\n",
        )],
    );
    assert_ne!(bumped, fixture.head);
    let module = database
        .analysis()
        .expect("read the module results")
        .into_iter()
        .find(|result| result.module == ModuleId::Documentation)
        .expect("the documentation module is reported");
    assert_eq!(
        module.status,
        ModuleStatus::Stale,
        "a manifest change stales the judgement that recorded its version"
    );
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == DOCUMENTATION_CONTRACT)
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);
    let moved = unit
        .staleness
        .as_ref()
        .expect("a stale unit states why")
        .message();
    assert!(
        moved.contains("configuration") && moved.contains("package.json"),
        "the unit states the class and the file that moved: {moved}"
    );

    // A rerun records the version the pinned commit declares now.
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis again");
    let documentation = run_of(&runs, ModuleId::Documentation);
    let reason = documentation
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("version 1.3.0 (declared by package.json)"),
        "the rerun records the version the head declares: {reason}"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("passed".to_owned(), CoverageState::Current))
    );
}

// ---------------------------------------------------------------------------
// Schema seventeen: the documentation module's network opt-in (S8, D5) and the
// option-E migration that adds it without touching schema sixteen.
// ---------------------------------------------------------------------------

/// The `network` value the registry records for one module.
fn recorded_network(path: &Path, module: &str) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(
            "SELECT network FROM analysis_modules WHERE module_id = ?1",
            [module],
            |row| row.get(0),
        )
        .expect("read the recorded network opt-in")
}

/// Every `network` value the registry records, in module order.
fn network_rows(path: &Path) -> Vec<(String, i64)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare("SELECT module_id, network FROM analysis_modules ORDER BY module_id")
        .expect("prepare the registry query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query the registry")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the registry")
}

/// Rebuild `analysis_modules` in the shape schema sixteen left it in, rows and all.
///
/// The column cannot be dropped from a table whose CHECK constraint names it, so the
/// table is recreated without it and the rows are moved across: exactly what an earlier
/// build of the store wrote.
fn rewind_analysis_modules_to_sixteen(connection: &rusqlite::Connection) {
    connection
        .execute_batch(
            "ALTER TABLE analysis_modules RENAME TO analysis_modules_seventeen;
             CREATE TABLE analysis_modules (
                 repository_id INTEGER NOT NULL REFERENCES repositories (id),
                 module_id TEXT NOT NULL CHECK (module_id IN (
                     'secrets', 'dependencies', 'rules', 'documentation', 'tests'
                 )),
                 enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
                 version INTEGER NOT NULL,
                 last_status TEXT CHECK (last_status IS NULL OR last_status IN (
                     'completed', 'skipped', 'unsupported', 'failed', 'stale'
                 )),
                 last_reason TEXT,
                 updated_at TEXT NOT NULL,
                 PRIMARY KEY (repository_id, module_id)
             );
             INSERT INTO analysis_modules
                 (repository_id, module_id, enabled, version, last_status, last_reason,
                  updated_at)
                 SELECT repository_id, module_id, enabled, version, last_status,
                        last_reason, updated_at
                   FROM analysis_modules_seventeen;
             DROP TABLE analysis_modules_seventeen;",
        )
        .expect("rebuild the registry in its sixteen shape");
}

#[test]
fn a_schema_sixteen_store_upgrades_to_seventeen_and_records_no_network_opt_in() {
    // A store from sixteen upgrades by the ordinary ladder: the columns it holds are
    // untouched, the new one arrives at zero, and a module that never recorded a result
    // is seeded at the version this build declares.
    let fixture = fixture();
    let path = {
        let database = Database::open(fixture.repo()).expect("open store");
        database.path().to_path_buf()
    };
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    rewind_analysis_modules_to_sixteen(&connection);
    connection
        .execute_batch(
            "DROP TABLE annotation_gaps;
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
             PRAGMA user_version = 16;",
        )
        .expect("record the earlier version");
    drop(connection);
    assert_eq!(
        schema_version(&path),
        16,
        "the fixture is a schema-sixteen store"
    );

    let database = Database::open(fixture.repo()).expect("a schema sixteen store opens");
    assert_eq!(
        schema_version(&path),
        19,
        "the store is upgraded in place to nineteen"
    );
    let mut expected: Vec<(String, i64)> = MODULES
        .iter()
        .map(|definition| (definition.id().as_str().to_owned(), 0))
        .collect();
    expected.sort();
    assert_eq!(
        network_rows(&path),
        expected,
        "no row records a network opt-in, because sixteen could not ask for one"
    );
    assert_eq!(
        registry_version(&path, "documentation"),
        4,
        "a module that held no result is seeded at the version this build declares"
    );
    for module in ["secrets", "dependencies", "rules", "tests"] {
        assert_eq!(
            registry_version(&path, module),
            i64::from(
                MODULES
                    .iter()
                    .find(|definition| definition.id().as_str() == module)
                    .expect("the module is declared")
                    .version()
            ),
            "the upgrade rewrites no other module's version"
        );
    }
    drop(database);

    // A store whose documentation module did record a result keeps the version it judged
    // under, so the move is visible instead of passing an earlier build's judgement off
    // as this build's (D7).
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let path = {
        let mut database = Database::open(fixture.repo()).expect("open store");
        enable_documentation(&mut database);
        database
            .run_analysis(&fixture.candidate.id)
            .expect("run the analysis");
        database.path().to_path_buf()
    };
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    connection
        .execute_batch("UPDATE analysis_modules SET version = 2 WHERE module_id = 'documentation';")
        .expect("record the version the earlier build judged under");
    rewind_analysis_modules_to_sixteen(&connection);
    connection
        .execute_batch(
            "DROP TABLE annotation_gaps;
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
             PRAGMA user_version = 16;",
        )
        .expect("record the earlier version");
    drop(connection);

    let database = Database::open(fixture.repo()).expect("the store with a result opens");
    assert_eq!(
        registry_version(&path, "documentation"),
        2,
        "a row that held a judgement keeps the version it judged under"
    );
    let results = database.analysis().expect("read the module results");
    let documentation = results
        .iter()
        .find(|result| result.module == ModuleId::Documentation)
        .expect("the documentation module is reported");
    assert_eq!(documentation.status, ModuleStatus::Stale);
    assert_eq!(documentation.version, 4);
    let reason = documentation
        .reason
        .as_deref()
        .expect("a stale module states why");
    assert!(
        reason.contains("moved from 2 to 4") && reason.contains("run analysis again"),
        "the move and the remedy are stated: {reason}"
    );
    assert!(
        documentation.network.eq(&false),
        "an upgraded store records no opt-in"
    );
}

#[test]
fn a_store_claiming_seventeen_without_the_network_column_is_refused_at_open() {
    let fixture = fixture();
    let path = {
        let database = Database::open(fixture.repo()).expect("open store");
        database.path().to_path_buf()
    };
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    rewind_analysis_modules_to_sixteen(&connection);
    connection
        .execute_batch(
            "DROP TABLE annotation_gaps;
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
             PRAGMA user_version = 17;",
        )
        .expect("claim seventeen without the column");
    drop(connection);
    let before = fs::read(&path).expect("read the store");

    let error = match Database::open(fixture.repo()) {
        Ok(_) => panic!("a store missing a column this build reads opened"),
        Err(error) => error,
    };
    let (missing, version) = match &error {
        Error::SchemaShape {
            missing, version, ..
        } => (missing.clone(), *version),
        other => panic!("the refusal is the store's shape, not {other:?}"),
    };
    assert_eq!(missing, "analysis_modules.network");
    assert_eq!(
        version, 17,
        "the version the store claims is named, not another"
    );
    let message = error.to_string();
    for expected in [
        "analysis_modules.network",
        "schema version 17",
        "recreated",
        "deleting",
    ] {
        assert!(
            message.contains(expected),
            "`{message}` states `{expected}`"
        );
    }
    // The refusal runs inside the migration's transaction, so the store is left as it was
    // found instead of half-written.
    assert_eq!(
        schema_version(&path),
        17,
        "the refusal changes nothing about the version the store claims"
    );
    assert_eq!(
        before,
        fs::read(&path).expect("read the store"),
        "the refusal wrote nothing"
    );
}

#[test]
fn the_network_opt_in_fails_the_module_and_claims_no_retrieval() {
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_documentation(&mut database);
    let opted_in = database
        .set_documentation_network(true)
        .expect("record the network opt-in");
    assert!(opted_in.changed);
    assert!(opted_in.module.network, "the opt-in is reported back");
    assert_eq!(recorded_network(&path, "documentation"), 1);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(documentation.module.status, ModuleStatus::Failed);
    assert!(documentation.module.network);
    assert_eq!(
        documentation.module.reason.as_deref(),
        Some(reviewgraph_core::native::documentation::NETWORK_ABSENT_REASON),
        "the reason says no client ships and no request was made"
    );
    let reason = documentation
        .module
        .reason
        .as_deref()
        .expect("a failed module states why");
    for expected in [
        "no documentation network client",
        "no request was made",
        "nothing was retrieved from the network",
        "the local sources this run reads",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }
    assert!(
        documentation.scan.is_none(),
        "nothing was scanned, so no count stands for a scan that did not happen"
    );
    assert!(documentation.findings.is_empty());
    assert!(
        documentation.module.judgements.is_empty(),
        "no judgement rests on a retrieval that did not happen"
    );

    // Nothing anywhere claims a retrieval, a remote origin, an instant or a snippet.
    assert!(finding_rows(&path).is_empty(), "no finding was written");
    let stored = every_stored_text(&path);
    for claim in [
        "origin local",
        "retrieved 20",
        "docs/api.md",
        "The `add` function adds two numbers",
        "http://",
        "https://",
    ] {
        assert!(
            !stored.contains(claim),
            "no stored row claims `{claim}`: {stored}"
        );
    }
    assert_eq!(
        recorded_result(&path, "documentation"),
        (
            Some(ModuleStatus::Failed.as_str().to_owned()),
            Some(reviewgraph_core::native::documentation::NETWORK_ABSENT_REASON.to_owned())
        )
    );
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        None,
        "the check stays unreviewed instead of passing on nothing"
    );

    // Turning it off lets the next run read the local sources again, and disabling the
    // module clears the decision: a disabled module holds no standing opt-in.
    let opted_out = database
        .set_documentation_network(false)
        .expect("clear the network opt-in");
    assert!(opted_out.changed);
    assert!(!opted_out.module.network);
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis again");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(documentation.module.status, ModuleStatus::Completed);
    assert!(!documentation.module.network);

    database
        .set_documentation_network(true)
        .expect("record the opt-in again");
    assert_eq!(recorded_network(&path, "documentation"), 1);
    database
        .set_module_enabled("documentation", false)
        .expect("disable the module");
    assert_eq!(
        recorded_network(&path, "documentation"),
        0,
        "disabling clears the opt-in"
    );
    let disabled = database
        .set_module_enabled("documentation", true)
        .expect("enable the module again");
    assert!(
        !disabled.module.network,
        "re-enabling restores the module, not the decision it had been given"
    );
}

#[test]
fn the_recorded_network_opt_in_is_part_of_the_modules_input_state() {
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_documentation(&mut database);
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("passed".to_owned(), CoverageState::Current)),
        "the local pass is current before the decision moves"
    );

    // Turning the opt-in on moves the module's input, exactly as a version move does: the
    // judgement made without it no longer stands.
    let opted_in = database
        .set_documentation_network(true)
        .expect("record the network opt-in");
    assert!(opted_in.changed);
    assert_eq!(opted_in.module.status, ModuleStatus::Stale);
    let reason = opted_in
        .module
        .reason
        .as_deref()
        .expect("a stale module states why");
    assert!(
        reason.contains("network opt-in is on"),
        "the reason states the decision the judgement no longer matches: {reason}"
    );
    let module = database
        .analysis()
        .expect("read the module results")
        .into_iter()
        .find(|result| result.module == ModuleId::Documentation)
        .expect("the documentation module is reported");
    assert_eq!(module.status, ModuleStatus::Stale);
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == DOCUMENTATION_CONTRACT)
        .expect("the module judged its check");
    assert_eq!(
        unit.state,
        CoverageState::Stale,
        "the coverage the opt-in change invalidated is not current"
    );

    // A run under the opt-in fails, and nothing is left current.
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(
        run_of(&runs, ModuleId::Documentation).module.status,
        ModuleStatus::Failed
    );
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == DOCUMENTATION_CONTRACT)
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);

    // Taking the decision back states that the opt-in is off in the same call, and the
    // next run judges the change again.
    let opted_out = database
        .set_documentation_network(false)
        .expect("clear the network opt-in");
    assert!(opted_out.changed);
    assert_eq!(opted_out.module.status, ModuleStatus::Stale);
    let reason = opted_out
        .module
        .reason
        .as_deref()
        .expect("a stale module states why");
    assert!(
        reason.contains("network opt-in is off"),
        "the reason states the opt-in is off: {reason}"
    );
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis again");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(documentation.module.status, ModuleStatus::Completed);
    assert!(!documentation.module.network);
    assert_eq!(
        judged_outcome(&database, &fixture, DOCUMENTATION_CONTRACT),
        Some(("passed".to_owned(), CoverageState::Current)),
        "the run after the decision is taken back judges again"
    );
}

/// The documentation module's result as [`Database::analysis`] reports it.
fn documentation_result(database: &Database) -> reviewgraph_core::native::ModuleResult {
    database
        .analysis()
        .expect("read the module results")
        .into_iter()
        .find(|result| result.module == ModuleId::Documentation)
        .expect("the documentation module is reported")
}

#[test]
fn two_network_decisions_with_no_run_between_report_the_decision_that_stands() {
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_documentation(&mut database);
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(
        recorded_result(&path, "documentation").0.as_deref(),
        Some("completed"),
        "the local run recorded the result the decisions supersede"
    );

    // Two decisions with no run between them: the first invalidates the result it was made
    // after, and the second supersedes the first. The store must state the decision that
    // stands now, not the one it replaced.
    database
        .set_documentation_network(true)
        .expect("record the network opt-in");
    let opted_out = database
        .set_documentation_network(false)
        .expect("clear the network opt-in");
    assert!(opted_out.changed);
    assert!(!opted_out.module.network);
    assert_eq!(recorded_network(&path, "documentation"), 0);

    let (status, reason) = recorded_result(&path, "documentation");
    assert_eq!(
        status.as_deref(),
        Some("stale"),
        "the second decision still leaves the earlier result invalidated: {reason:?}"
    );
    let reason = reason.expect("a stale result states why");
    assert!(
        reason.contains("network opt-in is off now"),
        "the reason states the decision that stands now: {reason}"
    );
    assert!(
        !reason.contains("network opt-in is on"),
        "the superseded decision is no longer stated: {reason}"
    );
    assert!(
        reason.contains("no longer stands"),
        "the reason says why the earlier result does not stand: {reason}"
    );
    assert!(
        !reason.contains("; ") && !reason.contains(". "),
        "the reason is one sentence a person can read: {reason}"
    );

    // `analysis status` reports the same decision, never the one the store superseded.
    let module = documentation_result(&database);
    assert_eq!(module.status, ModuleStatus::Stale);
    assert_eq!(module.reason.as_deref(), Some(reason.as_str()));

    // So does the coverage the earlier decision invalidated.
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == DOCUMENTATION_CONTRACT)
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);
    match unit.staleness.as_ref().expect("a stale unit states why") {
        Staleness::ModuleInvalidated {
            reason: invalidated,
            status,
            ..
        } => {
            assert_eq!(*status, ModuleStatus::Stale);
            assert!(
                invalidated.contains("network opt-in is off now"),
                "the judgement states the decision that stands: {invalidated}"
            );
            assert!(
                !invalidated.contains("network opt-in is on"),
                "the judgement states no superseded decision: {invalidated}"
            );
        }
        other => panic!("the judgement is invalidated by the decision: {other:?}"),
    }

    // The positive case is unchanged: the opt-in on, then a run, states the opt-in on.
    database
        .set_documentation_network(true)
        .expect("record the network opt-in again");
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis with the opt-in on");
    let documentation = run_of(&runs, ModuleId::Documentation);
    assert_eq!(documentation.module.status, ModuleStatus::Failed);
    let reason = documentation
        .module
        .reason
        .as_deref()
        .expect("a failed module states why");
    assert!(
        reason.contains("network opt-in is on"),
        "the run states the decision it was made under: {reason}"
    );
    assert_eq!(
        recorded_result(&path, "documentation"),
        (
            Some(ModuleStatus::Failed.as_str().to_owned()),
            Some(reason.to_owned())
        )
    );
}

#[test]
fn a_flip_while_the_module_is_already_stale_still_states_the_decision_that_stands() {
    // A version-moved store is already `stale` for a reason of its own, so a decision that
    // moves on top of it must still be stated: the stale-ness it keeps must not swallow the
    // decision the module holds now.
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let path = {
        let mut database = Database::open(fixture.repo()).expect("open store");
        enable_documentation(&mut database);
        database
            .run_analysis(&fixture.candidate.id)
            .expect("run the analysis");
        database.path().to_path_buf()
    };
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    connection
        .execute_batch("UPDATE analysis_modules SET version = 2 WHERE module_id = 'documentation';")
        .expect("record the version the earlier build judged under");
    drop(connection);

    let mut database = Database::open(fixture.repo()).expect("reopen the store");
    let module = documentation_result(&database);
    assert_eq!(
        module.status,
        ModuleStatus::Stale,
        "the version move already reports stale"
    );
    let moved = module.reason.expect("a stale module states why");
    assert!(
        moved.contains("moved from 2 to 4"),
        "the stores states the move: {moved}"
    );

    database
        .set_documentation_network(true)
        .expect("record the network opt-in");
    let opted_out = database
        .set_documentation_network(false)
        .expect("clear the network opt-in");
    assert!(opted_out.changed);
    assert_eq!(
        opted_out.module.status,
        ModuleStatus::Stale,
        "the flip keeps the stale-ness it found"
    );

    let (status, reason) = recorded_result(&path, "documentation");
    assert_eq!(status.as_deref(), Some("stale"));
    let reason = reason.expect("a stale result states why");
    assert!(
        reason.contains("network opt-in is off now"),
        "the flip's wording is not swallowed by the stale-ness it found: {reason}"
    );
    assert!(
        !reason.contains("network opt-in is on"),
        "the superseded decision is no longer stated: {reason}"
    );

    // The stale-ness survives the flip: the module still reports `stale`, and the version
    // move is still what a reader is told to act on.
    let module = documentation_result(&database);
    assert_eq!(module.status, ModuleStatus::Stale);
    assert!(!module.network);
    assert!(
        module
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("moved from 2 to 4")),
        "the move is still stated: {:?}",
        module.reason
    );
}

#[test]
fn a_disable_that_clears_the_network_decision_states_that_it_was_cleared() {
    let fixture = repository(
        &[
            ("src/add.ts", EXPORTED_ADD),
            ("docs/api.md", DOCS_NAMING_ADD),
        ],
        &[("src/add.ts", EXPORTED_ADD_CHANGED)],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_documentation(&mut database);
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    database
        .set_documentation_network(true)
        .expect("record the network opt-in");
    let (status, reason) = recorded_result(&path, "documentation");
    assert_eq!(status.as_deref(), Some("stale"));
    assert!(
        reason
            .as_deref()
            .unwrap_or_default()
            .contains("network opt-in is on now"),
        "the opt-in staled the result: {reason:?}"
    );

    // The call that disables the module also clears the decision it holds, so the result it
    // invalidates states that decision as cleared instead of stating it as on.
    let disabled = database
        .set_module_enabled("documentation", false)
        .expect("disable the module");
    assert!(disabled.changed);
    assert_eq!(disabled.module.status, ModuleStatus::Skipped);
    assert_eq!(recorded_network(&path, "documentation"), 0);

    let (status, reason) = recorded_result(&path, "documentation");
    assert_eq!(
        status.as_deref(),
        Some("stale"),
        "the result stays invalidated: {reason:?}"
    );
    let reason = reason.expect("a stale result states why");
    assert!(
        reason.contains("disabled"),
        "the reason states the disablement: {reason}"
    );
    assert!(
        reason.contains("network opt-in") && reason.contains("was cleared"),
        "the reason states the decision that was cleared: {reason}"
    );
    assert!(
        !reason.contains("network opt-in is on"),
        "the cleared decision is no longer stated as on: {reason}"
    );

    // Re-enabling restores the module, not the decision: the module is enabled, the opt-in
    // is off, and no reason claims it is on. The judgement the module produced states the
    // same cleared decision.
    let enabled = database
        .set_module_enabled("documentation", true)
        .expect("enable the module again");
    assert!(enabled.changed);
    assert!(enabled.module.enabled);
    assert!(!enabled.module.network);
    assert_eq!(enabled.module.status, ModuleStatus::Stale);
    let reason = enabled
        .module
        .reason
        .as_deref()
        .expect("a stale module states why");
    assert!(
        !reason.contains("network opt-in is on"),
        "the cleared decision is not reported as on: {reason}"
    );
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == DOCUMENTATION_CONTRACT)
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);
    match unit.staleness.as_ref().expect("a stale unit states why") {
        Staleness::ModuleInvalidated {
            reason: invalidated,
            status,
            ..
        } => {
            assert_eq!(*status, ModuleStatus::Stale);
            assert!(
                invalidated.contains("was cleared")
                    && !invalidated.contains("network opt-in is on"),
                "the judgement states the decision that was cleared: {invalidated}"
            );
        }
        other => panic!("the judgement is invalidated by the disablement: {other:?}"),
    }
}

#[test]
fn disabling_a_module_with_no_network_decision_leaves_its_own_reason_as_it_was() {
    // Only a module that carried a network decision is restated by the call that clears it;
    // a module with none keeps the reason it recorded, exactly as before.
    let fixture = fixture();
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    let recorded = "the advisory cache is too old to judge the change";
    database
        .record_analysis_result("rules", "stale", Some(recorded))
        .expect("record a stale result");
    let before = recorded_result(&path, "rules");
    assert_eq!(before.1.as_deref(), Some(recorded));

    let disabled = database
        .set_module_enabled("rules", false)
        .expect("disable the rules module");
    assert!(disabled.changed);
    assert_eq!(disabled.module.status, ModuleStatus::Skipped);
    assert_eq!(
        recorded_result(&path, "rules"),
        before,
        "a module with no network decision keeps the reason it recorded"
    );
}

#[test]
fn the_registry_refuses_a_network_opt_in_for_a_disabled_module() {
    // The opt-in is a decision about a module that runs, and schema seventeen's CHECK holds
    // that in the table itself instead of trusting every writer: no row can record the
    // opt-in while the module is disabled.
    let fixture = fixture();
    let path = {
        let database = Database::open(fixture.repo()).expect("open store");
        database.path().to_path_buf()
    };
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let refused = connection
        .execute(
            "UPDATE analysis_modules SET network = 1 WHERE module_id = 'documentation'",
            [],
        )
        .expect_err("a disabled module cannot hold an opt-in");
    assert!(
        refused.to_string().contains("CHECK"),
        "the refusal is the table's constraint: {refused}"
    );
    assert_eq!(
        recorded_network(&path, "documentation"),
        0,
        "the refused write recorded nothing"
    );
    assert!(
        connection
            .execute(
                "UPDATE analysis_modules SET enabled = 0, network = 1
                  WHERE module_id = 'documentation'",
                [],
            )
            .is_err(),
        "one statement cannot leave a disabled row holding an opt-in"
    );

    // The row the store writes for a module that runs holds both facts, and measuring them
    // is one statement.
    connection
        .execute(
            "UPDATE analysis_modules SET enabled = 1, network = 1
              WHERE module_id = 'documentation'",
            [],
        )
        .expect("an enabled module holds the opt-in");
    assert_eq!(recorded_network(&path, "documentation"), 1);
    assert!(
        connection
            .execute(
                "UPDATE analysis_modules SET enabled = 0
                  WHERE module_id = 'documentation'",
                [],
            )
            .is_err(),
        "a row cannot be left disabled while its opt-in stands"
    );
    drop(connection);

    // The store's own lifecycle writers keep the two in step.
    let mut database = Database::open(fixture.repo()).expect("open store again");
    let cleared = database
        .set_module_enabled("documentation", false)
        .expect("disable the module");
    assert_eq!(cleared.module.status, ModuleStatus::Skipped);
    assert_eq!(
        recorded_network(&path, "documentation"),
        0,
        "disabling clears the opt-in in the same statement"
    );
}

#[test]
fn the_network_opt_in_is_recorded_only_for_the_documentation_module() {
    let fixture = fixture();
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();

    // The decision is a module's own, and the store writes it for the one module that has
    // a network path: no other row can record one.
    let change = database
        .set_documentation_network(true)
        .expect("record the opt-in");
    assert!(
        !change.module.enabled,
        "the module was not enabled by the opt-in"
    );
    assert_eq!(
        recorded_network(&path, "documentation"),
        0,
        "a disabled module holds no standing decision, so nothing was recorded"
    );
    let results = database.analysis().expect("read the module results");
    for result in results
        .iter()
        .filter(|result| result.module != ModuleId::Documentation)
    {
        assert!(
            !result.network,
            "`{}` has no network opt-in to record",
            result.module.as_str()
        );
    }

    // Enabling it first is what lets the decision be recorded.
    database
        .set_module_enabled("documentation", true)
        .expect("enable the module");
    let change = database
        .set_documentation_network(true)
        .expect("record the opt-in");
    assert!(change.module.network);
    assert_eq!(recorded_network(&path, "documentation"), 1);
    let repeating = database
        .set_documentation_network(true)
        .expect("repeat the opt-in");
    assert!(!repeating.changed, "repeating a decision writes nothing");
}

// ---------------------------------------------------------------------------
// The tests module: S9 and D6 — the static association, the gap it establishes,
// and the run that executes nothing.
// ---------------------------------------------------------------------------

use reviewgraph_core::native::tests::{ASSOCIATION_NOTE, DELETED_RULE, GAP_RULE};

/// The one check the tests module judges.
const REGRESSION_TESTS: &str = "correctness/regression_tests";

/// Enable the tests module, which D5 leaves opted out.
fn enable_tests(database: &mut Database) {
    database
        .set_module_enabled("tests", true)
        .expect("enable the tests module");
}

/// The wording a finding and a reason may never use: each states more than an
/// association proves.
const TESTS_FORBIDDEN: &[&str] = &["untested", "not covered", "will break", "unsafe"];

fn assert_no_test_claim(stated: &str, what: &str) {
    for forbidden in TESTS_FORBIDDEN {
        assert!(
            !stated.contains(forbidden),
            "{what} states `{forbidden}`, which an association cannot prove: {stated}"
        );
    }
}

#[test]
fn a_changed_test_naming_a_changed_declaration_is_one_association_and_no_finding() {
    let fixture = repository(
        &[(
            "src/render.ts",
            "export function render(node) { return node; }\n",
        )],
        &[
            (
                "src/render.ts",
                "export function render(node, label) { return node ?? label; }\n",
            ),
            (
                "tests/smoke.test.ts",
                "import { render } from '../src/render';\nrender(null, 'label');\n",
            ),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_tests(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.module.status, ModuleStatus::Completed);
    assert_eq!(
        tests.module.version, 2,
        "the analyzer shipped, so the module version moved"
    );
    assert_eq!(tests.commit, fixture.head);
    assert!(
        tests.findings.is_empty(),
        "an associated production change is not a finding: {:?}",
        tests.findings
    );
    let scan = tests.scan.expect("a completed run states what it read");
    assert_eq!(
        (
            scan.files_read,
            scan.source_files,
            scan.config_files,
            scan.artifact_files
        ),
        (2, 2, 0, 0),
        "the changed test file and the changed production file are what the module reads"
    );
    assert_eq!((scan.findings, scan.new_findings), (0, 0));
    let reason = tests
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    for expected in [
        "read 2 changed file(s) of a change holding 2 file(s): 1 in a test role, 1 in a \
         production role, 0 of them in both",
        "1 association(s)",
        "0 gap finding(s)",
        "`src/render.ts` is named by `tests/smoke.test.ts` (`render`)",
        ASSOCIATION_NOTE,
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }
    assert_no_test_claim(reason, "the module's reason");
    assert!(
        finding_rows(&path).is_empty(),
        "an associated production change stores no finding"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, REGRESSION_TESTS),
        Some(("passed".to_owned(), CoverageState::Current)),
        "the association the run established is what its check's pass rests on"
    );
}

#[test]
fn a_changed_production_file_no_changed_test_names_is_one_proposed_finding() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[(
            "src/parser.ts",
            "export function parse(input) {\n  return input;\n}\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_tests(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.module.status, ModuleStatus::Completed);
    assert_eq!(
        tests.findings.len(),
        1,
        "one changed production file with no associated changed test is one finding: {:?}",
        tests.findings
    );
    let finding = &tests.findings[0];
    assert_eq!(finding.rule, GAP_RULE);
    assert_eq!(finding.path, "src/parser.ts");
    assert_eq!(
        (finding.line_start, finding.line_end),
        (1, 1),
        "the finding carries the range of the declaration it read"
    );
    assert_eq!(finding.identifier, "parse");
    assert_eq!(
        finding.deduplication_key, "native:tests:unassociated:src/parser.ts",
        "the key names the module and the production path, so a rescan names the same row"
    );
    assert!(finding.new);

    let rows = finding_rows(&path);
    assert_eq!(rows.len(), 1, "one gap is one stored finding: {rows:?}");
    let (key, title, detail, status, first_seen) = &rows[0];
    assert_eq!(key, &finding.deduplication_key);
    assert!(
        title.contains("src/parser.ts"),
        "the title names the production path: {title}"
    );
    assert_eq!(status, "proposed", "D2: a native finding is proposed");
    assert_eq!(first_seen, &fixture.head);
    for expected in [
        "origin: native",
        "module: tests version 2",
        "rule_set: 2",
        "rule: tests/unassociated_production_change",
        "path: src/parser.ts",
        "declarations: parse at 1-1",
        "searched:",
        "no changed test file",
        "note: a static association says nothing about whether a test ran or passed",
    ] {
        assert!(detail.contains(expected), "`{detail}` carries `{expected}`");
    }
    assert_no_test_claim(detail, "the stored detail");

    let reason = tests
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(reason.contains("1 gap finding(s) (1 new)"), "{reason}");
    assert!(
        reason.contains("`src/parser.ts` has no changed test that names any declaration"),
        "{reason}"
    );
    assert_no_test_claim(reason, "the module's reason");
    assert_eq!(
        judged_outcome(&database, &fixture, REGRESSION_TESTS),
        Some(("failed".to_owned(), CoverageState::Current)),
        "the proposed finding is what its check's failure rests on"
    );
}

#[test]
fn a_changed_test_naming_nothing_from_the_change_yields_nothing() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[(
            "tests/unrelated.test.ts",
            "import { elsewhere } from '../lib';\ntest('x', () => elsewhere());\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_tests(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.module.status, ModuleStatus::Completed);
    assert!(
        tests.findings.is_empty(),
        "a changed test that names nothing from the change is no finding: {:?}",
        tests.findings
    );
    let reason = tests
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(reason.contains("0 association(s)"), "{reason}");
    assert!(
        reason.contains("0 in a production role"),
        "the change holds no production file to associate: {reason}"
    );
    assert!(
        finding_rows(&path).is_empty(),
        "nothing is stored for a test that names nothing"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, REGRESSION_TESTS),
        None,
        "with no changed production file there is nothing to judge, so the check stays unreviewed"
    );
}

#[test]
fn a_change_of_only_documentation_or_configuration_is_unsupported_and_names_the_classes() {
    let fixture = repository(
        &[
            ("README.md", "# Demo\n"),
            (
                "package.json",
                "{\n  \"name\": \"demo\",\n  \"version\": \"1.0.0\"\n}\n",
            ),
        ],
        &[
            ("README.md", "# Demo\n\nMore prose about the demo.\n"),
            (
                "package.json",
                "{\n  \"name\": \"demo\",\n  \"version\": \"1.1.0\"\n}\n",
            ),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_tests(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.module.status, ModuleStatus::Unsupported);
    let reason = tests
        .module
        .reason
        .as_deref()
        .expect("an unsupported module states why");
    for expected in [
        "no changed test file and no changed production source file",
        "source",
        "documentation",
        "configuration",
    ] {
        assert!(reason.contains(expected), "`{reason}` names `{expected}`");
    }
    assert!(
        tests.module.judgements.is_empty(),
        "nothing is judged off a change the module does not read"
    );
    assert!(finding_rows(&path).is_empty());
    assert_eq!(judged_outcome(&database, &fixture, REGRESSION_TESTS), None);
}

#[test]
fn a_changed_test_this_build_cannot_read_is_unreadable_and_never_absent() {
    let fixture = repository_of(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            Change::Text(
                "src/render.ts",
                "export function render(node) { return node; }\n",
            ),
            // The extension decides what the committed-tree readers try: the surface
            // reader only reads `*.ts`, so a binary JavaScript test file is what lets this
            // fixture exercise an unreadable test without a pre-existing reader failing
            // first.
            Change::Bytes("tests/render.test.js", NOT_TEXT),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_tests(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("an unreadable test file is reported, not a runtime failure");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.module.status, ModuleStatus::Completed);
    let reason = tests
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("tests/render.test.js"),
        "the unreadable test file is named: {reason}"
    );
    assert!(
        reason.contains("carry no readable text"),
        "it is reported as unreadable, never as absent: {reason}"
    );
    assert!(
        !reason.contains("0 changed test file(s)") || reason.contains("1 changed test file(s)"),
        "an unreadable test never turns into 'no tests changed': {reason}"
    );
    assert!(
        tests.findings.is_empty(),
        "an unreadable test may name any declaration, so no gap is established: {:?}",
        tests.findings
    );
    assert!(
        finding_rows(&path).is_empty(),
        "nothing is claimed off a test the module could not read"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, REGRESSION_TESTS),
        None,
        "an unreadable test is not a clean pass"
    );
    assert!(
        reason.contains("judges nothing"),
        "the run states why it judged nothing: {reason}"
    );
}

#[test]
fn a_production_change_stales_the_tests_judgement_and_a_rescan_adds_no_duplicate() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[(
            "src/parser.ts",
            "export function parse(input) { return input; }\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_tests(&mut database);
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    assert_eq!(finding_rows(&path).len(), 1);
    assert_eq!(
        judged_outcome(&database, &fixture, REGRESSION_TESTS),
        Some(("failed".to_owned(), CoverageState::Current))
    );

    // A rescan at the same head names the same finding instead of writing another.
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis again");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.findings.len(), 1);
    assert!(
        !tests.findings[0].new,
        "the store already held this finding"
    );
    assert_eq!(finding_rows(&path).len(), 1, "no duplicate row was written");

    // The production file the judgement read moves: it no longer describes the pinned
    // head, because source is a class the module declares.
    let moved_to = commit_changes(
        fixture.repo(),
        &[Change::Text(
            "src/parser.ts",
            "export function parse(input, label) { return input ?? label; }\n",
        )],
    );
    assert_ne!(moved_to, fixture.head);
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == REGRESSION_TESTS)
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);
    let moved = unit
        .staleness
        .as_ref()
        .expect("a stale unit states why")
        .message();
    assert!(
        moved.contains("source") && moved.contains("src/parser.ts"),
        "the unit states the class and the file that moved: {moved}"
    );

    // A rescan at the new head re-finds its own gap and writes no second row.
    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis at the new head");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.findings.len(), 1);
    assert!(!tests.findings[0].new, "the same gap at the same path");
    assert_eq!(finding_rows(&path).len(), 1);
    assert_eq!(
        judged_outcome(&database, &fixture, REGRESSION_TESTS),
        Some(("failed".to_owned(), CoverageState::Current)),
        "the rescan re-judges the gap its own scan re-found"
    );
}

#[test]
fn the_tests_module_executes_nothing_even_when_the_test_would_fail_if_run() {
    // The fixture's test would leave a file behind and abort if anything ran it: a test
    // runner, the package's own `test` script, or the test file itself.
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[
            (
                "src/render.ts",
                "export function render(node) { return node; }\n",
            ),
            (
                "tests/explosive.test.ts",
                "import fs from 'fs';\nfs.writeFileSync('side-effect.txt', 'the test ran');\nprocess.exit(1);\nthrow new Error('the test ran');\n",
            ),
            (
                "package.json",
                "{\n  \"name\": \"demo\",\n  \"scripts\": { \"test\": \"exit 1\" }\n}\n",
            ),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_tests(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("the module reads the test's text and runs no project code");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.module.status, ModuleStatus::Completed);
    assert_eq!(
        tests.scan.as_ref().map(|scan| scan.files_read),
        Some(2),
        "the module read the changed production file and the changed test file"
    );
    assert!(
        !fixture.repo().join("side-effect.txt").exists(),
        "the test file and the package script were never executed"
    );
    // The test's own text is never stored and no row claims what it would do.
    let stored = every_stored_text(&path);
    for forbidden in ["the test ran", "side-effect.txt", "exit 1"] {
        assert!(
            !stored.contains(forbidden),
            "the store carries `{forbidden}`, which only executing the test could produce"
        );
    }
    assert!(
        tests
            .findings
            .iter()
            .all(|finding| finding.rule == GAP_RULE || finding.rule == DELETED_RULE),
        "the only findings are static associations, never a test outcome: {:?}",
        tests.findings
    );
    let reason = tests
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(reason.contains(ASSOCIATION_NOTE), "{reason}");
}

#[test]
fn a_tests_judgement_recorded_under_the_no_analyzer_version_reports_stale_with_the_remedy() {
    let fixture = repository(
        &[("lib.ts", "export function value() { return 1; }\n")],
        &[(
            "src/parser.ts",
            "export function parse(input) { return input; }\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_tests(&mut database);
    database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");

    // A store that outlived its build recorded the version it judged under, in the
    // registry and on the unit that holds the judgement.
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    connection
        .execute_batch(&format!(
            "UPDATE analysis_modules SET version = 1 WHERE module_id = 'tests';
             UPDATE coverage_units SET module_version = 1
              WHERE check_id = '{REGRESSION_TESTS}';"
        ))
        .expect("move the recorded rule set version");
    drop(connection);

    let results = database.analysis().expect("read the module results");
    let tests = results
        .iter()
        .find(|result| result.module == ModuleId::Tests)
        .expect("the tests module is reported");
    assert_eq!(tests.status, ModuleStatus::Stale);
    assert_eq!(tests.version, 2);
    let reason = tests.reason.as_deref().expect("a stale module states why");
    assert!(
        reason.contains("moved from 1 to 2"),
        "the reason states the move: {reason}"
    );
    assert!(
        reason.contains("run analysis again"),
        "the reason states the remedy: {reason}"
    );
    let unit = units_of(&database, &fixture)
        .into_iter()
        .find(|unit| unit.judgement.check == REGRESSION_TESTS)
        .expect("the module judged its check");
    assert_eq!(unit.state, CoverageState::Stale);
    let moved = unit
        .staleness
        .as_ref()
        .expect("a stale unit states why")
        .message();
    assert!(
        moved.contains("tests") && moved.contains("version 2"),
        "the unit states the module version move: {moved}"
    );
}

#[test]
fn a_changed_test_whose_production_file_the_change_deletes_is_one_proposed_finding() {
    let fixture = repository_of(
        &[
            ("src/thing.ts", "export function thing() { return 1; }\n"),
            (
                "src/thing.test.ts",
                "import { thing } from './thing';\nthing();\n",
            ),
            ("lib.ts", "export function value() { return 1; }\n"),
        ],
        &[
            Change::Deleted("src/thing.ts"),
            Change::Text(
                "src/thing.test.ts",
                "import { thing } from './thing';\nthing();\n// the test still names it\n",
            ),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_tests(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.module.status, ModuleStatus::Completed);
    assert_eq!(
        tests.findings.len(),
        1,
        "the deleted production file its changed test names is one finding: {:?}",
        tests.findings
    );
    let finding = &tests.findings[0];
    assert_eq!(finding.rule, DELETED_RULE);
    assert_eq!(finding.path, "src/thing.ts");
    assert_eq!((finding.line_start, finding.line_end), (1, 1));
    assert_eq!(finding.identifier, "thing");
    assert_eq!(
        finding.deduplication_key,
        "native:tests:deleted:src/thing.ts:src/thing.test.ts"
    );

    let rows = finding_rows(&path);
    assert_eq!(
        rows.len(),
        1,
        "one deleted association is one row: {rows:?}"
    );
    let (_, title, detail, status, first_seen) = &rows[0];
    assert!(
        title.contains("src/thing.ts") && title.contains("src/thing.test.ts"),
        "{title}"
    );
    assert_eq!(status, "proposed");
    assert_eq!(first_seen, &fixture.head);
    for expected in [
        "rule: tests/associated_production_deleted",
        "path: src/thing.ts",
        "test: src/thing.test.ts",
        "at the base commit, which the head commit no longer carries",
        "note: a static association says nothing about whether a test ran or passed",
    ] {
        assert!(detail.contains(expected), "`{detail}` carries `{expected}`");
    }
    let reason = tests
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains(
            "`src/thing.test.ts` names thing declared at `src/thing.ts`, which the change deletes"
        ),
        "{reason}"
    );
    assert_no_test_claim(reason, "the module's reason");
    assert_eq!(
        judged_outcome(&database, &fixture, REGRESSION_TESTS),
        Some(("failed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn an_inline_test_file_is_one_read_path_and_plays_both_roles_in_words() {
    // One changed blob: a Rust source file whose change adds its own `#[cfg(test)]`
    // module. The file is read as a test and as production code, and that is one file.
    let fixture = repository(
        &[("src/render.rs", "pub fn render() -> u32 { 1 }\n")],
        &[(
            "src/render.rs",
            "pub fn render() -> u32 { 2 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn renders() {\n        assert_eq!(super::render(), 2);\n    }\n}\n",
        )],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_tests(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.module.status, ModuleStatus::Completed);
    assert!(
        tests.findings.is_empty(),
        "the file carries its own test, so no gap is reported: {:?}",
        tests.findings
    );
    let scan = tests.scan.expect("a completed run states what it read");
    assert_eq!(
        (
            scan.files_read,
            scan.source_files,
            scan.config_files,
            scan.artifact_files
        ),
        (1, 1, 0, 0),
        "one changed path is one file read, however many roles it plays"
    );
    assert_eq!((scan.findings, scan.new_findings), (0, 0));
    let reason = tests
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains(
            "read 1 changed file(s) of a change holding 1 file(s): 1 in a test role, 1 in a \
             production role, 1 of them in both"
        ),
        "the reason counts paths and states the two roles in words: {reason}"
    );
    assert!(
        reason.contains(
            "`src/render.rs` carries its own test module, so the changed test is \
                         the file itself"
        ),
        "{reason}"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, REGRESSION_TESTS),
        Some(("passed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn a_mixed_change_counts_each_path_once_though_one_file_plays_both_roles() {
    let fixture = repository(
        &[
            ("src/render.rs", "pub fn render() -> u32 { 1 }\n"),
            (
                "src/parser.ts",
                "export function parse(input) { return input; }\n",
            ),
        ],
        &[
            (
                "src/render.rs",
                "pub fn render() -> u32 { 2 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn renders() { assert_eq!(super::render(), 2); }\n}\n",
            ),
            (
                "src/parser.ts",
                "export function parse(input, label) { return input ?? label; }\n",
            ),
            (
                "tests/smoke.test.ts",
                "import { parse } from '../src/parser';\nparse(null, 'x');\n",
            ),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    enable_tests(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("run the analysis");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.module.status, ModuleStatus::Completed);
    assert!(
        tests.findings.is_empty(),
        "every changed production file is associated: {:?}",
        tests.findings
    );
    let scan = tests.scan.expect("a completed run states what it read");
    assert_eq!(
        (
            scan.files_read,
            scan.source_files,
            scan.config_files,
            scan.artifact_files
        ),
        (3, 3, 0, 0),
        "the inline-test file, the production file it is not, and the test file: three paths"
    );
    let reason = tests
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains(
            "read 3 changed file(s) of a change holding 3 file(s): 2 in a test role, 2 in a \
             production role, 1 of them in both"
        ),
        "the roles are stated beside the path count: {reason}"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, REGRESSION_TESTS),
        Some(("passed".to_owned(), CoverageState::Current))
    );
}

#[test]
fn an_unreadable_changed_test_suppresses_every_gap_kind_and_the_judgement() {
    // A deleted production file the changed test names, beside an unreadable changed
    // test: the unreadable test may name a declaration of any deleted file too, so
    // neither gap is established and the reason states what blocked the judgement.
    let fixture = repository_of(
        &[
            ("src/thing.ts", "export function thing() { return 1; }\n"),
            (
                "src/thing.test.ts",
                "import { thing } from './thing';\nthing();\n",
            ),
            ("lib.ts", "export function value() { return 1; }\n"),
        ],
        &[
            Change::Deleted("src/thing.ts"),
            Change::Text(
                "src/thing.test.ts",
                "import { thing } from './thing';\nthing();\n// still named\n",
            ),
            Change::Bytes("tests/broken.test.js", NOT_TEXT),
        ],
    );
    let mut database = Database::open(fixture.repo()).expect("open store");
    let path = database.path().to_path_buf();
    enable_tests(&mut database);

    let runs = database
        .run_analysis(&fixture.candidate.id)
        .expect("an unreadable test file is reported, not a runtime failure");
    let tests = run_of(&runs, ModuleId::Tests);
    assert_eq!(tests.module.status, ModuleStatus::Completed);
    assert!(
        tests.findings.is_empty(),
        "an unreadable changed test blocks every gap, including the deleted-production one: {:?}",
        tests.findings
    );
    assert!(
        finding_rows(&path).is_empty(),
        "no finding of either kind is stored"
    );
    let reason = tests
        .module
        .reason
        .as_deref()
        .expect("a completed run states what it did");
    assert!(
        reason.contains("tests/broken.test.js") && reason.contains("carry no readable text"),
        "the unreadable test is named: {reason}"
    );
    assert!(
        reason.contains("the change deletes 1 production source file(s): src/thing.ts"),
        "the deletion stays visible without a finding: {reason}"
    );
    assert!(
        reason.contains("judges nothing"),
        "the reason states that the unreadable test blocked the judgement: {reason}"
    );
    assert_eq!(
        judged_outcome(&database, &fixture, REGRESSION_TESTS),
        None,
        "an unreadable test is not a clean pass"
    );
}
