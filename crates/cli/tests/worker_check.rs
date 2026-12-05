//! End-to-end behaviour of `reviewgraph worker check`.
//!
//! The command is the caller-side half of FR-19, FR-20 and FR-27: it answers
//! whether a document one worker tool accepts really matches that tool's
//! contract, for the role that holds it. Every expectation here is read from
//! the PRD's tool examples, so a contract that drifts from them fails here.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

/// FR-19's illustrative `rg_start` plan, verbatim.
const ROUTER_PLAN: &str = r#"{
  "candidate_id": "candidate-uuid",
  "commit": "full-git-sha",
  "risk": "high",
  "reviews": [
    {
      "lens": "security",
      "checks": ["security/authorization", "security/session_security"],
      "symbols": ["symbol-id-1"],
      "reason": "Session ownership contract changed"
    },
    {
      "lens": "correctness",
      "checks": ["correctness/behavior_contract"],
      "symbols": ["symbol-id-1"],
      "reason": "Refresh behavior changed"
    }
  ],
  "skipped": [{"lens": "maintainability", "reason": "No structural maintainability impact identified"}]
}"#;

/// FR-20's illustrative `rg_submit` result, verbatim.
const REVIEWER_RESULT: &str = r#"{
  "verdict": "findings",
  "checks": [
    {
      "id": "check-id-1",
      "status": "failed",
      "evidence_ids": ["source-fragment-7", "edge-3"],
      "reason": "Ownership is not validated before access"
    },
    {
      "id": "check-id-2",
      "status": "passed",
      "evidence_ids": ["source-fragment-9"],
      "reason": "Parameterized query on reviewed path"
    }
  ],
  "findings": [
    {
      "check_id": "check-id-1",
      "category": "authorization",
      "severity": "high",
      "confidence": "high",
      "symbol_id": "symbol-id-1",
      "path": "src/auth/session.ts",
      "line_start": 84,
      "line_end": 88,
      "title": "Missing session ownership validation",
      "evidence_ids": ["source-fragment-7", "edge-3"],
      "causal_explanation": "The caller can select a session before the ownership check.",
      "suggestion": "Validate resource ownership before the operation.",
      "security": {
        "cwe_ids": ["CWE-862"],
        "reachability": "external",
        "exploitability": "moderate",
        "blast_radius": {"level": "medium", "scope": "affected session resources"},
        "source_control": {"evidence_ids": ["source-fragment-7"]},
        "sink_decision": {"evidence_ids": ["edge-3"]},
        "missing_mitigation": {"description": "Ownership guard absent on reviewed path"},
        "path_status": "inferred",
        "preconditions": ["authenticated caller", "reachable session operation"]
      }
    }
  ],
  "limitations": []
}"#;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
}

fn document(dir: &Path, contents: &str) -> PathBuf {
    let path = dir.join("document.json");
    fs::write(&path, contents).expect("write the document");
    path
}

fn check(dir: &Path, args: &[&str]) -> Output {
    binary()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("reviewgraph binary runs")
}

fn check_stdin(dir: &Path, args: &[&str], contents: &str) -> Output {
    let mut child = binary()
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("reviewgraph binary runs");
    child
        .stdin
        .as_mut()
        .expect("stdin is piped")
        .write_all(contents.as_bytes())
        .expect("write the document to stdin");
    child.wait_with_output().expect("read the command result")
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

/// Accept the document, asserting the accepted envelope names its contract.
fn accepted(output: &Output, tool: &str, role: &str) {
    assert_eq!(output.status.code(), Some(0), "{}", stderr(output));
    assert_eq!(stderr(output), "");
    let envelope = envelope(output);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["error"], Value::Null);
    assert_eq!(envelope["data"]["tool"], tool);
    assert_eq!(envelope["data"]["role"], role);
    assert!(
        !envelope["data"]["result"]
            .as_str()
            .expect("the contract reports what the tool returns")
            .is_empty(),
        "the accepted report states the tool's result"
    );
}

/// Refuse the document as invalid usage, naming the tool and `field`.
fn refused(output: &Output, tool: &str, field: &str) {
    assert_eq!(
        output.status.code(),
        Some(2),
        "a refused document is invalid usage, never a runtime failure: {}",
        stderr(output)
    );
    let envelope = envelope(output);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["kind"], "invalid_usage");
    let message = envelope["error"]["message"]
        .as_str()
        .expect("the refusal has a message");
    assert!(message.contains(tool), "`{message}` names the tool {tool}");
    assert!(
        message.contains(field),
        "`{message}` names the field {field}"
    );
    assert!(
        stderr(output).contains(message),
        "stderr repeats the refusal: {}",
        stderr(output)
    );
}

#[test]
fn the_prd_router_plan_is_valid() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(dir.path(), ROUTER_PLAN);
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    accepted(&output, "rg_start", "rg-router");
    assert_eq!(
        envelope(&output)["data"]["result"],
        r#"{accepted, job_ids, status: "queued"}"#
    );
}

#[test]
fn an_empty_plan_with_its_justification_is_valid() {
    // FR-19: if no lens applies the router submits an empty `reviews` array
    // with justification; the engine records the decision separately from
    // coverage, so an empty plan is a real answer, not a missing one.
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(
        dir.path(),
        r#"{
          "candidate_id": "candidate-uuid",
          "commit": "full-git-sha",
          "risk": "low",
          "reviews": [],
          "skipped": [{"lens": "security", "reason": "No security-relevant behavior changed"}]
        }"#,
    );
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    accepted(&output, "rg_start", "rg-router");
}

#[test]
fn the_prd_reviewer_result_is_valid() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(dir.path(), REVIEWER_RESULT);
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_submit",
            "--role",
            "lens-reviewer",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    accepted(&output, "rg_submit", "lens-reviewer");
}

#[test]
fn the_analysis_and_its_history_query_are_valid() {
    // FR-27: the analysis records the checks the reviewer evaluated; the
    // related query takes nothing from the model because the engine selects
    // the findings.
    let dir = tempfile::tempdir().expect("create scratch directory");
    let analysis = document(
        dir.path(),
        r#"{
          "checks": [
            {"id": "check-id-1", "status": "failed", "evidence_ids": ["source-fragment-7"]}
          ],
          "findings": [
            {
              "check_id": "check-id-1",
              "category": "authorization",
              "severity": "high",
              "confidence": "medium",
              "symbol_id": "symbol-id-1",
              "path": "src/auth/session.ts",
              "line_start": 84,
              "line_end": 88,
              "title": "Missing session ownership validation",
              "evidence_ids": ["source-fragment-7"],
              "causal_explanation": "The caller can select a session before the ownership check.",
              "suggestion": "Validate resource ownership before the operation."
            }
          ]
        }"#,
    );
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_analysis",
            "--role",
            "lens-reviewer",
            "--document",
            analysis.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );
    accepted(&output, "rg_analysis", "lens-reviewer");

    let related = document(dir.path(), "{}");
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_related",
            "--role",
            "lens-reviewer",
            "--document",
            related.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );
    accepted(&output, "rg_related", "lens-reviewer");
}

#[test]
fn the_verifier_decision_is_valid() {
    // FR-23: the decision, the evidence it rests on, the counterevidence and
    // the rationale are the verifier's whole submission.
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(
        dir.path(),
        r#"{
          "hypothesis_id": "hypothesis-uuid",
          "decision": "rejected",
          "evidence_ids": ["source-fragment-7", "guard-2"],
          "preconditions": ["authenticated caller"],
          "counterevidence": ["A resource-scoped query already enforces ownership"],
          "rationale": "The sink is a scoped read, so the claimed missing guard does not apply."
        }"#,
    );
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_verify_submit",
            "--job",
            "verify",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    accepted(&output, "rg_verify_submit", "rg-verify");
}

#[test]
fn a_missing_commit_is_refused_with_the_field_named() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(
        dir.path(),
        r#"{"candidate_id": "candidate-uuid", "risk": "low", "reviews": []}"#,
    );
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_start", "commit");
}

#[test]
fn an_unknown_lens_is_refused_with_the_field_named() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(
        dir.path(),
        r#"{
          "candidate_id": "candidate-uuid",
          "commit": "full-git-sha",
          "risk": "high",
          "reviews": [{"lens": "securty", "checks": ["security/authorization"]}]
        }"#,
    );
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_start", "reviews[0].lens");
}

#[test]
fn an_extra_field_is_refused_rather_than_trimmed() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(
        dir.path(),
        r#"{
          "candidate_id": "candidate-uuid",
          "commit": "full-git-sha",
          "risk": "high",
          "generation": 4,
          "reviews": []
        }"#,
    );
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_start", "generation");
}

#[test]
fn rg_submit_requires_a_verdict() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(dir.path(), r#"{"checks": [], "findings": []}"#);
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_submit",
            "--role",
            "lens-reviewer",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_submit", "verdict");
}

#[test]
fn an_unknown_verdict_is_refused() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(dir.path(), r#"{"verdict": "looks_good"}"#);
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_submit",
            "--role",
            "lens-reviewer",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_submit", "verdict");
    let message = envelope(&output)["error"]["message"]
        .as_str()
        .expect("the refusal has a message")
        .to_owned();
    // The refusal states the permitted terminal verdicts, not just the bad one.
    for verdict in [
        "passed",
        "findings",
        "not_applicable",
        "insufficient_context",
    ] {
        assert!(message.contains(verdict), "`{message}` names {verdict}");
    }
}

#[test]
fn a_wrong_type_is_refused_with_the_field_named() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(
        dir.path(),
        r#"{
          "verdict": "findings",
          "findings": [
            {
              "check_id": "check-id-1",
              "category": "authorization",
              "severity": "high",
              "confidence": "high",
              "symbol_id": "symbol-id-1",
              "path": "src/auth/session.ts",
              "line_start": "84",
              "line_end": 88,
              "title": "Missing session ownership validation",
              "evidence_ids": ["source-fragment-7"],
              "causal_explanation": "The caller can select a session first.",
              "suggestion": "Validate ownership before the operation."
            }
          ]
        }"#,
    );
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_submit",
            "--role",
            "lens-reviewer",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_submit", "findings[0].line_start");
}

#[test]
fn an_empty_identifier_is_refused() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(
        dir.path(),
        r#"{"candidate_id": "candidate-uuid", "commit": "", "risk": "low", "reviews": []}"#,
    );
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_start", "commit");
}

#[test]
fn rg_related_refuses_a_field_it_does_not_accept() {
    // The engine selects related findings from the graph, so the model names
    // no scope of its own.
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(dir.path(), r#"{"scope": "src/auth"}"#);
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_related",
            "--role",
            "lens-reviewer",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_related", "scope");
}

#[test]
fn every_tool_refuses_a_role_that_does_not_hold_it() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    // Each pair is a real contract checked against a role that lacks the tool.
    for (tool, role) in [
        ("rg_start", "lens-reviewer"),
        ("rg_submit", "rg-router"),
        ("rg_analysis", "rg-verify"),
        ("rg_related", "rg-hunt"),
        ("rg_verify_submit", "lens-reviewer"),
    ] {
        let path = document(dir.path(), "{}");
        let output = check(
            dir.path(),
            &[
                "worker",
                "check",
                "--tool",
                tool,
                "--role",
                role,
                "--document",
                path.to_str().expect("the path is UTF-8"),
                "--json",
            ],
        );

        // The role is refused before the document's shape is looked at, so an
        // empty document cannot reach validation under the wrong role.
        refused(&output, tool, role);
    }
}

#[test]
fn an_unknown_role_or_job_kind_is_refused() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(dir.path(), "{}");
    for (flag, name) in [("--role", "general-worker"), ("--job", "mystery")] {
        let output = check(
            dir.path(),
            &[
                "worker",
                "check",
                "--tool",
                "rg_start",
                flag,
                name,
                "--document",
                path.to_str().expect("the path is UTF-8"),
                "--json",
            ],
        );

        refused(&output, name, name);
        assert_eq!(envelope(&output)["error"]["kind"], "invalid_usage");
    }
}

#[test]
fn an_uncontracted_tool_is_refused() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(dir.path(), "{}");
    // The role holds `rg_evidence`, but this build defines no contract for it.
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_evidence",
            "--role",
            "rg-verify",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_evidence", "rg_verify_submit");
}

#[test]
fn the_document_can_come_from_stdin() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let output = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--json",
        ],
        ROUTER_PLAN,
    );

    accepted(&output, "rg_start", "rg-router");
}

#[test]
fn a_malformed_document_is_invalid_usage_not_a_runtime_failure() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(dir.path(), "{\"candidate_id\": ");
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_start", "JSON");
}

#[test]
fn a_document_that_is_not_an_object_is_refused() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(dir.path(), "[]");
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_related",
            "--role",
            "lens-reviewer",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ],
    );

    refused(&output, "rg_related", "object");
}

#[test]
fn checking_writes_no_store_and_spawns_no_process() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let empty_path = tempfile::tempdir().expect("create an empty executable path");
    let path = document(dir.path(), ROUTER_PLAN);
    let output = binary()
        .current_dir(dir.path())
        .env("PATH", empty_path.path())
        .args([
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--document",
            path.to_str().expect("the path is UTF-8"),
            "--json",
        ])
        .output()
        .expect("reviewgraph binary runs");

    accepted(&output, "rg_start", "rg-router");
    assert!(!dir.path().join(".git").exists());
    assert!(!dir.path().join(".git/reviewgraph").exists());
}

#[test]
fn the_human_report_states_the_contract() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let path = document(dir.path(), ROUTER_PLAN);
    let output = check(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--document",
            path.to_str().expect("the path is UTF-8"),
        ],
    );

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let human = stdout(&output);
    assert!(
        human.contains("worker rg_start valid for role rg-router"),
        "{human}"
    );
    assert!(
        human.contains(r#"result {accepted, job_ids, status: "queued"}"#),
        "{human}"
    );
}

#[test]
fn worker_roles_still_reports_the_allowlists() {
    // `worker check` extends the same subcommand tree; the existing report is
    // unchanged by it.
    let dir = tempfile::tempdir().expect("create scratch directory");
    let output = check(dir.path(), &["worker", "roles", "--json"]);

    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let roles = envelope(&output)["data"]["roles"]
        .as_array()
        .expect("the report lists the roles")
        .clone();
    let listed = roles
        .iter()
        .map(|role| {
            (
                role["role"].as_str().expect("a role name").to_owned(),
                role["tools"]
                    .as_array()
                    .expect("a role lists its tools")
                    .iter()
                    .map(|tool| tool.as_str().expect("a tool name").to_owned())
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        listed[0],
        ("rg-router".to_owned(), vec!["rg_start".to_owned()])
    );
    assert_eq!(
        listed[1],
        (
            "lens-reviewer".to_owned(),
            vec![
                "rg_analysis".to_owned(),
                "rg_related".to_owned(),
                "rg_submit".to_owned()
            ]
        )
    );
    assert_eq!(listed.len(), 5);
}

#[test]
fn a_repeated_key_is_refused_instead_of_keeping_the_last_value() {
    // Two readers of the same document must not disagree about what was sent.
    let dir = tempfile::tempdir().expect("scratch directory");
    let output = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--json",
        ],
        &ROUTER_PLAN.replacen(
            r#""risk": "high""#,
            r#""risk": "invalid", "risk": "high""#,
            1,
        ),
    );
    assert_eq!(output.status.code(), Some(2), "{}", stdout(&output));
    assert!(stderr(&output).contains("repeats the key `risk`"));
}

#[test]
fn a_router_that_selects_no_lens_must_say_why() {
    let dir = tempfile::tempdir().expect("scratch directory");
    let unjustified = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--json",
        ],
        r#"{"candidate_id":"candidate-uuid","commit":"full-git-sha","risk":"low","reviews":[]}"#,
    );
    refused(&unjustified, "rg_start", "reviews");

    let justified = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--json",
        ],
        r#"{"candidate_id":"candidate-uuid","commit":"full-git-sha","risk":"low","reviews":[],
            "skipped":[{"lens":"security","reason":"no lens applies"}]}"#,
    );
    accepted(&justified, "rg_start", "rg-router");
}

#[test]
fn a_findings_verdict_needs_findings() {
    let dir = tempfile::tempdir().expect("scratch directory");
    let output = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_submit",
            "--job",
            "review",
            "--json",
        ],
        r#"{"verdict":"findings"}"#,
    );
    refused(&output, "rg_submit", "findings");
}

#[test]
fn a_lens_may_be_named_by_its_profile_spelling() {
    // FR-19's wire sample uses the short name; the profile files carry `rg-`.
    let dir = tempfile::tempdir().expect("scratch directory");
    let aliased = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--json",
        ],
        r#"{"candidate_id":"candidate-uuid","commit":"full-git-sha","risk":"low",
            "reviews":[{"lens":"rg-security","checks":["security/authorization"]}]}"#,
    );
    accepted(&aliased, "rg_start", "rg-router");

    let unknown = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_start",
            "--role",
            "rg-router",
            "--json",
        ],
        r#"{"candidate_id":"candidate-uuid","commit":"full-git-sha","risk":"low",
            "reviews":[{"lens":"acme/accessibility","checks":["x"]}]}"#,
    );
    refused(&unknown, "rg_start", "reviews[0].lens");
}

#[test]
fn a_verifier_target_must_be_unambiguous() {
    let dir = tempfile::tempdir().expect("scratch directory");
    for payload in [
        r#"{"decision":"inconclusive","rationale":"Incomplete evidence","hypothesis_id":"h1","hypothesis_ids":["h2"]}"#,
        r#"{"decision":"inconclusive","rationale":"Incomplete evidence","hypothesis_ids":[]}"#,
    ] {
        let output = check_stdin(
            dir.path(),
            &[
                "worker",
                "check",
                "--tool",
                "rg_verify_submit",
                "--job",
                "verify",
                "--json",
            ],
            payload,
        );
        refused(&output, "rg_verify_submit", "hypothesis_ids");
    }

    let batch = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_verify_submit",
            "--job",
            "verify",
            "--json",
        ],
        r#"{"decision":"confirmed","rationale":"Guard holds","hypothesis_ids":["h1","h2"]}"#,
    );
    accepted(&batch, "rg_verify_submit", "rg-verify");
}

#[test]
fn a_reviewer_result_may_carry_reconciliation_operations() {
    // FR-27 step 3: the proposals travel in the reviewer's `rg_submit`, alongside
    // the findings it produced itself. A create states its finding; every other
    // operation names its target and echoes the fingerprint it was shown.
    let dir = tempfile::tempdir().expect("scratch directory");
    let output = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_submit",
            "--job",
            "review",
            "--json",
        ],
        r#"{
          "verdict": "passed",
          "operations": [
            {
              "operation": "create",
              "deduplication_key": "missing-ownership-check",
              "check_id": "check-id-1",
              "category": "authorization",
              "severity": "high",
              "confidence": "high",
              "symbol_id": "target",
              "path": "src/api.ts",
              "line_start": 1,
              "line_end": 2,
              "title": "Missing ownership check",
              "evidence_ids": ["evidence-1"],
              "causal_explanation": "The sink runs first",
              "suggestion": "Validate ownership"
            },
            {
              "operation": "enrich",
              "finding": "missing-ownership-check",
              "fingerprint": "fingerprint",
              "evidence_ids": ["evidence-2"],
              "reason": "the sink is reachable twice",
              "detail": "the second call skips the guard",
              "symbols": ["src/api.ts#target"],
              "impact": "external callers only"
            },
            {"operation": "retain", "finding": "f1", "fingerprint": "fingerprint"},
            {"operation": "resolve", "finding": "f2", "fingerprint": "fingerprint",
             "evidence_ids": ["evidence-3"], "reason": "the guard is in place"},
            {"operation": "obsolete", "finding": "f3", "fingerprint": "fingerprint",
             "evidence_ids": ["evidence-4"], "reason": "the path is gone"},
            {"operation": "reopen", "finding": "f4", "fingerprint": "fingerprint",
             "evidence_ids": ["evidence-5"]},
            {"operation": "inconclusive", "finding": "f5", "fingerprint": "fingerprint",
             "reason": "the runtime evidence is missing"}
          ]
        }"#,
    );

    accepted(&output, "rg_submit", "lens-reviewer");
}

#[test]
fn an_operation_outside_the_seven_is_refused() {
    let dir = tempfile::tempdir().expect("scratch directory");
    let output = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_submit",
            "--role",
            "lens-reviewer",
            "--json",
        ],
        r#"{"verdict":"passed","operations":[{"operation":"supersede",
            "finding":"f","fingerprint":"fingerprint"}]}"#,
    );

    refused(&output, "rg_submit", "operations[0].operation");
    let message = envelope(&output)["error"]["message"]
        .as_str()
        .expect("the refusal has a message")
        .to_owned();
    // The refusal states the seven operations, not just the bad one.
    for operation in [
        "create",
        "retain",
        "enrich",
        "resolve",
        "obsolete",
        "reopen",
        "inconclusive",
    ] {
        assert!(message.contains(operation), "`{message}` names {operation}");
    }
}

#[test]
fn an_operation_that_names_no_target_or_fingerprint_is_refused() {
    // A proposal the daemon cannot check against one finding is not a request it
    // could keep, so the contract refuses it instead of guessing.
    let dir = tempfile::tempdir().expect("scratch directory");
    for document in [
        r#"{"verdict":"passed","operations":[{"operation":"retain","fingerprint":"fingerprint"}]}"#,
        r#"{"verdict":"passed","operations":[{"operation":"retain","finding":"f"}]}"#,
        r#"{"verdict":"passed","operations":[{"operation":"retain","finding":"f",
            "fingerprint":"fingerprint","title":"a title that goes nowhere"}]}"#,
    ] {
        let output = check_stdin(
            dir.path(),
            &[
                "worker",
                "check",
                "--tool",
                "rg_submit",
                "--role",
                "lens-reviewer",
                "--json",
            ],
            document,
        );
        assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
        assert_eq!(envelope(&output)["error"]["kind"], "invalid_usage");
    }
}

#[test]
fn two_operations_for_one_finding_are_refused_by_name() {
    let dir = tempfile::tempdir().expect("scratch directory");
    let output = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_submit",
            "--role",
            "lens-reviewer",
            "--json",
        ],
        r#"{"verdict":"passed","operations":[
            {"operation":"retain","finding":"shared-key","fingerprint":"fingerprint"},
            {"operation":"enrich","finding":"shared-key","fingerprint":"fingerprint",
             "evidence_ids":["evidence-1"],"reason":"more evidence"}
        ]}"#,
    );
    refused(&output, "rg_submit", "shared-key");
}

#[test]
fn enrichment_fields_belong_to_enrich_alone() {
    let dir = tempfile::tempdir().expect("scratch directory");
    for field in ["detail", "symbols", "impact"] {
        let document = format!(
            r#"{{"verdict":"passed","operations":[
                {{"operation":"retain","finding":"f","fingerprint":"fingerprint",
                  "{field}":"value"}}]}}"#
        );
        let output = check_stdin(
            dir.path(),
            &[
                "worker",
                "check",
                "--tool",
                "rg_submit",
                "--role",
                "lens-reviewer",
                "--json",
            ],
            &document,
        );
        refused(&output, "rg_submit", field);
    }

    // A symbol scope the store could not intersect is refused too.
    let output = check_stdin(
        dir.path(),
        &[
            "worker",
            "check",
            "--tool",
            "rg_submit",
            "--role",
            "lens-reviewer",
            "--json",
        ],
        r#"{"verdict":"passed","operations":[{"operation":"enrich","finding":"f",
            "fingerprint":"fingerprint","symbols":["src/api.ts"]}]}"#,
    );
    refused(&output, "rg_submit", "symbols");
}
