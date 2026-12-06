//! The native analysis module table: which modules exist, which are enabled when
//! nobody asked, and the status a module reports when it has no analyzer yet.
//!
//! Every expectation is read from FR-15 and from D1 and D5: each module can be
//! disabled independently, it reports one of exactly five statuses, and a module that
//! did not run states why instead of passing silently. Nothing here reads a commit,
//! starts a process or touches a store.

use reviewgraph_core::catalog;
use reviewgraph_core::native::{
    MODULES, ModuleId, ModuleState, ModuleStatus, module, module_of_check, result,
};

/// The modules and their documented default enablement, from D5.
const DOCUMENTED_DEFAULTS: &[(&str, bool)] = &[
    ("secrets", true),
    ("dependencies", true),
    ("rules", true),
    ("documentation", false),
    ("tests", false),
];

/// What the store records for a module nobody has run or changed yet.
fn unrecorded(definition: &reviewgraph_core::native::ModuleDefinition) -> ModuleState {
    ModuleState {
        enabled: definition.enabled_by_default(),
        version: definition.version(),
        last_status: None,
        last_reason: None,
    }
}

#[test]
fn the_module_set_is_closed_and_documented() {
    let names: Vec<&str> = ModuleId::ALL.iter().map(|id| id.as_str()).collect();
    assert_eq!(
        names,
        ["secrets", "dependencies", "rules", "documentation", "tests"],
        "the module ids are the closed set the field states"
    );
    assert_eq!(
        MODULES
            .iter()
            .map(|definition| definition.id())
            .collect::<Vec<_>>(),
        ModuleId::ALL.to_vec(),
        "the table holds every module once, in reporting order"
    );
    for id in ModuleId::ALL {
        assert_eq!(
            ModuleId::parse(id.as_str()),
            Some(id),
            "`{}` parses back to itself",
            id.as_str()
        );
        assert_eq!(module(id).id(), id, "the table answers by id");
    }
    // The exact spellings: the PRD's row names and any other casing name no module.
    for name in ["sast", "secrets ", "Secrets", "dependency", "doc", ""] {
        assert_eq!(ModuleId::parse(name), None, "`{name}` names no module");
    }
}

#[test]
fn every_module_carries_its_documented_default_and_its_own_checks() {
    let defaults: Vec<(&str, bool)> = MODULES
        .iter()
        .map(|definition| (definition.id().as_str(), definition.enabled_by_default()))
        .collect();
    assert_eq!(defaults, DOCUMENTED_DEFAULTS);

    let mut owned: Vec<&'static str> = Vec::new();
    for definition in MODULES {
        assert!(
            definition.version() >= 1,
            "`{}` has a version a judgement can name",
            definition.id().as_str()
        );
        assert!(
            !definition.checks().is_empty(),
            "`{}` names the checks its judgements cover",
            definition.id().as_str()
        );
        for check in definition.checks() {
            assert!(
                catalog::get(check).is_some(),
                "`{}` owns `{check}`, which is not a built-in check",
                definition.id().as_str()
            );
            assert!(
                !owned.contains(check),
                "`{check}` is owned by one module only"
            );
            owned.push(check);
            assert_eq!(
                module_of_check(check).map(|definition| definition.id()),
                Some(definition.id()),
                "the check answers with the module that owns it"
            );
        }
    }
    assert_eq!(
        module_of_check("resilience/slo_compliance"),
        None,
        "a check no module analyzes belongs to no module"
    );
}

#[test]
fn the_status_set_is_exactly_the_five_the_field_states() {
    let names: Vec<&str> = ModuleStatus::ALL.iter().map(|s| s.as_str()).collect();
    assert_eq!(
        names,
        ["completed", "skipped", "unsupported", "failed", "stale"]
    );
    for status in ModuleStatus::ALL {
        assert_eq!(ModuleStatus::parse(status.as_str()), Some(status));
        assert_eq!(
            status.is_completed(),
            status == ModuleStatus::Completed,
            "only `completed` is a completed module"
        );
    }
    // A check's outcome is not a module's status: these spellings name no status.
    for name in [
        "passed",
        "not_applicable",
        "inconclusive",
        "done",
        "Pending",
        "",
    ] {
        assert_eq!(ModuleStatus::parse(name), None, "`{name}` names no status");
    }
}

#[test]
fn a_module_with_no_analyzer_reports_unsupported_and_names_itself() {
    let secrets = module(ModuleId::Secrets);
    let computed = result(secrets, &unrecorded(secrets));
    assert_eq!(computed.status, ModuleStatus::Unsupported);
    assert!(computed.enabled);
    assert_eq!(computed.version, secrets.version());
    let reason = computed.reason.expect("an unsupported module states why");
    assert!(reason.contains("no analyzer"), "{reason}");
    assert!(reason.contains("secrets"), "{reason}");
    assert!(
        computed.judgements.is_empty(),
        "a module with no analyzer produces no judgement"
    );
}

#[test]
fn a_disabled_module_reports_skipped_even_when_it_has_a_result() {
    let rules = module(ModuleId::Rules);
    let disabled = ModuleState {
        enabled: false,
        version: rules.version(),
        last_status: Some(ModuleStatus::Completed),
        last_reason: None,
    };
    let computed = result(rules, &disabled);
    assert_eq!(computed.status, ModuleStatus::Skipped);
    assert!(!computed.enabled);
    let reason = computed.reason.expect("a skipped module states why");
    assert!(reason.contains("rules"), "{reason}");
    assert!(reason.contains("disabled"), "{reason}");
}

#[test]
fn a_module_version_moved_since_the_result_reports_stale() {
    let dependencies = module(ModuleId::Dependencies);
    let moved = ModuleState {
        enabled: true,
        version: dependencies.version() + 1,
        last_status: None,
        last_reason: None,
    };
    let computed = result(dependencies, &moved);
    assert_eq!(computed.status, ModuleStatus::Stale);
    let reason = computed.reason.expect("a stale module states why");
    assert!(
        reason.contains(&dependencies.version().to_string()),
        "the reason names the version the engine declares: {reason}"
    );
    assert!(
        reason.contains(&(dependencies.version() + 1).to_string()),
        "the reason names the version the store recorded: {reason}"
    );
}

#[test]
fn a_result_recorded_at_the_declared_version_reports_itself() {
    let tests = module(ModuleId::Tests);
    let recorded = ModuleState {
        enabled: true,
        version: tests.version(),
        last_status: Some(ModuleStatus::Failed),
        last_reason: Some("the pinned tree carries no readable test root".to_owned()),
    };
    let computed = result(tests, &recorded);
    assert_eq!(computed.status, ModuleStatus::Failed);
    assert_eq!(
        computed.reason.as_deref(),
        Some("the pinned tree carries no readable test root")
    );
    assert_eq!(computed.version, tests.version());
}
