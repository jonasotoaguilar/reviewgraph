//! The engine side of routing: a validated `rg_start` plan becomes review work.
//!
//! Every fixture is a real Git repository in a temporary directory, and every
//! assertion reads the rows the store actually wrote: one routing decision, one
//! review job per selected lens, and the router job's own terminal state.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use reviewgraph_core::catalog::Observation;
use reviewgraph_core::route::{DeclaredObservation, ReviewSelection, RoutingPlan, SkippedLens};
use reviewgraph_storage::{
    Candidate, Claim, Database, Error, Job, ObservationSource, OpenCandidate, RouteObservation,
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

fn count(path: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

/// Every job row, as the store wrote it: kind, state, generation and commit.
fn job_rows(path: &Path) -> Vec<(String, String, String, i64, String)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare(
            "SELECT kind, state, id, generation, commit_sha FROM jobs ORDER BY created_at, rowid",
        )
        .expect("prepare the queue query")
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .expect("query the queue")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the queue")
}

/// The recorded decision rows, in plan order.
fn review_rows(path: &Path) -> Vec<(i64, String, Option<String>, String)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare("SELECT position, lens, reason, job_id FROM routing_reviews ORDER BY position")
        .expect("prepare the review query")
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("query the reviews")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the reviews")
}

/// The recorded check assignments, in decision order.
fn check_rows(path: &Path) -> Vec<(i64, i64, String)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare(
            "SELECT review_position, position, check_id FROM routing_checks
              ORDER BY review_position, position",
        )
        .expect("prepare the check query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the checks")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the checks")
}

/// The recorded focus symbols, in decision order.
fn symbol_rows(path: &Path) -> Vec<(i64, i64, String)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare(
            "SELECT review_position, position, symbol_id FROM routing_symbols
              ORDER BY review_position, position",
        )
        .expect("prepare the symbol query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the symbols")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the symbols")
}

/// The recorded justifications for the lenses that were not selected.
fn skipped_rows(path: &Path) -> Vec<(i64, String, String)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare("SELECT position, lens, reason FROM routing_skipped ORDER BY position")
        .expect("prepare the skipped query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the skipped lenses")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the skipped lenses")
}

/// The job result rows, as the store wrote them.
fn result_rows(path: &Path) -> Vec<(String, i64, bool, Option<String>)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .prepare("SELECT job_id, generation, accepted, reason FROM job_results ORDER BY id")
        .expect("prepare the result query")
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("query the results")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the results")
}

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
    write(repo, "lib.ts", "export function value() { return 1; }\n");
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

/// Submit a router job and claim it, returning the job and its lease token.
fn claimed_router_job(database: &mut Database, fixture: &Fixture) -> (Job, String) {
    let submitted = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "route")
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

/// FR-19's plan: two lenses selected, one set aside.
fn two_review_plan(fixture: &Fixture) -> RoutingPlan {
    RoutingPlan {
        candidate_id: fixture.candidate.id.clone(),
        commit: fixture.commit.clone(),
        risk: "high".to_owned(),
        reviews: vec![
            ReviewSelection {
                lens: "security".to_owned(),
                checks: vec!["security/authorization".to_owned()],
                symbols: vec!["symbol-id-1".to_owned()],
                reason: Some("session ownership changed".to_owned()),
            },
            ReviewSelection {
                lens: "correctness".to_owned(),
                checks: vec![
                    "correctness/behavior_contract".to_owned(),
                    "correctness/edge_cases".to_owned(),
                ],
                symbols: Vec::new(),
                reason: None,
            },
        ],
        skipped: vec![SkippedLens {
            lens: "maintainability".to_owned(),
            reason: "no structural impact".to_owned(),
        }],
        declared: vec![
            DeclaredObservation {
                observation: Observation::IdentityBoundary,
                reason: "the session ownership changed".to_owned(),
            },
            DeclaredObservation {
                observation: Observation::BehaviorChange,
                reason: "the invariant changed".to_owned(),
            },
        ],
    }
}

#[test]
fn an_accepted_plan_enqueues_one_review_job_per_review_and_finishes_the_router_job() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    let plan = two_review_plan(&fixture);

    let routed = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect("accept the routing plan");
    assert!(!routed.duplicate);
    assert_eq!(routed.risk, "high");
    assert_eq!(routed.job.id, router.id);
    assert_eq!(routed.job.state, "finished");
    assert_eq!(routed.job.lease_expires_at, None);
    assert_eq!(
        routed
            .reviews
            .iter()
            .map(|review| review.lens.as_str())
            .collect::<Vec<_>>(),
        ["security", "correctness"],
        "one review per plan entry, in plan order"
    );
    assert_eq!(
        routed
            .reviews
            .iter()
            .map(|review| review.checks.clone())
            .collect::<Vec<_>>(),
        [
            vec!["security/authorization".to_owned()],
            vec![
                "correctness/behavior_contract".to_owned(),
                "correctness/edge_cases".to_owned()
            ],
        ]
    );
    assert_eq!(routed.reviews[0].symbols, ["symbol-id-1"]);
    assert_eq!(
        routed.reviews[0].reason.as_deref(),
        Some("session ownership changed")
    );
    assert_eq!(routed.reviews[1].reason, None);
    assert_eq!(
        routed.skipped,
        vec![SkippedLens {
            lens: "maintainability".to_owned(),
            reason: "no structural impact".to_owned(),
        }]
    );

    // One review job per entry: the router job is finished and each lens is one
    // queued job of its own kind, bound to the same candidate, commit and
    // generation.
    let rows = job_rows(database.path());
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0].0, "route");
    assert_eq!(rows[0].1, "finished");
    assert_eq!(rows[0].2, router.id);
    assert_eq!(rows[1].0, "review.security");
    assert_eq!(rows[1].1, "queued");
    assert_eq!(rows[2].0, "review.correctness");
    assert_eq!(rows[2].1, "queued");
    for row in &rows {
        assert_eq!(row.3, 1, "every job belongs to the candidate generation");
        assert_eq!(row.4, fixture.commit);
    }
    assert_eq!(
        routed
            .reviews
            .iter()
            .map(|review| review.job_id.as_str())
            .collect::<Vec<_>>(),
        [rows[1].2.as_str(), rows[2].2.as_str()],
        "the reported job ids are the stored review jobs"
    );

    // The decision itself, with every check, symbol and justification it carried.
    assert_eq!(
        review_rows(database.path()),
        vec![
            (
                0,
                "security".to_owned(),
                Some("session ownership changed".to_owned()),
                routed.reviews[0].job_id.clone()
            ),
            (
                1,
                "correctness".to_owned(),
                None,
                routed.reviews[1].job_id.clone()
            ),
        ]
    );
    assert_eq!(
        check_rows(database.path()),
        vec![
            (0, 0, "security/authorization".to_owned()),
            (1, 0, "correctness/behavior_contract".to_owned()),
            (1, 1, "correctness/edge_cases".to_owned()),
        ]
    );
    assert_eq!(
        symbol_rows(database.path()),
        vec![(0, 0, "symbol-id-1".to_owned())]
    );
    assert_eq!(
        skipped_rows(database.path()),
        vec![(
            0,
            "maintainability".to_owned(),
            "no structural impact".to_owned()
        )]
    );
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    let decision: (String, String, String, i64, String) = connection
        .query_row(
            "SELECT job_id, candidate_id, commit_sha, generation, risk FROM routing_decisions",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .expect("read the decision");
    assert_eq!(
        decision,
        (
            router.id.clone(),
            fixture.candidate.id.clone(),
            fixture.commit.clone(),
            1,
            "high".to_owned()
        )
    );
    drop(connection);
    assert_eq!(
        result_rows(database.path()),
        vec![(router.id.clone(), 1, true, None)],
        "the router job's accepted result is the only one recorded"
    );
    assert_eq!(count(database.path(), "routing_decisions"), 1);
}

#[test]
fn a_duplicate_submission_changes_nothing_and_returns_the_same_job_ids() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    let plan = two_review_plan(&fixture);
    let first = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect("accept the routing plan");
    let before = (
        job_rows(database.path()),
        review_rows(database.path()),
        check_rows(database.path()),
        symbol_rows(database.path()),
        skipped_rows(database.path()),
        result_rows(database.path()),
        count(database.path(), "routing_decisions"),
    );

    let repeat = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect("a duplicate submission is idempotent");
    assert!(repeat.duplicate, "the decision was already recorded");
    assert_eq!(repeat.job, first.job);
    assert_eq!(
        repeat
            .reviews
            .iter()
            .map(|review| review.job_id.clone())
            .collect::<Vec<_>>(),
        first
            .reviews
            .iter()
            .map(|review| review.job_id.clone())
            .collect::<Vec<_>>(),
        "a repeat reports the jobs the decision already owns"
    );
    assert_eq!(repeat.reviews, first.reviews);
    assert_eq!(repeat.skipped, first.skipped);
    assert_eq!(repeat.risk, first.risk);

    // A different plan for the same router job is neither applied nor reported
    // as a replay: it selects work the engine never decided.
    let mut other = two_review_plan(&fixture);
    other.reviews.truncate(1);
    other.risk = "low".to_owned();
    assert!(matches!(
        database.submit_route(repo, &router.id, &token, &other),
        Err(Error::RouteReplayMismatch { .. })
    ));

    let after = (
        job_rows(database.path()),
        review_rows(database.path()),
        check_rows(database.path()),
        symbol_rows(database.path()),
        skipped_rows(database.path()),
        result_rows(database.path()),
        count(database.path(), "routing_decisions"),
    );
    assert_eq!(before, after, "a duplicate submission writes nothing");
    assert_eq!(count(database.path(), "jobs"), 3, "no second set of jobs");
}

#[test]
fn an_empty_plan_records_the_decision_and_enqueues_nothing() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    let plan = RoutingPlan {
        candidate_id: fixture.candidate.id.clone(),
        commit: fixture.commit.clone(),
        risk: "low".to_owned(),
        reviews: Vec::new(),
        skipped: vec![
            SkippedLens {
                lens: "security".to_owned(),
                reason: "no trust boundary reached".to_owned(),
            },
            SkippedLens {
                lens: "performance".to_owned(),
                reason: "no hot path changed".to_owned(),
            },
        ],
        declared: Vec::new(),
    };

    let routed = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect("an empty plan is a routing decision");
    assert!(!routed.duplicate);
    assert!(routed.reviews.is_empty());
    assert_eq!(routed.skipped, plan.skipped);
    assert_eq!(routed.job.state, "finished");

    assert_eq!(count(database.path(), "routing_decisions"), 1);
    assert_eq!(count(database.path(), "routing_reviews"), 0);
    assert_eq!(count(database.path(), "routing_checks"), 0);
    assert_eq!(count(database.path(), "routing_symbols"), 0);
    assert_eq!(
        skipped_rows(database.path()),
        vec![
            (
                0,
                "security".to_owned(),
                "no trust boundary reached".to_owned()
            ),
            (
                1,
                "performance".to_owned(),
                "no hot path changed".to_owned()
            ),
        ]
    );
    assert_eq!(
        job_rows(database.path())
            .iter()
            .map(|row| row.0.as_str())
            .collect::<Vec<_>>(),
        ["route"],
        "an empty plan enqueues no review"
    );
    assert_eq!(
        result_rows(database.path()),
        vec![(router.id, 1, true, None)],
        "the routing decision itself is the router job's accepted result"
    );
}

#[test]
fn a_plan_for_another_job_is_refused_and_writes_nothing() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    let other_commit = {
        write(repo, "lib.ts", "export function value() { return 2; }\n");
        commit(repo, "second")
    };
    let before = job_rows(database.path());

    let mut plan = two_review_plan(&fixture);
    plan.commit = other_commit;
    let error = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect_err("a plan for another commit cannot route this job");
    match &error {
        Error::RoutePlanMismatch { field, plan, job } => {
            assert_eq!(*field, "commit");
            assert_ne!(plan, job);
        }
        other => panic!("unexpected refusal {other:?}"),
    }
    assert!(error.to_string().contains("commit"), "{error}");

    let mut plan = two_review_plan(&fixture);
    plan.candidate_id = "another-candidate".to_owned();
    let error = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect_err("a plan for another candidate cannot route this job");
    assert!(
        matches!(&error, Error::RoutePlanMismatch { field, .. } if *field == "candidate_id"),
        "{error:?}"
    );

    // Nothing was written: no decision, no jobs, no result, and the router job
    // still holds the lease it was claimed under.
    assert_eq!(count(database.path(), "routing_decisions"), 0);
    assert_eq!(count(database.path(), "routing_reviews"), 0);
    assert_eq!(count(database.path(), "routing_checks"), 0);
    assert_eq!(count(database.path(), "routing_skipped"), 0);
    assert_eq!(result_rows(database.path()), Vec::new());
    assert_eq!(job_rows(database.path()), before);
    let stored = database
        .jobs()
        .expect("list jobs")
        .into_iter()
        .find(|job| job.id == router.id)
        .expect("the router job is stored");
    assert_eq!(stored.state, "claimed");
    assert_eq!(stored.attempts, 1);
    assert!(stored.lease_expires_at.is_some());
}

#[test]
fn a_router_job_at_its_attempt_limit_is_recorded_incomplete_not_approved() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    // The claim used the only attempt this job has, and the lease then ended
    // without a submission: the engine reaches the attempt limit next time it
    // looks for work.
    let (router, token) = claimed_router_job(&mut database, &fixture);
    {
        let connection =
            rusqlite::Connection::open(database.path()).expect("open the store directly");
        connection
            .execute(
                "UPDATE jobs SET max_attempts = 1 WHERE id = ?1",
                [&router.id],
            )
            .expect("lower the attempt limit");
        connection
            .execute(
                "UPDATE jobs SET lease_expires_at = datetime('now', '-1 seconds') WHERE id = ?1",
                [&router.id],
            )
            .expect("expire the lease");
    }
    let exhausted = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the exhausted router job")
    {
        Claim::Exhausted(job) => job,
        other => panic!("expected an exhausted report, got {other:?}"),
    };
    assert_eq!(exhausted.id, router.id);
    assert_eq!(exhausted.attempts, exhausted.max_attempts);
    assert_eq!(
        exhausted.state, "failed",
        "an exhausted router is recorded incomplete, never finished"
    );
    assert_eq!(
        exhausted.failure_reason.as_deref(),
        Some("routing_incomplete")
    );
    assert_eq!(exhausted.lease_expires_at, None);

    assert_eq!(count(database.path(), "routing_decisions"), 0);
    assert_eq!(
        count(database.path(), "jobs"),
        1,
        "no review work is invented"
    );
    assert_eq!(
        result_rows(database.path()),
        vec![(
            router.id.clone(),
            1,
            false,
            Some("routing_incomplete".to_owned())
        )],
        "the only recorded result is a rejected one"
    );

    // The terminal state survives a repeat and can never become an approval.
    match database
        .claim_job(Duration::from_secs(300))
        .expect("claim after the incomplete record")
    {
        Claim::Empty => {}
        other => panic!("an incomplete router job is not due again, got {other:?}"),
    }
    let stored = database
        .jobs()
        .expect("list jobs")
        .into_iter()
        .find(|job| job.id == router.id)
        .expect("the router job is stored");
    assert_eq!(stored.state, "failed");
    assert_eq!(stored.failure_reason.as_deref(), Some("routing_incomplete"));

    // A plan arriving after the incomplete record cannot turn it into an
    // approval: the job is terminal, so the submission is refused and the store
    // keeps exactly what it recorded.
    let error = database
        .submit_route(repo, &router.id, &token, &two_review_plan(&fixture))
        .expect_err("an incomplete router job cannot decide");
    assert!(
        matches!(&error, Error::JobAlreadyFailed { .. }),
        "{error:?}"
    );
    assert_eq!(count(database.path(), "routing_decisions"), 0);
    assert_eq!(count(database.path(), "jobs"), 1);
    assert_eq!(
        result_rows(database.path()),
        vec![(router.id, 1, false, Some("routing_incomplete".to_owned()))]
    );
}

#[test]
fn a_plan_for_a_superseded_generation_is_refused_and_writes_nothing() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    {
        let connection =
            rusqlite::Connection::open(database.path()).expect("open the store directly");
        connection
            .execute(
                "UPDATE candidates SET generation = 2 WHERE id = ?1",
                [&fixture.candidate.id],
            )
            .expect("supersede the candidate generation");
    }
    let before = job_rows(database.path());

    let error = database
        .submit_route(repo, &router.id, &token, &two_review_plan(&fixture))
        .expect_err("a decision for the old generation cannot review the new one");
    assert!(
        matches!(
            &error,
            Error::RouteGenerationSuperseded {
                job_generation: 1,
                candidate_generation: 2,
                ..
            }
        ),
        "{error:?}"
    );

    assert_eq!(count(database.path(), "routing_decisions"), 0);
    assert_eq!(count(database.path(), "routing_reviews"), 0);
    assert_eq!(result_rows(database.path()), Vec::new());
    assert_eq!(job_rows(database.path()), before);
}

#[test]
fn only_router_work_accepts_a_plan() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let review = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review.security")
        .expect("submit a review job");
    let token = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the review job")
    {
        Claim::Claimed { job, token } => {
            assert_eq!(job.id, review.job.id);
            token
        }
        other => panic!("expected a claimed review job, got {other:?}"),
    };

    let error = database
        .submit_route(repo, &review.job.id, &token, &two_review_plan(&fixture))
        .expect_err("a review job is not router work");
    assert!(
        matches!(
            &error,
            Error::JobNotRoutable { id, kind } if id == &review.job.id && kind == "review.security"
        ),
        "{error:?}"
    );

    assert_eq!(count(database.path(), "routing_decisions"), 0);
    assert_eq!(count(database.path(), "jobs"), 1);
    assert_eq!(result_rows(database.path()), Vec::new());
    let stored = database
        .jobs()
        .expect("list jobs")
        .into_iter()
        .find(|job| job.id == review.job.id)
        .expect("the review job is stored");
    assert_eq!(stored.state, "claimed", "the review job keeps its lease");
}

#[test]
fn routing_writes_no_graph_revision_and_starts_no_review() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    let before = (
        count(database.path(), "graph_revisions"),
        count(database.path(), "definitions"),
        count(database.path(), "resolved_calls"),
        count(database.path(), "unresolved_call_sites"),
    );
    let candidate_before = database
        .candidate(&fixture.candidate.id)
        .expect("read the candidate")
        .expect("the candidate is stored");

    database
        .submit_route(repo, &router.id, &token, &two_review_plan(&fixture))
        .expect("accept the routing plan");

    let after = (
        count(database.path(), "graph_revisions"),
        count(database.path(), "definitions"),
        count(database.path(), "resolved_calls"),
        count(database.path(), "unresolved_call_sites"),
    );
    assert_eq!(
        before, after,
        "routing writes no revision and no graph rows"
    );
    assert_eq!(
        database
            .candidate(&fixture.candidate.id)
            .expect("read the candidate again"),
        Some(candidate_before),
        "a routing decision changes nothing about the candidate"
    );
    assert_eq!(
        database_path(repo).expect("database path"),
        database.path(),
        "the assertions read the store they describe"
    );
}

/// A repository whose candidate reviews one commit that added a test file, which
/// is a fact the engine reads by itself.
fn fixture_with_a_test_change() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    write(
        repo,
        "tests/value.test.ts",
        "import { value } from '../lib';\ntest('value', () => value());\n",
    );
    let head = commit(repo, "add a test");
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
        commit: head,
    }
}

#[test]
fn a_plan_naming_a_check_the_change_does_not_make_applicable_is_refused_and_kept() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    let plan = RoutingPlan {
        candidate_id: fixture.candidate.id.clone(),
        commit: fixture.commit.clone(),
        risk: "high".to_owned(),
        reviews: vec![ReviewSelection {
            lens: "performance".to_owned(),
            checks: vec!["performance/unmeasured_optimization".to_owned()],
            symbols: Vec::new(),
            reason: None,
        }],
        skipped: Vec::new(),
        declared: Vec::new(),
    };

    let error = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect_err("no hot path, cache, batching or algorithm change applies");
    assert!(matches!(&error, Error::RouteNotApplicable(_)), "{error:?}");
    let message = error.to_string();
    assert!(
        message.contains("performance/unmeasured_optimization"),
        "{message}"
    );
    assert!(
        message.contains("Changed hot paths, added caches, batching, or algorithm changes"),
        "the refusal states the applicability: {message}"
    );
    assert_eq!(count(database.path(), "routing_decisions"), 0);
    assert_eq!(count(database.path(), "routing_reviews"), 0);
    assert_eq!(
        count(database.path(), "jobs"),
        1,
        "no review work is invented"
    );

    // The refusal is history, and the claim that earned it can still decide.
    let refusals = database.route_refusals().expect("list the refusals");
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0].job_id, router.id);
    assert_eq!(refusals[0].candidate_id, fixture.candidate.id);
    assert_eq!(refusals[0].commit, fixture.commit);
    assert_eq!(refusals[0].generation, 1);
    assert_eq!(refusals[0].check, "performance/unmeasured_optimization");
    assert!(refusals[0].reason.contains("does not make applicable"));

    let corrected = two_review_plan(&fixture);
    let routed = database
        .submit_route(repo, &router.id, &token, &corrected)
        .expect("a corrected plan still routes on the same claim");
    assert!(!routed.duplicate);
    assert_eq!(
        database.route_refusals().expect("list the refusals").len(),
        1,
        "the refusal stays in history"
    );
}

#[test]
fn the_decision_keeps_what_the_engine_read_beside_what_the_router_declared() {
    let fixture = fixture_with_a_test_change();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    let plan = RoutingPlan {
        candidate_id: fixture.candidate.id.clone(),
        commit: fixture.commit.clone(),
        risk: "medium".to_owned(),
        reviews: vec![ReviewSelection {
            lens: "correctness".to_owned(),
            checks: vec![
                "correctness/test_implementation_coupling".to_owned(),
                "correctness/test_determinism".to_owned(),
            ],
            symbols: Vec::new(),
            reason: None,
        }],
        skipped: Vec::new(),
        declared: vec![DeclaredObservation {
            observation: Observation::UncontrolledTestInput,
            reason: "the test reads the clock".to_owned(),
        }],
    };

    let routed = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect("the changed test and the declared input make both checks apply");
    assert!(
        routed.observations.iter().any(|observation| observation
            == &RouteObservation {
                observation: "test_change".to_owned(),
                source: ObservationSource::Derived,
                reason: None,
            }),
        "{:?}",
        routed.observations
    );
    let declared = routed
        .observations
        .iter()
        .find(|observation| observation.source == ObservationSource::Declared)
        .expect("the declared observation is kept");
    assert_eq!(declared.observation, "uncontrolled_test_input");
    assert_eq!(declared.reason.as_deref(), Some("the test reads the clock"));

    // The replay reads the same record back.
    let repeat = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect("a duplicate submission reports the stored decision");
    assert!(repeat.duplicate);
    assert_eq!(repeat.observations, routed.observations);

    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    let rows: Vec<(String, String, Option<String>)> = connection
        .prepare("SELECT observation, source, reason FROM routing_observations ORDER BY position")
        .expect("prepare the observation query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the observations")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the observations");
    assert!(
        rows.contains(&("test_change".to_owned(), "derived".to_owned(), None)),
        "{rows:?}"
    );
    assert!(
        rows.contains(&(
            "uncontrolled_test_input".to_owned(),
            "declared".to_owned(),
            Some("the test reads the clock".to_owned())
        )),
        "{rows:?}"
    );
}

#[test]
fn a_replay_that_changes_only_its_declarations_is_not_the_same_plan() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    let plan = two_review_plan(&fixture);
    database
        .submit_route(repo, &router.id, &token, &plan)
        .expect("accept the routing plan");

    let mut changed = two_review_plan(&fixture);
    changed.declared.push(DeclaredObservation {
        observation: Observation::SloDefined,
        reason: "an SLO covers the touched path".to_owned(),
    });
    assert!(matches!(
        database.submit_route(repo, &router.id, &token, &changed),
        Err(Error::RouteReplayMismatch { .. })
    ));
}

/// A plan whose only check no change makes applicable: nothing is declared, and
/// the commit touches nothing a performance criterion names.
fn not_applicable_plan(fixture: &Fixture) -> RoutingPlan {
    RoutingPlan {
        candidate_id: fixture.candidate.id.clone(),
        commit: fixture.commit.clone(),
        risk: "low".to_owned(),
        reviews: vec![ReviewSelection {
            lens: "performance".to_owned(),
            checks: vec!["performance/unmeasured_optimization".to_owned()],
            symbols: Vec::new(),
            reason: None,
        }],
        skipped: Vec::new(),
        declared: Vec::new(),
    }
}

#[test]
fn repeating_an_identical_refusal_records_it_once_and_answers_the_same_way() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    let plan = not_applicable_plan(&fixture);

    let first = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect_err("the named check does not apply");
    let first = first.to_string();
    for _ in 0..99 {
        let repeated = database
            .submit_route(repo, &router.id, &token, &plan)
            .expect_err("the same refusal answers the same way");
        assert_eq!(repeated.to_string(), first, "the answer is idempotent");
    }
    assert_eq!(
        count(database.path(), "routing_refusals"),
        1,
        "a router cannot grow the history by repeating itself"
    );
    assert_eq!(count(database.path(), "routing_decisions"), 0);

    // A genuinely different refusal is its own row.
    let mut different = not_applicable_plan(&fixture);
    different.reviews[0].checks = vec!["performance/scaling".to_owned()];
    let other = database
        .submit_route(repo, &router.id, &token, &different)
        .expect_err("the other performance check does not apply either");
    assert_ne!(other.to_string(), first);
    assert_eq!(count(database.path(), "routing_refusals"), 2);
}

#[test]
fn only_a_live_claim_can_record_a_refusal() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    {
        let connection =
            rusqlite::Connection::open(database.path()).expect("open the store directly");
        connection
            .execute(
                "UPDATE jobs SET lease_expires_at = datetime('now', '-1 seconds') WHERE id = ?1",
                [&router.id],
            )
            .expect("expire the lease");
    }

    let error = database
        .submit_route(repo, &router.id, &token, &not_applicable_plan(&fixture))
        .expect_err("an expired claim cannot refuse anything");
    assert!(matches!(&error, Error::JobLeaseExpired { .. }), "{error:?}");
    assert_eq!(
        count(database.path(), "routing_refusals"),
        0,
        "an expired claim writes no history"
    );
    assert_eq!(count(database.path(), "routing_decisions"), 0);

    // The same inactive lease answers an applicable plan the same way: liveness is
    // checked before anything is recorded.
    let error = database
        .submit_route(repo, &router.id, &token, &two_review_plan(&fixture))
        .expect_err("an expired claim cannot decide either");
    assert!(matches!(&error, Error::JobLeaseExpired { .. }), "{error:?}");
    assert_eq!(count(database.path(), "routing_decisions"), 0);
}

#[test]
fn a_declaration_the_engine_also_read_is_redundant() {
    // The commit renames a TypeScript definition, so the engine reads the rename
    // itself; a plan that declares it anyway changes nothing, records nothing extra
    // and replays as the same decision.
    let fixture = fixture_with_a_test_change();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let (router, token) = claimed_router_job(&mut database, &fixture);
    let plan = RoutingPlan {
        candidate_id: fixture.candidate.id.clone(),
        commit: fixture.commit.clone(),
        risk: "medium".to_owned(),
        reviews: vec![ReviewSelection {
            lens: "correctness".to_owned(),
            checks: vec!["correctness/test_implementation_coupling".to_owned()],
            symbols: Vec::new(),
            reason: None,
        }],
        skipped: Vec::new(),
        declared: vec![DeclaredObservation {
            observation: Observation::TestChange,
            reason: "the engine reads this already".to_owned(),
        }],
    };

    let routed = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect("the declared observation is ignored, not refused");
    assert!(
        routed
            .observations
            .iter()
            .any(|observation| observation.observation == "test_change"
                && observation.source == ObservationSource::Derived),
        "{:?}",
        routed.observations
    );
    assert!(
        routed
            .observations
            .iter()
            .all(|observation| observation.source == ObservationSource::Derived),
        "a redundant declaration is not recorded as a claim: {:?}",
        routed.observations
    );

    let repeat = database
        .submit_route(repo, &router.id, &token, &plan)
        .expect("the same plan is still the same decision");
    assert!(repeat.duplicate);
    assert_eq!(repeat.observations, routed.observations);
}
