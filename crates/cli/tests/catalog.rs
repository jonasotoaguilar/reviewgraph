//! End-to-end behaviour of `reviewgraph catalog manifest` and `catalog prompt`.
//!
//! Both render from the check catalog of FR-28 and nothing else, so a check
//! cannot say one thing to the router and another to the reviewer: what the
//! manifest carries is what the prompt asks, and both name the catalog version
//! that produced them. An unregistered lens is invalid usage, never an empty
//! manifest.

use std::collections::BTreeSet;
use std::process::{Command, Output};

use reviewgraph_core::catalog::CHECKS;
use reviewgraph_core::contract::LENSES;
use serde_json::Value;

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .args(args)
        .output()
        .expect("reviewgraph binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

fn envelope(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("stdout is one JSON envelope")
}

fn manifest_json(lens: &str) -> Value {
    let output = run(&["catalog", "manifest", "--lens", lens, "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let envelope = envelope(&output);
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["error"], Value::Null);
    envelope["data"].clone()
}

fn prompt_json(lens: &str) -> Value {
    let output = run(&["catalog", "prompt", "--lens", lens, "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    envelope(&output)["data"].clone()
}

fn ids(manifest: &Value) -> Vec<String> {
    manifest["checks"]
        .as_array()
        .expect("the manifest lists checks")
        .iter()
        .map(|check| check["id"].as_str().expect("a check id is text").to_owned())
        .collect()
}

#[test]
fn every_lens_manifest_lists_exactly_its_own_checks() {
    let mut everything: Vec<String> = Vec::new();

    for lens in LENSES {
        let manifest = manifest_json(lens);
        assert_eq!(manifest["lens"], *lens);
        assert_eq!(
            manifest["catalog_version"], 2,
            "the manifest carries the catalog version"
        );

        let listed = ids(&manifest);
        let mut sorted = listed.clone();
        sorted.sort();
        assert_eq!(listed, sorted, "`{lens}` lists its checks in id order");
        for id in &listed {
            assert!(
                id.starts_with(&format!("{lens}/")),
                "`{id}` is not another lens's check"
            );
        }
        for check in manifest["checks"]
            .as_array()
            .expect("the manifest lists checks")
        {
            let id = check["id"].as_str().expect("a check id is text");
            assert!(
                !check["purpose"].as_str().expect("a purpose").is_empty(),
                "`{id}` states its purpose"
            );
            assert!(
                !check["applies_when"]
                    .as_str()
                    .expect("an applicability")
                    .is_empty(),
                "`{id}` states when it applies"
            );
            assert!(
                !check["evidence_required"]
                    .as_array()
                    .expect("evidence")
                    .is_empty(),
                "`{id}` requires evidence"
            );
            assert!(
                !check["finding_requires"]
                    .as_array()
                    .expect("finding conditions")
                    .is_empty(),
                "`{id}` states when a finding is allowed"
            );
            for outcome in ["passed", "failed", "not_applicable", "inconclusive"] {
                assert!(
                    !check["outcomes"][outcome]
                        .as_str()
                        .unwrap_or_else(|| panic!("`{id}` carries a `{outcome}` rule"))
                        .is_empty(),
                    "`{id}` carries its `{outcome}` rule"
                );
            }
        }
        everything.extend(listed);
    }

    // The five manifests cover the catalog exactly once.
    let unique: BTreeSet<&String> = everything.iter().collect();
    assert_eq!(everything.len(), CHECKS.len(), "no check is dropped");
    assert_eq!(unique.len(), CHECKS.len(), "no check is listed twice");
}

#[test]
fn the_prompt_carries_every_field_of_every_check_and_the_catalog_version() {
    for lens in LENSES {
        let manifest = manifest_json(lens);
        let prompt = prompt_json(lens);

        assert_eq!(prompt["lens"], *lens);
        assert_eq!(prompt["catalog_version"], 2);
        assert_eq!(prompt["catalog_version"], manifest["catalog_version"]);
        let text = prompt["text"].as_str().expect("the prompt is text");
        assert!(
            text.contains(&format!("catalog version {}", manifest["catalog_version"])),
            "the prompt names the catalog version: {text}"
        );

        let ids = ids(&manifest);
        for check in manifest["checks"]
            .as_array()
            .expect("the manifest lists checks")
        {
            let id = check["id"].as_str().expect("a check id is text");
            assert!(text.contains(id), "the prompt judges `{id}`");
            for field in ["purpose", "applies_when"] {
                let stated = check[field].as_str().expect("a text field");
                assert!(
                    text.contains(stated),
                    "the prompt states `{id}`'s {field}: {stated}"
                );
            }
            for evidence in check["evidence_required"].as_array().expect("evidence") {
                for field in ["id", "description"] {
                    let stated = evidence[field].as_str().expect("a text field");
                    assert!(
                        text.contains(stated),
                        "the prompt requires `{id}` evidence `{stated}`"
                    );
                }
            }
            for condition in check["finding_requires"]
                .as_array()
                .expect("finding conditions")
            {
                let stated = condition["condition"].as_str().expect("a condition");
                assert!(
                    text.contains(stated),
                    "the prompt states when `{id}` may find: {stated}"
                );
            }
            for outcome in ["passed", "failed", "not_applicable", "inconclusive"] {
                let rule = check["outcomes"][outcome]
                    .as_str()
                    .expect("an outcome rule");
                assert!(
                    text.contains(rule),
                    "the prompt states `{id}`'s `{outcome}` rule: {rule}"
                );
            }
        }

        // The FR-27 sequence runs in the order the PRD states it.
        let analysis = text
            .find("rg_analysis")
            .expect("the sequence names rg_analysis");
        let related = text
            .find("rg_related")
            .expect("the sequence names rg_related");
        let submit = text
            .find("rg_submit")
            .expect("the sequence names rg_submit");
        assert!(
            analysis < related && related < submit,
            "FR-27's steps run in order for `{lens}`"
        );
        for rule in [
            "independent",
            "current evidence",
            "compare",
            "reconciliation is skipped",
            "the engine, not the reviewer, chooses the related set",
            "never passes by inheritance",
            "not_applicable",
            "inconclusive",
            "neither is a pass",
            "style preference",
            "pattern",
            "metric",
        ] {
            assert!(text.contains(rule), "the prompt states `{rule}`");
        }

        // No check of another lens is judged by this prompt.
        for other in CHECKS.iter().filter(|record| record.lens != *lens) {
            assert!(
                !text.contains(other.id),
                "the {lens} prompt does not judge `{}`",
                other.id
            );
            assert!(
                !ids.contains(&other.id.to_owned()),
                "the {lens} manifest does not list `{}`",
                other.id
            );
        }
    }
}

#[test]
fn the_builtin_resilience_manifest_lists_rollback_reversibility_or_fails_naming_it() {
    // A manifest that quietly dropped a declared check would let a reviewer
    // judge less than the router selected, so a built-in invocation either
    // lists the check or refuses with its name.
    for invocation in [
        vec!["catalog", "manifest", "--lens", "resilience"],
        vec!["catalog", "manifest", "--lens", "resilience", "--json"],
    ] {
        let output = run(&invocation);
        let text = stdout(&output);
        if output.status.code() == Some(0) {
            assert!(
                text.contains("resilience/rollback_reversibility"),
                "a successful manifest lists the check instead of omitting it: {text}"
            );
        } else {
            let message = stderr(&output);
            assert!(
                message.contains("resilience/rollback_reversibility"),
                "a refused manifest names the missing check: {message}"
            );
        }
    }
}

#[test]
fn every_lens_prompt_states_the_history_gate_before_the_related_query() {
    // FR-27's gate, as the PRD states it: the daemon persists the analysis and
    // only then unlocks history, so a query before that point fails and is
    // recorded as a protocol violation.
    for lens in LENSES {
        let prompt = prompt_json(lens);
        let text = prompt["text"].as_str().expect("the prompt is text");

        let gate = text.find("History unlocks only after your analysis is persisted.");
        let gate = gate.unwrap_or_else(|| panic!("the `{lens}` prompt states the gate: {text}"));
        let related = text
            .find("rg_related")
            .expect("the sequence names rg_related");
        assert!(
            gate < related,
            "the gate comes before the first related query for `{lens}`: {text}"
        );
        for consequence in [
            "fails and is recorded as a protocol violation",
            "record the analysis first",
        ] {
            assert!(
                text.contains(consequence),
                "the `{lens}` prompt states `{consequence}`: {text}"
            );
        }
    }
}

#[test]
fn every_lens_prompt_carries_the_fr27_sequence_in_order() {
    for lens in LENSES {
        let prompt = prompt_json(lens);
        let text = prompt["text"].as_str().expect("the prompt is text");

        let analysis = text
            .find("rg_analysis")
            .expect("the sequence names rg_analysis");
        let related = text
            .find("rg_related")
            .expect("the sequence names rg_related");
        let submit = text
            .find("rg_submit")
            .expect("the sequence names rg_submit");
        assert!(
            analysis < related && related < submit,
            "FR-27's steps run in order for `{lens}`: {text}"
        );

        // The four instructions that keep the analysis unbiased.
        for instruction in [
            "independent",
            "current evidence",
            "compare",
            "reconciliation is skipped",
            "the engine, not the reviewer, chooses the related set",
        ] {
            assert!(
                text.contains(instruction),
                "the `{lens}` prompt carries `{instruction}`: {text}"
            );
        }
    }
}

#[test]
fn an_unknown_lens_is_invalid_usage_and_the_five_registered_ones_are_named() {
    for subcommand in ["manifest", "prompt"] {
        let output = run(&["catalog", subcommand, "--lens", "observability"]);
        assert_eq!(
            output.status.code(),
            Some(2),
            "an unknown lens is invalid usage: {}",
            stderr(&output)
        );
        assert_eq!(
            stdout(&output),
            "",
            "no manifest is printed for a refused lens"
        );
        let message = stderr(&output);
        assert!(message.contains("observability"), "{message}");
        for lens in LENSES {
            assert!(
                message.contains(lens),
                "the refusal names `{lens}`: {message}"
            );
        }
    }

    // The JSON envelope reports the same refusal and the same exit code.
    let output = run(&["catalog", "manifest", "--lens", "observability", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let envelope = envelope(&output);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["data"], Value::Null);
    assert_eq!(envelope["error"]["kind"], "invalid_usage");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .expect("a message")
            .contains("observability")
    );
}

#[test]
fn the_human_output_prints_the_rendered_text() {
    for lens in LENSES {
        let manifest = run(&["catalog", "manifest", "--lens", lens]);
        assert_eq!(manifest.status.code(), Some(0), "{}", stderr(&manifest));
        let text = stdout(&manifest);
        assert!(
            text.starts_with(&format!("manifest {lens}\n")),
            "the manifest names its lens:\n{text}"
        );
        for id in ids(&manifest_json(lens)) {
            assert!(text.contains(&id), "the manifest renders `{id}`:\n{text}");
        }

        let prompt = run(&["catalog", "prompt", "--lens", lens]);
        assert_eq!(prompt.status.code(), Some(0), "{}", stderr(&prompt));
        let rendered = stdout(&prompt);
        assert_eq!(
            rendered,
            prompt_json(lens)["text"]
                .as_str()
                .expect("the prompt is text"),
            "the human prompt is the text the envelope carries"
        );
    }
}

#[test]
fn rendering_twice_produces_identical_bytes() {
    for lens in LENSES {
        for subcommand in ["manifest", "prompt"] {
            let first = run(&["catalog", subcommand, "--lens", lens]);
            let second = run(&["catalog", subcommand, "--lens", lens]);
            assert_eq!(first.status.code(), Some(0));
            assert_eq!(
                first.stdout, second.stdout,
                "`catalog {subcommand} --lens {lens}` is byte-stable"
            );
        }
    }

    // The envelope carries a per-invocation request id, so its data is what is
    // compared between runs.
    for lens in LENSES {
        let first = manifest_json(lens);
        let second = manifest_json(lens);
        assert_eq!(first, second, "`{lens}` manifest data is stable");
        assert_eq!(
            prompt_json(lens),
            prompt_json(lens),
            "`{lens}` prompt data is stable"
        );
    }
}

/// The verifier prompt's envelope, from the command family the lens prompts use.
fn verifier_prompt_json() -> Value {
    let output = run(&["catalog", "verifier", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    envelope(&output)["data"].clone()
}

#[test]
fn the_verifier_prompt_is_exposed_with_the_lens_prompts_and_versioned_with_the_catalog() {
    // FR-23 S13: an independent fresh session challenges the hypothesis. Its prompt
    // is derived the same way the lens prompts are and belongs to the same family,
    // so a reader finds it where the reviewer prompt is.
    let verifier = verifier_prompt_json();
    assert_eq!(verifier["role"], "rg-verify");
    assert_eq!(verifier["tool"], "rg_verify_submit");
    assert_eq!(
        verifier["catalog_version"],
        prompt_json("security")["catalog_version"],
        "the verifier prompt is versioned with the catalog, like the lens prompt"
    );
    let text = verifier["text"].as_str().expect("the prompt is text");
    assert!(
        text.contains(&format!(
            "catalog version {}",
            prompt_json("security")["catalog_version"]
        )),
        "the rendering names the version it belongs to: {text}"
    );
    for instruction in [
        "never the reviewer's reasoning",
        "guards",
        "alternate paths",
        "unrealistic preconditions",
        "test-only or unreachable code",
        "inconclusive",
        "declare unrelated coverage passed",
        "overwrite newer evidence",
    ] {
        assert!(
            text.contains(instruction),
            "the verifier prompt states `{instruction}`: {text}"
        );
    }
    for decision in ["confirmed", "rejected", "inconclusive"] {
        assert!(
            text.contains(decision),
            "the verifier prompt names the `{decision}` decision: {text}"
        );
    }

    // The human form is the same text, and the reviewer prompt it sits beside is
    // unchanged by it.
    let human = run(&["catalog", "verifier"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    assert_eq!(stdout(&human), text.to_owned());

    let lens = prompt_json("security");
    assert_eq!(lens["lens"], "security");
    let lens_text = lens["text"].as_str().expect("the lens prompt is text");
    assert!(
        lens_text.starts_with(&format!(
            "Reviewer prompt for lens security (catalog version {}).\n\n",
            lens["catalog_version"]
        )),
        "the reviewer prompt still opens as it did: {lens_text}"
    );
    assert!(
        lens_text.contains("Order of work (FR-27):"),
        "the reviewer prompt still carries FR-27's order: {lens_text}"
    );
    assert!(
        !lens_text.contains("never the reviewer's reasoning"),
        "the verifier's instructions are not folded into the reviewer's prompt: {lens_text}"
    );
}
