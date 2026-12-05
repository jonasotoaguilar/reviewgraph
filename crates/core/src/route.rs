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
//! [`find_unapplicable`] holds that plan against what the change made applicable,
//! so a plan cannot assign a reviewer work its own criteria do not reach. It
//! never adds a check the router omitted: filling the plan is the router's job,
//! and the engine only refuses what does not apply. The result is a typed plan
//! the store records and the queue enqueues from, so no later reader
//! re-interprets the document.
//!
//! Evidence comes from two places and nowhere else. [`derive`] reads the pinned
//! base and head commits — the changed files, their kinds and the symbol-diff —
//! for the observations structure can answer; a plan declares the rest in
//! [`DeclaredObservation`], and a declaration of something [`derive`] could have
//! read is ignored rather than believed. Nothing here opens a store or starts a
//! process, and nothing reads the worktree: a plan either becomes work or is
//! refused.

use std::collections::BTreeSet;

use crate::catalog::{self, Observation};
use crate::contract::{self, Document};
use crate::{ChangeImpact, CommitDelta, CommittedSources, Error, SymbolChange};

/// The role that submits a routing plan.
pub const ROUTER_ROLE: &str = "rg-router";

/// The tool that carries it.
pub const START_TOOL: &str = "rg_start";

/// The job kind of routing work.
pub const ROUTE_KIND: &str = "route";

/// The job kind family of review work.
pub const REVIEW_KIND: &str = "review";

/// The reach depth the engine's own evidence reads.
///
/// A direct caller is enough to know that a change reached a caller, which is
/// all this evidence claims; deeper reach is a reviewer's expansion of the
/// change, not a routing fact.
pub const EVIDENCE_DEPTH: u32 = 1;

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
    /// The observations the router declared, in plan order.
    ///
    /// These are the properties of the change the engine cannot read by itself.
    /// Selection ignores any that it could have derived, and the store keeps
    /// them beside what it derived so a later reader sees both claims.
    pub declared: Vec<DeclaredObservation>,
}

/// One observation a router declared, and why it says the change shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredObservation {
    /// The declared observation.
    pub observation: Observation,
    /// The router's justification, as it wrote it.
    pub reason: String,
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

    /// The evidence with what the router declared, minus what the change itself
    /// reads.
    ///
    /// A declaration of an always-read observation is ignored: the engine read the
    /// pinned change, so a plan cannot claim a test change that did not happen. A
    /// declaration of a parsed one is taken, because the engine only parses some
    /// languages and the change may show nothing; when the engine also read it, the
    /// fact is already here and the claim changes nothing.
    pub fn declaring(mut self, declared: &[DeclaredObservation]) -> Self {
        for entry in declared {
            if entry.observation.always_read() {
                continue;
            }
            self.observations.insert(entry.observation);
        }
        self
    }

    /// Every observation the evidence holds, in declaration order.
    pub fn observations(&self) -> impl Iterator<Item = Observation> + '_ {
        self.observations.iter().copied()
    }

    /// Whether the change showed `observation`.
    pub fn observed(&self, observation: Observation) -> bool {
        self.observations.contains(&observation)
    }
}

/// The evidence selection reads for one plan: what the engine derived, plus
/// what the plan declared and the engine could not read.
pub fn evidence_for(plan: &RoutingPlan, derived: &ChangeEvidence) -> ChangeEvidence {
    derived.clone().declaring(&plan.declared)
}

/// The declarations that decide anything for this change.
///
/// A declaration of an always-read observation is dropped, and so is one the engine
/// already read for this change: the first would let a plan claim a fact the change
/// contradicts, the second is redundant. What is left is what the store records as
/// the router's claim and what a replay compares against it.
pub fn effective_declarations<'a>(
    plan: &'a RoutingPlan,
    derived: &'a ChangeEvidence,
) -> impl Iterator<Item = &'a DeclaredObservation> {
    plan.declared.iter().filter(move |entry| {
        !entry.observation.always_read() && !derived.observed(entry.observation)
    })
}

/// What the engine can observe about one committed change.
///
/// The facts are the committed diff and nothing else: the changed files and their
/// kinds, and the symbol-granular diff between the pinned base and head. No
/// reviewer input reaches this.
///
/// What the engine reads splits in two, and the reason is that parsing is
/// language-bound while reading file kinds and symbol sets is not.
///
/// **Always read, never declarable**: `test_change`, `migration`,
/// `format_change`, `symbol_added`, `symbol_changed`, `sole_caller_removed` and
/// `structure_change`. The change contradicts a plan that claims one of these it
/// did not show.
///
/// **Read from the definitions the extractor parses, so still declarable**:
/// `symbol_renamed` (a definition moved to another path with its name intact; a move
/// that also changed the text leaves the addition beside it, since a move and an
/// addition answer different questions) and `signature_changed` (on such a move). A
/// rename across names is never inferred from the text, and neither is a rename in a
/// language this build does not parse: what the engine cannot prove, the router must
/// declare. The reviewer prompt already carries the evidence rules for judging such a
/// claim; one the engine also read is redundant and changes nothing.
///
/// **Declared-only**, because no committed text answers it: `identity_boundary`,
/// `untrusted_input_path`, `dangerous_sink`, `sensitive_asset`,
/// `behavior_change`, `failure_path`, `workload_sensitive`,
/// `internal_shape_coupling`, `uncontrolled_test_input`, `e2e_test`,
/// `destructive_write`, `deploy_order_sensitive`, `slo_defined`, `hot_path`,
/// `cache_added`, `batching`, `algorithm_change` and `benchmark_present`.
pub fn derive(
    delta: &CommitDelta,
    base: &CommittedSources,
    head: &CommittedSources,
    depth: u32,
) -> Result<ChangeEvidence, Error> {
    let mut evidence = ChangeEvidence::new();
    for file in delta.files() {
        evidence = evidence.touching(file_kind(file.path()));
        // A rename is read as the deletion plus the addition it is: the path the
        // file came from counts too, so moving a test out of `tests/` is still a
        // test change.
        if let Some(previous) = file.previous_path() {
            evidence = evidence.touching(file_kind(previous));
        }
    }
    let impact = ChangeImpact::between(base, head, depth)?;
    // A move is reported as the pairing, not as the raw rows, and it suppresses the
    // addition only when the two definition texts are byte-identical: a same-name
    // definition that arrived with different code is a move and an addition at once,
    // because the two observations answer different questions.
    let moved_to: BTreeSet<(&str, &str)> = impact
        .moved
        .iter()
        .filter(|moved| moved.identical)
        .map(|moved| (moved.to_file.as_str(), moved.to_name.as_str()))
        .collect();
    for moved in &impact.moved {
        evidence = evidence.observing(Observation::SymbolRenamed);
        if moved.signature_changed {
            evidence = evidence.observing(Observation::SignatureChanged);
        }
    }
    for changed in &impact.changed {
        match changed.change {
            SymbolChange::Added
                if moved_to.contains(&(changed.file.as_str(), changed.name.as_str())) => {}
            SymbolChange::Added => {
                evidence = evidence.observing(Observation::SymbolAdded);
            }
            SymbolChange::Modified => {
                evidence = evidence.observing(Observation::SymbolChanged);
            }
            // A removal is a change no v2 criterion names by itself: the symbols
            // its callers reached are what the next observations cover.
            SymbolChange::Removed => {}
        }
        if !changed.lost_callers.is_empty() {
            // A caller that stopped calling is a caller set the change altered.
            evidence = evidence.observing(Observation::StructureChange);
        }
    }
    // A definition that still exists and lost its only caller is read from the
    // edges, so an untouched target is seen too.
    if !impact.orphaned.is_empty() {
        evidence = evidence.observing(Observation::SoleCallerRemoved);
    }
    Ok(evidence)
}

/// The directories whose files are tests.
const TEST_DIRECTORIES: &[&str] = &["test", "tests", "__tests__", "spec", "specs"];

/// The file-name shapes that make a file a test.
const TEST_NAMES: &[&str] = &[".test.", ".spec.", "_test.", "_spec."];

/// The words a migration path is named with, case-insensitively.
const MIGRATION_WORDS: &[&str] = &["migration", "migrate"];

/// The words a persisted format or schema path is named with.
const FORMAT_WORDS: &[&str] = &["schema", "ddl"];

/// The kind of file `path` names, by the conventions this build recognizes.
///
/// The exact list, all case-insensitive on the path:
///
/// - **test**: under a `test`, `tests`, `__tests__`, `spec` or `specs` directory,
///   or named `*.test.*`, `*.spec.*`, `*_test.*` or `*_spec.*`.
/// - **migration**: naming `migration` or `migrate` as a word, so
///   `db/migrations/001_add.sql` and `migrate/thing.ts` are migrations.
/// - **format**: a `.sql` file, a name with `schema` or `ddl` as a word, so
///   `db/schema.sql`, `schema/v2.ddl` and `db/002_add.sql` are format changes.
/// - **source**: everything else, which contributes no observation by itself.
///
/// A word starts and ends at a non-alphanumeric character, and a plural or a
/// continuation suffix ends it too: `migrations` names `migration`, while
/// `middle` does not name `ddl`.
fn file_kind(path: &str) -> FileKind {
    let lower = path.to_ascii_lowercase();
    let mut parts: Vec<&str> = lower.split('/').collect();
    let name = parts.pop().unwrap_or_default();
    let under = |directories: &[&str]| parts.iter().any(|part| directories.contains(part));
    if under(TEST_DIRECTORIES) || TEST_NAMES.iter().any(|shape| name.contains(shape)) {
        return FileKind::Test;
    }
    if MIGRATION_WORDS.iter().any(|word| mentions(&lower, word)) {
        return FileKind::Migration;
    }
    if name.ends_with(".sql") || FORMAT_WORDS.iter().any(|word| mentions(&lower, word)) {
        return FileKind::Format;
    }
    FileKind::Source
}

/// Whether `path` names `word` as a whole word, the path already lowercased.
fn mentions(path: &str, word: &str) -> bool {
    let mut from = 0;
    while let Some(index) = path[from..].find(word) {
        let start = from + index;
        let end = start + word.len();
        let starts_a_word = !path[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        let rest = &path[end..];
        let ends_a_word = match rest.chars().next() {
            None => true,
            Some(character) if !character.is_alphanumeric() => true,
            // A plural or continuation suffix closes the word too.
            Some('s') => !rest[1..].chars().next().is_some_and(char::is_alphanumeric),
            Some(_) => false,
        };
        if starts_a_word && ends_a_word {
            return true;
        }
        from = end;
    }
    false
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
        if checks.is_empty() {
            // A lens with nothing to judge is not a lens: an empty check list can
            // never select one, so it contributes no review and no job.
            continue;
        }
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

    // A plan that selects nothing needs its justification, whether it wrote an
    // empty `reviews` array or only entries without checks.
    if reviews.is_empty() && skipped.is_empty() {
        return Err(refuse(contract::EMPTY_PLAN_REASON.to_owned()));
    }

    let declared = match field(document, "declared") {
        Some(_) => declared_observations(document)?,
        None => Vec::new(),
    };

    Ok(RoutingPlan {
        candidate_id,
        commit,
        risk,
        reviews,
        skipped,
        declared,
    })
}

/// One check a plan names that the change does not make applicable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unapplicable {
    /// The field the plan named the check at, e.g. `reviews[0].checks[1]`.
    pub field: String,
    /// The check identifier.
    pub check: &'static str,
    /// The applicability the check's record states.
    pub applies_when: &'static str,
}

impl Unapplicable {
    /// The refusal text: what the plan named, and why it does not apply.
    pub fn message(&self) -> String {
        format!(
            "field `{}` names `{}`, which the change does not make applicable: {}",
            self.field, self.check, self.applies_when
        )
    }
}

/// The first check `plan` names that `evidence` does not make applicable.
///
/// The answer carries the field the plan wrote the check at, the check itself and
/// the applicability its record states, so a refusal can say what the change did
/// not reach. `evidence` is what selection reads, which is [`evidence_for`] once
/// the plan's declarations are merged.
pub fn find_unapplicable(plan: &RoutingPlan, evidence: &ChangeEvidence) -> Option<Unapplicable> {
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
            return Some(Unapplicable {
                field: format!("reviews[{index}].checks[{position}]"),
                check: record.id,
                applies_when: record.applies_when.text(),
            });
        }
    }
    None
}

/// The observations a plan declared, refused by name when one is not in the
/// catalog's closed set.
fn declared_observations(document: &Document<'_>) -> Result<Vec<DeclaredObservation>, Error> {
    let mut declared = Vec::new();
    for (index, entry) in items(document, "declared", "declared")?.iter().enumerate() {
        let path = format!("declared[{index}]");
        let name = text(entry, "observation", &format!("{path}.observation"))?;
        let observation = Observation::from_name(name).ok_or_else(|| {
            refuse(format!(
                "field `{path}.observation` names `{name}`, which is not an observation the catalog defines: {}",
                Observation::names().collect::<Vec<_>>().join(", ")
            ))
        })?;
        declared.push(DeclaredObservation {
            observation,
            reason: text(entry, "reason", &format!("{path}.reason"))?.to_owned(),
        });
    }
    Ok(declared)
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
