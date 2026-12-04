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
//! - A refusal on a schema-10 store opens that store and upgrades it to schema 12
//!   before refusing, because knowing whether the job exists at all requires the
//!   store. The upgrade is maintenance of the store, not reconciliation state,
//!   and every refusal after it still writes no reconciliation row.
//! - The `passed` check outcome a `resolve` should unlock belongs to coverage
//!   (W6), not here: this module and the store change the finding's state only.
//! - FR-23's independent challenge before a created finding or a resolution is
//!   published belongs to W7, so a created finding is stored `open` and is not
//!   marked challenged.

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;

use crate::contract::{self, Document};
use crate::worker::{Role, job_role};
use crate::{ChangeImpact, Error, SOURCE_EXTENSIONS, StructuralGraph, read_committed_sources};

/// The tool a reviewer records its own analysis with.
pub const ANALYSIS_TOOL: &str = "rg_analysis";

/// The tool a reviewer submits its reconciliation proposals with.
pub const SUBMIT_TOOL: &str = "rg_submit";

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

/// The recorded reason an operation is refused because its target was not in the
/// related set this claim was shown.
///
/// A reviewer may only operate on history the engine selected for it, so naming
/// any other finding is the protocol breach FR-27 describes and is recorded as a
/// violation instead of merely refused.
pub const NOT_RELATED_REASON: &str = "finding_not_related";

/// The recorded reason an operation is refused because the finding moved on.
///
/// The finding's fingerprint or the candidate's generation changed since the
/// reviewer was shown the finding, so the proposal describes state that no longer
/// holds. It stays in the history and is never applied.
pub const STALE_REASON: &str = "stale";

/// The prefix a refused `create` records with the finding it duplicated.
pub const DUPLICATE_OF_PREFIX: &str = "duplicate_of:";

/// The recorded reason an operation is refused for carrying no evidence.
pub const MISSING_EVIDENCE_REASON: &str = "missing_evidence";

/// The recorded reason an operation is refused for stating no reason.
pub const MISSING_REASON_REASON: &str = "missing_reason";

/// The recorded reason an operation is refused because its evidence names a
/// commit other than the job's pinned one.
pub const EVIDENCE_NOT_AT_COMMIT_REASON: &str = "evidence_not_at_commit";

/// The recorded reason an `enrich` is refused because its evidence is already
/// attached to the finding.
pub const EVIDENCE_ALREADY_ATTACHED_REASON: &str = "evidence_already_attached";

/// The recorded reason a `reopen` is refused because the finding is neither
/// resolved nor obsolete.
pub const INVALID_STATE_REASON: &str = "invalid_state";

/// The recorded reason an operation is refused because its target names no
/// stored finding of this repository.
pub const UNKNOWN_FINDING_REASON: &str = "unknown_finding";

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

/// The seven operations of FR-27's operations table, as the daemon applies them.
///
/// The contract states the same names as data; this type is what the store
/// matches on, so an operation outside the table cannot reach the store as a
/// value at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OperationKind {
    /// Record a finding no related finding represents.
    Create,
    /// Keep an existing finding whose condition is still present.
    Retain,
    /// Add evidence to an existing finding.
    Enrich,
    /// Close a finding the current code corrects.
    Resolve,
    /// Close a finding whose behavior no longer exists.
    Obsolete,
    /// Reactivate a resolved finding whose problem returned.
    Reopen,
    /// Keep a finding pending because the evidence is insufficient.
    Inconclusive,
}

impl OperationKind {
    /// The operation name FR-27's table uses.
    pub fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Retain => "retain",
            Self::Enrich => "enrich",
            Self::Resolve => "resolve",
            Self::Obsolete => "obsolete",
            Self::Reopen => "reopen",
            Self::Inconclusive => "inconclusive",
        }
    }

    /// The operation `name` names, or `None` when the table has no such row.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "create" => Some(Self::Create),
            "retain" => Some(Self::Retain),
            "enrich" => Some(Self::Enrich),
            "resolve" => Some(Self::Resolve),
            "obsolete" => Some(Self::Obsolete),
            "reopen" => Some(Self::Reopen),
            "inconclusive" => Some(Self::Inconclusive),
            _ => None,
        }
    }
}

/// The finding a `create` operation proposes, in the store's own vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedFinding {
    /// Key the reviewer deduplicates the finding by within its candidate.
    pub deduplication_key: String,
    /// Short human title of the finding.
    pub title: String,
    /// Full detail: the causal explanation followed by the suggestion.
    pub detail: String,
    /// The `{file}#{name}` scope the finding concerns, from [`finding_scope`].
    pub scope: String,
}

/// One validated reconciliation operation, as the reviewer proposed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    /// Which of the seven operations this is.
    pub kind: OperationKind,
    /// The deduplication key or identifier of the target; absent for `create`.
    pub finding: Option<String>,
    /// The evidence fingerprint the reviewer was shown, echoed back.
    pub fingerprint: Option<String>,
    /// The evidence the operation attaches or rests on.
    pub evidence_ids: Vec<String>,
    /// The reviewer's reason, when it gave one.
    pub reason: Option<String>,
    /// The finding a `create` proposes; absent for every other operation.
    pub create: Option<ProposedFinding>,
}

/// The canonical text and the validated operations of one `rg_submit` payload.
///
/// The contract refuses a document that does not match FR-27's shape before any
/// operation is read, and the canonical form is what the store persists: an
/// identical repeat within one claim attempt is a replay, recognized by comparing
/// the stored text with the text submitted again.
pub fn reconciliation_payload(document: &Document<'_>) -> Result<(String, Vec<Operation>), Error> {
    contract::tool_contract(SUBMIT_TOOL)?.validate(document)?;
    Ok((document.canonical_json(), operations_of(document)))
}

/// The operations one validated payload carries, in submission order.
fn operations_of(document: &Document<'_>) -> Vec<Operation> {
    let Document::Object(fields) = document else {
        return Vec::new();
    };
    let Some(Document::Array(items)) = field(fields, "operations") else {
        return Vec::new();
    };
    items.iter().filter_map(operation_of).collect()
}

/// One operation, read from a payload the contract already accepted.
///
/// A value the contract required is present here; the fallbacks keep a malformed
/// document from panicking the daemon, and the store's own precondition checks
/// then refuse it with a recorded reason instead.
fn operation_of(item: &Document<'_>) -> Option<Operation> {
    let Document::Object(fields) = item else {
        return None;
    };
    let kind = OperationKind::from_name(&text(fields, "operation")?)?;
    let create = (kind == OperationKind::Create).then(|| ProposedFinding {
        deduplication_key: text(fields, "deduplication_key").unwrap_or_default(),
        title: text(fields, "title").unwrap_or_default(),
        detail: format!(
            "{}\n{}",
            text(fields, "causal_explanation").unwrap_or_default(),
            text(fields, "suggestion").unwrap_or_default()
        ),
        scope: finding_scope(
            &text(fields, "path").unwrap_or_default(),
            &text(fields, "symbol_id").unwrap_or_default(),
        ),
    });
    Some(Operation {
        kind,
        finding: text(fields, "finding"),
        fingerprint: text(fields, "fingerprint"),
        evidence_ids: texts(fields, "evidence_ids"),
        reason: text(fields, "reason"),
        create,
    })
}

/// One field of an object document, when it is present.
fn field<'a>(fields: &'a [(&'a str, Document<'a>)], name: &str) -> Option<&'a Document<'a>> {
    fields
        .iter()
        .find(|(field, _)| *field == name)
        .map(|(_, value)| value)
}

/// One string field of an object document, when it is present and a string.
fn text(fields: &[(&str, Document<'_>)], name: &str) -> Option<String> {
    match field(fields, name) {
        Some(Document::Text(value)) => Some((*value).to_owned()),
        _ => None,
    }
}

/// One array-of-strings field of an object document, in document order.
fn texts(fields: &[(&str, Document<'_>)], name: &str) -> Vec<String> {
    match field(fields, name) {
        Some(Document::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Document::Text(value) => Some((*value).to_owned()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The `{file}#{name}` scope a proposed finding concerns.
///
/// The contract names both the path and the symbol. A symbol already written as
/// `{file}#{name}` is used as it stands and a bare name is qualified with its
/// path, so one scope identifier means one thing however the reviewer spelled it.
pub fn finding_scope(path: &str, symbol: &str) -> String {
    if symbol.contains('#') {
        symbol.to_owned()
    } else {
        symbol_id(path, symbol)
    }
}

/// The evidence fingerprint an applied change leaves on its finding.
///
/// A deterministic hash of the finding's prior fingerprint and the evidence the
/// change attached, so two runs over the same history agree and a proposal that
/// echoes an older fingerprint is recognized as stale instead of overwriting a
/// newer reconciliation.
pub fn evidence_fingerprint(prior: &str, evidence: &[String]) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(PRIME);
        }
    };
    feed(prior.as_bytes());
    for item in evidence {
        feed(&[0]);
        feed(item.as_bytes());
    }
    format!("{hash:016x}")
}

/// The finding a `duplicate_of` refusal names, when the reason carries one.
pub fn duplicate_of(reason: &str) -> Option<&str> {
    reason.strip_prefix(DUPLICATE_OF_PREFIX)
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
