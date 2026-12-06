//! The coverage model of FR-28: one current judgement per (candidate, check),
//! its recorded dependencies, and the invalidation derived from them.
//!
//! Every fixture is a real Git repository in a temporary directory, and every
//! assertion reads the rows the store actually wrote: a judgement is current at
//! the head it was made at, and only a dependency that moved makes it stale.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use reviewgraph_core::catalog::{self, Observation, Outcome};
use reviewgraph_core::contract::Document;
use reviewgraph_core::route::{DeclaredObservation, ReviewSelection, RoutingPlan};
use reviewgraph_storage::{
    Candidate, Claim, CoverageState, CoverageSubmission, Database, Error, Finding, Job, NewFinding,
    OpenCandidate, RecordedCoverage, Staleness, database_path,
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

/// The environment fixture file, spelled in parts so no tool mistakes it for a real
/// one.
const ENVIRONMENT_FILE: &str = concat!(".", "en", "v.local");

/// Stage a path even when Git's ignore rules match it: environment files commonly
/// carry such a rule, and the fixture needs the file tracked to move it.
fn force_stage(repo: &Path, path: &str) {
    git(repo, &["add", "-f", path]);
}

fn count(path: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

/// The coverage history rows, as `(check, outcome, judged_commit, superseded_by)`.
fn history_rows(path: &Path) -> Vec<(String, Option<String>, String, Option<i64>)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare(
            "SELECT check_id, outcome, judged_commit, superseded_by
               FROM coverage_history ORDER BY id",
        )
        .expect("prepare the history query")
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("query the history")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the history")
}

/// Every recorded dependency, as `(kind, value)` in recorded order.
fn dependency_rows(path: &Path) -> Vec<(String, String)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare("SELECT kind, value FROM coverage_dependencies ORDER BY unit_id, position")
        .expect("prepare the dependency query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query the dependencies")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the dependencies")
}

/// The check, its unit's stored outcome and its stored catalog version.
fn unit_rows(path: &Path) -> Vec<(String, Option<String>, String)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare("SELECT check_id, outcome, check_version FROM coverage_units ORDER BY check_id")
        .expect("prepare the unit query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the units")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the units")
}

/// A repository whose candidate is pinned at a change that modified one symbol.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: Candidate,
    /// The commit the candidate's branch is pinned at.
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
    write(repo, "util.ts", "export function utility() { return 0; }\n");
    write(repo, "ops/deploy.yaml", "replicas: 1\n");
    let base = commit(repo, "base");
    write(
        repo,
        "lib.ts",
        "export function value() { return 3; }\nexport function helper() { return 2; }\n",
    );
    write(repo, "ops/deploy.yaml", "replicas: 2\n");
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

fn record(
    database: &mut Database,
    fixture: &Fixture,
    check: &str,
    commit: &str,
    outcome: &str,
    evidence: &[&str],
    historical: bool,
) -> Result<RecordedCoverage, Error> {
    submit(
        database, fixture, check, commit, outcome, evidence, None, None, historical,
    )
}

/// Record a submission that also states the non-pass detail its outcome needs.
///
/// `reason` is what a `not_applicable` check states, `missing` what an
/// `inconclusive` one is missing; both are refused when the outcome needs them and
/// they are blank.
#[allow(clippy::too_many_arguments)]
fn submit(
    database: &mut Database,
    fixture: &Fixture,
    check: &str,
    commit: &str,
    outcome: &str,
    evidence: &[&str],
    reason: Option<&str>,
    missing: Option<&str>,
    historical: bool,
) -> Result<RecordedCoverage, Error> {
    database.record_coverage(
        &fixture.candidate.id,
        check,
        commit,
        CoverageSubmission {
            outcome,
            evidence,
            reason,
            missing,
            historical,
        },
    )
}

/// Store one finding of the fixture's candidate at `commit`, so a `failed` outcome
/// has the finding FR-28 requires behind it.
fn seed_finding(database: &mut Database, fixture: &Fixture, commit: &str, key: &str) -> Finding {
    let scope = "lib.ts#value";
    let title = format!("{key} finding");
    let detail = format!("evidence for {key}");
    let fingerprint = format!("fingerprint-{key}");
    database
        .record_finding(&NewFinding {
            candidate: &fixture.candidate.id,
            deduplication_key: key,
            state: "open",
            first_seen_commit: commit,
            evidence_fingerprint: &fingerprint,
            title: &title,
            detail: &detail,
            symbols: &[scope],
        })
        .expect("record the finding")
}

/// Every evidence name the check's record declares.
///
/// A claim names the whole set its check's row states, so a fixture that judges an
/// arbitrary check uses what that check's row actually requires.
fn declared_evidence(check: &str) -> Vec<&'static str> {
    catalog::required_evidence(catalog::get(check).expect("the check is in the catalog"))
}

fn state_of<'a>(
    units: &'a [reviewgraph_storage::CoverageUnit],
    check: &str,
) -> &'a reviewgraph_storage::CoverageUnit {
    units
        .iter()
        .find(|unit| unit.judgement.check == check)
        .unwrap_or_else(|| panic!("`{check}` is stored; units: {units:?}"))
}

/// Submit a router job at `commit` and claim it.
fn claimed_router_job(database: &mut Database, fixture: &Fixture, commit: &str) -> (Job, String) {
    let submitted = database
        .submit_job(&fixture.candidate.id, commit, "route")
        .expect("submit a router job");
    match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the router job")
    {
        Claim::Claimed { job, token } => {
            assert_eq!(job.id, submitted.job.id);
            (job, token)
        }
        other => panic!("expected a claimed router job, got {other:?}"),
    }
}

/// A plan for one lens and its checks, with the observation that makes them
/// applicable declared because the engine cannot read it.
fn plan(
    fixture: &Fixture,
    commit: &str,
    lens: &str,
    checks: &[&str],
    observation: Observation,
) -> RoutingPlan {
    RoutingPlan {
        candidate_id: fixture.candidate.id.clone(),
        commit: commit.to_owned(),
        risk: "medium".to_owned(),
        reviews: vec![ReviewSelection {
            lens: lens.to_owned(),
            checks: checks.iter().map(|check| (*check).to_owned()).collect(),
            symbols: Vec::new(),
            reason: None,
        }],
        skipped: Vec::new(),
        declared: vec![DeclaredObservation {
            observation,
            reason: "the change shows it".to_owned(),
        }],
    }
}

#[test]
fn a_judgement_at_the_pinned_head_is_current_and_records_its_dependencies() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");

    // A symbol-scoped check records the changed symbols and not the file kind it
    // does not read.
    let symbol_scoped = record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
        false,
    )
    .expect("record a judgement at the pinned head");
    assert!(!symbol_scoped.duplicate);
    assert!(!symbol_scoped.historical);
    assert_eq!(symbol_scoped.state, CoverageState::Current);
    assert_eq!(symbol_scoped.judgement.candidate_id, fixture.candidate.id);
    assert_eq!(
        symbol_scoped.judgement.check,
        "correctness/behavior_contract"
    );
    assert_eq!(symbol_scoped.judgement.outcome, Some(Outcome::Passed));
    assert_eq!(symbol_scoped.judgement.judged_commit, fixture.head);
    assert_eq!(
        symbol_scoped.judgement.check_version,
        catalog::get("correctness/behavior_contract")
            .expect("the record resolves")
            .version()
    );
    assert_eq!(
        symbol_scoped.judgement.evidence,
        ["intended-vs-observed"],
        "the evidence ids it rests on are recorded as submitted"
    );
    assert_eq!(
        symbol_scoped.judgement.symbols,
        ["lib.ts#value"],
        "the symbol the judgement rests on, as the check's dependency reads"
    );
    assert_eq!(
        symbol_scoped.judgement.path_kinds,
        Vec::<String>::new(),
        "a symbol-scoped check records no file dependency"
    );

    // A file-scoped check records the changed file and no symbol.
    let file_scoped = submit(
        &mut database,
        &fixture,
        "security/crypto",
        &fixture.head,
        "not_applicable",
        &[],
        Some("the change adds no cryptographic material"),
        None,
        false,
    )
    .expect("record a second judgement");
    assert_eq!(file_scoped.judgement.outcome, Some(Outcome::NotApplicable));
    assert_eq!(
        file_scoped.judgement.path_kinds,
        ["configuration"],
        "the file dependency is the path kind the check declares"
    );
    assert_eq!(file_scoped.judgement.symbols, Vec::<String>::new());

    // Both units are current at the head they were judged at.
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the candidate's coverage");
    assert_eq!(units.len(), 2, "{units:?}");
    for unit in &units {
        assert_eq!(unit.state, CoverageState::Current);
        assert_eq!(unit.staleness, None);
    }
    assert_eq!(unit_rows(database.path()).len(), 2);
    assert_eq!(
        dependency_rows(database.path()),
        vec![
            ("symbol".to_owned(), "lib.ts#value".to_owned()),
            ("path_kind".to_owned(), "configuration".to_owned()),
        ]
    );
    assert_eq!(count(database.path(), "coverage_evidence"), 1);
    assert_eq!(count(database.path(), "coverage_history"), 0);
    let mut reopened = Database::open(repo).expect("reopen the store");
    assert_eq!(
        reopened
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage again"),
        units,
        "a read derives the state and rewrites nothing"
    );
}

#[test]
fn changing_a_symbol_the_check_declares_makes_it_stale_and_the_router_refuses_it() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
        false,
    )
    .expect("record a judgement");

    // A later commit changes the very symbol the judgement depended on.
    write(
        repo,
        "lib.ts",
        "export function value() { return 5; }\nexport function helper() { return 2; }\n",
    );
    let moved = commit(repo, "change value again");

    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the candidate's coverage");
    let unit = state_of(&units, "correctness/behavior_contract");
    assert_eq!(unit.state, CoverageState::Stale);
    assert_eq!(
        unit.staleness,
        Some(Staleness::Symbol {
            id: "lib.ts#value".to_owned()
        }),
        "the moved dependency is named"
    );
    assert!(
        unit.staleness
            .as_ref()
            .expect("stale has a reason")
            .message()
            .contains("lib.ts#value"),
        "{:?}",
        unit.staleness
    );

    // The plan for that check is refused, and the refusal is recorded as history.
    let (router, token) = claimed_router_job(&mut database, &fixture, &moved);
    let plan = plan(
        &fixture,
        &moved,
        "correctness",
        &["correctness/behavior_contract"],
        Observation::BehaviorChange,
    );
    let error = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect_err("a stale judgement is not a current verdict");
    match &error {
        Error::RouteCoverageStale { check, reason } => {
            assert_eq!(check, "correctness/behavior_contract");
            assert!(reason.contains("lib.ts#value"), "{reason}");
            assert!(reason.contains("correctness/behavior_contract"), "{reason}");
        }
        other => panic!("unexpected refusal {other:?}"),
    }
    assert_eq!(count(database.path(), "routing_decisions"), 0);
    assert_eq!(
        count(database.path(), "jobs"),
        1,
        "no review work is enqueued for a refused plan"
    );
    let refusals = database.route_refusals().expect("list the refusals");
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0].job_id, router.id);
    assert_eq!(refusals[0].check, "correctness/behavior_contract");
    assert!(refusals[0].reason.contains("lib.ts#value"));

    // Re-judging at the current head makes the same check routable again.
    let judged = record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &moved,
        "passed",
        &["intended-vs-observed"],
        false,
    )
    .expect("re-judge at the current head");
    assert_eq!(judged.state, CoverageState::Current);
    let routed = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect("the re-judged check routes on the same claim");
    assert!(!routed.duplicate);
}

#[test]
fn a_change_outside_the_judged_surface_keeps_the_unit_current() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
        false,
    )
    .expect("record a symbol-scoped judgement");
    record(
        &mut database,
        &fixture,
        "security/crypto",
        &fixture.head,
        "passed",
        &["assets-and-config"],
        false,
    )
    .expect("record a file-scoped judgement");

    // A file the judgement never touched changes, and it is outside both
    // dependency sets, so neither unit is invalidated: unrelated coverage keeps
    // its state (AC-40).
    write(repo, "util.ts", "export function utility() { return 7; }\n");
    commit(repo, "unrelated change");

    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the candidate's coverage");
    assert_eq!(units.len(), 2);
    for unit in &units {
        assert_eq!(
            unit.state,
            CoverageState::Current,
            "`{}` keeps its state: {:?}",
            unit.judgement.check,
            unit.staleness
        );
    }
}

#[test]
fn a_file_dependency_moves_file_coverage_and_leaves_symbol_coverage() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
        false,
    )
    .expect("record a symbol-scoped judgement");
    record(
        &mut database,
        &fixture,
        "security/crypto",
        &fixture.head,
        "passed",
        &["assets-and-config"],
        false,
    )
    .expect("record a file-scoped judgement");

    // A new definition in the judged source file is uncovered scope, not a stale
    // dependency: the symbol the check recorded did not move, and a source file is
    // not a configuration path the file-scoped check declares.
    write(
        repo,
        "lib.ts",
        "export function value() { return 3; }\nexport function helper() { return 2; }\nexport function extra() { return 9; }\n",
    );
    commit(repo, "add extra");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the candidate's coverage");
    for check in ["correctness/behavior_contract", "security/crypto"] {
        assert_eq!(
            state_of(&units, check).state,
            CoverageState::Current,
            "`{check}` keeps its state"
        );
    }

    // A configuration path moves the kind-wide dependency and leaves the
    // symbol-scoped check alone.
    write(repo, "ops/deploy.yaml", "replicas: 3\n");
    commit(repo, "change deploy");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the candidate's coverage");
    let files = state_of(&units, "security/crypto");
    assert_eq!(files.state, CoverageState::Stale);
    assert_eq!(
        files.staleness,
        Some(Staleness::PathKind {
            kind: reviewgraph_core::paths::PathKind::Configuration,
            files: vec!["ops/deploy.yaml".to_owned()],
        })
    );
    let symbols = state_of(&units, "correctness/behavior_contract");
    assert_eq!(symbols.state, CoverageState::Current, "{symbols:?}");
}

#[test]
fn a_check_definition_change_stales_only_the_units_whose_check_changed() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
        false,
    )
    .expect("record the first unit");
    record(
        &mut database,
        &fixture,
        "security/crypto",
        &fixture.head,
        "passed",
        &["assets-and-config"],
        false,
    )
    .expect("record the second unit");

    // A store whose judgement of `security/crypto` was recorded under an earlier
    // definition of that check, with no catalog-wide bump involved.
    let older = "0000000000000001";
    {
        let connection =
            rusqlite::Connection::open(database.path()).expect("open the store directly");
        connection
            .execute(
                "UPDATE coverage_units SET check_version = ?1 WHERE check_id = 'security/crypto'",
                [older],
            )
            .expect("simulate a judgement recorded under an earlier definition");
    }

    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the candidate's coverage");
    let moved = state_of(&units, "security/crypto");
    assert_eq!(moved.state, CoverageState::Stale);
    assert_eq!(
        moved.staleness,
        Some(Staleness::CheckVersion {
            judged: older.to_owned(),
            installed: catalog::get("security/crypto")
                .expect("the record resolves")
                .version(),
        })
    );
    let kept = state_of(&units, "correctness/behavior_contract");
    assert_eq!(kept.state, CoverageState::Current, "{kept:?}");

    // A plan naming the stale check is refused, naming the version change.
    let (router, token) = claimed_router_job(&mut database, &fixture, &fixture.head);
    let stale_plan = plan(
        &fixture,
        &fixture.head,
        "security",
        &["security/crypto"],
        Observation::SensitiveAsset,
    );
    let error = database
        .submit_route(repo, &router.id, &token, &stale_plan)
        .expect_err("the check's definition changed under the judgement");
    let message = error.to_string();
    assert!(message.contains("security/crypto"), "{message}");
    assert!(message.contains("definition changed"), "{message}");

    // The unrelated unit is routable on the same claim, so only dependent
    // coverage was invalidated.
    let routed = database
        .submit_route(
            repo,
            &router.id,
            &token,
            &plan(
                &fixture,
                &fixture.head,
                "correctness",
                &["correctness/behavior_contract"],
                Observation::BehaviorChange,
            ),
        )
        .expect("the unrelated unit is still current");
    assert!(!routed.duplicate);
    assert_eq!(
        database.route_refusals().expect("list the refusals").len(),
        1
    );
}

#[test]
fn an_unreviewed_check_is_routable_and_only_a_stale_judgement_blocks() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");

    // Nothing was judged for `correctness/edge_cases`, which is what routing is
    // for: the plan routes.
    let (router, token) = claimed_router_job(&mut database, &fixture, &fixture.head);
    let routed = database
        .submit_route(
            repo,
            &router.id,
            &token,
            &plan(
                &fixture,
                &fixture.head,
                "correctness",
                &["correctness/edge_cases"],
                Observation::BehaviorChange,
            ),
        )
        .expect("an unreviewed check is routable");
    assert!(!routed.duplicate);
    assert_eq!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage"),
        Vec::new(),
        "routing records no coverage judgement of its own"
    );
}

#[test]
fn not_applicable_and_inconclusive_are_stored_and_reported_as_themselves() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let not_applicable = submit(
        &mut database,
        &fixture,
        "resilience/slo_compliance",
        &fixture.head,
        "not_applicable",
        &["slo-definition"],
        Some("the repository declares no SLO"),
        None,
        false,
    )
    .expect("record not_applicable");
    let inconclusive = submit(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "inconclusive",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        None,
        Some("the tests read an unseeded clock"),
        false,
    )
    .expect("record inconclusive");

    assert_eq!(
        not_applicable.judgement.outcome,
        Some(Outcome::NotApplicable)
    );
    assert_eq!(inconclusive.judgement.outcome, Some(Outcome::Inconclusive));
    assert!(!Outcome::NotApplicable.is_pass());
    assert!(!Outcome::Inconclusive.is_pass());

    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let stored: Vec<(String, Option<Outcome>)> = units
        .iter()
        .map(|unit| (unit.judgement.check.clone(), unit.judgement.outcome))
        .collect();
    assert_eq!(
        stored,
        vec![
            (
                "correctness/test_determinism".to_owned(),
                Some(Outcome::Inconclusive)
            ),
            (
                "resilience/slo_compliance".to_owned(),
                Some(Outcome::NotApplicable)
            ),
        ],
        "both stay visible as themselves, neither as a pass"
    );
    assert_eq!(
        unit_rows(database.path())
            .into_iter()
            .map(|(check, outcome, _)| (check, outcome))
            .collect::<Vec<_>>(),
        vec![
            (
                "correctness/test_determinism".to_owned(),
                Some("inconclusive".to_owned())
            ),
            (
                "resilience/slo_compliance".to_owned(),
                Some("not_applicable".to_owned())
            ),
        ]
    );
}

#[test]
fn the_history_keeps_the_superseded_judgement() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
        false,
    )
    .expect("record the first judgement");
    let unit_id: i64 = {
        let connection =
            rusqlite::Connection::open(database.path()).expect("open the store directly");
        connection
            .query_row("SELECT id FROM coverage_units", [], |row| row.get(0))
            .expect("read the unit id")
    };

    write(
        repo,
        "lib.ts",
        "export function value() { return 5; }\nexport function helper() { return 2; }\n",
    );
    let moved = commit(repo, "change value again");
    seed_finding(&mut database, &fixture, &moved, "failure");
    let superseding = record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &moved,
        "failed",
        &["intended-vs-observed"],
        false,
    )
    .expect("supersede the judgement at the new head");
    assert!(!superseding.duplicate);
    assert_eq!(superseding.state, CoverageState::Current);
    assert_eq!(superseding.judgement.judged_commit, moved);

    assert_eq!(
        history_rows(database.path()),
        vec![(
            "correctness/behavior_contract".to_owned(),
            Some("passed".to_owned()),
            fixture.head.clone(),
            Some(unit_id)
        )],
        "the superseded judgement stays visible"
    );
    assert_eq!(count(database.path(), "coverage_units"), 1);
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    let superseded_at: Option<String> = connection
        .query_row("SELECT superseded_at FROM coverage_history", [], |row| {
            row.get(0)
        })
        .expect("read the superseded time");
    assert!(superseded_at.is_some());
    let history_dependencies: Vec<(String, String)> = connection
        .prepare("SELECT kind, value FROM coverage_history_dependencies ORDER BY position")
        .expect("prepare the history dependency query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query the history dependencies")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the history dependencies");
    assert_eq!(
        history_dependencies,
        vec![("symbol".to_owned(), "lib.ts#value".to_owned())],
        "the superseded judgement keeps the dependencies it rested on"
    );
}

#[test]
fn a_judgement_at_a_commit_that_is_not_the_pinned_head_needs_the_historical_flag() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    write(
        repo,
        "lib.ts",
        "export function value() { return 5; }\nexport function helper() { return 2; }\n",
    );
    let moved = commit(repo, "change value again");

    let error = record(
        &mut database,
        &fixture,
        "maintainability/dead_code",
        &fixture.head,
        "passed",
        &["reachability", "entrypoints-exports", "dynamic-dispatch"],
        false,
    )
    .expect_err("the candidate is pinned at a newer commit");
    match &error {
        Error::CoverageCommitNotHead {
            candidate,
            commit,
            head,
        } => {
            assert_eq!(candidate, &fixture.candidate.id);
            assert_eq!(commit, &fixture.head);
            assert_eq!(head, &moved);
        }
        other => panic!("unexpected refusal {other:?}"),
    }
    assert!(error.to_string().contains(&moved), "{error}");
    assert_eq!(count(database.path(), "coverage_units"), 0);
    assert_eq!(count(database.path(), "coverage_history"), 0);

    let historical = record(
        &mut database,
        &fixture,
        "maintainability/dead_code",
        &fixture.head,
        "passed",
        &["reachability", "entrypoints-exports", "dynamic-dispatch"],
        true,
    )
    .expect("a stated historical record is accepted");
    assert!(historical.historical);
    assert!(!historical.duplicate);
    assert_eq!(
        historical.state,
        CoverageState::Unreviewed,
        "a historical record never becomes the current judgement"
    );
    assert_eq!(count(database.path(), "coverage_units"), 0);
    assert_eq!(
        history_rows(database.path()),
        vec![(
            "maintainability/dead_code".to_owned(),
            Some("passed".to_owned()),
            fixture.head.clone(),
            None
        )]
    );
    assert_eq!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage"),
        Vec::new()
    );
}

#[test]
fn recording_the_same_judgement_twice_is_idempotent_and_a_different_one_supersedes() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let first = record(
        &mut database,
        &fixture,
        "security/crypto",
        &fixture.head,
        "passed",
        &["assets-and-config"],
        false,
    )
    .expect("record the judgement");
    let repeat = record(
        &mut database,
        &fixture,
        "security/crypto",
        &fixture.head,
        "passed",
        &["assets-and-config"],
        false,
    )
    .expect("a repeat is idempotent");
    assert!(repeat.duplicate);
    assert_eq!(repeat.judgement, first.judgement);
    assert_eq!(count(database.path(), "coverage_units"), 1);
    assert_eq!(count(database.path(), "coverage_history"), 0);
    assert_eq!(count(database.path(), "coverage_evidence"), 1);

    // A different judgement at the same head supersedes with history.
    seed_finding(&mut database, &fixture, &fixture.head, "a-failure");
    let different = record(
        &mut database,
        &fixture,
        "security/crypto",
        &fixture.head,
        "failed",
        &["assets-and-config"],
        false,
    )
    .expect("a different judgement supersedes");
    assert!(!different.duplicate);
    assert_eq!(different.judgement.outcome, Some(Outcome::Failed));
    assert_eq!(count(database.path(), "coverage_units"), 1);
    assert_eq!(count(database.path(), "coverage_history"), 1);
    assert_eq!(
        unit_rows(database.path()),
        vec![(
            "security/crypto".to_owned(),
            Some("failed".to_owned()),
            catalog::get("security/crypto")
                .expect("the record resolves")
                .version()
        )]
    );
    // A repeat of a judgement that is already history is that judgement, so it
    // adds no second history row.
    let repeat_history = record(
        &mut database,
        &fixture,
        "security/crypto",
        &fixture.head,
        "passed",
        &["assets-and-config"],
        true,
    )
    .expect("a repeat of the stored history is accepted");
    assert!(repeat_history.duplicate);
    assert_eq!(count(database.path(), "coverage_history"), 1);

    // A different historical judgement is kept beside the current one without
    // becoming it.
    let historical = submit(
        &mut database,
        &fixture,
        "security/crypto",
        &fixture.head,
        "inconclusive",
        &["assets-and-config"],
        None,
        Some("no key material was readable"),
        true,
    )
    .expect("a different historical record is accepted");
    assert!(!historical.duplicate);
    assert!(historical.historical);
    assert_eq!(count(database.path(), "coverage_history"), 2);
    assert_eq!(
        unit_rows(database.path())[0].1,
        Some("failed".to_owned()),
        "a historical record never overwrites the current judgement"
    );
}

#[test]
fn an_unknown_outcome_or_check_is_refused_and_nothing_is_written() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");

    let error = record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "approved",
        &["intended-vs-observed"],
        false,
    )
    .expect_err("`approved` is not an outcome the record defines");
    match &error {
        Error::UnknownOutcome { check, outcome } => {
            assert_eq!(check, "correctness/behavior_contract");
            assert_eq!(outcome, "approved");
        }
        other => panic!("unexpected refusal {other:?}"),
    }
    assert!(error.to_string().contains("not_applicable"), "{error}");

    let error = record(
        &mut database,
        &fixture,
        "correctness/not_a_check",
        &fixture.head,
        "passed",
        &[],
        false,
    )
    .expect_err("the catalog defines no such check");
    assert!(matches!(&error, Error::UnknownCheck { check } if check == "correctness/not_a_check"));

    assert_eq!(count(database.path(), "coverage_units"), 0);
    assert_eq!(count(database.path(), "coverage_history"), 0);

    // The store is the same store the fixture describes.
    assert_eq!(database_path(repo).expect("database path"), database.path());
}

/// A repository whose judged change touched a source file, a test, a migration,
/// a deploy file and an SLO file, so every declared dependency scope has a member.
fn fixture_with_paths() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    write(
        repo,
        "tests/value.test.ts",
        "import { readFileSync } from 'node:fs';\nreadFileSync('tests/fixtures/seed.txt');\n",
    );
    write(repo, "tests/fixtures/seed.txt", "seed one\n");
    write(
        repo,
        "db/migrations/001_add.sql",
        "alter table thing add column extra int;\n",
    );
    write(repo, "ops/deploy.yaml", "replicas: 1\n");
    write(repo, "ops/slo.yaml", "target: 99.9\n");
    write(repo, "notes/lunch.md", "lunch: soup\n");
    let base = commit(repo, "base");
    write(repo, "lib.ts", "export function value() { return 2; }\n");
    write(
        repo,
        "tests/value.test.ts",
        "import { readFileSync } from 'node:fs';\nreadFileSync('tests/fixtures/seed.txt');\ntest('value', () => {});\n",
    );
    write(
        repo,
        "db/migrations/001_add.sql",
        "alter table thing add column extra bigint;\n",
    );
    write(repo, "ops/deploy.yaml", "replicas: 2\n");
    write(repo, "ops/slo.yaml", "target: 99.95\n");
    let head = commit(repo, "judged change");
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
fn a_touched_file_the_check_does_not_declare_does_not_stale_test_coverage() {
    let fixture = fixture_with_paths();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "passed",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        false,
    )
    .expect("record the test judgement");

    // The judged change touched `lib.ts`, but a determinism check depends on the
    // test, fixture and configuration kinds, not on source files.
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "correctness/test_determinism");
    assert_eq!(
        unit.judgement.path_kinds,
        ["configuration", "data", "environment", "fixture", "test"],
        "the declared kinds are the file dependency"
    );
    assert_eq!(unit.judgement.symbols, Vec::<String>::new());

    write(repo, "lib.ts", "export function value() { return 4; }\n");
    commit(repo, "change lib again");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage again");
    let unit = state_of(&units, "correctness/test_determinism");
    assert_eq!(
        unit.state,
        CoverageState::Current,
        "an undeclared file moving does not stale the check: {:?}",
        unit.staleness
    );
}

#[test]
fn a_changed_fixture_stales_the_test_check_and_the_router_refuses_it() {
    let fixture = fixture_with_paths();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "passed",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        false,
    )
    .expect("record the test judgement");

    // The fixture is a file of a kind the check declares, so editing it invalidates
    // the judgement whatever the test does with it.
    write(repo, "tests/fixtures/seed.txt", "seed two\n");
    let moved = commit(repo, "change the seed");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "correctness/test_determinism");
    assert_eq!(unit.state, CoverageState::Stale, "{unit:?}");
    assert_eq!(
        unit.staleness,
        Some(Staleness::PathKind {
            kind: reviewgraph_core::paths::PathKind::Fixture,
            files: vec!["tests/fixtures/seed.txt".to_owned()],
        })
    );

    let (router, token) = claimed_router_job(&mut database, &fixture, &moved);
    let error = database
        .submit_route(
            repo,
            &router.id,
            &token,
            &plan(
                &fixture,
                &moved,
                "correctness",
                &["correctness/test_determinism"],
                Observation::UncontrolledTestInput,
            ),
        )
        .expect_err("the fixture the judgement rested on moved");
    assert!(
        matches!(&error, Error::RouteCoverageStale { check, .. } if check == "correctness/test_determinism"),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("tests/fixtures/seed.txt"),
        "{error}"
    );
}

#[test]
fn editing_a_note_does_not_stale_test_rollback_or_slo_coverage() {
    let fixture = fixture_with_paths();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    for check in [
        "correctness/test_determinism",
        "resilience/rollback_reversibility",
        "resilience/slo_compliance",
    ] {
        record(
            &mut database,
            &fixture,
            check,
            &fixture.head,
            "passed",
            &declared_evidence(check),
            false,
        )
        .expect("record a judgement");
    }

    // A note is documentation: it is not a test, a migration, a format, a
    // configuration or an SLO path, so none of the three declares it.
    write(repo, "notes/lunch.md", "lunch: noodles\n");
    commit(repo, "change the note");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    for check in [
        "correctness/test_determinism",
        "resilience/rollback_reversibility",
        "resilience/slo_compliance",
    ] {
        let unit = state_of(&units, check);
        assert_eq!(
            unit.state,
            CoverageState::Current,
            "`{check}` keeps its state: {:?}",
            unit.staleness
        );
    }

    // The kinds each check declares still move it: a migration moves rollback,
    // and an SLO path moves SLO compliance.
    write(
        repo,
        "db/migrations/001_add.sql",
        "alter table thing add column extra text;\n",
    );
    commit(repo, "change the migration");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    assert_eq!(
        state_of(&units, "resilience/rollback_reversibility").state,
        CoverageState::Stale,
        "a migration is rollback's dependency"
    );
    assert_eq!(
        state_of(&units, "resilience/slo_compliance").state,
        CoverageState::Current,
        "a migration is not an SLO or deploy path"
    );
    assert_eq!(
        state_of(&units, "correctness/test_determinism").state,
        CoverageState::Current
    );

    // An SLO definition is configuration too, so changing it moves SLO compliance
    // and every check that declares the configuration kind.
    write(repo, "ops/slo.yaml", "target: 99.99\n");
    commit(repo, "change the slo");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    for check in [
        "resilience/slo_compliance",
        "resilience/rollback_reversibility",
    ] {
        assert_eq!(
            state_of(&units, check).state,
            CoverageState::Stale,
            "`{check}` declares a configuration kind"
        );
    }
    assert_eq!(
        state_of(&units, "correctness/test_determinism").state,
        CoverageState::Stale,
        "a determinism check declares configuration too"
    );

    // A deploy path is configuration, so it moves every check that declares the kind,
    // the test check included.
    write(repo, "ops/deploy.yaml", "replicas: 3\n");
    commit(repo, "change the deploy");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    for check in [
        "resilience/rollback_reversibility",
        "resilience/slo_compliance",
    ] {
        assert_eq!(
            state_of(&units, check).state,
            CoverageState::Stale,
            "`{check}` declares a configuration kind"
        );
    }
    assert_eq!(
        state_of(&units, "correctness/test_determinism").state,
        CoverageState::Stale,
        "a deploy file is configuration the test may read"
    );
}

#[test]
fn a_historical_retry_after_another_judgement_is_idempotent() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    // A, then B and C supersede it, so A is no longer the newest history row.
    record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
        false,
    )
    .expect("record a judgement");
    seed_finding(&mut database, &fixture, &fixture.head, "a-defect");
    for (outcome, missing) in [
        ("failed", None),
        ("inconclusive", Some("the tests read an unseeded clock")),
    ] {
        submit(
            &mut database,
            &fixture,
            "correctness/behavior_contract",
            &fixture.head,
            outcome,
            &["intended-vs-observed"],
            None,
            missing,
            false,
        )
        .expect("record a judgement");
    }
    assert_eq!(count(database.path(), "coverage_history"), 2);

    let retry = record(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
        true,
    )
    .expect("a historical retry is accepted");
    assert!(
        retry.duplicate,
        "the judgement is already a record of this unit"
    );
    assert_eq!(
        count(database.path(), "coverage_history"),
        2,
        "no third copy of a judgement the unit already holds"
    );
    assert_eq!(
        unit_rows(database.path())[0].1,
        Some("inconclusive".to_owned()),
        "the current judgement is untouched by the retry"
    );
}

#[test]
fn two_handles_recording_one_unit_keep_both_judgements() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut first = Database::open(repo).expect("open the first handle");
    let mut second = Database::open(repo).expect("open the second handle");
    record(
        &mut first,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
        false,
    )
    .expect("record from the first handle");
    seed_finding(&mut first, &fixture, &fixture.head, "another-defect");
    record(
        &mut second,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "failed",
        &["intended-vs-observed"],
        false,
    )
    .expect("record from the second handle");

    // One current judgement, one superseded: neither handle lost the other's.
    assert_eq!(count(first.path(), "coverage_units"), 1);
    assert_eq!(count(first.path(), "coverage_history"), 1);
    assert_eq!(unit_rows(first.path())[0].1, Some("failed".to_owned()));
    assert_eq!(history_rows(first.path())[0].1, Some("passed".to_owned()));
}

/// A repository whose judged change touched only a test that reads data in every
/// form a program can hide a read behind.
fn fixture_with_reads() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "tests/reader.test.ts",
        "import { readFileSync } from 'node:fs';\n\
         import * as path from 'node:path';\n\
         import alias from '../data/alias.json';\n\
         import { loadSchema } from './helper';\n\
         const seed = readFileSync(path.join('data', 'seed.json'));\n\
         const directory = 'data';\n\
         const name = 'composed.json';\n\
         const composed = readFileSync(path.join(directory, name));\n\
         const template = readFileSync(`${base}/template.json`);\n\
         export function read() { return [seed, alias, composed, template, loadSchema()]; }\n",
    );
    write(
        repo,
        "tests/helper.ts",
        "import { readFileSync } from 'node:fs';\n\
         export function readHelperData() { return readFileSync('data/helper.json'); }\n\
         export function loadSchema() { return readFileSync('data/implicit.schema.json'); }\n",
    );
    for target in [
        "data/seed.json",
        "data/composed.json",
        "data/alias.json",
        "data/template.json",
        "data/helper.json",
        "data/implicit.schema.json",
        "tests/fixtures/seed.txt",
    ] {
        write(repo, target, "{}\n");
    }
    write(repo, "notes/lunch.md", "lunch: soup\n");
    let base = commit(repo, "base");
    write(
        repo,
        "tests/reader.test.ts",
        "import { readFileSync } from 'node:fs';\n\
         import * as path from 'node:path';\n\
         import alias from '../data/alias.json';\n\
         import { readHelperData, loadSchema } from './helper';\n\
         const seed = readFileSync(path.join('data', 'seed.json'));\n\
         const directory = 'data';\n\
         const name = 'composed.json';\n\
         const composed = readFileSync(path.join(directory, name));\n\
         const template = readFileSync(`${base}/template.json`);\n\
         export function read() { return [seed, alias, composed, template, readHelperData(), loadSchema()]; }\n",
    );
    let head = commit(repo, "judged change");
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
fn a_changed_data_file_stales_the_test_check_whatever_the_code_does_with_it() {
    // Each target is read by the test through a form a string scanner cannot follow:
    // `path.join`, a composed variable, an import alias, an interpolated template, a
    // two-hop helper and an implicitly loaded schema. The dependency is the path
    // kind, so the changed file stales the check without knowing how it is read.
    let fixture = fixture_with_reads();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let mut head = fixture.head.clone();
    for target in [
        "data/seed.json",
        "data/composed.json",
        "data/alias.json",
        "data/template.json",
        "data/helper.json",
        "data/implicit.schema.json",
        "tests/fixtures/seed.txt",
    ] {
        let judged = record(
            &mut database,
            &fixture,
            "correctness/test_determinism",
            &head,
            "passed",
            &["test-source", "uncontrolled-inputs", "seeding-isolation"],
            false,
        )
        .expect("record a current judgement");
        assert_eq!(
            judged.state,
            CoverageState::Current,
            "`{target}`'s judgement starts current"
        );

        write(repo, target, "{\"moved\": true}\n");
        head = commit(repo, "move a read target");
        let units = database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage");
        let unit = state_of(&units, "correctness/test_determinism");
        assert_eq!(
            unit.state,
            CoverageState::Stale,
            "the changed `{target}` is a file of a kind the check declares: {unit:?}"
        );
        let reason = unit
            .staleness
            .as_ref()
            .expect("a stale unit has a reason")
            .message();
        assert!(reason.contains(target), "{target}: {reason}");
    }

    // The router sees the same stale judgement and refuses the check.
    let (router, token) = claimed_router_job(&mut database, &fixture, &head);
    let error = database
        .submit_route(
            repo,
            &router.id,
            &token,
            &plan(
                &fixture,
                &head,
                "correctness",
                &["correctness/test_determinism"],
                Observation::UncontrolledTestInput,
            ),
        )
        .expect_err("a changed file of a declared kind is not a current verdict");
    assert!(
        matches!(&error, Error::RouteCoverageStale { check, .. } if check == "correctness/test_determinism"),
        "{error:?}"
    );
}

#[test]
fn a_migration_that_was_not_judged_stales_rollback_only() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    for check in [
        "resilience/rollback_reversibility",
        "correctness/test_determinism",
        "resilience/slo_compliance",
    ] {
        record(
            &mut database,
            &fixture,
            check,
            &fixture.head,
            "passed",
            &declared_evidence(check),
            false,
        )
        .expect("record a judgement");
    }

    // The judged change had no migration; a migration appearing later is still a
    // changed file of a kind rollback declares.
    write(
        repo,
        "db/migrations/002_more.sql",
        "alter table thing add column more int;\n",
    );
    commit(repo, "add a migration");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    assert_eq!(
        state_of(&units, "resilience/rollback_reversibility").state,
        CoverageState::Stale
    );
    for check in ["correctness/test_determinism", "resilience/slo_compliance"] {
        assert_eq!(
            state_of(&units, check).state,
            CoverageState::Current,
            "`{check}` does not declare a migration kind"
        );
    }
}

#[test]
fn a_changed_slo_configuration_stales_slo_and_every_configuration_check() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    for check in [
        "resilience/slo_compliance",
        "resilience/rollback_reversibility",
        "correctness/test_determinism",
    ] {
        record(
            &mut database,
            &fixture,
            check,
            &fixture.head,
            "passed",
            &declared_evidence(check),
            false,
        )
        .expect("record a judgement");
    }

    // An SLO definition is configuration as well as an SLO path, so a check that
    // declares deployment configuration notices it too; narrowing the rule to make
    // the fan-out smaller cost a real rollback judgement.
    write(repo, "ops/slo.yaml", "target: 99.99\n");
    commit(repo, "change the slo");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let slo = state_of(&units, "resilience/slo_compliance");
    assert_eq!(slo.state, CoverageState::Stale);
    assert_eq!(
        slo.staleness,
        Some(Staleness::PathKind {
            kind: reviewgraph_core::paths::PathKind::Slo,
            files: vec!["ops/slo.yaml".to_owned()],
        }),
        "the reason names the most specific kind that moved, not the broadest one"
    );
    assert_eq!(
        state_of(&units, "resilience/rollback_reversibility").state,
        CoverageState::Stale,
        "a rollback check declares the configuration kind"
    );
    assert_eq!(
        state_of(&units, "correctness/test_determinism").state,
        CoverageState::Stale,
        "a determinism check declares configuration too"
    );
}

#[test]
fn two_checks_declaring_the_same_path_kind_both_stale() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    for check in [
        "correctness/test_determinism",
        "correctness/test_implementation_coupling",
    ] {
        record(
            &mut database,
            &fixture,
            check,
            &fixture.head,
            "passed",
            &declared_evidence(check),
            false,
        )
        .expect("record a judgement");
    }

    write(repo, "tests/other.test.ts", "test('other', () => {});\n");
    commit(repo, "add a test");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    for check in [
        "correctness/test_determinism",
        "correctness/test_implementation_coupling",
    ] {
        assert_eq!(
            state_of(&units, check).state,
            CoverageState::Stale,
            "`{check}` declares a test kind"
        );
    }
}

#[test]
fn the_stale_reason_names_the_path_kind_and_the_files_that_moved_it() {
    let fixture = fixture_with_paths();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "passed",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        false,
    )
    .expect("record a judgement");

    write(repo, "tests/fixtures/seed.txt", "seed two\n");
    commit(repo, "move the fixture");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "correctness/test_determinism");
    assert_eq!(unit.state, CoverageState::Stale);
    let reason = unit
        .staleness
        .as_ref()
        .expect("a stale unit has a reason")
        .message();
    assert!(
        reason.contains("kind `fixture`"),
        "the reason names the path kind: {reason}"
    );
    assert!(
        reason.contains("tests/fixtures/seed.txt"),
        "the reason names the file that moved: {reason}"
    );
}

/// A repository with a test reading a CSV data file, benchmark data, and a metrics
/// configuration deployment change.
fn fixture_with_data_files() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "tests/reader.test.ts",
        "import { readFileSync } from 'node:fs';\n\
         export const seed = readFileSync('data/seed.csv');\n",
    );
    write(repo, "data/seed.csv", "id,value\n1,2\n");
    write(repo, "perf/throughput.csv", "ops,seconds\n100,1.2\n");
    write(repo, "config/metrics.yaml", "deployment: order\n");
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    write(repo, "notes/lunch.md", "lunch: soup\n");
    let base = commit(repo, "base");
    write(
        repo,
        "tests/reader.test.ts",
        "import { readFileSync } from 'node:fs';\n\
         export const seed = readFileSync('data/seed.csv');\n\
         export const count = seed.length;\n",
    );
    write(repo, "lib.ts", "export function value() { return 2; }\n");
    let head = commit(repo, "judged change");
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
fn a_determinism_test_reading_a_csv_data_file_is_staled_when_it_changes() {
    let fixture = fixture_with_data_files();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "passed",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        false,
    )
    .expect("record a judgement");

    // The test reads `data/seed.csv`; regenerating the CSV must not leave the old
    // verdict current, whatever the test does with the bytes.
    write(repo, "data/seed.csv", "id,value\n1,3\n");
    commit(repo, "regenerate the seed");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "correctness/test_determinism");
    assert_eq!(unit.state, CoverageState::Stale, "{unit:?}");
    assert_eq!(
        unit.staleness,
        Some(Staleness::PathKind {
            kind: reviewgraph_core::paths::PathKind::Data,
            files: vec!["data/seed.csv".to_owned()],
        })
    );
}

#[test]
fn an_optimization_judged_on_a_benchmark_data_file_is_staled_when_it_changes() {
    let fixture = fixture_with_data_files();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "performance/unmeasured_optimization",
        &fixture.head,
        "passed",
        &["change", "workload-assumptions", "benchmark-measurement"],
        false,
    )
    .expect("record an optimization judgement");

    write(repo, "perf/throughput.csv", "ops,seconds\n100,0.9\n");
    commit(repo, "regenerate the benchmark");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "performance/unmeasured_optimization");
    assert_eq!(unit.state, CoverageState::Stale, "{unit:?}");
    assert_eq!(
        unit.staleness,
        Some(Staleness::PathKind {
            kind: reviewgraph_core::paths::PathKind::Benchmark,
            files: vec!["perf/throughput.csv".to_owned()],
        })
    );
}

#[test]
fn a_rollback_after_a_metrics_configuration_change_is_staled() {
    let fixture = fixture_with_data_files();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "resilience/rollback_reversibility",
        &fixture.head,
        "passed",
        &declared_evidence("resilience/rollback_reversibility"),
        false,
    )
    .expect("record a rollback judgement");

    // A metrics definition is an SLO path and configuration, so a check that
    // declares deployment configuration must notice the deployment-order change.
    write(repo, "config/metrics.yaml", "deployment: reverse\n");
    commit(repo, "reverse the deployment order");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "resilience/rollback_reversibility");
    assert_eq!(unit.state, CoverageState::Stale, "{unit:?}");
    assert_eq!(
        unit.staleness,
        Some(Staleness::PathKind {
            kind: reviewgraph_core::paths::PathKind::Configuration,
            files: vec!["config/metrics.yaml".to_owned()],
        })
    );
}

/// A repository whose test reads a committed, generated data file, alongside a
/// deployment configuration and an unknown-extension data file.
fn fixture_with_generated_data() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "tests/reader.test.ts",
        "import { readFileSync } from 'node:fs';\n\
         export const build = readFileSync('testdata/build.csv');\n",
    );
    write(repo, "testdata/build.csv", "id,value\n1,2\n");
    write(repo, "data/seed.dat", "seed: one\n");
    write(repo, "ops/deploy.yaml", "replicas: 1\n");
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    write(repo, "notes/lunch.md", "lunch: soup\n");
    let base = commit(repo, "base");
    write(
        repo,
        "tests/reader.test.ts",
        "import { readFileSync } from 'node:fs';\n\
         export const build = readFileSync('testdata/build.csv');\n\
         export const seed = readFileSync('data/seed.dat');\n",
    );
    write(repo, "lib.ts", "export function value() { return 2; }\n");
    let head = commit(repo, "judged change");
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
fn a_build_only_csv_stales_determinism_and_leaves_crypto_current() {
    let fixture = fixture_with_generated_data();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    for check in ["correctness/test_determinism", "security/crypto"] {
        record(
            &mut database,
            &fixture,
            check,
            &fixture.head,
            "passed",
            &declared_evidence(check),
            false,
        )
        .expect("record a judgement");
    }

    // The fixture is regenerated on every build. Determinism rests on the data, so
    // it stales; crypto rests on build and runtime configuration, so it does not.
    for refresh in 1..=2 {
        write(
            repo,
            "testdata/build.csv",
            &format!("id,value\n1,{}\n", refresh + 2),
        );
        commit(repo, "regenerate the build fixture");
        let units = database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage");
        let determinism = state_of(&units, "correctness/test_determinism");
        assert_eq!(
            determinism.state,
            CoverageState::Stale,
            "refresh {refresh}: the data the test read moved: {determinism:?}"
        );
        assert_eq!(
            determinism.staleness,
            Some(Staleness::PathKind {
                kind: reviewgraph_core::paths::PathKind::Fixture,
                files: vec!["testdata/build.csv".to_owned()],
            }),
            "the reason names the narrowest declared kind and the file"
        );
        assert_eq!(
            state_of(&units, "security/crypto").state,
            CoverageState::Current,
            "refresh {refresh}: a build fixture is not a security asset"
        );

        // Re-judging restores the determinism unit, so the next refresh is a fresh
        // judgement rather than the same stale one read twice.
        record(
            &mut database,
            &fixture,
            "correctness/test_determinism",
            &repo_head(repo),
            "passed",
            &["test-source", "uncontrolled-inputs", "seeding-isolation"],
            false,
        )
        .expect("re-judge the test");
    }
}

#[test]
fn a_data_file_with_no_recognized_extension_stales_the_test_check() {
    let fixture = fixture_with_generated_data();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "passed",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        false,
    )
    .expect("record a judgement");

    // `.dat` is not a configuration extension and is not source, so the fallback
    // makes it data: an unknown file a judgement read is evidence.
    write(repo, "data/seed.dat", "seed: two\n");
    commit(repo, "regenerate the seed");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "correctness/test_determinism");
    assert_eq!(unit.state, CoverageState::Stale, "{unit:?}");
    assert_eq!(
        unit.staleness,
        Some(Staleness::PathKind {
            kind: reviewgraph_core::paths::PathKind::Data,
            files: vec!["data/seed.dat".to_owned()],
        })
    );
}

#[test]
fn two_identical_historical_judgements_write_one_history_row() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    // A commit that is not the pinned head, judged only as history: there is no
    // current unit row, so its dependencies cannot be borrowed from one.
    write(repo, "lib.ts", "export function value() { return 9; }\n");
    let older = commit(repo, "an older commit");
    write(repo, "lib.ts", "export function value() { return 10; }\n");
    commit(repo, "move the head");
    for _ in 0..2 {
        let recorded = submit(
            &mut database,
            &fixture,
            "correctness/behavior_contract",
            &older,
            "inconclusive",
            &["intended-vs-observed"],
            None,
            Some("the tests read an unseeded clock"),
            true,
        )
        .expect("record a historical judgement");
        assert!(recorded.historical);
    }
    assert_eq!(
        count(database.path(), "coverage_history"),
        1,
        "the second identical historical judgement is a duplicate, not a new row"
    );
    assert_eq!(count(database.path(), "coverage_units"), 0);
}

/// The current head commit of `repo`.
fn repo_head(repo: &Path) -> String {
    git(repo, &["rev-parse", "HEAD"]).trim().to_owned()
}

/// A repository with a project manifest, a build definition and an environment file
/// the test reads.
fn fixture_with_project_files() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "tests/reader.test.ts",
        "import { readFileSync } from 'node:fs';\n\
         export const seed = readFileSync('data/seed.csv');\n\
         export const environment = process.env;\n",
    );
    write(repo, "data/seed.csv", "id,value\n1,2\n");
    write(repo, "package.json", "{\"name\": \"fixture\"}\n");
    write(repo, "config/runtime.json", "{\"clock\": \"fixed\"}\n");
    write(repo, "pom.xml", "<project><version>1</version></project>\n");
    write(repo, ENVIRONMENT_FILE, "SEED=1\n");
    force_stage(repo, ENVIRONMENT_FILE);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    write(
        repo,
        "tests/reader.test.ts",
        "import { readFileSync } from 'node:fs';\n\
         export const seed = readFileSync('data/seed.csv');\n\
         export const environment = process.env;\n\
         export const count = seed.length;\n",
    );
    write(repo, "lib.ts", "export function value() { return 2; }\n");
    let head = commit(repo, "judged change");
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
fn a_row_judged_under_the_pre_split_mapping_goes_stale_by_version() {
    let fixture = fixture_with_generated_data();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");

    // A row as an earlier build left it: the pre-split version of the check, and the
    // `configuration` kind a determinism judgement used to record for its inputs.
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    connection
        .execute(
            "INSERT INTO coverage_units
                (repository_id, candidate_id, check_id, check_version, judged_commit, outcome,
                 recorded_at)
             SELECT id, ?1, ?2, ?3, ?4, 'passed', datetime('now') FROM repositories",
            rusqlite::params![
                fixture.candidate.id,
                "correctness/test_determinism",
                "e4263c98a24e415c",
                fixture.head
            ],
        )
        .expect("insert the older row");
    let unit_id = connection.last_insert_rowid();
    connection
        .execute(
            "INSERT INTO coverage_dependencies (unit_id, position, kind, value)
             VALUES (?1, 0, 'path_kind', 'configuration')",
            [unit_id],
        )
        .expect("insert the pre-split dependency");
    drop(connection);

    // The data input the test reads moves, and the row is stale before its files are
    // even considered: the version it was judged under is not the installed one.
    write(repo, "testdata/build.csv", "id,value\n1,9\n");
    let moved = commit(repo, "regenerate the build fixture");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "correctness/test_determinism");
    assert_eq!(unit.state, CoverageState::Stale, "{unit:?}");
    let installed = catalog::get("correctness/test_determinism")
        .expect("the check is installed")
        .version();
    assert_eq!(
        unit.staleness,
        Some(Staleness::CheckVersion {
            judged: "e4263c98a24e415c".to_owned(),
            installed: installed.clone(),
        }),
        "the row was judged under a different mapping"
    );

    // The router sees the same staleness and refuses to plan the check.
    let (router, token) = claimed_router_job(&mut database, &fixture, &moved);
    let error = database
        .submit_route(
            repo,
            &router.id,
            &token,
            &plan(
                &fixture,
                &moved,
                "correctness",
                &["correctness/test_determinism"],
                Observation::UncontrolledTestInput,
            ),
        )
        .expect_err("a judgement from an older mapping is not current");
    assert!(
        matches!(&error, Error::RouteCoverageStale { check, reason }
            if check == "correctness/test_determinism" && reason.contains("version")),
        "{error:?}"
    );
}

#[test]
fn a_build_project_file_stales_dependency_risk_and_rollback() {
    let fixture = fixture_with_project_files();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    for check in [
        "security/dependency_risk",
        "security/security_configuration",
        "resilience/rollback_reversibility",
    ] {
        record(
            &mut database,
            &fixture,
            check,
            &fixture.head,
            "passed",
            &declared_evidence(check),
            false,
        )
        .expect("record a judgement");
    }

    // A build definition is configuration by name, even though `.xml` is data.
    write(repo, "pom.xml", "<project><version>2</version></project>\n");
    commit(repo, "bump the build definition");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    for check in [
        "security/dependency_risk",
        "security/security_configuration",
        "resilience/rollback_reversibility",
    ] {
        let unit = state_of(&units, check);
        assert_eq!(unit.state, CoverageState::Stale, "`{check}`: {unit:?}");
        assert_eq!(
            unit.staleness,
            Some(Staleness::PathKind {
                kind: reviewgraph_core::paths::PathKind::Configuration,
                files: vec!["pom.xml".to_owned()],
            })
        );
    }
}

#[test]
fn changing_configuration_stales_a_test_and_the_environment_keeps_its_scope() {
    let fixture = fixture_with_project_files();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    for check in ["correctness/test_determinism", "security/crypto"] {
        record(
            &mut database,
            &fixture,
            check,
            &fixture.head,
            "passed",
            &declared_evidence(check),
            false,
        )
        .expect("record a judgement");
    }

    // A test may read any configuration file and the engine cannot know which, so a
    // package manifest change re-judges the determinism check as well.
    write(
        repo,
        "package.json",
        "{\"name\": \"fixture\", \"version\": \"2\"}\n",
    );
    commit(repo, "bump the manifest");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    assert_eq!(
        state_of(&units, "security/crypto").state,
        CoverageState::Stale,
        "a package manifest is configuration"
    );
    let determinism = state_of(&units, "correctness/test_determinism");
    assert_eq!(determinism.state, CoverageState::Stale, "{determinism:?}");
    assert_eq!(
        determinism.staleness,
        Some(Staleness::PathKind {
            kind: reviewgraph_core::paths::PathKind::Configuration,
            files: vec!["package.json".to_owned()],
        })
    );

    // Re-judge so the environment change is read against a current judgement.
    record(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &repo_head(repo),
        "passed",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        false,
    )
    .expect("re-judge the test");

    // The environment file is its own scope, so changing it stales the test that
    // reads the environment.
    write(repo, ENVIRONMENT_FILE, "SEED=2\n");
    force_stage(repo, ENVIRONMENT_FILE);
    commit(repo, "change the environment");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "correctness/test_determinism");
    assert_eq!(unit.state, CoverageState::Stale, "{unit:?}");
    assert_eq!(
        unit.staleness,
        Some(Staleness::PathKind {
            kind: reviewgraph_core::paths::PathKind::Environment,
            files: vec![ENVIRONMENT_FILE.to_owned()],
        })
    );
}

#[test]
fn changing_configuration_read_by_a_test_stales_determinism() {
    let fixture = fixture_with_project_files();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    record(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "passed",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        false,
    )
    .expect("record a judgement");

    // The test's behaviour depends on `config/runtime.json`: switching the clock is
    // exactly the evidence a determinism judgement rested on. The engine cannot know
    // which configuration a test reads, so any configuration change re-judges it.
    write(repo, "config/runtime.json", "{\"clock\": \"wall\"}\n");
    commit(repo, "switch the clock");
    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "correctness/test_determinism");
    assert_eq!(unit.state, CoverageState::Stale, "{unit:?}");
    assert_eq!(
        unit.staleness,
        Some(Staleness::PathKind {
            kind: reviewgraph_core::paths::PathKind::Configuration,
            files: vec!["config/runtime.json".to_owned()],
        })
    );
}

/// The bytes of the store file and the sidecars SQLite keeps beside it.
///
/// A refused submission must leave every one of them exactly as it found it.
fn store_bytes(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    for candidate in [
        path.to_path_buf(),
        std::path::PathBuf::from(format!("{}-wal", path.display())),
        std::path::PathBuf::from(format!("{}-shm", path.display())),
    ] {
        bytes.extend_from_slice(candidate.display().to_string().as_bytes());
        if candidate.exists() {
            bytes.extend_from_slice(&fs::read(&candidate).expect("read the store file"));
        }
    }
    bytes
}

/// The columns a refused submission must leave untouched, counted row by row.
fn coverage_rows(path: &Path) -> Vec<(&'static str, i64)> {
    [
        "coverage_units",
        "coverage_dependencies",
        "coverage_evidence",
        "coverage_history",
        "coverage_history_dependencies",
        "coverage_history_evidence",
        "findings",
        "finding_evidence",
    ]
    .into_iter()
    .map(|table| (table, count(path, table)))
    .collect()
}

/// Judge `check` and report the store's refusal, asserting it wrote nothing.
fn refused(
    database: &mut Database,
    fixture: &Fixture,
    check: &str,
    outcome: &str,
    evidence: &[&str],
    reason: Option<&str>,
    missing: Option<&str>,
) -> String {
    let before = coverage_rows(database.path());
    let bytes = store_bytes(database.path());
    let error = submit(
        database,
        fixture,
        check,
        &fixture.head,
        outcome,
        evidence,
        reason,
        missing,
        false,
    )
    .expect_err("the submission is refused");
    assert_eq!(
        coverage_rows(database.path()),
        before,
        "a refusal writes no unit, history or evidence row: {error}"
    );
    assert_eq!(
        store_bytes(database.path()),
        bytes,
        "a refusal leaves the store byte-identical: {error}"
    );
    match error {
        Error::CoverageRefused {
            check: named,
            reason,
        } => {
            assert_eq!(named, check, "the refusal names the check it judged");
            reason
        }
        other => panic!("expected a coverage refusal, got {other:?}"),
    }
}

/// The commit the fixture's candidate treats as its base.
fn fixture_base(fixture: &Fixture) -> String {
    git(
        fixture.dir.path(),
        &["rev-parse", &format!("{}^", fixture.head)],
    )
    .trim()
    .to_owned()
}

/// Open a second candidate of the same repository over the same change, so evidence
/// one candidate owns can be offered to another.
fn second_candidate(database: &mut Database, fixture: &Fixture) -> Candidate {
    let repo = fixture.dir.path();
    let base = fixture_base(fixture);
    git(repo, &["branch", "other", &fixture.head]);
    database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &base,
                branch: Some("refs/heads/other"),
                intent: None,
            },
        )
        .expect("open the other candidate")
}

/// A reviewer claim on one candidate's head.
struct Reviewer {
    job: Job,
    token: String,
}

fn reviewer(database: &mut Database, fixture: &Fixture, candidate: &str, commit: &str) -> Reviewer {
    let submitted = database
        .submit_job(candidate, commit, "review.correctness")
        .expect("submit a reviewer job");
    match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the reviewer job")
    {
        Claim::Claimed { job, token } => {
            assert_eq!(job.id, submitted.job.id);
            Reviewer { job, token }
        }
        other => panic!("expected a claimed reviewer job, got {other:?}"),
    }
}

/// One `create` that names the finding it proposes and the evidence it holds.
fn create_operation<'a>(
    key: &'a str,
    check: &'a str,
    file: &'a str,
    symbol: &'a str,
    evidence: &[&'a str],
) -> Document<'a> {
    Document::Object(vec![
        ("operation", Document::Text("create")),
        ("deduplication_key", Document::Text(key)),
        ("check_id", Document::Text(check)),
        ("category", Document::Text("behavior")),
        ("severity", Document::Text("medium")),
        ("confidence", Document::Text("high")),
        ("symbol_id", Document::Text(symbol)),
        ("path", Document::Text(file)),
        ("line_start", Document::Number(1.0)),
        ("line_end", Document::Number(1.0)),
        ("title", Document::Text("the value is wrong")),
        (
            "evidence_ids",
            Document::Array(evidence.iter().map(|id| Document::Text(id)).collect()),
        ),
        ("reason", Document::Text("the trace shows the wrong value")),
        ("causal_explanation", Document::Text("the branch returns 3")),
        ("suggestion", Document::Text("return 1")),
    ])
}

/// One `resolve` of a finding the claim was shown, citing the code that fixed it.
fn resolve_operation<'a>(
    finding: &'a str,
    fingerprint: &'a str,
    citation: &'a str,
) -> Document<'a> {
    Document::Object(vec![
        ("operation", Document::Text("resolve")),
        ("finding", Document::Text(finding)),
        ("fingerprint", Document::Text(fingerprint)),
        (
            "evidence_ids",
            Document::Array(vec![Document::Text(citation)]),
        ),
        ("reason", Document::Text("the value returns what it did")),
    ])
}

/// Store one finding of `candidate` whose evidence is `evidence`, through the
/// store's own reconciliation seam, and return it.
#[allow(clippy::too_many_arguments)]
fn finding_with_evidence(
    database: &mut Database,
    fixture: &Fixture,
    candidate: &str,
    commit: &str,
    key: &str,
    check: &str,
    file: &str,
    symbol: &str,
    evidence: &[&str],
) -> String {
    let reviewer = reviewer(database, fixture, candidate, commit);
    let analysis = Document::Object(vec![
        (
            "checks",
            Document::Array(vec![Document::Object(vec![
                ("id", Document::Text(check)),
                ("status", Document::Text("failed")),
                (
                    "evidence_ids",
                    Document::Array(evidence.iter().map(|id| Document::Text(id)).collect()),
                ),
            ])]),
        ),
        ("findings", Document::Array(Vec::new())),
    ]);
    database
        .record_analysis(&reviewer.job.id, &reviewer.token, &analysis)
        .expect("record the reviewer's analysis");
    database
        .related_findings(fixture.dir.path(), &reviewer.job.id, &reviewer.token)
        .expect("unlock the related history");
    let submission = Document::Object(vec![
        ("verdict", Document::Text("passed")),
        (
            "operations",
            Document::Array(vec![create_operation(key, check, file, symbol, evidence)]),
        ),
    ]);
    let reconciled = database
        .reconcile(
            fixture.dir.path(),
            &reviewer.job.id,
            &reviewer.token,
            &submission,
        )
        .expect("reconcile the create");
    let created = reconciled
        .transitions
        .iter()
        .find(|transition| transition.operation == "create" && transition.applied)
        .unwrap_or_else(|| panic!("the create is applied: {reconciled:?}"));
    created
        .finding_id
        .clone()
        .expect("an applied create names the finding it wrote")
}

#[test]
fn a_passed_judgement_without_evidence_is_refused_and_writes_nothing() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &[],
        None,
        None,
    );
    assert_eq!(reason, "missing_evidence", "the refusal is stable");
    assert!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage")
            .is_empty(),
        "a refused pass writes no unit"
    );
}

#[test]
fn evidence_that_names_nothing_is_refused_with_the_id_it_named() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &["no-such-evidence"],
        None,
        None,
    );
    assert_eq!(
        reason, "evidence_not_found:no-such-evidence",
        "the reason names the id that resolved to nothing"
    );
}

#[test]
fn evidence_only_another_check_names_is_refused() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    // `test-source` is declared by `correctness/test_determinism`, not by the check
    // the submission judges, so the submission names a check it does not judge.
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &["test-source"],
        None,
        None,
    );
    assert_eq!(reason, "evidence_other_check:test-source");
}

#[test]
fn a_citation_of_a_commit_other_than_the_judged_one_is_refused() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    // A commit that exists in the repository but is not the judged revision says how
    // that revision behaved, not this one.
    let tree = git(repo, &["rev-parse", "HEAD^{tree}"]);
    let outside = git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit-tree",
            tree.trim(),
            "-m",
            "a revision outside the candidate",
        ],
    );
    let outside = format!("{}:lib.ts", outside.trim());
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &[&outside],
        None,
        None,
    );
    assert_eq!(
        reason,
        format!("evidence_not_at_commit:{outside}"),
        "the reason names the revision the citation made"
    );

    // The judged revision's own copy of a source path the change shows is evidence.
    let judged = format!("{}:lib.ts", fixture.head);
    let recorded = submit(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed", &judged],
        None,
        None,
        false,
    )
    .expect("the judged revision's own copy of the change is evidence");
    assert_eq!(recorded.state, CoverageState::Current);
    assert_eq!(
        recorded.judgement.evidence,
        vec!["intended-vs-observed".to_owned(), judged]
    );
}

#[test]
fn a_citation_of_the_base_commit_cannot_justify_a_passed_judgement() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    // The base is the pre-change revision: it can give context, but it cannot be the
    // sole evidence of how the judged head behaves.
    let base = format!("{}:lib.ts", fixture_base(&fixture));
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &[&base],
        None,
        None,
    );
    assert_eq!(
        reason,
        format!("evidence_not_at_commit:{base}"),
        "the base commit is refused and named like any other revision"
    );
    assert!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage")
            .is_empty(),
        "a refused pass writes no unit"
    );
}

#[test]
fn evidence_from_another_candidate_is_refused_and_its_owner_may_cite_it() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let other = second_candidate(&mut database, &fixture);
    // The finding rests on a label its own check declares, so the create holds; the
    // stored identifier is what the coverage judgement of the *other* candidate sees.
    let finding = finding_with_evidence(
        &mut database,
        &fixture,
        &other.id,
        &fixture.head,
        "elsewhere",
        "correctness/test_determinism",
        "lib.ts",
        "value",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
    );
    assert!(
        !finding.is_empty(),
        "the other candidate stores the finding"
    );

    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &["test-source"],
        None,
        None,
    );
    assert_eq!(
        reason, "evidence_other_candidate:test-source",
        "the reason names the identifier another candidate owns"
    );

    // The same identifier is evidence for the candidate whose finding carries it:
    // recorded at the judged commit and bound to a symbol that commit changed.
    let recorded = database
        .record_coverage(
            &other.id,
            "correctness/behavior_contract",
            &fixture.head,
            CoverageSubmission {
                outcome: "passed",
                evidence: &["intended-vs-observed", "test-source"],
                reason: None,
                missing: None,
                historical: false,
            },
        )
        .expect("the finding's own candidate may cite it");
    assert_eq!(recorded.judgement.candidate_id, other.id);
    assert_eq!(recorded.state, CoverageState::Current);
}

#[test]
fn a_failed_judgement_without_a_finding_is_refused() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "failed",
        &["intended-vs-observed"],
        None,
        None,
    );
    assert_eq!(reason, "missing_finding");

    // A finding first seen at the judged commit is what a failure rests on.
    seed_finding(&mut database, &fixture, &fixture.head, "a-defect");
    let recorded = submit(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "failed",
        &["intended-vs-observed"],
        None,
        None,
        false,
    )
    .expect("a failure with its finding is recorded");
    assert_eq!(recorded.judgement.outcome, Some(Outcome::Failed));
    assert_eq!(recorded.state, CoverageState::Current);
}

#[test]
fn not_applicable_without_a_reason_is_refused() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let reason = refused(
        &mut database,
        &fixture,
        "resilience/slo_compliance",
        "not_applicable",
        &["slo-definition"],
        None,
        None,
    );
    assert_eq!(reason, "missing_reason");

    let recorded = submit(
        &mut database,
        &fixture,
        "resilience/slo_compliance",
        &fixture.head,
        "not_applicable",
        &["slo-definition"],
        Some("  the repository declares no SLO  "),
        None,
        false,
    )
    .expect("a stated reason is stored");
    assert_eq!(
        recorded.judgement.reason.as_deref(),
        Some("the repository declares no SLO"),
        "the reason is stored as the statement it is"
    );
    assert_eq!(recorded.judgement.outcome, Some(Outcome::NotApplicable));
    assert_eq!(recorded.state, CoverageState::Current);
}

#[test]
fn inconclusive_without_what_is_missing_is_refused() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        "inconclusive",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        None,
        None,
    );
    assert_eq!(reason, "missing_gap");

    let recorded = submit(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "inconclusive",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        None,
        Some("the tests read an unseeded clock"),
        false,
    )
    .expect("a stated gap is stored");
    assert_eq!(
        recorded.judgement.missing.as_deref(),
        Some("the tests read an unseeded clock")
    );
    assert_eq!(recorded.judgement.outcome, Some(Outcome::Inconclusive));
    assert_eq!(recorded.state, CoverageState::Current);
}

#[test]
fn a_passed_judgement_with_stored_evidence_records_and_stays_current() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let finding = finding_with_evidence(
        &mut database,
        &fixture,
        &fixture.candidate.id,
        &fixture.head,
        "mine",
        "correctness/test_determinism",
        "lib.ts",
        "value",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
    );
    assert!(!finding.is_empty(), "the candidate stores the finding");

    // The check's own requirement is named, and `test-source` — which the judged check
    // does not declare — is accepted because this candidate recorded it at the judged
    // commit on a symbol the change shows.
    let recorded = submit(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed", "test-source"],
        None,
        None,
        false,
    )
    .expect("evidence this candidate's finding carries is real");
    assert_eq!(recorded.judgement.outcome, Some(Outcome::Passed));
    assert_eq!(recorded.state, CoverageState::Current);
    assert_eq!(
        recorded.judgement.evidence,
        vec!["intended-vs-observed".to_owned(), "test-source".to_owned()]
    );

    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let unit = state_of(&units, "correctness/behavior_contract");
    assert_eq!(unit.state, CoverageState::Current);
    assert_eq!(unit.judgement.outcome, Some(Outcome::Passed));
    assert_eq!(
        unit.judgement.evidence,
        vec!["intended-vs-observed".to_owned(), "test-source".to_owned()]
    );
}

#[test]
fn neither_non_pass_outcome_reads_as_passed_in_coverage_or_finalization() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    submit(
        &mut database,
        &fixture,
        "resilience/slo_compliance",
        &fixture.head,
        "not_applicable",
        &["slo-definition"],
        Some("no SLO is defined"),
        None,
        false,
    )
    .expect("record not_applicable");
    submit(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "inconclusive",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
        None,
        Some("the fixture seeds nothing"),
        false,
    )
    .expect("record inconclusive");

    let units = database
        .coverage_state(&fixture.candidate.id)
        .expect("read the coverage");
    let reported: Vec<(String, Option<Outcome>)> = units
        .iter()
        .map(|unit| (unit.judgement.check.clone(), unit.judgement.outcome))
        .collect();
    assert_eq!(
        reported,
        vec![
            (
                "correctness/test_determinism".to_owned(),
                Some(Outcome::Inconclusive)
            ),
            (
                "resilience/slo_compliance".to_owned(),
                Some(Outcome::NotApplicable)
            ),
        ]
    );
    assert!(
        !units
            .iter()
            .any(|unit| unit.judgement.outcome.is_some_and(Outcome::is_pass)),
        "no read path turns either outcome into a pass"
    );

    let finalization = database
        .finalization(&fixture.candidate.id)
        .expect("read the finalization");
    for row in &finalization.coverage {
        assert!(
            !row.outcome.is_some_and(Outcome::is_pass),
            "finalization reports `{}` as {:?}",
            row.check,
            row.outcome
        );
    }
    let stored = |check: &str| {
        finalization
            .coverage
            .iter()
            .find(|row| row.check == check)
            .unwrap_or_else(|| panic!("`{check}` is reported"))
            .clone()
    };
    let slo = stored("resilience/slo_compliance");
    assert_eq!(slo.outcome, Some(Outcome::NotApplicable));
    assert_eq!(slo.reason.as_deref(), Some("no SLO is defined"));
    assert_eq!(slo.missing, None);
    let determinism = stored("correctness/test_determinism");
    assert_eq!(determinism.outcome, Some(Outcome::Inconclusive));
    assert_eq!(
        determinism.missing.as_deref(),
        Some("the fixture seeds nothing")
    );
    assert_eq!(determinism.reason, None);
}

#[test]
fn finalization_lists_current_stale_unreviewed_and_non_pass_units() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");

    submit(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
        None,
        None,
        false,
    )
    .expect("record a current judgement");
    submit(
        &mut database,
        &fixture,
        "resilience/slo_compliance",
        &fixture.head,
        "not_applicable",
        &["slo-definition"],
        Some("no SLO is defined"),
        None,
        false,
    )
    .expect("record a non-pass judgement");

    // A later commit moves the judged surface, so the judgement made at the old
    // head is stale, and the finding recorded at that head has code to correct.
    write(
        repo,
        "lib.ts",
        "export function value() { return 7; }\nexport function helper() { return 2; }\n",
    );
    let moved = commit(repo, "change value again");
    seed_finding(&mut database, &fixture, &fixture.head, "pending-work");
    let reviewer = reviewer(&mut database, &fixture, &fixture.candidate.id, &moved);
    let analysis = Document::Object(vec![
        (
            "checks",
            Document::Array(vec![Document::Object(vec![
                ("id", Document::Text("correctness/behavior_contract")),
                ("status", Document::Text("failed")),
            ])]),
        ),
        ("findings", Document::Array(Vec::new())),
    ]);
    database
        .record_analysis(&reviewer.job.id, &reviewer.token, &analysis)
        .expect("record the analysis before history");
    let shown = database
        .related_findings(repo, &reviewer.job.id, &reviewer.token)
        .expect("read the history the claim is shown");
    let pending = shown
        .findings
        .iter()
        .find(|finding| finding.deduplication_key == "pending-work")
        .expect("the pending finding is shown to the claim");
    let citation = format!("{moved}:lib.ts");
    let submission = Document::Object(vec![
        ("verdict", Document::Text("passed")),
        (
            "operations",
            Document::Array(vec![resolve_operation(
                &pending.id,
                &pending.evidence_fingerprint,
                &citation,
            )]),
        ),
    ]);
    database
        .reconcile(repo, &reviewer.job.id, &reviewer.token, &submission)
        .expect("resolve the pending finding");

    // A routed check nobody judged is the unreviewed scope FR-28 S1 names.
    let (router, token) = claimed_router_job(&mut database, &fixture, &moved);
    database
        .submit_route(
            repo,
            &router.id,
            &token,
            &plan(
                &fixture,
                &moved,
                "correctness",
                &["correctness/edge_cases"],
                Observation::BehaviorChange,
            ),
        )
        .expect("route the unreviewed check");

    let finalization = database
        .finalization(&fixture.candidate.id)
        .expect("read the finalization");

    let row = |check: &str| {
        finalization
            .coverage
            .iter()
            .find(|row| row.check == check)
            .unwrap_or_else(|| panic!("`{check}` is reported in {:?}", finalization.coverage))
            .clone()
    };
    let behavior = row("correctness/behavior_contract");
    assert_eq!(behavior.outcome, Some(Outcome::Passed));
    assert_eq!(behavior.state, CoverageState::Stale);
    assert!(
        behavior.staleness.is_some(),
        "a stale unit reports what moved"
    );
    let slo = row("resilience/slo_compliance");
    assert_eq!(slo.outcome, Some(Outcome::NotApplicable));
    assert_eq!(slo.reason.as_deref(), Some("no SLO is defined"));
    let unreviewed = row("correctness/edge_cases");
    assert_eq!(unreviewed.outcome, None);
    assert_eq!(unreviewed.state, CoverageState::Unreviewed);
    assert_eq!(unreviewed.judged_commit, None);
    assert!(
        finalization
            .coverage
            .windows(2)
            .all(|pair| pair[0].check < pair[1].check),
        "the coverage section is in check order"
    );

    assert!(
        finalization.pending.is_empty(),
        "the resolved finding is no longer pending: {:?}",
        finalization.pending
    );
    assert_eq!(finalization.resolved.len(), 1);
    let resolved = &finalization.resolved[0];
    assert_eq!(resolved.finding.deduplication_key, "pending-work");
    let transition = resolved
        .transition
        .as_ref()
        .expect("an automatic resolution carries its transition");
    assert_eq!(transition.operation, "resolve");
    assert_eq!(transition.evidence, format!("[\"{citation}\"]"));
}

#[test]
fn an_unrelated_file_cannot_justify_a_passed_judgement() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    // `util.ts` exists at the judged commit but the change never touched it, so
    // citing it says nothing about the reviewed behavior.
    let unrelated = format!("{}:util.ts", fixture.head);
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &[&unrelated],
        None,
        None,
    );
    assert!(
        reason.starts_with("evidence_not_in_change:"),
        "the refusal names the reason: {reason}"
    );
    assert!(
        reason.contains(&unrelated) && reason.contains("not part of the reviewed change"),
        "the refusal names the citation and why it does not touch the change: {reason}"
    );
    assert!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage")
            .is_empty(),
        "a refused pass writes no unit"
    );
}

/// A repository whose base already carries a test fixture the reviewed change
/// leaves untouched.
fn fixture_with_an_untouched_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "lib.ts",
        "export function value() { return 1; }\nexport function helper() { return 2; }\n",
    );
    write(repo, "tests/fixtures/seed.txt", "seed\n");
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

#[test]
fn a_path_of_a_kind_the_check_declares_is_evidence_the_change_does_not_show() {
    let fixture = fixture_with_an_untouched_fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    // The fixture never changed, but a determinism judgement declares fixture kinds,
    // so its own input is evidence a reader can re-check.
    let fixture_file = format!("{}:tests/fixtures/seed.txt", fixture.head);
    let recorded = submit(
        &mut database,
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "passed",
        &[
            "test-source",
            "uncontrolled-inputs",
            "seeding-isolation",
            &fixture_file,
        ],
        None,
        None,
        false,
    )
    .expect("a declared kind is evidence even when the change does not show it");
    assert_eq!(recorded.state, CoverageState::Current);
    assert_eq!(
        recorded.judgement.evidence,
        vec![
            "test-source".to_owned(),
            "uncontrolled-inputs".to_owned(),
            "seeding-isolation".to_owned(),
            fixture_file.clone(),
        ]
    );

    // A behavior check declares no such kind and a fixture is not source code, so the
    // same citation is not evidence for it.
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &[&fixture_file],
        None,
        None,
    );
    assert!(
        reason.starts_with("evidence_kind_not_declared:"),
        "the refusal names the kind it does not declare: {reason}"
    );
}

#[test]
fn a_stored_identifier_from_an_older_revision_cannot_justify_a_passed_judgement() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let base = fixture_base(&fixture);
    // The finding was recorded before the reviewed change, so its evidence belongs to
    // a revision the judgement at the head is not about.
    let finding = finding_with_evidence(
        &mut database,
        &fixture,
        &fixture.candidate.id,
        &base,
        "older",
        "correctness/test_determinism",
        "lib.ts",
        "helper",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
    );
    assert!(!finding.is_empty(), "the older finding is stored");

    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &["test-source"],
        None,
        None,
    );
    assert!(
        reason.starts_with("evidence_not_in_change:test-source:"),
        "the refusal names the identifier and the reason: {reason}"
    );
    assert!(
        reason.contains(&base) && reason.contains("not the judged commit"),
        "the refusal names the revision it was recorded at: {reason}"
    );
}

#[test]
fn a_stored_identifier_bound_to_an_unchanged_symbol_cannot_justify_a_passed_judgement() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    // The finding is recorded at the judged commit on `lib.ts#helper`: the file changed
    // but that definition did not, so the binding is an untouched neighbour of the
    // change, not the change.
    let finding = finding_with_evidence(
        &mut database,
        &fixture,
        &fixture.candidate.id,
        &fixture.head,
        "neighbour",
        "correctness/test_determinism",
        "lib.ts",
        "helper",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
    );
    assert!(!finding.is_empty(), "the neighbouring finding is stored");

    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &["test-source"],
        None,
        None,
    );
    assert!(
        reason.starts_with("evidence_not_in_change:test-source:"),
        "the refusal names the identifier and the reason: {reason}"
    );
    assert!(
        reason.contains("bound to no symbol the reviewed change shows"),
        "the refusal says the binding is not the change: {reason}"
    );
}

#[test]
fn a_stored_identifier_bound_outside_the_change_cannot_justify_a_passed_judgement() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    // The finding was recorded at the judged commit, but on `util.ts`, which the
    // reviewed change never shows.
    let finding = finding_with_evidence(
        &mut database,
        &fixture,
        &fixture.candidate.id,
        &fixture.head,
        "outside",
        "correctness/test_determinism",
        "util.ts",
        "utility",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
    );
    assert!(
        !finding.is_empty(),
        "the finding outside the surface is stored"
    );

    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &["test-source"],
        None,
        None,
    );
    assert!(
        reason.starts_with("evidence_not_in_change:test-source:"),
        "the refusal names the identifier and the reason: {reason}"
    );
    assert!(
        reason.contains("bound to no symbol the reviewed change shows"),
        "the refusal says why the binding is not evidence: {reason}"
    );
}

#[test]
fn a_pass_with_a_partial_evidence_set_is_refused() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    // Reachability alone is not what the dead-code row asks for: callers, exports and
    // dynamic dispatch are the rest of the same judgement.
    let reason = refused(
        &mut database,
        &fixture,
        "maintainability/dead_code",
        "passed",
        &["reachability"],
        None,
        None,
    );
    assert_eq!(
        reason,
        "evidence_required_missing:maintainability/dead_code: missing entrypoints-exports, dynamic-dispatch",
        "the refusal names the check and every requirement still missing"
    );
    // The same hole under the SLO check, which the recheck also named.
    let reason = refused(
        &mut database,
        &fixture,
        "resilience/slo_compliance",
        "passed",
        &["slo-definition"],
        None,
        None,
    );
    assert_eq!(
        reason,
        "evidence_required_missing:resilience/slo_compliance: missing covered-path, measured-impact"
    );
    assert!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage")
            .is_empty(),
        "a partial evidence set writes no unit"
    );

    // The whole set is what records the judgement.
    let evidence = ["reachability", "entrypoints-exports", "dynamic-dispatch"];
    let recorded = submit(
        &mut database,
        &fixture,
        "maintainability/dead_code",
        &fixture.head,
        "passed",
        &evidence,
        None,
        None,
        false,
    )
    .expect("the check's whole evidence set is a pass");
    assert_eq!(recorded.state, CoverageState::Current);
    assert_eq!(recorded.judgement.evidence, evidence);
}

#[test]
fn a_failure_with_a_partial_evidence_set_is_refused() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    seed_finding(&mut database, &fixture, &fixture.head, "a-defect");
    // A failure is the same claim in the other direction, so it names the same set:
    // the finding behind it does not stand in for the check's own entries.
    let reason = refused(
        &mut database,
        &fixture,
        "maintainability/dead_code",
        "failed",
        &["reachability"],
        None,
        None,
    );
    assert_eq!(
        reason,
        "evidence_required_missing:maintainability/dead_code: missing entrypoints-exports, dynamic-dispatch"
    );
    // A non-pass outcome that claims no result stays as it was: it says why it does
    // not apply or what it is missing, and records that.
    let recorded = submit(
        &mut database,
        &fixture,
        "maintainability/dead_code",
        &fixture.head,
        "inconclusive",
        &["reachability"],
        None,
        Some("entrypoints and dynamic dispatch were never read"),
        false,
    )
    .expect("an inconclusive judgement states its gap, not a result");
    assert_eq!(recorded.judgement.outcome, Some(Outcome::Inconclusive));
    assert_eq!(recorded.state, CoverageState::Current);
}

#[test]
fn a_bare_commit_citation_cannot_justify_a_passed_judgement() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &[&fixture.head],
        None,
        None,
    );
    assert!(
        reason.starts_with("evidence_no_path:"),
        "the refusal names the shape it refuses: {reason}"
    );
    assert!(
        reason.contains(&fixture.head) && reason.contains("names no path"),
        "the refusal names the citation and why it is not evidence: {reason}"
    );
    assert!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage")
            .is_empty(),
        "a refused pass writes no unit"
    );
}

/// A repository whose reviewed change touches a note beside its source.
fn fixture_with_a_changed_note() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "lib.ts",
        "export function value() { return 1; }\nexport function helper() { return 2; }\n",
    );
    write(repo, "notes.txt", "before\n");
    let base = commit(repo, "base");
    write(
        repo,
        "lib.ts",
        "export function value() { return 3; }\nexport function helper() { return 2; }\n",
    );
    write(repo, "notes.txt", "after\n");
    let head = commit(repo, "change value and its note");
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
fn a_touched_undeclared_text_file_is_refused() {
    let fixture = fixture_with_a_changed_note();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    // The note is part of the change, but a behavior judgement reads source code, and
    // its record declares no documentation kind.
    let note = format!("{}:notes.txt", fixture.head);
    let reason = refused(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        "passed",
        &[&note],
        None,
        None,
    );
    assert!(
        reason.starts_with("evidence_kind_not_declared:"),
        "the refusal names the kind it does not declare: {reason}"
    );
    assert!(
        reason.contains("notes.txt")
            && reason.contains("is not source code and the check declares no such kind"),
        "the refusal names the path and why it is not evidence for that check: {reason}"
    );
    assert!(
        database
            .coverage_state(&fixture.candidate.id)
            .expect("read the coverage")
            .is_empty(),
        "a refused pass writes no unit"
    );
}

#[test]
fn a_touched_source_file_is_accepted() {
    let fixture = fixture();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    let source = format!("{}:lib.ts", fixture.head);
    let recorded = submit(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed", &source],
        None,
        None,
        false,
    )
    .expect("source code the change shows is evidence");
    assert_eq!(recorded.judgement.outcome, Some(Outcome::Passed));
    assert_eq!(recorded.state, CoverageState::Current);
    assert_eq!(
        recorded.judgement.evidence,
        vec!["intended-vs-observed".to_owned(), source]
    );
}

/// A repository whose reviewed change renames a source file and modifies another.
fn fixture_with_a_rename() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "lib.ts",
        "export function value() { return 1; }\nexport function helper() { return 2; }\n",
    );
    write(repo, "util.ts", "export function utility() { return 0; }\n");
    let base = commit(repo, "base");
    git(repo, &["mv", "util.ts", "helpers.ts"]);
    write(
        repo,
        "lib.ts",
        "export function value() { return 3; }\nexport function helper() { return 2; }\n",
    );
    let head = commit(repo, "change value and rename the helper");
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
fn a_committed_rename_destination_is_evidence() {
    let fixture = fixture_with_a_rename();
    let mut database = Database::open(fixture.dir.path()).expect("open store");
    // The rename destination is a source path the change shows, so it is evidence for
    // a behavior judgement even though no definition inside it changed.
    let destination = format!("{}:helpers.ts", fixture.head);
    let recorded = submit(
        &mut database,
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed", &destination],
        None,
        None,
        false,
    )
    .expect("a rename destination the change shows is evidence");
    assert_eq!(recorded.state, CoverageState::Current);
    assert_eq!(
        recorded.judgement.evidence,
        vec!["intended-vs-observed".to_owned(), destination]
    );
}
