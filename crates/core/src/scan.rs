//! Planning one Deep Scan run (FR-25): the units it selects and the tasks it splits them into.
//!
//! A plan is read from the **committed** tree, never the worktree, and it is Rust-owned end to
//! end — no model chooses what a scan covers. The unit set is the surface inventory's own units
//! (FR-24's lanes) paired with the catalog checks each one is a review unit for, filtered to the
//! scan's lens, which is exactly S7's `(surface unit, check, evidence fingerprint, lens version)`.
//!
//! A **full** plan selects every such unit in scope. A **delta** plan selects only the units on
//! paths the caller names: the paths a baseline scan left unjudged or whose check version moved,
//! plus the paths a change between the baseline's commit and this pin touched. The planner does
//! not decide whether a delta is a full scan; the mode is recorded and reported, and a delta is
//! never presented as a baseline.
//!
//! Tasks partition the plan by subsystem — the directory an entry sits in (D11) — because FR-25
//! partitions by connected security-relevant components and flows rather than by file count.
//! Only `map` tasks are planned here: the hunter and verifier tasks are planned by the merge step
//! after a map, which this cut does not run.

use std::collections::BTreeSet;
use std::path::Path;

use crate::catalog;
use crate::error::Error;
use crate::manifest;
use crate::native;
use crate::native::surface;

/// The lens a scan reads under unless the caller names another, from FR-25.
pub const DEFAULT_LENS: &str = "security";

/// The number of scan workers a run may use unless the caller states another, from FR-25.
pub const DEFAULT_CONCURRENCY: usize = 2;

/// The widest concurrency a scan may declare, which the store's own CHECK also enforces.
pub const MAX_CONCURRENCY: usize = 8;

/// One `(surface unit, check)` a scan must judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanUnit {
    /// Repository-relative path the unit sits in.
    pub path: String,
    /// The unit's symbol name, when its own line declares one.
    pub name: Option<String>,
    /// The catalog check the unit is a review unit for.
    pub check: &'static str,
    /// The inventory's evidence fingerprint for the unit.
    pub evidence: String,
}

/// One planned task: a partition and the kind of work it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanTask {
    /// The partition the task covers, which is the subsystem's directory.
    pub partition: String,
    /// `map`, `hunt` or `verify`.
    pub kind: &'static str,
}

/// One scan's plan: the units it selected and the tasks it splits them into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The full commit the plan was read at.
    pub commit: String,
    /// The lens.
    pub lens: String,
    /// The lens's checks as one stable version.
    pub lens_version: String,
    /// The rule sets the lens's judgements depend on, as one stable version.
    pub rules_version: String,
    /// The catalog version.
    pub catalog_version: u32,
    /// The selected units, in path then check order.
    pub units: Vec<PlanUnit>,
    /// The tasks, one per subsystem.
    pub tasks: Vec<PlanTask>,
    /// The subsystems the plan covers, sorted.
    pub subsystems: Vec<String>,
    /// The distinct paths the plan reads, sorted.
    pub paths: Vec<String>,
    /// How much of the repository the inventory read, in FR-24's words.
    pub inventory_provenance: &'static str,
    /// Why the inventory's provenance is what it is.
    pub inventory_reason: String,
    /// How many paths the inventory could not establish.
    pub unknowns: usize,
    /// Whether the inventory's bounded read stopped before the tree was exhausted.
    ///
    /// The plan carries this rather than recomputing it: a report of a scan must state what that
    /// scan read, not what a later build's bound would read.
    pub inventory_truncated: bool,
    /// The bound the read stopped at, present exactly when it stopped.
    pub inventory_limit: Option<usize>,
}

/// The lens `lens` names, refusing one the registry does not declare.
pub fn validate_lens(lens: &str) -> Result<&'static str, Error> {
    crate::contract::lens_name(lens).ok_or_else(|| Error::UnknownScanLens {
        lens: lens.to_owned(),
        known: crate::contract::LENSES.to_vec(),
    })
}

/// The concurrency bound `concurrency` names, refusing one outside the range.
pub fn validate_concurrency(concurrency: usize) -> Result<usize, Error> {
    if (1..=MAX_CONCURRENCY).contains(&concurrency) {
        return Ok(concurrency);
    }
    Err(Error::InvalidScanConcurrency { concurrency })
}

/// One stable version for a lens's check set: the catalog version and each check's own version.
///
/// The lens is what a scan judges under, so a check added to it, removed from it or moved must
/// move this string. It is a digest rather than a list because it is stored on every scan row and
/// compared, not read.
pub fn lens_version(lens: &str) -> Result<String, Error> {
    let manifest = manifest::lens_manifest(lens).map_err(|error| Error::ScanLensManifest {
        lens: lens.to_owned(),
        reason: error.to_string(),
    })?;
    let mut parts = vec![format!("catalog:{}", manifest.catalog_version)];
    for record in &manifest.checks {
        parts.push(format!("{}:{}", record.id, record.version()));
    }
    Ok(digest(&parts))
}

/// One stable version for the rule sets a lens's judgements depend on.
///
/// A native module that owns a check of this lens decides part of every judgement under it, so
/// its rule-set version belongs to the scan's pin. A lens with no native module still has a
/// version: the empty digest, which says that no module's rules feed it.
pub fn rules_version(lens: &str) -> Result<String, Error> {
    let manifest = manifest::lens_manifest(lens).map_err(|error| Error::ScanLensManifest {
        lens: lens.to_owned(),
        reason: error.to_string(),
    })?;
    let mut modules = BTreeSet::new();
    for record in &manifest.checks {
        if let Some(module) = native::module_of_check(record.id) {
            modules.insert(format!("{}:{}", module.id().as_str(), module.version()));
        }
    }
    Ok(digest(&modules.into_iter().collect::<Vec<_>>()))
}

/// Plan one scan of `reference` under `lens`.
///
/// `include` narrows the plan to the paths it names, which is how a delta scan is planned: the
/// caller computes those paths from the change since a baseline and from what the baseline left
/// unjudged. `None` plans every unit in scope, which is a full scan.
pub fn plan(
    repo: &Path,
    reference: &str,
    lens: &str,
    scope: Option<&str>,
    include: Option<&BTreeSet<String>>,
) -> Result<Plan, Error> {
    let lens = validate_lens(lens)?;
    let lens_version = lens_version(lens)?;
    let rules_version = rules_version(lens)?;
    let inventory = surface::inventory(repo, reference, scope)?;

    let mut units = Vec::new();
    for unit in inventory.units() {
        if let Some(include) = include
            && !include.contains(&unit.path)
        {
            continue;
        }
        let name = unit
            .symbol
            .as_deref()
            .and_then(|symbol| symbol.split_once('#'))
            .map(|(_, name)| name.to_owned());
        for check in &unit.checks {
            let Some(record) = catalog::get(check) else {
                continue;
            };
            if record.lens() != lens {
                continue;
            }
            units.push(PlanUnit {
                path: unit.path.clone(),
                name: name.clone(),
                check,
                evidence: unit.evidence.clone(),
            });
        }
    }
    units.sort_by(|left, right| {
        (left.path.as_str(), left.check, left.name.as_deref()).cmp(&(
            right.path.as_str(),
            right.check,
            right.name.as_deref(),
        ))
    });

    let mut subsystems: Vec<String> = units
        .iter()
        .map(|unit| surface::subsystem(&unit.path))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    subsystems.sort();
    let tasks: Vec<PlanTask> = subsystems
        .iter()
        .map(|partition| PlanTask {
            partition: partition.clone(),
            kind: "map",
        })
        .collect();
    let mut paths: Vec<String> = units.iter().map(|unit| unit.path.clone()).collect();
    paths.sort();
    paths.dedup();

    // Truncation is the inventory's own statement that it left committed source files unread at
    // its bound; it is read from the unknowns the inventory recorded, never inferred from a count.
    let truncated = inventory
        .unknowns
        .iter()
        .any(|unknown| unknown.kind == surface::UNREAD_BUDGET);
    Ok(Plan {
        commit: inventory.commit,
        lens: lens.to_owned(),
        lens_version,
        rules_version,
        catalog_version: catalog::version(),
        units,
        tasks,
        subsystems,
        paths,
        inventory_provenance: inventory.provenance.name(),
        inventory_reason: inventory.provenance_reason,
        unknowns: inventory.unknowns.len(),
        inventory_truncated: truncated,
        inventory_limit: truncated.then_some(surface::MAX_SOURCE_FILES),
    })
}

/// A stable 64-bit digest of the parts, in order, as hex text.
///
/// FNV-1a rather than `DefaultHasher`, whose output this build may not persist: a version stored
/// on a scan row has to mean the same thing when it is read back by a later build.
fn digest(parts: &[String]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= u64::from(b'\n');
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}
