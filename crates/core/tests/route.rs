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
    let plan = route::plan(&document).expect("the plan itself is valid routing work");
    let derived = evidence(&[Observation::FailurePath]);
    let unapplicable = route::find_unapplicable(&plan, &route::evidence_for(&plan, &derived))
        .expect("no SLO is defined, so the named check does not apply");
    assert_eq!(unapplicable.field, "reviews[0].checks[0]");
    assert_eq!(unapplicable.check, "resilience/slo_compliance");
    let record = catalog::get("resilience/slo_compliance").expect("the catalog defines the check");
    assert_eq!(unapplicable.applies_when, record.applies_when.text());
    let message = unapplicable.message();
    assert!(message.contains("resilience/slo_compliance"), "{message}");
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
    let routed = route::plan(&document).expect("the plan is valid routing work");
    let observed = evidence(&[Observation::BehaviorChange]);
    assert!(
        route::find_unapplicable(&routed, &route::evidence_for(&routed, &observed)).is_none(),
        "the named check applies"
    );

    // The existing empty-plan rule still answers on its own justification.
    let empty = plan(
        Vec::new(),
        vec![Document::Object(vec![
            ("lens", Document::Text("maintainability")),
            ("reason", Document::Text("no lens applies")),
        ])],
    );
    let empty = route::plan(&empty).expect("a justified empty plan is valid routing work");
    assert!(
        route::find_unapplicable(&empty, &route::evidence_for(&empty, &ChangeEvidence::new()))
            .is_none()
    );
}

/// One declared observation with the justification a plan carries.
fn declared(observation: Observation, reason: &str) -> route::DeclaredObservation {
    route::DeclaredObservation {
        observation,
        reason: reason.to_owned(),
    }
}

#[test]
fn a_declared_observation_selects_what_the_engine_cannot_derive() {
    // The engine cannot see whether a test touches a clock, so the router says so.
    let evidence = ChangeEvidence::new().declaring(&[declared(
        Observation::UncontrolledTestInput,
        "reads the clock",
    )]);
    let selection = route::select(&evidence);
    assert!(
        selection.selects("correctness/test_determinism"),
        "{:?}",
        selected(&selection)
    );
    assert!(!selection.selects("correctness/test_implementation_coupling"));
}

#[test]
fn a_declared_derived_observation_is_ignored_in_favour_of_the_read() {
    // Declaring a fact the engine reads itself never overrides the read: no test
    // changed here, so a plan cannot claim one.
    let evidence = ChangeEvidence::new().declaring(&[declared(
        Observation::TestChange,
        "the router says a test changed",
    )]);
    assert!(
        !route::select(&evidence).selects("correctness/test_implementation_coupling"),
        "the declaration of a derived observation is ignored"
    );
    assert!(route::select(&evidence).lenses().is_empty());
}

#[test]
fn a_declared_observation_the_catalog_does_not_define_is_refused() {
    let document = Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("commit", Document::Text("full-git-sha")),
        ("risk", Document::Text("high")),
        (
            "reviews",
            Document::Array(vec![review("security", &["security/authorization"])]),
        ),
        ("skipped", Document::Array(Vec::new())),
        (
            "declared",
            Document::Array(vec![Document::Object(vec![
                ("observation", Document::Text("feels_risky")),
                ("reason", Document::Text("it does")),
            ])]),
        ),
    ]);
    let error = route::plan(&document).expect_err("an invented observation is refused");
    let message = error.to_string();
    assert!(message.contains("declared[0].observation"), "{message}");
    assert!(message.contains("feels_risky"), "{message}");
    assert!(
        message.contains("test_change"),
        "the refusal names the set: {message}"
    );
}

#[test]
fn a_plan_carries_the_observations_it_declared() {
    let document = Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("commit", Document::Text("full-git-sha")),
        ("risk", Document::Text("high")),
        (
            "reviews",
            Document::Array(vec![review("security", &["security/authorization"])]),
        ),
        ("skipped", Document::Array(Vec::new())),
        (
            "declared",
            Document::Array(vec![Document::Object(vec![
                ("observation", Document::Text("identity_boundary")),
                ("reason", Document::Text("the session handler changed")),
            ])]),
        ),
    ]);
    let plan = route::plan(&document).expect("the plan is valid routing work");
    assert_eq!(
        plan.declared,
        vec![declared(
            Observation::IdentityBoundary,
            "the session handler changed"
        )]
    );

    // Selection merges it with what the engine derived.
    let derived = ChangeEvidence::new();
    assert!(route::select(&route::evidence_for(&plan, &derived)).selects("security/authorization"));
}

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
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

fn commit(repo: &std::path::Path, message: &str) -> String {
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

fn write(repo: &std::path::Path, path: &str, contents: &str) {
    let path = repo.join(path);
    std::fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    std::fs::write(path, contents).expect("write fixture file");
}

/// The evidence the engine derives from the committed diff `base..head`.
fn derived(repo: &std::path::Path, base: &str, head: &str) -> ChangeEvidence {
    let delta = reviewgraph_core::read_commit_delta(repo, base, head).expect("read the delta");
    let base_sources =
        reviewgraph_core::read_committed_sources(repo, base, reviewgraph_core::SOURCE_EXTENSIONS)
            .expect("read the base tree");
    let head_sources =
        reviewgraph_core::read_committed_sources(repo, head, reviewgraph_core::SOURCE_EXTENSIONS)
            .expect("read the head tree");
    route::derive(&delta, &base_sources, &head_sources, route::EVIDENCE_DEPTH)
        .expect("derive the evidence")
}

#[test]
fn the_engine_reads_a_changed_test_file_as_a_test_change() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    write(
        repo,
        "tests/value.test.ts",
        "import { value } from '../lib';\ntest('value', () => value());\n",
    );
    write(
        repo,
        "lib.ts",
        "export function value() { return 1; }\nexport function other() { return 2; }\n",
    );
    let head = commit(repo, "add a test and a symbol");

    let evidence = derived(repo, &base, &head);
    assert!(evidence.observed(Observation::TestChange));
    assert!(evidence.observed(Observation::SymbolAdded));
    let selection = route::select(&evidence);
    assert!(
        selection.selects("correctness/test_implementation_coupling"),
        "{:?}",
        selected(&selection)
    );
    assert!(
        route::select(&evidence).selects("maintainability/dead_code"),
        "the added symbol reaches the check that reads it"
    );
}

#[test]
fn the_engine_reads_migrations_and_schema_files_as_their_own_kinds() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    write(
        repo,
        "db/migrations/0002_add_table.sql",
        "CREATE TABLE t (id);\n",
    );
    write(repo, "db/schema/orders.schema.sql", "id INTEGER\n");
    let head = commit(repo, "migrate");

    let evidence = derived(repo, &base, &head);
    assert!(evidence.observed(Observation::Migration));
    assert!(evidence.observed(Observation::FormatChange));
    assert!(!evidence.observed(Observation::TestChange));
    let selection = route::select(&evidence);
    assert!(
        selection.selects("resilience/rollback_reversibility"),
        "{:?}",
        selected(&selection)
    );
}

#[test]
fn the_engine_reads_a_changed_definition_and_the_caller_it_lost() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "lib.ts",
        "export function target() { return 1; }\nexport function caller() { return target(); }\n",
    );
    let base = commit(repo, "base");
    // The only caller stops calling, and the callee's definition changes too.
    write(
        repo,
        "lib.ts",
        "export function target() { return 2; }\nexport function caller() { return 0; }\n",
    );
    let head = commit(repo, "change the callee");

    let evidence = derived(repo, &base, &head);
    assert!(evidence.observed(Observation::SymbolChanged));
    assert!(
        evidence.observed(Observation::StructureChange),
        "a caller stopped calling"
    );
    let selection = route::select(&evidence);
    assert!(
        selection.selects("maintainability/dead_code"),
        "a changed definition reaches the check that reads it: {:?}",
        selected(&selection)
    );
}

#[test]
fn a_rename_the_engine_cannot_prove_is_an_addition_beside_a_removal() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "lib.ts",
        "export function target() { const total = value * 2; return total + offset; }\nexport function caller() { return target(); }\n",
    );
    let base = commit(repo, "base");
    // The definition and the one call site are renamed together, with the body
    // untouched: only a name comparison could tell that apart from a removal and
    // an unrelated addition, and the engine does not compare names it cannot
    // prove.
    write(
        repo,
        "lib.ts",
        "export function amount() { const total = value * 2; return total + offset; }\nexport function caller() { return amount(); }\n",
    );
    let head = commit(repo, "rename target");

    let evidence = derived(repo, &base, &head);
    assert!(
        !evidence.observed(Observation::SymbolRenamed),
        "a rename across names is not proved from the diff: {:?}",
        evidence.observations().collect::<Vec<_>>()
    );
    assert!(
        evidence.observed(Observation::SymbolAdded),
        "the new name is reported as an addition"
    );
    assert!(
        route::select(&evidence).selects("maintainability/dead_code"),
        "dead_code stays applicable to an addition"
    );
}

#[test]
fn a_definition_moved_to_another_file_with_its_body_untouched_is_a_move() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/old.ts",
        "export function target() { return 1; }\n",
    );
    let base = commit(repo, "base");
    std::fs::remove_file(repo.join("src/old.ts")).expect("remove the old file");
    write(
        repo,
        "src/new.ts",
        "export function target() { return 1; }\n",
    );
    let head = commit(repo, "move target");

    let evidence = derived(repo, &base, &head);
    assert!(
        evidence.observed(Observation::SymbolRenamed),
        "the same name and kind in another file is the same definition: {:?}",
        evidence.observations().collect::<Vec<_>>()
    );
    assert!(
        !evidence.observed(Observation::SymbolAdded),
        "a move is not an addition"
    );
    assert!(!evidence.observed(Observation::SoleCallerRemoved));
}

#[test]
fn a_same_name_move_pairs_even_when_its_body_changed() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/old.ts",
        "export function target() { return 1; }\n",
    );
    let base = commit(repo, "base");
    std::fs::remove_file(repo.join("src/old.ts")).expect("remove the old file");
    write(
        repo,
        "src/new.ts",
        "export function target() { return 2; }\n",
    );
    let head = commit(repo, "move and edit target");

    // The name reports the move; the changed text reports the addition, because the
    // two observations answer different questions.
    let evidence = derived(repo, &base, &head);
    assert!(
        evidence.observed(Observation::SymbolRenamed),
        "{:?}",
        evidence.observations().collect::<Vec<_>>()
    );
    assert!(
        evidence.observed(Observation::SymbolAdded),
        "a move whose text changed is an addition too: {:?}",
        evidence.observations().collect::<Vec<_>>()
    );
    assert!(
        route::select(&evidence).selects("maintainability/dead_code"),
        "dead_code stays applicable"
    );
}

#[test]
fn a_same_name_move_that_widens_the_signature_says_so() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/old.ts",
        "export function target(a: number) { return a; }\n",
    );
    let base = commit(repo, "base");
    std::fs::remove_file(repo.join("src/old.ts")).expect("remove the old file");
    write(
        repo,
        "src/new.ts",
        "export function target(a: number, b: number) { return a + b; }\n",
    );
    let head = commit(repo, "move and widen target");

    let evidence = derived(repo, &base, &head);
    assert!(
        evidence.observed(Observation::SymbolRenamed),
        "{:?}",
        evidence.observations().collect::<Vec<_>>()
    );
    assert!(
        evidence.observed(Observation::SignatureChanged),
        "the signature of the moved definition changed"
    );
    assert!(
        evidence.observed(Observation::SymbolAdded),
        "the widened definition is not the one that left"
    );
}

#[test]
fn an_unchanged_definition_that_lost_its_only_caller_is_orphaned() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "lib.ts",
        "export function target() { return 1; }\nexport function caller() { return target(); }\n",
    );
    let base = commit(repo, "base");
    // The caller is deleted; `target` itself is untouched.
    write(repo, "lib.ts", "export function target() { return 1; }\n");
    let head = commit(repo, "drop the caller");

    let evidence = derived(repo, &base, &head);
    assert!(
        evidence.observed(Observation::SoleCallerRemoved),
        "the surviving definition lost its only caller: {:?}",
        evidence.observations().collect::<Vec<_>>()
    );
    assert!(
        route::select(&evidence).selects("maintainability/dead_code"),
        "dead_code's applicability follows the lost caller"
    );
}

#[test]
fn the_engine_reads_the_database_paths_repositories_really_use() {
    // Each path alone must reach the rollback criteria: a `.sql` file, a
    // migrations directory, a schema or ddl name, and a path under a schema
    // directory.
    for (path, contents) in [
        ("db/schema.sql", "CREATE TABLE t (id);\n"),
        ("db/migrations/001_add.sql", "ALTER TABLE t ADD COLUMN c;\n"),
        ("schema/v2.ddl", "id INTEGER\n"),
        ("db/002_add.sql", "ALTER TABLE t ADD COLUMN c2;\n"),
    ] {
        let dir = tempfile::tempdir().expect("create fixture directory");
        let repo = dir.path();
        git(repo, &["init", "-q", "-b", "main"]);
        write(repo, "lib.ts", "export function value() { return 1; }\n");
        let base = commit(repo, "base");
        write(repo, path, contents);
        let head = commit(repo, "add the database convention");

        let evidence = derived(repo, &base, &head);
        assert!(
            evidence.observed(Observation::FormatChange)
                || evidence.observed(Observation::Migration),
            "`{path}` is a database artifact: {:?}",
            evidence.observations().collect::<Vec<_>>()
        );
        assert!(
            route::select(&evidence).selects("resilience/rollback_reversibility"),
            "`{path}` reaches the rollback criteria"
        );
        assert!(!evidence.observed(Observation::TestChange), "`{path}`");
    }
}

#[test]
fn a_plain_source_edit_that_changes_no_definition_derives_nothing() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "lib.ts",
        "// first note\nexport function value() { return 1; }\n",
    );
    let base = commit(repo, "base");
    write(
        repo,
        "lib.ts",
        "// second note\nexport function value() { return 1; }\n",
    );
    let head = commit(repo, "edit the note");

    let evidence = derived(repo, &base, &head);
    assert!(
        evidence.observations().next().is_none(),
        "a comment-only source edit shows no property: {:?}",
        evidence.observations().collect::<Vec<_>>()
    );
    assert!(route::select(&evidence).lenses().is_empty());
}

#[test]
fn an_empty_check_list_routes_no_lens() {
    let without_justification = Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("commit", Document::Text("full-git-sha")),
        ("risk", Document::Text("low")),
        (
            "reviews",
            Document::Array(vec![Document::Object(vec![
                ("lens", Document::Text("performance")),
                ("checks", Document::Array(Vec::new())),
            ])]),
        ),
        ("skipped", Document::Array(Vec::new())),
    ]);
    // An empty list selects nothing, so the existing empty-plan rule answers: a
    // plan that routes nothing needs its justification.
    let error = route::plan(&without_justification).expect_err("nothing is justified here");
    let message = error.to_string();
    assert!(message.contains("rg_start"), "{message}");
    assert!(message.contains("`skipped` must justify"), "{message}");

    let justified = Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("commit", Document::Text("full-git-sha")),
        ("risk", Document::Text("low")),
        (
            "reviews",
            Document::Array(vec![Document::Object(vec![
                ("lens", Document::Text("performance")),
                ("checks", Document::Array(Vec::new())),
            ])]),
        ),
        (
            "skipped",
            Document::Array(vec![Document::Object(vec![
                ("lens", Document::Text("performance")),
                ("reason", Document::Text("nothing applies")),
            ])]),
        ),
    ]);
    let plan = route::plan(&justified).expect("a justified plan that routes nothing is valid");
    assert!(plan.reviews.is_empty(), "{plan:?}");
    assert_eq!(plan.skipped.len(), 1);

    // An empty list beside a real one contributes no lens of its own.
    let mixed = Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("commit", Document::Text("full-git-sha")),
        ("risk", Document::Text("high")),
        (
            "reviews",
            Document::Array(vec![
                Document::Object(vec![
                    ("lens", Document::Text("performance")),
                    ("checks", Document::Array(Vec::new())),
                ]),
                Document::Object(vec![
                    ("lens", Document::Text("correctness")),
                    (
                        "checks",
                        Document::Array(vec![Document::Text("correctness/behavior_contract")]),
                    ),
                ]),
            ]),
        ),
        ("skipped", Document::Array(Vec::new())),
    ]);
    let plan = route::plan(&mixed).expect("the real review still routes");
    assert_eq!(
        plan.reviews
            .iter()
            .map(|review| review.lens.as_str())
            .collect::<Vec<_>>(),
        ["correctness"]
    );
}

#[test]
fn a_trivial_body_shared_with_an_unrelated_symbol_is_not_a_rename() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/admin.ts",
        "export function adminRetry() { return 0; }\n",
    );
    let base = commit(repo, "base");
    // One symbol is deleted, an unrelated one appears elsewhere, and their trivial
    // one-line bodies normalise to the same text.
    std::fs::remove_file(repo.join("src/admin.ts")).expect("remove the old file");
    write(
        repo,
        "src/status.ts",
        "export function statusPlaceholder() { return 0; }\n",
    );
    let head = commit(repo, "replace the retry helper");

    let evidence = derived(repo, &base, &head);
    assert!(
        !evidence.observed(Observation::SymbolRenamed),
        "a trivial body is not evidence of continuity: {:?}",
        evidence.observations().collect::<Vec<_>>()
    );
    assert!(
        evidence.observed(Observation::SymbolAdded),
        "the addition is still reported"
    );
    assert!(
        route::select(&evidence).selects("maintainability/dead_code"),
        "dead_code's applicability follows the addition"
    );
}

#[test]
fn the_declarable_set_is_the_parsed_one() {
    // A rename in a language the engine does not parse is still the router's to
    // declare, because parsing is language-bound.
    let renamed = ChangeEvidence::new().declaring(&[declared(
        Observation::SymbolRenamed,
        "the Python function was renamed",
    )]);
    assert!(renamed.observed(Observation::SymbolRenamed));
    assert!(
        route::select(&renamed).selects("maintainability/naming_contract"),
        "the declaration reaches the check"
    );
    let signature = ChangeEvidence::new().declaring(&[declared(
        Observation::SignatureChanged,
        "the Python signature changed",
    )]);
    assert!(signature.observed(Observation::SignatureChanged));

    // Reading file kinds and symbol sets is not language-bound, so a claim the
    // change contradicts is never believed.
    for observation in [
        Observation::TestChange,
        Observation::Migration,
        Observation::FormatChange,
        Observation::SymbolAdded,
        Observation::SymbolChanged,
        Observation::SoleCallerRemoved,
        Observation::StructureChange,
    ] {
        assert!(
            observation.always_read(),
            "`{observation:?}` is read from the change itself"
        );
        let claimed =
            ChangeEvidence::new().declaring(&[declared(observation, "the router says so")]);
        assert!(
            !claimed.observed(observation),
            "a declared `{observation:?}` is ignored"
        );
    }
}

#[test]
fn a_declaration_the_engine_also_read_is_redundant() {
    let document = Document::Object(vec![
        ("candidate_id", Document::Text("candidate-uuid")),
        ("commit", Document::Text("full-git-sha")),
        ("risk", Document::Text("medium")),
        (
            "reviews",
            Document::Array(vec![review(
                "maintainability",
                &["maintainability/naming_contract"],
            )]),
        ),
        ("skipped", Document::Array(Vec::new())),
        (
            "declared",
            Document::Array(vec![Document::Object(vec![
                ("observation", Document::Text("symbol_renamed")),
                ("reason", Document::Text("the definition was renamed")),
            ])]),
        ),
    ]);
    let plan = route::plan(&document).expect("the plan is valid routing work");

    // The engine read the rename, so the claim is redundant: it is not part of the
    // effective plan, and the check is selected once because the fact is read.
    let read = ChangeEvidence::new().observing(Observation::SymbolRenamed);
    assert_eq!(route::effective_declarations(&plan, &read).count(), 0);
    assert!(
        route::select(&route::evidence_for(&plan, &read))
            .selects("maintainability/naming_contract")
    );

    // With nothing read — a language the extractor does not parse — the claim is
    // what enables the check.
    let nothing = ChangeEvidence::new();
    assert_eq!(route::effective_declarations(&plan, &nothing).count(), 1);
    assert!(
        route::select(&route::evidence_for(&plan, &nothing))
            .selects("maintainability/naming_contract")
    );
}

#[test]
fn a_sentence_in_a_string_or_a_comment_is_not_code_substance() {
    // Both bodies arrive here from the verification report: each one only looks
    // substantial because a sentence inside it is counted as code.
    for body in [
        r#"{ return "account not available"; }"#,
        "{ /* standard default behavior */ return 0; }",
    ] {
        let dir = tempfile::tempdir().expect("create fixture directory");
        let repo = dir.path();
        git(repo, &["init", "-q", "-b", "main"]);
        write(
            repo,
            "src/payment.ts",
            &format!("export function paymentError() {body}\n"),
        );
        let base = commit(repo, "base");
        // The definition is deleted and an unrelated one appears in another file
        // with the same body.
        std::fs::remove_file(repo.join("src/payment.ts")).expect("remove the old file");
        write(
            repo,
            "src/audit.ts",
            &format!("export function auditError() {body}\n"),
        );
        let head = commit(repo, "replace the helper");

        let evidence = derived(repo, &base, &head);
        assert!(
            !evidence.observed(Observation::SymbolRenamed),
            "`{body}` carries no code substance: {:?}",
            evidence.observations().collect::<Vec<_>>()
        );
        assert!(
            evidence.observed(Observation::SymbolAdded),
            "the addition is reported for `{body}`"
        );
        assert!(
            route::select(&evidence).selects("maintainability/dead_code"),
            "dead_code follows the addition for `{body}`"
        );
    }
}

#[test]
fn a_body_that_needs_a_lexer_to_compare_is_never_paired() {
    // Each pair shares a name-less shape only for a scanner that reads regexes,
    // comments and string whitespace wrongly; the engine compares no bodies, so a
    // removal beside an addition stays exactly that.
    for (removed, added) in [
        (
            "export function matches(value) { const total = value.length; return /[//]/.test(value); }\n",
            "export function matchesAny(value) { const total = value.length; return /[//]/g.exec(value) && total; }\n",
        ),
        (
            "export function readFlag(state) { const total = state.count; return/*\n      */ total; }\n",
            "export function readTotal(state) { const total = state.count; return total; }\n",
        ),
        (
            "export function label(value) { const prefix = value.trim(); return prefix + \"first  second\"; }\n",
            "export function name(value) { const prefix = value.trim(); return prefix + \"first second\"; }\n",
        ),
    ] {
        let dir = tempfile::tempdir().expect("create fixture directory");
        let repo = dir.path();
        git(repo, &["init", "-q", "-b", "main"]);
        write(repo, "lib.ts", removed);
        let base = commit(repo, "base");
        write(repo, "lib.ts", added);
        let head = commit(repo, "replace the definition");

        let evidence = derived(repo, &base, &head);
        assert!(
            !evidence.observed(Observation::SymbolRenamed),
            "`{removed}` and `{added}` are two definitions: {:?}",
            evidence.observations().collect::<Vec<_>>()
        );
        assert!(
            evidence.observed(Observation::SymbolAdded),
            "the addition is reported for `{added}`"
        );
        assert!(
            route::select(&evidence).selects("maintainability/dead_code"),
            "dead_code follows the addition for `{added}`"
        );
    }
}

#[test]
fn a_move_to_a_definition_that_says_something_else_is_an_addition_too() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "billing.ts",
        "export function normalize() { return \"USD\"; }\n",
    );
    let base = commit(repo, "base");
    // The same name and kind arrive somewhere else with entirely different code.
    std::fs::remove_file(repo.join("billing.ts")).expect("remove the old file");
    write(
        repo,
        "server.ts",
        "export function normalize() { return 200; }\n",
    );
    let head = commit(repo, "replace normalize");

    let evidence = derived(repo, &base, &head);
    assert!(
        evidence.observed(Observation::SymbolRenamed),
        "the move is still reported as one: {:?}",
        evidence.observations().collect::<Vec<_>>()
    );
    assert!(
        evidence.observed(Observation::SymbolAdded),
        "different code is an addition beside the move: {:?}",
        evidence.observations().collect::<Vec<_>>()
    );
    assert!(
        route::select(&evidence).selects("maintainability/dead_code"),
        "dead_code is applicable to the addition"
    );
}

#[test]
fn whitespace_comment_and_crlf_inside_a_move_keep_the_addition() {
    let before = "export function normalize() {\n  return 1;\n}\n";
    for after in [
        "export function normalize() {\n  return 1;  \n}\n",
        "export function normalize() {\n    return 1;\n}\n",
        "export function normalize() {\n  // default\n  return 1;\n}\n",
        "export function normalize() {\n  return 1;\r\n}\n",
    ] {
        let dir = tempfile::tempdir().expect("create fixture directory");
        let repo = dir.path();
        git(repo, &["init", "-q", "-b", "base"]);
        write(repo, "billing.ts", before);
        let base = commit(repo, "base");
        std::fs::remove_file(repo.join("billing.ts")).expect("remove billing helper");
        write(repo, "server.ts", after);
        let head = commit(repo, "move");
        let evidence = derived(repo, &base, &head);
        assert!(evidence.observed(Observation::SymbolRenamed), "{after:?}");
        assert!(evidence.observed(Observation::SymbolAdded), "{after:?}");
        assert!(route::select(&evidence).selects("maintainability/dead_code"));
    }
}
