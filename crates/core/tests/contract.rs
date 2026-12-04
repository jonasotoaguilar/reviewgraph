//! The native worker tool contracts: the role that holds each tool, the fields
//! it accepts, which of them are required and what it returns.
//!
//! Every expectation is read from the PRD's tool sections (FR-19, FR-20, FR-23,
//! FR-27) so a contract that drifts from them fails here instead of reaching a
//! worker session. Checking a document is native: nothing below starts a
//! process, reads a prompt or touches a store.

use reviewgraph_core::Error;
use reviewgraph_core::contract::{
    BLAST_LEVELS, CHECK_OUTCOMES, CONFIDENCES, Document, EXPLOITABILITY, Field, Kind, LENSES,
    REACHABILITY, RISK_LEVELS, SEVERITIES, TOOL_CONTRACTS, ToolContract, VERDICTS,
    VERIFICATION_DECISIONS, authorized_contract,
};

/// The contract for `tool`, read from the table the daemon and the CLI share.
fn contract_of(tool: &str) -> &'static ToolContract {
    TOOL_CONTRACTS
        .iter()
        .find(|contract| contract.tool() == tool)
        .unwrap_or_else(|| panic!("no contract for `{tool}`"))
}

/// What the CLI does: authorize the role, then check the document's shape.
fn check(role: &str, tool: &str, document: &Document<'_>) -> Result<(), Error> {
    authorized_contract(role, tool)?.validate(document)
}

/// Each contract's field names and which of them are required, in PRD order.
fn shape(fields: &[Field]) -> Vec<(&'static str, bool)> {
    fields
        .iter()
        .map(|field| (field.name(), field.is_required()))
        .collect()
}

fn kind_of(fields: &[Field], name: &str) -> Kind {
    fields
        .iter()
        .find(|field| field.name() == name)
        .unwrap_or_else(|| panic!("no field `{name}`"))
        .kind()
}

/// The fields of an object- or array-of-object-kind field.
fn object_fields<'a>(fields: &'a [Field], name: &str) -> &'a [Field] {
    match kind_of(fields, name) {
        Kind::Object(inner) | Kind::Objects(inner) => inner,
        other => panic!("field `{name}` is not an object: {other:?}"),
    }
}

fn roles_of(tool: &str) -> Vec<&'static str> {
    contract_of(tool).roles().map(|role| role.name()).collect()
}

#[test]
fn the_contracts_are_the_five_worker_tools() {
    assert_eq!(
        TOOL_CONTRACTS
            .iter()
            .map(|contract| contract.tool())
            .collect::<Vec<_>>(),
        [
            "rg_start",
            "rg_submit",
            "rg_analysis",
            "rg_related",
            "rg_verify_submit"
        ]
    );
    for tool in TOOL_CONTRACTS {
        assert!(
            !tool.result().is_empty(),
            "{} states its result",
            tool.tool()
        );
    }
}

#[test]
fn each_contract_is_held_by_the_roles_the_table_grants() {
    // The roles come from the existing allowlist table, never from a second
    // copy: `rg_submit` really is the reviewer's and the hunter's terminal tool.
    assert_eq!(roles_of("rg_start"), ["rg-router"]);
    assert_eq!(roles_of("rg_submit"), ["lens-reviewer", "rg-hunt"]);
    assert_eq!(roles_of("rg_analysis"), ["lens-reviewer"]);
    assert_eq!(roles_of("rg_related"), ["lens-reviewer"]);
    assert_eq!(roles_of("rg_verify_submit"), ["rg-verify"]);
}

#[test]
fn rg_start_matches_the_prd_plan() {
    let start = contract_of("rg_start");
    assert_eq!(
        shape(start.fields()),
        [
            ("candidate_id", true),
            ("commit", true),
            ("risk", true),
            ("reviews", true),
            ("skipped", false)
        ]
    );
    assert_eq!(kind_of(start.fields(), "commit"), Kind::Text);
    assert_eq!(kind_of(start.fields(), "risk"), Kind::Choice(RISK_LEVELS));
    assert_eq!(RISK_LEVELS, ["low", "medium", "high"]);
    assert_eq!(
        LENSES,
        [
            "security",
            "correctness",
            "resilience",
            "maintainability",
            "performance"
        ]
    );

    // One review entry: the lens, its check IDs, the focus and the reason.
    let review = object_fields(start.fields(), "reviews");
    assert_eq!(
        shape(review),
        [
            ("lens", true),
            ("checks", true),
            ("symbols", false),
            ("reason", false)
        ]
    );
    assert_eq!(kind_of(review, "lens"), Kind::Lens);
    assert_eq!(kind_of(review, "checks"), Kind::Texts);
    assert_eq!(kind_of(review, "symbols"), Kind::Texts);

    let skipped = object_fields(start.fields(), "skipped");
    assert_eq!(shape(skipped), [("lens", true), ("reason", true)]);
    assert_eq!(kind_of(skipped, "lens"), Kind::Lens);

    // FR-19 returns immediately; scheduling is daemon-owned.
    assert_eq!(start.result(), r#"{accepted, job_ids, status: "queued"}"#);
}

#[test]
fn rg_submit_matches_the_prd_result() {
    let submit = contract_of("rg_submit");
    assert_eq!(
        shape(submit.fields()),
        [
            ("verdict", true),
            ("job_id", false),
            ("commit", false),
            ("checks", false),
            ("findings", false),
            ("limitations", false)
        ]
    );
    assert_eq!(
        VERDICTS,
        [
            "passed",
            "findings",
            "not_applicable",
            "insufficient_context"
        ]
    );
    assert_eq!(kind_of(submit.fields(), "verdict"), Kind::Choice(VERDICTS));

    // A check-level outcome is one of the catalog's four outcomes.
    let checks = object_fields(submit.fields(), "checks");
    assert_eq!(
        shape(checks),
        [
            ("id", true),
            ("status", true),
            ("evidence_ids", false),
            ("reason", false)
        ]
    );
    assert_eq!(
        CHECK_OUTCOMES,
        ["passed", "failed", "not_applicable", "inconclusive"]
    );
    assert_eq!(kind_of(checks, "status"), Kind::Choice(CHECK_OUTCOMES));

    // The finding envelope of FR-20's sample, field for field.
    let finding = object_fields(submit.fields(), "findings");
    assert_eq!(
        shape(finding),
        [
            ("check_id", true),
            ("category", true),
            ("severity", true),
            ("confidence", true),
            ("symbol_id", true),
            ("path", true),
            ("line_start", true),
            ("line_end", true),
            ("title", true),
            ("evidence_ids", true),
            ("causal_explanation", true),
            ("suggestion", true),
            ("security", false)
        ]
    );
    assert_eq!(SEVERITIES, ["info", "low", "medium", "high", "critical"]);
    assert_eq!(CONFIDENCES, ["low", "medium", "high", "unknown"]);
    assert_eq!(kind_of(finding, "severity"), Kind::Choice(SEVERITIES));
    assert_eq!(kind_of(finding, "confidence"), Kind::Choice(CONFIDENCES));
    assert_eq!(kind_of(finding, "line_start"), Kind::LineNumber);
    assert_eq!(kind_of(finding, "line_end"), Kind::LineNumber);

    // The security payload of the same sample: source, sink, missing control.
    let security = object_fields(finding, "security");
    assert_eq!(
        shape(security),
        [
            ("cwe_ids", true),
            ("reachability", true),
            ("exploitability", true),
            ("blast_radius", true),
            ("source_control", true),
            ("sink_decision", true),
            ("missing_mitigation", true),
            ("path_status", false),
            ("preconditions", true)
        ]
    );
    assert_eq!(
        REACHABILITY,
        ["external", "internal", "local", "unreachable", "unknown"]
    );
    assert_eq!(
        EXPLOITABILITY,
        [
            "trivial",
            "moderate",
            "difficult",
            "theoretical",
            "unknown",
            "not_applicable"
        ]
    );
    assert_eq!(BLAST_LEVELS, ["low", "medium", "high", "unknown"]);
    assert_eq!(
        kind_of(security, "reachability"),
        Kind::Choice(REACHABILITY)
    );
    assert_eq!(
        kind_of(security, "exploitability"),
        Kind::Choice(EXPLOITABILITY)
    );
    let blast = object_fields(security, "blast_radius");
    // FR-22 asks for the impact evidence; the PRD fixes no names for it, so the
    // extras are accepted but never required.
    assert_eq!(
        shape(blast),
        [
            ("level", true),
            ("scope", true),
            ("rationale", false),
            ("downstream_symbols", false),
            ("boundaries", false),
            ("assets", false)
        ]
    );
    assert_eq!(kind_of(blast, "level"), Kind::Choice(BLAST_LEVELS));
    assert_eq!(
        shape(object_fields(security, "source_control")),
        [("evidence_ids", true)]
    );
    assert_eq!(
        shape(object_fields(security, "sink_decision")),
        [("evidence_ids", true)]
    );
    assert_eq!(
        shape(object_fields(security, "missing_mitigation")),
        [("description", true)]
    );
}

#[test]
fn rg_analysis_records_checks_and_findings() {
    // FR-27 step 1: the analysis names the checks it evaluated, their outcomes
    // and its own findings. The check and finding shapes are the reviewer's,
    // not a second copy of them.
    let analysis = contract_of("rg_analysis");
    assert_eq!(
        shape(analysis.fields()),
        [("checks", true), ("findings", false)]
    );
    let submit = contract_of("rg_submit");
    assert_eq!(
        object_fields(analysis.fields(), "checks"),
        object_fields(submit.fields(), "checks")
    );
    assert_eq!(
        object_fields(analysis.fields(), "findings"),
        object_fields(submit.fields(), "findings")
    );
}

#[test]
fn rg_related_takes_nothing_from_the_model() {
    // FR-27 step 2: the engine computes which findings intersect the commit,
    // so the model names no scope of its own.
    let related = contract_of("rg_related");
    assert!(related.fields().is_empty());
    assert!(related.result().contains("empty"));
}

#[test]
fn rg_verify_submit_matches_fr_23() {
    let verify = contract_of("rg_verify_submit");
    assert_eq!(
        shape(verify.fields()),
        [
            ("hypothesis_id", false),
            ("hypothesis_ids", false),
            ("decision", true),
            ("evidence_ids", false),
            ("preconditions", false),
            ("counterevidence", false),
            ("rationale", true)
        ]
    );
    assert_eq!(
        VERIFICATION_DECISIONS,
        ["confirmed", "rejected", "inconclusive"]
    );
    assert_eq!(
        kind_of(verify.fields(), "decision"),
        Kind::Choice(VERIFICATION_DECISIONS)
    );
    assert_eq!(kind_of(verify.fields(), "hypothesis_ids"), Kind::Texts);
    assert!(verify.result().contains("idempotent"));
}

#[test]
fn an_uncontracted_tool_is_refused() {
    let error = authorized_contract("rg-verify", "rg_evidence")
        .expect_err("this build contracts five tools");
    let Error::UnknownWorkerTool { tool, known } = &error else {
        panic!("unexpected refusal {error:?}");
    };
    assert_eq!(tool, "rg_evidence");
    assert_eq!(
        *known,
        vec![
            "rg_start",
            "rg_submit",
            "rg_analysis",
            "rg_related",
            "rg_verify_submit"
        ]
    );
    assert!(error.to_string().contains("rg_evidence"));
}

#[test]
fn the_role_is_checked_before_the_document() {
    let empty = Document::Object(Vec::new());
    // The reviewer's tool under the router's role: refused by the allowlist,
    // not by the document's shape.
    let error = check("rg-router", "rg_submit", &empty)
        .expect_err("the router may not submit a reviewer result");
    assert!(matches!(error, Error::ToolNotInRole { .. }), "{error:?}");
    // The verifier holds `rg_evidence`, so the role check passes and the
    // missing contract is what refuses it.
    let error =
        check("rg-verify", "rg_evidence", &empty).expect_err("no contract covers rg_evidence");
    assert!(
        matches!(error, Error::UnknownWorkerTool { .. }),
        "{error:?}"
    );
    // An unknown role is refused before either.
    let error = check("general-worker", "rg_start", &empty).expect_err("no such role");
    assert!(
        matches!(error, Error::UnknownWorkerRole { .. }),
        "{error:?}"
    );
}

#[test]
fn an_empty_plan_is_accepted() {
    // FR-19: no lens applying is a real routing answer.
    let plan = Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("commit", Document::Text("full-git-sha")),
        ("risk", Document::Text("low")),
        ("reviews", Document::Array(Vec::new())),
        (
            "skipped",
            Document::Array(vec![Document::Object(vec![
                ("lens", Document::Text("security")),
                ("reason", Document::Text("no lens applies")),
            ])]),
        ),
    ]);
    check("rg-router", "rg_start", &plan).expect("an empty plan is valid");
}

#[test]
fn a_document_is_refused_with_the_tool_and_the_field_named() {
    let missing = Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("risk", Document::Text("low")),
        ("reviews", Document::Array(Vec::new())),
    ]);
    let error =
        check("rg-router", "rg_start", &missing).expect_err("a plan without its commit is refused");
    let message = error.to_string();
    assert!(message.contains("rg_start"), "{message}");
    assert!(message.contains("commit"), "{message}");

    let extra = Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("commit", Document::Text("full-git-sha")),
        ("risk", Document::Text("low")),
        ("generation", Document::Number(4.0)),
        ("reviews", Document::Array(Vec::new())),
    ]);
    let error = check("rg-router", "rg_start", &extra)
        .expect_err("an unknown field is refused, not trimmed");
    assert!(error.to_string().contains("generation"), "{error}");
}

#[test]
fn a_nested_field_is_named_by_its_path() {
    let plan = Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("commit", Document::Text("full-git-sha")),
        ("risk", Document::Text("low")),
        (
            "reviews",
            Document::Array(vec![Document::Object(vec![
                ("lens", Document::Text("securty")),
                (
                    "checks",
                    Document::Array(vec![Document::Text("security/authorization")]),
                ),
            ])]),
        ),
    ]);
    let error = check("rg-router", "rg_start", &plan).expect_err("an unknown lens is refused");
    let message = error.to_string();
    assert!(message.contains("reviews[0].lens"), "{message}");
    for lens in LENSES {
        assert!(message.contains(lens), "`{message}` names {lens}");
    }
}

#[test]
fn rg_submit_refuses_an_unknown_verdict() {
    let document = Document::Object(vec![("verdict", Document::Text("looks_good"))]);
    let error = check("lens-reviewer", "rg_submit", &document)
        .expect_err("a verdict outside the four is refused");
    let message = error.to_string();
    assert!(message.contains("rg_submit"), "{message}");
    assert!(message.contains("verdict"), "{message}");
    for verdict in VERDICTS {
        assert!(message.contains(verdict), "`{message}` names {verdict}");
    }
}
