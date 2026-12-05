//! The engine side of FR-19 and FR-28: what a change makes applicable, and what
//! a submitted `rg_start` plan means as work.
//!
//! [`select`] is the router's half of FR-28: it reads the applicability of every
//! check record and nothing else, so a check is reached by its own criteria and
//! never by its lens, a file kind or a metric. The lens set is then whatever the
//! selected checks belong to, so no lens is mandatory and one with no applicable
//! check is not routed at all.
//!
//! [`plan`] resolves a proposal: it checks the document against the `rg_start`
//! contract **and the role model** — the router is the one role allowed to call
//! that tool — then normalizes every lens to its built-in name and refuses a
//! check the catalog does not define or a lens the plan selects twice.
//! [`plan_for`] holds that plan against what the change made applicable, so a
//! plan cannot assign a reviewer work its own criteria do not reach. The result
//! is a typed plan the store records and the queue enqueues from, so no later
//! reader re-interprets the document.
//!
//! Nothing here opens a store, starts a process or touches a graph revision: a
//! plan either becomes work or is refused.

use std::collections::BTreeSet;

use crate::Error;
use crate::catalog::{self, Observation};
use crate::contract::{self, Document};

/// The role that submits a routing plan.
pub const ROUTER_ROLE: &str = "rg-router";

/// The tool that carries it.
pub const START_TOOL: &str = "rg_start";

/// The job kind of routing work.
pub const ROUTE_KIND: &str = "route";

/// The job kind family of review work.
pub const REVIEW_KIND: &str = "review";

/// One lens the router selected and the work it assigns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewSelection {
    /// The built-in lens name, normalized from either spelling.
    pub lens: String,
    /// The checks of that lens the reviewer must judge.
    pub checks: Vec<String>,
    /// The symbols the review focuses on, when the router named any.
    pub symbols: Vec<String>,
    /// Why this lens applies, when the router said so.
    pub reason: Option<String>,
}

/// One lens the router set aside, with the justification that records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedLens {
    /// The built-in lens name, normalized from either spelling.
    pub lens: String,
    /// Why no review of that lens is scheduled.
    pub reason: String,
}

/// A validated routing plan: the whole decision the engine records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingPlan {
    /// Candidate the plan claims to route.
    pub candidate_id: String,
    /// Commit the plan claims to route.
    pub commit: String,
    /// Risk level the router selected.
    pub risk: String,
    /// One entry per selected lens, in plan order.
    pub reviews: Vec<ReviewSelection>,
    /// One entry per set-aside lens, in plan order.
    pub skipped: Vec<SkippedLens>,
}

/// The job kind of one lens's review work, e.g. `review.security`.
///
/// FR-10 deduplicates work by candidate, generation and lens, and the queue keys
/// one job per kind, so the lens is part of the kind: two lenses at one commit
/// are two jobs, while the same lens at the same generation is one.
pub fn review_kind(lens: &str) -> String {
    format!("{REVIEW_KIND}.{lens}")
}

/// The kind of file a part of a change touched, as the router observes it.
///
/// A file kind is not an applicability criterion of its own: it contributes the
/// observations the catalog names. `Source` contributes none, and that is a real
/// observation — a source change that shows no property forces no check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileKind {
    /// A non-test source file.
    Source,
    /// A test file.
    Test,
    /// A migration.
    Migration,
    /// A persisted format or schema definition.
    Format,
}

impl FileKind {
    /// The observations a change touching this kind of file reports.
    const fn observations(self) -> &'static [Observation] {
        match self {
            FileKind::Source => &[],
            FileKind::Test => &[Observation::TestChange],
            FileKind::Migration => &[Observation::Migration],
            FileKind::Format => &[Observation::FormatChange],
        }
    }
}

/// What a router observed about a change, and all selection reads.
///
/// The observations are the properties FR-28's applicability column names, taken
/// from the changed and impacted symbols, the file kinds and the surrounding
/// evidence: a symbol was added, a test touches the clock, an SLO covers the
/// touched path. Nothing here is a lens, a metric or a verdict, so no amount of
/// evidence selects a check whose record names none of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeEvidence {
    observations: BTreeSet<Observation>,
}

impl ChangeEvidence {
    /// No observation yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The evidence with one observed property added.
    pub fn observing(mut self, observation: Observation) -> Self {
        self.observations.insert(observation);
        self
    }

    /// The evidence with the observations a touched file kind contributes.
    pub fn touching(mut self, kind: FileKind) -> Self {
        self.observations.extend(kind.observations());
        self
    }

    /// Whether the change showed `observation`.
    fn observed(&self, observation: Observation) -> bool {
        self.observations.contains(&observation)
    }
}

/// One lens the change makes applicable, with the checks it assigns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedLens {
    /// The built-in lens name.
    pub lens: &'static str,
    /// The applicable checks of that lens, in catalog order.
    pub checks: Vec<&'static str>,
}

/// The checks an observed change makes applicable, per lens.
///
/// The lens set is derived from the selected checks, so it carries no lens that
/// has no work and no lens the criteria did not reach.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    lenses: Vec<SelectedLens>,
}

impl Selection {
    /// The lenses this selection routes, in catalog order.
    pub fn lenses(&self) -> &[SelectedLens] {
        &self.lenses
    }

    /// Every selected check, in catalog order.
    pub fn checks(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.lenses
            .iter()
            .flat_map(|lens| lens.checks.iter().copied())
    }

    /// Whether `check` is selected.
    pub fn selects(&self, check: &str) -> bool {
        self.checks().any(|selected| selected == check)
    }
}

/// The checks `evidence` makes applicable, per lens, in catalog order.
///
/// `applies_when` is the only input: a check is selected exactly when one of the
/// observations its record names was observed. A lens is routed only because one
/// of its checks applies, so no lens is mandatory and none is inferred.
pub fn select(evidence: &ChangeEvidence) -> Selection {
    let mut lenses: Vec<SelectedLens> = Vec::new();
    for record in catalog::CHECKS {
        if !holds(record, evidence) {
            continue;
        }
        match lenses.iter_mut().find(|lens| lens.lens == record.lens) {
            Some(lens) => lens.checks.push(record.id),
            None => lenses.push(SelectedLens {
                lens: record.lens,
                checks: vec![record.id],
            }),
        }
    }
    Selection { lenses }
}

/// Whether `evidence` satisfies one record's applicability.
fn holds(record: &catalog::CheckRecord, evidence: &ChangeEvidence) -> bool {
    record
        .applies_when
        .observations()
        .iter()
        .any(|observation| evidence.observed(*observation))
}

/// Validate `document` as the router's plan and return it as work.
///
/// The role and the tool are settled first, so a caller without `rg_start` is
/// refused before the document is looked at; the contract then refuses an
/// unknown lens, and this module refuses the rest before anything is written.
pub fn plan(document: &Document<'_>) -> Result<RoutingPlan, Error> {
    let contract = contract::authorized_contract(ROUTER_ROLE, START_TOOL)?;
    contract.validate(document)?;

    let candidate_id = text(document, "candidate_id", "candidate_id")?.to_owned();
    let commit = text(document, "commit", "commit")?.to_owned();
    let risk = text(document, "risk", "risk")?.to_owned();

    let mut reviews: Vec<ReviewSelection> = Vec::new();
    for (index, entry) in items(document, "reviews", "reviews")?.iter().enumerate() {
        let path = format!("reviews[{index}]");
        let lens = lens(entry, "lens", &format!("{path}.lens"))?;
        if reviews.iter().any(|review| review.lens == lens) {
            return Err(refuse(format!(
                "field `{path}.lens` selects `{lens}` again; one review job exists per lens"
            )));
        }
        let checks = texts(entry, "checks", &format!("{path}.checks"))?;
        for (position, check) in checks.iter().enumerate() {
            if !catalog::known(check) {
                return Err(refuse(format!(
                    "field `{path}.checks[{position}]` names `{check}`, which is not a built-in check"
                )));
            }
            // Check identifiers are namespaced by the lens that owns them, so a
            // check assigned to the wrong lens would be judged by a reviewer
            // that has no rubric for it.
            let owner = check.split('/').next().unwrap_or_default();
            if owner != lens {
                return Err(refuse(format!(
                    "field `{path}.checks[{position}]` names `{check}`, which belongs to `{owner}`, not to `{lens}`"
                )));
            }
        }
        let symbols = match field(entry, "symbols") {
            Some(_) => texts(entry, "symbols", &format!("{path}.symbols"))?,
            None => Vec::new(),
        };
        let reason = optional_text(entry, "reason", &format!("{path}.reason"))?;
        reviews.push(ReviewSelection {
            lens: lens.to_owned(),
            checks,
            symbols,
            reason,
        });
    }

    let mut skipped = Vec::new();
    for (index, entry) in items(document, "skipped", "skipped")?.iter().enumerate() {
        let path = format!("skipped[{index}]");
        skipped.push(SkippedLens {
            lens: lens(entry, "lens", &format!("{path}.lens"))?.to_owned(),
            reason: text(entry, "reason", &format!("{path}.reason"))?.to_owned(),
        });
    }

    Ok(RoutingPlan {
        candidate_id,
        commit,
        risk,
        reviews,
        skipped,
    })
}

/// Validate `document` as the router's plan and hold it to what the change made
/// applicable.
///
/// The plan is resolved first, so its own contract and ownership rules answer
/// exactly as they do on their own; a check the evidence does not select is then
/// refused with the applicability its record states, and nothing is written for
/// it. A plan that selects no lens needs only its justification, which [`plan`]
/// already requires.
pub fn plan_for(document: &Document<'_>, evidence: &ChangeEvidence) -> Result<RoutingPlan, Error> {
    let plan = plan(document)?;
    let selection = select(evidence);
    for (index, review) in plan.reviews.iter().enumerate() {
        for (position, check) in review.checks.iter().enumerate() {
            // `plan` refused an identifier the catalog does not define, so the
            // record exists here.
            let Some(record) = catalog::get(check) else {
                continue;
            };
            if selection.selects(check) {
                continue;
            }
            return Err(refuse(format!(
                "field `reviews[{index}].checks[{position}]` names `{check}`, which the change does not make applicable: {}",
                record.applies_when.text()
            )));
        }
    }
    Ok(plan)
}

/// The value of one field of an object document.
fn field<'a, 'd>(document: &'d Document<'a>, name: &str) -> Option<&'d Document<'a>> {
    match document {
        Document::Object(fields) => fields
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, value)| value),
        _ => None,
    }
}

/// A required string field, refused by the path the document wrote it at.
fn text<'a>(document: &Document<'a>, name: &str, path: &str) -> Result<&'a str, Error> {
    match field(document, name) {
        Some(Document::Text(value)) => Ok(value),
        _ => Err(refuse(format!("field `{path}` must be a string"))),
    }
}

/// An optional string field, absent when the document omits it.
fn optional_text(document: &Document<'_>, name: &str, path: &str) -> Result<Option<String>, Error> {
    match field(document, name) {
        None => Ok(None),
        Some(Document::Text(value)) => Ok(Some((*value).to_owned())),
        Some(_) => Err(refuse(format!("field `{path}` must be a string"))),
    }
}

/// A required field holding an array of strings, in document order.
fn texts(document: &Document<'_>, name: &str, path: &str) -> Result<Vec<String>, Error> {
    let Some(Document::Array(items)) = field(document, name) else {
        return Err(refuse(format!(
            "field `{path}` must be an array of strings"
        )));
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| match item {
            Document::Text(value) => Ok((*value).to_owned()),
            _ => Err(refuse(format!("field `{path}[{index}]` must be a string"))),
        })
        .collect()
}

/// A required field holding an array of objects.
fn items<'a, 'd>(
    document: &'d Document<'a>,
    name: &str,
    path: &str,
) -> Result<&'d [Document<'a>], Error> {
    match field(document, name) {
        Some(Document::Array(items)) => Ok(items),
        _ => Err(refuse(format!(
            "field `{path}` must be an array of objects"
        ))),
    }
}

/// A lens field, resolved to the built-in name it selects under either spelling.
fn lens<'a>(document: &Document<'a>, name: &str, path: &str) -> Result<&'static str, Error> {
    let Some(Document::Text(value)) = field(document, name) else {
        return Err(refuse(format!("field `{path}` must be a string")));
    };
    contract::lens_name(value).ok_or_else(|| {
        refuse(format!(
            "field `{path}` must be one of: {}",
            contract::LENSES.join(", ")
        ))
    })
}

/// The refusal a plan raises, naming the tool exactly as the contract does.
fn refuse(detail: String) -> Error {
    Error::InvalidWorkerDocument {
        tool: START_TOOL.to_owned(),
        detail,
    }
}
