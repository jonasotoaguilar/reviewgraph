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
//! Step 3 has the reviewer propose operations on that history through
//! `rg_submit`. This module states them as the store matches on them: the seven
//! operations, the finding an enrichment adds, and the two facts that make a
//! proposal checkable — the fingerprint the claim was shown (bound to the finding
//! and its revision, so a reviewer cannot compute it) and FR-27's evidence
//! grammar, where a commit reference or `<pinned sha>:<path>` binds evidence to
//! the pinned commit and anything else is an opaque identifier accepted only
//! beside a reason. [`missing_symbols`] is the engine-verifiable half of
//! `obsolete`: a symbol that is gone from the committed sources at the pinned
//! commit, not a report that did not come back.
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
//! - The evidence grammar proves that evidence names the pinned commit, that a
//!   cited `<pinned sha>:<path>` really exists in that commit's tree, and, for
//!   `obsolete`, that a symbol is gone from it. It does not prove that a fix is
//!   correct: a file that exists at the pin says where the reviewer looked, not
//!   that what it describes is right. An opaque identifier proves nothing about
//!   the commit at all.
//! - The engine's necessary condition is about committed *code*, so a change inside
//!   the symbol's span is enough for it: a comment-only or whitespace-only edit moves
//!   the source hash exactly as a real fix does, even though nothing about the
//!   behavior changed. Telling the two apart is the sufficiency judgment of FR-23's
//!   independent challenge (W7), not something this engine measures or claims.
//! - Cross-candidate promotion and reconciliation is W10, so this slice draws the
//!   boundary deliberately and no further: a finding of another candidate of the
//!   same repository is shown in the related read as read-only context, an
//!   operation on it is refused `finding_other_candidate`, and a `create` whose
//!   key another candidate already uses makes this candidate's own finding. The
//!   deduplication key is per candidate, so two candidates may carry one key.
//! - A `create` deduplicates against what this claim was shown: a key naming a
//!   shown finding, of this candidate or another, is refused `duplicate_of:<id>`,
//!   while a key only a finding this claim never saw carries is allowed, because a
//!   reviewer cannot deduplicate against what it was not shown and refusing would
//!   disclose that the finding exists. Until W10, a candidate whose only match is
//!   another candidate's finding owns no row of its own for it; the refused
//!   create's transition keeps `duplicate_of` pointing at the foreign id, so the
//!   T5 finalization can report it as already recorded in another candidate.
//! - A `duplicate_of` refusal names only what the proposal wrote when the finding was
//!   not shown: that candidate's own finding still cannot be duplicated, so the
//!   create is refused, but with `duplicate_of:<deduplication key>` instead of its id.
//!   A stored id, state, fingerprint or symbol of a finding this claim never read is
//!   exactly the disclosure the unshown refusals exist to prevent.
//! - Evidence is a citation, and the shape rule is exhaustive: any evidence id that
//!   contains a colon is a commit-path citation and never opaque text. It must be
//!   `<hex>:<non-empty path>` — 7 to 64 hex digits naming exactly one object, which
//!   must be the pinned commit, so a prefix a blob or a tree also matches is
//!   ambiguous and names none — and the path must be a plain repository path of a
//!   regular file at that commit, inside the finding's scope. `:<path>`, `:`,
//!   `<pinned sha>:` and `<hex>:` are all refused, each for its own stable reason.
//!   An `obsolete` may also cite the file that held its scope at that scope's seen
//!   commit when the pin carries nothing at that path: the file's absence at the pin
//!   is the claim being made, so the citation names the code the finding was written
//!   about. The citation is still written `<pinned sha>:<path>`, because every
//!   citation names the pin; what the engine checks is that the path was a regular
//!   file at that scope's seen commit and inside the finding's scope. A citation of
//!   the form `<seen commit>:<path>` is therefore refused `evidence_not_at_commit`
//!   like any other commit that is not the pin. A `resolve` keeps needing a regular
//!   file at the pin.
//! - A closure needs verifiable evidence: `resolve` and `obsolete` are refused
//!   `evidence_not_verifiable` unless one of their evidence ids is such a citation.
//!   An opaque identifier with a reason is still accepted beside one, and remains the
//!   only evidence `retain`, `enrich`, `inconclusive` and `reopen` need, because none
//!   of them closes a finding.
//! - A state change is decided by the finding's own committed code, never by the
//!   evidence a reviewer attaches: `resolve` needs a primary symbol whose
//!   committed span at the pinned commit differs from the hash it was seen with,
//!   `obsolete` needs every primary symbol gone and none of their spans present
//!   under another name, and `reopen` needs a primary span back at its seen hash.
//!   This is a **necessary** condition only. Whether a fix is actually correct —
//!   that the changed code is the right change — is the independent challenge of
//!   FR-23, which belongs to W7, and the engine never claims it. Evidence stays a
//!   citation: required by the contract, stored with the transition, and unable to
//!   move a finding by itself.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use crate::contract::{self, Document};
use crate::worker::{Role, job_role};
use crate::{
    ChangeImpact, Error, SOURCE_EXTENSIONS, StructuralGraph, is_ancestor, is_query_target_kind,
    read_committed_sources, resolve_commit,
};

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
/// snapshot this claim was shown.
///
/// A reviewer may only operate on the history the engine sent it, so naming any
/// other finding — including one recorded after its read — is the protocol breach
/// FR-27 describes and is recorded as a violation instead of merely refused.
/// Refusal: the proposal names a finding this claim was not shown.
///
/// A reviewer proposal is answered with this reason whether or not the finding
/// exists: the refusal names the identifier the proposal wrote and nothing the store
/// holds, so a proposal cannot be used to learn that a finding exists. The
/// read paths outside reviewer tools — `job transitions` and its siblings — are
/// where an identifier that names nothing is reported as such (`unknown_finding`).
pub const FINDING_NOT_SHOWN_REASON: &str = "finding_not_shown";

/// The recorded reason an operation is refused because the fingerprint it echoed
/// is not the one this claim was shown for that finding.
///
/// A fingerprint borrowed from another finding, or invented, would let a proposal
/// describe state the reviewer never saw, so it is a protocol breach and is
/// recorded as a violation.
pub const FINGERPRINT_NOT_SHOWN_REASON: &str = "fingerprint_not_shown";

/// The recorded reason an `obsolete` is refused because no symbol of the finding
/// disappeared at the pinned commit.
///
/// Absence of a later report is not evidence that a behavior is gone; the symbol
/// disappearing from the committed sources at the job's pinned commit is.
pub const OBSOLESCENCE_NOT_EVIDENT_REASON: &str = "obsolescence_not_evident";

/// The recorded reason an operation is refused because the finding moved on.
///
/// The finding's fingerprint or the candidate's generation changed since the
/// reviewer was shown the finding, so the proposal describes state that no longer
/// holds. It stays in the history and is never applied.
pub const STALE_REASON: &str = "stale";

/// The recorded reason an operation is refused because the candidate is closed.
///
/// Closing a candidate freezes its findings for reporting: reconciliation may not
/// add a finding or change one afterwards, so a closed candidate's finalization is
/// the same on every read. Claiming such a job is still allowed; the refusal happens
/// here, when the claim proposes operations.
pub const CANDIDATE_CLOSED_REASON: &str = "candidate_closed";

/// The prefix a refused `create` records with what it duplicated.
///
/// The payload is the stored finding's id when this claim was shown that finding — the
/// reviewer already holds it, and the finalization needs it — and otherwise only the
/// deduplication key the proposal wrote, because a finding the claim never read must
/// not be disclosed by the refusal.
pub const DUPLICATE_OF_PREFIX: &str = "duplicate_of:";

/// The recorded reason an operation is refused for carrying no evidence.
pub const MISSING_EVIDENCE_REASON: &str = "missing_evidence";

/// The recorded reason an operation is refused for stating no reason.
pub const MISSING_REASON_REASON: &str = "missing_reason";

/// The recorded reason an operation is refused because its evidence names a
/// commit other than the job's pinned one.
pub const EVIDENCE_NOT_AT_COMMIT_REASON: &str = "evidence_not_at_commit";

/// Refusal: the finding's own code is unchanged at the pinned commit.
pub const CODE_UNCHANGED_REASON: &str = "code_unchanged";

/// Refusal: every primary symbol of the finding is gone from the pinned commit.
///
/// The reviewer's next step is `obsolete`, not `resolve`: there is no changed code
/// to resolve because there is no code left at the pin.
pub const RESOLVE_TARGET_GONE_REASON: &str = "resolve_target_gone";

/// Refusal: no primary symbol records the source it was seen with.
///
/// A row whose committed span the store could not read — a legacy row carried over
/// by the migration, or a seam row recorded against an unreadable commit — has no
/// baseline, so nothing about its code can be said either way.
pub const NO_BASELINE_REASON: &str = "no_baseline";

/// Refusal: the condition a `reopen` claims returned is not the code at the pin.
pub const CONDITION_NOT_RETURNED_REASON: &str = "condition_not_returned";

/// Refusal: a `<pinned sha>:<path>` evidence id names a file outside the finding.
pub const EVIDENCE_NOT_IN_SCOPE_REASON: &str = "evidence_not_in_scope";

/// Refusal: a closure carries no citation the engine can verify.
///
/// A `resolve` or an `obsolete` is a closure, so it needs at least one evidence id
/// that is a commit-path citation of this finding at the pin. An opaque engine
/// identifier beside a reason stays an accepted *accompanying* citation — it is
/// required, stored and reported — but it can never be the only evidence for
/// closing a finding, because nothing about it can be checked.
pub const EVIDENCE_NOT_VERIFIABLE_REASON: &str = "evidence_not_verifiable";

/// Refusal: a `<pinned sha>:<path>` evidence id cites a path the pin does not have.
pub const EVIDENCE_PATH_NOT_FOUND_REASON: &str = "evidence_path_not_found";

/// Refusal: an operation added a symbol the pinned commit does not define.
pub const SYMBOL_NOT_FOUND_REASON: &str = "symbol_not_found";

/// Refusal: the operation names a finding of another candidate of this repository.
///
/// The finding is visible in the related read as context, but reconciling it is not
/// this candidate's business: see the cross-candidate limit in this module's docs.
pub const FINDING_OTHER_CANDIDATE_REASON: &str = "finding_other_candidate";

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
    /// The check the finding belongs to, as the submission named it.
    ///
    /// The store resolves it against the catalog so a finding can rest on a label its
    /// own check declares; a check the catalog does not define declares no label.
    pub check_id: String,
    /// Short human title of the finding.
    pub title: String,
    /// Full detail: the causal explanation followed by the suggestion.
    pub detail: String,
    /// The `{file}#{name}` scope the finding concerns, from [`finding_scope`].
    pub scope: String,
}

/// What an `enrich` adds to a finding beyond evidence.
///
/// FR-27 allows an enrichment to add detail, affected symbols, scope and impact.
/// Scope and impact are stated as text; the symbols are `{file}#{name}` scopes the
/// store merges into the finding's own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Enrichment {
    /// More detail to append to the finding's detail.
    pub detail: Option<String>,
    /// The impact the reviewer adds, appended with the detail.
    pub impact: Option<String>,
    /// The `{file}#{name}` scopes the enrichment adds.
    pub symbols: Vec<String>,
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
    /// What an `enrich` adds beyond evidence.
    pub enrichment: Enrichment,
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
        check_id: text(fields, "check_id").unwrap_or_default(),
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
        enrichment: Enrichment {
            detail: text(fields, "detail"),
            impact: text(fields, "impact"),
            symbols: texts(fields, "symbols"),
        },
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

/// The fingerprint a finding carries at one revision.
///
/// A deterministic hash of the finding it belongs to, that finding's revision, its
/// state and the evidence attached to it. The value is therefore bound to one
/// finding and moves on every applied change, including a state-only one, so two
/// proposals that echo the same value cannot both apply and a value computed for
/// another finding names nothing here. A reviewer cannot compute it: the revision
/// and the finding identifier are the store's own state.
pub fn finding_fingerprint(
    finding_id: &str,
    revision: i64,
    state: &str,
    evidence: &[String],
) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(PRIME);
        }
    };
    feed(finding_id.as_bytes());
    feed(&[0]);
    feed(revision.to_string().as_bytes());
    feed(&[0]);
    feed(state.as_bytes());
    for item in evidence {
        feed(&[0]);
        feed(item.as_bytes());
    }
    format!("{hash:016x}")
}

/// The file half of one `{file}#{name}` scope.
pub fn scope_file(scope: &str) -> Option<&str> {
    scope
        .split_once('#')
        .map(|(file, _)| file)
        .filter(|file| !file.is_empty())
}

/// What a `duplicate_of` refusal names, when the reason carries one.
///
/// Either a shown finding's stored id or, for a finding this claim never read, the
/// deduplication key the proposal wrote.
pub fn duplicate_of(reason: &str) -> Option<&str> {
    reason.strip_prefix(DUPLICATE_OF_PREFIX)
}

/// Whether two commit references are two spellings of one commit.
///
/// Two references are the same commit when each is a hexadecimal reference of at least seven
/// digits and one is a prefix of the other, in either case. **Neither side has to be the longer
/// one**: a document may name the pin by an abbreviation while a citation names it in full, and
/// the citation may equally be the shorter of the two. A rule that required one side to be no
/// longer than the other was a second comparison wearing this one's name, and it refused a
/// citation that named the pin perfectly well.
///
/// One rule for every reader that compares a supplied reference with a pinned commit, so a
/// spelling is accepted or refused the same way wherever it appears. What a spelling *names* — an
/// object that exists, and exactly one — is the store's question, not this function's.
pub fn same_commit(given: &str, commit: &str) -> bool {
    let (short, long) = if given.len() <= commit.len() {
        (given, commit)
    } else {
        (commit, given)
    };
    commit_reference(short)
        && commit_reference(long)
        && long
            .to_ascii_lowercase()
            .starts_with(&short.to_ascii_lowercase())
}

/// Whether one evidence identifier names a commit by (possibly abbreviated) id.
///
/// FR-27's evidence grammar has three forms, stated here once:
///
/// - **a commit reference**: 7 to 64 hex digits, resolved as an *object prefix*, not
///   as a revision. A branch or tag whose name is hex digits is not an object id, so
///   it names nothing here, and the prefix must name exactly one object of any kind
///   and that object must be the job's pinned commit: a prefix a blob, a tree or a
///   second commit also matches is ambiguous in the repository and names no single
///   object, however many of its matches happen to be commits. A full-length id is
///   compared with the pin directly, in either case.
/// - **`<pinned sha>:<path>`**: a plain repository-relative path that the
///   pinned commit's tree really carries, which is the only other form that binds
///   evidence to that commit. The sha half is compared with [`same_commit`], so a
///   hexadecimal abbreviation names the pin exactly as a full id does.
/// - **any other identifier**: an opaque engine identifier. It is accepted only
///   beside a non-empty reason, because nothing about it binds it to a commit.
///
/// What this proves: the evidence names the pinned commit unambiguously, and a cited
/// path is a regular file the pin's tree carries — so the reviewer looked at code
/// that is really there at the pin. A directory, a gitlink and a symlink are not that
/// file: a symlink is a link target, and this slice never follows one to claim
/// otherwise.
/// What it does not prove: that the fix is right. A file existing at the pin says
/// where the reviewer looked, not that what the reviewer says about it holds, and an
/// opaque identifier proves nothing about the commit at all.
pub fn commit_reference(evidence_id: &str) -> bool {
    (7..=64).contains(&evidence_id.len())
        && evidence_id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether `commit`'s tree carries `path` as a regular file.
///
/// One `git ls-tree` read of the exact commit answers the whole question. A directory, a gitlink
/// and a symlink are not that file: a symlink is a link target, and this never follows one to
/// claim otherwise. An entry Git reports under another path is not a match for this one.
pub fn commit_has_path(repo: &Path, commit: &str, path: &str) -> Result<bool, Error> {
    if !plain_path(path) {
        return Ok(false);
    }
    Ok(crate::git::commit_entry(repo, commit, path)?
        .is_some_and(|entry| entry.path == path && entry.is_regular_file()))
}

/// The path of one `<full pinned sha>:<path>` evidence identifier.
///
/// This parses the form; it does not read the commit. The caller checks the path
/// with [`plain_path`] and then asks Git whether the pinned commit carries it
/// ([`reviewgraph_core::commit_has_path`]), because evidence that cites a file the
/// pin does not have cites nothing.
pub fn commit_path<'a>(evidence_id: &'a str, commit: &str) -> Option<&'a str> {
    // The sha half is hex, so its case is not significant: an uppercase spelling
    // names the same commit a bare uppercase id already does. The rest is returned
    // as it was written, empty included: an empty path is a citation that names no
    // file, which the caller refuses as such instead of reading it as opaque text.
    let (sha, path) = commit_path_shape(evidence_id)?;
    // The same rule the ref comparison uses, so an abbreviation names the commit here too: one
    // reader that accepted a prefix while another demanded the full id was the inconsistency this
    // call site had.
    (commit_reference(sha) && same_commit(sha, commit)).then_some(path)
}

/// The two halves of the `<commit>:<path>` shape: any id that contains a colon.
///
/// The shape is **exhaustive**: an evidence id with a colon anywhere is a commit-path
/// citation and never opaque engine text. Treating a mistyped, empty or stale commit
/// half as opaque would let `:<path>`, `:` or an old commit id fall through to "any
/// identifier beside a reason", so the shape decides first; the caller then requires
/// the commit half to be 7 to 64 hex digits naming exactly the job's pinned commit,
/// and the path half to be a plain path of a regular file inside the finding's scope.
pub fn commit_path_shape(evidence_id: &str) -> Option<(&str, &str)> {
    evidence_id.split_once(':')
}

/// Whether `path` is a plain repository-relative path.
///
/// Plain means it stays inside the repository at every segment: not absolute, not
/// leading with `-` (which a Git command line would read as an option), no `..`
/// or `.` segment, no empty segment and no NUL. A path outside the repository
/// would make the existence check answer about something other than this commit.
pub fn plain_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.starts_with('-')
        && !path.contains('\0')
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// The committed source text of every symbol one commit defines.
///
/// The text is the exact span the extractor reports for the definition, read from
/// the commit's own blobs, so it is the code the symbol stands for rather than the
/// file around it. A scope a file only carries as its module falls back to that
/// module's span, and a scope several code definitions share is their spans in
/// order: one scope therefore has one source, whatever the commit's shape.
/// [`source_hash`] is the git object hash of this text, so two commits agree on a
/// symbol exactly when its committed code is the same.
pub fn symbol_sources(repo: &Path, commit: &str) -> Result<BTreeMap<String, String>, Error> {
    let sources = read_committed_sources(repo, commit, SOURCE_EXTENSIONS)?;
    let graph = StructuralGraph::from_sources(&sources)?;
    let mut spans: BTreeMap<String, SymbolSpans> = BTreeMap::new();
    for definition in graph.definitions() {
        let Some(text) = sources.files().get(&definition.file) else {
            continue;
        };
        let start = definition.span_start.min(text.len());
        let end = definition.span_end.min(text.len());
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        let code = is_query_target_kind(&definition.kind);
        spans
            .entry(symbol_id(&definition.file, &definition.name))
            .or_insert_with(|| (definition.file.clone(), Vec::new()))
            .1
            .push((start, end, code));
    }
    let mut symbol_sources = BTreeMap::new();
    for (symbol, (file, pieces)) in spans {
        let Some(text) = sources.files().get(&file) else {
            continue;
        };
        // A module span covers the whole file, so a code definition of the same
        // name is what the symbol means; only a module-only scope uses the file.
        let has_code = pieces.iter().any(|(_, _, code)| *code);
        let mut kept: Vec<(usize, usize)> = pieces
            .iter()
            .filter(|(_, _, code)| !has_code || *code)
            .map(|(start, end, _)| (*start, *end))
            .collect();
        kept.sort_unstable();
        kept.dedup();
        let mut source = String::new();
        for (index, (start, end)) in kept.iter().enumerate() {
            if index > 0 {
                source.push('\0');
            }
            source.push_str(&text[*start..*end]);
        }
        symbol_sources.insert(symbol, source);
    }
    Ok(symbol_sources)
}

/// One scope's committed spans: the file they live in and, for each definition,
/// its byte range and whether it is code rather than the file's own module.
type SymbolSpans = (String, Vec<(usize, usize, bool)>);

/// The hash Git gives one piece of committed source in this repository.
///
/// The value comes from `git hash-object --stdin`, so it is the repository's own
/// object hash rather than a second implementation of it, and the text travels on
/// standard input instead of a command line.
pub fn source_hash(repo: &Path, text: &str) -> Result<String, Error> {
    crate::git::hash_object(repo, text.as_bytes())
}

/// The symbol scopes of `symbols` that `commit` no longer defines.
///
/// This is the engine-verifiable half of FR-27's `obsolete`: a behavior no longer
/// exists when the symbol it lives in is gone from the committed sources at the
/// job's pinned commit. The reading is the same symbol-granular one the related
/// selection uses — a scope is `{file}#{name}` — so a file that merely changed, or
/// a call that no longer appears, does not make its neighbors vanish. A commit Git
/// cannot read is an error, never an empty answer.
pub fn missing_symbols(
    repo: &Path,
    commit: &str,
    symbols: &[String],
) -> Result<Vec<String>, Error> {
    if symbols.is_empty() {
        return Ok(Vec::new());
    }
    let sources = read_committed_sources(repo, commit, SOURCE_EXTENSIONS)?;
    let graph = StructuralGraph::from_sources(&sources)?;
    let defined: BTreeSet<String> = graph
        .definitions()
        .iter()
        .map(|definition| symbol_id(&definition.file, &definition.name))
        .collect();
    Ok(symbols
        .iter()
        .filter(|symbol| !defined.contains(*symbol))
        .cloned()
        .collect())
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

/// What one commit's relation to a candidate's branch is, as far as Git can say.
///
/// Reachability, not lineage: nothing in this build stores the list of commits a candidate
/// reviewed (the PRD's `candidate_commits` table), so the only honest question about "on the
/// candidate's branch" is whether the commit is in that branch's history — and Git answers that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchMembership {
    /// The commit is in the branch's history: reachable from its tip, or is that tip.
    In,
    /// The commit is not in the branch's history, and the answer is definite.
    Out,
    /// Neither the branch ref nor the recorded head resolves, so membership is not established.
    Unestablished,
}

/// Whether `commit` is in the history of the branch a candidate was opened on.
///
/// The branch ref is what the candidate recorded, so it is resolved first: a branch that moved
/// on since the candidate was opened still decides, because a commit made afterwards is in its
/// history and the PRD records such a commit as drift rather than as an error. When the ref no
/// longer resolves — a branch that was merged and renamed, or deleted — the recorded head stands
/// in for it: that is the history the candidate actually reviewed, and answering from it keeps a
/// real submission decidable instead of failing open. When neither resolves the answer is
/// [`BranchMembership::Unestablished`], never `In`: nothing is admitted on a guess.
///
/// A commit reaches itself, so the branch tip and the recorded head are both `In`.
pub fn branch_membership(
    repo: &Path,
    commit: &str,
    branch_ref: &str,
    recorded_head: &str,
) -> Result<BranchMembership, Error> {
    let tip = resolving(repo, branch_ref)?;
    let descendant = match tip {
        Some(tip) => tip,
        None => match resolving(repo, recorded_head)? {
            Some(head) => head,
            None => return Ok(BranchMembership::Unestablished),
        },
    };
    if is_ancestor(repo, commit, &descendant)? {
        Ok(BranchMembership::In)
    } else {
        Ok(BranchMembership::Out)
    }
}

/// The commit `rev` names, or `None` when it names none inside a repository this build can open.
///
/// An unresolved reference and an unreadable repository are different answers: only the first is
/// `None`, and the second stays an error, because it would otherwise read as "that branch is gone"
/// in a repository this build cannot see at all.
fn resolving(repo: &Path, rev: &str) -> Result<Option<String>, Error> {
    match resolve_commit(repo, rev) {
        Ok(commit) => Ok(Some(commit)),
        Err(Error::RevisionNotCommit { .. }) => Ok(None),
        Err(other) => Err(other),
    }
}
