//! End-to-end behaviour of `reviewgraph router submit` against real Git
//! repositories: one routing decision becomes one review job per lens.
//!
//! Nothing below starts a Pi session, calls a model or touches a graph revision;
//! every expectation reads the rows the store actually wrote.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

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

fn run(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .current_dir(repo)
        .args(args)
        .output()
        .expect("reviewgraph binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

fn envelope(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("stdout is one JSON object")
}

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .expect("value is an object")
        .keys()
        .map(String::as_str)
        .collect()
}

/// A repository with one candidate and the commit it reviews.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: String,
    commit: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");

    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let opened = envelope(&opened);
    let candidate = opened["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let commit = opened["data"]["candidate"]["head_commit"]
        .as_str()
        .expect("head commit")
        .to_owned();
    Fixture {
        dir,
        candidate,
        commit,
    }
}

/// FR-19's plan shape: one entry per selected lens, plus any set aside.
fn plan(
    candidate: &str,
    commit: &str,
    reviews: &[(&str, &[&str])],
    skipped: &[(&str, &str)],
) -> String {
    json!({
        "candidate_id": candidate,
        "commit": commit,
        "risk": "high",
        "reviews": reviews
            .iter()
            .map(|(lens, checks)| json!({
                "lens": lens,
                "checks": checks,
                "symbols": ["symbol-id-1"],
                "reason": "the contract changed",
            }))
            .collect::<Vec<_>>(),
        "skipped": skipped
            .iter()
            .map(|(lens, reason)| json!({ "lens": lens, "reason": reason }))
            .collect::<Vec<_>>(),
    })
    .to_string()
}

/// Write one plan document and return its path.
fn plan_file(fixture: &Fixture, text: &str) -> PathBuf {
    let path = fixture.dir.path().join("plan.json");
    fs::write(&path, text).expect("write the plan document");
    path
}

/// Submit a router job and claim it, returning its id and the lease token.
fn claimed_router_job(fixture: &Fixture) -> (String, String) {
    let repo = fixture.dir.path();
    let submitted = run(
        repo,
        &[
            "job",
            "submit",
            "--candidate",
            &fixture.candidate,
            "--commit",
            &fixture.commit,
            "--kind",
            "route",
            "--json",
        ],
    );
    assert_eq!(submitted.status.code(), Some(0), "{}", stderr(&submitted));
    let submitted = envelope(&submitted);
    let id = submitted["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(claimed.status.code(), Some(0), "{}", stderr(&claimed));
    let claimed = envelope(&claimed);
    let token = claimed["data"]["lease_token"]
        .as_str()
        .expect("lease token")
        .to_owned();
    (id, token)
}

fn submit(fixture: &Fixture, job: &str, token: &str, document: &Path) -> Output {
    run(
        fixture.dir.path(),
        &[
            "router",
            "submit",
            "--job",
            job,
            "--lease-token",
            token,
            "--document",
            document.to_str().expect("document path is UTF-8"),
            "--json",
        ],
    )
}

/// The database path the store reports, for direct row assertions.
fn database_path(fixture: &Fixture) -> PathBuf {
    let listed = run(fixture.dir.path(), &["job", "list", "--json"]);
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    PathBuf::from(
        envelope(&listed)["data"]["database"]
            .as_str()
            .expect("database path"),
    )
}

fn count(database: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(database).expect("open the store directly");
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

/// Every job row, in insertion order: kind, state and identity.
fn job_rows(database: &Path) -> Vec<(String, String, String)> {
    let connection = rusqlite::Connection::open(database).expect("open the store directly");
    connection
        .prepare("SELECT kind, state, id FROM jobs ORDER BY created_at, rowid")
        .expect("prepare the queue query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the queue")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the queue")
}

#[test]
fn submits_a_plan_and_enqueues_one_review_job_per_review() {
    let fixture = fixture();
    let (job, token) = claimed_router_job(&fixture);
    let document = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[
                ("security", &["security/authorization"]),
                ("correctness", &["correctness/behavior_contract"]),
            ],
            &[("maintainability", "no structural impact")],
        ),
    );

    let output = submit(&fixture, &job, &token, &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let body = envelope(&output);
    assert_eq!(
        keys(&body),
        BTreeSet::from([
            "schema_version",
            "ok",
            "data",
            "warnings",
            "error",
            "request_id",
        ])
    );
    assert_eq!(body["ok"], true);
    assert_eq!(body["error"], Value::Null);
    let data = &body["data"];
    assert_eq!(
        keys(data),
        BTreeSet::from([
            "repository",
            "database",
            "accepted",
            "status",
            "job",
            "risk",
            "duplicate",
            "job_ids",
            "reviews",
            "skipped",
        ])
    );
    assert_eq!(data["duplicate"], false);
    assert_eq!(data["risk"], "high");
    assert_eq!(data["job"]["id"], job.as_str());
    assert_eq!(data["job"]["kind"], "route");
    assert_eq!(data["job"]["state"], "finished");
    let job_ids = data["job_ids"]
        .as_array()
        .expect("job ids are an array")
        .iter()
        .map(|id| id.as_str().expect("job id").to_owned())
        .collect::<Vec<_>>();
    assert_eq!(job_ids.len(), 2, "one review job per plan entry");
    let reviews = data["reviews"].as_array().expect("reviews are an array");
    assert_eq!(reviews.len(), 2);
    assert_eq!(reviews[0]["lens"], "security");
    assert_eq!(reviews[1]["lens"], "correctness");
    assert_eq!(
        reviews
            .iter()
            .map(|review| review["job_id"].as_str().expect("review job id"))
            .collect::<Vec<_>>(),
        job_ids.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(
        data["skipped"],
        json!([{ "lens": "maintainability", "reason": "no structural impact" }])
    );

    let database = PathBuf::from(data["database"].as_str().expect("database path"));
    let rows = job_rows(&database);
    assert_eq!(
        rows.iter()
            .map(|(kind, state, _)| (kind.as_str(), state.as_str()))
            .collect::<Vec<_>>(),
        [
            ("route", "finished"),
            ("review.security", "queued"),
            ("review.correctness", "queued"),
        ]
    );
    assert_eq!(
        rows[1..]
            .iter()
            .map(|(_, _, id)| id.as_str())
            .collect::<Vec<_>>(),
        job_ids.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(count(&database, "routing_decisions"), 1);
    assert_eq!(count(&database, "routing_reviews"), 2);
    assert_eq!(count(&database, "routing_checks"), 2);
    assert_eq!(count(&database, "routing_skipped"), 1);
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    let (generation, risk, candidate, commit): (i64, String, String, String) = connection
        .query_row(
            "SELECT generation, risk, candidate_id, commit_sha FROM routing_decisions",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("read the decision");
    assert_eq!(generation, 1);
    assert_eq!(risk, "high");
    assert_eq!(candidate, fixture.candidate);
    assert_eq!(commit, fixture.commit);
    drop(connection);
    assert_eq!(
        count(&database, "job_results"),
        1,
        "the router job's accepted result is the only one"
    );
}

#[test]
fn a_duplicate_submission_returns_the_same_job_ids_and_changes_nothing() {
    let fixture = fixture();
    let (job, token) = claimed_router_job(&fixture);
    let document = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[("resilience", &["resilience/recovery"])],
            &[("performance", "no hot path changed")],
        ),
    );
    let first = submit(&fixture, &job, &token, &document);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let first = envelope(&first);
    let job_ids = first["data"]["job_ids"].clone();
    let database = PathBuf::from(first["data"]["database"].as_str().expect("database path"));
    let before = (
        job_rows(&database),
        count(&database, "routing_decisions"),
        count(&database, "routing_reviews"),
        count(&database, "routing_checks"),
        count(&database, "routing_skipped"),
        count(&database, "job_results"),
    );

    let repeat = submit(&fixture, &job, &token, &document);
    assert_eq!(repeat.status.code(), Some(0), "{}", stderr(&repeat));
    assert_eq!(stderr(&repeat), "");
    let repeat = envelope(&repeat);
    assert_eq!(repeat["data"]["duplicate"], true);
    assert_eq!(repeat["data"]["job_ids"], job_ids);
    assert_eq!(repeat["data"]["reviews"], first["data"]["reviews"]);
    assert_eq!(repeat["data"]["job"]["id"], job.as_str());

    let after = (
        job_rows(&database),
        count(&database, "routing_decisions"),
        count(&database, "routing_reviews"),
        count(&database, "routing_checks"),
        count(&database, "routing_skipped"),
        count(&database, "job_results"),
    );
    assert_eq!(before, after, "a duplicate submission writes no row");
}

#[test]
fn an_empty_plan_records_that_no_lens_applies() {
    let fixture = fixture();
    let (job, token) = claimed_router_job(&fixture);
    let document = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[],
            &[("maintainability", "no lens applies")],
        ),
    );

    let output = submit(&fixture, &job, &token, &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let body = envelope(&output);
    assert_eq!(body["data"]["duplicate"], false);
    assert_eq!(body["data"]["job_ids"], json!([]));
    assert_eq!(body["data"]["reviews"], json!([]));
    assert_eq!(
        body["data"]["skipped"],
        json!([{ "lens": "maintainability", "reason": "no lens applies" }])
    );
    assert_eq!(body["data"]["job"]["state"], "finished");

    let database = PathBuf::from(body["data"]["database"].as_str().expect("database path"));
    assert_eq!(
        job_rows(&database)
            .iter()
            .map(|(kind, state, _)| (kind.as_str(), state.as_str()))
            .collect::<Vec<_>>(),
        [("route", "finished")],
        "an empty plan enqueues no review"
    );
    assert_eq!(count(&database, "routing_decisions"), 1);
    assert_eq!(count(&database, "routing_reviews"), 0);
    assert_eq!(count(&database, "routing_skipped"), 1);
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    let reason: String = connection
        .query_row("SELECT reason FROM routing_skipped", [], |row| row.get(0))
        .expect("read the justification");
    assert_eq!(reason, "no lens applies");
}

#[test]
fn a_plan_for_another_commit_is_refused_and_writes_nothing() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let (job, token) = claimed_router_job(&fixture);
    write(repo, "lib.ts", "export function value() { return 2; }\n");
    let other = commit(repo, "second");
    let document = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &other,
            &[("security", &["security/authorization"])],
            &[],
        ),
    );
    let database = database_path(&fixture);
    let before = (
        job_rows(&database),
        count(&database, "routing_decisions"),
        count(&database, "job_results"),
    );

    let output = submit(&fixture, &job, &token, &document);
    assert_eq!(output.status.code(), Some(2), "{}", stdout(&output));
    let message = stderr(&output);
    assert!(message.contains("commit"), "{message}");
    assert!(message.contains(&other), "{message}");

    let after = (
        job_rows(&database),
        count(&database, "routing_decisions"),
        count(&database, "job_results"),
    );
    assert_eq!(before, after, "a refused plan writes nothing");
}

#[test]
fn an_unknown_lens_or_check_is_refused_before_the_store_is_touched() {
    let fixture = fixture();
    let (job, token) = claimed_router_job(&fixture);
    let database = database_path(&fixture);
    let before = fs::read(&database).expect("read the store");

    let unknown_lens = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[("securty", &["security/authorization"])],
            &[],
        ),
    );
    let output = submit(&fixture, &job, &token, &unknown_lens);
    assert_eq!(output.status.code(), Some(2), "{}", stdout(&output));
    let message = stderr(&output);
    assert!(message.contains("reviews[0].lens"), "{message}");
    assert_eq!(fs::read(&database).expect("read the store"), before);

    let unknown_check = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[("security", &["security/authorization", "security/magic"])],
            &[],
        ),
    );
    let output = submit(&fixture, &job, &token, &unknown_check);
    assert_eq!(output.status.code(), Some(2), "{}", stdout(&output));
    let message = stderr(&output);
    assert!(message.contains("reviews[0].checks[1]"), "{message}");
    assert!(message.contains("security/magic"), "{message}");
    assert_eq!(fs::read(&database).expect("read the store"), before);
    assert_eq!(count(&database, "routing_decisions"), 0);
}

#[test]
fn a_router_at_its_attempt_limit_is_recorded_incomplete_and_never_approved() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let (job, token) = claimed_router_job(&fixture);
    let database = database_path(&fixture);
    {
        let connection = rusqlite::Connection::open(&database).expect("open the store directly");
        connection
            .execute("UPDATE jobs SET max_attempts = 1 WHERE id = ?1", [&job])
            .expect("lower the attempt limit");
        connection
            .execute(
                "UPDATE jobs SET lease_expires_at = datetime('now', '-1 seconds') WHERE id = ?1",
                [&job],
            )
            .expect("expire the lease");
    }

    let exhausted = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(exhausted.status.code(), Some(0), "{}", stderr(&exhausted));
    let exhausted = envelope(&exhausted);
    assert_eq!(exhausted["data"]["outcome"], "exhausted");
    assert_eq!(exhausted["data"]["job"]["id"], job.as_str());
    assert_eq!(exhausted["data"]["job"]["state"], "failed");
    assert_eq!(
        exhausted["data"]["job"]["failure_reason"],
        "routing_incomplete"
    );
    assert_eq!(count(&database, "routing_decisions"), 0);
    assert_eq!(count(&database, "jobs"), 1, "no review work is invented");
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    let (accepted, reason): (i64, Option<String>) = connection
        .query_row(
            "SELECT count(*), max(reason) FROM job_results WHERE accepted = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read the accepted results");
    assert_eq!(accepted, 0, "nothing was approved");
    assert_eq!(reason, None);
    drop(connection);

    // A plan arriving afterwards cannot approve the job either.
    let document = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[("security", &["security/authorization"])],
            &[],
        ),
    );
    let late = submit(&fixture, &job, &token, &document);
    assert_eq!(late.status.code(), Some(5), "{}", stdout(&late));
    assert!(stderr(&late).contains("failed"), "{}", stderr(&late));
    assert_eq!(count(&database, "routing_decisions"), 0);
    assert_eq!(count(&database, "jobs"), 1);
}

#[test]
fn nothing_here_starts_a_review_or_touches_a_graph_revision() {
    let fixture = fixture();
    let (job, token) = claimed_router_job(&fixture);
    let database = database_path(&fixture);
    let graph_rows = |table: &str| count(&database, table);
    let before = (
        graph_rows("graph_revisions"),
        graph_rows("definitions"),
        graph_rows("resolved_calls"),
        graph_rows("unresolved_call_sites"),
    );

    let document = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[("performance", &["performance/hot_path"])],
            &[],
        ),
    );
    let output = submit(&fixture, &job, &token, &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    let after = (
        graph_rows("graph_revisions"),
        graph_rows("definitions"),
        graph_rows("resolved_calls"),
        graph_rows("unresolved_call_sites"),
    );
    assert_eq!(before, after, "routing writes no graph row");
    assert_eq!(
        count(&database, "jobs"),
        2,
        "the router job and one review job, nothing else"
    );
}

#[test]
fn prints_a_human_report_for_an_accepted_and_a_repeated_plan() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let (job, token) = claimed_router_job(&fixture);
    let document = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[("security", &["security/authorization"])],
            &[("performance", "no hot path changed")],
        ),
    );
    let args = [
        "router",
        "submit",
        "--job",
        &job,
        "--lease-token",
        &token,
        "--document",
        document.to_str().expect("document path is UTF-8"),
    ];

    let accepted = run(repo, &args);
    assert_eq!(accepted.status.code(), Some(0), "{}", stderr(&accepted));
    let human = stdout(&accepted);
    assert!(
        human.contains(&format!("router job {job} accepted")),
        "{human}"
    );
    assert!(human.contains("risk high"), "{human}");
    assert!(human.contains("review security job "), "{human}");
    assert!(
        human.contains("skipped performance no hot path changed"),
        "{human}"
    );

    let repeated = run(repo, &args);
    assert_eq!(repeated.status.code(), Some(0), "{}", stderr(&repeated));
    assert!(
        stdout(&repeated).contains(&format!("router job {job} already accepted")),
        "{}",
        stdout(&repeated)
    );
}

#[test]
fn a_changed_binding_is_not_an_idempotent_replay() {
    let fixture = fixture();
    let (job, token) = claimed_router_job(&fixture);
    let reviews = [("correctness", &["correctness/data_integrity"][..])];
    let document = plan_file(
        &fixture,
        &plan(&fixture.candidate, &fixture.commit, &reviews, &[]),
    );
    let first = submit(&fixture, &job, &token, &document);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));

    let database = database_path(&fixture);
    let before = fs::read(&database).expect("read the store");
    let changed = plan_file(
        &fixture,
        &plan("another-candidate", &fixture.commit, &reviews, &[]),
    );
    let rejected = submit(&fixture, &job, &token, &changed);
    assert_eq!(rejected.status.code(), Some(2), "{}", stdout(&rejected));
    assert!(stderr(&rejected).contains("routing plan field `candidate_id`"));
    assert_eq!(fs::read(&database).expect("read the store"), before);
}

#[test]
fn a_review_that_already_finished_is_not_reported_as_queued() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let reviews = [("correctness", &["correctness/data_integrity"][..])];

    // Finish the correctness review before the router plans that lens.
    let submitted = run(
        fixture.dir.path(),
        &[
            "job",
            "submit",
            "--candidate",
            &fixture.candidate,
            "--commit",
            &fixture.commit,
            "--kind",
            "review.correctness",
            "--json",
        ],
    );
    assert_eq!(submitted.status.code(), Some(0), "{}", stderr(&submitted));
    let claimed = run(
        fixture.dir.path(),
        &["job", "claim", "--lease-seconds", "300", "--json"],
    );
    assert_eq!(claimed.status.code(), Some(0), "{}", stderr(&claimed));
    let claimed = envelope(&claimed);
    let review_id = claimed["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let token = claimed["data"]["lease_token"]
        .as_str()
        .expect("lease token")
        .to_owned();
    let finished = run(
        fixture.dir.path(),
        &[
            "job",
            "finish",
            "--job",
            &review_id,
            "--lease-token",
            &token,
            "--json",
        ],
    );
    assert_eq!(finished.status.code(), Some(0), "{}", stderr(&finished));

    let (job, router_token) = claimed_router_job(&fixture);
    let document = plan_file(
        &fixture,
        &plan(&fixture.candidate, &fixture.commit, &reviews, &[]),
    );
    let refused = submit(&fixture, &job, &router_token, &document);
    assert_eq!(refused.status.code(), Some(5), "{}", stdout(&refused));
    assert!(stderr(&refused).contains("already has a finished review"));
    assert_eq!(count(&database, "routing_decisions"), 0);
}

#[test]
fn a_check_can_only_be_judged_by_the_lens_that_owns_it() {
    let fixture = fixture();
    let (job, token) = claimed_router_job(&fixture);
    let document = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[("performance", &["correctness/data_integrity"])],
            &[],
        ),
    );
    let refused = submit(&fixture, &job, &token, &document);
    assert_eq!(refused.status.code(), Some(2), "{}", stdout(&refused));
    assert!(stderr(&refused).contains("belongs to `correctness`"));
}

#[test]
fn a_different_plan_for_the_same_job_is_not_a_replay() {
    let fixture = fixture();
    let (job, token) = claimed_router_job(&fixture);
    let first = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[("correctness", &["correctness/data_integrity"])],
            &[],
        ),
    );
    let accepted = submit(&fixture, &job, &token, &first);
    assert_eq!(accepted.status.code(), Some(0), "{}", stderr(&accepted));
    let database = database_path(&fixture);
    let before = fs::read(&database).expect("read the store");

    // Same job, same binding, different work: this is not the plan it routed.
    let second = plan_file(
        &fixture,
        &plan(
            &fixture.candidate,
            &fixture.commit,
            &[("performance", &["performance/scaling"])],
            &[],
        ),
    );
    let refused = submit(&fixture, &job, &token, &second);
    assert_eq!(refused.status.code(), Some(5), "{}", stdout(&refused));
    assert!(stderr(&refused).contains("already routed a different plan"));
    assert_eq!(fs::read(&database).expect("read the store"), before);
}
