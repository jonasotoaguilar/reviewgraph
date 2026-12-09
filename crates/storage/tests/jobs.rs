//! Durable review jobs: submission, leases, attempts and result generations.
//!
//! Every fixture is a real Git repository in a temporary directory, and every
//! queue assertion reads the rows the store actually wrote.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use reviewgraph_storage::{
    Candidate, Claim, Database, OpenCandidate, ResultOutcome, database_path,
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

fn changed_rows(path: &Path, statement: &str) -> Vec<(String, String, String)> {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    let mut prepared = connection.prepare(statement).expect("prepare the query");
    prepared
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the rows")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the rows")
}

/// Claim the next due job and return the token that proves this claimant holds it.
fn claim_token(database: &mut Database) -> String {
    match database
        .claim_job(Duration::from_secs(300))
        .expect("claim a due job")
    {
        Claim::Claimed { token, .. } => token,
        other => panic!("expected a claim, got {other:?}"),
    }
}

fn count(path: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(path).expect("open the store directly");
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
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

#[test]
fn duplicate_submission_stores_one_job_and_reports_the_existing_one() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");

    let first = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review")
        .expect("submit a job");
    assert!(!first.duplicate, "the first submission writes the job");
    assert_eq!(first.job.id.len(), 36);
    assert_eq!(first.job.candidate_id, fixture.candidate.id);
    assert_eq!(first.job.commit, fixture.commit);
    assert_eq!(first.job.generation, 1);
    assert_eq!(first.job.kind, "review");
    assert_eq!(first.job.state, "queued");
    assert_eq!(first.job.attempts, 0);
    assert_eq!(first.job.max_attempts, 3);
    assert_eq!(first.job.lease_expires_at, None);
    assert_eq!(first.job.failure_reason, None);
    assert!(!first.job.created_at.is_empty());

    let repeat = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review")
        .expect("submit the same job again");
    assert!(
        repeat.duplicate,
        "an identical submission is already stored"
    );
    assert_eq!(
        repeat.job, first.job,
        "a repeat reports the stored job instead of writing a second one"
    );

    let other = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "native")
        .expect("submit a different kind");
    assert!(!other.duplicate);
    assert_ne!(other.job.id, first.job.id);

    assert_eq!(
        database.jobs().expect("list jobs"),
        vec![first.job.clone(), other.job.clone()]
    );
    assert_eq!(count(database.path(), "jobs"), 2);

    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    let (candidate_id, commit, generation, kind): (String, String, i64, String) = connection
        .query_row(
            "SELECT candidate_id, commit_sha, generation, kind FROM jobs WHERE id = ?1",
            [&first.job.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("read the stored job");
    assert_eq!(candidate_id, fixture.candidate.id);
    assert_eq!(commit, fixture.commit);
    assert_eq!(generation, 1);
    assert_eq!(kind, "review");
}

#[test]
fn a_durable_result_is_readable_without_claiming_or_changing_the_job() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let job = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "verify")
        .expect("submit a job")
        .job;

    assert_eq!(
        database.job_result(&job.id).expect("read the result"),
        None,
        "a queued job has no durable result yet"
    );
    let token = claim_token(&mut database);
    let finished = database
        .finish_job(&job.id, &token)
        .expect("accept the result");
    assert_eq!(finished.outcome, ResultOutcome::Accepted);

    let before = database.jobs().expect("list jobs");
    let result = database
        .job_result(&job.id)
        .expect("read the result")
        .expect("the accepted result is stored");
    assert!(result.accepted);
    assert_eq!(result.generation, 1);
    assert!(!result.recorded_at.is_empty());
    assert_eq!(database.jobs().expect("list jobs again"), before);
}

#[test]
fn an_expired_lease_is_reclaimed_and_grows_the_attempt_count() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let submitted = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review")
        .expect("submit a job");

    let first = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job")
    {
        Claim::Claimed { job, .. } => job,
        other => panic!("expected a claimed job, got {other:?}"),
    };
    assert_eq!(first.id, submitted.job.id);
    assert_eq!(first.state, "claimed");
    assert_eq!(first.attempts, 1);
    assert!(
        first.lease_expires_at.is_some(),
        "a claim records when its lease ends"
    );

    assert_eq!(
        database
            .claim_job(Duration::from_secs(300))
            .expect("claim again while the lease runs"),
        Claim::Empty,
        "a live lease is not handed to a second claimant"
    );

    {
        let connection =
            rusqlite::Connection::open(database.path()).expect("open the store directly");
        connection
            .execute(
                "UPDATE jobs SET lease_expires_at = datetime('now', '-1 seconds') WHERE id = ?1",
                [&first.id],
            )
            .expect("expire the lease");
    }

    let second = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the expired job")
    {
        Claim::Claimed { job, .. } => job,
        other => panic!("expected the expired job to be reclaimable, got {other:?}"),
    };
    assert_eq!(second.id, first.id, "anyone claims the same expired job");
    assert_eq!(second.state, "claimed");
    assert_eq!(second.attempts, 2, "every claim grows the attempt count");
    assert!(second.lease_expires_at.is_some());

    assert_eq!(
        count(database.path(), "jobs"),
        1,
        "reclaiming writes no second job"
    );
}

#[test]
fn a_job_at_its_attempt_limit_is_not_handed_out_again() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let submitted = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review")
        .expect("submit a job");
    {
        let connection =
            rusqlite::Connection::open(database.path()).expect("open the store directly");
        connection
            .execute(
                "UPDATE jobs SET max_attempts = 1 WHERE id = ?1",
                [&submitted.job.id],
            )
            .expect("lower the attempt limit");
    }

    let claimed = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the only attempt")
    {
        Claim::Claimed { job, .. } => job,
        other => panic!("expected the first attempt to be handed out, got {other:?}"),
    };
    assert_eq!(claimed.attempts, 1);
    {
        let connection =
            rusqlite::Connection::open(database.path()).expect("open the store directly");
        connection
            .execute(
                "UPDATE jobs SET lease_expires_at = datetime('now', '-1 seconds') WHERE id = ?1",
                [&claimed.id],
            )
            .expect("expire the lease");
    }

    let exhausted = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the exhausted job")
    {
        Claim::Exhausted(job) => job,
        other => panic!("expected an exhausted report, got {other:?}"),
    };
    assert_eq!(exhausted.id, claimed.id);
    assert_eq!(exhausted.attempts, 1);
    assert_eq!(exhausted.max_attempts, 1);
    assert_eq!(
        database
            .claim_job(Duration::from_secs(300))
            .expect("claim the exhausted job twice"),
        Claim::Exhausted(exhausted),
        "an exhausted job is never handed out again"
    );
    assert_eq!(count(database.path(), "jobs"), 1);
}

#[test]
fn two_concurrent_claims_leave_exactly_one_holder() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    {
        let mut database = Database::open(repo).expect("open store");
        database
            .submit_job(&fixture.candidate.id, &fixture.commit, "review")
            .expect("submit a job");
    }

    let path = repo.to_path_buf();
    let barrier = Arc::new(Barrier::new(2));
    let handles = (0..2)
        .map(|_| {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let mut database = Database::open(&path).expect("open store in the claimant");
                barrier.wait();
                database.claim_job(Duration::from_secs(300)).expect("claim")
            })
        })
        .collect::<Vec<_>>();
    let claims = handles
        .into_iter()
        .map(|handle| handle.join().expect("claimant thread"))
        .collect::<Vec<_>>();

    assert_eq!(
        claims
            .iter()
            .filter(|claim| matches!(claim, Claim::Claimed { .. }))
            .count(),
        1,
        "exactly one claimant holds the job: {claims:?}"
    );
    assert_eq!(
        claims
            .iter()
            .filter(|claim| matches!(claim, Claim::Empty))
            .count(),
        1,
        "the other claimant reports empty: {claims:?}"
    );

    let connection = rusqlite::Connection::open(database_path(repo).expect("database path"))
        .expect("open the store directly");
    let (jobs, attempts, lease): (i64, i64, Option<String>) = connection
        .query_row(
            "SELECT count(*), max(attempts), max(lease_expires_at) FROM jobs",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read the queue");
    assert_eq!(jobs, 1);
    assert_eq!(attempts, 1);
    assert!(lease.is_some(), "the one holder has a live lease");
}

#[test]
fn a_result_for_a_superseded_generation_is_rejected_and_kept_as_history() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let old = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review")
        .expect("submit a job");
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

    let token = claim_token(&mut database);
    let stale = database
        .finish_job(&old.job.id, &token)
        .expect("finish the old job");
    assert!(matches!(
        stale.outcome,
        ResultOutcome::Rejected {
            job_generation: 1,
            candidate_generation: 2
        }
    ));
    assert_eq!(stale.job.state, "failed");
    assert_eq!(
        stale.job.failure_reason.as_deref(),
        Some("superseded_generation")
    );

    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    let history: Vec<(i64, bool, Option<String>)> = connection
        .prepare("SELECT generation, accepted, reason FROM job_results WHERE job_id = ?1")
        .expect("prepare the history query")
        .query_map([&old.job.id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("query the history")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the history");
    assert_eq!(
        history,
        vec![(1, false, Some("superseded_generation".to_owned()))],
        "the rejected result stays as history instead of being deleted"
    );
    drop(connection);

    let repeat = database
        .finish_job(&old.job.id, &token)
        .expect("finish the old job again");
    assert!(matches!(repeat.outcome, ResultOutcome::Rejected { .. }));
    assert_eq!(
        count(database.path(), "job_results"),
        1,
        "a repeated stale result writes no second history row"
    );

    let current = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review")
        .expect("submit a job for the current generation");
    assert!(!current.duplicate);
    assert_ne!(current.job.id, old.job.id);
    assert_eq!(current.job.generation, 2);
    let current_token = claim_token(&mut database);
    let accepted = database
        .finish_job(&current.job.id, &current_token)
        .expect("finish the current job");
    assert_eq!(accepted.outcome, ResultOutcome::Accepted);
    assert_eq!(accepted.job.state, "finished");

    let again = database
        .finish_job(&old.job.id, &token)
        .expect("finish the old job once more");
    assert!(matches!(again.outcome, ResultOutcome::Rejected { .. }));
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    let results: Vec<(String, i64, bool)> = connection
        .prepare("SELECT job_id, generation, accepted FROM job_results ORDER BY id")
        .expect("prepare the result query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query the results")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the results");
    assert_eq!(
        results,
        vec![
            (old.job.id.clone(), 1, false),
            (current.job.id.clone(), 2, true),
        ],
        "a stale result never overwrites the current accepted result"
    );
}

#[test]
fn a_repeated_accepted_result_is_reported_not_applied_twice() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let submitted = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review")
        .expect("submit a job");

    let token = claim_token(&mut database);
    let first = database
        .finish_job(&submitted.job.id, &token)
        .expect("accept the result");
    assert_eq!(first.outcome, ResultOutcome::Accepted);
    assert_eq!(first.job.state, "finished");
    assert_eq!(first.job.lease_expires_at, None);

    let repeat = database
        .finish_job(&submitted.job.id, &token)
        .expect("accept the same result again");
    assert_eq!(repeat.outcome, ResultOutcome::Duplicate);
    assert_eq!(repeat.job.state, "finished");
    assert_eq!(
        count(database.path(), "job_results"),
        1,
        "a repeat is reported instead of written twice"
    );
    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    let accepted: bool = connection
        .query_row(
            "SELECT accepted FROM job_results WHERE job_id = ?1",
            [&submitted.job.id],
            |row| row.get(0),
        )
        .expect("read the result");
    assert!(accepted);
}

#[test]
fn failing_a_job_releases_its_lease_and_repeating_reports_the_recorded_failure() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let submitted = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review")
        .expect("submit a job");
    let (claimed, token) = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job")
    {
        Claim::Claimed { job, token } => (job, token),
        other => panic!("expected a claimed job, got {other:?}"),
    };
    assert!(claimed.lease_expires_at.is_some());

    let failed = database
        .fail_job(&submitted.job.id, &token, Some("provider failed"))
        .expect("fail the job");
    assert!(!failed.duplicate);
    assert_eq!(failed.job.state, "failed");
    assert_eq!(
        failed.job.failure_reason.as_deref(),
        Some("provider failed")
    );
    assert_eq!(failed.job.lease_expires_at, None);

    let repeat = database
        .fail_job(&submitted.job.id, &token, Some("a later reason"))
        .expect("fail the job again");
    assert!(repeat.duplicate);
    assert_eq!(
        repeat.job.failure_reason.as_deref(),
        Some("provider failed"),
        "a repeat reports the recorded failure instead of rewriting it"
    );
    assert_eq!(count(database.path(), "jobs"), 1);
}

#[test]
fn queue_operations_never_start_a_review_or_write_a_graph_revision() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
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

    let review = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review")
        .expect("submit a review job");
    let native = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "native")
        .expect("submit a native job");
    let (claimed, token) = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim one job")
    {
        Claim::Claimed { job, token } => (job, token),
        other => panic!("expected a claimed job, got {other:?}"),
    };
    database
        .finish_job(&claimed.id, &token)
        .expect("finish the claimed job");
    let next = claim_token(&mut database);
    database
        .fail_job(&native.job.id, &next, Some("not applicable"))
        .expect("fail the native job");

    let after = (
        count(database.path(), "graph_revisions"),
        count(database.path(), "definitions"),
        count(database.path(), "resolved_calls"),
        count(database.path(), "unresolved_call_sites"),
    );
    assert_eq!(
        before, after,
        "the queue writes no revision and no graph rows"
    );
    assert_eq!(
        database
            .candidate(&fixture.candidate.id)
            .expect("read the candidate again"),
        Some(candidate_before),
        "a job changes nothing about the candidate that names it"
    );
    assert_eq!(
        changed_rows(
            database.path(),
            "SELECT id, state, kind FROM jobs ORDER BY created_at, rowid"
        )
        .len(),
        2,
        "the queue holds exactly the submitted jobs"
    );
}

/// Rule: the writer refuses a commit that is not in the candidate branch's history.
///
/// The command refuses before the store is opened, so this is the second layer: a library caller
/// that never passes through `job submit` still cannot store a promise to review another branch's
/// work, and the refusal names the commit, the branch and the candidate.
#[test]
fn the_writer_refuses_a_commit_of_another_branch() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    git(repo, &["checkout", "-q", "-b", "side"]);
    write(repo, "side.ts", "export const side = 1;\n");
    let foreign = commit(repo, "a commit on another branch");
    git(repo, &["checkout", "-q", "main"]);
    let path = database_path(repo).expect("resolve the store path");
    let before = count(&path, "jobs");

    let mut database = Database::open(repo).expect("open store");
    let error = database
        .submit_job(&fixture.candidate.id, &foreign, "review")
        .expect_err("a foreign commit is refused");
    let message = error.to_string();
    assert!(message.contains(&foreign), "{message}");
    assert!(message.contains("refs/heads/main"), "{message}");
    assert!(message.contains(&fixture.candidate.id), "{message}");
    assert_eq!(count(&path, "jobs"), before, "no job row was written");
}

/// Rule: a commit behind the head is the candidate's work too, and the writer accepts it.
///
/// The candidate's branch decides reachability, not equality with the head: a commit made after
/// the candidate was opened is in its history, and the PRD records such a commit as drift rather
/// than refusing it.
#[test]
fn the_writer_admits_a_commit_behind_the_branch_tip() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let base = fixture.commit.clone();
    write(repo, "lib.ts", "export function value() { return 2; }\n");
    let head = commit(repo, "the branch moves on");
    assert_ne!(base, head);

    let mut database = Database::open(repo).expect("open store");
    let behind = database
        .submit_job(&fixture.candidate.id, &base, "review.base")
        .expect("the base is in the branch history");
    let at_head = database
        .submit_job(&fixture.candidate.id, &head, "review.head")
        .expect("the head is in the branch history");
    assert!(!behind.duplicate);
    assert!(!at_head.duplicate);
    assert_eq!(behind.job.commit, base);
    assert_eq!(at_head.job.commit, head);
}

/// Rule: when neither the branch ref nor the recorded head resolves, nothing is admitted.
///
/// The refusal says what could not be established instead of reading as "not on the branch": the
/// store cannot tell a foreign commit from a candidate whose branch is gone, so it refuses both and
/// names the two references it tried.
#[test]
fn the_writer_refuses_when_the_branch_and_head_are_unresolvable() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let path = database_path(repo).expect("resolve the store path");
    {
        let connection = rusqlite::Connection::open(&path).expect("open the store directly");
        connection
            .execute(
                "UPDATE candidates SET branch_ref = 'refs/heads/gone', head_commit = ?1 WHERE id = ?2",
                rusqlite::params!["0000000000000000000000000000000000000000", fixture.candidate.id],
            )
            .expect("retarget the candidate at references that resolve to nothing");
    }
    let before = count(&path, "jobs");

    let mut database = Database::open(repo).expect("open store");
    let error = database
        .submit_job(&fixture.candidate.id, &fixture.commit, "review")
        .expect_err("an unestablished membership admits nothing");
    let message = error.to_string();
    assert!(message.contains("refs/heads/gone"), "{message}");
    assert!(message.contains(&fixture.commit), "{message}");
    assert!(message.contains(&fixture.candidate.id), "{message}");
    assert_eq!(count(&path, "jobs"), before, "no job row was written");
}

/// Leave a WAL store as a clean close does: everything checkpointed, no sidecar behind.
fn clean_wal_store(path: &Path) {
    let connection = rusqlite::Connection::open(path).expect("open the store");
    connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .expect("checkpoint the store");
    drop(connection);
}

/// The store's directory, by file name, read without opening the database.
fn store_files(path: &Path) -> Vec<String> {
    let directory = path.parent().expect("the store has a directory");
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

/// Rule: the read a refusal is decided by leaves no `-wal` or `-shm` sidecar behind.
///
/// `Database::open` rewrites the journal mode, so a refusal is decided through a read-only
/// connection — but SQLite still materialises a WAL store's sidecars when they are absent, and a
/// store found as one file must be left as one file. A refusal therefore reads the main file
/// without asking SQLite to open a write-ahead log it would then leave behind.
#[test]
fn a_refusal_leaves_the_wal_store_with_no_sidecar() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let path = database_path(repo).expect("resolve the store path");
    let only_the_store = vec![
        path.file_name()
            .expect("the store has a name")
            .to_string_lossy()
            .into_owned(),
    ];
    clean_wal_store(&path);
    assert_eq!(
        store_files(&path),
        only_the_store,
        "the fixture starts clean"
    );

    for (label, candidate, commit) in [
        (
            "unknown candidate",
            "no-such-candidate".to_owned(),
            fixture.commit.clone(),
        ),
        (
            "foreign commit",
            fixture.candidate.id.clone(),
            "0".repeat(40),
        ),
    ] {
        clean_wal_store(&path);
        let admission = reviewgraph_storage::job_admission(repo, &candidate, &commit)
            .expect("the admission read answers");
        assert!(
            matches!(admission, reviewgraph_storage::JobAdmission::Refused(_)),
            "{label}: the read decides this refusal"
        );
        assert_eq!(
            store_files(&path),
            only_the_store,
            "{label} left a sidecar behind"
        );
    }
}

/// Rule: a history Git cannot read is decided by the read-only admission, not left to the writer.
///
/// The history question is Git's and needs no database, so the answer belongs beside the other
/// refusals: `Refused`, decided before anything opens the store for writing — not `Unknown`, which
/// hands the same question to a path that has already changed the store by the time it answers.
#[test]
fn an_unreadable_history_is_a_refusal_and_not_an_unknown() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let tree = git(repo, &["rev-parse", "HEAD^{tree}"]).trim().to_owned();
    let body = format!(
        "tree {tree}\nparent {}\nauthor Fixture <fixture@example.invalid> 1 +0000\ncommitter Fixture <fixture@example.invalid> 1 +0000\n\nan orphan commit\n",
        "1".repeat(40)
    );
    let mut child = std::process::Command::new("git")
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
    assert!(output.status.success(), "the orphan commit is written");
    let orphan = String::from_utf8(output.stdout)
        .expect("stdout is UTF-8")
        .trim()
        .to_owned();

    let admission = reviewgraph_storage::job_admission(repo, &fixture.candidate.id, &orphan)
        .expect("the admission read answers");
    match admission {
        reviewgraph_storage::JobAdmission::Refused(error) => {
            let message = error.to_string();
            assert!(message.contains(&orphan), "{message}");
            assert!(message.contains("refs/heads/main"), "{message}");
            assert!(message.contains(&fixture.candidate.id), "{message}");
        }
        other => panic!("a history Git cannot read is a refusal, got {other:?}"),
    }
}
