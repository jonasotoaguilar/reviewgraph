//! End-to-end behaviour of `reviewgraph coverage` against real Git
//! repositories: one current judgement per (candidate, check), its recorded
//! dependencies and the state derived from them.
//!
//! Nothing below starts a Pi session or calls a model; every expectation reads
//! the envelope the command printed.

use std::fs;
use std::path::Path;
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

/// A repository whose candidate is pinned at a change that modified one symbol.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: String,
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

    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let opened = envelope(&opened);
    let candidate = opened["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    assert_eq!(
        opened["data"]["candidate"]["head_commit"]
            .as_str()
            .expect("head commit"),
        head
    );
    Fixture {
        dir,
        candidate,
        head,
    }
}

fn record(fixture: &Fixture, check: &str, commit: &str, outcome: &str) -> Output {
    record_with(fixture, check, commit, outcome, &["intended-vs-observed"])
}

/// Record one judgement citing `evidence`, with any further arguments the
/// outcome's statement needs.
fn record_with(
    fixture: &Fixture,
    check: &str,
    commit: &str,
    outcome: &str,
    evidence: &[&str],
) -> Output {
    record_extra(fixture, check, commit, outcome, evidence, &[])
}

fn record_extra(
    fixture: &Fixture,
    check: &str,
    commit: &str,
    outcome: &str,
    evidence: &[&str],
    extra: &[&str],
) -> Output {
    let mut arguments = vec![
        "coverage",
        "record",
        "--candidate",
        &fixture.candidate,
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
    arguments.extend_from_slice(extra);
    arguments.push("--json");
    run(fixture.dir.path(), &arguments)
}

fn list(fixture: &Fixture) -> Value {
    let listed = run(
        fixture.dir.path(),
        &["coverage", "--candidate", &fixture.candidate, "--json"],
    );
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    envelope(&listed)
}

#[test]
fn records_a_judgement_and_lists_it_with_its_state_and_dependencies() {
    let fixture = fixture();
    let recorded = record_extra(
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "not_applicable",
        &["intended-vs-observed"],
        &["--reason", "the checked behavior is unchanged"],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    let recorded = envelope(&recorded);
    assert_eq!(recorded["ok"], true);
    assert_eq!(recorded["error"], Value::Null);
    let data = &recorded["data"];
    assert_eq!(data["candidate_id"], json!(fixture.candidate));
    assert_eq!(data["check"], "correctness/behavior_contract");
    assert_eq!(data["outcome"], "not_applicable");
    assert_eq!(data["judged_commit"], json!(fixture.head));
    assert_eq!(data["state"], "current");
    assert_eq!(data["duplicate"], false);
    assert_eq!(data["historical"], false);
    assert_eq!(data["evidence"], json!(["intended-vs-observed"]));
    assert_eq!(data["reason"], "the checked behavior is unchanged");
    assert_eq!(
        data["missing"],
        Value::Null,
        "a not_applicable submission states no gap"
    );
    assert_eq!(data["symbols"], json!(["lib.ts#value"]));
    assert_eq!(
        data["path_kinds"],
        json!([]),
        "a symbol-scoped check records no file kind"
    );
    assert_eq!(
        data["check_version"],
        json!(
            reviewgraph_core::catalog::get("correctness/behavior_contract")
                .expect("the record resolves")
                .version()
        ),
        "the unit carries the check's own version"
    );

    let listed = list(&fixture);
    let units = listed["data"]["units"]
        .as_array()
        .expect("the report carries its units");
    assert_eq!(units.len(), 1);
    for field in [
        "check",
        "outcome",
        "judged_commit",
        "check_version",
        "state",
        "stale_reason",
        "evidence",
        "reason",
        "missing",
        "symbols",
        "path_kinds",
        "recorded_at",
    ] {
        assert_eq!(
            units[0][field], data[field],
            "the list reports `{field}` the recorded unit holds"
        );
    }
    assert_eq!(listed["data"]["candidate_id"], json!(fixture.candidate));

    // The human report says the same thing without the envelope.
    let human = run(
        fixture.dir.path(),
        &["coverage", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(text.contains("correctness/behavior_contract"), "{text}");
    assert!(text.contains("not_applicable"), "{text}");
    assert!(text.contains("current"), "{text}");
    assert!(
        text.contains("reason the checked behavior is unchanged"),
        "the human report states why the check does not apply: {text}"
    );
    assert!(!text.contains("passed"), "{text}");
}

#[test]
fn refuses_an_unknown_outcome_as_invalid_usage() {
    let fixture = fixture();
    let refused = record(
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "approved",
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert!(
        stderr(&refused).contains("approved"),
        "{}",
        stderr(&refused)
    );
    let body = envelope(&refused);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    assert!(
        list(&fixture)["data"]["units"]
            .as_array()
            .expect("units")
            .is_empty(),
        "a refused outcome records nothing"
    );
}

#[test]
fn refuses_an_unknown_check_as_invalid_usage() {
    let fixture = fixture();
    let refused = record(&fixture, "correctness/not_a_check", &fixture.head, "passed");
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert_eq!(envelope(&refused)["error"]["kind"], "invalid_usage");
    assert!(
        stderr(&refused).contains("correctness/not_a_check"),
        "{}",
        stderr(&refused)
    );
}

#[test]
fn refuses_a_judgement_at_a_commit_that_is_not_the_pinned_head() {
    let fixture = fixture();
    write(
        fixture.dir.path(),
        "lib.ts",
        "export function value() { return 5; }\nexport function helper() { return 2; }\n",
    );
    let moved = commit(fixture.dir.path(), "change value again");

    let refused = record(
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert_eq!(envelope(&refused)["error"]["kind"], "invalid_usage");
    assert!(
        stderr(&refused).contains(&moved),
        "the refusal names the current head: {}",
        stderr(&refused)
    );

    // The caller that states the judgement is historical records it, and it
    // never becomes the current verdict.
    let historical = run(
        fixture.dir.path(),
        &[
            "coverage",
            "record",
            "--candidate",
            &fixture.candidate,
            "--check",
            "correctness/behavior_contract",
            "--outcome",
            "passed",
            "--commit",
            &fixture.head,
            "--evidence",
            "intended-vs-observed",
            "--historical",
            "--json",
        ],
    );
    assert_eq!(historical.status.code(), Some(0), "{}", stderr(&historical));
    let historical = envelope(&historical);
    assert_eq!(historical["data"]["historical"], true);
    assert_eq!(historical["data"]["state"], "unreviewed");
    assert!(
        list(&fixture)["data"]["units"]
            .as_array()
            .expect("units")
            .is_empty(),
        "a historical judgement is not a current unit"
    );
}

#[test]
fn an_unknown_candidate_is_a_runtime_failure() {
    let fixture = fixture();
    let refused = run(
        fixture.dir.path(),
        &["coverage", "--candidate", "not-a-candidate", "--json"],
    );
    assert_eq!(refused.status.code(), Some(5), "{}", stderr(&refused));
    assert_eq!(envelope(&refused)["error"]["kind"], "runtime_failure");
}

#[test]
fn the_list_needs_a_candidate() {
    let fixture = fixture();
    let refused = run(fixture.dir.path(), &["coverage", "--json"]);
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert_eq!(envelope(&refused)["error"]["kind"], "invalid_usage");
}

#[test]
fn a_stale_unit_reports_the_path_kind_and_the_files_that_moved_it() {
    let fixture = fixture();
    let recorded = record_with(
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "passed",
        &["test-source", "uncontrolled-inputs", "seeding-isolation"],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));

    // A fixture that appears after the judgement is a changed file of a kind the
    // check declares, whatever the tests do with it.
    write(fixture.dir.path(), "tests/fixtures/seed.txt", "seed\n");
    commit(fixture.dir.path(), "add a fixture");

    let listed = list(&fixture);
    let units = listed["data"]["units"].as_array().expect("units");
    assert_eq!(units.len(), 1);
    assert_eq!(units[0]["state"], "stale");
    let reason = units[0]["stale_reason"]
        .as_str()
        .expect("a stale unit reports why");
    assert!(
        reason.contains("kind `fixture`"),
        "the reason names the path kind: {reason}"
    );
    assert!(
        reason.contains("tests/fixtures/seed.txt"),
        "the reason names the file that moved: {reason}"
    );
}

#[test]
fn a_passed_judgement_without_evidence_is_refused_with_a_stable_reason() {
    let fixture = fixture();
    let refused = record_extra(
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &[],
        &[],
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert_eq!(envelope(&refused)["ok"], false);
    assert_eq!(envelope(&refused)["error"]["kind"], "invalid_usage");
    assert!(
        stderr(&refused).contains("missing_evidence"),
        "the refusal carries its stable reason: {}",
        stderr(&refused)
    );
    assert!(
        list(&fixture)["data"]["units"]
            .as_array()
            .expect("units")
            .is_empty(),
        "a refused pass writes no coverage"
    );
}

#[test]
fn evidence_that_names_nothing_is_refused_by_its_id() {
    let fixture = fixture();
    let refused = record_with(
        &fixture,
        "correctness/behavior_contract",
        &fixture.head,
        "passed",
        &["no-such-evidence"],
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert_eq!(envelope(&refused)["error"]["kind"], "invalid_usage");
    assert!(
        stderr(&refused).contains("evidence_not_found:no-such-evidence"),
        "the refusal names the id that resolves to nothing: {}",
        stderr(&refused)
    );
    assert!(
        list(&fixture)["data"]["units"]
            .as_array()
            .expect("units")
            .is_empty()
    );
}

#[test]
fn not_applicable_without_a_reason_is_refused() {
    let fixture = fixture();
    let refused = record_with(
        &fixture,
        "resilience/slo_compliance",
        &fixture.head,
        "not_applicable",
        &["slo-definition"],
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert_eq!(envelope(&refused)["error"]["kind"], "invalid_usage");
    assert!(
        stderr(&refused).contains("missing_reason"),
        "{}",
        stderr(&refused)
    );
    assert!(
        list(&fixture)["data"]["units"]
            .as_array()
            .expect("units")
            .is_empty()
    );
}

#[test]
fn inconclusive_without_what_is_missing_is_refused() {
    let fixture = fixture();
    let refused = record_with(
        &fixture,
        "correctness/test_determinism",
        &fixture.head,
        "inconclusive",
        &["test-source"],
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert_eq!(envelope(&refused)["error"]["kind"], "invalid_usage");
    assert!(
        stderr(&refused).contains("missing_gap"),
        "{}",
        stderr(&refused)
    );
    assert!(
        list(&fixture)["data"]["units"]
            .as_array()
            .expect("units")
            .is_empty()
    );
}

#[test]
fn neither_non_pass_outcome_reads_as_passed_in_the_reports() {
    let fixture = fixture();
    for (check, outcome, evidence, extra) in [
        (
            "resilience/slo_compliance",
            "not_applicable",
            "slo-definition",
            vec!["--reason", "no SLO is defined"],
        ),
        (
            "correctness/test_determinism",
            "inconclusive",
            "test-source",
            vec!["--missing", "the fixture seeds nothing"],
        ),
    ] {
        let recorded = record_extra(&fixture, check, &fixture.head, outcome, &[evidence], &extra);
        assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
        let data = envelope(&recorded);
        assert_eq!(data["data"]["outcome"], outcome);
        assert_eq!(data["data"]["state"], "current");
    }

    let listed = list(&fixture);
    let units = listed["data"]["units"].as_array().expect("units");
    let reported: Vec<(&str, &str)> = units
        .iter()
        .map(|unit| {
            (
                unit["check"].as_str().expect("a check"),
                unit["outcome"].as_str().expect("an outcome"),
            )
        })
        .collect();
    assert_eq!(
        reported,
        vec![
            ("correctness/test_determinism", "inconclusive"),
            ("resilience/slo_compliance", "not_applicable"),
        ],
        "both stay visible as themselves, never as a pass"
    );
    assert_eq!(units[0]["missing"], "the fixture seeds nothing");
    assert_eq!(units[1]["reason"], "no SLO is defined");

    let human = run(
        fixture.dir.path(),
        &["coverage", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(text.contains("missing the fixture seeds nothing"), "{text}");
    assert!(text.contains("reason no SLO is defined"), "{text}");
    assert!(
        !text.contains("passed"),
        "neither non-pass outcome is written as a pass: {text}"
    );
}

#[test]
fn a_shared_label_repeated_twice_cannot_supply_missing_evidence() {
    let fixture = fixture();
    for (check, missing) in [
        (
            "correctness/test_implementation_coupling",
            "assertions, production-symbols",
        ),
        (
            "correctness/test_determinism",
            "uncontrolled-inputs, seeding-isolation",
        ),
    ] {
        let output = record_with(
            &fixture,
            check,
            &fixture.head,
            "passed",
            &["test-source", "test-source"],
        );
        let message = format!(
            "coverage for `{check}` is refused: evidence_required_missing:{check}: missing {missing}"
        );
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(stderr(&output), format!("{message}\n"));
        assert_eq!(envelope(&output)["error"]["message"], message);
        assert_eq!(list(&fixture)["data"]["units"], serde_json::json!([]));
    }
}
