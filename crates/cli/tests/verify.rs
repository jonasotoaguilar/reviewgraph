//! End-to-end behaviour of `reviewgraph job verify`: one independent verifier's
//! decision, judged against the claimed verify job that was handed the hypothesis.
//!
//! Every fixture is a real Git repository and the real binary. A candidate reviews
//! a committed change, a reviewer job records its analysis and reads its related
//! history, and a `create` reconciliation leaves a `pending` finding with a
//! verification target and a queued `verify` job. Nothing here stubs the store or
//! the engine: a citation is judged against the same pinned tree the running binary
//! reads, so a decision's outcome is the one a verifier session would get.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use reviewgraph_core::reconcile::symbol_id;
use reviewgraph_core::verify::RUNTIME_UNSUPPORTED_REASON;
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

/// One read-only query against the closed store, through the `sqlite3` binary.
///
/// `immutable=1` tells the reader the file is finished, which is what a closed
/// store is: the CLI is one process per invocation, so when it exits SQLite has
/// checkpointed its WAL into the file and removed the `-wal`/`-shm` sidecars. A
/// reader that saw a live store would be reading frames the file does not hold
/// yet, and a hash of the file would lie.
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

fn count(database: &Path, table: &str) -> i64 {
    sqlite(database, &format!("SELECT count(*) FROM {table}"))
        .parse()
        .expect("a row count")
}

/// Every row count this slice could grow, through the closed store.
fn counts(database: &Path) -> Vec<(&'static str, i64)> {
    [
        "findings",
        "verification_runs",
        "verification_targets",
        "finding_transitions",
    ]
    .into_iter()
    .map(|table| (table, count(database, table)))
    .collect()
}

/// The verification state one finding's row holds.
fn stored_verification(database: &Path, finding: &str) -> String {
    sqlite(
        database,
        &format!("SELECT verification_status FROM findings WHERE id = '{finding}'"),
    )
}

/// The lifecycle state one finding's row holds.
fn stored_state(database: &Path, finding: &str) -> String {
    sqlite(
        database,
        &format!("SELECT state FROM findings WHERE id = '{finding}'"),
    )
}

/// A hash of the closed store file, with the check that makes it honest.
fn store_hash(database: &Path) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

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

/// The database path the CLI reports for the fixture's repository.
fn database_path(fixture: &Fixture) -> PathBuf {
    let listed = run(fixture.path(), &["job", "list", "--json"]);
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    PathBuf::from(
        envelope(&listed)["data"]["database"]
            .as_str()
            .expect("database path"),
    )
}

/// The reviewed change's base: `target` changes at the head, `other` does not.
const REVIEW_BASE: &str =
    "export function target() { return 1; }\nexport function other() { return 2; }\n";
/// The reviewed head: only `target`'s own definition text changes.
const REVIEW_HEAD: &str =
    "export function target() { return 9; }\nexport function other() { return 2; }\n";
/// A file the reviewed change does not touch, present at both pinned commits: the
/// counterexample D2 lets a rejection cite.
const MIDDLEWARE: &str = "export function authorize() { return true; }\n";

/// The deduplication key of the finding the fixture creates.
const KEY: &str = "missing-ownership-check";

/// A repository a reviewer has proposed findings in, all handed to one claimed
/// verify job. `finding` is the finding the fixture's first key created.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: String,
    head: String,
    review_job: String,
    review_token: String,
    verify_job: String,
    verify_token: String,
    finding: String,
}

impl Fixture {
    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn fixture() -> Fixture {
    fixture_with(&[KEY]).0
}

/// A fixture whose one reconciliation created one finding per key, all handed to
/// the same verify job; the ids are returned in `keys` order.
fn fixture_with(keys: &[&str]) -> (Fixture, Vec<String>) {
    fixture_from(|head| keys.iter().map(|key| create(key, head)).collect())
}

/// The same fixture, with the operations the caller builds for the reviewed head.
fn fixture_from(build: impl Fn(&str) -> Vec<Value>) -> (Fixture, Vec<String>) {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", REVIEW_BASE);
    write(repo, "src/middleware.ts", MIDDLEWARE);
    let base = commit(repo, "base");

    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();

    write(repo, "src/api.ts", REVIEW_HEAD);
    let head = commit(repo, "head");

    let (review_job, review_token) = reviewer(repo, &candidate, &head, "review.security");
    assert_eq!(
        read_history(repo, &review_job, &review_token).len(),
        0,
        "the fixture's reviewer has no history to read"
    );

    let operations = build(&head);
    let proposed = operations.len();
    let reconciled = reconcile_all(repo, &review_job, &review_token, &operations);
    assert_eq!(reconciled.status.code(), Some(0), "{}", stderr(&reconciled));
    let ids: Vec<String> = envelope(&reconciled)["data"]["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .map(|operation| {
            operation["finding_id"]
                .as_str()
                .expect("the create's finding id")
                .to_owned()
        })
        .collect();
    assert_eq!(ids.len(), proposed, "every create was applied");
    let finding = ids[0].clone();

    // The creates handed the findings to one queued verify job, which is the next
    // due job: the reviewer job still holds its own lease.
    let claimed = run(repo, &["job", "claim", "--lease-seconds", "300", "--json"]);
    assert_eq!(claimed.status.code(), Some(0), "{}", stderr(&claimed));
    let claimed = envelope(&claimed);
    let verify_job = claimed["data"]["job"]["id"]
        .as_str()
        .expect("verify job id")
        .to_owned();
    let verify_token = claimed["data"]["lease_token"]
        .as_str()
        .expect("verify lease token")
        .to_owned();
    assert_eq!(claimed["data"]["job"]["kind"], "verify");
    assert_ne!(verify_job, review_job);

    (
        Fixture {
            dir,
            candidate,
            head,
            review_job,
            review_token,
            verify_job,
            verify_token,
            finding,
        },
        ids,
    )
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
fn reviewer(repo: &Path, candidate: &str, commit: &str, kind: &str) -> (String, String) {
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
            kind,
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

/// Record one judged analysis and read the related history, as a reviewer must
/// before it may propose anything.
fn read_history(repo: &Path, job: &str, token: &str) -> Vec<Value> {
    let analysis = repo.join("analysis.json");
    fs::write(
        &analysis,
        json!({
            "checks": [{ "id": "security/authorization", "status": "passed" }],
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

/// Reconcile one `rg_submit` document naming one operation, returning the outcome.
fn reconcile(repo: &Path, job: &str, token: &str, operation: &Value) -> Output {
    reconcile_all(repo, job, token, std::slice::from_ref(operation))
}

/// Reconcile one `rg_submit` document naming every operation, in order.
fn reconcile_all(repo: &Path, job: &str, token: &str, operations: &[Value]) -> Output {
    let path = repo.join("submission.json");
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

/// One `create` operation, citing the reviewed change's own file.
fn create(key: &str, head: &str) -> Value {
    json!({
        "operation": "create",
        "deduplication_key": key,
        "check_id": "security/authorization",
        "category": "authorization",
        "severity": "high",
        "confidence": "high",
        "symbol_id": symbol_id("src/api.ts", "target"),
        "path": "src/api.ts",
        "line_start": 1,
        "line_end": 2,
        "title": "Missing ownership check",
        "evidence_ids": ["identity-paths", citation(head, "src/api.ts")],
        "causal_explanation": "The sink runs first",
        "suggestion": "Validate ownership",
    })
}

/// One `create` whose finding states the FR-22 security payload.
///
/// Each dimension is a parameter: severity, confidence, reachability,
/// exploitability and the blast radius are separate values of the same claim, and
/// nothing here derives one of them from another.
fn security_create(
    key: &str,
    head: &str,
    severity: &str,
    confidence: &str,
    reachability: &str,
    exploitability: &str,
    blast_level: &str,
) -> Value {
    let mut operation = create(key, head);
    let object = operation.as_object_mut().expect("a create is an object");
    object.insert("severity".to_owned(), json!(severity));
    object.insert("confidence".to_owned(), json!(confidence));
    object.insert(
        "security".to_owned(),
        json!({
            "cwe_ids": ["CWE-862"],
            "reachability": reachability,
            "exploitability": exploitability,
            "blast_radius": {
                "level": blast_level,
                "scope": "the session service",
            },
            "source_control": { "evidence_ids": ["source"] },
            "sink_decision": { "evidence_ids": ["sink"] },
            "missing_mitigation": { "description": "no ownership check on the session read" },
            "preconditions": ["an authenticated session"],
        }),
    );
    operation
}

/// Create a second finding under its own reviewer, which opens the next verify
/// batch because the first one is already claimed.
fn foreign_finding(fixture: &Fixture) -> String {
    let repo = fixture.path();
    let (job, token) = reviewer(
        repo,
        &fixture.candidate,
        &fixture.head,
        "review.correctness",
    );
    read_history(repo, &job, &token);
    let reconciled = reconcile(
        repo,
        &job,
        &token,
        &create("foreign-hypothesis", &fixture.head),
    );
    assert_eq!(reconciled.status.code(), Some(0), "{}", stderr(&reconciled));
    let operations = envelope(&reconciled)["data"]["operations"]
        .as_array()
        .expect("operations")
        .clone();
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0]["outcome"], "applied");
    operations[0]["finding_id"]
        .as_str()
        .expect("the foreign finding id")
        .to_owned()
}

/// A `<judged-commit>:<path>` citation.
fn citation(commit: &str, path: &str) -> String {
    format!("{commit}:{path}")
}

/// One `rg_verify_submit` document naming a single hypothesis.
fn decision(
    hypothesis: &str,
    decision: &str,
    evidence: &[&str],
    counterevidence: &[&str],
    rationale: &str,
) -> Value {
    json!({
        "hypothesis_id": hypothesis,
        "decision": decision,
        "evidence_ids": evidence,
        "preconditions": [],
        "counterevidence": counterevidence,
        "rationale": rationale,
    })
}

/// One `rg_verify_submit` document naming a batch of hypotheses.
fn batch_decision(
    hypotheses: &[&str],
    decision: &str,
    evidence: &[&str],
    counterevidence: &[&str],
    rationale: &str,
) -> Value {
    json!({
        "hypothesis_ids": hypotheses,
        "decision": decision,
        "evidence_ids": evidence,
        "preconditions": [],
        "counterevidence": counterevidence,
        "rationale": rationale,
    })
}

/// Submit one decision document, and return the run.
fn verify(fixture: &Fixture, job: &str, token: &str, document: &Value, json_flag: bool) -> Output {
    let path = fixture.path().join("verification.json");
    fs::write(&path, document.to_string()).expect("write the verification document");
    let mut args = vec![
        "job",
        "verify",
        "--job",
        job,
        "--lease-token",
        token,
        "--file",
        path.to_str().expect("path is UTF-8"),
    ];
    if json_flag {
        args.push("--json");
    }
    run(fixture.path(), &args)
}

/// The dimensions a report entry carries for a finding whose proposal stated no
/// security payload: severity and confidence as the `create` fixture states them,
/// the three security dimensions unstated.
fn dimensions(severity: &str, confidence: &str) -> Value {
    json!({
        "severity": severity,
        "confidence": confidence,
        "reachability": null,
        "exploitability": null,
        "blast_radius": null,
    })
}

/// One `--runtime` request naming the given hypotheses.
fn runtime(
    fixture: &Fixture,
    job: &str,
    token: &str,
    hypotheses: &[&str],
    json_flag: bool,
) -> Output {
    let mut args = vec![
        "job",
        "verify",
        "--job",
        job,
        "--lease-token",
        token,
        "--runtime",
    ];
    for hypothesis in hypotheses {
        args.push("--hypothesis");
        args.push(hypothesis);
    }
    if json_flag {
        args.push("--json");
    }
    run(fixture.path(), &args)
}

/// One flat JSON object with another's fields added, so a test states only the
/// keys it is about.
fn merged(mut base: Value, extra: Value) -> Value {
    let object = base.as_object_mut().expect("a report entry is an object");
    for (key, value) in extra
        .as_object()
        .expect("the added fields are an object")
        .clone()
    {
        object.insert(key, value);
    }
    base
}

/// The one hypothesis a report lists, as the CLI names it.
fn hypothesis_report(output: &Output) -> Value {
    let body = envelope(output);
    let hypotheses = body["data"]["hypotheses"]
        .as_array()
        .expect("hypotheses")
        .clone();
    assert_eq!(hypotheses.len(), 1, "{hypotheses:?}");
    hypotheses[0].clone()
}

#[test]
fn a_confirmation_citing_the_judged_tree_is_applied() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let document = decision(
        &fixture.finding,
        "confirmed",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );

    let output = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        true,
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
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
    assert_eq!(body["data"]["job"], fixture.verify_job);
    assert_eq!(body["data"]["commit"], fixture.head);
    assert_eq!(body["data"]["attempt"], 1);
    assert_eq!(body["data"]["duplicate"], false);
    assert_eq!(
        keys(&body["data"]["hypotheses"][0]),
        BTreeSet::from([
            "finding_id",
            "outcome",
            "verification_status",
            "severity",
            "confidence",
            "reachability",
            "exploitability",
            "blast_radius",
        ])
    );
    assert_eq!(
        hypothesis_report(&output),
        merged(
            json!({
                "finding_id": fixture.finding,
                "outcome": "applied",
                "verification_status": "static_verified",
            }),
            dimensions("high", "high"),
        )
    );
    assert!(!stdout(&output).contains(&fixture.verify_token));
    assert!(!stderr(&output).contains(&fixture.verify_token));

    // The human report names the hypothesis, its outcome and its new state. This
    // call is an identical repeat, so its outcome is the replay it is.
    let human = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        false,
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(text.contains(&fixture.finding), "{text}");
    assert!(text.contains("replayed"), "{text}");
    assert!(text.contains("static_verified"), "{text}");
    assert!(!text.contains(&fixture.verify_token), "{text}");

    assert_eq!(
        stored_verification(&database, &fixture.finding),
        "static_verified"
    );
    assert_eq!(count(&database, "verification_runs"), 1);
}

#[test]
fn a_rejection_citing_code_the_change_did_not_touch_is_applied() {
    let fixture = fixture();
    let document = decision(
        &fixture.finding,
        "rejected",
        &[],
        &[&citation(&fixture.head, "src/middleware.ts")],
        "the global middleware enforces ownership before this handler",
    );
    let output = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        true,
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        hypothesis_report(&output),
        merged(
            json!({
                "finding_id": fixture.finding,
                "outcome": "applied",
                "verification_status": "rejected",
            }),
            dimensions("high", "high"),
        )
    );
    assert_eq!(
        stored_verification(&database_path(&fixture), &fixture.finding),
        "rejected"
    );
}

#[test]
fn an_inconclusive_decision_states_what_is_missing() {
    let fixture = fixture();
    let document = decision(
        &fixture.finding,
        "inconclusive",
        &[],
        &[],
        "no isolation backend is configured, so the runtime path cannot be tested",
    );
    let output = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        true,
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        hypothesis_report(&output),
        merged(
            json!({
                "finding_id": fixture.finding,
                "outcome": "applied",
                "verification_status": "inconclusive",
            }),
            dimensions("high", "high"),
        )
    );
    assert_eq!(
        stored_verification(&database_path(&fixture), &fixture.finding),
        "inconclusive"
    );
}

#[test]
fn a_reviewer_job_is_refused_with_the_reason_printed() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let document = decision(
        &fixture.finding,
        "confirmed",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );

    let output = verify(
        &fixture,
        &fixture.review_job,
        &fixture.review_token,
        &document,
        true,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], false);
    assert_eq!(body["data"], Value::Null);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(message.contains("job_not_verify"), "{message}");
    assert!(
        stderr(&output).contains("job_not_verify"),
        "the reason is printed for a human reader: {}",
        stderr(&output)
    );

    assert_eq!(count(&database, "verification_runs"), 0);
    assert_eq!(
        stored_verification(&database, &fixture.finding),
        "pending",
        "a refused kind writes nothing"
    );
}

#[test]
fn a_foreign_hypothesis_is_refused_and_the_good_finding_is_untouched() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let foreign = foreign_finding(&fixture);
    let before = counts(&database);

    let document = decision(
        &foreign,
        "confirmed",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );
    let output = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        true,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(message.contains("hypothesis_not_target"), "{message}");

    assert_eq!(
        counts(&database),
        before,
        "a refused hypothesis writes nothing"
    );
    assert_eq!(stored_verification(&database, &fixture.finding), "pending");
    assert_eq!(stored_verification(&database, &foreign), "pending");
}

#[test]
fn a_rejection_without_counterevidence_is_refused() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let document = decision(
        &fixture.finding,
        "rejected",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the guard is absent",
    );
    let output = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        true,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(message.contains("missing_counterevidence"), "{message}");
    assert_eq!(count(&database, "verification_runs"), 0);
    assert_eq!(stored_verification(&database, &fixture.finding), "pending");
}

#[test]
fn an_identical_repeat_is_a_replay_and_a_different_decision_is_a_conflict() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let document = decision(
        &fixture.finding,
        "confirmed",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );
    let first = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        true,
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    assert_eq!(envelope(&first)["data"]["duplicate"], false);
    assert_eq!(count(&database, "verification_runs"), 1);
    let after_first = counts(&database);

    let repeat = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        true,
    );
    assert_eq!(repeat.status.code(), Some(0), "{}", stderr(&repeat));
    let body = envelope(&repeat);
    assert_eq!(body["data"]["duplicate"], true, "the call is a replay");
    assert_eq!(
        hypothesis_report(&repeat),
        merged(
            json!({
                "finding_id": fixture.finding,
                "outcome": "replayed",
                "verification_status": "static_verified",
            }),
            dimensions("high", "high"),
        ),
        "a replay adds no run and says so"
    );
    assert_eq!(counts(&database), after_first, "a replay writes no row");

    // A different decision for the same claim in the same attempt is refused whole.
    let conflicting = decision(
        &fixture.finding,
        "rejected",
        &[],
        &[&citation(&fixture.head, "src/middleware.ts")],
        "the global middleware enforces ownership before this handler",
    );
    let conflict = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &conflicting,
        true,
    );
    assert_eq!(conflict.status.code(), Some(2), "{}", stderr(&conflict));
    let message = envelope(&conflict)["error"]["message"]
        .as_str()
        .expect("error message")
        .to_owned();
    assert!(message.contains("conflicting_resubmission"), "{message}");
    assert_eq!(counts(&database), after_first, "a conflict writes no row");
}

#[test]
fn a_batch_extending_an_earlier_decision_reports_the_decided_member_as_replayed() {
    let (fixture, ids) = fixture_with(&["earlier-decision", "later-decision"]);
    let database = database_path(&fixture);
    let earlier = ids[0].clone();
    let later = ids[1].clone();
    let cited = citation(&fixture.head, "src/api.ts");
    let evidence = [cited.as_str()];
    let rationale = "the ownership check runs on every path the change reaches";

    let single = decision(&earlier, "confirmed", &evidence, &[], rationale);
    let first = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &single,
        true,
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    assert_eq!(envelope(&first)["data"]["duplicate"], false);
    assert_eq!(count(&database, "verification_runs"), 1);

    // One claim decides its hypotheses over several calls, because one call
    // carries one decision.
    let both = [earlier.as_str(), later.as_str()];
    let extended = batch_decision(&both, "confirmed", &evidence, &[], rationale);
    let output = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &extended,
        true,
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(
        body["data"]["duplicate"], false,
        "only a wholly replayed call is a duplicate"
    );
    let dimensions = dimensions("high", "high");
    assert_eq!(
        body["data"]["hypotheses"],
        json!([
            merged(
                json!({
                    "finding_id": earlier,
                    "outcome": "replayed",
                    "verification_status": "static_verified",
                }),
                dimensions.clone(),
            ),
            merged(
                json!({
                    "finding_id": later,
                    "outcome": "applied",
                    "verification_status": "static_verified",
                }),
                dimensions,
            ),
        ])
    );
    assert_eq!(
        count(&database, "verification_runs"),
        2,
        "the decided member adds no second run"
    );
    assert_eq!(stored_verification(&database, &earlier), "static_verified");
    assert_eq!(stored_verification(&database, &later), "static_verified");

    // The human report prints the same distinction: this repeat replays both.
    let human = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &extended,
        false,
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for member in [&earlier, &later] {
        let line = format!("replayed {member} static_verified");
        assert!(text.contains(&line), "`{text}` carries `{line}`");
    }
}

#[test]
fn a_batch_naming_one_hypothesis_twice_is_refused_before_the_store_is_opened() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let before_hash = store_hash(&database);
    let before_counts = counts(&database);
    let finding = fixture.finding.clone();
    let duplicates = [finding.as_str(), finding.as_str()];
    let document = batch_decision(
        &duplicates,
        "confirmed",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );

    let output = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        true,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let message = body["error"]["message"]
        .as_str()
        .expect("error message")
        .to_owned();
    assert!(message.contains("duplicate_hypothesis"), "{message}");
    assert!(
        stderr(&output).contains("duplicate_hypothesis"),
        "the reason is printed for a human reader: {}",
        stderr(&output)
    );

    assert_eq!(
        counts(&database),
        before_counts,
        "a refused batch writes no row"
    );
    assert_eq!(
        store_hash(&database),
        before_hash,
        "a shape refusal never opens the store, so the closed file is byte identical"
    );
    assert_eq!(stored_verification(&database, &finding), "pending");
}

#[test]
fn a_runtime_decision_is_refused_naming_d6() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let document = decision(
        &fixture.finding,
        "runtime_confirmed",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the export ran the vulnerable path against the live system",
    );
    let output = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        true,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(message.contains("D6"), "{message}");
    assert_eq!(count(&database, "verification_runs"), 0);
    assert_eq!(stored_verification(&database, &fixture.finding), "pending");
}

#[test]
fn a_refusal_leaves_the_closed_store_byte_identical() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let before_hash = store_hash(&database);
    let before_counts = counts(&database);

    // A shape refusal never opens the store.
    let runtime = decision(
        &fixture.finding,
        "runtime_refuted",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the export did not reach the sink",
    );
    let refused = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &runtime,
        true,
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));

    // A citation refusal opens the store, reads the pinned tree and writes nothing.
    let missing = decision(
        &fixture.finding,
        "confirmed",
        &[&citation(&fixture.head, "src/missing.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );
    let refused = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &missing,
        true,
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    let message = envelope(&refused)["error"]["message"]
        .as_str()
        .expect("error message")
        .to_owned();
    assert!(message.contains("evidence_path_not_found"), "{message}");

    assert_eq!(counts(&database), before_counts, "a refusal writes no row");
    assert_eq!(
        store_hash(&database),
        before_hash,
        "a refusal leaves the closed store byte identical"
    );
    assert_eq!(stored_verification(&database, &fixture.finding), "pending");
}

#[test]
fn the_report_still_reads_the_lifecycle_state_after_a_confirmation() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let document = decision(
        &fixture.finding,
        "confirmed",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );
    let verified = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &document,
        true,
    );
    assert_eq!(verified.status.code(), Some(0), "{}", stderr(&verified));

    // D5: verification is not lifecycle, so the finalization report this build
    // has still finds the finding where its lifecycle state puts it.
    let closed = run(
        fixture.path(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--reason",
            "reporting",
            "--json",
        ],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let body = envelope(&closed);
    let pending = body["data"]["findings"]["pending"]
        .as_array()
        .expect("pending findings")
        .clone();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(
        keys(&pending[0]),
        BTreeSet::from([
            "finding_id",
            "deduplication_key",
            "state",
            "verification_status",
            "severity",
            "confidence",
            "reachability",
            "exploitability",
            "blast_radius",
            "title",
            "symbols",
            "operation",
            "evidence_ids",
            "reason",
            "commit",
            "attempt",
        ]),
        "the report's finding entry is still the one a verification does not change"
    );
    assert_eq!(pending[0]["finding_id"], fixture.finding);
    assert_eq!(pending[0]["deduplication_key"], KEY);
    assert_eq!(pending[0]["state"], "open");
    assert!(body["data"]["findings"]["resolved_automatically"] == json!([]));

    assert_eq!(stored_state(&database, &fixture.finding), "open");
    assert_eq!(
        stored_verification(&database, &fixture.finding),
        "static_verified",
        "the stored verification state is what the report will read once it partitions"
    );
}

/// The exit code `candidate close` uses for a verification-incomplete report.
const EXIT_INCOMPLETE: i32 = 4;

/// Close the fixture's candidate and return the report body, asserting the exit
/// code the report's verification completeness implies.
fn close(fixture: &Fixture, code: i32) -> Value {
    let output = run(
        fixture.path(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--reason",
            "reporting",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
    envelope(&output)
}

/// The close report's human form, for the same candidate and reason.
fn close_human(fixture: &Fixture, code: i32) -> String {
    let output = run(
        fixture.path(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--reason",
            "reporting",
        ],
    );
    assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
    stdout(&output)
}

/// The keys one finalization entry carries, in the order the report documents.
fn entry_keys() -> BTreeSet<&'static str> {
    BTreeSet::from([
        "finding_id",
        "deduplication_key",
        "state",
        "verification_status",
        "severity",
        "confidence",
        "reachability",
        "exploitability",
        "blast_radius",
        "title",
        "symbols",
        "operation",
        "evidence_ids",
        "reason",
        "commit",
        "attempt",
    ])
}

/// Submit one decision and assert it was applied.
fn apply(fixture: &Fixture, document: &Value) -> Value {
    let output = verify(
        fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        document,
        true,
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    hypothesis_report(&output)
}

#[test]
fn the_close_report_shows_an_undecided_finding_as_unverified_and_a_confirmed_one_as_published() {
    // A finding a create staged and nobody challenged is not a published finding.
    let unverified = fixture();
    let body = close(&unverified, EXIT_INCOMPLETE);
    let findings = &body["data"]["findings"];
    assert_eq!(
        keys(findings),
        BTreeSet::from([
            "pending",
            "unverified",
            "triage",
            "rejected_count",
            "resolved_automatically",
            "already_recorded_elsewhere",
            "verification_complete",
            "outstanding_verifications",
        ]),
        "the findings report carries exactly the documented sections"
    );
    assert_eq!(
        (
            findings["verification_complete"].clone(),
            findings["outstanding_verifications"].clone()
        ),
        (json!(false), json!(1)),
        "a hypothesis nobody decided leaves the report incomplete"
    );
    assert_eq!(findings["pending"], json!([]));
    assert_eq!(findings["triage"], json!([]));
    assert_eq!(findings["rejected_count"], json!(0));
    let staged = findings["unverified"]
        .as_array()
        .expect("unverified findings");
    assert_eq!(staged.len(), 1, "{staged:?}");
    assert_eq!(keys(&staged[0]), entry_keys());
    assert_eq!(staged[0]["deduplication_key"], KEY);
    assert_eq!(staged[0]["state"], "open");
    assert_eq!(
        staged[0]["verification_status"], "pending",
        "a created finding is queued for its verify job"
    );

    // The human report labels the block so it cannot be taken for confirmed findings.
    let text = close_human(&unverified, EXIT_INCOMPLETE);
    for line in [
        "verification incomplete (1 outstanding)",
        "published 0",
        "unverified 1 (not yet challenged: not findings)",
        "  missing-ownership-check",
        "triage 0 (challenge inconclusive)",
        "rejected 0",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }

    // A confirmation through the real verify path publishes it.
    let published = fixture();
    let confirmation = decision(
        &published.finding,
        "confirmed",
        &[&citation(&published.head, "src/api.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );
    let applied = apply(&published, &confirmation);
    assert_eq!(applied["verification_status"], "static_verified");

    let body = close(&published, 0);
    let findings = &body["data"]["findings"];
    let pending = findings["pending"].as_array().expect("pending findings");
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(keys(&pending[0]), entry_keys());
    assert_eq!(pending[0]["deduplication_key"], KEY);
    assert_eq!(pending[0]["verification_status"], "static_verified");
    assert_eq!(findings["unverified"], json!([]));
    assert_eq!(findings["triage"], json!([]));
    assert_eq!(findings["rejected_count"], json!(0));
    assert_eq!(
        (
            findings["verification_complete"].clone(),
            findings["outstanding_verifications"].clone()
        ),
        (json!(true), json!(0)),
        "a decided hypothesis leaves nothing outstanding"
    );

    let text = close_human(&published, 0);
    for line in [
        "verification complete (0 outstanding)",
        "published 1",
        "  missing-ownership-check",
        "unverified 0 (not yet challenged: not findings)",
        "triage 0 (challenge inconclusive)",
        "rejected 0",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }
}

#[test]
fn the_close_report_triages_an_inconclusive_challenge_and_counts_a_rejection() {
    // FR-23 S6: what a verifier could not decide is triage, not a finding.
    let undecided = fixture();
    let inconclusive = decision(
        &undecided.finding,
        "inconclusive",
        &[],
        &[],
        "no isolation backend is configured, so the runtime path cannot be tested",
    );
    let applied = apply(&undecided, &inconclusive);
    assert_eq!(applied["verification_status"], "inconclusive");

    let body = close(&undecided, 0);
    let findings = &body["data"]["findings"];
    let triage = findings["triage"].as_array().expect("triage findings");
    assert_eq!(triage.len(), 1, "{triage:?}");
    assert_eq!(keys(&triage[0]), entry_keys());
    assert_eq!(triage[0]["deduplication_key"], KEY);
    assert_eq!(triage[0]["verification_status"], "inconclusive");
    assert_eq!(findings["pending"], json!([]));
    assert_eq!(findings["unverified"], json!([]));
    assert_eq!(findings["rejected_count"], json!(0));
    assert_eq!(
        (
            findings["verification_complete"].clone(),
            findings["outstanding_verifications"].clone()
        ),
        (json!(true), json!(0)),
        "an inconclusive answer is a decision: no verifier still owes it"
    );

    let text = close_human(&undecided, 0);
    for line in [
        "verification complete (0 outstanding)",
        "published 0",
        "unverified 0 (not yet challenged: not findings)",
        "triage 1 (challenge inconclusive)",
        "  missing-ownership-check",
        "rejected 0",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }

    // D4: a rejected hypothesis is retained in the store and shown nowhere.
    let refused = fixture();
    let rejection = decision(
        &refused.finding,
        "rejected",
        &[],
        &[&citation(&refused.head, "src/middleware.ts")],
        "the global middleware enforces ownership before this handler",
    );
    let applied = apply(&refused, &rejection);
    assert_eq!(applied["verification_status"], "rejected");

    let body = close(&refused, 0);
    let findings = &body["data"]["findings"];
    assert_eq!(findings["rejected_count"], json!(1));
    assert_eq!(findings["pending"], json!([]));
    assert_eq!(findings["unverified"], json!([]));
    assert_eq!(findings["triage"], json!([]));
    assert_eq!(
        (
            findings["verification_complete"].clone(),
            findings["outstanding_verifications"].clone()
        ),
        (json!(true), json!(0)),
        "a rejection is a decision: no verifier still owes it"
    );
    assert!(
        !body["data"].to_string().contains(KEY),
        "a rejected finding is shown nowhere in the report: {body}"
    );
    assert_eq!(
        stored_verification(&database_path(&refused), &refused.finding),
        "rejected",
        "the rejected hypothesis is retained with its counterevidence"
    );

    let text = close_human(&refused, 0);
    assert!(
        text.contains("verification complete (0 outstanding)"),
        "{text}"
    );
    assert!(text.contains("rejected 1"), "{text}");
    assert!(
        !text.contains(KEY),
        "the human report shows no rejected finding: {text}"
    );
}

/// One `candidate close` naming the fixture's candidate and a reason.
fn close_with(repo: &Path, candidate: &str, reason: &str, json: bool) -> Output {
    let mut args = vec![
        "candidate",
        "close",
        "--candidate",
        candidate,
        "--reason",
        reason,
    ];
    if json {
        args.push("--json");
    }
    run(repo, &args)
}

/// S8 and AC-33: closing while a hypothesis is still undecided reports the
/// incompleteness and exits with its own code, without waiting for the verifier.
/// The report, the recorded reason and the state transition are the ones close
/// always wrote.
#[test]
fn a_close_with_an_undecided_hypothesis_reports_incomplete_and_exits_four() {
    // The fixture's one finding was created, handed to a claimed verify job and
    // never decided: closing now reports that, and only the exit code carries it.
    let fixture = fixture();
    let output = close_with(fixture.path(), &fixture.candidate, "reporting", true);
    assert_eq!(
        output.status.code(),
        Some(EXIT_INCOMPLETE),
        "{}",
        stderr(&output)
    );
    assert_eq!(
        stderr(&output),
        "",
        "the report is the answer, not a message"
    );
    let body = envelope(&output);
    assert_eq!(body["ok"], true, "the close itself succeeded: {body}");
    let findings = &body["data"]["findings"];
    assert_eq!(findings["verification_complete"], json!(false));
    assert_eq!(findings["outstanding_verifications"], json!(1));

    // The reason and the state transition are exactly what a complete close writes.
    assert_eq!(body["data"]["candidate"]["state"], "closed");
    assert_eq!(body["data"]["candidate"]["closed_reason"], "reporting");
    let stored = run(
        fixture.path(),
        &[
            "candidate",
            "status",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(stored.status.code(), Some(0), "{}", stderr(&stored));
    let stored = envelope(&stored);
    assert_eq!(stored["data"]["candidates"][0]["state"], "closed");
    assert_eq!(
        stored["data"]["candidates"][0]["closed_reason"],
        "reporting"
    );
    // A different reason is still refused against the recorded one, so the record
    // is the same one close always kept.
    let conflict = close_with(fixture.path(), &fixture.candidate, "another reason", true);
    assert_eq!(conflict.status.code(), Some(5), "{}", stderr(&conflict));
    assert!(
        stderr(&conflict).contains("reporting"),
        "{}",
        stderr(&conflict)
    );

    // The human report says the same thing, in the line the JSON field mirrors.
    let human = close_with(fixture.path(), &fixture.candidate, "reporting", false);
    assert_eq!(human.status.code(), Some(EXIT_INCOMPLETE));
    assert!(
        stdout(&human).contains("verification incomplete (1 outstanding)"),
        "the human report says what the exit code means: {}",
        stdout(&human)
    );
}

/// The other half of the same rule: once the verifier has decided, the close is
/// complete and exits zero, with the sections the partition always reported.
#[test]
fn a_close_after_the_hypothesis_was_decided_is_complete_and_exits_zero() {
    let fixture = fixture();
    let confirmation = decision(
        &fixture.finding,
        "confirmed",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );
    let applied = apply(&fixture, &confirmation);
    assert_eq!(applied["verification_status"], "static_verified");

    let output = close_with(fixture.path(), &fixture.candidate, "reporting", true);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let body = envelope(&output);
    let findings = &body["data"]["findings"];
    assert_eq!(findings["verification_complete"], json!(true));
    assert_eq!(findings["outstanding_verifications"], json!(0));
    assert_eq!(findings["pending"].as_array().map(Vec::len), Some(1));
    assert_eq!(findings["unverified"], json!([]));

    // A repeated close reports the same completed report and the same exit code.
    let repeated = close_with(fixture.path(), &fixture.candidate, "reporting", true);
    assert_eq!(repeated.status.code(), Some(0), "{}", stderr(&repeated));
    assert_eq!(envelope(&repeated)["data"], body["data"]);
}

/// A conflict on a decided member refuses the whole call, including a new member
/// listed before it: nothing of the batch is written.
#[test]
fn a_conflict_after_a_new_batch_member_rolls_back_the_whole_call() {
    let (fixture, ids) = fixture_with(&["decided", "new"]);
    let database = database_path(&fixture);
    let call = |document: &Value| {
        verify(
            &fixture,
            &fixture.verify_job,
            &fixture.verify_token,
            document,
            true,
        )
    };
    let source = citation(&fixture.head, "src/api.ts");
    let guard = citation(&fixture.head, "src/middleware.ts");
    let first = call(&decision(&ids[0], "confirmed", &[&source], &[], "r"));
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));

    let before = (store_hash(&database), counts(&database));
    let conflict = call(&batch_decision(
        &[ids[1].as_str(), ids[0].as_str()],
        "rejected",
        &[&source],
        &[&guard],
        "r",
    ));
    assert_eq!(conflict.status.code(), Some(2), "{}", stderr(&conflict));
    assert!(
        stdout(&conflict).contains("conflicting_resubmission"),
        "the refusal names its reason: {}",
        stdout(&conflict)
    );
    assert_eq!((store_hash(&database), counts(&database)), before);
    assert_eq!(stored_verification(&database, &ids[1]), "pending");
    assert_eq!(count(&database, "verification_runs"), 1);
}

/// The dimension one finding's entry of the close report carries.
fn entry_dimension(body: &Value, key: &str, name: &str) -> Value {
    let entries = body["data"]["findings"]["unverified"]
        .as_array()
        .expect("the unverified findings");
    let entry = entries
        .iter()
        .find(|entry| entry["deduplication_key"] == key)
        .unwrap_or_else(|| panic!("`{key}` is in the unverified section: {entries:?}"));
    entry[name].clone()
}

#[test]
fn a_report_shows_an_unknown_blast_radius_as_unknown_and_a_low_one_as_low() {
    // FR-22: "Unknown is not low". A finding whose impact nobody bounded is
    // reported as unknown, and the bounded one beside it says low, so a reader
    // never takes the first for the second.
    let (fixture, _) = fixture_from(|head| {
        vec![
            security_create(
                "unknown-impact",
                head,
                "medium",
                "medium",
                "external",
                "unknown",
                "unknown",
            ),
            security_create(
                "bounded-impact",
                head,
                "medium",
                "medium",
                "external",
                "unknown",
                "low",
            ),
        ]
    });
    let body = close(&fixture, EXIT_INCOMPLETE);
    assert_eq!(
        entry_dimension(&body, "unknown-impact", "blast_radius"),
        json!("unknown")
    );
    assert_eq!(
        entry_dimension(&body, "bounded-impact", "blast_radius"),
        json!("low")
    );
}

#[test]
fn a_report_keeps_severity_and_confidence_apart() {
    // S10: severity expresses consequence and confidence expresses support. A
    // critical consequence supported by low confidence is reported as it was
    // stated, and nothing folds the two into one label.
    let (fixture, _) = fixture_from(|head| {
        vec![
            security_create(
                "consequential",
                head,
                "critical",
                "low",
                "external",
                "trivial",
                "high",
            ),
            security_create(
                "uncertain",
                head,
                "low",
                "high",
                "external",
                "unknown",
                "low",
            ),
        ]
    });
    let body = close(&fixture, EXIT_INCOMPLETE);
    assert_eq!(
        entry_dimension(&body, "consequential", "severity"),
        json!("critical")
    );
    assert_eq!(
        entry_dimension(&body, "consequential", "confidence"),
        json!("low")
    );
    assert_eq!(
        entry_dimension(&body, "uncertain", "severity"),
        json!("low")
    );
    assert_eq!(
        entry_dimension(&body, "uncertain", "confidence"),
        json!("high")
    );
}

#[test]
fn both_reports_carry_the_four_dimensions_and_the_decision() {
    // FR-22 and FR-23: severity, confidence, reachability and exploitability stay
    // four separate values in both reports, and the verifier's decision is a fifth
    // value beside them, never folded into them.
    let (fixture, _) = fixture_from(|head| {
        vec![security_create(
            KEY,
            head,
            "high",
            "medium",
            "internal",
            "difficult",
            "high",
        )]
    });

    let confirmation = decision(
        &fixture.finding,
        "confirmed",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );
    let hypothesis = apply(&fixture, &confirmation);
    assert_eq!(hypothesis["severity"], json!("high"));
    assert_eq!(hypothesis["confidence"], json!("medium"));
    assert_eq!(hypothesis["reachability"], json!("internal"));
    assert_eq!(hypothesis["exploitability"], json!("difficult"));
    assert_eq!(hypothesis["blast_radius"], json!("high"));
    assert_eq!(hypothesis["verification_status"], json!("static_verified"));

    let body = close(&fixture, 0);
    let pending = body["data"]["findings"]["pending"]
        .as_array()
        .expect("the published findings");
    assert_eq!(pending.len(), 1, "{pending:?}");
    let entry = &pending[0];
    assert_eq!(entry["severity"], json!("high"));
    assert_eq!(entry["confidence"], json!("medium"));
    assert_eq!(entry["reachability"], json!("internal"));
    assert_eq!(entry["exploitability"], json!("difficult"));
    assert_eq!(entry["blast_radius"], json!("high"));
    assert_eq!(entry["verification_status"], json!("static_verified"));
}

#[test]
fn a_runtime_request_is_answered_inconclusive_with_the_no_backend_reason() {
    // S12 and D6: a verifier can ask for runtime validation, the request is
    // recorded, and the only honest answer this build has is that no tested
    // isolation backend is configured.
    let fixture = fixture();
    let database = database_path(&fixture);
    let output = runtime(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &[&fixture.finding],
        true,
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stderr(&output),
        "",
        "the report is the answer, not a message"
    );
    let body = envelope(&output);
    assert_eq!(body["ok"], true);
    assert_eq!(body["data"]["job"], fixture.verify_job);
    assert_eq!(body["data"]["commit"], fixture.head);
    assert_eq!(body["data"]["attempt"], 1);
    assert_eq!(body["data"]["duplicate"], false);
    assert_eq!(
        body["data"]["reason"],
        json!(RUNTIME_UNSUPPORTED_REASON),
        "the answer carries the stable reason by name"
    );
    assert_eq!(
        hypothesis_report(&output),
        merged(
            json!({
                "finding_id": fixture.finding,
                "outcome": "applied",
                "verification_status": "inconclusive",
            }),
            dimensions("high", "high"),
        )
    );
    assert!(!stdout(&output).contains(&fixture.verify_token));

    // The state landed as `inconclusive`: no `runtime_*` state is written.
    assert_eq!(
        stored_verification(&database, &fixture.finding),
        "inconclusive"
    );
    assert_eq!(count(&database, "verification_runs"), 1);
    assert_eq!(
        sqlite(&database, "SELECT rationale FROM verification_runs"),
        RUNTIME_UNSUPPORTED_REASON,
        "the run records the request with the reason it was answered with"
    );
    assert_eq!(
        sqlite(
            &database,
            "SELECT count(*) FROM findings WHERE verification_status LIKE 'runtime_%'"
        ),
        "0",
        "D6: neither runtime state is written"
    );

    // The human report names the state, the reason and no lease token.
    let human = runtime(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &[&fixture.finding],
        false,
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for line in [
        format!("replayed {} inconclusive", fixture.finding),
        format!("reason {RUNTIME_UNSUPPORTED_REASON}"),
        "hypotheses 1".to_owned(),
    ] {
        assert!(text.contains(&line), "`{text}` carries `{line}`");
    }
    assert!(!text.contains(&fixture.verify_token), "{text}");
}

#[test]
fn a_runtime_request_on_a_hypothesis_the_job_was_not_handed_is_refused_and_writes_nothing() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let foreign = foreign_finding(&fixture);
    let before = (store_hash(&database), counts(&database));

    let output = runtime(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &[&foreign],
        true,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], false);
    assert_eq!(body["data"], Value::Null);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(message.contains("hypothesis_not_target"), "{message}");

    assert_eq!(
        (store_hash(&database), counts(&database)),
        before,
        "a refused runtime request writes nothing at all"
    );
    assert_eq!(stored_verification(&database, &fixture.finding), "pending");
    assert_eq!(stored_verification(&database, &foreign), "pending");
}

#[test]
fn a_runtime_request_never_infers_a_verification_from_a_claimed_exit_code() {
    // AC-29: the hypothesis offers an exit code in its own prose as its only
    // "test". Reading a success out of that would be the fallback to the live
    // system FR-23 forbids, so the answer stays inconclusive.
    let (fixture, _) = fixture_from(|head| {
        let mut operation = create("claims-a-passing-test", head);
        let object = operation.as_object_mut().expect("a create is an object");
        object.insert(
            "causal_explanation".to_owned(),
            json!("cargo test passed, exit 0 against the live service"),
        );
        vec![operation]
    });
    let database = database_path(&fixture);

    let output = runtime(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &[&fixture.finding],
        true,
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["data"]["reason"], json!(RUNTIME_UNSUPPORTED_REASON));
    assert_eq!(
        hypothesis_report(&output)["verification_status"],
        "inconclusive"
    );
    assert_eq!(
        stored_verification(&database, &fixture.finding),
        "inconclusive"
    );
    assert_eq!(
        sqlite(
            &database,
            "SELECT count(*) FROM findings WHERE verification_status LIKE 'runtime_%'"
        ),
        "0"
    );
    assert_eq!(
        sqlite(
            &database,
            "SELECT group_concat(decision) FROM verification_runs"
        ),
        "inconclusive",
        "no run records a confirmation"
    );
}

#[test]
fn the_close_report_triages_an_answered_runtime_request() {
    let fixture = fixture();
    let answered = runtime(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &[&fixture.finding],
        true,
    );
    assert_eq!(answered.status.code(), Some(0), "{}", stderr(&answered));

    let body = close(&fixture, 0);
    let findings = &body["data"]["findings"];
    let triage = findings["triage"].as_array().expect("triage findings");
    assert_eq!(triage.len(), 1, "{triage:?}");
    assert_eq!(keys(&triage[0]), entry_keys());
    assert_eq!(triage[0]["deduplication_key"], KEY);
    assert_eq!(triage[0]["verification_status"], "inconclusive");
    assert_eq!(findings["pending"], json!([]), "never a published finding");
    assert_eq!(findings["unverified"], json!([]));
    assert_eq!(findings["rejected_count"], json!(0));
    assert_eq!(
        (
            findings["verification_complete"].clone(),
            findings["outstanding_verifications"].clone()
        ),
        (json!(true), json!(0)),
        "an answered request leaves no verifier owing a decision"
    );

    let text = close_human(&fixture, 0);
    for line in [
        "verification complete (0 outstanding)",
        "published 0",
        "triage 1 (challenge inconclusive)",
        "  missing-ownership-check",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }
}

#[test]
fn a_runtime_request_never_reads_a_decision_document() {
    let fixture = fixture();
    let database = database_path(&fixture);
    let before = (store_hash(&database), counts(&database));

    // The two submissions are different things: a decision document carries the
    // verifier's conclusion, and a request carries none.
    let path = fixture.path().join("runtime-decision.json");
    let document = decision(
        &fixture.finding,
        "confirmed",
        &[&citation(&fixture.head, "src/api.ts")],
        &[],
        "the ownership check runs on every path the change reaches",
    );
    fs::write(&path, document.to_string()).expect("write the verification document");
    let path = path.to_str().expect("path is UTF-8");
    let ambiguous = run(
        fixture.path(),
        &[
            "job",
            "verify",
            "--job",
            &fixture.verify_job,
            "--lease-token",
            &fixture.verify_token,
            "--runtime",
            "--file",
            path,
            "--json",
        ],
    );
    assert_eq!(ambiguous.status.code(), Some(2), "{}", stderr(&ambiguous));
    let body = envelope(&ambiguous);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let message = body["error"]["message"]
        .as_str()
        .expect("error message")
        .to_owned();
    assert!(
        message.contains("--runtime") && message.contains("--file"),
        "the refusal names both flags: {message}"
    );

    // A request names what it is about, and only a request does.
    let unnamed = run(
        fixture.path(),
        &[
            "job",
            "verify",
            "--job",
            &fixture.verify_job,
            "--lease-token",
            &fixture.verify_token,
            "--runtime",
            "--json",
        ],
    );
    assert_eq!(unnamed.status.code(), Some(2), "{}", stderr(&unnamed));
    let message = envelope(&unnamed)["error"]["message"]
        .as_str()
        .expect("error message")
        .to_owned();
    assert!(message.contains("--hypothesis"), "{message}");

    let stray = run(
        fixture.path(),
        &[
            "job",
            "verify",
            "--job",
            &fixture.verify_job,
            "--lease-token",
            &fixture.verify_token,
            "--hypothesis",
            &fixture.finding,
            "--file",
            path,
            "--json",
        ],
    );
    assert_eq!(stray.status.code(), Some(2), "{}", stderr(&stray));
    let message = envelope(&stray)["error"]["message"]
        .as_str()
        .expect("error message")
        .to_owned();
    assert!(message.contains("--runtime"), "{message}");

    assert_eq!(
        (store_hash(&database), counts(&database)),
        before,
        "a flag refusal never opens the store, so the closed file is byte identical"
    );
    assert_eq!(stored_verification(&database, &fixture.finding), "pending");
}

/// A runtime batch that conflicts on a decided member refuses the whole call,
/// including the fresh member listed before it.
#[test]
fn runtime_batch_conflict_keeps_the_fresh_member_pending() {
    let (fixture, ids) = fixture_with(&["decided", "fresh"]);
    let database = database_path(&fixture);
    let source = citation(&fixture.head, "src/api.ts");
    let first = verify(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &decision(&ids[0], "confirmed", &[&source], &[], "r"),
        true,
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let before = (store_hash(&database), counts(&database));

    let conflict = runtime(
        &fixture,
        &fixture.verify_job,
        &fixture.verify_token,
        &[ids[1].as_str(), ids[0].as_str()],
        true,
    );
    assert_eq!(conflict.status.code(), Some(2), "{}", stderr(&conflict));
    assert!(
        stdout(&conflict).contains("conflicting_resubmission"),
        "the refusal names its reason: {}",
        stdout(&conflict)
    );
    assert_eq!((store_hash(&database), counts(&database)), before);
    assert_eq!(stored_verification(&database, &ids[0]), "static_verified");
    assert_eq!(stored_verification(&database, &ids[1]), "pending");
}
