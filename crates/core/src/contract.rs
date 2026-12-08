//! Native contracts for the private worker tools.
//!
//! FR-19, FR-20, FR-22, FR-23 and FR-27 fix what each worker tool accepts and what
//! it returns. This module states those shapes once, as data, and checks a
//! JSON-shaped document against them before anything reads it: an unknown
//! field, a missing required field, a wrong type or an empty identifier is
//! refused with the tool and the offending field named, never ignored.
//!
//! A finding's dimensions are four independent fields and stay four: severity,
//! confidence, reachability and exploitability are each read as the claim stated
//! them, and no value is derived from another ([`validate_security_claims`] is the
//! one place a security claim's own fields are related, and it refuses a
//! contradiction rather than inferring a value).
//! The role that holds a tool is not restated here. [`ToolContract::roles`]
//! reads the existing role table in [`crate::worker`], and [`authorized_contract`]
//! refuses a role that does not hold the tool before the caller even reads the
//! document it wants to submit, so a tool cannot be granted in one place and
//! contracted in another.
//!
//! Nothing here runs a model, starts a process, reads a prompt or writes the
//! store: a document either matches its contract or it does not.

use crate::Error;
use crate::worker::{Role, WORKER_ROLES, authorize_tool};

/// The five review lenses of FR-05, as FR-19's plan and the configuration name
/// them. A future lens registry extends this list; no router may invent one.
pub const LENSES: &[&str] = &[
    "security",
    "correctness",
    "resilience",
    "maintainability",
    "performance",
];

/// The risk levels a router may select, from FR-04.
pub const RISK_LEVELS: &[&str] = &["low", "medium", "high"];

/// The built-in lens `text` names, under either spelling.
///
/// FR-19's wire sample uses the short name while the profile files carry the
/// `rg-` prefix, so both spellings name the same built-in lens. A reader that
/// needs the lens itself asks this function instead of stripping the prefix
/// again, so one normalization rule decides what a lens is called.
pub fn lens_name(text: &str) -> Option<&'static str> {
    let name = text.trim();
    let bare = name.strip_prefix("rg-").unwrap_or(name);
    LENSES.iter().find(|lens| **lens == bare).copied()
}

/// The terminal verdicts of FR-20.
pub const VERDICTS: &[&str] = &[
    "passed",
    "findings",
    "not_applicable",
    "insufficient_context",
];

/// The outcomes a check record defines, from FR-05 and FR-28.
pub const CHECK_OUTCOMES: &[&str] = &["passed", "failed", "not_applicable", "inconclusive"];

/// The reconciliation operations of FR-27's operations table.
///
/// A reviewer proposes one of these for each finding it compares with its own
/// analysis; the daemon validates and applies them. Nothing outside this table is
/// an operation the daemon could apply, so the contract accepts no other value.
pub const OPERATIONS: &[&str] = &[
    "create",
    "retain",
    "enrich",
    "resolve",
    "obsolete",
    "reopen",
    "inconclusive",
];

/// Finding severities, from FR-22.
pub const SEVERITIES: &[&str] = &["info", "low", "medium", "high", "critical"];

/// Finding confidences, from FR-22.
pub const CONFIDENCES: &[&str] = &["low", "medium", "high", "unknown"];

/// Security reachability classes, from FR-22.
pub const REACHABILITY: &[&str] = &["external", "internal", "local", "unreachable", "unknown"];

/// Security exploitability classes, from FR-22.
pub const EXPLOITABILITY: &[&str] = &[
    "trivial",
    "moderate",
    "difficult",
    "theoretical",
    "unknown",
    "not_applicable",
];

/// Blast-radius levels, from FR-22.
pub const BLAST_LEVELS: &[&str] = &["low", "medium", "high", "unknown"];

/// The exploitability classes that claim the issue can really be exploited.
///
/// FR-22's other three values say the opposite — `theoretical` is not claimed
/// feasible, `unknown` is not known, `not_applicable` is no claim at all — so only
/// these three turn a security payload into an exploitable finding.
const EXPLOITABLE_CLASSES: &[&str] = &["trivial", "moderate", "difficult"];

/// The severities of a claim whose consequence makes publishing it matter.
///
/// FR-22 forbids a published exploitable finding from a rejected or unreachable
/// hypothesis; `high` and `critical` are the severities a reader acts on.
const EXPLOITABLE_SEVERITIES: &[&str] = &["high", "critical"];

/// The decisions an independent verifier may submit, from FR-23.
pub const VERIFICATION_DECISIONS: &[&str] = &["confirmed", "rejected", "inconclusive"];

/// A document as a worker tool receives it, minimal enough to check natively.
///
/// The CLI and the daemon hand the contract the document they parsed; the
/// contract never parses text itself, so one reader stays responsible for the
/// wire format.
#[derive(Debug, Clone, PartialEq)]
pub enum Document<'a> {
    /// JSON `null`.
    Null,
    /// JSON `true` or `false`.
    Bool(bool),
    /// A number; only whole values are accepted where the contract wants one.
    Number(f64),
    /// A string.
    Text(&'a str),
    /// An array.
    Array(Vec<Document<'a>>),
    /// An object, its fields in document order.
    Object(Vec<(&'a str, Document<'a>)>),
}

impl Document<'_> {
    /// The document as canonical JSON text.
    ///
    /// Object fields are written in name order and a whole number is written as
    /// an integer, so two documents that carry the same values produce the same
    /// text. A store can therefore persist one payload and recognize an
    /// identical repeat by comparing the stored text with the new one.
    pub fn canonical_json(&self) -> String {
        let mut text = String::new();
        self.write_canonical(&mut text);
        text
    }

    fn write_canonical(&self, text: &mut String) {
        match self {
            Self::Null => text.push_str("null"),
            Self::Bool(true) => text.push_str("true"),
            Self::Bool(false) => text.push_str("false"),
            Self::Number(number) => {
                // A line number is a whole value; writing it as `2.0` would make
                // two spellings of one document compare as different payloads.
                if number.is_finite()
                    && number.fract() == 0.0
                    && number.abs() < 9_007_199_254_740_992.0
                {
                    text.push_str(&format!("{}", *number as i64));
                } else {
                    text.push_str(&number.to_string());
                }
            }
            Self::Text(value) => write_canonical_text(text, value),
            Self::Array(items) => {
                text.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        text.push(',');
                    }
                    item.write_canonical(text);
                }
                text.push(']');
            }
            Self::Object(fields) => {
                let mut sorted: Vec<&(&str, Self)> = fields.iter().collect();
                sorted.sort_by(|left, right| left.0.cmp(right.0));
                text.push('{');
                for (index, (name, value)) in sorted.iter().enumerate() {
                    if index > 0 {
                        text.push(',');
                    }
                    write_canonical_text(text, name);
                    text.push(':');
                    value.write_canonical(text);
                }
                text.push('}');
            }
        }
    }
}

/// One JSON string literal, escaped exactly as JSON requires.
fn write_canonical_text(text: &mut String, value: &str) {
    text.push('"');
    for character in value.chars() {
        match character {
            '"' => text.push_str("\\\""),
            '\\' => text.push_str("\\\\"),
            '\n' => text.push_str("\\n"),
            '\r' => text.push_str("\\r"),
            '\t' => text.push_str("\\t"),
            '\u{08}' => text.push_str("\\b"),
            '\u{0c}' => text.push_str("\\f"),
            control if (control as u32) < 0x20 => {
                text.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => text.push(other),
        }
    }
    text.push('"');
}

/// The value a contract field accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A non-empty string, whether an identifier or free text.
    Text,
    /// An array of non-empty strings.
    Texts,
    /// A whole line number, at least one.
    LineNumber,
    /// One of a fixed set of values.
    Choice(&'static [&'static str]),
    /// `true` or `false`, as JSON states them.
    ///
    /// A contract that accepts a boolean decides what the value may be; the shape alone does
    /// not make `false` acceptable anywhere it is accepted.
    Bool,
    /// A lens identifier: a known lens, or that lens under its `rg-` profile name.
    ///
    /// The FR-19 wire sample uses the short name while the profile files carry the
    /// `rg-` prefix, so both spellings name the same built-in lens.
    Lens,
    /// An object with exactly the given fields.
    Object(&'static [Field]),
    /// An array of objects with exactly the given fields.
    Objects(&'static [Field]),
}

/// One accepted field: its name, whether it is required and what it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    name: &'static str,
    required: bool,
    kind: Kind,
}

impl Field {
    /// The field name exactly as the PRD writes it.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Whether the document must supply this field.
    pub fn is_required(&self) -> bool {
        self.required
    }

    /// The value this field accepts.
    pub fn kind(&self) -> Kind {
        self.kind
    }
}

const fn required(name: &'static str, kind: Kind) -> Field {
    Field {
        name,
        required: true,
        kind,
    }
}

const fn optional(name: &'static str, kind: Kind) -> Field {
    Field {
        name,
        required: false,
        kind,
    }
}

/// One worker tool: the fields it accepts and the result it returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolContract {
    tool: &'static str,
    fields: &'static [Field],
    result: &'static str,
}

impl ToolContract {
    /// The tool name the PRD uses.
    pub fn tool(&self) -> &'static str {
        self.tool
    }

    /// Every field the contract accepts, required and optional.
    pub fn fields(&self) -> &'static [Field] {
        self.fields
    }

    /// What the tool returns, from the PRD's own wording.
    pub fn result(&self) -> &'static str {
        self.result
    }

    /// Every role whose allowlist holds this tool, in role-table order.
    pub fn roles(&self) -> impl Iterator<Item = &'static Role> {
        let tool = self.tool;
        WORKER_ROLES
            .iter()
            .filter(move |role| role.tools().contains(&tool))
    }

    /// Refuse `document` unless it matches this contract exactly.
    pub fn validate(&self, document: &Document<'_>) -> Result<(), Error> {
        let Document::Object(fields) = document else {
            return Err(refuse(
                self.tool,
                "the document must be a JSON object".to_owned(),
            ));
        };
        validate_fields(self.tool, "", fields, self.fields)?;
        self.validate_rules(fields)
    }

    /// The rules a field-by-field check cannot express.
    fn validate_rules(&self, fields: &[(&str, Document<'_>)]) -> Result<(), Error> {
        let value = |name: &str| {
            fields
                .iter()
                .find(|(field, _)| *field == name)
                .map(|(_, value)| value)
        };
        let empty = |name: &str| match value(name) {
            Some(Document::Array(items)) => items.is_empty(),
            Some(_) => false,
            None => true,
        };
        match self.tool {
            // FR-19: a router that selects nothing must say why, because the
            // routing decision is recorded separately from coverage.
            "rg_start" if empty("reviews") && empty("skipped") => {
                Err(refuse(self.tool, EMPTY_PLAN_REASON.to_owned()))
            }
            // FR-20: a verdict must agree with what it reports.
            "rg_submit" => {
                if let Some(Document::Text(verdict)) = value("verdict")
                    && *verdict == "findings"
                    && empty("findings")
                {
                    return Err(refuse(
                        self.tool,
                        "field `verdict` is `findings`, so `findings` must not be empty".to_owned(),
                    ));
                }
                validate_security_claims(self.tool, "findings", value("findings"))?;
                validate_security_claims(self.tool, "operations", value("operations"))?;
                validate_operations(self.tool, value("operations"))
            }
            // FR-22 states the security payload of every finding, including the
            // ones a reviewer records before it may operate on history.
            "rg_analysis" => validate_security_claims(self.tool, "findings", value("findings")),
            // FR-23: a decision names one hypothesis or an authorized batch. An
            // explicit target that names both, or names no hypothesis at all, is
            // ambiguous, and a decision attached to the wrong hypothesis is worse
            // than a refused document. An omitted target is left to the capability.
            "rg_verify_submit" => {
                let single = value("hypothesis_id").is_some();
                let batch = value("hypothesis_ids");
                match (single, batch) {
                    (true, Some(_)) => Err(refuse(
                        self.tool,
                        "field `hypothesis_ids` must not be combined with `hypothesis_id`"
                            .to_owned(),
                    )),
                    (_, Some(Document::Array(items))) if items.is_empty() => Err(refuse(
                        self.tool,
                        "field `hypothesis_ids` is empty, so it names no hypothesis".to_owned(),
                    )),
                    _ => Ok(()),
                }
            }
            // FR-24 and S4: only the engine establishes an exact edge, so a document that
            // declares one exact is refused here, before any store is opened, rather than
            // stored as something it is not. The field is named so the mapper can see that the
            // claim itself is what failed, not the edge.
            "rg_map_submit" => {
                if let Some(Document::Array(edges)) = value("edges") {
                    for (index, edge) in edges.iter().enumerate() {
                        let Document::Object(fields) = edge else {
                            continue;
                        };
                        let claimed = fields
                            .iter()
                            .find(|(name, _)| *name == "inferred")
                            .map(|(_, value)| value);
                        if let Some(Document::Bool(false)) = claimed {
                            return Err(refuse(
                                self.tool,
                                format!(
                                    "field `edges[{index}].inferred` claims this edge is exact; \
                                     a submitted edge is inferred, and only the engine \
                                     establishes an exact one"
                                ),
                            ));
                        }
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// The security payload of a finding, from FR-22 and FR-20's sample.
const SECURITY_FIELDS: &[Field] = &[
    required("cwe_ids", Kind::Texts),
    required("reachability", Kind::Choice(REACHABILITY)),
    required("exploitability", Kind::Choice(EXPLOITABILITY)),
    required("blast_radius", Kind::Object(BLAST_RADIUS_FIELDS)),
    required("source_control", Kind::Object(EVIDENCE_FIELDS)),
    required("sink_decision", Kind::Object(EVIDENCE_FIELDS)),
    required("missing_mitigation", Kind::Object(MITIGATION_FIELDS)),
    optional("path_status", Kind::Text),
    required("preconditions", Kind::Texts),
    // FR-22 reserves `unreachable` for a justified negative conclusion within
    // stated scope. This field states that scope and nothing else does: the blast
    // radius states how far an impact reaches, which is a different dimension of
    // the claim, so reading it here would make one dimension of the other.
    optional("reachability_scope", Kind::Text),
];

/// The bounded impact scope a finding carries, from FR-22.
const BLAST_RADIUS_FIELDS: &[Field] = &[
    required("level", Kind::Choice(BLAST_LEVELS)),
    required("scope", Kind::Text),
    // FR-22 asks for the downstream reach and what it crosses; the PRD fixes no
    // field names for them, so they are accepted but not required.
    optional("rationale", Kind::Text),
    optional("downstream_symbols", Kind::Texts),
    optional("boundaries", Kind::Texts),
    optional("assets", Kind::Texts),
];

/// One end of the causal trace: the evidence that establishes it.
const EVIDENCE_FIELDS: &[Field] = &[required("evidence_ids", Kind::Texts)];

/// The absent or ineffective control, from FR-22.
const MITIGATION_FIELDS: &[Field] = &[required("description", Kind::Text)];

/// One proposed finding, field for field with FR-20's sample.
const FINDING_FIELDS: &[Field] = &[
    required("check_id", Kind::Text),
    required("category", Kind::Text),
    required("severity", Kind::Choice(SEVERITIES)),
    required("confidence", Kind::Choice(CONFIDENCES)),
    required("symbol_id", Kind::Text),
    required("path", Kind::Text),
    required("line_start", Kind::LineNumber),
    required("line_end", Kind::LineNumber),
    required("title", Kind::Text),
    required("evidence_ids", Kind::Texts),
    required("causal_explanation", Kind::Text),
    required("suggestion", Kind::Text),
    optional("security", Kind::Object(SECURITY_FIELDS)),
];

/// One check the reviewer judged, from FR-20's sample.
const CHECK_FIELDS: &[Field] = &[
    required("id", Kind::Text),
    required("status", Kind::Choice(CHECK_OUTCOMES)),
    optional("evidence_ids", Kind::Texts),
    optional("reason", Kind::Text),
];

/// One proposed reconciliation operation, from FR-27's operations table.
///
/// A `create` states the finding it proposes with the same fields a finding has
/// elsewhere in this contract (they are repeated here because one object shape
/// cannot be the union of two), plus the deduplication key that names it. Every
/// other operation names its target with `finding` and echoes the `fingerprint`
/// it was shown, so a delayed proposal is recognizable as stale. An `enrich` may
/// also state the `detail`, the affected `symbols` and the `impact` it adds.
/// Which fields an operation must carry is decided by
/// [`ToolContract::validate_rules`], because the requirement depends on the
/// operation named in the same object.
const OPERATION_FIELDS: &[Field] = &[
    required("operation", Kind::Choice(OPERATIONS)),
    optional("finding", Kind::Text),
    optional("fingerprint", Kind::Text),
    optional("evidence_ids", Kind::Texts),
    optional("reason", Kind::Text),
    // FR-27's `enrich` adds detail, affected symbols, scope and impact. They are
    // accepted here for `enrich` alone; the rule below refuses them elsewhere.
    optional("detail", Kind::Text),
    optional("symbols", Kind::Texts),
    optional("impact", Kind::Text),
    optional("deduplication_key", Kind::Text),
    optional("check_id", Kind::Text),
    optional("category", Kind::Text),
    optional("severity", Kind::Choice(SEVERITIES)),
    optional("confidence", Kind::Choice(CONFIDENCES)),
    optional("symbol_id", Kind::Text),
    optional("path", Kind::Text),
    optional("line_start", Kind::LineNumber),
    optional("line_end", Kind::LineNumber),
    optional("title", Kind::Text),
    optional("causal_explanation", Kind::Text),
    optional("suggestion", Kind::Text),
    optional("security", Kind::Object(SECURITY_FIELDS)),
];

/// One review the router selected: lens, check IDs, focus and reason.
const REVIEW_FIELDS: &[Field] = &[
    required("lens", Kind::Lens),
    required("checks", Kind::Texts),
    optional("symbols", Kind::Texts),
    optional("reason", Kind::Text),
];

/// One lens the router set aside, with the justification that records it.
const SKIPPED_FIELDS: &[Field] = &[required("lens", Kind::Lens), required("reason", Kind::Text)];

/// FR-19's empty-plan rule: a plan that selects nothing must say why.
///
/// The contract applies it to a document whose `reviews` array is empty, and the
/// router applies the same rule once a lens entry with no checks has been
/// dropped, so both refusals read the same.
pub const EMPTY_PLAN_REASON: &str =
    "field `reviews` selects no lens, so `skipped` must justify why no lens applies";

/// One observation the router declares, because the engine cannot read it.
///
/// The observation is checked against the catalog's closed set by the router
/// module, which owns those names; the contract settles the shape and that the
/// claim is justified.
const DECLARED_FIELDS: &[Field] = &[
    required("observation", Kind::Text),
    required("reason", Kind::Text),
];

/// FR-19: the router's whole state of evidence, or a justified empty plan.
const START: ToolContract = ToolContract {
    tool: "rg_start",
    fields: &[
        required("candidate_id", Kind::Text),
        required("commit", Kind::Text),
        required("risk", Kind::Choice(RISK_LEVELS)),
        required("reviews", Kind::Objects(REVIEW_FIELDS)),
        optional("skipped", Kind::Objects(SKIPPED_FIELDS)),
        // FR-28: the engine derives what the pinned change shows. What it cannot
        // see, the router declares here instead of the engine guessing.
        optional("declared", Kind::Objects(DECLARED_FIELDS)),
    ],
    // Scheduling is daemon-owned, so the tool answers before any lens runs.
    result: r#"{accepted, job_ids, status: "queued"}"#,
};

/// FR-20: one reviewer's terminal result; proposals are staged, not published.
const SUBMIT: ToolContract = ToolContract {
    tool: "rg_submit",
    fields: &[
        required("verdict", Kind::Choice(VERDICTS)),
        // FR-20: the daemon derives these from the capability and validates any
        // the caller repeats, so they are accepted rather than refused.
        optional("job_id", Kind::Text),
        optional("commit", Kind::Text),
        optional("checks", Kind::Objects(CHECK_FIELDS)),
        optional("findings", Kind::Objects(FINDING_FIELDS)),
        // FR-27 step 3: the reviewer's proposals on existing findings travel in
        // the same submission as its own findings, and are requests, not writes.
        optional("operations", Kind::Objects(OPERATION_FIELDS)),
        optional("limitations", Kind::Texts),
    ],
    result: "acceptance acknowledgement; findings are staged for validation, not published",
};

/// FR-27 step 1: the reviewer's own analysis, recorded before history unlocks.
const ANALYSIS: ToolContract = ToolContract {
    tool: "rg_analysis",
    fields: &[
        required("checks", Kind::Objects(CHECK_FIELDS)),
        optional("findings", Kind::Objects(FINDING_FIELDS)),
    ],
    result: "recorded analysis acknowledgement; related history unlocks only after it is recorded",
};

/// FR-27 step 2: the engine-selected related findings, possibly none.
const RELATED: ToolContract = ToolContract {
    tool: "rg_related",
    fields: &[],
    result: "the findings whose scope intersects this commit, each with the fingerprint an operation echoes; empty when none does",
};

/// FR-23: one verifier decision, single hypothesis or authorized batch.
const VERIFY_SUBMIT: ToolContract = ToolContract {
    tool: "rg_verify_submit",
    fields: &[
        optional("hypothesis_id", Kind::Text),
        optional("hypothesis_ids", Kind::Texts),
        required("decision", Kind::Choice(VERIFICATION_DECISIONS)),
        optional("evidence_ids", Kind::Texts),
        optional("preconditions", Kind::Texts),
        optional("counterevidence", Kind::Texts),
        required("rationale", Kind::Text),
    ],
    result: "durable, idempotent acceptance acknowledgement; the daemon translates the decision",
};

/// One node a mapper proposes: where it is, what it is, and why it is in the map.
const MAP_NODE_FIELDS: &[Field] = &[
    required("key", Kind::Text),
    required("path", Kind::Text),
    required("kind", Kind::Choice(crate::mapper::NODE_KINDS)),
    required("note", Kind::Text),
    optional("name", Kind::Text),
    optional("line", Kind::LineNumber),
    optional("line_end", Kind::LineNumber),
];

/// One edge a mapper proposes.
///
/// `inferred` is accepted so a document that states the truth about its own edge is not refused
/// for saying it; a document that claims the opposite is refused by the rule below, because no
/// submitted edge has an exact form to claim.
const MAP_EDGE_FIELDS: &[Field] = &[
    required("from", Kind::Text),
    required("to", Kind::Text),
    required("kind", Kind::Choice(crate::mapper::EDGE_KINDS)),
    required("confidence", Kind::Choice(crate::mapper::CONFIDENCE)),
    required("basis", Kind::Text),
    optional("inferred", Kind::Bool),
];

/// One check a mapper wants applied to a node it mapped.
const MAP_CHECK_FIELDS: &[Field] = &[
    required("node", Kind::Text),
    required("check", Kind::Text),
    required("reason", Kind::Text),
];

/// One thing the mapper could not establish, which is part of what it reports.
const MAP_GAP_FIELDS: &[Field] = &[
    required("kind", Kind::Choice(crate::mapper::GAP_KINDS)),
    required("note", Kind::Text),
    optional("path", Kind::Text),
    optional("line", Kind::LineNumber),
];

/// The revision a submission is about: the commit and its tree, both stated by the mapper and
/// both checked against the pinned ref by the engine.
const MAP_REF_FIELDS: &[Field] = &[required("commit", Kind::Text), required("tree", Kind::Text)];

/// FR-24: one mapper's proposal about one pinned revision.
///
/// `provenance` admits `mapper` alone: a document cannot ask to be stored as a native fact, and
/// the store's column refuses `native` besides. Confidence is the mapper's own measurement, so
/// it is the declared scale and not the reviewers' `unknown`, which is the absence of a
/// measurement and is reported as a gap instead.
const MAP: ToolContract = ToolContract {
    tool: "rg_map_submit",
    fields: &[
        // The command already knows which tool it reads, and a document naming another one is
        // refused by name rather than silently read as this tool's.
        optional("tool", Kind::Choice(&[crate::mapper::TOOL])),
        required("provenance", Kind::Choice(crate::mapper::PROVENANCE)),
        required("ref", Kind::Object(MAP_REF_FIELDS)),
        required("confidence", Kind::Choice(crate::mapper::CONFIDENCE)),
        required("nodes", Kind::Objects(MAP_NODE_FIELDS)),
        required("edges", Kind::Objects(MAP_EDGE_FIELDS)),
        required("check_candidates", Kind::Objects(MAP_CHECK_FIELDS)),
        required("evidence", Kind::Texts),
        required("gaps", Kind::Objects(MAP_GAP_FIELDS)),
        optional("scope", Kind::Text),
    ],
    result: "acceptance acknowledgement; the engine validates and commits the annotation with `mapper` provenance, and no submitted edge is exact",
};

/// Every contracted worker tool, in the order the PRD states them.
pub const TOOL_CONTRACTS: &[ToolContract] = &[START, SUBMIT, ANALYSIS, RELATED, VERIFY_SUBMIT, MAP];

/// The contract `role` may use for `tool`, refusing an unknown role, a tool the
/// role does not hold and a tool this build does not contract, in that order.
///
/// A caller that must stay inside a role obtains the contract this way and only
/// then reads the document, so a refusal happens before the document's shape is
/// looked at and an unauthorized caller learns nothing about it.
pub fn authorized_contract(role: &str, tool: &str) -> Result<&'static ToolContract, Error> {
    authorize_tool(role, tool)?;
    tool_contract(tool)
}

/// The contract for `tool`, refusing a tool no contract covers.
///
/// This answers from the contract table alone, without authorizing a role: a
/// store that persists a validated payload checks the shape here, and
/// [`authorized_contract`] applies the role table on top of it.
pub fn tool_contract(tool: &str) -> Result<&'static ToolContract, Error> {
    TOOL_CONTRACTS
        .iter()
        .find(|contract| contract.tool == tool)
        .ok_or_else(|| Error::UnknownWorkerTool {
            tool: tool.to_owned(),
            known: TOOL_CONTRACTS
                .iter()
                .map(|contract| contract.tool)
                .collect(),
        })
}

/// The refusal a contract raises, always naming the tool and the detail.
fn refuse(tool: &str, detail: String) -> Error {
    Error::InvalidWorkerDocument {
        tool: tool.to_owned(),
        detail,
    }
}

/// One field path, so a nested refusal names where it happened.
fn child(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}.{name}")
    }
}

/// One array element path, so a nested refusal names where it happened.
fn indexed(path: &str, index: usize) -> String {
    format!("{path}[{index}]")
}

/// Refuse an unknown field first, then a missing required one, then a value
/// that does not match its kind.
fn validate_fields(
    tool: &str,
    path: &str,
    document: &[(&str, Document<'_>)],
    spec: &[Field],
) -> Result<(), Error> {
    for (name, _) in document {
        if !spec.iter().any(|field| field.name == *name) {
            return Err(refuse(
                tool,
                format!("unknown field `{}`", child(path, name)),
            ));
        }
    }
    for field in spec {
        let present = document.iter().any(|(name, _)| *name == field.name);
        if field.required && !present {
            return Err(refuse(
                tool,
                format!("missing required field `{}`", child(path, field.name)),
            ));
        }
    }
    for (name, value) in document {
        let field = spec
            .iter()
            .find(|field| field.name == *name)
            .expect("every document field was checked against the contract");
        validate_value(tool, &child(path, name), field.kind, value)?;
    }
    Ok(())
}

/// Refuse an operation that cannot be applied as it is written.
///
/// The shape check has already accepted the fields and refused any name outside
/// them; this decides which of them each operation must carry. A `create` states
/// the finding it proposes and names no target, and every other operation names
/// its target and echoes the fingerprint it was shown, because an operation that
/// cannot be checked against a specific finding is not a request the daemon can
/// keep.
fn validate_operations(tool: &str, operations: Option<&Document<'_>>) -> Result<(), Error> {
    let Some(Document::Array(items)) = operations else {
        return Ok(());
    };
    for (index, item) in items.iter().enumerate() {
        // An item that is not an object, or carries no operation name, was
        // already refused by the shape check with its own path.
        let Document::Object(fields) = item else {
            continue;
        };
        let Some(Document::Text(operation)) = fields
            .iter()
            .find(|(name, _)| *name == "operation")
            .map(|(_, value)| value)
        else {
            continue;
        };
        let path = indexed("operations", index);
        let present = |name: &str| fields.iter().any(|(field, _)| *field == name);
        // Every evidence id is a citation that reaches the store's Git reads, so
        // its length is bounded here, before any of it can travel as an argument.
        if let Some(Document::Array(evidence)) = fields
            .iter()
            .find(|(name, _)| *name == "evidence_ids")
            .map(|(_, value)| value)
        {
            for (position, entry) in evidence.iter().enumerate() {
                let Document::Text(text) = entry else {
                    continue;
                };
                let field = indexed(&child(&path, "evidence_ids"), position);
                if text.len() > EVIDENCE_ID_LIMIT {
                    return Err(refuse(
                        tool,
                        format!("field `{field}` must be at most {EVIDENCE_ID_LIMIT} bytes"),
                    ));
                }
                // A citation is one line of text: a control character inside it is a
                // second, hidden value (a NUL truncates a C string, a newline splits
                // one), so the shape is refused here rather than stored.
                if text.chars().any(char::is_control) {
                    return Err(refuse(
                        tool,
                        format!("field `{field}` must not contain control characters"),
                    ));
                }
            }
        }
        if *operation == "create" {
            for field in FINDING_FIELDS {
                if field.is_required() && !present(field.name()) {
                    return Err(refuse(
                        tool,
                        format!(
                            "missing required field `{}` for operation `create`",
                            child(&path, field.name())
                        ),
                    ));
                }
            }
            if !present("deduplication_key") {
                return Err(refuse(
                    tool,
                    format!(
                        "missing required field `{}` for operation `create`",
                        child(&path, "deduplication_key")
                    ),
                ));
            }
            for name in ["finding", "fingerprint"] {
                if present(name) {
                    return Err(refuse(
                        tool,
                        format!(
                            "field `{}` is not accepted for operation `create`",
                            child(&path, name)
                        ),
                    ));
                }
            }
            for name in ENRICH_ONLY_FIELDS {
                if present(name) {
                    return Err(refuse(
                        tool,
                        format!(
                            "field `{}` is not accepted for operation `create`",
                            child(&path, name)
                        ),
                    ));
                }
            }
            continue;
        }
        // What `enrich` adds is the enrich operation's alone.
        for name in ENRICH_ONLY_FIELDS {
            if *operation != "enrich" && present(name) {
                return Err(refuse(
                    tool,
                    format!(
                        "field `{}` is not accepted for operation `{operation}`",
                        child(&path, name)
                    ),
                ));
            }
        }
        if *operation == "enrich"
            && let Some(Document::Array(items)) = fields
                .iter()
                .find(|(name, _)| *name == "symbols")
                .map(|(_, value)| value)
        {
            for (position, item) in items.iter().enumerate() {
                if let Document::Text(text) = item
                    && !symbol_scope(text)
                {
                    return Err(refuse(
                        tool,
                        format!(
                            "field `{}` must be a `{{file}}#{{name}}` symbol scope",
                            indexed(&child(&path, "symbols"), position)
                        ),
                    ));
                }
            }
        }
        for name in ["finding", "fingerprint"] {
            if !present(name) {
                return Err(refuse(
                    tool,
                    format!(
                        "missing required field `{}` for operation `{operation}`",
                        child(&path, name)
                    ),
                ));
            }
        }
        for field in FINDING_FIELDS {
            // The evidence is a field of the operation itself, not one it moves
            // into a finding, so it stays accepted here.
            if field.name() != "evidence_ids" && present(field.name()) {
                return Err(refuse(
                    tool,
                    format!(
                        "field `{}` is not accepted for operation `{operation}`",
                        child(&path, field.name())
                    ),
                ));
            }
        }
        if present("deduplication_key") {
            return Err(refuse(
                tool,
                format!(
                    "field `{}` is not accepted for operation `{operation}`",
                    child(&path, "deduplication_key")
                ),
            ));
        }
    }
    unique_targets(tool, items)
}

/// How many bytes one evidence identifier may carry.
///
/// An evidence id is a citation the store checks against Git, and the path form
/// embeds a repository path. Bounding it here keeps a pathological path from ever
/// reaching a command line, and 256 bytes is far more than any real blob path.
const EVIDENCE_ID_LIMIT: usize = 256;

/// The fields only an `enrich` may carry: what it adds beyond evidence.
const ENRICH_ONLY_FIELDS: &[&str] = &["detail", "symbols", "impact"];

/// Whether `text` is a `{file}#{name}` symbol scope with both halves present.
fn symbol_scope(text: &str) -> bool {
    match text.split_once('#') {
        Some((file, name)) => !file.trim().is_empty() && !name.trim().is_empty(),
        None => false,
    }
}

/// Refuse a submission that proposes two operations for one target.
///
/// FR-27 has one operation per finding per submission: two would apply one after
/// the other to state the reviewer never saw, and a second `create` for one
/// deduplication key would propose the same finding twice. The whole submission is
/// refused rather than one of them silently winning.
fn unique_targets(tool: &str, items: &[Document<'_>]) -> Result<(), Error> {
    let mut seen: Vec<(String, usize)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Document::Object(fields) = item else {
            continue;
        };
        let text = |name: &str| match fields
            .iter()
            .find(|(field, _)| *field == name)
            .map(|(_, value)| value)
        {
            Some(Document::Text(text)) => Some(*text),
            _ => None,
        };
        let target = match text("operation") {
            Some("create") => text("deduplication_key").map(|key| format!("create {key}")),
            Some(_) => text("finding").map(|finding| format!("finding {finding}")),
            None => None,
        };
        let Some(target) = target else {
            continue;
        };
        if let Some((_, earlier)) = seen.iter().find(|(candidate, _)| *candidate == target) {
            return Err(refuse(
                tool,
                format!(
                    "operations[{index}] names `{target}`, which operations[{earlier}] already names; one submission proposes at most one operation per finding"
                ),
            ));
        }
        seen.push((target, index));
    }
    Ok(())
}

/// Refuse a security claim FR-22 does not allow, in every finding a document
/// states.
///
/// The shape check has already accepted the fields and refused any name outside
/// them; these are the two statements the security payload cannot make as it is
/// written:
///
/// - `reachability: unreachable` is a justified negative conclusion *within stated
///   scope*, so a claim that states no scope states no conclusion. The scope is
///   `reachability_scope` and not the blast radius' own scope, which is a different
///   dimension of the same claim.
/// - an exploitable claim — a `high` or `critical` severity with an exploitability
///   class that says it can be done — cannot come from a hypothesis whose own
///   reachability says no path reaches it, because FR-22 forbids a rejected or
///   unreachable hypothesis from becoming a published exploitable finding.
///
/// Nothing here relates severity to confidence or to any other dimension: FR-22
/// keeps consequence, support, reachability and exploitability separate, so each is
/// read exactly as the claim stated it and judged on its own.
fn validate_security_claims(
    tool: &str,
    collection: &str,
    findings: Option<&Document<'_>>,
) -> Result<(), Error> {
    let Some(Document::Array(items)) = findings else {
        return Ok(());
    };
    for (index, item) in items.iter().enumerate() {
        // An item that is not an object, or a security value that is not one, was
        // already refused by the shape check with its own path.
        let Document::Object(fields) = item else {
            continue;
        };
        let Some(Document::Object(security)) = document_field(fields, "security") else {
            continue;
        };
        if document_text(security, "reachability") != Some("unreachable") {
            continue;
        }
        let path = indexed(collection, index);
        let security_path = child(&path, "security");
        if document_text(security, "reachability_scope").is_none() {
            return Err(refuse(
                tool,
                format!(
                    "field `{}` is required when `{}` is `unreachable`: FR-22 reserves that value for a justified negative conclusion within stated scope",
                    child(&security_path, "reachability_scope"),
                    child(&security_path, "reachability")
                ),
            ));
        }
        let severity = document_text(fields, "severity").unwrap_or_default();
        let exploitability = document_text(security, "exploitability").unwrap_or_default();
        if EXPLOITABLE_SEVERITIES.contains(&severity)
            && EXPLOITABLE_CLASSES.contains(&exploitability)
        {
            return Err(refuse(
                tool,
                format!(
                    "field `{}` is `{exploitability}` with severity `{severity}`, but FR-22 forbids an exploitable finding from a hypothesis whose reachability is `unreachable`",
                    child(&security_path, "exploitability")
                ),
            ));
        }
    }
    Ok(())
}

/// One field of an object document, when it is present.
fn document_field<'a>(
    fields: &'a [(&'a str, Document<'a>)],
    name: &str,
) -> Option<&'a Document<'a>> {
    fields
        .iter()
        .find(|(field, _)| *field == name)
        .map(|(_, value)| value)
}

/// One string field of an object document, when it is present and a string.
fn document_text<'a>(fields: &'a [(&'a str, Document<'a>)], name: &str) -> Option<&'a str> {
    match document_field(fields, name) {
        Some(Document::Text(value)) => Some(value),
        _ => None,
    }
}

/// Refuse a value whose type or domain the contract does not accept.
fn validate_value(tool: &str, path: &str, kind: Kind, value: &Document<'_>) -> Result<(), Error> {
    match kind {
        Kind::Text => match value {
            Document::Text(text) if !text.trim().is_empty() => Ok(()),
            Document::Text(_) => Err(refuse(tool, format!("field `{path}` is an empty string"))),
            _ => Err(refuse(tool, format!("field `{path}` must be a string"))),
        },
        Kind::Texts => {
            let Document::Array(items) = value else {
                return Err(refuse(
                    tool,
                    format!("field `{path}` must be an array of strings"),
                ));
            };
            for (index, item) in items.iter().enumerate() {
                let item_path = indexed(path, index);
                match item {
                    Document::Text(text) if !text.trim().is_empty() => {}
                    Document::Text(_) => {
                        return Err(refuse(
                            tool,
                            format!("field `{item_path}` is an empty string"),
                        ));
                    }
                    _ => {
                        return Err(refuse(
                            tool,
                            format!("field `{item_path}` must be a string"),
                        ));
                    }
                }
            }
            Ok(())
        }
        Kind::LineNumber => match value {
            Document::Number(number) if number.fract() == 0.0 && *number >= 1.0 => Ok(()),
            Document::Number(_) => Err(refuse(
                tool,
                format!("field `{path}` must be a line number of at least 1"),
            )),
            _ => Err(refuse(
                tool,
                format!("field `{path}` must be a whole number"),
            )),
        },
        Kind::Bool => match value {
            Document::Bool(_) => Ok(()),
            _ => Err(refuse(
                tool,
                format!("field `{path}` must be true or false"),
            )),
        },
        Kind::Lens => match value {
            Document::Text(text) => {
                if lens_name(text).is_some() {
                    Ok(())
                } else {
                    Err(refuse(
                        tool,
                        format!("field `{path}` must be one of: {}", LENSES.join(", ")),
                    ))
                }
            }
            _ => Err(refuse(tool, format!("field `{path}` must be a string"))),
        },
        Kind::Choice(allowed) => match value {
            Document::Text(text) if allowed.contains(text) => Ok(()),
            Document::Text(_) => Err(refuse(
                tool,
                format!("field `{path}` must be one of: {}", allowed.join(", ")),
            )),
            _ => Err(refuse(tool, format!("field `{path}` must be a string"))),
        },
        Kind::Object(inner) => match value {
            Document::Object(fields) => validate_fields(tool, path, fields, inner),
            _ => Err(refuse(tool, format!("field `{path}` must be an object"))),
        },
        Kind::Objects(inner) => {
            let Document::Array(items) = value else {
                return Err(refuse(
                    tool,
                    format!("field `{path}` must be an array of objects"),
                ));
            };
            for (index, item) in items.iter().enumerate() {
                let item_path = indexed(path, index);
                let Document::Object(fields) = item else {
                    return Err(refuse(
                        tool,
                        format!("field `{item_path}` must be an object"),
                    ));
                };
                validate_fields(tool, &item_path, fields, inner)?;
            }
            Ok(())
        }
    }
}
