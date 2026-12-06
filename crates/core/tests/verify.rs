//! FR-23's verifier document, as the engine reads it before the store judges it.
//!
//! These fixtures need no repository: the contract decides the shape, and this
//! module only adds the "neither target" case and the typed decision.

use reviewgraph_core::catalog;
use reviewgraph_core::contract::Document;
use reviewgraph_core::verify::{
    DECISIONS, Decision, RUNTIME_UNSUPPORTED_REASON, runtime_submission, verification_payload,
    verifier_prompt,
};

fn document<'a>(
    hypotheses: Option<&'a str>,
    batch: Option<Vec<&'a str>>,
    decision: &'a str,
    evidence: Vec<&'a str>,
    counterevidence: Vec<&'a str>,
    rationale: &'a str,
) -> Document<'a> {
    let mut fields = Vec::new();
    if let Some(hypothesis) = hypotheses {
        fields.push(("hypothesis_id", Document::Text(hypothesis)));
    }
    if let Some(batch) = batch {
        fields.push((
            "hypothesis_ids",
            Document::Array(batch.into_iter().map(Document::Text).collect()),
        ));
    }
    fields.push(("decision", Document::Text(decision)));
    if !evidence.is_empty() {
        fields.push((
            "evidence_ids",
            Document::Array(evidence.into_iter().map(Document::Text).collect()),
        ));
    }
    if !counterevidence.is_empty() {
        fields.push((
            "counterevidence",
            Document::Array(counterevidence.into_iter().map(Document::Text).collect()),
        ));
    }
    fields.push(("rationale", Document::Text(rationale)));
    Document::Object(fields)
}

#[test]
fn a_single_hypothesis_document_parses_into_its_decision_and_citations() {
    let submission = verification_payload(&document(
        Some("finding-a"),
        None,
        "confirmed",
        vec!["a1b2c3d:src/api.ts"],
        vec![],
        "the guard is present",
    ))
    .expect("the contract accepts the document");
    assert_eq!(submission.hypotheses, ["finding-a"]);
    assert_eq!(submission.decision, Decision::Confirmed);
    assert_eq!(submission.evidence_ids, ["a1b2c3d:src/api.ts"]);
    assert!(submission.counterevidence.is_empty());
    assert!(submission.preconditions.is_empty());
    assert_eq!(submission.rationale, "the guard is present");
}

#[test]
fn a_batch_keeps_its_order_and_its_counterevidence() {
    let submission = verification_payload(&document(
        None,
        Some(vec!["finding-a", "finding-b", "finding-c"]),
        "rejected",
        vec![],
        vec!["a1b2c3d:src/middleware.ts"],
        "the middleware enforces ownership",
    ))
    .expect("the contract accepts the batch");
    assert_eq!(
        submission.hypotheses,
        ["finding-a", "finding-b", "finding-c"]
    );
    assert_eq!(submission.decision, Decision::Rejected);
    assert_eq!(submission.counterevidence, ["a1b2c3d:src/middleware.ts"]);
}

#[test]
fn a_document_naming_neither_target_is_refused() {
    let refused = verification_payload(&document(
        None,
        None,
        "confirmed",
        vec!["identity-paths"],
        vec![],
        "because",
    ))
    .expect_err("a decision with no hypothesis names nothing");
    assert!(
        refused.to_string().contains("names no hypothesis"),
        "{refused}"
    );
}

#[test]
fn the_contract_refuses_both_targets_and_an_empty_batch() {
    let both = verification_payload(&document(
        Some("finding-a"),
        Some(vec!["finding-a"]),
        "confirmed",
        vec!["identity-paths"],
        vec![],
        "because",
    ))
    .expect_err("one decision names one hypothesis or a batch");
    assert!(both.to_string().contains("must not be combined"), "{both}");

    let empty = verification_payload(&document(
        None,
        Some(Vec::new()),
        "confirmed",
        vec!["identity-paths"],
        vec![],
        "because",
    ))
    .expect_err("an empty batch names no hypothesis");
    assert!(empty.to_string().contains("is empty"), "{empty}");
}

#[test]
fn a_batch_naming_one_hypothesis_twice_is_refused() {
    let refused = verification_payload(&document(
        None,
        Some(vec!["finding-a", "finding-b", "finding-a"]),
        "confirmed",
        vec!["identity-paths"],
        vec![],
        "because",
    ))
    .expect_err("a batch names each hypothesis once");
    let message = refused.to_string();
    assert!(message.contains("duplicate_hypothesis"), "{message}");
    assert!(message.contains("finding-a"), "{message}");
}

#[test]
fn a_runtime_decision_is_refused_with_the_reason_d6_states() {
    for decision in ["runtime_confirmed", "runtime_refuted"] {
        let refused = verification_payload(&document(
            Some("finding-a"),
            None,
            decision,
            vec!["identity-paths"],
            vec![],
            "because",
        ))
        .expect_err("runtime outcomes are not submissions W7 can write");
        let message = refused.to_string();
        assert!(message.contains("D6"), "{message}");
        assert!(
            !DECISIONS.contains(&decision),
            "and not a contract decision"
        );
    }
}

#[test]
fn a_runtime_request_is_an_inconclusive_submission_with_the_no_backend_reason() {
    // S12, D6 and AC-29: a runtime request is answered with the one reason this
    // build can honestly give, and that answer decides nothing about the claim.
    let submission = runtime_submission(vec!["finding-a".to_owned(), "finding-b".to_owned()]);
    assert_eq!(submission.hypotheses, ["finding-a", "finding-b"]);
    assert_eq!(
        submission.decision,
        Decision::Inconclusive,
        "no isolation backend means the hypothesis is undecided, not confirmed"
    );
    assert_eq!(submission.rationale, RUNTIME_UNSUPPORTED_REASON);
    assert!(
        submission.evidence_ids.is_empty(),
        "a request cites nothing: nothing was executed to cite"
    );
    assert!(submission.counterevidence.is_empty());
    assert!(submission.preconditions.is_empty());

    // The reason is a stable constant, spelled here by name: every report and
    // every run row carries this one text.
    assert_eq!(
        RUNTIME_UNSUPPORTED_REASON,
        "runtime_requested: no tested isolation backend is configured, so runtime verification is unsupported and answered inconclusive; nothing was executed and no result is inferred"
    );
}

#[test]
fn a_decision_round_trips_through_its_stable_name() {
    for decision in [
        Decision::Confirmed,
        Decision::Rejected,
        Decision::Inconclusive,
    ] {
        assert_eq!(Decision::from_name(decision.name()), Some(decision));
    }
    assert_eq!(Decision::from_name("runtime_confirmed"), None);
    assert_eq!(Decision::from_name("approved"), None);
}

#[test]
fn the_verifier_prompt_states_what_it_receives_what_it_looks_for_and_what_it_decides() {
    // S13 and FR-23: the verifier is a fresh session that receives the hypothesis
    // and its evidence, and the prompt says so instead of leaving it to convention.
    let prompt = verifier_prompt().expect("the verifier prompt derives");
    assert_eq!(
        prompt.role, "rg-verify",
        "the role comes from the job table"
    );
    assert_eq!(prompt.tool, "rg_verify_submit");
    assert_eq!(
        prompt.catalog_version,
        catalog::version(),
        "the prompt is versioned with the catalog, as the lens prompts are"
    );
    let text = &prompt.text;
    assert!(
        text.contains(&format!("catalog version {}", catalog::version())),
        "the rendering carries the version it belongs to: {text}"
    );

    // What it receives, and what it never receives.
    for instruction in [
        "the hypothesis and the evidence",
        "never the reviewer's reasoning",
    ] {
        assert!(
            text.contains(instruction),
            "the prompt states `{instruction}`: {text}"
        );
    }
    // What it must look for.
    for instruction in [
        "guards",
        "alternate paths",
        "unrealistic preconditions",
        "test-only or unreachable code",
    ] {
        assert!(
            text.contains(instruction),
            "the prompt tells the verifier to look for `{instruction}`: {text}"
        );
    }
    // What each decision means, from the decision set itself.
    for decision in DECISIONS {
        let decision = Decision::from_name(decision).expect("a contracted decision");
        assert!(
            text.contains(decision.name()),
            "the prompt names `{}`: {text}",
            decision.name()
        );
        assert!(
            text.contains(decision.meaning()),
            "the prompt states what `{}` means: {text}",
            decision.name()
        );
    }
    // Missing evidence decides nothing; unrelated coverage and newer evidence
    // are outside what a verifier may touch.
    for instruction in [
        "If evidence is missing",
        "inconclusive",
        "declare unrelated coverage passed",
        "overwrite newer evidence",
    ] {
        assert!(
            text.contains(instruction),
            "the prompt states `{instruction}`: {text}"
        );
    }
}
