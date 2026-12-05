//! The lens manifest and the reviewer prompt, derived from the check catalog.
//!
//! FR-28's S6: prompts and lens manifests derive from the same record the
//! catalog stores, so a check cannot say one thing to the router and another to
//! the reviewer. Nothing here is stored. [`lens_manifest`] derives a lens's
//! manifest from the catalog on every call, and [`LensManifest::prompt`]
//! renders the reviewer prompt from that manifest, so editing a record changes
//! both by construction rather than by remembering to edit a second copy.
//!
//! The manifest and the prompt share one rendering of a check record, so the
//! purpose, applicability, required evidence, finding condition and outcome
//! rules a reviewer reads are the fields the record carries. Both carry the
//! catalog version, which ties a stored prompt to the catalog that produced it.

use crate::catalog::{self, CheckRecord, Outcome};
use crate::contract;

/// Why a lens manifest could not be derived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    /// The name is not one of the five registered lenses.
    UnknownLens {
        /// The lens name the caller asked for.
        lens: String,
    },
    /// The lens owns a check the catalog has no record for.
    MissingRecord {
        /// The lens whose manifest was requested.
        lens: &'static str,
        /// The check identifier with no record.
        check: String,
    },
    /// A check given to this lens belongs to another lens.
    ForeignCheck {
        /// The lens whose manifest was requested.
        lens: &'static str,
        /// The check identifier of another lens.
        check: String,
    },
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestError::UnknownLens { lens } => write!(
                formatter,
                "unknown lens `{lens}`; the registered lenses are: {}",
                contract::LENSES.join(", ")
            ),
            ManifestError::MissingRecord { lens, check } => write!(
                formatter,
                "lens `{lens}` owns `{check}`, but the catalog has no record for it"
            ),
            ManifestError::ForeignCheck { lens, check } => {
                write!(formatter, "`{check}` belongs to another lens, not `{lens}`")
            }
        }
    }
}

/// One lens's checks, as the catalog records them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LensManifest<'a> {
    /// The lens that owns the checks.
    pub lens: &'static str,
    /// The catalog version the records belong to.
    pub catalog_version: u32,
    /// The checks the lens must judge, in check identifier order.
    pub checks: Vec<&'a CheckRecord>,
}

/// A reviewer prompt derived from one lens manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewPrompt {
    /// The lens the prompt asks the reviewer to judge.
    pub lens: &'static str,
    /// The catalog version the manifest carried.
    pub catalog_version: u32,
    /// The rendered prompt.
    pub text: String,
}

impl LensManifest<'_> {
    /// The manifest as text: its catalog version and every record it carries.
    pub fn text(&self) -> String {
        let mut text = format!(
            "manifest {}\ncatalog version {}\nchecks {}\n",
            self.lens,
            self.catalog_version,
            self.checks.len()
        );
        for check in &self.checks {
            render_check(&mut text, check);
        }
        text
    }

    /// The reviewer prompt for this manifest, rendered from the same records.
    pub fn prompt(&self) -> ReviewPrompt {
        let mut text = format!(
            "Reviewer prompt for lens {} (catalog version {}).\n\n",
            self.lens, self.catalog_version
        );
        text.push_str(ORDER_RULE);
        text.push('\n');
        text.push_str(NO_INHERITED_PASS_RULE);
        text.push('\n');
        text.push_str(NOT_A_PASS_RULE);
        text.push('\n');
        text.push_str(NO_UNEVIDENCED_FINDING_RULE);
        text.push('\n');
        text.push_str(&format!(
            "\nChecks to judge for lens {}, in check id order:\n",
            self.lens
        ));
        for check in &self.checks {
            render_check(&mut text, check);
        }
        ReviewPrompt {
            lens: self.lens,
            catalog_version: self.catalog_version,
            text,
        }
    }
}

/// FR-27: the analysis is recorded before related history is asked for.
const ORDER_RULE: &str = "Order of work: record the analysis with rg_analysis before asking for related findings with rg_related.";

/// FR-28's S3: a check is judged at the revision under review or not at all.
const NO_INHERITED_PASS_RULE: &str = "A check never passes by inheritance: a new or changed check starts unreviewed until it is evaluated at the current revision.";

/// FR-28's S4: the two non-verdict outcomes are distinct and neither passes.
const NOT_A_PASS_RULE: &str = "Only `passed` is a pass: `not_applicable` and `inconclusive` are distinct outcomes, and neither is a pass; both stay visible in coverage.";

/// FR-28's S7: a finding rests on the evidence its record names, nothing less.
const NO_UNEVIDENCED_FINDING_RULE: &str = "No finding comes from style preference, from the mere presence of a pattern, or from a metric without the evidence its check names.";

/// One check record as both the manifest and the prompt present it.
fn render_check(text: &mut String, check: &CheckRecord) {
    text.push_str(&format!("check {}\n", check.id));
    text.push_str(&format!("  purpose: {}\n", check.purpose));
    text.push_str(&format!("  applies when: {}\n", check.applies_when));
    text.push_str("  evidence required before judging:\n");
    for evidence in check.evidence_required {
        text.push_str(&format!(
            "    - {}: {}\n",
            evidence.id, evidence.description
        ));
    }
    for condition in check.finding_requires {
        text.push_str(&format!(
            "  a finding is allowed when: {} (evidence: {})\n",
            condition.condition,
            condition.requires.join(", ")
        ));
    }
    text.push_str("  outcomes:\n");
    for outcome in Outcome::ALL {
        text.push_str(&format!(
            "    {}: {}\n",
            outcome.as_str(),
            check.outcomes.rule(outcome)
        ));
    }
}

/// The manifest of one registered lens, derived from the built-in catalog.
pub fn lens_manifest(lens: &str) -> Result<LensManifest<'static>, ManifestError> {
    let lens = registered(lens)?;
    let owned: Vec<&str> = catalog::CHECKS
        .iter()
        .filter(|record| record.lens == lens)
        .map(|record| record.id)
        .collect();
    manifest_of(lens, &owned, catalog::CHECKS)
}

/// The manifest of `lens` from `checks`, requiring a record for every id the
/// lens owns.
///
/// `owns` is the caller's statement of the checks this lens must judge, so a
/// check the lens owns without a record is refused instead of silently left out
/// of the prompt, and a check of another lens is refused instead of judged here.
pub fn manifest_of<'a>(
    lens: &str,
    owns: &[&str],
    checks: &'a [CheckRecord],
) -> Result<LensManifest<'a>, ManifestError> {
    let lens = registered(lens)?;
    let mut owned: Vec<&'a CheckRecord> = Vec::with_capacity(owns.len());
    for id in owns {
        let record = checks
            .iter()
            .find(|record| record.id == *id)
            .ok_or_else(|| ManifestError::MissingRecord {
                lens,
                check: (*id).to_owned(),
            })?;
        if record.lens != lens {
            return Err(ManifestError::ForeignCheck {
                lens,
                check: (*id).to_owned(),
            });
        }
        owned.push(record);
    }
    // A fixed order by identifier, so two renderings of the same records are
    // the same bytes, and each check appears once however often it is named.
    owned.sort_by(|left, right| left.id.cmp(right.id));
    owned.dedup_by(|left, right| left.id == right.id);
    Ok(LensManifest {
        lens,
        catalog_version: catalog::version(),
        checks: owned,
    })
}

/// The registered lens name `lens` selects, under either spelling.
fn registered(lens: &str) -> Result<&'static str, ManifestError> {
    contract::lens_name(lens).ok_or_else(|| ManifestError::UnknownLens {
        lens: lens.to_owned(),
    })
}
