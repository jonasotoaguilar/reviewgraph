//! Lens manifests and reviewer prompts derived from the check catalog of FR-28.
//!
//! Nothing here is stored: a manifest is derived from the check records every
//! time it is asked for, and the prompt is rendered from that same manifest, so
//! a record that changes changes both. An unregistered lens is refused, and a
//! check a lens owns without a record is an error rather than a silent absence.

use std::collections::BTreeSet;

use reviewgraph_core::catalog::{
    self, AppliesWhen, CATALOG_VERSION, CHECKS, CheckRecord, Evidence, FindingCondition,
    Observation, Outcome, OutcomeRules,
};
use reviewgraph_core::contract::LENSES;
use reviewgraph_core::manifest::{ManifestError, lens_manifest, manifest_of, validate_ownership};

/// The evidence and finding condition the drift test substitutes.
const CHANGED_EVIDENCE: &[Evidence] = &[Evidence::new(
    "test-source",
    "the test source and its run history",
)];
const CHANGED_FINDING: &[FindingCondition] = &[FindingCondition {
    condition: "Two runs of the same test disagree",
    requires: &["test-source"],
}];

/// The identifiers the records of `lens` own, in catalog order.
fn owned_ids<'a>(lens: &str, checks: &'a [CheckRecord]) -> Vec<&'a str> {
    checks
        .iter()
        .filter(|record| record.lens == lens)
        .map(|record| record.id)
        .collect()
}

#[test]
fn a_lens_manifest_lists_exactly_the_checks_that_lens_owns() {
    let mut everything: Vec<&str> = Vec::new();

    for lens in LENSES {
        let manifest = lens_manifest(lens).unwrap_or_else(|error| panic!("`{lens}`: {error}"));
        assert_eq!(manifest.lens, *lens, "the manifest names its lens");
        assert_eq!(
            manifest.catalog_version, CATALOG_VERSION,
            "the manifest is versioned with the catalog"
        );

        let expected = owned_ids(lens, CHECKS);
        let listed: Vec<&str> = manifest.checks.iter().map(|check| check.id).collect();
        let mut sorted = listed.clone();
        sorted.sort_unstable();
        assert_eq!(listed, sorted, "`{lens}` lists its checks in id order");
        assert_eq!(
            listed.len(),
            expected.len(),
            "`{lens}` lists every check it owns and nothing else"
        );
        for id in &expected {
            assert!(listed.contains(id), "`{lens}` lists `{id}`");
        }
        for check in &manifest.checks {
            assert_eq!(
                check.lens, *lens,
                "`{}` is not another lens's check",
                check.id
            );
            assert!(
                check.id.starts_with(&format!("{lens}/")),
                "`{}` stays inside the `{lens}` namespace",
                check.id
            );
        }
        everything.extend(listed);
    }

    // Every catalog record reaches exactly one manifest, so the five manifests
    // cover the catalog without overlap.
    let unique: BTreeSet<&str> = everything.iter().copied().collect();
    assert_eq!(everything.len(), CHECKS.len(), "no check is dropped");
    assert_eq!(unique.len(), CHECKS.len(), "no check is listed twice");
}

#[test]
fn the_prompt_states_every_field_of_every_check_the_lens_owns() {
    for lens in LENSES {
        let manifest = lens_manifest(lens).unwrap_or_else(|error| panic!("`{lens}`: {error}"));
        let prompt = manifest.prompt();

        assert_eq!(prompt.lens, *lens, "the prompt names the lens it judges");
        assert_eq!(prompt.catalog_version, CATALOG_VERSION);
        assert!(
            prompt
                .text
                .contains(&format!("catalog version {CATALOG_VERSION}")),
            "the prompt is tied to the catalog version that produced it: {}",
            prompt.text
        );

        for check in &manifest.checks {
            let id = check.id;
            assert!(prompt.text.contains(id), "the prompt judges `{id}`");
            assert!(
                prompt.text.contains(check.purpose),
                "`{id}` asks what it asks: {}",
                check.purpose
            );
            assert!(
                prompt.text.contains(check.applies_when.text()),
                "`{id}` states when it applies: {}",
                check.applies_when.text()
            );
            for evidence in check.evidence_required {
                assert!(
                    prompt.text.contains(evidence.id) && prompt.text.contains(evidence.description),
                    "`{id}` requires evidence `{}`: {}",
                    evidence.id,
                    evidence.description
                );
            }
            for condition in check.finding_requires {
                assert!(
                    prompt.text.contains(condition.condition),
                    "`{id}` states when a finding may be emitted: {}",
                    condition.condition
                );
                for named in condition.requires {
                    assert!(
                        prompt.text.contains(named),
                        "`{id}` names the evidence its finding rests on: `{named}`"
                    );
                }
            }
            for outcome in Outcome::ALL {
                assert!(
                    prompt.text.contains(check.outcomes.rule(outcome)),
                    "`{id}` carries its `{}` rule: {}",
                    outcome.as_str(),
                    check.outcomes.rule(outcome)
                );
            }
        }

        // No check id appears unless the manifest carries it.
        for other in CHECKS.iter().filter(|check| check.lens != *lens) {
            assert!(
                !prompt.text.contains(other.id),
                "the {lens} prompt does not judge `{}`",
                other.id
            );
        }
    }
}

#[test]
fn the_prompt_states_the_history_gate_before_the_related_query() {
    // FR-27's gate is observable: history stays locked until the analysis is
    // persisted, so the prompt must say so before it names `rg_related`.
    const GATE: &str = "History unlocks only after your analysis is persisted.";

    for lens in LENSES {
        let prompt = lens_manifest(lens)
            .unwrap_or_else(|error| panic!("`{lens}`: {error}"))
            .prompt();

        let analysis = prompt
            .text
            .find("rg_analysis")
            .expect("the sequence names rg_analysis");
        let gate = prompt
            .text
            .find(GATE)
            .unwrap_or_else(|| panic!("the `{lens}` prompt states the gate"));
        let related = prompt
            .text
            .find("rg_related")
            .expect("the sequence names rg_related");
        assert!(
            analysis < gate && gate < related,
            "the gate sits between the analysis and the related query for `{lens}`: {}",
            prompt.text
        );

        // The consequence of querying early, and what the reviewer must do.
        for consequence in [
            "fails and is recorded as a protocol violation",
            "record the analysis first",
        ] {
            assert!(
                prompt.text.contains(consequence),
                "the `{lens}` prompt states `{consequence}`: {}",
                prompt.text
            );
        }
    }
}

#[test]
fn the_prompt_carries_the_full_fr27_sequence_and_no_pass_rules() {
    for lens in LENSES {
        let prompt = lens_manifest(lens)
            .unwrap_or_else(|error| panic!("`{lens}`: {error}"))
            .prompt();

        let analysis = prompt
            .text
            .find("rg_analysis")
            .expect("the sequence names rg_analysis");
        let related = prompt
            .text
            .find("rg_related")
            .expect("the sequence names rg_related");
        let submit = prompt
            .text
            .find("rg_submit")
            .expect("the sequence names rg_submit");
        assert!(
            analysis < related && related < submit,
            "FR-27's steps run in order for `{lens}`: {}",
            prompt.text
        );

        // The four instructions the reviewer needs before it judges anything.
        for instruction in [
            "independent",
            "current evidence",
            "compare",
            "reconciliation is skipped",
            "the engine, not the reviewer, chooses the related set",
        ] {
            assert!(
                prompt.text.contains(instruction),
                "the `{lens}` prompt carries `{instruction}`: {}",
                prompt.text
            );
        }

        for rule in [
            "never passes by inheritance",
            "not_applicable",
            "inconclusive",
            "neither is a pass",
            "style preference",
            "pattern",
            "metric",
        ] {
            assert!(
                prompt.text.contains(rule),
                "the `{lens}` prompt states `{rule}`: {}",
                prompt.text
            );
        }
    }
}

#[test]
fn the_ownership_declaration_covers_the_whole_catalog() {
    assert_eq!(
        catalog::LENS_CHECKS.len(),
        LENSES.len(),
        "one declaration entry per registered lens"
    );

    let mut declared: Vec<&str> = Vec::new();
    for lens in LENSES {
        let (name, ids) = catalog::LENS_CHECKS
            .iter()
            .find(|(name, _)| name == lens)
            .unwrap_or_else(|| panic!("the declaration names `{lens}`"));
        assert_eq!(name, lens);
        assert!(!ids.is_empty(), "`{lens}` owns checks");
        for id in *ids {
            assert!(
                id.starts_with(&format!("{lens}/")),
                "`{id}` is declared for its own lens"
            );
        }
        declared.extend(*ids);
    }

    assert_eq!(declared.len(), 62, "the declaration names all 62 checks");
    assert_eq!(
        declared.len(),
        CHECKS.len(),
        "the declaration names exactly what the catalog defines"
    );
    let unique: BTreeSet<&str> = declared.iter().copied().collect();
    assert_eq!(unique.len(), declared.len(), "no check is declared twice");

    // The installed records satisfy the declaration that guards them.
    validate_ownership(CHECKS).expect("the built-in records match the declaration");
}

#[test]
fn a_declared_check_with_no_record_is_refused_instead_of_omitted() {
    let mut records = CHECKS.to_vec();
    records.retain(|record| record.id != "resilience/rollback_reversibility");
    let error = validate_ownership(&records)
        .expect_err("a declared check with no record is an error, never a silent gap");
    assert!(
        matches!(error, ManifestError::MissingRecord { .. }),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("resilience/rollback_reversibility"),
        "the refusal names the check: {message}"
    );
    assert!(message.contains("resilience"), "{message}");

    // The declaration does not read the record list, so losing any single
    // record is caught by name rather than shrinking every manifest.
    for removed in CHECKS {
        let mut records = CHECKS.to_vec();
        records.retain(|record| record.id != removed.id);
        let error =
            validate_ownership(&records).expect_err("a record removed from the catalog is caught");
        assert!(
            error.to_string().contains(removed.id),
            "the refusal names `{}`: {error}",
            removed.id
        );
    }
}

#[test]
fn a_record_the_declaration_does_not_name_is_refused() {
    let added = CheckRecord {
        id: "correctness/behavior_contract_v2",
        ..*catalog::get("correctness/behavior_contract").expect("the catalog defines the check")
    };
    let mut records = CHECKS.to_vec();
    records.push(added);

    let error = validate_ownership(&records)
        .expect_err("a check added without its declaration is an error");
    assert!(
        matches!(error, ManifestError::UndeclaredRecord { .. }),
        "{error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("correctness/behavior_contract_v2"),
        "the refusal names the undeclared check: {error}"
    );
}

#[test]
fn a_record_whose_lens_disagrees_with_the_declaration_is_refused() {
    let mut records = CHECKS.to_vec();
    let position = records
        .iter()
        .position(|record| record.id == "resilience/rollback_reversibility")
        .expect("the catalog defines the check");
    records[position].lens = "correctness";

    let error = validate_ownership(&records)
        .expect_err("a record may not claim another lens than the declaration names");
    assert!(
        matches!(error, ManifestError::MisdeclaredRecord { .. }),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("resilience/rollback_reversibility"),
        "{message}"
    );
    assert!(message.contains("resilience"), "{message}");
    assert!(message.contains("correctness"), "{message}");
}

#[test]
fn changing_a_record_changes_the_manifest_and_the_prompt_with_it() {
    let lens = "correctness";
    let original = CHECKS.to_vec();
    let before = manifest_of(lens, &owned_ids(lens, &original), &original)
        .expect("the correctness lens has a manifest");
    let before_prompt = before.prompt();

    let changed = "correctness/test_determinism";
    let superseded = *catalog::get(changed).expect("the catalog defines the check");
    let records: Vec<CheckRecord> = original
        .iter()
        .map(|record| {
            if record.id == changed {
                CheckRecord {
                    purpose: "Is the test stable under every run order?",
                    applies_when: AppliesWhen::new(
                        "Tests that assert on a clock, a seed or a shared fixture",
                        &[Observation::UncontrolledTestInput],
                    ),
                    evidence_required: CHANGED_EVIDENCE,
                    finding_requires: CHANGED_FINDING,
                    outcomes: OutcomeRules {
                        failed: "two runs of the same test disagree on the same input",
                        ..record.outcomes
                    },
                    ..*record
                }
            } else {
                *record
            }
        })
        .collect();

    let after = manifest_of(lens, &owned_ids(lens, &records), &records)
        .expect("the changed catalog still has a manifest");
    let after_prompt = after.prompt();

    let before_check = before
        .checks
        .iter()
        .find(|check| check.id == changed)
        .expect("the check is in the manifest");
    let after_check = after
        .checks
        .iter()
        .find(|check| check.id == changed)
        .expect("the changed check is still in the manifest");
    assert_eq!(before_check.purpose, superseded.purpose);
    assert_eq!(
        after_check.purpose,
        "Is the test stable under every run order?"
    );
    assert_ne!(
        before_check.purpose, after_check.purpose,
        "the manifest reads the record, not a copy of it"
    );

    for text in [after.text(), after_prompt.text.clone()] {
        for produced in [
            "Is the test stable under every run order?",
            "Tests that assert on a clock, a seed or a shared fixture",
            "the test source and its run history",
            "Two runs of the same test disagree",
            "two runs of the same test disagree on the same input",
        ] {
            assert!(
                text.contains(produced),
                "the changed record produces `{produced}`"
            );
        }
        // The evidence id `test-source` is unchanged, so only the fields the
        // changed record replaces are asserted gone; the shared evidence id and
        // the shared standard rules stay.
        for replaced in [
            superseded.purpose,
            superseded.applies_when.text(),
            superseded.finding_requires[0].condition,
        ] {
            assert!(
                !text.contains(replaced),
                "the superseded field `{replaced}` is gone"
            );
        }
        // The rest of the lens is untouched by one changed record.
        for other in after.checks.iter().filter(|check| check.id != changed) {
            assert!(
                text.contains(other.purpose),
                "`{}` still reads its own record",
                other.id
            );
        }
    }

    // A prompt and a manifest that agree byte for byte prove the same record
    // produced both renderings.
    assert_ne!(before.text(), after.text(), "the manifest changed");
    assert_ne!(before_prompt.text, after_prompt.text, "the prompt changed");
}

#[test]
fn a_check_the_lens_owns_without_a_record_is_an_error() {
    let lens = "correctness";
    let mut records = CHECKS.to_vec();
    records.retain(|record| record.id != "correctness/test_determinism");

    let error = manifest_of(lens, &owned_ids(lens, CHECKS), &records)
        .expect_err("a lens that owns a check without a record is an error");
    assert!(
        matches!(error, ManifestError::MissingRecord { .. }),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("correctness/test_determinism"),
        "{message}"
    );
    assert!(message.contains(lens), "{message}");
}

#[test]
fn a_check_of_another_lens_is_not_judged_by_this_lens() {
    let error = manifest_of("security", &["correctness/edge_cases"], CHECKS)
        .expect_err("a foreign check is refused, never silently listed");
    assert!(
        matches!(error, ManifestError::ForeignCheck { .. }),
        "{error:?}"
    );
    assert!(error.to_string().contains("correctness/edge_cases"));
}

#[test]
fn an_unregistered_lens_is_refused_and_the_five_registered_lenses_are_named() {
    let error = lens_manifest("observability").expect_err("no lens owns `observability`");
    assert!(
        matches!(error, ManifestError::UnknownLens { .. }),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("observability"), "{message}");
    for lens in LENSES {
        assert!(
            message.contains(lens),
            "the refusal names `{lens}`: {message}"
        );
    }

    // The prefixed spelling names the same built-in lens.
    let prefixed = lens_manifest("rg-security").expect("the prefixed spelling resolves");
    assert_eq!(prefixed.lens, "security");
    assert_eq!(
        prefixed.text(),
        lens_manifest("security").expect("the lens resolves").text()
    );
}

#[test]
fn rendering_twice_produces_the_same_bytes() {
    for lens in LENSES {
        let first = lens_manifest(lens).expect("the lens has a manifest");
        let second = lens_manifest(lens).expect("the lens has a manifest");

        assert!(
            first
                .text()
                .contains(&format!("catalog version {CATALOG_VERSION}"))
        );
        assert_eq!(
            first.text(),
            second.text(),
            "`{lens}` manifest text is stable"
        );
        assert_eq!(
            first.prompt().text,
            second.prompt().text,
            "`{lens}` prompt text is stable"
        );
        assert_eq!(
            first.prompt().text.as_bytes(),
            lens_manifest(lens)
                .expect("the lens has a manifest")
                .prompt()
                .text
                .as_bytes()
        );
    }
}
