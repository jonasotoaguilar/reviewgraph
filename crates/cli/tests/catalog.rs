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

        // The ordering rule of FR-27 and the rules that keep an unjudged check
        // out of the passing set.
        let analysis = text.find("rg_analysis").expect("the ordering rule");
        let related = text.find("rg_related").expect("the ordering rule");
        assert!(
            analysis < related,
            "the analysis comes before related findings"
        );
        for rule in [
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
