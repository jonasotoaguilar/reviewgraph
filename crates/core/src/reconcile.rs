//! The engine side of FR-27: the analysis a reviewer records and the related
//! history that unlocks from it.
//!
//! Step 1 of FR-27 has a reviewer record its own analysis before the daemon
//! sends any history, and step 2 answers with the findings whose scope
//! intersects the commit. This module states the tools, the reviewer-class
//! roles that hold them, the canonical form of a recorded payload and how a
//! finding's symbol scope is named so the store can intersect it with the
//! persisted graph. Nothing here opens a store, reads a graph or sends a
//! finding: the store decides those, from what it persists.

use crate::Error;
use crate::contract::{self, Document};
use crate::worker::{Role, job_role};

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
