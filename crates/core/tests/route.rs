//! What a submitted `rg_start` plan selects as work, and what the change makes
//! applicable before any plan is read.
//!
//! Every expectation is read from FR-05, FR-10, FR-19 and FR-28: a plan is
//! checked against the router's own tool and role, its lenses resolve to the
//! built-in names, only checks the catalog defines become review work, and a
//! check selection does not reach is refused. Nothing below opens a store,
//! starts a process or touches a graph revision.

use reviewgraph_core::catalog::{self, Observation};
use reviewgraph_core::contract::{Document, LENSES};
use reviewgraph_core::route::{self, ChangeEvidence, FileKind, ReviewSelection, SkippedLens};
use reviewgraph_core::worker;

/// FR-19's plan: two reviews with their checks, and one lens set aside.
fn plan(reviews: Vec<Document<'static>>, skipped: Vec<Document<'static>>) -> Document<'static> {
    Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("commit", Document::Text("full-git-sha")),
        ("risk", Document::Text("high")),
        ("reviews", Document::Array(reviews)),
        ("skipped", Document::Array(skipped)),
    ])
}

fn review(lens: &'static str, checks: &[&'static str]) -> Document<'static> {
    Document::Object(vec![
        ("lens", Document::Text(lens)),
        (
            "checks",
            Document::Array(checks.iter().map(|check| Document::Text(check)).collect()),
        ),
        (
            "symbols",
            Document::Array(vec![Document::Text("symbol-id-1")]),
        ),
        ("reason", Document::Text("the contract changed")),
    ])
}

#[test]
fn a_plan_becomes_typed_work_with_its_lens_names_normalized() {
    // The profile spelling and the short spelling name the same built-in lens.
    let document = plan(
        vec![
            review("rg-security", &["security/authorization"]),
            review("correctness", &["correctness/behavior_contract"]),
        ],
        vec![Document::Object(vec![
            ("lens", Document::Text("rg-maintainability")),
            ("reason", Document::Text("no structural impact")),
        ])],
    );

    let plan = route::plan(&document).expect("the FR-19 plan is valid routing work");
    assert_eq!(plan.candidate_id, "candidate-uuid");
    assert_eq!(plan.commit, "full-git-sha");
    assert_eq!(plan.risk, "high");
    assert_eq!(
        plan.reviews,
        vec![
            ReviewSelection {
                lens: "security".to_owned(),
                checks: vec!["security/authorization".to_owned()],
                symbols: vec!["symbol-id-1".to_owned()],
                reason: Some("the contract changed".to_owned()),
            },
            ReviewSelection {
                lens: "correctness".to_owned(),
                checks: vec!["correctness/behavior_contract".to_owned()],
                symbols: vec!["symbol-id-1".to_owned()],
                reason: Some("the contract changed".to_owned()),
            },
        ]
    );
    assert_eq!(
        plan.skipped,
        vec![SkippedLens {
            lens: "maintainability".to_owned(),
            reason: "no structural impact".to_owned(),
        }]
    );
}

#[test]
fn an_empty_plan_with_its_justification_is_a_routing_answer() {
    // FR-19: no lens applying is recorded, not treated as a failure.
    let document = plan(
        Vec::new(),
        vec![Document::Object(vec![
            ("lens", Document::Text("maintainability")),
            ("reason", Document::Text("no lens applies")),
        ])],
    );

    let plan = route::plan(&document).expect("an empty plan is valid routing work");
    assert!(plan.reviews.is_empty(), "{plan:?}");
    assert_eq!(plan.skipped.len(), 1);
}

#[test]
fn a_lens_the_engine_does_not_know_is_refused() {
    let document = plan(
        vec![review("securty", &["security/authorization"])],
        Vec::new(),
    );
    let error = route::plan(&document).expect_err("an invented lens is refused");
    let message = error.to_string();
    assert!(message.contains("rg_start"), "{message}");
    assert!(message.contains("reviews[0].lens"), "{message}");
}

#[test]
fn a_check_the_catalog_does_not_define_is_refused() {
    assert!(catalog::known("security/session_security"));
    assert!(catalog::known("performance/unmeasured_optimization"));
    assert!(!catalog::known("security/magic"));
    assert!(!catalog::known("security/session_security "));

    let document = plan(
        vec![review(
            "security",
            &["security/authorization", "security/magic"],
        )],
        Vec::new(),
    );
    let error = route::plan(&document).expect_err("an unknown check is refused");
    let message = error.to_string();
    assert!(message.contains("reviews[0].checks[1]"), "{message}");
    assert!(message.contains("security/magic"), "{message}");
}

#[test]
fn one_lens_selected_twice_is_refused() {
    // Two entries for one lens would collapse into one job identity, so the
    // engine refuses the ambiguity instead of silently dropping a review.
    let document = plan(
        vec![
            review("security", &["security/authorization"]),
            review("rg-security", &["security/session_security"]),
        ],
        Vec::new(),
    );
    let error = route::plan(&document).expect_err("a repeated lens is refused");
    let message = error.to_string();
    assert!(message.contains("reviews[1].lens"), "{message}");
    assert!(message.contains("security"), "{message}");
}

#[test]
fn each_lens_has_one_review_job_kind_bound_to_its_role() {
    for lens in LENSES {
        let kind = route::review_kind(lens);
        assert_eq!(kind, format!("review.{lens}"));
        assert_eq!(
            worker::job_role(&kind)
                .unwrap_or_else(|error| panic!("{kind}: {error}"))
                .name(),
            "lens-reviewer"
        );
        worker::authorize_job_tool(&kind, "rg_submit")
            .unwrap_or_else(|error| panic!("{kind} cannot submit: {error}"));
    }
    assert_eq!(
        worker::job_role(route::ROUTE_KIND)
            .expect("the route kind binds a role")
            .name(),
        route::ROUTER_ROLE
    );
}

/// The change evidence a router reports for `observations`.
fn evidence(observations: &[Observation]) -> ChangeEvidence {
    observations
        .iter()
        .fold(ChangeEvidence::new(), |evidence, observation| {
            evidence.observing(*observation)
        })
}

/// The selection as `(lens, checks)` pairs, for exact order assertions.
fn selected(selection: &route::Selection) -> Vec<(&'static str, Vec<&'static str>)> {
    selection
        .lenses()
        .iter()
        .map(|lens| (lens.lens, lens.checks.clone()))
        .collect()
}

/// One observation each v2 check's applicability names, and the lens that owns it.
///
/// The observations are written here rather than read from the records, so a
/// record whose applicability stops matching what the router reports is a
/// failure instead of a tautology.
const V2_APPLICABILITY: &[(&str, Observation)] = &[
    (
        "correctness/test_implementation_coupling",
        Observation::TestChange,
    ),
    (
        "correctness/test_determinism",
        Observation::UncontrolledTestInput,
    ),
    ("maintainability/test_scope_cost", Observation::E2eTest),
    ("maintainability/dead_code", Observation::SymbolChanged),
    (
        "maintainability/naming_contract",
        Observation::SignatureChanged,
    ),
    ("resilience/rollback_reversibility", Observation::Migration),
    ("resilience/slo_compliance", Observation::SloDefined),
    ("performance/unmeasured_optimization", Observation::HotPath),
];

#[test]
fn each_v2_check_is_selected_when_its_applicability_holds() {
    for (check, observation) in V2_APPLICABILITY {
        let selection = route::select(&evidence(&[*observation]));
        assert!(
            selection.selects(check),
            "`{check}` applies when `{observation:?}` is observed: {:?}",
            selected(&selection)
        );
    }
}

#[test]
fn each_v2_check_is_never_selected_by_a_change_its_applicability_excludes() {
    // A behavior change in a source file reaches the correctness row and none of
    // the v2 properties: no test changed, nothing is coupled to internal shape,
    // no E2E, no symbol, migration, SLO, hot path or benchmark.
    let unrelated = evidence(&[Observation::BehaviorChange]).touching(FileKind::Source);
    let selection = route::select(&unrelated);
    for (check, _) in V2_APPLICABILITY {
        assert!(
            !selection.selects(check),
            "`{check}` is not forced by an unrelated change: {:?}",
            selected(&selection)
        );
    }
}

#[test]
fn every_catalog_check_is_reachable_from_its_own_applicability() {
    for record in catalog::CHECKS {
        let observed = evidence(record.applies_when.observations());
        let selection = route::select(&observed);
        assert!(
            selection.selects(record.id),
            "`{}` is selected when its own applicability holds: {:?}",
            record.id,
            selected(&selection)
        );
    }
}

#[test]
fn no_lens_is_routed_with_zero_applicable_checks() {
    let selection = route::select(&evidence(&[Observation::E2eTest]));
    assert_eq!(
        selected(&selection),
        vec![("maintainability", vec!["maintainability/test_scope_cost"])]
    );
    for lens in selection.lenses() {
        assert!(
            !lens.checks.is_empty(),
            "`{}` is routed only with work: {:?}",
            lens.lens,
            selected(&selection)
        );
    }

    // Five lenses are registered, and none is mandatory: a change that reaches
    // no criterion routes nothing rather than a default lens.
    let nothing = route::select(&ChangeEvidence::new());
    assert!(nothing.lenses().is_empty(), "{:?}", selected(&nothing));
    assert_eq!(nothing.checks().count(), 0);
}

#[test]
fn a_change_that_only_touches_tests_routes_correctness_and_never_resilience() {
    let selection = route::select(&ChangeEvidence::new().touching(FileKind::Test));
    assert_eq!(
        selected(&selection),
        vec![(
            "correctness",
            vec!["correctness/test_implementation_coupling"]
        )]
    );
    assert!(
        !selection
            .lenses()
            .iter()
            .any(|lens| lens.lens == "resilience"),
        "a changed test is not a failure path: {:?}",
        selected(&selection)
    );
}

#[test]
fn an_slo_less_change_never_selects_slo_compliance() {
    let without_slo = evidence(&[
        Observation::FailurePath,
        Observation::Migration,
        Observation::FormatChange,
        Observation::DestructiveWrite,
        Observation::DeployOrderSensitive,
    ]);
    let selection = route::select(&without_slo);
    assert!(
        selection.selects("resilience/rollback_reversibility"),
        "the rollback criteria hold: {:?}",
        selected(&selection)
    );
    assert!(
        selection
            .lenses()
            .iter()
            .any(|lens| lens.lens == "resilience"),
        "resilience is routed by the check that applies"
    );
    assert!(
        !selection.selects("resilience/slo_compliance"),
        "no SLO is defined, so the check is not judged: {:?}",
        selected(&selection)
    );

    let with_slo = route::select(&evidence(&[Observation::SloDefined]));
    assert!(with_slo.selects("resilience/slo_compliance"));
}

#[test]
fn an_absent_benchmark_is_not_what_selects_unmeasured_optimization() {
    // A source change with no benchmark present is not a performance claim.
    let without_benchmark = ChangeEvidence::new().touching(FileKind::Source);
    let selection = route::select(&without_benchmark);
    assert!(
        !selection.selects("performance/unmeasured_optimization"),
        "a missing benchmark does not force the check: {:?}",
        selected(&selection)
    );
    assert!(selection.lenses().is_empty());

    // Nor does a present one: presence and absence are evidence, not applicability.
    let with_benchmark = evidence(&[Observation::BenchmarkPresent]);
    assert!(!route::select(&with_benchmark).selects("performance/unmeasured_optimization"));

    // The hot path is what makes it apply, with or without a measurement.
    for observed in [
        evidence(&[Observation::HotPath]),
        evidence(&[Observation::HotPath, Observation::BenchmarkPresent]),
    ] {
        assert!(route::select(&observed).selects("performance/unmeasured_optimization"));
    }
}

#[test]
fn performance_is_routed_only_when_a_performance_check_applies() {
    let structural = route::select(&evidence(&[Observation::BehaviorChange]));
    assert!(
        !structural
            .lenses()
            .iter()
            .any(|lens| lens.lens == "performance"),
        "no performance check applies: {:?}",
        selected(&structural)
    );

    let hot = route::select(&evidence(&[Observation::HotPath]));
    assert_eq!(
        selected(&hot),
        vec![("performance", vec!["performance/unmeasured_optimization"])]
    );

    // A workload-sensitive change reaches the v1 performance row but not the
    // optimization-claim check, which needs a hot path, a cache, batching or an
    // algorithm change.
    let workload = route::select(&evidence(&[Observation::WorkloadSensitive]));
    assert_eq!(workload.lenses().len(), 1, "{:?}", selected(&workload));
    assert!(workload.selects("performance/hot_path"));
    assert!(!workload.selects("performance/unmeasured_optimization"));
}

#[test]
fn the_same_evidence_selects_the_same_checks_in_the_same_order() {
    let observed = evidence(&[
        Observation::BehaviorChange,
        Observation::TestChange,
        Observation::Migration,
        Observation::SloDefined,
        Observation::HotPath,
    ]);
    let first = route::select(&observed);
    let second = route::select(&observed.clone());
    assert_eq!(selected(&first), selected(&second));
    assert_eq!(
        selected(&first),
        vec![
            (
                "correctness",
                vec![
                    "correctness/behavior_contract",
                    "correctness/business_invariants",
                    "correctness/edge_cases",
                    "correctness/state_transitions",
                    "correctness/api_compatibility",
                    "correctness/data_integrity",
                    "correctness/transaction_semantics",
                    "correctness/ordering_idempotency",
                    "correctness/regression_tests",
                    "correctness/test_implementation_coupling",
                ]
            ),
            (
                "resilience",
                vec![
                    "resilience/rollback_reversibility",
                    "resilience/slo_compliance",
                ]
            ),
            ("performance", vec!["performance/unmeasured_optimization"]),
        ]
    );
}

#[test]
fn a_plan_naming_a_check_the_change_does_not_make_applicable_is_refused() {
    let document = plan(
        vec![review("resilience", &["resilience/slo_compliance"])],
        Vec::new(),
    );
    let error = route::plan_for(&document, &evidence(&[Observation::FailurePath]))
        .expect_err("no SLO is defined, so the named check does not apply");
    let message = error.to_string();
    assert!(message.contains("rg_start"), "{message}");
    assert!(message.contains("reviews[0].checks[0]"), "{message}");
    assert!(message.contains("resilience/slo_compliance"), "{message}");
    let record = catalog::get("resilience/slo_compliance").expect("the catalog defines the check");
    assert!(
        message.contains(record.applies_when.text()),
        "the refusal says why it does not apply: {message}"
    );
}

#[test]
fn a_plan_of_applicable_checks_is_routed_unchanged() {
    let document = plan(
        vec![review("correctness", &["correctness/behavior_contract"])],
        Vec::new(),
    );
    let observed = evidence(&[Observation::BehaviorChange]);
    assert_eq!(
        route::plan_for(&document, &observed).expect("the check applies"),
        route::plan(&document).expect("the plan is valid routing work")
    );

    // The existing empty-plan rule still answers on its own justification.
    let empty = plan(
        Vec::new(),
        vec![Document::Object(vec![
            ("lens", Document::Text("maintainability")),
            ("reason", Document::Text("no lens applies")),
        ])],
    );
    assert!(route::plan_for(&empty, &ChangeEvidence::new()).is_ok());
}
