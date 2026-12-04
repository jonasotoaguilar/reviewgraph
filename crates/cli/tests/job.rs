//! End-to-end behaviour of `reviewgraph job` against real Git repositories.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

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

/// The lease token a successful claim reports, required to report its result.
fn claim_token(claimed: &Value) -> String {
    claimed["data"]["lease_token"]
        .as_str()
        .expect("a claim reports its lease token")
        .to_owned()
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
    assert_eq!(opened.status.code(), Some(0));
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

fn submit(repo: &Path, candidate: &str, commit: &str, kind: &str) -> Value {
    let output = run(
        repo,
        &[
            "job",
            "submit",
            "--candidate",
            candidate,
            "--commit",
            commit,
            "--kind",
            kind,
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    envelope(&output)
}

fn result_rows(database: &Path) -> Vec<(String, i64, bool)> {
    let connection = rusqlite::Connection::open(database).expect("open the store directly");
    connection
        .prepare("SELECT job_id, generation, accepted FROM job_results ORDER BY id")
        .expect("prepare the result query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the results")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the results")
}

#[test]
fn submits_lists_claims_and_finishes_jobs_with_a_repeatable_envelope() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let first = submit(repo, &fixture.candidate, &fixture.commit, "review");

    assert_eq!(
        keys(&first),
        BTreeSet::from([
            "schema_version",
            "ok",
            "data",
            "warnings",
            "error",
            "request_id",
        ])
    );
    assert_eq!(first["schema_version"], 1);
    assert_eq!(first["ok"], true);
    assert_eq!(first["error"], Value::Null);
    assert_eq!(first["warnings"], serde_json::json!([]));
    let data = &first["data"];
    assert_eq!(
        keys(data),
        BTreeSet::from(["repository", "database", "job", "duplicate"])
    );
    assert_eq!(data["duplicate"], false);
    let job = &data["job"];
    assert_eq!(
        keys(job),
        BTreeSet::from([
            "id",
            "candidate_id",
            "commit",
            "generation",
            "kind",
            "state",
            "attempts",
            "max_attempts",
            "lease_expires_at",
            "failure_reason",
            "created_at",
        ])
    );
    let id = job["id"].as_str().expect("job id").to_owned();
    assert_eq!(job["candidate_id"], fixture.candidate.as_str());
    assert_eq!(job["commit"], fixture.commit.as_str());
    assert_eq!(job["generation"], 1);
    assert_eq!(job["kind"], "review");
    assert_eq!(job["state"], "queued");
    assert_eq!(job["attempts"], 0);
    assert_eq!(job["max_attempts"], 3);
    assert_eq!(job["lease_expires_at"], Value::Null);
    assert_eq!(job["failure_reason"], Value::Null);

    let repeat = submit(repo, &fixture.candidate, &fixture.commit, "review");
    assert_eq!(repeat["data"]["duplicate"], true);
    assert_eq!(repeat["data"]["job"]["id"], id.as_str());

    let list = run(repo, &["job", "list", "--json"]);
    assert_eq!(list.status.code(), Some(0));
    assert_eq!(stderr(&list), "");
    let list = envelope(&list);
    assert_eq!(
        keys(&list["data"]),
        BTreeSet::from(["repository", "database", "jobs"])
    );
    let jobs = list["data"]["jobs"].as_array().expect("jobs are an array");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], id.as_str());

    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    let token = claim_token(&envelope(&claimed));
    assert_eq!(claimed.status.code(), Some(0));
    assert_eq!(stderr(&claimed), "");
    let claimed = envelope(&claimed);
    assert_eq!(
        keys(&claimed["data"]),
        BTreeSet::from(["repository", "database", "outcome", "lease_token", "job"])
    );
    assert_eq!(claimed["data"]["outcome"], "claimed");
    assert_eq!(claimed["data"]["job"]["id"], id.as_str());
    assert_eq!(claimed["data"]["job"]["state"], "claimed");
    assert_eq!(claimed["data"]["job"]["attempts"], 1);
    assert!(claimed["data"]["job"]["lease_expires_at"].is_string());

    let empty = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(empty.status.code(), Some(0));
    assert_eq!(stderr(&empty), "");
    let empty = envelope(&empty);
    assert_eq!(empty["data"]["outcome"], "empty");
    assert_eq!(empty["data"]["lease_token"], Value::Null);
    assert_eq!(empty["data"]["job"], Value::Null);

    let finished = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            &id,
            "--lease-token",
            &token,
            "--json",
        ],
    );
    assert_eq!(finished.status.code(), Some(0));
    assert_eq!(stderr(&finished), "");
    let finished = envelope(&finished);
    assert_eq!(
        keys(&finished["data"]),
        BTreeSet::from([
            "repository",
            "database",
            "job",
            "outcome",
            "current_generation",
        ])
    );
    assert_eq!(finished["data"]["outcome"], "accepted");
    assert_eq!(finished["data"]["job"]["state"], "finished");
    assert_eq!(finished["data"]["job"]["lease_expires_at"], Value::Null);
    assert_eq!(finished["data"]["current_generation"], 1);

    let accepted_repeat = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            &id,
            "--lease-token",
            &token,
            "--json",
        ],
    );
    assert_eq!(accepted_repeat.status.code(), Some(0));
    assert_eq!(stderr(&accepted_repeat), "");
    let accepted_repeat = envelope(&accepted_repeat);
    assert_eq!(accepted_repeat["data"]["outcome"], "duplicate");
    assert_eq!(accepted_repeat["data"]["job"]["state"], "finished");

    let database = PathBuf::from(first["data"]["database"].as_str().expect("database path"));
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    let (jobs, accepted): (i64, i64) = connection
        .query_row(
            "SELECT (SELECT count(*) FROM jobs), (SELECT count(*) FROM job_results WHERE accepted = 1)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read the queue");
    assert_eq!(jobs, 1, "a duplicate submission writes one job");
    assert_eq!(accepted, 1, "a repeated result is applied once");
}

#[test]
fn fails_a_job_and_reports_the_recorded_failure_on_repeat() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let submitted = submit(repo, &fixture.candidate, &fixture.commit, "native");
    let id = submitted["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    let token = claim_token(&envelope(&claimed));

    let failed = run(
        repo,
        &[
            "job",
            "fail",
            "--job",
            &id,
            "--lease-token",
            &token,
            "--reason",
            "provider failed",
            "--json",
        ],
    );
    assert_eq!(failed.status.code(), Some(0));
    assert_eq!(stderr(&failed), "");
    let failed = envelope(&failed);
    assert_eq!(failed["data"]["job"]["state"], "failed");
    assert_eq!(failed["data"]["job"]["failure_reason"], "provider failed");
    assert_eq!(failed["data"]["duplicate"], false);

    let repeat = run(
        repo,
        &[
            "job",
            "fail",
            "--job",
            &id,
            "--lease-token",
            &token,
            "--reason",
            "a later reason",
            "--json",
        ],
    );
    assert_eq!(repeat.status.code(), Some(0));
    assert_eq!(stderr(&repeat), "");
    let repeat = envelope(&repeat);
    assert_eq!(repeat["data"]["duplicate"], true);
    assert_eq!(repeat["data"]["job"]["failure_reason"], "provider failed");
}

#[test]
fn rejects_a_stale_result_and_keeps_the_current_one() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let old = submit(repo, &fixture.candidate, &fixture.commit, "review");
    let old_id = old["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let database = PathBuf::from(old["data"]["database"].as_str().expect("database path"));
    {
        let connection = rusqlite::Connection::open(&database).expect("open the store directly");
        connection
            .execute(
                "UPDATE candidates SET generation = 2 WHERE id = ?1",
                [&fixture.candidate],
            )
            .expect("supersede the candidate generation");
    }
    // A result may only be reported by a claimant holding the lease.
    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(claimed.status.code(), Some(0));
    let old_token = claim_token(&envelope(&claimed));

    let stale = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            &old_id,
            "--lease-token",
            &old_token,
            "--json",
        ],
    );
    assert_eq!(stale.status.code(), Some(0));
    assert_eq!(stderr(&stale), "");
    let stale = envelope(&stale);
    assert_eq!(stale["data"]["outcome"], "rejected");
    assert_eq!(stale["data"]["job"]["state"], "failed");
    assert_eq!(stale["data"]["job"]["generation"], 1);
    assert_eq!(stale["data"]["current_generation"], 2);

    let repeat = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            &old_id,
            "--lease-token",
            &old_token,
            "--json",
        ],
    );
    assert_eq!(repeat.status.code(), Some(0));
    let repeat = envelope(&repeat);
    assert_eq!(repeat["data"]["outcome"], "rejected");
    assert_eq!(
        result_rows(&database).len(),
        1,
        "the rejected result is kept as history, once"
    );

    let current = submit(repo, &fixture.candidate, &fixture.commit, "review");
    assert_ne!(current["data"]["job"]["id"], old_id.as_str());
    assert_eq!(current["data"]["job"]["generation"], 2);
    let current_id = current["data"]["job"]["id"]
        .as_str()
        .expect("current job id")
        .to_owned();
    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    let token = claim_token(&envelope(&claimed));
    assert_eq!(claimed.status.code(), Some(0));
    let accepted = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            &current_id,
            "--lease-token",
            &token,
            "--json",
        ],
    );
    assert_eq!(accepted.status.code(), Some(0));
    assert_eq!(envelope(&accepted)["data"]["outcome"], "accepted");

    let again = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            &old_id,
            "--lease-token",
            &old_token,
            "--json",
        ],
    );
    assert_eq!(again.status.code(), Some(0));
    assert_eq!(envelope(&again)["data"]["outcome"], "rejected");
    assert_eq!(
        result_rows(&database),
        vec![(old_id, 1, false), (current_id, 2, true)],
        "a stale result never overwrites the current accepted result"
    );
}

#[test]
fn reports_an_exhausted_job_without_handing_it_out_again() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let submitted = submit(repo, &fixture.candidate, &fixture.commit, "review");
    let id = submitted["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let database = PathBuf::from(
        submitted["data"]["database"]
            .as_str()
            .expect("database path"),
    );
    {
        let connection = rusqlite::Connection::open(&database).expect("open the store directly");
        connection
            .execute("UPDATE jobs SET max_attempts = 1 WHERE id = ?1", [&id])
            .expect("lower the attempt limit");
    }

    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(claimed.status.code(), Some(0));
    let claimed = envelope(&claimed);
    assert_eq!(claimed["data"]["outcome"], "claimed");
    assert_eq!(claimed["data"]["job"]["attempts"], 1);

    {
        let connection = rusqlite::Connection::open(&database).expect("open the store directly");
        connection
            .execute(
                "UPDATE jobs SET lease_expires_at = datetime('now', '-1 seconds') WHERE id = ?1",
                [&id],
            )
            .expect("expire the lease");
    }

    let exhausted = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(exhausted.status.code(), Some(0));
    assert_eq!(stderr(&exhausted), "");
    let exhausted = envelope(&exhausted);
    assert_eq!(exhausted["data"]["outcome"], "exhausted");
    assert_eq!(exhausted["data"]["job"]["id"], id.as_str());
    assert_eq!(exhausted["data"]["job"]["attempts"], 1);
    assert_eq!(exhausted["data"]["job"]["max_attempts"], 1);

    let repeat = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(repeat.status.code(), Some(0));
    assert_eq!(envelope(&repeat)["data"]["outcome"], "exhausted");

    let list = run(repo, &["job", "list", "--json"]);
    assert_eq!(list.status.code(), Some(0));
    let list = envelope(&list);
    let jobs = list["data"]["jobs"].as_array().expect("jobs are an array");
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        jobs[0]["attempts"], 1,
        "the exhausted job is not handed out"
    );
}

#[test]
fn reports_invalid_usage_and_runtime_failure_with_the_existing_codes() {
    let fixture = fixture();
    let repo = fixture.dir.path();

    let invalid = run(repo, &["job", "submit", "--json"]);
    assert_eq!(invalid.status.code(), Some(2));
    let invalid = envelope(&invalid);
    assert_eq!(invalid["ok"], false);
    assert_eq!(invalid["error"]["kind"], "invalid_usage");

    let missing = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            "missing",
            "--lease-token",
            "missing-token",
            "--json",
        ],
    );
    assert_eq!(missing.status.code(), Some(5));
    let missing = envelope(&missing);
    assert_eq!(missing["ok"], false);
    assert_eq!(missing["error"]["kind"], "runtime_failure");
    assert!(
        missing["error"]["message"]
            .as_str()
            .expect("message")
            .contains("missing")
    );
}

#[test]
fn prints_human_reports_and_repeats_are_reportable() {
    let fixture = fixture();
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
            "review",
        ],
    );
    assert_eq!(submitted.status.code(), Some(0));
    assert_eq!(stderr(&submitted), "");
    let human = stdout(&submitted);
    assert!(human.contains("submitted"), "{human}");
    assert!(human.contains("review"), "{human}");

    let repeated = run(
        repo,
        &[
            "job",
            "submit",
            "--candidate",
            &fixture.candidate,
            "--commit",
            &fixture.commit,
            "--kind",
            "review",
        ],
    );
    assert_eq!(repeated.status.code(), Some(0));
    assert!(stdout(&repeated).contains("already submitted"));

    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300"]);
    assert_eq!(claimed.status.code(), Some(0));
    assert!(stdout(&claimed).contains("claimed"));

    let empty = run(repo, &["job", "claim", "--lease-seconds", "300"]);
    assert_eq!(empty.status.code(), Some(0));
    assert!(stdout(&empty).contains("no claimable job"));

    let list = run(repo, &["job", "list"]);
    assert_eq!(list.status.code(), Some(0));
    let list = stdout(&list);
    assert!(list.contains("repository "), "{list}");
    assert!(list.contains("job "), "{list}");
}

#[test]
fn a_malformed_submission_is_refused_without_writing() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let listed = run(repo, &["job", "list", "--json"]);
    assert_eq!(listed.status.code(), Some(0));
    let body = envelope(&listed);
    let database = PathBuf::from(body["data"]["database"].as_str().expect("database path"));
    let before = fs::read(&database).expect("read the store");

    for (commit, kind) in [
        ("not-a-sha", "review"),
        (fixture.commit.as_str(), ""),
        (fixture.commit.as_str(), " review"),
    ] {
        let output = run(
            repo,
            &[
                "job",
                "submit",
                "--candidate",
                &fixture.candidate,
                "--commit",
                commit,
                "--kind",
                kind,
            ],
        );
        assert_eq!(output.status.code(), Some(2), "{}", stdout(&output));
        assert!(!stderr(&output).is_empty());
        assert_eq!(fs::read(&database).expect("read the store"), before);
    }
    let listed = run(repo, &["job", "list", "--json"]);
    assert_eq!(listed.status.code(), Some(0));
    assert_eq!(envelope(&listed)["data"]["jobs"], serde_json::json!([]));
}

#[test]
fn a_result_needs_a_live_lease() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let submitted = submit(repo, &fixture.candidate, &fixture.commit, "review");
    let id = submitted["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();

    let unclaimed = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            &id,
            "--lease-token",
            "no-claim",
            "--json",
        ],
    );
    assert_eq!(unclaimed.status.code(), Some(5), "{}", stdout(&unclaimed));
    assert!(stderr(&unclaimed).contains("active lease"));

    let claimed = run(repo, &["job", "claim", "--lease-seconds", "1", "--json"]);
    let token = claim_token(&envelope(&claimed));
    assert_eq!(claimed.status.code(), Some(0));
    std::thread::sleep(std::time::Duration::from_secs(2));
    let expired = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            &id,
            "--lease-token",
            &token,
            "--json",
        ],
    );
    assert_eq!(expired.status.code(), Some(5), "{}", stdout(&expired));
    assert!(stderr(&expired).contains("active lease"));
}

#[test]
fn an_expired_claimant_cannot_finish_after_another_claim() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let submitted = submit(repo, &fixture.candidate, &fixture.commit, "review");
    let id = submitted["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let database = PathBuf::from(
        submitted["data"]["database"]
            .as_str()
            .expect("database path"),
    );

    let first = run(repo, &["job", "claim", "--lease-seconds", "1", "--json"]);
    assert_eq!(first.status.code(), Some(0));
    let first_token = claim_token(&envelope(&first));
    std::thread::sleep(std::time::Duration::from_secs(2));

    let second = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(second.status.code(), Some(0));
    let second = envelope(&second);
    assert_eq!(second["data"]["job"]["id"], id.as_str());
    assert_eq!(second["data"]["job"]["attempts"], 2);

    let stale = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            &id,
            "--lease-token",
            &first_token,
            "--json",
        ],
    );
    assert_eq!(stale.status.code(), Some(5), "{}", stdout(&stale));
    assert!(
        result_rows(&database).is_empty(),
        "a stale claimant wrote a result"
    );

    let second_token = claim_token(&second);
    let stale_fail = run(
        repo,
        &[
            "job",
            "fail",
            "--job",
            &id,
            "--lease-token",
            &first_token,
            "--reason",
            "stale claimant supplied this",
        ],
    );
    assert_eq!(stale_fail.status.code(), Some(5), "{}", stdout(&stale_fail));

    let finish = |token: &str| {
        run(
            repo,
            &[
                "job",
                "finish",
                "--job",
                &id,
                "--lease-token",
                token,
                "--json",
            ],
        )
    };
    let accepted = finish(&second_token);
    assert_eq!(accepted.status.code(), Some(0));
    assert_eq!(envelope(&accepted)["data"]["outcome"], "accepted");

    let duplicate = finish(&second_token);
    assert_eq!(duplicate.status.code(), Some(0));
    assert_eq!(envelope(&duplicate)["data"]["outcome"], "duplicate");

    let stale_repeat = finish(&first_token);
    assert_eq!(
        stale_repeat.status.code(),
        Some(5),
        "{}",
        stdout(&stale_repeat)
    );
    assert_eq!(result_rows(&database).len(), 1);
}

#[test]
fn the_human_claim_token_is_usable_and_never_listed() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let submitted = submit(repo, &fixture.candidate, &fixture.commit, "review");
    let id = submitted["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();

    let claim = run(repo, &["job", "claim", "--lease-seconds", "300"]);
    assert_eq!(claim.status.code(), Some(0));
    let claim_stdout = stdout(&claim);
    let token = claim_stdout
        .lines()
        .find_map(|line| line.strip_prefix("lease token "))
        .expect("a human claim prints its token")
        .to_owned();

    for args in [&["job", "list"][..], &["job", "list", "--json"][..]] {
        let listed = run(repo, args);
        assert_eq!(listed.status.code(), Some(0));
        assert!(
            !stdout(&listed).contains(&token),
            "a listing leaked a token"
        );
    }

    let finished = run(
        repo,
        &[
            "job",
            "finish",
            "--job",
            &id,
            "--lease-token",
            &token,
            "--json",
        ],
    );
    assert_eq!(finished.status.code(), Some(0), "{}", stderr(&finished));
    assert_eq!(envelope(&finished)["data"]["outcome"], "accepted");
}
