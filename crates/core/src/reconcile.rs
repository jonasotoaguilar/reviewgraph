//! The engine side of FR-27: the analysis a reviewer records and the related
//! history that unlocks from it.
//!
//! Step 1 of FR-27 has a reviewer record its own analysis before the daemon
//! sends any history, and step 2 answers with the findings whose scope
//! intersects the commit. This module states the tools, the reviewer-class
//! roles that hold them, the canonical form of a recorded payload, and the
//! symbol scope of one commit's change: the symbols it changes, the callers its
//! impact reaches and the dependencies it calls. Nothing here opens a store,
//! persists a graph or sends a finding: the store chooses those, and the
//! selection below is computed from the committed sources of the two pinned
//! commits, never from the worktree or from whatever the caller supplies.
//!
//! Named limits of this slice, recorded rather than changed here:
//!
//! - The lease token a worker holds is stored in plain text in `jobs.lease_token`
//!   (schema 9). No worker tool can read the store, so the token cannot be read
//!   back through a tool, and closing the limit belongs to the store's own slice.
//! - Indirect dependency traversal stops at [`RELATED_DEPENDENCY_DEPTH`] = 2, so
//!   a relevant flow longer than that is not selected: a symbol three edges past
//!   the change is outside the related scope even when it is part of the same
//!   data flow. The bound is deliberate — it keeps the selection bounded and
//!   predictable — and is not widened by this slice.
//! - A refusal on a schema-10 store opens that store and upgrades it to schema 11
//!   before refusing, because knowing whether the job exists at all requires the
//!   store. The upgrade is maintenance of the store, not reconciliation state,
//!   and every refusal after it still writes no reconciliation row.

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;

use crate::contract::{self, Document};
use crate::worker::{Role, job_role};
use crate::{ChangeImpact, Error, SOURCE_EXTENSIONS, StructuralGraph, read_committed_sources};

/// The tool a reviewer records its own analysis with.
pub const ANALYSIS_TOOL: &str = "rg_analysis";

/// The tool that asks for the related history of one commit.
pub const RELATED_TOOL: &str = "rg_related";

/// The roles whose work is reviewer-class: they record an analysis and read the
/// history it unlocks.
pub const REVIEWER_ROLES: &[&str] = &["lens-reviewer", "rg-hunt"];

/// The recorded reason a related query is refused before any analysis exists.
///
/// A refused query is a protocol violation, so the store records this reason
/// with the job and the tool instead of merely answering with an error.
pub const ANALYSIS_MISSING_REASON: &str = "analysis_not_recorded";

/// How many resolved call edges of impact a related finding is selected through.
///
/// This is the bound `reviewgraph impact` applies by default, so the history a
/// reviewer receives covers the same impact surface the impact report shows.
pub const RELATED_DEPTH: u32 = 3;

/// How many resolved call edges of dependency are followed from a changed symbol.
///
/// FR-27 names the direct dependencies of a change, which are the rows at
/// distance 1. One further step keeps a dependency of a dependency in scope —
/// the helper a changed function calls and the helper that one calls — while the
/// surface stays bounded and the cost stays predictable.
pub const RELATED_DEPENDENCY_DEPTH: u32 = 2;

/// The reviewer role one job kind binds, or `None` when the kind is not
/// reviewer-class.
///
/// The role comes from the existing job-kind table, so a kind that binds no role
/// at all is not reviewer-class either instead of falling back to an allowance.
pub fn reviewer_role(kind: &str) -> Option<&'static Role> {
    let role = job_role(kind).ok()?;
    REVIEWER_ROLES.contains(&role.name()).then_some(role)
}

/// The canonical text of one validated `rg_analysis` payload.
///
/// The contract refuses a document that does not match FR-27's shape, and the
/// canonical form is what the store persists: an identical repeat is recognized
/// by comparing the stored text with the text of the payload submitted again.
pub fn analysis_payload(document: &Document<'_>) -> Result<String, Error> {
    contract::tool_contract(ANALYSIS_TOOL)?.validate(document)?;
    Ok(document.canonical_json())
}

/// The stable identifier of one symbol's finding scope: `{file}#{name}`.
///
/// A finding records the symbols it concerns with these identifiers, and the
/// store intersects them with the definitions and resolved calls it persisted
/// for the reviewed commit.
pub fn symbol_id(file: &str, name: &str) -> String {
    format!("{file}#{name}")
}

/// The symbol scopes one commit's change touches, as `{file}#{name}` identifiers.
///
/// The scope is symbol-granular: [`ChangeImpact::between`] compares the exact
/// committed definition text of the candidate's pinned `base` and the job's
/// pinned `head`, so a definition that merely shares a changed file with one
/// that really changed is not part of the scope. Two further sets join it:
///
/// - the callers the impact report already reaches from each changed symbol,
///   bounded by [`RELATED_DEPTH`]; and
/// - the dependencies each changed symbol calls, from [`RELATED_DEPENDENCY_DEPTH`]
///   edges out.
///
/// Both commits are read as committed sources from Git, so staged, unstaged and
/// untracked worktree state never takes part. A commit Git cannot read is an
/// error, never an empty scope.
pub fn affected_symbols(repo: &Path, base: &str, head: &str) -> Result<BTreeSet<String>, Error> {
    let base_sources = read_committed_sources(repo, base, SOURCE_EXTENSIONS)?;
    let head_sources = read_committed_sources(repo, head, SOURCE_EXTENSIONS)?;
    let impact = ChangeImpact::between(&base_sources, &head_sources, RELATED_DEPTH)?;
    // The impact report carries the callers of each change, not its callees, so
    // the head graph is built once more for the dependency side of the scope.
    let head_graph = StructuralGraph::from_sources(&head_sources)?;
    let mut affected = BTreeSet::new();
    for changed in &impact.changed {
        affected.insert(symbol_id(&changed.file, &changed.name));
        for reachable in &changed.reach.callers {
            affected.insert(symbol_id(&reachable.caller.file, &reachable.caller.symbol));
        }
        collect_dependencies(
            &head_graph,
            &changed.file,
            &changed.name,
            RELATED_DEPENDENCY_DEPTH,
            &mut affected,
        )?;
    }
    Ok(affected)
}

/// Add every dependency reachable from `file`/`name` within `depth` edges.
///
/// A definition the graph cannot identify has no known callees, so that branch
/// stops instead of guessing; the extraction and resolution failures the graph
/// itself reports still surface as errors.
fn collect_dependencies(
    graph: &StructuralGraph,
    file: &str,
    name: &str,
    depth: u32,
    affected: &mut BTreeSet<String>,
) -> Result<(), Error> {
    let mut visited: BTreeSet<(String, String)> = BTreeSet::new();
    let mut pending: VecDeque<((String, String), u32)> =
        VecDeque::from([((file.to_owned(), name.to_owned()), 0)]);
    while let Some(((file, name), distance)) = pending.pop_front() {
        if distance >= depth {
            continue;
        }
        let callees = match graph.direct_callees(&file, &name) {
            Ok(callees) => callees,
            Err(Error::TargetNotFound { .. }) | Err(Error::AmbiguousTarget { .. }) => continue,
            Err(other) => return Err(other),
        };
        for callee in callees {
            let scope = (callee.file, callee.symbol);
            if visited.insert(scope.clone()) {
                affected.insert(symbol_id(&scope.0, &scope.1));
                pending.push_back((scope, distance + 1));
            }
        }
    }
    Ok(())
}
