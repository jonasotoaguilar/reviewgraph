//! What a submitted `rg_start` plan selects as work.
//!
//! Every expectation is read from FR-05, FR-10 and FR-19: a plan is checked
//! against the router's own tool and role, its lenses resolve to the built-in
//! names, and only checks the catalog defines become review work. Nothing below
//! opens a store, starts a process or touches a graph revision.

use reviewgraph_core::contract::{Document, LENSES};
use reviewgraph_core::route::{self, ReviewSelection, SkippedLens};
use reviewgraph_core::{catalog, worker};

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
