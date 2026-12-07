//! End-to-end behaviour of `reviewgraph candidate promote`: a candidate's tracked base
//! advancing to a resolved reference, and what happens to its evidence.
//!
//! Every fixture is a real Git repository and the real binary. The classification of an
//! advance is asked of Git's own ancestry, so a fixture's merge and fast-forward shapes
//! are what decide the report: nothing here stubs the store or the engine.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use reviewgraph_core::reconcile::symbol_id;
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

fn merge(repo: &Path, branch: &str) -> String {
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "merge",
            "--no-ff",
            "-m",
            &format!("merge {branch}"),
            branch,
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

/// A hash of the closed store file, with the check that makes it honest.
///
/// The CLI is one process per invocation, so when it exits SQLite has checkpointed
/// its WAL into the file and removed the `-wal`/`-shm` sidecars. A reader that saw a
/// live store would hash frames the file does not hold yet.
fn store_hash(database: &Path) -> u64 {
    for sidecar in ["wal", "shm"] {
        let path = PathBuf::from(format!("{}-{sidecar}", database.display()));
        assert!(
            !path.exists(),
            "every writer has exited, so `{}` must not exist",
            path.display()
        );
    }
    let mut hasher = DefaultHasher::new();
    fs::read(database)
        .expect("read the closed store")
        .hash(&mut hasher);
    hasher.finish()
}

/// The reviewed base: `target` is the symbol the candidate changes.
const LIB_BASE: &str =
    "export function target() { return 1; }\nexport function other() { return 2; }\n";
/// The reviewed head: only `target`'s own definition text changes.
const LIB_HEAD: &str =
    "export function target() { return 3; }\nexport function other() { return 2; }\n";
/// The candidate's fix: `target`'s text moves again, which is what a resolve needs.
const LIB_FIXED: &str =
    "export function target() { return 7; }\nexport function other() { return 2; }\n";

/// A repository with a `feature` branch one commit ahead of `main`, and a candidate
/// opened on it with its base pinned at `main`'s first commit.
struct Fixture {
    dir: tempfile::TempDir,
    /// Where tool documents are written. It is outside the worktree so a `commit`
    /// in a fixture never records them and a branch checkout never collides with them.
    documents: tempfile::TempDir,
    candidate: String,
    base: String,
    head: String,
}

impl Fixture {
    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn store(&self) -> PathBuf {
        self.path().join(".git/reviewgraph/reviewgraph.sqlite3")
    }
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/lib.ts", LIB_BASE);
    write(repo, "config/app.json", "{\"mode\":\"base\"}\n");
    let base = commit(repo, "base");
    git(repo, &["checkout", "-q", "-b", "feature"]);
    write(repo, "src/lib.ts", LIB_HEAD);
    let head = commit(repo, "change target");

    let opened = run(
        repo,
        &[
            "candidate",
            "open",
            "--base",
            "refs/heads/main",
            "--branch",
            "feature",
            "--json",
        ],
    );
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    Fixture {
        dir,
        documents: tempfile::tempdir().expect("create the document directory"),
        candidate,
        base,
        head,
    }
}

/// Record one judgement through the command, and assert the store accepted it as
/// current.
fn judge(fixture: &Fixture, check: &str, commit: &str, outcome: &str, evidence: &[&str]) {
    let mut arguments = vec![
        "coverage",
        "record",
        "--candidate",
        fixture.candidate.as_str(),
        "--check",
        check,
        "--outcome",
        outcome,
        "--commit",
        commit,
    ];
    for id in evidence {
        arguments.push("--evidence");
        arguments.push(id);
    }
    arguments.push("--json");
    let recorded = run(fixture.path(), &arguments);
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    assert_eq!(
        envelope(&recorded)["data"]["state"],
        "current",
        "the fixture's judgement has to start current: {}",
        stdout(&recorded)
    );
}

fn promote(fixture: &Fixture, to: &str) -> Output {
    run(
        fixture.path(),
        &[
            "candidate",
            "promote",
            "--candidate",
            &fixture.candidate,
            "--to",
            to,
            "--json",
        ],
    )
}

/// The stored base revision of the fixture's candidate, through the command.
fn stored_base(fixture: &Fixture) -> (String, String) {
    let listed = run(
        fixture.path(),
        &[
            "candidate",
            "status",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    let candidate = &envelope(&listed)["data"]["candidates"][0];
    (
        candidate["base_revision"]
            .as_str()
            .expect("base revision")
            .to_owned(),
        candidate["base_commit"]
            .as_str()
            .expect("base commit")
            .to_owned(),
    )
}

/// Advance `main` by one commit that only adds a file, and merge it into `feature`.
///
/// The added file is not source code, data, configuration or a fixture, so it moves no
/// judged dependency: a check whose input did not move keeps its coverage. The advanced
/// base commit and the merge the branch made to include it are both returned.
fn advance_and_merge(fixture: &Fixture) -> (String, String) {
    let repo = fixture.path();
    git(repo, &["checkout", "-q", "main"]);
    write(repo, "NOTES.md", "notes for the next base\n");
    let advanced = commit(repo, "base advances");
    git(repo, &["checkout", "-q", "feature"]);
    (advanced, merge(repo, "main"))
}

#[test]
fn a_fast_forward_promotion_keeps_coverage_whose_evidence_still_applies() {
    let fixture = fixture();
    judge(
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
    );

    let repo = fixture.path();
    git(repo, &["checkout", "-q", "main"]);
    write(repo, "NOTES.md", "notes for the next base\n");
    let advanced = commit(repo, "base advances");
    git(repo, &["checkout", "-q", "feature"]);
    let head = merge(repo, "main");

    let promoted = promote(&fixture, "main");
    assert_eq!(promoted.status.code(), Some(0), "{}", stderr(&promoted));
    let body = envelope(&promoted);
    assert_eq!(body["ok"], true);
    assert_eq!(body["data"]["advance"], "fast_forward");
    assert_eq!(body["data"]["outcome"], "applied");
    assert_eq!(body["data"]["from_base"], json!(fixture.base));
    assert_eq!(body["data"]["to_base"], json!(advanced));
    assert_eq!(body["data"]["head"], json!(head));
    assert_eq!(body["data"]["to_revision"], "main");

    let kept = body["data"]["kept"].as_array().expect("kept checks");
    assert_eq!(kept.len(), 1, "{}", stdout(&promoted));
    assert_eq!(kept[0]["check"], "correctness/behavior_contract");
    assert_eq!(kept[0]["outcome"], "passed");
    assert_eq!(kept[0]["state"], "current");
    assert_eq!(
        body["data"]["stale"]
            .as_array()
            .expect("stale checks")
            .len(),
        0
    );
    assert_eq!(body["data"]["cost"]["needs_rejudgment"], 0);

    let (revision, base) = stored_base(&fixture);
    assert_eq!(
        revision, "main",
        "the base revision is the reference supplied"
    );
    assert_eq!(
        base, advanced,
        "the base row advanced to the resolved commit"
    );
}

#[test]
fn a_merge_base_advance_classifies_as_merge_and_keeps_reusable_coverage() {
    let fixture = fixture();
    judge(
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
    );

    let repo = fixture.path();
    // `main` moves to a merge whose one parent is the candidate's base.
    git(repo, &["checkout", "-q", "-b", "topic", "main"]);
    write(repo, "docs/topic.md", "a topic note\n");
    commit(repo, "topic work");
    git(repo, &["checkout", "-q", "main"]);
    let merged_base = merge(repo, "topic");

    git(repo, &["checkout", "-q", "feature"]);
    let head = merge(repo, "main");

    let promoted = promote(&fixture, "main");
    assert_eq!(promoted.status.code(), Some(0), "{}", stderr(&promoted));
    let body = envelope(&promoted);
    assert_eq!(body["data"]["advance"], "merge");
    assert_eq!(body["data"]["outcome"], "applied");
    assert_eq!(body["data"]["to_base"], json!(merged_base));
    assert_eq!(body["data"]["head"], json!(head));
    assert_eq!(
        body["data"]["kept"].as_array().expect("kept").len(),
        1,
        "{}",
        stdout(&promoted)
    );
    assert_eq!(body["data"]["cost"]["needs_rejudgment"], 0);
    assert_eq!(stored_base(&fixture).1, merged_base);
}

#[test]
fn a_divergent_advance_is_refused_and_changes_nothing() {
    let fixture = fixture();
    judge(
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
    );
    let before = store_hash(&fixture.store());
    let (revision_before, base_before) = stored_base(&fixture);

    // A root commit on an unrelated history: no ancestry relationship with the base,
    // and no parents, so it is neither a fast-forward nor a merge.
    let repo = fixture.path();
    git(repo, &["checkout", "-q", "--orphan", "divergent"]);
    git(repo, &["rm", "-q", "-rf", "."]);
    write(repo, "src/lib.ts", LIB_BASE);
    let divergent = commit(repo, "an unrelated root");
    assert_eq!(
        git(repo, &["rev-list", "--parents", "-n", "1", &divergent])
            .split_whitespace()
            .count(),
        1,
        "the divergent commit has no parent"
    );

    let refused = promote(&fixture, "divergent");
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    let body = envelope(&refused);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let message = body["error"]["message"].as_str().expect("the message");
    assert!(message.contains(&fixture.base), "{message}");
    assert!(message.contains(&divergent), "{message}");
    assert!(
        message.contains("patch"),
        "the refusal says a patch identifier is not evidence: {message}"
    );

    assert_eq!(
        store_hash(&fixture.store()),
        before,
        "a refused promotion writes nothing"
    );
    let (revision_after, base_after) = stored_base(&fixture);
    assert_eq!(revision_after, revision_before);
    assert_eq!(base_after, base_before);
}

#[test]
fn a_check_whose_input_moved_becomes_stale_and_is_named() {
    let fixture = fixture();
    // This check's record declares configuration files, so a configuration file the
    // advance changes is an input of its judgement.
    judge(
        &fixture,
        "security/secret_exposure",
        &fixture.head,
        "passed",
        &["assets-and-config"],
    );

    let repo = fixture.path();
    git(repo, &["checkout", "-q", "main"]);
    write(repo, "config/app.json", "{\"mode\":\"next\"}\n");
    let advanced = commit(repo, "base changes the configuration");
    git(repo, &["checkout", "-q", "feature"]);
    merge(repo, "main");

    let promoted = promote(&fixture, "main");
    assert_eq!(
        promoted.status.code(),
        Some(4),
        "a promotion that leaves a check to judge again is incomplete: {}",
        stderr(&promoted)
    );
    let body = envelope(&promoted);
    assert_eq!(body["ok"], true, "the report is a report, not a failure");
    assert_eq!(body["data"]["to_base"], json!(advanced));
    assert_eq!(
        body["data"]["kept"].as_array().expect("kept").len(),
        0,
        "{}",
        stdout(&promoted)
    );
    let stale = body["data"]["stale"].as_array().expect("stale checks");
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0]["check"], "security/secret_exposure");
    assert_eq!(stale[0]["outcome"], "passed");
    assert_eq!(stale[0]["state"], "stale");
    let reason = stale[0]["stale_reason"].as_str().expect("the reason");
    assert!(reason.contains("config/app.json"), "{reason}");
    assert_eq!(body["data"]["cost"]["needs_rejudgment"], 1);
    assert_eq!(
        body["data"]["cost"]["stale_checks"],
        json!(["security/secret_exposure"])
    );

    // The human report names the check and what moved, without the envelope.
    let human = run(
        fixture.path(),
        &[
            "candidate",
            "promote",
            "--candidate",
            &fixture.candidate,
            "--to",
            "main",
        ],
    );
    assert_eq!(human.status.code(), Some(4), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(text.contains("security/secret_exposure"), "{text}");
    assert!(text.contains("config/app.json"), "{text}");
    assert!(text.contains("stale"), "{text}");
}

#[test]
fn a_promotion_preserves_open_findings_and_carries_unverified_fixes_as_unverified() {
    let fixture = fixture();
    let repo = fixture.path();

    // Two hypotheses, both handed to one queued verify job.
    let documents = fixture.documents.path();
    let (review_job, review_token) = reviewer(repo, &fixture.candidate, &fixture.head);
    assert_eq!(
        read_history(documents, repo, &review_job, &review_token).len(),
        0
    );
    let reconciled = reconcile_all(
        documents,
        repo,
        &review_job,
        &review_token,
        &[
            create("open-hypothesis", &fixture.head, "src/lib.ts", "target"),
            create("unverified-fix", &fixture.head, "src/lib.ts", "target"),
        ],
    );
    assert_eq!(reconciled.status.code(), Some(0), "{}", stderr(&reconciled));
    let created = finding_ids(&reconciled);
    assert_eq!(created.len(), 2);

    // The verifier confirms the first hypothesis and leaves the second undecided.
    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(claimed.status.code(), Some(0), "{}", stderr(&claimed));
    let claimed = envelope(&claimed);
    assert_eq!(claimed["data"]["job"]["kind"], "verify");
    let verify_job = claimed["data"]["job"]["id"]
        .as_str()
        .expect("verify job id")
        .to_owned();
    let verify_token = claimed["data"]["lease_token"]
        .as_str()
        .expect("verify lease token")
        .to_owned();
    let decided = verify(
        documents,
        repo,
        &verify_job,
        &verify_token,
        &json!({
            "hypothesis_id": created[0],
            "decision": "confirmed",
            "evidence_ids": [format!("{}:src/lib.ts", fixture.head)],
            "preconditions": [],
            "counterevidence": [],
            "rationale": "the read is unbounded",
        }),
    );
    assert_eq!(decided.status.code(), Some(0), "{}", stderr(&decided));

    // The fix moves `target`'s own text, which a resolve requires; a third hypothesis
    // is created at that commit so its evidence stays applicable through the advance.
    write(repo, "src/lib.ts", LIB_FIXED);
    let fixed = commit(repo, "a fix");
    let (fix_job, fix_token) = reviewer(repo, &fixture.candidate, &fixed);
    let shown = read_history(documents, repo, &fix_job, &fix_token);
    assert_eq!(shown.len(), 2, "the reviewer sees both open findings");
    let resolved = reconcile_all(
        documents,
        repo,
        &fix_job,
        &fix_token,
        &[
            resolve(
                "open-hypothesis",
                &fingerprint_of(&shown, "open-hypothesis"),
                &fixed,
            ),
            resolve(
                "unverified-fix",
                &fingerprint_of(&shown, "unverified-fix"),
                &fixed,
            ),
            create("still-open", &fixed, "src/lib.ts", "target"),
        ],
    );
    assert_eq!(resolved.status.code(), Some(0), "{}", stderr(&resolved));
    let created_after = finding_ids(&resolved);
    let open = created_after[2].clone();

    let (_, head) = advance_and_merge(&fixture);
    assert_ne!(head, fixed);

    let promoted = promote(&fixture, "main");
    assert_eq!(promoted.status.code(), Some(0), "{}", stderr(&promoted));
    let body = envelope(&promoted);
    let findings = &body["data"]["findings"];

    let preserved = findings["preserved"].as_array().expect("preserved");
    assert_eq!(preserved.len(), 1, "{}", stdout(&promoted));
    assert_eq!(preserved[0]["finding_id"], json!(open));
    assert_eq!(preserved[0]["state"], "open");
    assert_eq!(preserved[0]["verification_status"], "pending");
    assert_eq!(
        preserved[0]["evidence_current"], true,
        "the advance moved no code of the open finding"
    );

    let confirmed = findings["confirmed_resolutions"]
        .as_array()
        .expect("confirmed resolutions");
    assert_eq!(confirmed.len(), 1);
    assert_eq!(confirmed[0]["finding_id"], json!(created[0]));
    assert_eq!(confirmed[0]["state"], "resolved");
    assert_eq!(confirmed[0]["verification_status"], "static_verified");

    let unverified = findings["unverified_fixes"]
        .as_array()
        .expect("unverified fixes");
    assert_eq!(unverified.len(), 1);
    assert_eq!(unverified[0]["finding_id"], json!(created[1]));
    assert_eq!(unverified[0]["state"], "resolved");
    assert_eq!(unverified[0]["verification_status"], "pending");

    // The stored rows are exactly what the report says.
    assert_eq!(stored_state(&fixture, &created[0]), "resolved");
    assert_eq!(
        stored_verification(&fixture, &created[0]),
        "static_verified",
        "a confirmed resolution stays confirmed"
    );
    assert_eq!(stored_state(&fixture, &created[1]), "resolved");
    assert_eq!(
        stored_verification(&fixture, &created[1]),
        "pending",
        "an unverified fix is carried as unverified, never confirmed"
    );
    assert_eq!(stored_state(&fixture, &open), "open");
}

#[test]
fn a_branch_that_has_not_incorporated_the_new_base_keeps_its_base_pinned() {
    let fixture = fixture();
    judge(
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
    );

    let repo = fixture.path();
    git(repo, &["checkout", "-q", "main"]);
    write(repo, "NOTES.md", "notes for the next base\n");
    let advanced = commit(repo, "base advances");
    // `feature` does not merge it, so its own branch does not contain the new base.

    let promoted = promote(&fixture, "main");
    assert_eq!(
        promoted.status.code(),
        Some(4),
        "the request is valid and the work is owed: {}",
        stderr(&promoted)
    );
    let body = envelope(&promoted);
    assert_eq!(body["ok"], true);
    assert_eq!(body["data"]["advance"], "fast_forward");
    assert_eq!(body["data"]["outcome"], "pinned");
    assert_eq!(body["data"]["to_base"], json!(advanced));
    let reason = body["data"]["reason"].as_str().expect("the reason");
    assert!(reason.contains(&advanced), "{reason}");
    assert!(reason.contains("pinned"), "{reason}");
    assert_eq!(
        body["data"]["kept"].as_array().expect("kept").len(),
        0,
        "nothing is promoted while the base stays pinned"
    );

    let (revision, base) = stored_base(&fixture);
    assert_eq!(revision, "refs/heads/main");
    assert_eq!(base, fixture.base, "the pinned base is unchanged");
    assert_eq!(fixture.head, stored_head(&fixture));

    let human = run(
        repo,
        &[
            "candidate",
            "promote",
            "--candidate",
            &fixture.candidate,
            "--to",
            "main",
        ],
    );
    assert_eq!(human.status.code(), Some(4), "{}", stderr(&human));
    assert!(stdout(&human).contains("pinned"), "{}", stdout(&human));
}

#[test]
fn a_merge_that_moved_a_judged_input_invalidates_instead_of_promoting_the_check() {
    let fixture = fixture();
    // This check's record declares configuration files as its input.
    judge(
        &fixture,
        "security/secret_exposure",
        &fixture.head,
        "passed",
        &["assets-and-config"],
    );

    let repo = fixture.path();
    // The new base is a merge whose one parent is the candidate's base, and the work it
    // integrates rewrites a configuration file the judgement rests on.
    git(repo, &["checkout", "-q", "-b", "topic", "main"]);
    write(repo, "config/app.json", "{\"mode\":\"topic\"}\n");
    commit(repo, "the topic rewrites the configuration");
    git(repo, &["checkout", "-q", "main"]);
    let merged_base = merge(repo, "topic");
    git(repo, &["checkout", "-q", "feature"]);
    merge(repo, "main");

    let promoted = promote(&fixture, "main");
    assert_eq!(promoted.status.code(), Some(4), "{}", stderr(&promoted));
    let body = envelope(&promoted);
    assert_eq!(body["data"]["advance"], "merge");
    assert_eq!(body["data"]["to_base"], json!(merged_base));
    assert_eq!(
        body["data"]["kept"].as_array().expect("kept").len(),
        0,
        "no coverage is promoted when the tree moved under it"
    );
    let stale = body["data"]["stale"].as_array().expect("stale");
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0]["check"], "security/secret_exposure");
    assert_eq!(stale[0]["state"], "stale");
    let reason = stale[0]["stale_reason"].as_str().expect("the reason");
    assert!(reason.contains("config/app.json"), "{reason}");
    assert_eq!(body["data"]["cost"]["needs_rejudgment"], 1);
}

#[test]
fn promoting_to_the_same_base_twice_writes_nothing_the_second_time() {
    let fixture = fixture();
    judge(
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["intended-vs-observed"],
    );
    let (advanced, head) = advance_and_merge(&fixture);
    assert_ne!(head, fixture.head);

    let first = promote(&fixture, "main");
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    assert_eq!(envelope(&first)["data"]["outcome"], "applied");
    let after_first = store_hash(&fixture.store());

    let second = promote(&fixture, "main");
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    let body = envelope(&second);
    assert_eq!(body["data"]["outcome"], "unchanged");
    assert_eq!(body["data"]["to_base"], json!(advanced));
    assert_eq!(
        store_hash(&fixture.store()),
        after_first,
        "a repeat promotion writes nothing"
    );
    assert_eq!(stored_base(&fixture).1, advanced);
}

/// The candidate's stored head, through the command.
fn stored_head(fixture: &Fixture) -> String {
    let listed = run(
        fixture.path(),
        &[
            "candidate",
            "status",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    envelope(&listed)["data"]["candidates"][0]["head_commit"]
        .as_str()
        .expect("head commit")
        .to_owned()
}

/// One stored finding's lifecycle state and verification state, through the store.
fn stored_state(fixture: &Fixture, finding: &str) -> String {
    sqlite(
        &fixture.store(),
        &format!("SELECT state FROM findings WHERE id = '{finding}'"),
    )
}

fn stored_verification(fixture: &Fixture, finding: &str) -> String {
    sqlite(
        &fixture.store(),
        &format!("SELECT verification_status FROM findings WHERE id = '{finding}'"),
    )
}

/// Read the closed store, which is only honest between two CLI invocations.
fn sqlite(database: &Path, sql: &str) -> String {
    let output = Command::new("sqlite3")
        .arg("-readonly")
        .arg(format!("file:{}?immutable=1", database.display()))
        .arg(sql)
        .output()
        .expect("sqlite3 is available to read the closed store");
    assert!(
        output.status.success(),
        "sqlite3 `{sql}` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("sqlite3 stdout is UTF-8")
        .trim()
        .to_owned()
}

fn claim_lease(repo: &Path) -> String {
    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(claimed.status.code(), Some(0), "{}", stderr(&claimed));
    envelope(&claimed)["data"]["lease_token"]
        .as_str()
        .expect("lease token")
        .to_owned()
}

/// Submit and claim one reviewer job, returning its id and lease token.
fn reviewer(repo: &Path, candidate: &str, commit: &str) -> (String, String) {
    let submitted = run(
        repo,
        &[
            "job",
            "submit",
            "--candidate",
            candidate,
            "--commit",
            commit,
            "--kind",
            "review.correctness",
            "--json",
        ],
    );
    assert_eq!(submitted.status.code(), Some(0), "{}", stderr(&submitted));
    let job = envelope(&submitted)["data"]["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let token = claim_lease(repo);
    (job, token)
}

/// Record one judged analysis and read the related history, as a reviewer must before
/// it may propose anything.
fn read_history(documents: &Path, repo: &Path, job: &str, token: &str) -> Vec<Value> {
    let analysis = documents.join("analysis.json");
    fs::write(
        &analysis,
        json!({
            "checks": [{ "id": "correctness/behavior_contract", "status": "passed" }],
            "findings": [],
        })
        .to_string(),
    )
    .expect("write the analysis payload");
    let recorded = run(
        repo,
        &[
            "job",
            "analysis",
            "--job",
            job,
            "--lease-token",
            token,
            "--file",
            analysis.to_str().expect("path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    let related = run(
        repo,
        &[
            "job",
            "related",
            "--job",
            job,
            "--lease-token",
            token,
            "--json",
        ],
    );
    assert_eq!(related.status.code(), Some(0), "{}", stderr(&related));
    envelope(&related)["data"]["findings"]
        .as_array()
        .expect("findings")
        .clone()
}

/// Reconcile one `rg_submit` document naming every operation, in order.
fn reconcile_all(
    documents: &Path,
    repo: &Path,
    job: &str,
    token: &str,
    operations: &[Value],
) -> Output {
    let path = documents.join("submission.json");
    fs::write(
        &path,
        json!({ "verdict": "passed", "operations": operations }).to_string(),
    )
    .expect("write the submission");
    run(
        repo,
        &[
            "job",
            "reconcile",
            "--job",
            job,
            "--lease-token",
            token,
            "--file",
            path.to_str().expect("path is UTF-8"),
            "--json",
        ],
    )
}

/// The finding ids the operations of one reconciliation were applied to, in order.
fn finding_ids(reconciled: &Output) -> Vec<String> {
    envelope(reconciled)["data"]["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .map(|operation| {
            assert_eq!(
                operation["outcome"], "applied",
                "every operation is applied: {operation}"
            );
            operation["finding_id"]
                .as_str()
                .expect("the finding id")
                .to_owned()
        })
        .collect()
}

/// One `create` operation whose scope is `symbol` in `path`.
fn create(key: &str, head: &str, path: &str, symbol: &str) -> Value {
    json!({
        "operation": "create",
        "deduplication_key": key,
        "check_id": "correctness/behavior_contract",
        "category": "correctness",
        "severity": "high",
        "confidence": "high",
        "symbol_id": symbol_id(path, symbol),
        "path": path,
        "line_start": 1,
        "line_end": 1,
        "title": "The read is unbounded",
        "evidence_ids": ["intended-vs-observed", format!("{head}:{path}")],
        "causal_explanation": "The loop reads until the stream ends",
        "suggestion": "Bound the read",
    })
}

/// One `resolve` operation citing the fix commit.
fn resolve(finding: &str, fingerprint: &str, fixed: &str) -> Value {
    json!({
        "operation": "resolve",
        "finding": finding,
        "fingerprint": fingerprint,
        "evidence_ids": ["intended-vs-observed", format!("{fixed}:src/lib.ts")],
        "reason": "the read is bounded now",
    })
}

/// The fingerprint the related read showed for the finding a key names.
fn fingerprint_of(related: &[Value], key: &str) -> String {
    related
        .iter()
        .find(|finding| finding["deduplication_key"] == key)
        .unwrap_or_else(|| panic!("no related finding keyed `{key}`"))["fingerprint"]
        .as_str()
        .expect("the related report carries the fingerprint")
        .to_owned()
}

/// Submit one verifier decision document.
fn verify(documents: &Path, repo: &Path, job: &str, token: &str, document: &Value) -> Output {
    let path = documents.join("verification.json");
    fs::write(&path, document.to_string()).expect("write the verification document");
    run(
        repo,
        &[
            "job",
            "verify",
            "--job",
            job,
            "--lease-token",
            token,
            "--file",
            path.to_str().expect("path is UTF-8"),
            "--json",
        ],
    )
}
