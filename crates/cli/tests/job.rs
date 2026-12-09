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

/// A repository with one candidate on `main` and a second branch that main does not contain.
struct Branches {
    dir: tempfile::TempDir,
    candidate: String,
    base: String,
    head: String,
    /// A commit on `side`, reachable from neither `main` nor the candidate's head.
    foreign: String,
}

fn branches() -> Branches {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    git(repo, &["checkout", "-q", "-b", "side"]);
    write(repo, "side.ts", "export const side = 1;\n");
    let foreign = commit(repo, "a commit on another branch");
    git(repo, &["checkout", "-q", "main"]);
    write(repo, "lib.ts", "export function value() { return 2; }\n");
    let head = commit(repo, "the branch moves on");

    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let opened = envelope(&opened);
    let candidate = opened["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    Branches {
        dir,
        candidate,
        base,
        head,
        foreign,
    }
}

fn jobs_stored(database: &Path) -> i64 {
    let connection = rusqlite::Connection::open(database).expect("open the store directly");
    connection
        .query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))
        .expect("count the jobs")
}

fn store_path(repo: &Path) -> PathBuf {
    reviewgraph_storage::database_path(repo).expect("resolve the store path")
}

/// Bytes of every file in the store's directory, so a refusal can be shown to write nothing.
///
/// `-shm` is left out, and only it: that file is not data but the WAL index SQLite keeps beside a
/// live log, and every reader moves the read marks in it — a refusal read included. Its *presence*
/// is compared by [`store_files`]; its content is not a property of the store. Everything that
/// holds data — the main file and any `-wal` — is compared byte for byte.
fn store_bytes(repo: &Path) -> Vec<(String, Vec<u8>)> {
    let directory = store_path(repo);
    let directory = directory.parent().expect("the store has a directory");
    let mut files = Vec::new();
    for entry in fs::read_dir(directory).expect("read the store directory") {
        let entry = entry.expect("a directory entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_file() && !name.ends_with("-shm") {
            files.push((name, fs::read(entry.path()).expect("read the store file")));
        }
    }
    files.sort();
    files
}

/// Submit and require a refusal: exit two, nothing on stdout, the reason on stderr.
fn submit_refused(repo: &Path, candidate: &str, commit: &str) -> String {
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
            "review",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert_eq!(stdout(&output), "", "a refusal writes nothing to stdout");
    stderr(&output)
}

/// Rule: a commit in the candidate branch's history is accepted, exactly as before.
///
/// Reachability is the test, and it includes the branch tip and every commit behind it, so a
/// submission made after the candidate was opened is accepted — the PRD records such a commit as
/// drift, not as an error.
#[test]
fn a_commit_in_the_branch_history_is_accepted() {
    let fixture = branches();
    let repo = fixture.dir.path();
    let database = store_path(repo);

    // Behind the head: the base the candidate was opened at.
    let behind = submit(repo, &fixture.candidate, &fixture.base, "review.base");
    assert_eq!(behind["data"]["job"]["commit"], fixture.base.as_str());
    assert_eq!(behind["data"]["duplicate"], false);
    // The head itself.
    let at_head = submit(repo, &fixture.candidate, &fixture.head, "review.head");
    assert_eq!(at_head["data"]["job"]["commit"], fixture.head.as_str());
    assert_eq!(at_head["data"]["duplicate"], false);
    assert_eq!(jobs_stored(&database), 2);
}

/// Rule: the same commit submitted twice is one job, and the second answer says so.
#[test]
fn a_repeated_submission_is_a_duplicate_and_writes_nothing() {
    let fixture = branches();
    let repo = fixture.dir.path();
    let database = store_path(repo);
    let first = submit(repo, &fixture.candidate, &fixture.head, "review");
    assert_eq!(first["data"]["duplicate"], false);
    let before = jobs_stored(&database);
    let again = submit(repo, &fixture.candidate, &fixture.head, "review");
    assert_eq!(again["data"]["duplicate"], true);
    assert_eq!(
        again["data"]["job"]["id"], first["data"]["job"]["id"],
        "the same job, not a second one"
    );
    assert_eq!(jobs_stored(&database), before);
}

/// Rule: a commit on another branch is refused, by name, and writes nothing.
///
/// The store is opened read-write by every accepted submission, so a refusal must be decided
/// before it: the database file, its directory and any sidecar stay byte-identical, and no job row
/// appears.
#[test]
fn a_commit_on_another_branch_is_refused_and_writes_nothing() {
    let fixture = branches();
    let repo = fixture.dir.path();
    let database = store_path(repo);
    let jobs = jobs_stored(&database);
    let bytes = store_bytes(repo);

    let message = submit_refused(repo, &fixture.candidate, &fixture.foreign);
    assert!(
        message.contains(&fixture.foreign),
        "the refusal names the commit: {message}"
    );
    assert!(
        message.contains("refs/heads/main"),
        "and the branch it is not in: {message}"
    );
    assert!(
        message.contains(&fixture.candidate),
        "and the candidate it is not this candidate's input for: {message}"
    );
    assert_eq!(jobs_stored(&database), jobs, "no job row was written");
    assert_eq!(store_bytes(repo), bytes, "the store is byte-identical");
}

/// Rule: a commit ahead of the head that is not reachable is refused like any other.
#[test]
fn a_commit_ahead_of_the_head_and_unreachable_is_refused() {
    let fixture = branches();
    let repo = fixture.dir.path();
    let database = store_path(repo);
    let jobs = jobs_stored(&database);
    let bytes = store_bytes(repo);
    // A commit made on `side` after the candidate's head: newer than the head, still not in its
    // history.
    git(repo, &["checkout", "-q", "side"]);
    write(repo, "side.ts", "export const side = 2;\n");
    let ahead = commit(repo, "another commit on the side branch");
    git(repo, &["checkout", "-q", "main"]);

    let message = submit_refused(repo, &fixture.candidate, &ahead);
    assert!(message.contains(&ahead), "{message}");
    assert!(message.contains("refs/heads/main"), "{message}");
    assert_eq!(jobs_stored(&database), jobs);
    assert_eq!(store_bytes(repo), bytes, "the store is byte-identical");
}

/// Rule: a commit reachable from the base but not from the candidate's branch is refused.
///
/// The candidate pins a base that another branch carries and this branch never merged, so the
/// commit is in the repository, in the base's history, and still not this candidate's work.
#[test]
fn a_commit_reachable_from_the_base_but_not_the_branch_is_refused() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let root = commit(repo, "root");
    // `base` moves ahead with a commit main never receives.
    git(repo, &["checkout", "-q", "-b", "base"]);
    write(repo, "base.ts", "export const base = 1;\n");
    let base_head = commit(repo, "a commit only the base branch has");
    git(repo, &["checkout", "-q", "main"]);
    write(repo, "lib.ts", "export function value() { return 2; }\n");
    let head = commit(repo, "the branch's own commit");
    assert_ne!(root, head);

    let opened = run(repo, &["candidate", "open", "--base", &base_head, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let database = store_path(repo);
    let jobs = jobs_stored(&database);

    // The base commit is reachable from `refs/heads/base` and from the candidate's base revision,
    // and still not from the branch the candidate reviews.
    assert_eq!(
        git(
            repo,
            &["merge-base", "--is-ancestor", &base_head, "refs/heads/base"]
        ),
        ""
    );
    let bytes = store_bytes(repo);
    let message = submit_refused(repo, &candidate, &base_head);
    assert!(message.contains(&base_head), "{message}");
    assert!(message.contains("refs/heads/main"), "{message}");
    assert!(message.contains(&candidate), "{message}");
    assert_eq!(jobs_stored(&database), jobs);
    assert_eq!(store_bytes(repo), bytes, "the store is byte-identical");
}

/// Rule: an unknown revision is invalid usage, and the same refusal as before.
#[test]
fn an_unknown_revision_is_refused() {
    let fixture = branches();
    let repo = fixture.dir.path();
    let message = submit_refused(repo, &fixture.candidate, "deadbeef");
    assert!(message.contains("deadbeef"), "{message}");
}

/// Rule: an unknown candidate is invalid usage too, not a runtime failure.
///
/// The caller named a candidate this repository does not hold. That is the same kind of mistake as
/// a typo in a commit id — nothing can be done about it at runtime — so it exits two, and the
/// existing store is left exactly as it was.
#[test]
fn an_unknown_candidate_is_refused_with_exit_two() {
    let fixture = branches();
    let repo = fixture.dir.path();
    let database = store_path(repo);
    let jobs = jobs_stored(&database);
    let bytes = store_bytes(repo);
    let message = submit_refused(repo, "no-such-candidate", &fixture.head);
    assert!(message.contains("no-such-candidate"), "{message}");
    assert_eq!(jobs_stored(&database), jobs);
    assert_eq!(store_bytes(repo), bytes);
}

/// Rule: a refusal in a repository with no store leaves no store behind.
#[test]
fn a_refusal_creates_no_store() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let head = commit(repo, "base");
    let store = store_path(repo);
    assert!(!store.exists(), "the fixture has no store yet");
    let message = submit_refused(repo, "no-such-candidate", &head);
    assert!(message.contains("no-such-candidate"), "{message}");
    assert!(!store.exists(), "a refusal creates no store");
}

/// Rule: a deleted branch still answers from the history the candidate recorded.
///
/// A branch that was merged and deleted no longer resolves, so the candidate's recorded head is
/// what its history means: a commit behind it is accepted, one outside it is refused. Nothing
/// fails open, and nothing is refused that the recorded head reaches.
#[test]
fn a_merged_and_deleted_branch_falls_back_to_the_recorded_head() {
    let fixture = branches();
    let repo = fixture.dir.path();
    // A merged branch: its commits live on in main's history after the branch ref is gone.
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge side",
            "side",
        ],
    );
    assert!(
        commit_is_present(repo, &fixture.foreign),
        "the fixture merged the side commit"
    );

    // A candidate on `doomed`, opened at `doomed_head`, whose branch ref then stops resolving.
    git(repo, &["checkout", "-q", "-b", "doomed"]);
    write(repo, "doomed.ts", "export const doomed = 1;\n");
    let doomed_head = commit(repo, "a commit on a doomed branch");
    let opened = run(
        repo,
        &["candidate", "open", "--base", &doomed_head, "--json"],
    );
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    git(repo, &["checkout", "-q", "main"]);
    // Renaming keeps every commit: what changes is the ref the candidate recorded.
    git(repo, &["branch", "-q", "-m", "doomed", "renamed"]);
    let gone = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", "refs/heads/doomed"])
        .output()
        .expect("git is available");
    assert!(!gone.status.success(), "the recorded branch ref is gone");

    let accepted = submit(repo, &candidate, &doomed_head, "review");
    assert_eq!(
        accepted["data"]["job"]["commit"],
        doomed_head.as_str(),
        "the recorded head is still this candidate's history"
    );
    // And the fallback refuses rather than opening the door: `side`'s commit is not in the
    // recorded head's history.
    git(repo, &["checkout", "-q", "-b", "elsewhere", "main"]);
    write(repo, "elsewhere.ts", "export const elsewhere = 1;\n");
    let outside = commit(repo, "a commit outside the recorded head");
    git(repo, &["checkout", "-q", "main"]);
    let message = submit_refused(repo, &candidate, &outside);
    assert!(message.contains(&outside), "{message}");
}

/// Rule: a detached worktree does not change the answer; the branch decides.
#[test]
fn a_detached_worktree_still_decides_from_the_branch() {
    let fixture = branches();
    let repo = fixture.dir.path();
    git(repo, &["checkout", "-q", "--detach", &fixture.head]);
    let accepted = submit(repo, &fixture.candidate, &fixture.head, "review");
    assert_eq!(accepted["data"]["job"]["commit"], fixture.head.as_str());
    let message = submit_refused(repo, &fixture.candidate, &fixture.foreign);
    assert!(message.contains("refs/heads/main"), "{message}");
}

fn commit_is_present(repo: &Path, commit: &str) -> bool {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .output()
        .expect("git is available");
    output.status.success()
}

/// Rule: when the candidate's branch and recorded head both fail to resolve, the refusal says so.
///
/// Nothing is admitted on a read that never happened, and the message names what it tried rather
/// than claiming the commit is on another branch — the store cannot tell the two apart.
#[test]
fn an_unresolvable_branch_and_head_is_refused_by_name() {
    let fixture = branches();
    let repo = fixture.dir.path();
    let database = store_path(repo);
    {
        let connection = rusqlite::Connection::open(&database).expect("open the store directly");
        connection
            .execute(
                "UPDATE candidates SET branch_ref = 'refs/heads/gone', head_commit = ?1 WHERE id = ?2",
                rusqlite::params![
                    "0000000000000000000000000000000000000000",
                    fixture.candidate
                ],
            )
            .expect("retarget the candidate at references that resolve to nothing");
    }
    let jobs = jobs_stored(&database);
    let bytes = store_bytes(repo);
    let message = submit_refused(repo, &fixture.candidate, &fixture.head);
    assert!(message.contains("refs/heads/gone"), "{message}");
    assert!(message.contains(&fixture.candidate), "{message}");
    assert_eq!(jobs_stored(&database), jobs);
    assert_eq!(store_bytes(repo), bytes);
}

/// The journal mode the store file itself declares, read from its header and nothing else.
///
/// Opening the database to ask this question would change the thing being measured, and a store in
/// WAL mode is exactly what must not be touched: bytes 18 and 19 of the header are the file's
/// write/read versions, `2` for WAL and `1` for a rollback journal.
fn store_mode(repo: &Path) -> String {
    let bytes = fs::read(store_path(repo)).expect("read the store file");
    if bytes[18] == 2 || bytes[19] == 2 {
        "wal".to_owned()
    } else {
        "rollback".to_owned()
    }
}

/// Every file in the store's directory, by name, without opening anything.
fn store_files(repo: &Path) -> Vec<String> {
    let directory = store_path(repo);
    let directory = directory.parent().expect("the store has a directory");
    let mut names: Vec<String> = fs::read_dir(directory)
        .expect("read the store directory")
        .map(|entry| {
            entry
                .expect("a directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// Leave a WAL store as a clean close does: everything checkpointed and no sidecar behind.
fn clean_wal_store(repo: &Path) {
    let connection = rusqlite::Connection::open(store_path(repo)).expect("open the store");
    connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .expect("checkpoint the store");
    drop(connection);
}

/// A commit object whose parent does not exist: Git cannot read this history.
///
/// It is what a repository with a pruned or damaged object database looks like to a history read,
/// and the object really is written, so every revision read sees a commit that exists.
fn commit_with_missing_parent(repo: &Path) -> String {
    let tree = git(repo, &["rev-parse", "HEAD^{tree}"]).trim().to_owned();
    let parent = "1".repeat(40);
    let body = format!(
        "tree {tree}\nparent {parent}\nauthor Fixture <fixture@example.invalid> 1 +0000\ncommitter Fixture <fixture@example.invalid> 1 +0000\n\nan orphan commit\n"
    );
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["hash-object", "-w", "-t", "commit", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("git hash-object runs");
    {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("stdin is piped")
            .write_all(body.as_bytes())
            .expect("write the commit body");
    }
    let output = child.wait_with_output().expect("hash-object finishes");
    assert!(
        output.status.success(),
        "git hash-object failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("stdout is UTF-8")
        .trim()
        .to_owned()
}

/// A refusal in a repository with a store, and the store's own state before and after.
fn refusal_leaves_the_store_alone(repo: &Path, candidate: &str, commit: &str) -> (i32, String) {
    let database = store_path(repo);
    let jobs = jobs_stored(&database);
    let bytes = store_bytes(repo);
    let files = store_files(repo);
    let mode = store_mode(repo);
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
            "review",
        ],
    );
    let code = output.status.code().expect("the command exits");
    assert_ne!(code, 0, "a refused submission is not a success");
    assert_eq!(stdout(&output), "", "a refusal writes nothing to stdout");
    assert_eq!(jobs_stored(&database), jobs, "no job row was written");
    assert_eq!(store_bytes(repo), bytes, "the store is byte-identical");
    assert_eq!(store_files(repo), files, "no file was added or removed");
    assert_eq!(store_mode(repo), mode, "the journal mode is unchanged");
    (code, stderr(&output))
}

/// Rule: a refusal whose history read fails is decided before the store is opened.
///
/// The history question is Git's, so it needs no database: a store left in rollback mode must stay
/// there, byte-identical, when the answer is that the history cannot be read at all.
#[test]
fn an_unreadable_history_is_refused_without_opening_the_store() {
    let fixture = branches();
    let repo = fixture.dir.path();
    let store = store_path(repo);
    {
        let connection = rusqlite::Connection::open(&store).expect("open the store directly");
        connection
            .execute_batch("PRAGMA journal_mode=DELETE;")
            .expect("leave the store in rollback mode");
    }
    assert_eq!(store_mode(repo), "rollback");
    let orphan = commit_with_missing_parent(repo);

    let (code, message) = refusal_leaves_the_store_alone(repo, &fixture.candidate, &orphan);
    assert_eq!(
        code, 5,
        "a history Git cannot read is a runtime failure: {message}"
    );
    assert!(
        message.contains(&orphan),
        "the refusal names the commit: {message}"
    );
    assert!(
        message.contains("refs/heads/main"),
        "and the branch: {message}"
    );
    assert!(
        message.contains(&fixture.candidate),
        "and the candidate: {message}"
    );
}

/// Rule: no refusal leaves a sidecar behind on a WAL store.
///
/// A clean close of a WAL store leaves the single database file; a refusal must leave exactly that,
/// for every kind of refusal — the ordinary answer the store could give, and the ones that never
/// needed the store at all.
#[test]
fn no_refusal_leaves_a_sidecar_on_a_wal_store() {
    let fixture = branches();
    let repo = fixture.dir.path();
    let database = store_path(repo);

    for (label, candidate, commit) in [
        (
            "unknown candidate",
            "no-such-candidate".to_owned(),
            fixture.head.clone(),
        ),
        (
            "foreign commit",
            fixture.candidate.clone(),
            fixture.foreign.clone(),
        ),
        (
            "unknown revision",
            fixture.candidate.clone(),
            "deadbeef".to_owned(),
        ),
        (
            "unreadable history",
            fixture.candidate.clone(),
            String::new(),
        ),
    ] {
        clean_wal_store(repo);
        assert_eq!(
            store_files(repo),
            vec![
                database
                    .file_name()
                    .expect("the store has a name")
                    .to_string_lossy()
                    .into_owned()
            ],
            "the fixture starts from a clean WAL store"
        );
        let commit = if commit.is_empty() {
            commit_with_missing_parent(repo)
        } else {
            commit
        };
        let (code, message) = refusal_leaves_the_store_alone(repo, &candidate, &commit);
        assert_ne!(code, 0, "{label}: {message}");
        assert_eq!(
            store_files(repo),
            vec![
                database
                    .file_name()
                    .expect("the store has a name")
                    .to_string_lossy()
                    .into_owned()
            ],
            "{label} left a sidecar behind: {message}"
        );
        assert_eq!(store_mode(repo), "wal", "{label} changed the journal mode");
    }
}

/// Rule: every refusal names the commit, the branch and the candidate.
///
/// A caller must never have to guess which of the three was wrong, so each refusal states the same
/// three facts — and where one cannot be established, it says so and why instead of dropping it.
#[test]
fn every_refusal_names_the_commit_the_branch_and_the_candidate() {
    let fixture = branches();
    let repo = fixture.dir.path();
    let orphan = commit_with_missing_parent(repo);
    let cases = [
        (
            "unknown candidate",
            "no-such-candidate".to_owned(),
            fixture.head.clone(),
        ),
        (
            "foreign commit",
            fixture.candidate.clone(),
            fixture.foreign.clone(),
        ),
        (
            "unknown revision",
            fixture.candidate.clone(),
            "deadbeef".to_owned(),
        ),
        ("unreadable history", fixture.candidate.clone(), orphan),
    ];
    for (label, candidate, commit) in cases {
        let (code, message) = refusal_leaves_the_store_alone(repo, &candidate, &commit);
        assert_ne!(code, 0, "{label}: {message}");
        assert!(
            message.contains(&commit),
            "{label} omits the commit: {message}"
        );
        assert!(
            message.contains(&candidate),
            "{label} omits the candidate: {message}"
        );
        if candidate == "no-such-candidate" {
            assert!(
                message.contains("branch") && message.contains("unknown"),
                "{label} must say the branch is unknown, and why: {message}"
            );
        } else {
            assert!(
                message.contains("refs/heads/main"),
                "{label} omits the branch: {message}"
            );
        }
    }
}

/// Rule: a refusal against a live WAL store leaves its frames and sidecars exactly as found.
///
/// The store this reads is not the clean one: `-wal` holds committed frames that were never
/// checkpointed, so the candidate's branch is only readable through the WAL, and its `-shm` is
/// present. Reading it must neither checkpoint, nor truncate, nor delete, nor append: the main file
/// and the log are compared byte for byte, and the sidecars must still be there afterwards.
#[test]
fn a_refusal_preserves_live_wal_frames_and_sidecars() {
    let fixture = branches();
    let repo = fixture.dir.path();
    git(repo, &["branch", "wal-scope", &fixture.head]);
    let db = store_path(repo);
    let live = rusqlite::Connection::open(&db).expect("open the store");
    live.execute_batch("PRAGMA wal_autocheckpoint=0;")
        .expect("keep committed frames in the WAL");
    assert_eq!(
        live.execute(
            "UPDATE candidates SET branch_ref='refs/heads/wal-scope' WHERE id=?1",
            rusqlite::params![&fixture.candidate]
        )
        .expect("write candidate branch to WAL"),
        1
    );
    let wal = db.with_extension("sqlite3-wal");
    let shm = db.with_extension("sqlite3-shm");
    let main_before = fs::read(&db).unwrap();
    let wal_before = fs::read(&wal).unwrap();
    assert!(wal_before.len() > 32 && shm.is_file());
    let files = store_files(repo);
    let (code, message) =
        refusal_leaves_the_store_alone(repo, &fixture.candidate, &fixture.foreign);
    assert_eq!(code, 2, "{message}");
    assert!(message.contains("refs/heads/wal-scope"), "{message}");
    assert_eq!(store_files(repo), files);
    assert_eq!(fs::read(&db).unwrap(), main_before);
    assert_eq!(fs::read(&wal).unwrap(), wal_before);
    assert!(shm.is_file());
    drop(live);
}
