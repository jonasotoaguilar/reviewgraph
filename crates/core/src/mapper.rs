//! The typed `rg_map_submit` submission: one mapper's proposal about one pinned revision.
//!
//! A submission is a **proposal**. The contract settles its shape ([`crate::contract`] holds the
//! single declaration), and this module applies the rules that need the whole document at once:
//! an edge must join two nodes the same submission declares, a check candidate must name a real
//! catalog check and one of those nodes, a scope must be a plain relative path, and an evidence
//! id that cites a `<commit>:<path>` must cite the submission's own commit. Whether an id really
//! exists is the store's question, because only the store holds the recorded ids — so this
//! module decides what a submission *claims*, and the store decides what it *proves*.
//!
//! Nothing here writes, opens a store, reads Git or runs a model: a document either is a
//! submission the engine is willing to consider or it is refused with the field named.

use crate::catalog;
use crate::contract::{self, Document};
use crate::error::Error;
use crate::reconcile;

/// The tool name the PRD gives the mapper's submission, from its role table.
pub const TOOL: &str = "rg_map_submit";

/// The provenance a submission may claim: `mapper`, and nothing else.
///
/// S4 names four provenances. `native` is what the engine established itself, `reviewer` and
/// `user` are writers this build does not have yet, and a submission is a mapper's proposal, so
/// the contract admits one value and the store's column refuses `native` besides.
pub const PROVENANCE: &[&str] = &["mapper"];

/// The provenances the store's column admits: every proposal-shaped one.
///
/// `native` is absent deliberately: a native annotation is the projection of the store's own
/// graph, coverage and finding rows, so a stored row claiming it would be an impersonation with
/// no source behind it.
pub const STORED_PROVENANCE: &[&str] = &["mapper", "reviewer", "user"];

/// The confidence scale a mapper states its own measurement on.
///
/// A reviewer's confidence also includes `unknown`; a mapper states what it measured, and what it
/// could not establish travels in its gaps instead, so the absence of a measurement is not a
/// fourth value here.
pub const CONFIDENCE: &[&str] = &["low", "medium", "high"];

/// The node kinds a map may carry, from FR-24's vocabulary.
pub const NODE_KINDS: &[&str] = &[
    "entry_point",
    "trust_boundary",
    "access_control",
    "sink",
    "asset",
    "definition",
    "other",
];

/// The edge kinds a submission may name: the same set the surface graph draws.
///
/// A submitted edge is always inferred, whatever kind it names, because a mapper offers a
/// reading rather than a derivation.
pub const EDGE_KINDS: &[&str] = &[
    "calls",
    "may_flow_to",
    "crosses_boundary",
    "guarded_by",
    "reads",
    "writes",
    "depends_on",
    "exposes",
    "checked_by",
    "has_finding",
];

/// The gap kinds a submission may report.
///
/// The first five are the surface graph's own standing unknowns, so a gap and an unknown speak
/// one language; `scope` states a boundary of the mapper's own pass, and `other` is the honest
/// remainder rather than a silent omission.
pub const GAP_KINDS: &[&str] = &[
    "unresolved_call",
    "reflection",
    "generated_code",
    "dynamic_dispatch",
    "external_contract",
    "scope",
    "other",
];

/// The sources an evidence id can resolve from, in the order the store consults them.
pub const EVIDENCE_SOURCES: &[&str] = &["coverage", "finding", "declared", "path"];

/// One node a mapper proposes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// The submission-local key edges and checks refer to.
    pub key: String,
    /// Repository-relative path the node sits in.
    pub path: String,
    /// The symbol's name, when the node is a definition.
    pub name: Option<String>,
    /// First line of the node, when the mapper stated one.
    pub line_start: Option<usize>,
    /// Last line of the node, when the mapper stated one.
    pub line_end: Option<usize>,
    /// One of [`NODE_KINDS`].
    pub kind: String,
    /// Why the mapper put this node in the map.
    pub note: String,
}

/// One edge a mapper proposes. Always inferred; a submission has no exact form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    /// The `key` of the node the edge leaves.
    pub from: String,
    /// The `key` of the node the edge reaches.
    pub to: String,
    /// One of [`EDGE_KINDS`].
    pub kind: String,
    /// One of [`CONFIDENCE`].
    pub confidence: String,
    /// What the mapper's reading rests on, in its own words.
    pub basis: String,
}

/// One check a mapper wants applied to a node it mapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// The `key` of the node the check would be about.
    pub node: String,
    /// A catalog check id.
    pub check: String,
    /// Why the check applies here.
    pub reason: String,
}

/// One thing the mapper could not establish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    /// One of [`GAP_KINDS`].
    pub kind: String,
    /// Where the gap is, when the mapper could place it.
    pub path: Option<String>,
    /// The line the gap is at, when the mapper stated one.
    pub line: Option<usize>,
    /// What could not be established.
    pub note: String,
}

/// One accepted submission, as the store records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    /// The full commit id the submission is about.
    pub commit: String,
    /// The tree of that commit, as the mapper stated it.
    pub tree: String,
    /// The scope the mapper read, when it stated one.
    pub scope: Option<String>,
    /// The provenance it claimed, which is `mapper`.
    pub provenance: String,
    /// The mapper's own confidence.
    pub confidence: String,
    /// The nodes it proposes.
    pub nodes: Vec<Node>,
    /// The edges it proposes, all inferred.
    pub edges: Vec<Edge>,
    /// The checks it wants applied.
    pub checks: Vec<Check>,
    /// The evidence ids it cites and the engine can use.
    pub evidence: Vec<String>,
    /// The evidence ids it cites that cannot be used as they are written, each with the reason.
    ///
    /// They stay here rather than failing the read on their own: the store also has ids it cannot
    /// resolve, and one refusal naming every offending id is what stops a mapper learning by
    /// probing. The reason travels with the id so the refusal can say why.
    pub unusable_evidence: Vec<(String, String)>,
    /// The gaps it reports.
    pub gaps: Vec<Gap>,
}

impl Submission {
    /// Every evidence id the submission cites that the engine can use, once each, in order.
    pub fn evidence_ids(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = Vec::new();
        for id in &self.evidence {
            if !ids.contains(&id.as_str()) {
                ids.push(id);
            }
        }
        ids
    }
}

/// Validate `document` as an `rg_map_submit` submission and read it.
///
/// The contract refuses the shape — an unknown field, a missing one, a wrong type, a provenance
/// other than `mapper`, an edge claiming to be exact — naming the field. This function then
/// refuses what only the whole document can show, also naming the field:
///
/// - a duplicate node key, because two nodes one key names are ambiguous for every edge;
/// - an edge or check naming a node key the submission does not declare;
/// - a check the catalog does not define;
/// - a commit or tree that is not a commit reference;
/// - an evidence id citing a commit other than the submission's own, or a path that is not a
///   plain repository-relative path;
/// - a scope that is not a plain repository-relative path.
///
/// What it does not decide: whether an evidence id exists. The store holds the recorded ids and
/// the committed trees, so it answers that, and refusing there names every id at once.
pub fn submission(document: &Document<'_>) -> Result<Submission, Error> {
    contract::tool_contract(TOOL)?.validate(document)?;
    let Document::Object(fields) = document else {
        // The contract already refused anything else.
        return Err(invalid("the document must be a JSON object"));
    };

    let ref_fields: &[(&str, Document<'_>)] = match field(fields, "ref") {
        Some(Document::Object(fields)) => fields,
        // The contract refused anything but an object here.
        _ => return Err(invalid("field `ref` must be an object")),
    };
    let commit = text(ref_fields, "commit");
    let tree = text(ref_fields, "tree");
    if !reconcile::commit_reference(&commit) {
        return Err(invalid(
            "field `ref.commit` must be a full commit id of 7 to 64 hexadecimal digits",
        ));
    }
    if !reconcile::commit_reference(&tree) {
        return Err(invalid(
            "field `ref.tree` must be a tree id of 7 to 64 hexadecimal digits",
        ));
    }
    let scope = field(fields, "scope").and_then(|value| match value {
        Document::Text(scope) => Some((*scope).to_owned()),
        _ => None,
    });
    if let Some(scope) = &scope
        && !reconcile::plain_path(scope)
    {
        return Err(invalid(
            "field `scope` must be a plain repository-relative path: not absolute, not leading \
             with `-`, and without `.` or `..` segments",
        ));
    }

    let mut nodes = Vec::new();
    for (index, node) in objects(fields, "nodes").iter().enumerate() {
        let key = text(node, "key");
        if nodes.iter().any(|node: &Node| node.key == key) {
            return Err(invalid(&format!(
                "field `nodes[{index}].key` is `{key}`, which another node already uses; two \
                 nodes one key names are ambiguous for every edge that refers to it"
            )));
        }
        let path = text(node, "path");
        if !reconcile::plain_path(&path) {
            return Err(invalid(&format!(
                "field `nodes[{index}].path` must be a plain repository-relative path"
            )));
        }
        let name = optional_text(node, "name");
        let line_start = line(node, "line");
        let line_end = line(node, "line_end");
        if let (Some(start), Some(end)) = (line_start, line_end)
            && end < start
        {
            return Err(invalid(&format!(
                "field `nodes[{index}].line_end` is {end}, before the node's first line {start}"
            )));
        }
        nodes.push(Node {
            key,
            path,
            name,
            line_start,
            line_end,
            kind: text(node, "kind"),
            note: text(node, "note"),
        });
    }

    let keys: Vec<&str> = nodes.iter().map(|node| node.key.as_str()).collect();
    let mut edges = Vec::new();
    for (index, edge) in objects(fields, "edges").iter().enumerate() {
        let from = text(edge, "from");
        let to = text(edge, "to");
        for (field_name, key) in [("from", &from), ("to", &to)] {
            if !keys.contains(&key.as_str()) {
                return Err(invalid(&format!(
                    "field `edges[{index}].{field_name}` is `{key}`, which is not a node key this \
                     submission declares"
                )));
            }
        }
        edges.push(Edge {
            from,
            to,
            kind: text(edge, "kind"),
            confidence: text(edge, "confidence"),
            basis: text(edge, "basis"),
        });
    }

    let mut checks = Vec::new();
    for (index, check) in objects(fields, "check_candidates").iter().enumerate() {
        let node = text(check, "node");
        if !keys.contains(&node.as_str()) {
            return Err(invalid(&format!(
                "field `check_candidates[{index}].node` is `{node}`, which is not a node key this \
                 submission declares"
            )));
        }
        let id = text(check, "check");
        if !catalog::known(&id) {
            return Err(invalid(&format!(
                "field `check_candidates[{index}].check` is `{id}`, which is not a catalog check; \
                 a mapper names a check the catalog defines rather than inventing one"
            )));
        }
        checks.push(Check {
            node,
            check: id,
            reason: text(check, "reason"),
        });
    }

    // Whether a citation names the pinned commit is decided by [`classify_evidence`], against the
    // commit the engine resolved: the document's own spelling of the ref is a claim, and a
    // citation may spell the same commit with more or fewer digits than it does.
    let evidence = texts(fields, "evidence");

    let mut gaps = Vec::new();
    for gap in objects(fields, "gaps") {
        gaps.push(Gap {
            kind: text(gap, "kind"),
            path: optional_text(gap, "path"),
            line: line(gap, "line"),
            note: text(gap, "note"),
        });
    }

    Ok(Submission {
        commit,
        tree,
        scope,
        provenance: text(fields, "provenance"),
        confidence: text(fields, "confidence"),
        nodes,
        edges,
        checks,
        evidence,
        unusable_evidence: Vec::new(),
        gaps,
    })
}

/// Decide which of the submission's evidence citations name the commit the engine resolved.
///
/// This is the one place a citation's commit half is compared, and it calls
/// [`reconcile::same_commit`] against `pinned` — the **resolved** commit, never the document's
/// spelling, so two spellings of one identity are one identity in both directions of length. An
/// id whose commit half names another commit, or is not a reference at all, cannot be used as
/// written: it moves to [`Submission::unusable_evidence`] with its reason, where the store refuses
/// it beside the ids it cannot resolve, in one refusal naming every offending id.
pub fn classify_evidence(submission: &mut Submission, pinned: &str) {
    let mut usable = Vec::new();
    for id in std::mem::take(&mut submission.evidence) {
        if reconcile::commit_path_shape(&id).is_none() {
            usable.push(id);
            continue;
        }
        match reconcile::commit_path(&id, pinned) {
            None => submission.unusable_evidence.push((
                id,
                format!("whose commit is not this submission's commit {pinned}"),
            )),
            Some(path) if !reconcile::plain_path(path) => submission.unusable_evidence.push((
                id,
                "whose path is not a plain repository-relative path".to_owned(),
            )),
            Some(_) => usable.push(id),
        }
    }
    submission.evidence = usable;
}

/// A refusal about this submission, with the field already named in the reason.
fn invalid(reason: &str) -> Error {
    Error::InvalidWorkerDocument {
        tool: TOOL.to_owned(),
        detail: reason.to_owned(),
    }
}

/// One field of an object document.
fn field<'a>(fields: &'a [(&'a str, Document<'a>)], name: &str) -> Option<&'a Document<'a>> {
    fields
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// One string field. The contract has already refused an empty string.
fn text(fields: &[(&str, Document<'_>)], name: &str) -> String {
    match field(fields, name) {
        Some(Document::Text(value)) => (*value).to_owned(),
        _ => String::new(),
    }
}

/// One optional string field.
fn optional_text(fields: &[(&str, Document<'_>)], name: &str) -> Option<String> {
    match field(fields, name) {
        Some(Document::Text(value)) => Some((*value).to_owned()),
        _ => None,
    }
}

/// One array-of-strings field.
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

/// One array-of-objects field, in document order.
fn objects<'a>(
    fields: &'a [(&'a str, Document<'a>)],
    name: &str,
) -> Vec<&'a [(&'a str, Document<'a>)]> {
    match field(fields, name) {
        Some(Document::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Document::Object(fields) => Some(fields.as_slice()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// One whole-number field, as the line it states.
fn line(fields: &[(&str, Document<'_>)], name: &str) -> Option<usize> {
    match field(fields, name) {
        Some(Document::Number(value)) => Some(*value as usize),
        _ => None,
    }
}
