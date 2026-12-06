//! The native analysis module registry: schema sixteen, the D5 defaults per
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
    assert_eq!(schema_version(&path), 16, "a fresh store is schema sixteen");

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
        if definition.enabled_by_default() {
            assert_eq!(
                result.status,
                ModuleStatus::Unsupported,
                "`{}` has no analyzer yet",
                definition.id().as_str()
            );
            let reason = result.reason.as_deref().unwrap_or_default();
            assert!(reason.contains("no analyzer"), "{reason}");
        } else {
            assert_eq!(
                result.status,
                ModuleStatus::Skipped,
                "`{}` is opted out by default",
                definition.id().as_str()
            );
            let reason = result.reason.as_deref().unwrap_or_default();
            assert!(reason.contains("disabled"), "{reason}");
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
    assert_eq!(schema_version(&path), 16);
    assert_eq!(
        before
            .iter()
            .map(|(table, _)| (table.clone(), count(&path, table)))
            .collect::<Vec<(String, i64)>>(),
        before,
        "every row the schema-fifteen store held survives the upgrade"
    );

    let defaults: Vec<(String, i64, i64)> = MODULES
        .iter()
        .map(|definition| {
            (
                definition.id().as_str().to_owned(),
                i64::from(definition.enabled_by_default()),
                i64::from(definition.version()),
            )
        })
        .collect();
    let mut expected = defaults;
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

    // A store outliving its build: the version recorded for the module is not the one
    // the engine declares any more. Nothing else about the store moves.
    let recorded = {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        connection
            .execute_batch(
                "UPDATE analysis_modules SET version = version + 1 WHERE module_id = 'secrets';",
            )
            .expect("move the recorded module version");
        connection
            .query_row(
                "SELECT version FROM analysis_modules WHERE module_id = 'secrets'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .expect("read the recorded version")
    };
    let secrets_version = MODULES
        .iter()
        .find(|definition| definition.id() == ModuleId::Secrets)
        .expect("the secrets module")
        .version();
    assert_ne!(recorded, secrets_version, "the fixture really moved it");

    let results = database.analysis().expect("read the module results");
    let secrets = results
        .iter()
        .find(|result| result.module == ModuleId::Secrets)
        .expect("the secrets module is reported");
    assert_eq!(secrets.status, ModuleStatus::Stale);
    let reason = secrets.reason.as_deref().unwrap_or_default();
    assert!(reason.contains(&recorded.to_string()), "{reason}");
    assert!(reason.contains(&secrets_version.to_string()), "{reason}");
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
            recorded: judged,
            declared,
        } => {
            assert_eq!(module, "secrets");
            assert_eq!(*judged, recorded);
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
