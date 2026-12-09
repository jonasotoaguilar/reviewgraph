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
    OPERATIONS, REACHABILITY, RISK_LEVELS, SEVERITIES, TOOL_CONTRACTS, ToolContract, VERDICTS,
    VERIFICATION_DECISIONS, authorized_contract,
};
use reviewgraph_core::reconcile::{
    OperationKind, commit_path, commit_reference, finding_fingerprint, reconciliation_payload,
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
fn the_contracts_are_the_six_worker_tools() {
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
            "rg_verify_submit",
            "rg_map_submit"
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
            ("skipped", false),
            ("declared", false)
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

    // What the engine cannot derive, the router declares with a justification.
    let declared = object_fields(start.fields(), "declared");
    assert_eq!(shape(declared), [("observation", true), ("reason", true)]);
    assert_eq!(kind_of(declared, "observation"), Kind::Text);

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
            ("operations", false),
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
            ("preconditions", true),
            ("reachability_scope", false)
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

/// The seven operations of FR-27's operations table.
const OPERATION_TABLE: [&str; 7] = [
    "create",
    "retain",
    "enrich",
    "resolve",
    "obsolete",
    "reopen",
    "inconclusive",
];

/// One finding the contract already defines, as a `create` states it.
fn proposed_finding() -> Vec<(&'static str, Document<'static>)> {
    vec![
        ("check_id", Document::Text("check-id-1")),
        ("category", Document::Text("authorization")),
        ("severity", Document::Text("high")),
        ("confidence", Document::Text("high")),
        ("symbol_id", Document::Text("target")),
        ("path", Document::Text("src/api.ts")),
        ("line_start", Document::Number(4.0)),
        ("line_end", Document::Number(8.0)),
        ("title", Document::Text("Missing ownership check")),
        (
            "evidence_ids",
            Document::Array(vec![Document::Text("evidence-1")]),
        ),
        ("causal_explanation", Document::Text("The sink runs first")),
        ("suggestion", Document::Text("Validate ownership")),
    ]
}

/// An `rg_submit` payload carrying exactly `operations`.
fn submit_with(operations: Vec<Document<'static>>) -> Document<'static> {
    Document::Object(vec![
        ("verdict", Document::Text("passed")),
        ("operations", Document::Array(operations)),
    ])
}

#[test]
fn rg_submit_accepts_the_seven_reconciliation_operations() {
    // FR-27 step 3: a reviewer proposes operations on existing findings through
    // `rg_submit`, so the contract names all seven of the table's operations.
    let submit = contract_of("rg_submit");
    let operations = object_fields(submit.fields(), "operations");
    assert_eq!(
        kind_of(operations, "operation"),
        Kind::Choice(OPERATIONS),
        "one operation is one closed choice"
    );
    assert_eq!(OPERATIONS, OPERATION_TABLE);
    for field in object_fields(submit.fields(), "findings") {
        assert!(
            operations.iter().any(|entry| entry.name() == field.name()),
            "`create` states `{}`, as a finding does",
            field.name()
        );
    }
    assert_eq!(
        object_fields(operations, "security"),
        object_fields(object_fields(submit.fields(), "findings"), "security"),
        "a created finding's security payload is the finding's own shape"
    );
    // FR-27's `enrich` adds detail, affected symbols, scope and impact, so the
    // operation accepts them beside the evidence; the rule below allows them on
    // `enrich` only.
    assert_eq!(
        shape(operations)
            .iter()
            .filter(|(name, _)| matches!(*name, "detail" | "symbols" | "impact"))
            .map(|(name, required)| (*name, *required))
            .collect::<Vec<_>>(),
        [("detail", false), ("symbols", false), ("impact", false)]
    );
    assert_eq!(kind_of(operations, "detail"), Kind::Text);
    assert_eq!(kind_of(operations, "symbols"), Kind::Texts);
    assert_eq!(kind_of(operations, "impact"), Kind::Text);
    // Only `operation` is required at the shape level; the rule below decides
    // what each operation must carry.
    assert_eq!(
        shape(operations)
            .iter()
            .filter(|(_, required)| *required)
            .map(|(name, _)| *name)
            .collect::<Vec<_>>(),
        ["operation"]
    );
}

#[test]
fn a_create_states_its_finding_and_an_existing_operation_echoes_its_fingerprint() {
    let mut create = proposed_finding();
    create.push(("operation", Document::Text("create")));
    create.push((
        "deduplication_key",
        Document::Text("missing-ownership-check"),
    ));
    check(
        "lens-reviewer",
        "rg_submit",
        &submit_with(vec![Document::Object(create)]),
    )
    .expect("a create that states its finding is valid");

    for operation in OPERATION_TABLE.iter().filter(|name| **name != "create") {
        let proposal = Document::Object(vec![
            ("operation", Document::Text(operation)),
            ("finding", Document::Text("finding-key")),
            ("fingerprint", Document::Text("fingerprint")),
            ("evidence_ids", Document::Array(Vec::new())),
            ("reason", Document::Text("the reviewer's reason")),
        ]);
        check("lens-reviewer", "rg_submit", &submit_with(vec![proposal]))
            .unwrap_or_else(|error| panic!("`{operation}` is a valid operation: {error}"));
    }
}

#[test]
fn an_operation_is_refused_when_it_names_nothing_or_must_state_more() {
    // No operation outside the table is a request the daemon could apply.
    let unknown = submit_with(vec![Document::Object(vec![
        ("operation", Document::Text("supersede")),
        ("finding", Document::Text("finding-key")),
        ("fingerprint", Document::Text("fingerprint")),
    ])]);
    let refusal =
        check("lens-reviewer", "rg_submit", &unknown).expect_err("an unknown operation is refused");
    let message = refusal.to_string();
    assert!(message.contains("operations[0].operation"), "{message}");
    for operation in OPERATION_TABLE {
        assert!(message.contains(operation), "`{message}` names {operation}");
    }

    // An operation on an existing finding without the target or the fingerprint
    // it was shown could be applied to the wrong finding or over newer state.
    for missing in ["finding", "fingerprint"] {
        let mut proposal = vec![
            ("operation", Document::Text("retain")),
            ("finding", Document::Text("finding-key")),
            ("fingerprint", Document::Text("fingerprint")),
        ];
        proposal.retain(|(name, _)| *name != missing);
        let refusal = check(
            "lens-reviewer",
            "rg_submit",
            &submit_with(vec![Document::Object(proposal)]),
        )
        .expect_err("the target and the fingerprint are both required");
        assert!(
            refusal
                .to_string()
                .contains(&format!("operations[0].{missing}")),
            "{refusal}"
        );
    }

    // A create names no existing finding, and it must state the finding it
    // proposes: a title is part of that shape.
    let mut create = proposed_finding();
    create.push(("operation", Document::Text("create")));
    create.push(("deduplication_key", Document::Text("deduplication-key")));
    create.retain(|(name, _)| *name != "title");
    let refusal = check(
        "lens-reviewer",
        "rg_submit",
        &submit_with(vec![Document::Object(create)]),
    )
    .expect_err("a create without its title is refused");
    assert!(
        refusal.to_string().contains("operations[0].title"),
        "{refusal}"
    );

    // A field of a proposed finding on an operation that targets an existing one
    // is refused rather than silently ignored.
    let misdirected = submit_with(vec![Document::Object(vec![
        ("operation", Document::Text("retain")),
        ("finding", Document::Text("finding-key")),
        ("fingerprint", Document::Text("fingerprint")),
        ("title", Document::Text("a title that would go nowhere")),
    ])]);
    let refusal = check("lens-reviewer", "rg_submit", &misdirected)
        .expect_err("a field the operation does not accept is refused");
    assert!(
        refusal.to_string().contains("operations[0].title"),
        "{refusal}"
    );

    // A create has no existing target, so an echo of a fingerprint is refused.
    let mut echoed = proposed_finding();
    echoed.push(("operation", Document::Text("create")));
    echoed.push(("deduplication_key", Document::Text("deduplication-key")));
    echoed.push(("fingerprint", Document::Text("fingerprint")));
    let refusal = check(
        "lens-reviewer",
        "rg_submit",
        &submit_with(vec![Document::Object(echoed)]),
    )
    .expect_err("a create carries no fingerprint to echo");
    assert!(
        refusal.to_string().contains("operations[0].fingerprint"),
        "{refusal}"
    );
}

#[test]
fn an_enrich_may_add_detail_symbols_and_impact_but_no_other_operation_may() {
    let enrich = Document::Object(vec![
        ("operation", Document::Text("enrich")),
        ("finding", Document::Text("finding-key")),
        ("fingerprint", Document::Text("fingerprint")),
        (
            "evidence_ids",
            Document::Array(vec![Document::Text("evidence-1")]),
        ),
        ("detail", Document::Text("the sink is reached twice")),
        (
            "symbols",
            Document::Array(vec![Document::Text("src/api.ts#target")]),
        ),
        ("impact", Document::Text("external callers only")),
    ]);
    check("lens-reviewer", "rg_submit", &submit_with(vec![enrich]))
        .expect("an enrich may state what it adds");

    // Every other operation carries only evidence and its reason; a `create`
    // states its finding instead, and none of them adds enrichment fields.
    for operation in OPERATION_TABLE
        .iter()
        .filter(|name| !matches!(**name, "enrich" | "create"))
    {
        for field in ["detail", "symbols", "impact"] {
            let mut proposal = vec![
                ("operation", Document::Text(operation)),
                ("finding", Document::Text("finding-key")),
                ("fingerprint", Document::Text("fingerprint")),
            ];
            proposal.push((field, Document::Text("value")));
            let refusal = check(
                "lens-reviewer",
                "rg_submit",
                &submit_with(vec![Document::Object(proposal)]),
            )
            .expect_err("the field belongs to `enrich` alone");
            assert!(
                refusal
                    .to_string()
                    .contains(&format!("operations[0].{field}")),
                "{refusal}"
            );
        }
    }

    let mut create = proposed_finding();
    create.push(("operation", Document::Text("create")));
    create.push(("deduplication_key", Document::Text("deduplication-key")));
    for field in ["detail", "symbols", "impact"] {
        let mut proposal = create.clone();
        proposal.push((field, Document::Text("value")));
        let refusal = check(
            "lens-reviewer",
            "rg_submit",
            &submit_with(vec![Document::Object(proposal)]),
        )
        .expect_err("a create states its finding, not an enrichment");
        assert!(
            refusal
                .to_string()
                .contains(&format!("operations[0].{field}")),
            "{refusal}"
        );
    }

    // A symbol scope is `{file}#{name}`, the identifier the selection intersects.
    let malformed = Document::Object(vec![
        ("operation", Document::Text("enrich")),
        ("finding", Document::Text("finding-key")),
        ("fingerprint", Document::Text("fingerprint")),
        (
            "symbols",
            Document::Array(vec![Document::Text("src/api.ts")]),
        ),
    ]);
    let refusal = check("lens-reviewer", "rg_submit", &submit_with(vec![malformed]))
        .expect_err("a symbol without its file is refused");
    assert!(
        refusal.to_string().contains("operations[0].symbols"),
        "{refusal}"
    );
}

#[test]
fn one_submission_proposes_at_most_one_operation_per_finding() {
    // AC-35: two operations on one finding would apply one after the other and
    // describe state the reviewer never saw, so the whole submission is refused.
    let first = Document::Object(vec![
        ("operation", Document::Text("retain")),
        ("finding", Document::Text("shared-key")),
        ("fingerprint", Document::Text("fingerprint")),
    ]);
    let second = Document::Object(vec![
        ("operation", Document::Text("enrich")),
        ("finding", Document::Text("shared-key")),
        ("fingerprint", Document::Text("fingerprint")),
        (
            "evidence_ids",
            Document::Array(vec![Document::Text("evidence-1")]),
        ),
    ]);
    let refusal = check(
        "lens-reviewer",
        "rg_submit",
        &submit_with(vec![first, second]),
    )
    .expect_err("two operations on one finding are refused");
    let message = refusal.to_string();
    assert!(message.contains("shared-key"), "{message}");

    // Two creates for one deduplication key are the same new finding said twice.
    let mut create = proposed_finding();
    create.push(("operation", Document::Text("create")));
    create.push(("deduplication_key", Document::Text("same-key")));
    let refusal = check(
        "lens-reviewer",
        "rg_submit",
        &submit_with(vec![
            Document::Object(create.clone()),
            Document::Object(create),
        ]),
    )
    .expect_err("two creates for one key are refused");
    assert!(refusal.to_string().contains("same-key"), "{refusal}");

    // Distinct findings in one submission are exactly what reconciliation is for.
    let other = Document::Object(vec![
        ("operation", Document::Text("retain")),
        ("finding", Document::Text("another-key")),
        ("fingerprint", Document::Text("fingerprint")),
    ]);
    let first = Document::Object(vec![
        ("operation", Document::Text("retain")),
        ("finding", Document::Text("shared-key")),
        ("fingerprint", Document::Text("fingerprint")),
    ]);
    check(
        "lens-reviewer",
        "rg_submit",
        &submit_with(vec![first, other]),
    )
    .expect("one submission may reconcile several findings");
}

#[test]
fn the_operation_names_round_trip_through_the_engine_enum() {
    for (index, name) in OPERATION_TABLE.iter().enumerate() {
        let kind = OperationKind::from_name(name)
            .unwrap_or_else(|| panic!("`{name}` is a known operation"));
        assert_eq!(kind.name(), *name);
        assert_eq!(kind as usize, index, "the enum follows the table's order");
    }
    assert!(OperationKind::from_name("supersede").is_none());
}

#[test]
fn a_fingerprint_is_bound_to_its_finding_and_moves_on_every_change() {
    // A stale proposal is recognized by comparing stored state, so the value must
    // depend on the finding it belongs to, the revision of that finding, its state
    // and the evidence chain attached to it.
    let evidence = ["evidence-1".to_owned()];
    let first = finding_fingerprint("finding-a", 0, "open", &evidence);
    assert_eq!(
        first,
        finding_fingerprint("finding-a", 0, "open", &evidence),
        "the same state hashes the same"
    );
    assert_ne!(
        first,
        finding_fingerprint("finding-b", 0, "open", &evidence),
        "a value computed for one finding never names another"
    );
    assert_ne!(
        first,
        finding_fingerprint("finding-a", 1, "open", &evidence),
        "a revision moves the fingerprint even with no new evidence"
    );
    assert_ne!(
        first,
        finding_fingerprint("finding-a", 0, "resolved", &evidence),
        "a state change moves the fingerprint"
    );
    assert_ne!(
        first,
        finding_fingerprint(
            "finding-a",
            0,
            "open",
            &["evidence-1".to_owned(), "evidence-2".to_owned()]
        ),
        "new evidence moves the fingerprint"
    );
    assert_eq!(first.len(), 16, "a fingerprint is a stable short hash");
}

#[test]
fn evidence_is_classified_by_its_form() {
    // FR-27's evidence grammar: a commit reference, a path at the pinned commit,
    // or an opaque engine identifier. The first two bind evidence to one commit.
    assert!(commit_reference("abc1234"));
    assert!(commit_reference(&"a".repeat(64)));
    assert!(
        !commit_reference("abc123"),
        "six hex digits is no commit id"
    );
    assert!(!commit_reference(&"a".repeat(65)));
    assert!(
        !commit_reference("evidence-1"),
        "an engine id is not a commit"
    );
    assert!(!commit_reference("abc123g"), "a commit id is hex only");

    let commit = "a".repeat(40);
    assert_eq!(
        commit_path(&format!("{commit}:src/api.ts"), &commit),
        Some("src/api.ts")
    );
    assert_eq!(
        commit_path("evidence-1", &commit),
        None,
        "an engine id names no commit path"
    );
    assert_eq!(
        commit_path(&format!("{commit}:"), &commit),
        Some(""),
        "an empty path is still a path citation, refused later as naming no file"
    );
    assert_eq!(
        commit_path(&format!("{}:src/api.ts", "b".repeat(40)), &commit),
        None,
        "the path is bound to the job's pinned commit"
    );
    assert_eq!(
        commit_path(&format!("{}:src/api.ts", commit.to_uppercase()), &commit),
        Some("src/api.ts"),
        "the sha half is hex, so its case is not significant"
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
        .expect_err("this build contracts six tools");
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
            "rg_verify_submit",
            "rg_map_submit"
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

#[test]
fn an_evidence_id_is_one_line_of_text() {
    // A control character inside a citation is a second, hidden value: a NUL ends a
    // C string and a newline splits one. An id that is nothing but whitespace is
    // already refused as empty; an embedded control character is refused here.
    let refused_for = |hidden: &'static str| {
        let refused = check(
            "lens-reviewer",
            "rg_submit",
            &submit_with(vec![Document::Object(vec![
                ("operation", Document::Text("retain")),
                ("finding", Document::Text("finding-key")),
                ("fingerprint", Document::Text("fingerprint")),
                (
                    "evidence_ids",
                    Document::Array(vec![Document::Text(hidden)]),
                ),
            ])]),
        )
        .expect_err("a control character is refused");
        let message = refused.to_string();
        assert!(
            message.contains("operations[0].evidence_ids[0]"),
            "the refusal names the field: {message}"
        );
        message
    };

    for hidden in ["\0", "a\0b", "a\nb", "a\tb", "a\rb"] {
        let message = refused_for(hidden);
        assert!(
            message.contains("control characters"),
            "an embedded control character is refused as one: {message}"
        );
    }
    // A value that is only whitespace never reaches the rule: it is an empty one.
    for blank in ["\n", "\t"] {
        let message = refused_for(blank);
        assert!(message.contains("empty string"), "{message}");
    }
}

#[test]
fn an_evidence_id_is_a_bounded_citation() {
    // An evidence id reaches Git and the store, so the contract bounds its length
    // before anything can hand it to a command line: 256 bytes is the limit.
    let existing = |evidence: &'static str| {
        Document::Object(vec![
            ("operation", Document::Text("retain")),
            ("finding", Document::Text("finding-key")),
            ("fingerprint", Document::Text("fingerprint")),
            (
                "evidence_ids",
                Document::Array(vec![Document::Text(evidence)]),
            ),
        ])
    };
    let exact = Box::leak("a".repeat(256).into_boxed_str());
    check(
        "lens-reviewer",
        "rg_submit",
        &submit_with(vec![existing(exact)]),
    )
    .expect("256 bytes is an evidence id");

    for (length, evidence) in [(257usize, 257usize), (140000, 140000)] {
        let over = Box::leak("a".repeat(length).into_boxed_str());
        let refused = check(
            "lens-reviewer",
            "rg_submit",
            &submit_with(vec![existing(over)]),
        )
        .expect_err("an over-long evidence id is refused");
        let message = refused.to_string();
        assert!(
            message.contains("operations[0].evidence_ids[0]"),
            "the refusal names the field: {message}"
        );
        assert!(
            message.contains("256"),
            "{length} bytes is over the limit: {message}"
        );
        assert!(
            !message.contains(&"a".repeat(evidence)),
            "the refusal echoes no id"
        );
    }
}

/// The FR-22 security payload of one finding, with every dimension stated openly.
///
/// Each value is a parameter here because the dimensions are independent: a test
/// that wants to show one does not move the others states them one by one.
fn security_payload(
    reachability: &'static str,
    exploitability: &'static str,
    reachability_scope: Option<&'static str>,
    blast_level: &'static str,
) -> Document<'static> {
    let evidence = |id: &'static str| {
        Document::Object(vec![(
            "evidence_ids",
            Document::Array(vec![Document::Text(id)]),
        )])
    };
    let mut fields = vec![
        ("cwe_ids", Document::Array(vec![Document::Text("CWE-862")])),
        ("reachability", Document::Text(reachability)),
        ("exploitability", Document::Text(exploitability)),
        (
            "blast_radius",
            Document::Object(vec![
                ("level", Document::Text(blast_level)),
                ("scope", Document::Text("the session service")),
            ]),
        ),
        ("source_control", evidence("source")),
        ("sink_decision", evidence("sink")),
        (
            "missing_mitigation",
            Document::Object(vec![(
                "description",
                Document::Text("no ownership check on the session read"),
            )]),
        ),
        (
            "preconditions",
            Document::Array(vec![Document::Text("an authenticated session")]),
        ),
    ];
    if let Some(scope) = reachability_scope {
        fields.push(("reachability_scope", Document::Text(scope)));
    }
    Document::Object(fields)
}

/// A `create` for one finding, whose severity, confidence and security payload
/// are the caller's: nothing here derives one of them from another.
fn create_with(
    severity: &'static str,
    confidence: &'static str,
    security: Document<'static>,
) -> Document<'static> {
    let mut fields = finding_with(severity, confidence, security);
    fields.insert(0, ("operation", Document::Text("create")));
    fields.insert(1, ("deduplication_key", Document::Text("security-key")));
    Document::Object(fields)
}

/// The same finding as `rg_analysis` records it, before any operation names it.
fn finding_with(
    severity: &'static str,
    confidence: &'static str,
    security: Document<'static>,
) -> Vec<(&'static str, Document<'static>)> {
    vec![
        ("check_id", Document::Text("security/authorization")),
        ("category", Document::Text("authorization")),
        ("severity", Document::Text(severity)),
        ("confidence", Document::Text(confidence)),
        ("symbol_id", Document::Text("target")),
        ("path", Document::Text("src/api.ts")),
        ("line_start", Document::Number(4.0)),
        ("line_end", Document::Number(8.0)),
        ("title", Document::Text("Missing ownership check")),
        (
            "evidence_ids",
            Document::Array(vec![Document::Text("evidence-1")]),
        ),
        ("causal_explanation", Document::Text("The sink runs first")),
        ("suggestion", Document::Text("Validate ownership")),
        ("security", security),
    ]
}

#[test]
fn an_unreachable_reachability_states_the_scope_it_holds_in() {
    // FR-22: `unreachable` is reserved for a justified negative conclusion within
    // stated scope, so a claim that states no scope states no conclusion at all.
    let unsupported = create_with(
        "info",
        "high",
        security_payload("unreachable", "not_applicable", None, "low"),
    );
    let refused = check(
        "lens-reviewer",
        "rg_submit",
        &submit_with(vec![unsupported]),
    )
    .expect_err("a negative conclusion states the scope it holds in");
    let message = refused.to_string();
    assert!(
        message.contains("operations[0].security.reachability_scope"),
        "the refusal names the missing scope: {message}"
    );
    assert!(message.contains("unreachable"), "{message}");

    // The very same claim, with the scope it holds in stated, is accepted.
    let scope = "src/api.ts#target: no entry point of this repository reaches the sink";
    let supported = create_with(
        "info",
        "high",
        security_payload("unreachable", "not_applicable", Some(scope), "low"),
    );
    check("lens-reviewer", "rg_submit", &submit_with(vec![supported]))
        .expect("the scope is what `unreachable` needs");

    // The rule is the finding envelope's, so an `rg_analysis` finding obeys it too.
    let analysis = Document::Object(vec![
        ("checks", Document::Array(Vec::new())),
        (
            "findings",
            Document::Array(vec![Document::Object(finding_with(
                "info",
                "high",
                security_payload("unreachable", "not_applicable", None, "low"),
            ))]),
        ),
    ]);
    let refused = check("lens-reviewer", "rg_analysis", &analysis)
        .expect_err("the analysis states the same finding envelope");
    let message = refused.to_string();
    assert!(
        message.contains("findings[0].security.reachability_scope"),
        "{message}"
    );
}

#[test]
fn an_unreachable_hypothesis_is_never_an_exploitable_claim() {
    // FR-22: rejected/unreachable hypotheses cannot become published exploitable
    // findings, so an exploitable claim may not be stated on a hypothesis whose
    // own reachability says no path reaches it.
    let scope = Some("src/api.ts#target: no entry point reaches the sink");
    for (severity, exploitability) in [
        ("high", "trivial"),
        ("critical", "moderate"),
        ("high", "difficult"),
    ] {
        let refused = check(
            "lens-reviewer",
            "rg_submit",
            &submit_with(vec![create_with(
                severity,
                "high",
                security_payload("unreachable", exploitability, scope, "high"),
            )]),
        )
        .expect_err("an unreachable hypothesis is no exploitable finding");
        let message = refused.to_string();
        assert!(
            message.contains("operations[0].security.exploitability"),
            "the refusal names the exploitable dimension: {message}"
        );
        assert!(message.contains(exploitability), "{message}");
        assert!(message.contains(severity), "{message}");
    }

    // A negative conclusion that claims no exploitability is exactly what
    // `unreachable` is for, and the claim is storable.
    for (severity, exploitability) in [
        ("info", "not_applicable"),
        ("low", "unknown"),
        ("high", "theoretical"),
    ] {
        check(
            "lens-reviewer",
            "rg_submit",
            &submit_with(vec![create_with(
                severity,
                "medium",
                security_payload("unreachable", exploitability, scope, "low"),
            )]),
        )
        .expect("the negative conclusion itself is a finding");
    }
}

#[test]
fn severity_and_confidence_are_kept_apart() {
    // S10: severity expresses consequence and confidence expresses support, so any
    // combination of the two is a claim the contract accepts as it was written.
    for (severity, confidence) in [("critical", "low"), ("info", "high"), ("low", "medium")] {
        let (text, operations) = reconciliation_payload(&submit_with(vec![create_with(
            severity,
            confidence,
            security_payload("external", "unknown", None, "medium"),
        )]))
        .expect("the two dimensions do not constrain each other");
        assert_eq!(operations.len(), 1);
        assert!(
            text.contains(&format!("\"severity\":\"{severity}\"")),
            "the severity is stored as it was stated: {text}"
        );
        assert!(
            text.contains(&format!("\"confidence\":\"{confidence}\"")),
            "the confidence is stored as it was stated: {text}"
        );
    }
}

#[test]
fn an_unknown_blast_radius_is_accepted_and_stays_unknown() {
    // FR-22: "Unknown is not low". A finding whose impact nobody bounded is
    // accepted, and what it stores says unknown, so no reader can read it as the
    // bounded level next to it.
    let stored = |level: &'static str| {
        reconciliation_payload(&submit_with(vec![create_with(
            "medium",
            "medium",
            security_payload("external", "unknown", None, level),
        )]))
        .expect("a blast radius is accepted at every level the catalog names")
        .0
    };
    let unknown = stored("unknown");
    let low = stored("low");
    assert!(
        unknown.contains("\"blast_radius\":{\"level\":\"unknown\""),
        "{unknown}"
    );
    assert!(low.contains("\"blast_radius\":{\"level\":\"low\""), "{low}");
    assert!(
        !unknown.contains("\"level\":\"low\""),
        "an unknown impact is not stored as a bounded one: {unknown}"
    );
    assert_ne!(unknown, low, "the two levels are distinguishable");
}
