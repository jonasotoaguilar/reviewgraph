//! The versioned check catalog of FR-28.
//!
//! The v1 identities of FR-05 must keep resolving exactly as before, while the
//! eight v2 additions carry the question, applicability, required evidence,
//! finding condition and invalidation dependencies their rows state. The
//! outcome rules are explicit: `not_applicable` and `inconclusive` exist, and
//! neither is a pass.

use reviewgraph_core::catalog::{
    self, AppliesWhen, CATALOG_VERSION, CHECKS, CatalogError, CheckRecord, Evidence,
    FindingCondition, Observation, Outcome, OutcomeRules,
};
use reviewgraph_core::contract::CHECK_OUTCOMES;

/// The v1 catalog identities of FR-05, in the order the PRD lists them.
const V1_CHECKS: &[&str] = &[
    "security/authentication",
    "security/session_security",
    "security/authorization",
    "security/tenant_isolation",
    "security/sql_injection",
    "security/command_injection",
    "security/xss",
    "security/ssrf",
    "security/path_traversal",
    "security/unsafe_deserialization",
    "security/input_validation",
    "security/secret_exposure",
    "security/sensitive_data",
    "security/crypto",
    "security/security_configuration",
    "security/dependency_risk",
    "security/resource_abuse",
    "security/ai_trust_boundary",
    "correctness/behavior_contract",
    "correctness/business_invariants",
    "correctness/edge_cases",
    "correctness/state_transitions",
    "correctness/api_compatibility",
    "correctness/data_integrity",
    "correctness/transaction_semantics",
    "correctness/ordering_idempotency",
    "correctness/regression_tests",
    "resilience/error_propagation",
    "resilience/timeout_cancellation",
    "resilience/retry_backoff",
    "resilience/partial_failure",
    "resilience/recovery",
    "resilience/concurrency_safety",
    "resilience/resource_cleanup",
    "resilience/observability",
    "resilience/degradation",
    "resilience/failure_tests",
    "maintainability/architecture_boundaries",
    "maintainability/coupling_cohesion",
    "maintainability/complexity",
    "maintainability/duplication",
    "maintainability/abstraction_fit",
    "maintainability/interface_clarity",
    "maintainability/testability",
    "maintainability/documentation_contract",
    "performance/algorithmic_complexity",
    "performance/query_efficiency",
    "performance/io_roundtrips",
    "performance/memory_allocation",
    "performance/cache_behavior",
    "performance/contention",
    "performance/hot_path",
    "performance/scaling",
    "performance/benchmark_regression",
];

/// The eight v2 rows of FR-05, with the exact purpose the table states.
const V2_CHECKS: &[(&str, &str, &str)] = &[
    (
        "correctness/test_implementation_coupling",
        "correctness",
        "Do the tests assert behavior, or private structure that can change without changing behavior?",
    ),
    (
        "correctness/test_determinism",
        "correctness",
        "Can the test produce different results across runs or environments?",
    ),
    (
        "maintainability/test_scope_cost",
        "maintainability",
        "Is an end-to-end test standing in for cheaper coverage with no added risk coverage?",
    ),
    (
        "maintainability/dead_code",
        "maintainability",
        "Is code unreachable, unused, or superseded?",
    ),
    (
        "maintainability/naming_contract",
        "maintainability",
        "Do names hide or contradict the intent of the entity?",
    ),
    (
        "resilience/rollback_reversibility",
        "resilience",
        "Can the change be undone or rolled back safely?",
    ),
    (
        "resilience/slo_compliance",
        "resilience",
        "Does the change violate a defined SLO?",
    ),
    (
        "performance/unmeasured_optimization",
        "performance",
        "Does the change claim a performance effect without evidence?",
    ),
];

fn record(id: &str) -> &'static CheckRecord {
    catalog::get(id).unwrap_or_else(|| panic!("the catalog defines `{id}`"))
}

#[test]
fn every_v1_identifier_still_resolves() {
    for id in V1_CHECKS {
        assert!(catalog::known(id), "`{id}` still resolves");
        let record = record(id);
        assert_eq!(record.id, *id);
        let lens = id.split('/').next().expect("a namespaced id");
        assert_eq!(record.lens, lens, "`{id}` keeps its lens");
    }

    // The v1 identities are a subset, not the whole catalog.
    assert_eq!(V1_CHECKS.len(), 54);
}

#[test]
fn every_v2_check_carries_the_record_its_row_states() {
    for (id, lens, purpose) in V2_CHECKS {
        assert!(catalog::known(id), "`{id}` is in the catalog");
        let record = record(id);

        assert_eq!(record.id, *id);
        assert_eq!(
            record.version(),
            format!("{:016x}", record.digest()),
            "`{id}` carries the digest of its own definition as its version"
        );
        assert_eq!(record.lens, *lens, "`{id}` belongs to `{lens}`");
        assert_eq!(record.purpose, *purpose, "`{id}` keeps the table question");

        assert!(
            !record.applies_when.text().trim().is_empty(),
            "`{id}` states when it applies"
        );
        assert!(
            !record.applies_when.observations().is_empty(),
            "`{id}` names the observations selection reads"
        );
        assert!(
            !record.evidence_required.is_empty(),
            "`{id}` names required evidence"
        );
        for evidence in record.evidence_required {
            assert!(
                !evidence.id.trim().is_empty() && !evidence.description.trim().is_empty(),
                "`{id}` names each evidence item"
            );
        }
        assert!(
            !record.finding_requires.is_empty(),
            "`{id}` states when a finding is allowed"
        );
        for condition in record.finding_requires {
            assert!(
                !condition.condition.trim().is_empty(),
                "`{id}` states the finding condition"
            );
            assert!(
                !condition.requires.is_empty(),
                "`{id}` requires named evidence before a finding"
            );
            for named in condition.requires {
                assert!(
                    record
                        .evidence_required
                        .iter()
                        .any(|evidence| evidence.id == *named),
                    "`{id}` finding evidence `{named}` is declared by the record"
                );
            }
        }
        assert!(
            !record.invalidation.is_empty(),
            "`{id}` declares the dependencies T4 invalidates"
        );
        for dependency in record.invalidation {
            assert!(
                !dependency.trim().is_empty(),
                "`{id}` names each invalidation dependency"
            );
        }
    }
}

#[test]
fn slo_compliance_does_not_apply_without_an_slo() {
    let slo = record("resilience/slo_compliance");
    assert!(
        slo.outcomes.not_applicable.contains("no SLO"),
        "not_applicable names the missing SLO: {}",
        slo.outcomes.not_applicable
    );
    assert!(
        slo.applies_when.text().contains("SLO is defined"),
        "applicability requires a defined SLO: {}",
        slo.applies_when.text()
    );
}

#[test]
fn a_missing_benchmark_is_not_by_itself_a_regression() {
    let unmeasured = record("performance/unmeasured_optimization");
    assert!(
        unmeasured
            .outcomes
            .failed
            .contains("absence of a benchmark is not by itself a regression"),
        "the failed rule says so: {}",
        unmeasured.outcomes.failed
    );
    assert!(
        unmeasured
            .evidence_required
            .iter()
            .any(|evidence| evidence.id == "benchmark-measurement"),
        "the measurement is required evidence, not a finding on its own"
    );
}

#[test]
fn the_outcome_set_distinguishes_all_four_outcomes() {
    assert_eq!(
        Outcome::ALL
            .iter()
            .map(|outcome| outcome.as_str())
            .collect::<Vec<_>>(),
        CHECK_OUTCOMES
    );

    let distinct = Outcome::ALL
        .iter()
        .map(|outcome| outcome.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(distinct.len(), 4, "each outcome is its own state");

    for outcome in Outcome::ALL {
        assert_eq!(
            outcome.is_pass(),
            outcome == Outcome::Passed,
            "only `passed` is a pass, not `{}`",
            outcome.as_str()
        );
    }

    // Every combination of outcomes is a pass only when `passed` is in it.
    for mask in 0u8..16 {
        let combination: Vec<Outcome> = Outcome::ALL
            .iter()
            .enumerate()
            .filter(|(index, _)| mask & (1 << index) != 0)
            .map(|(_, outcome)| *outcome)
            .collect();
        assert_eq!(
            catalog::is_pass(&combination),
            combination.contains(&Outcome::Passed),
            "{combination:?} is not a pass by itself"
        );
    }

    for check in CHECKS {
        assert!(!check.outcomes.passed.trim().is_empty());
        assert!(!check.outcomes.failed.trim().is_empty());
        assert!(!check.outcomes.not_applicable.trim().is_empty());
        assert!(!check.outcomes.inconclusive.trim().is_empty());
        assert!(
            check.outcomes.not_applicable.contains("not a pass"),
            "`{}` keeps not_applicable out of pass",
            check.id
        );
        assert!(
            check.outcomes.inconclusive.contains("not a pass"),
            "`{}` keeps inconclusive out of pass",
            check.id
        );
    }
}

#[test]
fn a_record_without_evidence_or_a_finding_condition_is_rejected() {
    let original = *record("correctness/test_determinism");

    let without_evidence = CheckRecord {
        evidence_required: &[],
        ..original
    };
    assert!(
        without_evidence.validate().is_err(),
        "empty evidence is not a record"
    );
    assert!(catalog::validate(&[without_evidence]).is_err());

    let without_finding = CheckRecord {
        finding_requires: &[],
        ..original
    };
    assert!(
        without_finding.validate().is_err(),
        "an empty finding condition is not a record"
    );
    assert!(catalog::validate(&[without_finding]).is_err());

    // A finding may only rest on evidence the record names.
    let unnamed_evidence = CheckRecord {
        finding_requires: &[FindingCondition {
            condition: "the defect is shown",
            requires: &["evidence-the-record-does-not-name"],
        }],
        ..original
    };
    assert!(
        unnamed_evidence.validate().is_err(),
        "a finding cannot rest on unnamed evidence"
    );

    // A named but empty evidence item is not evidence either.
    let empty_item = CheckRecord {
        evidence_required: &[Evidence {
            id: "test-source",
            description: "",
        }],
        ..original
    };
    assert!(empty_item.validate().is_err());
}

#[test]
fn every_v2_finding_requires_the_evidence_its_row_names() {
    for (id, _, _) in V2_CHECKS {
        let record = record(id);
        let declared: std::collections::BTreeSet<&str> = record
            .evidence_required
            .iter()
            .map(|evidence| evidence.id)
            .collect();
        let required: std::collections::BTreeSet<&str> = record
            .finding_requires
            .iter()
            .flat_map(|condition| condition.requires.iter().copied())
            .collect();
        assert_eq!(
            required, declared,
            "`{id}` can only find on the evidence its row names"
        );
    }

    // Documenting that no measurement was taken satisfies the benchmark
    // evidence; requiring an artifact would make the no-measurement branch
    // impossible to judge.
    let benchmark = record("performance/unmeasured_optimization")
        .evidence_required
        .iter()
        .find(|evidence| evidence.id == "benchmark-measurement")
        .expect("the row names benchmark evidence");
    assert!(
        benchmark.description.contains("no measurement is present"),
        "documenting no measurement is enough: {}",
        benchmark.description
    );
}

#[test]
fn the_required_evidence_of_a_record_is_every_entry_it_declares() {
    // The gate reads this mapping to know what a claim has to name, so it resolves
    // every declared entry and nothing the record does not declare.
    for check in CHECKS {
        let declared: Vec<&str> = check
            .evidence_required
            .iter()
            .map(|evidence| evidence.id)
            .collect();
        assert_eq!(
            catalog::required_evidence(check),
            declared,
            "`{}` requires exactly the evidence it declares",
            check.id
        );
    }

    // The rows the recheck named: each of these entries is a distinct requirement,
    // not an alternative to another.
    assert_eq!(
        catalog::required_evidence(record("maintainability/dead_code")),
        ["reachability", "entrypoints-exports", "dynamic-dispatch"]
    );
    assert_eq!(
        catalog::required_evidence(record("resilience/slo_compliance")),
        ["slo-definition", "covered-path", "measured-impact"]
    );
    // A v1 group names one label for the checks that share it.
    assert_eq!(
        catalog::required_evidence(record("security/authorization")),
        ["identity-paths"]
    );
}

#[test]
fn a_lens_outside_the_registered_five_is_rejected() {
    let original = *record("resilience/slo_compliance");

    let unregistered = CheckRecord {
        id: "observability/slo_compliance",
        lens: "observability",
        ..original
    };
    let error = unregistered
        .validate()
        .expect_err("a lens the catalog does not register is not a record");
    let message = format!("{error:?}");
    assert!(message.contains("observability"), "{message}");

    let wrong_namespace = CheckRecord {
        lens: "correctness",
        ..original
    };
    let error = wrong_namespace
        .validate()
        .expect_err("the lens must also own the identifier's namespace");
    let message = format!("{error:?}");
    assert!(message.contains("correctness"), "{message}");
}

#[test]
fn performance_applicability_covers_contention_and_keeps_the_timing_guardrail() {
    let contention = record("performance/contention");
    assert!(
        contention.applies_when.text().contains("contention"),
        "a contention-only change reaches the check: {}",
        contention.applies_when.text()
    );
    assert!(
        contention
            .evidence_required
            .iter()
            .any(|evidence| evidence.description.contains("no invented timings")),
        "the Performance row keeps its no-invented-timings guardrail"
    );
}

#[test]
fn an_outcome_rule_may_not_name_another_outcome() {
    let original = *record("correctness/test_determinism");
    let contradictory = CheckRecord {
        outcomes: OutcomeRules {
            not_applicable: "the check passed without the required evidence",
            ..original.outcomes
        },
        ..original
    };
    let error = contradictory
        .validate()
        .expect_err("a not_applicable rule cannot say the check passed");
    let message = format!("{error:?}");
    assert!(message.contains("not_applicable"), "{message}");
    assert!(message.contains("passed"), "{message}");
}

fn rule_naming(outcome: Outcome, text: &'static str, base: OutcomeRules) -> OutcomeRules {
    match outcome {
        Outcome::Passed => OutcomeRules {
            passed: text,
            ..base
        },
        Outcome::Failed => OutcomeRules {
            failed: text,
            ..base
        },
        Outcome::NotApplicable => OutcomeRules {
            not_applicable: text,
            ..base
        },
        Outcome::Inconclusive => OutcomeRules {
            inconclusive: text,
            ..base
        },
    }
}

/// Each outcome's spelling in lowercase and uppercase.
const OUTCOME_CASES: &[(&'static str, &'static str)] = &[
    ("passed", "PASSED"),
    ("failed", "FAILED"),
    ("not_applicable", "NOT_APPLICABLE"),
    ("inconclusive", "INCONCLUSIVE"),
];

#[test]
fn outcome_prose_names_another_outcome_only_case_insensitively_and_whole() {
    let original = *record("correctness/test_determinism");

    for (lower, upper) in OUTCOME_CASES {
        let named = Outcome::ALL
            .iter()
            .find(|outcome| outcome.as_str() == *lower)
            .copied()
            .expect("a known outcome spelling");

        // A rule may name its own outcome in any casing.
        for text in [*lower, *upper] {
            let record = CheckRecord {
                outcomes: rule_naming(named, text, original.outcomes),
                ..original
            };
            record.validate().unwrap_or_else(|error| {
                panic!(
                    "`{}` naming itself in {text:?} is fine: {error:?}",
                    named.as_str()
                )
            });
        }

        // Every other outcome is refused in either casing.
        for held in Outcome::ALL {
            if held == named {
                continue;
            }
            for text in [*lower, *upper] {
                let record = CheckRecord {
                    outcomes: rule_naming(held, text, original.outcomes),
                    ..original
                };
                match record.validate() {
                    Err(CatalogError::ContradictoryOutcome { outcome, names, .. }) => {
                        assert_eq!(outcome, held.as_str());
                        assert_eq!(names, named.as_str());
                    }
                    other => panic!(
                        "`{}` naming `{}` in {text:?} was accepted: {other:?}",
                        held.as_str(),
                        named.as_str()
                    ),
                }
            }
        }
    }
}

#[test]
fn outcome_prose_with_punctuation_still_names_the_outcome() {
    let original = *record("correctness/test_determinism");
    for text in [
        "Record (PASSED),",
        "Record \"Passed\"!",
        "the result: passed.",
    ] {
        let record = CheckRecord {
            outcomes: rule_naming(Outcome::Failed, text, original.outcomes),
            ..original
        };
        assert!(
            matches!(
                record.validate(),
                Err(CatalogError::ContradictoryOutcome {
                    outcome: "failed",
                    names: "passed",
                    ..
                })
            ),
            "{text:?} names passed"
        );
    }
}

#[test]
fn a_word_merely_containing_an_outcome_is_not_a_name() {
    let original = *record("correctness/test_determinism");
    let cases: &[(Outcome, &'static str)] = &[
        (Outcome::Failed, "the unsurpassed baseline"),
        (Outcome::Passed, "the unfailed attempt"),
        (Outcome::Passed, "not_applicable_extra is documentation"),
        (Outcome::Passed, "inconclusively reported"),
        (Outcome::Failed, "the suite passes"),
    ];
    for (held, text) in cases {
        let record = CheckRecord {
            outcomes: rule_naming(*held, text, original.outcomes),
            ..original
        };
        record
            .validate()
            .unwrap_or_else(|error| panic!("{text:?} does not name an outcome: {error:?}"));
    }
}

#[test]
fn the_catalog_version_is_exposed_and_stable() {
    assert_eq!(CATALOG_VERSION, 2);
    assert_eq!(catalog::version(), CATALOG_VERSION);
    assert!(
        CHECKS
            .iter()
            .all(|check| check.version() == format!("{:016x}", check.digest())),
        "every record carries its own digest, not the catalog's label"
    );
    assert_eq!(CHECKS.len(), V1_CHECKS.len() + V2_CHECKS.len());
    catalog::validate(CHECKS).expect("the built-in catalog validates");
}

#[test]
fn unicode_boundaries_do_not_hide_a_standalone_outcome() {
    let mut check = *record("security/authentication");
    for prose in ["Record \u{200b}PASSED", "Record PASSED\u{a0}"] {
        check.outcomes.failed = prose;
        assert_eq!(
            check.validate(),
            Err(CatalogError::ContradictoryOutcome {
                check: check.id,
                outcome: "failed",
                names: "passed",
            })
        );
    }
    check.outcomes.failed = "Record éPASSEDβ";
    assert_eq!(check.validate(), Ok(()));
}

#[test]
fn every_observation_round_trips_through_its_contract_name() {
    let names: Vec<&str> = Observation::names().collect();
    assert_eq!(names.len(), 27, "every observation has a name");
    let unique: std::collections::BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(
        unique.len(),
        names.len(),
        "no two observations share a name"
    );
    for observation in Observation::ALL {
        assert_eq!(
            Observation::from_name(observation.name()),
            Some(*observation),
            "`{}` round-trips",
            observation.name()
        );
    }
    assert_eq!(Observation::from_name("feels_risky"), None);
    assert_eq!(
        Observation::from_name("TestChange"),
        None,
        "names are exact"
    );
}

#[test]
fn the_engine_reads_only_the_observations_the_committed_diff_answers() {
    // What the engine always reads from the change itself: a plan cannot claim one
    // of these, because the change would contradict it.
    let always: Vec<&str> = Observation::ALL
        .iter()
        .filter(|observation| observation.always_read())
        .map(|observation| observation.name())
        .collect();
    assert_eq!(
        always,
        [
            "structure_change",
            "test_change",
            "symbol_added",
            "symbol_changed",
            "sole_caller_removed",
            "migration",
            "format_change",
        ]
    );

    // What the engine reads only from the definitions it parses, so a router may
    // still declare it for a language the extractor does not read.
    let parsed: Vec<&str> = Observation::ALL
        .iter()
        .filter(|observation| observation.parsed())
        .map(|observation| observation.name())
        .collect();
    assert_eq!(parsed, ["symbol_renamed", "signature_changed"]);

    // The two sets are disjoint: an observation is either one the change always
    // reads, one only the parsed diff reads, or neither.
    for observation in Observation::ALL {
        assert!(
            !(observation.always_read() && observation.parsed()),
            "`{}` is in exactly one of the two read sets",
            observation.name()
        );
    }
}

#[test]
fn an_outcome_is_read_from_its_contract_spelling_and_nothing_else() {
    for outcome in Outcome::ALL {
        assert_eq!(
            Outcome::from_name(outcome.as_str()),
            Some(outcome),
            "`{}` round-trips",
            outcome.as_str()
        );
    }
    assert_eq!(Outcome::from_name("PASSED"), None, "spellings are exact");
    assert_eq!(Outcome::from_name("pass"), None);
    assert_eq!(Outcome::from_name("not-applicable"), None);
    assert_eq!(Outcome::from_name(""), None);
}

#[test]
fn every_invalidation_dependency_states_the_part_of_the_change_it_reads() {
    // The prose is FR-05's wording for a reader; invalidation needs the read, so
    // every declared dependency states whether it resolves to symbols, files or
    // both. A dependency that states neither cannot be recorded against a change.
    for record in CHECKS {
        for dependency in record.invalidation {
            let kinds = catalog::dependency_kinds(dependency);
            assert!(
                kinds.is_some_and(|kinds| !kinds.is_empty()),
                "`{}` dependency `{dependency}` states what it reads",
                record.id
            );
        }
    }
    assert_eq!(
        catalog::dependency_kinds("a dependency no record declares"),
        None
    );

    // A record that declares a dependency the catalog cannot resolve is not a
    // usable definition, so editing the prose cannot silently lose the read.
    let mut record = *catalog::get("correctness/behavior_contract").expect("the record resolves");
    record.invalidation = &["a dependency no record declares"];
    assert_eq!(
        record.validate(),
        Err(CatalogError::UnclassifiedDependency {
            check: "correctness/behavior_contract",
            dependency: "a dependency no record declares",
        })
    );
}

const DIFFERENT_CRITERIA: AppliesWhen =
    AppliesWhen::new("a different criterion", &[Observation::TestChange]);
const DIFFERENT_EVIDENCE: &[Evidence] = &[Evidence::new("test-source", "different evidence")];
const DIFFERENT_FINDING: &[FindingCondition] = &[FindingCondition {
    condition: "a different finding",
    requires: &["test-source"],
}];
const DIFFERENT_INVALIDATION: &[&str] = &["callers"];

#[test]
fn a_checks_version_is_the_digest_of_its_own_definition() {
    let record = *catalog::get("correctness/test_determinism").expect("the record resolves");
    assert_eq!(record.version(), format!("{:016x}", record.digest()));
    assert_eq!(record.version().len(), 16, "the version is a 64-bit digest");
    assert_eq!(
        record.version(),
        catalog::get("correctness/test_determinism")
            .expect("the record resolves")
            .version(),
        "the same definition has the same version"
    );
    assert_ne!(
        record.version(),
        catalog::get("correctness/test_implementation_coupling")
            .expect("the record resolves")
            .version(),
        "two definitions with different behaviour are different versions"
    );

    // Every field that decides behaviour moves the version.
    let mut edited = record;
    edited.purpose = "a different purpose";
    assert_ne!(edited.version(), record.version(), "purpose decides");

    let mut edited = record;
    edited.applies_when = DIFFERENT_CRITERIA;
    assert_ne!(edited.version(), record.version(), "applicability decides");

    let mut edited = record;
    edited.evidence_required = DIFFERENT_EVIDENCE;
    assert_ne!(edited.version(), record.version(), "evidence decides");

    let mut edited = record;
    edited.finding_requires = DIFFERENT_FINDING;
    assert_ne!(
        edited.version(),
        record.version(),
        "finding conditions decide"
    );

    let mut edited = record;
    edited.outcomes = OutcomeRules {
        passed: "a different pass",
        ..OutcomeRules::standard()
    };
    assert_ne!(edited.version(), record.version(), "outcome rules decide");

    let mut edited = record;
    edited.invalidation = DIFFERENT_INVALIDATION;
    assert_ne!(
        edited.version(),
        record.version(),
        "editing the invalidation list moves the version"
    );

    // Identity is not behaviour: a renamed or moved check keeps its version.
    let mut renamed = record;
    renamed.id = "correctness/another_check";
    renamed.lens = "maintainability";
    assert_eq!(
        renamed.version(),
        record.version(),
        "the identifier and lens are identity, not behaviour"
    );
}

#[test]
fn every_declared_file_dependency_names_a_path_kind() {
    use reviewgraph_core::catalog::{DependencyKind, dependency_kinds};
    use reviewgraph_core::paths::PathKind;

    // A file dependency is a path kind, so the whole rule is "any file of this kind
    // that changed invalidates the unit".
    for (dependency, expected) in [
        ("test file symbols", vec![PathKind::Test]),
        ("test symbols", vec![PathKind::Test]),
        (
            "the external inputs they touch",
            vec![
                PathKind::Test,
                PathKind::Data,
                PathKind::Environment,
                PathKind::Configuration,
            ],
        ),
        ("fixtures and setup", vec![PathKind::Fixture]),
        ("benchmark artifacts", vec![PathKind::Benchmark]),
        (
            "configuration and dependency versions",
            vec![PathKind::Configuration],
        ),
        ("deployment configuration", vec![PathKind::Configuration]),
        (
            "SLO definitions",
            vec![PathKind::Configuration, PathKind::Slo],
        ),
        (
            "schema and format versions",
            vec![PathKind::Migration, PathKind::Format],
        ),
        (
            "conventions and documentation",
            vec![PathKind::Documentation],
        ),
    ] {
        let kinds = dependency_kinds(dependency).expect("the dependency is declared");
        let mut path_kinds: Vec<PathKind> = kinds
            .iter()
            .flat_map(|kind| kind.path_kinds())
            .copied()
            .collect();
        path_kinds.sort();
        path_kinds.dedup();
        let mut expected = expected;
        expected.sort();
        assert_eq!(path_kinds, expected, "`{dependency}` names its path kinds");
    }

    // A symbol dependency names no path kind.
    assert_eq!(DependencyKind::Symbols.path_kinds(), &[]);
    assert_eq!(DependencyKind::TestSymbols.path_kinds(), &[]);
    assert_eq!(DependencyKind::SourceSymbols.path_kinds(), &[]);
    assert_eq!(DependencyKind::FormatSymbols.path_kinds(), &[]);
}

/// How wide each kind of path dependency is, stated as numbers.
///
/// Data, configuration and the environment are separate kinds, and a test declares all
/// of them: it may read any configuration file and the engine cannot know which, so a
/// configuration change re-judges it. Pinning the numbers makes widening or silently
/// narrowing the classification a visible change.
#[test]
fn the_fan_out_of_every_path_kind_is_stated_as_numbers() {
    use std::collections::BTreeSet;

    use reviewgraph_core::catalog::{CHECKS, CheckRecord, dependency_kinds};
    use reviewgraph_core::paths::{PathKind, path_kinds};

    fn declared(record: &CheckRecord) -> BTreeSet<PathKind> {
        record
            .invalidation
            .iter()
            .filter_map(|dependency| dependency_kinds(dependency))
            .flatten()
            .flat_map(|kind| kind.path_kinds())
            .copied()
            .collect()
    }

    fn staled_by(probe: &str) -> Vec<&'static str> {
        let kinds = path_kinds(probe);
        CHECKS
            .iter()
            .filter(|record| !declared(record).is_disjoint(&kinds))
            .map(|record| record.id)
            .collect()
    }

    for (probe, expected) in [
        // Build and runtime configuration, which the test check declares too.
        ("package.json", 11),
        ("pom.xml", 11),
        ("Cargo.toml", 11),
        ("config/sample.yaml", 11),
        (".github/workflows/ci.yml", 11),
        ("config/slo.yaml", 11),
        // The runtime environment, which is its own scope.
        (concat!(".", "en", "v.local"), 11),
        // A committed fixture regenerated on every build.
        ("testdata/build.csv", 1),
        ("fixtures/sample.csv", 1),
        // Ordinary data.
        ("data/sample.csv", 1),
        ("data/seed.dat", 1),
        ("tests/fixtures/sample.json", 3),
        // A migration.
        ("db/migrations/001_add.sql", 1),
        // Documentation.
        ("notes/lunch.md", 9),
    ] {
        let staled = staled_by(probe);
        assert_eq!(
            staled.len(),
            expected,
            "`{probe}` ({:?}) stales {staled:?} of {} checks",
            path_kinds(probe),
            CHECKS.len()
        );
    }

    // Data, fixture and migration churn move one check and nothing in the security
    // lens; documentation moves the maintainability lens.
    for probe in [
        "testdata/build.csv",
        "fixtures/sample.csv",
        "data/sample.csv",
        "data/seed.dat",
    ] {
        let staled = staled_by(probe);
        assert!(
            staled.contains(&"correctness/test_determinism"),
            "`{probe}` stales the test check: {staled:?}"
        );
        assert!(
            !staled.iter().any(|check| check.starts_with("security/")),
            "ordinary data churn does not stale a security judgement: {staled:?}"
        );
    }

    // Configuration moves the security lens and the test check: a test may read any
    // configuration file, and the engine cannot know which.
    let configuration = staled_by("package.json");
    assert!(
        configuration
            .iter()
            .any(|check| check.starts_with("security/")),
        "a configuration change moves the security lens: {configuration:?}"
    );
    assert!(
        configuration.contains(&"correctness/test_determinism"),
        "a configuration change re-judges the test check: {configuration:?}"
    );

    // The environment is its own scope: the test check declares it and the security
    // lens still sees the same file as configuration.
    let environment = staled_by(concat!(".", "en", "v.local"));
    assert!(
        environment.contains(&"correctness/test_determinism"),
        "an environment file stales the test that reads the environment: {environment:?}"
    );
    assert!(
        environment
            .iter()
            .any(|check| check.starts_with("security/")),
        "an environment file is still a sensitive asset: {environment:?}"
    );

    // A build definition is configuration even though generic XML is data.
    assert!(staled_by("pom.xml").contains(&"security/dependency_risk"));
    assert!(staled_by("pom.xml").contains(&"resilience/rollback_reversibility"));

    // A note is documentation and nothing else.
    let note = staled_by("notes/lunch.md");
    assert!(
        note.iter()
            .all(|check| check.starts_with("maintainability/")),
        "a note moves only the maintainability lens: {note:?}"
    );
}

#[test]
fn a_checks_version_covers_the_resolved_scopes_not_only_the_declaration_text() {
    // The versions these checks carried before the resolved dependency kinds were
    // hashed. A row stored under one of them was judged under a different mapping, so
    // it must not stay current: the mapping change alone has to move the version.
    for (check, pre_split) in [
        ("correctness/test_determinism", "e4263c98a24e415c"),
        ("resilience/rollback_reversibility", "f9ba880b3b70ae89"),
        ("security/crypto", "ba5431c2918c3782"),
    ] {
        let version = reviewgraph_core::catalog::get(check)
            .expect("the check is installed")
            .version();
        assert_ne!(
            version, pre_split,
            "`{check}`'s version must move when its resolved scopes change"
        );
    }
}
