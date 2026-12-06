//! Engine side of FR-23's independent challenge: the one document a verifier
//! submits and the decision it carries.
//!
//! The contract in [`crate::contract`] decides the shape: which fields exist,
//! what types they have, that a decision names one hypothesis or a batch and
//! that a batch is not empty. This module reads a document the contract already
//! accepted into the typed [`Submission`] the store judges against a claimed
//! `verify` job. It deliberately does not decide whether the decision holds:
//! whether a citation exists at the judged commit, whether the hypothesis is a
//! target of this job and whether the decision is stale are the store's gates,
//! because they need the rows and the pinned tree.
//!
//! Named limits recorded here rather than changed:
//!
//! - A document may name one hypothesis (`hypothesis_id`) or a batch
//!   (`hypothesis_ids`), never both. The contract refuses both and an empty
//!   batch; this module refuses a document that names neither, because an
//!   omitted target would leave the store to guess what the decision is about.
//! - A batch naming the same hypothesis twice is refused here as
//!   `duplicate_hypothesis`. One decision applied to one finding twice would make
//!   a single call mean two things, and the store acknowledges a target once.
//! - The batch limit is the store's configured target (FR-23 S7), not a shape
//!   the contract can know, so it is enforced where the hand-over rows are.
//! - A `runtime_confirmed` or `runtime_refuted` value is refused here, before
//!   the contract's choice, so the refusal can name D6: W7 has no executor with
//!   a tested isolation backend, and writing either state from a model's claim
//!   would be the exit-code-only success AC-29 forbids.
//! - Nothing here reads a repository, opens a store or judges the code a
//!   citation names: presence and contact are the store's read, and sufficiency
//!   is the verifier's judgement (D1).
//! - A runtime verification request is not a decision document and executes
//!   nothing: [`runtime_submission`] turns it into the one answer this build can
//!   honestly give, [`RUNTIME_UNSUPPORTED_REASON`].

use crate::Error;
use crate::catalog;
use crate::contract::{self, Document};

/// The tool an independent verifier submits its decision with.
pub const SUBMIT_TOOL: &str = "rg_verify_submit";

/// The job kind family a verifier works: `verify`, `verify:2` and later batches
/// all resolve to the verifier role through the part before the first colon.
pub const JOB_KIND: &str = "verify";

/// The decisions FR-23 allows a static verifier to reach.
///
/// A runtime outcome is deliberately absent: [`contract::VERIFICATION_DECISIONS`]
/// names only these three, which is what makes `runtime_confirmed` and
/// `runtime_refuted` unreachable from a submitted document until D6 is lifted.
pub const DECISIONS: &[&str] = contract::VERIFICATION_DECISIONS;

/// What one verifier concluded about a hypothesis or a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The evidence supports the hypothesis.
    Confirmed,
    /// The hypothesis is wrong, and the counterevidence is decisive.
    Rejected,
    /// The evidence the verifier was given does not decide the hypothesis.
    Inconclusive,
}

impl Decision {
    /// The stable name the document and the run row spell this decision with.
    pub fn name(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Rejected => "rejected",
            Self::Inconclusive => "inconclusive",
        }
    }

    /// The decision `name` spells, or `None` when it spells none of the three.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "confirmed" => Some(Self::Confirmed),
            "rejected" => Some(Self::Rejected),
            "inconclusive" => Some(Self::Inconclusive),
            _ => None,
        }
    }

    /// What this decision says about the hypothesis, in the prompt's own words.
    ///
    /// The prompt renders one line per decision from this value, so what a verifier
    /// reads and what the store then records are the same three decisions: a
    /// fourth meaning stated in prose alone would be a second source of truth.
    pub fn meaning(self) -> &'static str {
        match self {
            Self::Confirmed => {
                "the evidence you were given supports the hypothesis as it is stated"
            }
            Self::Rejected => {
                "the hypothesis is wrong and your counterevidence is decisive; at least one counterevidence citation must name code at the judged commit, and a rejection passes no check"
            }
            Self::Inconclusive => {
                "the evidence you were given does not decide the hypothesis, so your rationale states what is missing"
            }
        }
    }
}

/// The prompt one independent verifier works from, derived and versioned with the
/// check catalog.
///
/// The catalog records checks, one lens's rubric each, and it has no record type
/// that could own a verifier's prompt: a verifier challenges a hypothesis from any
/// lens, and what it is told is FR-23's challenge protocol rather than one check's
/// rubric. The prompt is therefore derived from this module's contract the way the
/// lens prompts are derived from the catalog — the decision set and the fields of
/// the document a verifier submits are read, never restated — and it carries the
/// catalog version, so a stored prompt names the catalog it was rendered under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifierPrompt {
    /// The worker role the prompt is for, read from the job-kind table.
    pub role: &'static str,
    /// The tool the verifier answers with.
    pub tool: &'static str,
    /// The catalog version this prompt belongs to.
    pub catalog_version: u32,
    /// The rendered prompt.
    pub text: String,
}

/// Render the independent verifier's prompt.
///
/// Every rule below is FR-23's or FR-22's statement of the verifier's job. What it
/// decides with and what it may not touch are read from the contract and the role
/// table, so a decision added to the contract appears here without a second edit.
pub fn verifier_prompt() -> Result<VerifierPrompt, Error> {
    let role = crate::worker::job_role(JOB_KIND)?.name();
    let mut text = format!(
        "Verifier prompt for role {role} (catalog version {}).\n\n",
        catalog::version()
    );
    text.push_str(RECEIVES_RULE);
    text.push_str("\n\n");
    text.push_str(&format!(
        "The decision document is `{SUBMIT_TOOL}`; its contract fields:\n"
    ));
    for field in contract::tool_contract(SUBMIT_TOOL)?.fields() {
        let presence = if field.is_required() {
            "required"
        } else {
            "optional"
        };
        text.push_str(&format!("- {} ({presence})\n", field.name()));
    }
    text.push('\n');
    text.push_str(LOOK_FOR_RULE);
    text.push('\n');
    text.push_str("\nWhat each decision means:\n");
    for name in DECISIONS {
        let decision = Decision::from_name(name)
            .ok_or_else(|| refuse(format!("decision `{name}` is not one of the three")))?;
        text.push_str(&format!("- {}: {}.\n", decision.name(), decision.meaning()));
    }
    text.push('\n');
    text.push_str(MISSING_EVIDENCE_RULE);
    text.push_str("\n\n");
    text.push_str(MAY_NOT_RULE);
    Ok(VerifierPrompt {
        role,
        tool: SUBMIT_TOOL,
        catalog_version: catalog::version(),
        text,
    })
}

/// FR-23 S13: the hypothesis and its evidence, never the reviewer's own work.
const RECEIVES_RULE: &str = "You are an independent verifier: a fresh session that did not produce the hypothesis you judge. You receive the hypothesis and the evidence it cites, and nothing else: never the reviewer's reasoning, notes or conversation, and never a summary of them. Judge only what the evidence you were given supports.";

/// FR-23: what the challenge is for, in the order the PRD states it.
const LOOK_FOR_RULE: &str = "What you must look for before you decide:\n- guards: an authorization check, filter, middleware, policy or scoped query that already stops the claimed path\n- alternate paths: another route or caller that makes the claim wrong, or worse than it was stated\n- unrealistic preconditions: a precondition that cannot hold in a real deployment\n- test-only or unreachable code: code no production entry point reaches\n- documented behavior: a stated contract that makes the observed behavior expected";

/// FR-23 S6: absence of evidence is not a decision about the claim.
const MISSING_EVIDENCE_RULE: &str = "If evidence is missing, return inconclusive: never confirm or reject a hypothesis on evidence you could not read.";

/// FR-23 S4: the three things a verifier cannot do.
const MAY_NOT_RULE: &str = "What you may not do:\n- You may not declare unrelated coverage passed: only the hypothesis you were handed is yours to decide, and no decision changes a check's outcome.\n- You may not overwrite newer evidence: a decision against a hypothesis whose revision or fingerprint has moved is kept as history and not applied.\n- You may not mutate a hypothesis this job did not hand you.";

/// One contract-validated `rg_verify_submit` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    /// The hypothesis or batch the decision is about, as finding identifiers.
    pub hypotheses: Vec<String>,
    /// What the verifier concluded about every named hypothesis.
    pub decision: Decision,
    /// The evidence the decision rests on, as citation identifiers.
    pub evidence_ids: Vec<String>,
    /// The conditions the verifier assumed, recorded but never judged by the engine.
    pub preconditions: Vec<String>,
    /// The counterevidence a rejection cites.
    pub counterevidence: Vec<String>,
    /// The verifier's statement of why the decision holds or what is missing.
    pub rationale: String,
}

/// The reason a runtime verification request is recorded and answered with while
/// this build has no tested isolation backend.
///
/// FR-23 makes runtime verification optional and states what its absence must
/// report: an environment that cannot be safely provisioned yields
/// unsupported/inconclusive, never a fallback to the live system. When an executor
/// with a tested isolation backend exists its artifacts must be redacted as well,
/// because a runtime transcript carries the environment it ran in. Until then this
/// text is the whole answer, and AC-29 is why it is not derived from anything the
/// requester claims: a successful verification is never inferred from an exit code,
/// a log line or a rationale. Nothing on this path executes a command, spawns a
/// process, copies a file or provisions an environment.
pub const RUNTIME_UNSUPPORTED_REASON: &str = "runtime_requested: no tested isolation backend is configured, so runtime verification is unsupported and answered inconclusive; nothing was executed and no result is inferred";

/// The [`Submission`] a runtime verification request is recorded as.
///
/// A request asks the engine to run something; this build cannot, so the request
/// takes the same shape as any other submission and answers
/// [`Decision::Inconclusive`] with [`RUNTIME_UNSUPPORTED_REASON`] as its statement
/// of what is missing. It cites no evidence, because nothing was run to produce
/// any, and it assumes no preconditions. What D6 forbids is unaffected: this
/// function cannot reach `runtime_confirmed` or `runtime_refuted`, so a request
/// never becomes the outcome it asked for.
pub fn runtime_submission(hypotheses: Vec<String>) -> Submission {
    Submission {
        hypotheses,
        decision: Decision::Inconclusive,
        evidence_ids: Vec::new(),
        preconditions: Vec::new(),
        counterevidence: Vec::new(),
        rationale: RUNTIME_UNSUPPORTED_REASON.to_owned(),
    }
}

/// Read one `rg_verify_submit` document the contract has not yet checked.
///
/// The runtime refusal comes first so a document carrying `runtime_confirmed` is
/// answered with D6's reason instead of the contract's generic "not one of"
/// message. The contract then checks the fields, both-or-neither target rule and
/// the empty batch; this function adds the "neither" case the contract leaves to
/// the capability, refuses a batch that names one hypothesis twice, and turns the
/// accepted document into the store's own type.
pub fn verification_payload(document: &Document<'_>) -> Result<Submission, Error> {
    refuse_runtime_decision(document)?;
    contract::tool_contract(SUBMIT_TOOL)?.validate(document)?;
    let Document::Object(fields) = document else {
        // The contract refuses a document that is not an object.
        unreachable!("the `{SUBMIT_TOOL}` contract accepts only an object document")
    };
    let hypotheses = match (
        text(fields, "hypothesis_id"),
        field(fields, "hypothesis_ids").is_some(),
    ) {
        // The contract refuses two targets for one decision. Keeping the branch
        // here means a caller that bypasses the contract still cannot make the
        // store guess which one the decision is about.
        (Some(_), true) => {
            return Err(refuse(
                "`hypothesis_id` and `hypothesis_ids` name two targets; a decision names one hypothesis or a batch, never both",
            ));
        }
        (Some(single), false) => vec![single],
        (None, true) => texts(fields, "hypothesis_ids"),
        (None, false) => {
            return Err(refuse(
                "the document names no hypothesis: `hypothesis_id` or `hypothesis_ids` is required",
            ));
        }
    };
    if hypotheses.is_empty() {
        return Err(refuse(
            "`hypothesis_ids` is empty, so the batch names no hypothesis",
        ));
    }
    if let Some(duplicate) = first_repeated(&hypotheses) {
        return Err(refuse(format!(
            "duplicate_hypothesis: `{duplicate}` is named more than once; a batch names each hypothesis once"
        )));
    }
    let name = text(fields, "decision").unwrap_or_default();
    let decision = Decision::from_name(&name).ok_or_else(|| {
        refuse(format!(
            "decision `{name}` is not one of: {}",
            DECISIONS.join(", ")
        ))
    })?;
    Ok(Submission {
        hypotheses,
        decision,
        evidence_ids: texts(fields, "evidence_ids"),
        preconditions: texts(fields, "preconditions"),
        counterevidence: texts(fields, "counterevidence"),
        rationale: text(fields, "rationale").unwrap_or_default(),
    })
}

/// The first hypothesis a batch names more than once, in document order.
fn first_repeated(hypotheses: &[String]) -> Option<&str> {
    let mut seen = std::collections::BTreeSet::new();
    hypotheses
        .iter()
        .find(|hypothesis| !seen.insert(hypothesis.as_str()))
        .map(String::as_str)
}

/// Refuse a document that names a runtime outcome, naming D6.
fn refuse_runtime_decision(document: &Document<'_>) -> Result<(), Error> {
    let Document::Object(fields) = document else {
        return Ok(());
    };
    let Some(Document::Text(decision)) = field(fields, "decision") else {
        return Ok(());
    };
    if decision.starts_with("runtime_") {
        return Err(refuse(format!(
            "decision `{decision}` is a runtime outcome; D6 refuses it: nothing in W7 sets `runtime_confirmed` or `runtime_refuted` until an executor with a tested isolation backend exists"
        )));
    }
    Ok(())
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

/// Refuse a document with `detail` under this tool's name.
fn refuse(detail: impl Into<String>) -> Error {
    Error::InvalidWorkerDocument {
        tool: SUBMIT_TOOL.to_owned(),
        detail: detail.into(),
    }
}
