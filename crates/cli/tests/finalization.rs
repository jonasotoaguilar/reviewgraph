//! End-to-end behaviour of the finalization report `reviewgraph candidate close`
//! carries: the findings that remain pending, the findings a reconciliation closed
//! automatically with the evidence of that transition, and a create a claim refused
//! because another candidate already records it.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use reviewgraph_core::contract::Document;
use reviewgraph_core::reconcile::symbol_id;
use reviewgraph_storage::{
    Candidate, Claim, CoverageSubmission, Database, Finding, Job, NewFinding, OpenCandidate,
};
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

/// The commit a branch is pinned at now.
fn latest_commit(repo: &Path) -> String {
    git(repo, &["rev-parse", "HEAD"]).trim().to_owned()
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

/// The base revision: `target` changes at the head, `gone` disappears from it.
const API_BASE: &str =
    "export function target() { return 1; }\nexport function other() { return 2; }\n";
/// The reviewed head: only `target`'s own definition text changes.
const API_HEAD: &str =
    "export function target() { return 9; }\nexport function other() { return 2; }\n";
/// A definition the head removes while keeping the file.
const GONE: &str = "export function gone() { return 3; }\n";
/// The replacement that keeps the file but not the symbol.
const REPLACEMENT: &str = "export function replacement() { return 3; }\n";
/// A definition no changed symbol reaches.
const LOOSE: &str = "export function loose() { return 4; }\n";

/// A repository with a candidate, a claimed reviewer job and its two revisions.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: Candidate,
    base: String,
    head: String,
    job: Job,
    token: String,
}

impl Fixture {
    fn repo(&self) -> &Path {
        self.dir.path()
    }

    fn database(&self) -> Database {
        Database::open(self.repo()).expect("open store")
    }
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
    write(repo, "src/obsolete.ts", GONE);
    write(repo, "src/loose.ts", LOOSE);
    let base = commit(repo, "base");

    let mut database = Database::open(repo).expect("open store");
    let candidate = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &base,
                branch: None,
                intent: None,
            },
        )
        .expect("open candidate");
    write(repo, "src/api.ts", API_HEAD);
    write(repo, "src/obsolete.ts", REPLACEMENT);
    let head = commit(repo, "head");
    let submitted = database
        .submit_job(&candidate.id, &head, "review.security")
        .expect("submit the job");
    let (job, token) = match database
        .claim_job(Duration::from_secs(300))
        .expect("claim the job")
    {
        Claim::Claimed { job, token } => {
            assert_eq!(job.id, submitted.job.id);
            (job, token)
        }
        other => panic!("expected a claimed job, got {other:?}"),
    };
    Fixture {
        dir,
        candidate,
        base,
        head,
        job,
        token,
    }
}

/// A repository with one open candidate and no job or finding at all.
fn empty_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/api.ts", API_BASE);
    let base = commit(repo, "base");
    let mut database = Database::open(repo).expect("open store");
    let candidate = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &base,
                branch: None,
                intent: None,
            },
        )
        .expect("open candidate");
    Fixture {
        dir,
        candidate,
        base,
        head: String::new(),
        job: Job {
            id: String::new(),
            candidate_id: String::new(),
            commit: String::new(),
            generation: 0,
            kind: String::new(),
            state: String::new(),
            attempts: 0,
            max_attempts: 0,
            lease_expires_at: None,
            failure_reason: None,
            created_at: String::new(),
        },
        token: String::new(),
    }
}

/// A validated `rg_analysis` payload.
fn analysis_payload() -> Document<'static> {
    Document::Object(vec![
        (
            "checks",
            Document::Array(vec![Document::Object(vec![
                ("id", Document::Text("security/authorization")),
                ("status", Document::Text("passed")),
            ])]),
        ),
        ("findings", Document::Array(Vec::new())),
    ])
}

/// One `resolve` or `obsolete` on an existing finding.
fn operation<'a>(
    kind: &'a str,
    target: &'a str,
    fingerprint: &'a str,
    evidence: &[&'a str],
    reason: &'a str,
) -> Document<'a> {
    Document::Object(vec![
        ("operation", Document::Text(kind)),
        ("finding", Document::Text(target)),
        ("fingerprint", Document::Text(fingerprint)),
        (
            "evidence_ids",
            Document::Array(evidence.iter().map(|id| Document::Text(id)).collect()),
        ),
        ("reason", Document::Text(reason)),
    ])
}

/// One `create` that names the finding it proposes.
fn create_operation<'a>(key: &'a str, evidence: &[&'a str]) -> Document<'a> {
    Document::Object(vec![
        ("operation", Document::Text("create")),
        ("deduplication_key", Document::Text(key)),
        ("check_id", Document::Text("security/authorization")),
        ("category", Document::Text("authorization")),
        ("severity", Document::Text("high")),
        ("confidence", Document::Text("high")),
        ("symbol_id", Document::Text("target")),
        ("path", Document::Text("src/api.ts")),
        ("line_start", Document::Number(1.0)),
        ("line_end", Document::Number(2.0)),
        ("title", Document::Text("Missing ownership check")),
        (
            "evidence_ids",
            Document::Array(evidence.iter().map(|id| Document::Text(id)).collect()),
        ),
        ("causal_explanation", Document::Text("The sink runs first")),
        ("suggestion", Document::Text("Validate ownership")),
    ])
}

/// An `rg_submit` payload carrying exactly `operations`.
fn submission<'a>(operations: Vec<Document<'a>>) -> Document<'a> {
    Document::Object(vec![
        ("verdict", Document::Text("passed")),
        ("operations", Document::Array(operations)),
    ])
}

fn record_finding(
    database: &mut Database,
    candidate: &str,
    commit: &str,
    key: &str,
    state: &str,
    file: &str,
    name: &str,
) -> Finding {
    let scope = symbol_id(file, name);
    let fingerprint = format!("fingerprint-{key}");
    let title = format!("{key} finding");
    let detail = format!("evidence for {key}");
    database
        .record_finding(&NewFinding {
            candidate,
            deduplication_key: key,
            state,
            first_seen_commit: commit,
            evidence_fingerprint: &fingerprint,
            title: &title,
            detail: &detail,
            symbols: &[&scope],
        })
        .expect("record the finding")
}

/// The fingerprint one related report showed for the finding keyed `key`.
fn fingerprint_of(related: &reviewgraph_storage::RelatedFindings, key: &str) -> String {
    related
        .findings
        .iter()
        .find(|finding| finding.deduplication_key == key)
        .unwrap_or_else(|| panic!("no related finding keyed `{key}`"))
        .evidence_fingerprint
        .clone()
}

/// The identifiers the fixture seeds, so a test can name what it expects.
struct Seeded {
    side: Candidate,
    foreign: Finding,
}

/// Seed two pending findings, two whose closures reconcile, and one refused create
/// that duplicates another candidate's finding.
fn seed(fixture: &Fixture) -> Seeded {
    let mut database = fixture.database();
    record_finding(
        &mut database,
        &fixture.candidate.id,
        &fixture.base,
        "alpha",
        "open",
        "src/api.ts",
        "target",
    );
    record_finding(
        &mut database,
        &fixture.candidate.id,
        &fixture.base,
        "beta",
        "needs_revalidation",
        "src/loose.ts",
        "loose",
    );
    record_finding(
        &mut database,
        &fixture.candidate.id,
        &fixture.base,
        "gamma",
        "open",
        "src/api.ts",
        "target",
    );
    record_finding(
        &mut database,
        &fixture.candidate.id,
        &fixture.base,
        "delta",
        "open",
        "src/obsolete.ts",
        "gone",
    );
    // A closure this store cannot attribute to a reconciliation is not automatic:
    // there is no human-action seam yet, so this direct seam row models one and the
    // report omits it from both sections instead of counting it as resolved.
    record_finding(
        &mut database,
        &fixture.candidate.id,
        &fixture.base,
        "epsilon",
        "resolved",
        "src/loose.ts",
        "loose",
    );

    git(fixture.repo(), &["branch", "side", &fixture.base]);
    let side = database
        .open_candidate(
            fixture.repo(),
            &OpenCandidate {
                base: &fixture.base,
                branch: Some("side"),
                intent: None,
            },
        )
        .expect("open the side candidate");
    let foreign = record_finding(
        &mut database,
        &side.id,
        &fixture.head,
        "side-key",
        "open",
        "src/api.ts",
        "target",
    );

    database
        .record_analysis(&fixture.job.id, &fixture.token, &analysis_payload())
        .expect("record the analysis");
    let related = database
        .related_findings(fixture.repo(), &fixture.job.id, &fixture.token)
        .expect("read the related history");
    let gamma = fingerprint_of(&related, "gamma");
    let delta = fingerprint_of(&related, "delta");
    let resolve_evidence = format!("{}:src/api.ts", fixture.head);
    let obsolete_evidence = format!("{}:src/obsolete.ts", fixture.head);
    let reconciliation = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![
                operation(
                    "resolve",
                    "gamma",
                    &gamma,
                    &[&resolve_evidence],
                    "the guard is in place now",
                ),
                operation(
                    "obsolete",
                    "delta",
                    &delta,
                    &[&obsolete_evidence],
                    "the behavior no longer exists",
                ),
                create_operation("side-key", &[&fixture.head]),
            ]),
        )
        .expect("a refused create is data, not an error");
    assert_eq!(
        (reconciliation.applied, reconciliation.refused),
        (2, 1),
        "both closures apply and the duplicate create is refused: {:?}",
        reconciliation.transitions
    );
    Seeded { side, foreign }
}

fn close(fixture: &Fixture, json: bool) -> Output {
    close_reason(fixture, Some("ready for review"), json)
}

fn close_reason(fixture: &Fixture, reason: Option<&str>, json: bool) -> Output {
    let mut arguments = vec!["candidate", "close", "--candidate", &fixture.candidate.id];
    if let Some(reason) = reason {
        arguments.push("--reason");
        arguments.push(reason);
    }
    if json {
        arguments.push("--json");
    }
    run(fixture.repo(), &arguments)
}

fn close_branch(fixture: &Fixture, reason: Option<&str>, json: bool) -> Output {
    let mut arguments = vec!["candidate", "close", "--branch", "main"];
    if let Some(reason) = reason {
        arguments.push("--reason");
        arguments.push(reason);
    }
    if json {
        arguments.push("--json");
    }
    run(fixture.repo(), &arguments)
}

/// Write one `rg_submit` payload beside the repository.
fn payload_file(fixture: &Fixture, document: &Document<'_>) -> PathBuf {
    let path = fixture.repo().join("submit.json");
    fs::write(&path, document.canonical_json()).expect("write the submission payload");
    path
}

fn reconcile(fixture: &Fixture, document: &Document<'_>) -> Output {
    let path = payload_file(fixture, document);
    run(
        fixture.repo(),
        &[
            "job",
            "reconcile",
            "--job",
            &fixture.job.id,
            "--lease-token",
            &fixture.token,
            "--file",
            path.to_str().expect("payload path is UTF-8"),
            "--json",
        ],
    )
}

fn entry<'a>(report: &'a Value, section: &str, key: &str) -> &'a Value {
    report["data"]["findings"][section]
        .as_array()
        .unwrap_or_else(|| panic!("no {section} section"))
        .iter()
        .find(|entry| entry["deduplication_key"] == key)
        .unwrap_or_else(|| panic!("no {key} entry in {section}"))
}

fn keys_of(report: &Value, section: &str) -> Vec<String> {
    report["data"]["findings"][section]
        .as_array()
        .unwrap_or_else(|| panic!("no {section} section"))
        .iter()
        .map(|entry| {
            entry["deduplication_key"]
                .as_str()
                .expect("deduplication key")
                .to_owned()
        })
        .collect()
}

#[test]
fn close_reports_pending_and_automatically_resolved_findings_with_evidence() {
    let fixture = fixture();
    let seeded = seed(&fixture);
    let output = close(&fixture, true);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    assert!(!stdout(&output).contains(&fixture.token));
    let report = envelope(&output);
    assert_eq!(report["ok"], true);
    assert_eq!(report["data"]["candidate"]["state"], "closed");
    assert_eq!(
        keys(&report["data"]["findings"]),
        BTreeSet::from([
            "already_recorded_elsewhere",
            "outstanding_verifications",
            "pending",
            "rejected_count",
            "resolved_automatically",
            "triage",
            "unverified",
            "verification_complete",
        ])
    );
    assert_eq!(
        (
            report["data"]["findings"]["verification_complete"].clone(),
            report["data"]["findings"]["outstanding_verifications"].clone()
        ),
        (serde_json::json!(true), serde_json::json!(0)),
        "a finding nobody handed to a verifier leaves nothing outstanding"
    );

    assert_eq!(
        keys_of(&report, "unverified"),
        ["alpha", "beta"],
        "findings nobody challenged are unverified, ordered by deduplication key"
    );
    assert_eq!(
        keys_of(&report, "pending"),
        Vec::<String>::new(),
        "no finding of this fixture was published by a verifier"
    );
    let alpha = entry(&report, "unverified", "alpha");
    assert_eq!(
        keys(alpha),
        BTreeSet::from([
            "attempt",
            "blast_radius",
            "commit",
            "confidence",
            "deduplication_key",
            "evidence_ids",
            "exploitability",
            "finding_id",
            "operation",
            "reachability",
            "reason",
            "severity",
            "state",
            "symbols",
            "title",
            "verification_status",
        ])
    );
    assert_eq!(alpha["state"], "open");
    assert_eq!(
        alpha["verification_status"], "proposed",
        "a recorded finding nobody challenged reports its verification state"
    );
    assert_eq!(alpha["symbols"], serde_json::json!(["src/api.ts#target"]));
    assert_eq!(alpha["operation"], Value::Null);
    assert_eq!(alpha["evidence_ids"], serde_json::json!([]));
    let beta = entry(&report, "unverified", "beta");
    assert_eq!(beta["state"], "needs_revalidation");
    assert_eq!(beta["symbols"], serde_json::json!(["src/loose.ts#loose"]));

    assert_eq!(
        keys_of(&report, "resolved_automatically"),
        ["delta", "gamma"],
        "automatically resolved findings are ordered by deduplication key"
    );
    assert!(
        !keys_of(&report, "unverified").contains(&"epsilon".to_owned())
            && !keys_of(&report, "resolved_automatically").contains(&"epsilon".to_owned()),
        "a closure with no reconciliation behind it is in neither section"
    );
    let delta = entry(&report, "resolved_automatically", "delta");
    assert_eq!(delta["state"], "obsolete");
    assert_eq!(delta["operation"], "obsolete");
    assert_eq!(
        delta["evidence_ids"],
        serde_json::json!([format!("{}:src/obsolete.ts", fixture.head)])
    );
    assert_eq!(delta["reason"], "the behavior no longer exists");
    assert_eq!(delta["commit"], fixture.head);
    assert_eq!(delta["attempt"], 1);
    assert_eq!(
        delta["symbols"],
        serde_json::json!(["src/obsolete.ts#gone"])
    );
    let gamma = entry(&report, "resolved_automatically", "gamma");
    assert_eq!(gamma["state"], "resolved");
    assert_eq!(gamma["operation"], "resolve");
    assert_eq!(
        gamma["evidence_ids"],
        serde_json::json!([format!("{}:src/api.ts", fixture.head)])
    );
    assert_eq!(gamma["reason"], "the guard is in place now");
    assert_eq!(gamma["commit"], fixture.head);
    assert_eq!(gamma["attempt"], 1);
    assert_eq!(gamma["symbols"], serde_json::json!(["src/api.ts#target"]));

    let duplicates = report["data"]["findings"]["already_recorded_elsewhere"]
        .as_array()
        .expect("duplicates");
    assert_eq!(duplicates.len(), 1);
    assert_eq!(duplicates[0]["deduplication_key"], "side-key");
    assert_eq!(duplicates[0]["candidate_id"], seeded.side.id);
    assert_eq!(duplicates[0]["finding_id"], seeded.foreign.id);
    assert_eq!(duplicates[0]["operation"], "create");
    assert_eq!(
        duplicates[0]["evidence_ids"],
        serde_json::json!([fixture.head])
    );
    assert_eq!(duplicates[0]["commit"], fixture.head);
    assert_eq!(duplicates[0]["attempt"], 1);

    let human = close(&fixture, false);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(!text.contains(&fixture.token), "{text}");
    assert!(
        text.starts_with(&format!("candidate {}\n", fixture.candidate.id)),
        "the close report still opens with the candidate record: {text}"
    );
    assert!(text.contains("state closed"), "{text}");
    assert!(text.contains("reason ready for review"), "{text}");
    for line in [
        "published 0",
        "unverified 2 (not yet challenged: not findings)",
        "  alpha",
        "  beta",
        "triage 0 (challenge inconclusive)",
        "rejected 0",
        "resolved automatically 2",
        "  delta",
        "  gamma",
        "already recorded elsewhere 1",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }
    assert!(
        text.contains(&format!(
            "side-key candidate {} finding {}",
            seeded.side.id, seeded.foreign.id
        )),
        "{text}"
    );

    let again = close(&fixture, true);
    assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
    assert_eq!(
        envelope(&again)["data"],
        report["data"],
        "a closed candidate's report is stable across runs"
    );
    assert!(!stdout(&again).contains(&fixture.token));
}

#[test]
fn close_reports_each_checks_coverage_beside_the_findings() {
    let fixture = fixture();
    let seeded = seed(&fixture);
    {
        let mut database = fixture.database();
        database
            .record_coverage(
                &fixture.candidate.id,
                "correctness/behavior_contract",
                &fixture.head,
                CoverageSubmission {
                    outcome: "passed",
                    evidence: &["intended-vs-observed"],
                    reason: None,
                    missing: None,
                    historical: false,
                },
            )
            .expect("record a passing judgement");
    }

    // A later commit changes the symbol the passing judgement depended on, so that
    // unit is stale at the pinned head. The SLO judgement is made at the new head,
    // so it is current and states why it does not apply.
    write(
        fixture.repo(),
        "src/api.ts",
        "import { helper } from './dependency';\nexport function target() { return helper() + 2; }\nexport function other() { return 2; }\n",
    );
    commit(fixture.repo(), "change the judged definition again");
    {
        let mut database = fixture.database();
        database
            .record_coverage(
                &fixture.candidate.id,
                "resilience/slo_compliance",
                &latest_commit(fixture.repo()),
                CoverageSubmission {
                    outcome: "not_applicable",
                    evidence: &["slo-definition"],
                    reason: Some("the repository declares no SLO"),
                    missing: None,
                    historical: false,
                },
            )
            .expect("record the SLO judgement at the pinned head");
    }

    let output = close(&fixture, true);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let report = envelope(&output);
    let coverage = report["data"]["coverage"]
        .as_array()
        .expect("the close report carries one row per check");
    assert_eq!(coverage.len(), 2, "both judged checks are reported");
    assert_eq!(
        coverage
            .iter()
            .map(|row| row["check"].as_str().expect("a check"))
            .collect::<Vec<_>>(),
        ["correctness/behavior_contract", "resilience/slo_compliance"],
        "the coverage section is in check order"
    );
    assert_eq!(
        keys(&coverage[0]),
        BTreeSet::from([
            "check",
            "check_version",
            "evidence",
            "judged_commit",
            "missing",
            "outcome",
            "reason",
            "stale_reason",
            "state",
        ])
    );
    assert_eq!(coverage[0]["outcome"], "passed");
    assert_eq!(coverage[0]["state"], "stale");
    assert!(
        coverage[0]["stale_reason"].as_str().is_some(),
        "a stale unit reports what moved: {}",
        coverage[0]
    );
    assert_eq!(
        coverage[0]["evidence"],
        serde_json::json!(["intended-vs-observed"])
    );
    assert_eq!(coverage[1]["outcome"], "not_applicable");
    assert_eq!(coverage[1]["state"], "current");
    assert_eq!(coverage[1]["reason"], "the repository declares no SLO");
    assert_eq!(coverage[1]["missing"], Value::Null);
    assert!(
        coverage.iter().all(
            |row| row["outcome"] != "passed" || row["check"] == "correctness/behavior_contract"
        ),
        "no non-pass outcome is written as a pass: {coverage:?}"
    );

    // The findings the close already reported are unchanged by the coverage section.
    assert_eq!(keys_of(&report, "unverified"), ["alpha", "beta"]);
    assert_eq!(
        keys_of(&report, "resolved_automatically"),
        ["delta", "gamma"]
    );
    let gamma = entry(&report, "resolved_automatically", "gamma");
    assert_eq!(
        gamma["evidence_ids"],
        serde_json::json!([format!("{}:src/api.ts", fixture.head)])
    );

    let human = close(&fixture, false);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(text.contains("coverage 2"), "{text}");
    assert!(
        text.contains("  correctness/behavior_contract passed stale"),
        "{text}"
    );
    assert!(
        text.contains("  resilience/slo_compliance not_applicable current"),
        "{text}"
    );
    assert!(
        text.contains("    reason the repository declares no SLO"),
        "{text}"
    );
    assert!(!text.contains("already recorded elsewhere 0"), "{text}");
    assert_eq!(seeded.side.id.len(), 36);
}

#[test]
fn a_candidate_without_findings_reports_empty_sections_and_exits_zero() {
    let fixture = empty_fixture();
    let output = close(&fixture, true);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let report = envelope(&output);
    assert_eq!(report["data"]["findings"]["pending"], serde_json::json!([]));
    assert_eq!(
        report["data"]["findings"]["resolved_automatically"],
        serde_json::json!([])
    );
    assert_eq!(
        report["data"]["findings"]["already_recorded_elsewhere"],
        serde_json::json!([])
    );
    assert_eq!(
        report["data"]["coverage"],
        serde_json::json!([]),
        "a candidate with nothing routed or judged reports no coverage"
    );
    assert_eq!(
        (
            report["data"]["findings"]["verification_complete"].clone(),
            report["data"]["findings"]["outstanding_verifications"].clone()
        ),
        (serde_json::json!(true), serde_json::json!(0)),
        "a candidate with no findings owes no verifier anything"
    );

    let human = close(&fixture, false);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for line in [
        "verification complete (0 outstanding)",
        "published 0",
        "resolved automatically 0",
        "already recorded elsewhere 0",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }
}

#[test]
fn closing_twice_neither_duplicates_nor_changes_the_report() {
    let fixture = fixture();
    seed(&fixture);
    let first = close(&fixture, true);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let database = fixture.database();
    let transitions_before = database
        .job_transitions(&fixture.job.id)
        .expect("read the transitions")
        .len();

    for _ in 0..2 {
        let repeated = close(&fixture, true);
        assert_eq!(repeated.status.code(), Some(0), "{}", stderr(&repeated));
        assert_eq!(
            envelope(&repeated)["data"],
            envelope(&first)["data"],
            "closing again reports exactly the stored finalization"
        );
    }

    // The branch selector finds the same closed record when no id is given.
    let by_branch = run(fixture.repo(), &["candidate", "close", "--json"]);
    assert_eq!(by_branch.status.code(), Some(0), "{}", stderr(&by_branch));
    assert_eq!(
        envelope(&by_branch)["data"],
        envelope(&first)["data"],
        "the branch selector reports the record it already closed"
    );

    let database = fixture.database();
    assert_eq!(
        database
            .job_transitions(&fixture.job.id)
            .expect("read the transitions")
            .len(),
        transitions_before,
        "a repeated close writes no transition"
    );
    assert_eq!(
        database.candidates().expect("list the candidates").len(),
        2,
        "a repeated close writes no candidate"
    );
}

#[test]
fn a_reconcile_after_close_is_refused_and_the_report_stays_final() {
    let fixture = fixture();
    let first = close_reason(&fixture, Some("finalizing"), true);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let first = envelope(&first);
    assert_eq!(first["data"]["findings"]["pending"], serde_json::json!([]));
    assert_eq!(
        first["data"]["findings"]["resolved_automatically"],
        serde_json::json!([])
    );

    // A create that would otherwise record a late finding is refused because the
    // candidate is closed, before the analysis gate would ever run.
    let late = reconcile(
        &fixture,
        &submission(vec![create_operation("late", &[&fixture.head])]),
    );
    assert_eq!(late.status.code(), Some(0), "{}", stderr(&late));
    assert!(!stdout(&late).contains(&fixture.token));
    let late = envelope(&late);
    assert_eq!(late["ok"], true);
    assert_eq!(late["data"]["counts"]["applied"], 0);
    assert_eq!(late["data"]["counts"]["refused"], 1);
    assert_eq!(late["data"]["operations"][0]["operation"], "create");
    assert_eq!(
        late["data"]["operations"][0]["rejection_reason"],
        "candidate_closed"
    );

    let transitions = run(
        fixture.repo(),
        &["job", "transitions", "--job", &fixture.job.id, "--json"],
    );
    assert_eq!(
        transitions.status.code(),
        Some(0),
        "{}",
        stderr(&transitions)
    );
    let transitions = envelope(&transitions);
    assert_eq!(
        transitions["data"]["transitions"]
            .as_array()
            .expect("transitions")
            .len(),
        1
    );
    assert_eq!(
        transitions["data"]["transitions"][0]["rejection_reason"],
        "candidate_closed"
    );
    assert_eq!(transitions["data"]["transitions"][0]["outcome"], "refused");

    let second = close_reason(&fixture, Some("finalizing"), true);
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    assert_eq!(
        envelope(&second)["data"],
        first["data"],
        "a late reconcile changes neither the report nor the closed findings"
    );
    assert_eq!(
        envelope(&second)["data"]["findings"]["pending"],
        serde_json::json!([]),
        "the late finding was never recorded"
    );
}

#[test]
fn a_repeat_close_with_a_different_reason_is_refused_by_id_and_branch() {
    let fixture = fixture();
    let first = close_reason(&fixture, Some("cancelled by operator"), true);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let first = envelope(&first);

    // The same reason and no reason are idempotent.
    for reason in [Some("cancelled by operator"), None] {
        let same = close_reason(&fixture, reason, true);
        assert_eq!(same.status.code(), Some(0), "{}", stderr(&same));
        assert_eq!(envelope(&same)["data"], first["data"]);
    }

    // A different reason is refused, names both reasons and writes nothing.
    let conflict = close_reason(&fixture, Some("review completed"), true);
    assert_eq!(conflict.status.code(), Some(5), "{}", stderr(&conflict));
    let message = stderr(&conflict);
    assert!(message.contains("cancelled by operator"), "{message}");
    assert!(message.contains("review completed"), "{message}");
    let body = envelope(&conflict);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "runtime_failure");
    assert_eq!(body["error"]["message"].as_str(), Some(message.trim_end()));

    let after = close_reason(&fixture, None, true);
    assert_eq!(after.status.code(), Some(0), "{}", stderr(&after));
    assert_eq!(
        envelope(&after)["data"],
        first["data"],
        "a refused repeat writes nothing"
    );

    // The branch selector applies the same rule.
    let branch_conflict = close_branch(&fixture, Some("review completed"), true);
    assert_eq!(
        branch_conflict.status.code(),
        Some(5),
        "{}",
        stderr(&branch_conflict)
    );
    let branch_message = stderr(&branch_conflict);
    assert!(
        branch_message.contains("cancelled by operator"),
        "{branch_message}"
    );
    assert!(
        branch_message.contains("review completed"),
        "{branch_message}"
    );

    let branch_same = close_branch(&fixture, Some("cancelled by operator"), true);
    assert_eq!(
        branch_same.status.code(),
        Some(0),
        "{}",
        stderr(&branch_same)
    );
    assert_eq!(envelope(&branch_same)["data"], first["data"]);
}

#[test]
fn a_local_unshown_key_that_matches_a_foreign_id_is_not_reported_elsewhere() {
    let fixture = fixture();
    let mut database = fixture.database();

    git(fixture.repo(), &["branch", "side", &fixture.base]);
    let side = database
        .open_candidate(
            fixture.repo(),
            &OpenCandidate {
                base: &fixture.base,
                branch: Some("side"),
                intent: None,
            },
        )
        .expect("open the side candidate");
    let foreign = record_finding(
        &mut database,
        &side.id,
        &fixture.head,
        "foreign-key",
        "open",
        "src/api.ts",
        "target",
    );
    // The local finding's own key is exactly the foreign finding's id, but its
    // scope is not part of this claim's change, so the claim never sees it.
    let local = record_finding(
        &mut database,
        &fixture.candidate.id,
        &fixture.head,
        &foreign.id,
        "resolved",
        "src/loose.ts",
        "loose",
    );
    database
        .record_analysis(&fixture.job.id, &fixture.token, &analysis_payload())
        .expect("record the analysis");
    let related = database
        .related_findings(fixture.repo(), &fixture.job.id, &fixture.token)
        .expect("read the related history");
    assert!(
        related
            .findings
            .iter()
            .any(|finding| finding.id == foreign.id),
        "the foreign finding is shown as context"
    );
    assert!(
        !related
            .findings
            .iter()
            .any(|finding| finding.id == local.id),
        "the local finding with the colliding key is not shown"
    );

    let refusal = database
        .reconcile(
            fixture.repo(),
            &fixture.job.id,
            &fixture.token,
            &submission(vec![create_operation(&foreign.id, &[&fixture.head])]),
        )
        .expect("a refusal is data");
    assert_eq!((refusal.applied, refusal.refused), (0, 1));
    assert_eq!(
        refusal.transitions[0].rejection_reason,
        Some(format!("duplicate_of:{}", foreign.id))
    );

    let output = close_reason(&fixture, Some("finalizing"), true);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let report = envelope(&output);
    assert_eq!(
        report["data"]["findings"]["already_recorded_elsewhere"],
        serde_json::json!([]),
        "a key that merely equals a foreign id is not a foreign finding"
    );
    let json = stdout(&output);
    assert!(!json.contains(&side.id), "{json}");
    assert!(!json.contains(&foreign.id), "{json}");

    let human = close_reason(&fixture, Some("finalizing"), false);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(!text.contains(&side.id), "{text}");
    assert!(!text.contains(&foreign.id), "{text}");
}
