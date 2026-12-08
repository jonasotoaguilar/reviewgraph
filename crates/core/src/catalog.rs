//! The built-in review check catalog of FR-05 and FR-28.
//!
//! Every check has one stable namespaced identifier, `<lens>/<check>`, and one
//! versioned record: identity and lens, purpose, applicability, required
//! evidence, the conditions under which a finding may be emitted, the rules for
//! each outcome, and the evidence dependencies invalidation reads. The router
//! selects checks from this catalog and nothing else: a reviewer cannot be
//! asked to judge a rubric the engine has no definition for, so an unknown
//! identifier is refused before any job is enqueued.
//!
//! The record makes two rules structural rather than conventional. A check
//! names the evidence it must hold, and every finding condition names evidence
//! the record declares. And the outcomes are an explicit set: only `passed` is
//! a pass, so `not_applicable` and `inconclusive` cannot be read as one.
//!
//! One prompt belongs to no lens: the independent verifier of FR-23 challenges a
//! hypothesis from any lens, so no check record could own its instructions. It is
//! derived from the verification contract in [`crate::verify::verifier_prompt`]
//! and carries [`version`], the same label the lens manifests and prompts carry, so
//! a stored verifier prompt names the catalog beside it.

use crate::contract::LENSES;
use crate::paths::PathKind;

/// The catalog's own label, reported by the lens manifests and prompts.
///
/// This is not a check's version. A check is versioned by the digest of its own
/// definition ([`CheckRecord::version`]), so editing one check moves only that
/// check's version, and a real catalog-wide upgrade is simply every digest moving.
pub const CATALOG_VERSION: u32 = 2;

/// The catalog's label, as the manifests report it.
pub fn version() -> u32 {
    CATALOG_VERSION
}

/// One outcome a check can record, from FR-05 and FR-28.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The check's property holds on the required evidence.
    Passed,
    /// The required evidence satisfies the finding condition.
    Failed,
    /// The check's applicability criteria do not hold.
    NotApplicable,
    /// The required evidence is missing or ambiguous.
    Inconclusive,
}

impl Outcome {
    /// Every outcome, in the order FR-05 states them.
    pub const ALL: [Outcome; 4] = [
        Outcome::Passed,
        Outcome::Failed,
        Outcome::NotApplicable,
        Outcome::Inconclusive,
    ];

    /// The outcome's contract spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::NotApplicable => "not_applicable",
            Outcome::Inconclusive => "inconclusive",
        }
    }

    /// The outcome `name` spells, or `None` when it names none.
    ///
    /// The spellings are exact, so `PASSED`, `pass` and `not-applicable` name no
    /// outcome: a submission is read as the contract spells it or refused.
    pub fn from_name(name: &str) -> Option<Outcome> {
        Outcome::ALL
            .iter()
            .copied()
            .find(|outcome| outcome.as_str() == name)
    }

    /// Whether the outcome is a pass. Nothing except `passed` is.
    pub const fn is_pass(self) -> bool {
        matches!(self, Outcome::Passed)
    }

    /// Every outcome's contract spelling, in declaration order.
    pub fn names() -> impl Iterator<Item = &'static str> {
        Outcome::ALL.iter().map(|outcome| outcome.as_str())
    }
}

/// Whether a set of outcomes records a pass. Only an explicit `passed` is one.
pub fn is_pass(outcomes: &[Outcome]) -> bool {
    outcomes.iter().any(|outcome| outcome.is_pass())
}

/// The rule each outcome follows for one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutcomeRules {
    /// What makes the check pass.
    pub passed: &'static str,
    /// What makes the check fail.
    pub failed: &'static str,
    /// Why the check does not apply, and that this is not a pass.
    pub not_applicable: &'static str,
    /// Why no outcome is claimed, and that this is not a pass.
    pub inconclusive: &'static str,
}

/// The rule for `passed`.
const PASSED_RULE: &str = "the required evidence shows the checked property holds";

/// The rule for `failed`.
const FAILED_RULE: &str = "the finding condition is satisfied by the named evidence";

/// The rule for `not_applicable`.
const NOT_APPLICABLE_RULE: &str =
    "no applicability criterion holds, so the check is not judged; this is not a pass";

/// The rule for `inconclusive`.
const INCONCLUSIVE_RULE: &str =
    "the required evidence is missing or ambiguous, so no outcome is claimed; this is not a pass";

impl OutcomeRules {
    /// The rules every check starts from.
    pub const fn standard() -> Self {
        OutcomeRules {
            passed: PASSED_RULE,
            failed: FAILED_RULE,
            not_applicable: NOT_APPLICABLE_RULE,
            inconclusive: INCONCLUSIVE_RULE,
        }
    }

    /// The rule for one outcome.
    pub const fn rule(self, outcome: Outcome) -> &'static str {
        match outcome {
            Outcome::Passed => self.passed,
            Outcome::Failed => self.failed,
            Outcome::NotApplicable => self.not_applicable,
            Outcome::Inconclusive => self.inconclusive,
        }
    }
}

/// One item of evidence a check must hold before it may be judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evidence {
    /// Stable name a finding condition can require.
    pub id: &'static str,
    /// What the evidence is, as the check row states it.
    pub description: &'static str,
}

impl Evidence {
    /// One named evidence item.
    pub const fn new(id: &'static str, description: &'static str) -> Self {
        Evidence { id, description }
    }
}

/// The condition under which a finding may be emitted, and the evidence it
/// must rest on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindingCondition {
    /// What the evidence must show before a finding is allowed.
    pub condition: &'static str,
    /// Evidence names from the check's `evidence_required` that must be held.
    pub requires: &'static [&'static str],
}

/// One property of a change, as a router observes it.
///
/// Applicability is a disjunction over these observations, stated once per
/// check as [`AppliesWhen`]: the FR-05 wording a reader sees and the
/// observations a router reports travel in one value, so the criteria cannot
/// say one thing and be evaluated as another. An observation is a property of
/// the change, never a lens: a check is selected when its own observations
/// hold, and nothing is selected because a lens, a file kind or a metric is
/// present.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Observation {
    /// Changed code or contracts reach an identity, session, authorization or
    /// tenant boundary.
    IdentityBoundary,
    /// Changed code handles untrusted input or transforms data.
    UntrustedInputPath,
    /// Changed code reaches a sink.
    DangerousSink,
    /// Changed code or configuration touches secrets, sensitive data, versions,
    /// quotas or a tool/agent boundary.
    SensitiveAsset,
    /// Changed code or contracts alter behavior, inputs, caller contracts, state
    /// or assertions.
    BehaviorChange,
    /// Changed code or contracts affect dependency failures, fault paths,
    /// cancellation or recovery.
    FailurePath,
    /// Changed code alters module boundaries, callers, conventions or
    /// maintenance consequences.
    StructureChange,
    /// Changed code or contracts reach workload-sensitive loops, queries,
    /// allocation, caches, contention or call frequency.
    WorkloadSensitive,
    /// Tests were added or changed.
    TestChange,
    /// Changed code has tests bound to its internal shape.
    InternalShapeCoupling,
    /// Tests touch time, randomness, network, filesystem, concurrency, ordering
    /// or shared state.
    UncontrolledTestInput,
    /// An E2E test was added or changed, or an E2E suite is reached by the
    /// change.
    E2eTest,
    /// A symbol definition exists only at the candidate head.
    SymbolAdded,
    /// A symbol definition exists in both commits with different definition
    /// text.
    SymbolChanged,
    /// A symbol exists at the candidate head under a name, a path, or both, that
    /// it did not have at the base.
    SymbolRenamed,
    /// A symbol's signature changed.
    SignatureChanged,
    /// A symbol's only caller was removed.
    SoleCallerRemoved,
    /// A migration is part of the change.
    Migration,
    /// A persisted format or schema version changed.
    FormatChange,
    /// The change adds or alters a destructive write.
    DestructiveWrite,
    /// The change is sensitive to the order its parts deploy in.
    DeployOrderSensitive,
    /// An SLO is defined for a path the change touches.
    SloDefined,
    /// The change reaches a hot path.
    HotPath,
    /// The change adds or alters a cache.
    CacheAdded,
    /// The change adds or alters batching.
    Batching,
    /// The change replaces or alters an algorithm.
    AlgorithmChange,
    /// A benchmark artifact is present.
    ///
    /// Presence and absence are both observations a reviewer needs, and neither
    /// makes a check applicable: `performance/unmeasured_optimization` reads it
    /// as evidence, not as its applicability.
    BenchmarkPresent,
}

impl Observation {
    /// Every observation, in declaration order.
    pub const ALL: &'static [Observation] = &[
        Observation::IdentityBoundary,
        Observation::UntrustedInputPath,
        Observation::DangerousSink,
        Observation::SensitiveAsset,
        Observation::BehaviorChange,
        Observation::FailurePath,
        Observation::StructureChange,
        Observation::WorkloadSensitive,
        Observation::TestChange,
        Observation::InternalShapeCoupling,
        Observation::UncontrolledTestInput,
        Observation::E2eTest,
        Observation::SymbolAdded,
        Observation::SymbolChanged,
        Observation::SymbolRenamed,
        Observation::SignatureChanged,
        Observation::SoleCallerRemoved,
        Observation::Migration,
        Observation::FormatChange,
        Observation::DestructiveWrite,
        Observation::DeployOrderSensitive,
        Observation::SloDefined,
        Observation::HotPath,
        Observation::CacheAdded,
        Observation::Batching,
        Observation::AlgorithmChange,
        Observation::BenchmarkPresent,
    ];

    /// The observation's stable contract spelling, used in a router's plan.
    pub const fn name(self) -> &'static str {
        match self {
            Observation::IdentityBoundary => "identity_boundary",
            Observation::UntrustedInputPath => "untrusted_input_path",
            Observation::DangerousSink => "dangerous_sink",
            Observation::SensitiveAsset => "sensitive_asset",
            Observation::BehaviorChange => "behavior_change",
            Observation::FailurePath => "failure_path",
            Observation::StructureChange => "structure_change",
            Observation::WorkloadSensitive => "workload_sensitive",
            Observation::TestChange => "test_change",
            Observation::InternalShapeCoupling => "internal_shape_coupling",
            Observation::UncontrolledTestInput => "uncontrolled_test_input",
            Observation::E2eTest => "e2e_test",
            Observation::SymbolAdded => "symbol_added",
            Observation::SymbolChanged => "symbol_changed",
            Observation::SymbolRenamed => "symbol_renamed",
            Observation::SignatureChanged => "signature_changed",
            Observation::SoleCallerRemoved => "sole_caller_removed",
            Observation::Migration => "migration",
            Observation::FormatChange => "format_change",
            Observation::DestructiveWrite => "destructive_write",
            Observation::DeployOrderSensitive => "deploy_order_sensitive",
            Observation::SloDefined => "slo_defined",
            Observation::HotPath => "hot_path",
            Observation::CacheAdded => "cache_added",
            Observation::Batching => "batching",
            Observation::AlgorithmChange => "algorithm_change",
            Observation::BenchmarkPresent => "benchmark_present",
        }
    }

    /// The observation `name` spells, or `None` when it names none.
    pub fn from_name(name: &str) -> Option<Observation> {
        Observation::ALL
            .iter()
            .copied()
            .find(|observation| observation.name() == name)
    }

    /// Every observation's stable spelling, in declaration order.
    pub fn names() -> impl Iterator<Item = &'static str> {
        Observation::ALL
            .iter()
            .map(|observation| observation.name())
    }

    /// Whether the engine always reads this observation from the change itself, so
    /// a router's declaration of it is ignored.
    ///
    /// Reading file kinds and symbol sets is not language-bound: a commit either
    /// touches a test, a migration or a format, or it does not, and a symbol set
    /// either gained, changed or lost a definition. A declaration of these is a
    /// claim the change contradicts, so selection never believes it.
    pub const fn always_read(self) -> bool {
        matches!(
            self,
            Observation::TestChange
                | Observation::Migration
                | Observation::FormatChange
                | Observation::SymbolAdded
                | Observation::SymbolChanged
                | Observation::SoleCallerRemoved
                | Observation::StructureChange
        )
    }

    /// Whether the engine derives this observation only from the definitions it
    /// parses, so a declaration still stands when the engine derived nothing.
    ///
    /// Parsing is language-bound: the symbol diff covers the languages the
    /// extractor reads, and a rename or a signature change in any other language
    /// leaves no trace. A declaration of these is therefore accepted, and one the
    /// engine also read changes nothing because selection reads the fact once.
    pub const fn parsed(self) -> bool {
        matches!(
            self,
            Observation::SymbolRenamed | Observation::SignatureChanged
        )
    }
}

/// A check's applicability: the criteria the router evaluates.
///
/// The text is FR-05's applicability column verbatim, so a reader of the
/// manifest and the router read the same statement; the observations are the
/// same criteria as the router evaluates them, and a check applies when the
/// change showed any one of them. Selection reads this value and nothing else,
/// so a check cannot be reached by its lens, by a metric or by a pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliesWhen {
    text: &'static str,
    observations: &'static [Observation],
}

impl AppliesWhen {
    /// The criteria stated in FR-05's wording, with the observations that
    /// satisfy them.
    pub const fn new(text: &'static str, observations: &'static [Observation]) -> Self {
        AppliesWhen { text, observations }
    }

    /// The criteria as FR-05 and FR-28 state them.
    pub const fn text(&self) -> &'static str {
        self.text
    }

    /// The observations any one of which makes the check apply.
    pub const fn observations(&self) -> &'static [Observation] {
        self.observations
    }
}

/// What part of the reviewed change one declared invalidation dependency reads.
///
/// The prose of [`CheckRecord::invalidation`] is FR-05's wording for a reader;
/// invalidation needs the read. [`dependency_kinds`] states it once per declared
/// dependency, and [`CheckRecord::validate`] refuses a record whose entry states
/// none, so editing a dependency's prose cannot silently lose the read.
///
/// A symbol kind selects definition identities from the reviewed change — the
/// symbols the change showed between the candidate's base and the commit the
/// judgement was made at. A file kind names a [`PathKind`], and it is kind-wide: any
/// file of that kind that changes between the judged commit and the pinned head
/// invalidates the judgement, whether or not it was part of the reviewed change and
/// whether or not any code reads it. What a program reads cannot be known without
/// program analysis, so a scanner kept missing `join`, aliases, templates and helpers
/// and left stale verdicts current; a kind-wide dependency only costs a re-review,
/// and the reported reason names the kind and the files that moved it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DependencyKind {
    /// Any changed definition identity, `{file}#{name}`.
    Symbols,
    /// A changed definition in a test file.
    TestSymbols,
    /// A changed definition outside tests, migrations and format definitions.
    SourceSymbols,
    /// A changed definition in a migration or format definition.
    FormatSymbols,
    /// Any changed test file.
    TestFiles,
    /// Any changed migration or format definition.
    FormatFiles,
    /// Any changed data path: fixtures, generated tables, exports.
    DataFiles,
    /// Any changed runtime environment file, `.env` and its variants.
    EnvironmentFiles,
    /// Any changed configuration, deployment or dependency path.
    ConfigurationFiles,
    /// Any changed documentation path.
    DocumentationFiles,
    /// Any changed fixture path.
    FixtureFiles,
    /// Any changed benchmark path.
    BenchmarkFiles,
    /// Any changed service-level objective definition or its instrumentation.
    SloFiles,
}

impl DependencyKind {
    /// The stable name this kind hashes and stores under.
    ///
    /// The name is part of a check's version: changing which dependency kind a
    /// declaration maps to changes the version, so a row judged under the earlier
    /// mapping is stale even though the declaration text is unchanged.
    pub const fn name(self) -> &'static str {
        match self {
            DependencyKind::Symbols => "symbols",
            DependencyKind::TestSymbols => "test_symbols",
            DependencyKind::SourceSymbols => "source_symbols",
            DependencyKind::FormatSymbols => "format_symbols",
            DependencyKind::TestFiles => "test_files",
            DependencyKind::FormatFiles => "format_files",
            DependencyKind::DataFiles => "data_files",
            DependencyKind::ConfigurationFiles => "configuration_files",
            DependencyKind::EnvironmentFiles => "environment_files",
            DependencyKind::DocumentationFiles => "documentation_files",
            DependencyKind::FixtureFiles => "fixture_files",
            DependencyKind::BenchmarkFiles => "benchmark_files",
            DependencyKind::SloFiles => "slo_files",
        }
    }

    /// The path kinds this file dependency covers, empty for a symbol dependency.
    ///
    /// The mapping is the whole vocabulary: a unit that declares a file kind
    /// depends on every file of these kinds, so a changed file of one kind
    /// invalidates the unit without anyone having to know what reads it.
    pub const fn path_kinds(self) -> &'static [PathKind] {
        match self {
            DependencyKind::TestFiles => &[PathKind::Test],
            DependencyKind::FormatFiles => &[PathKind::Migration, PathKind::Format],
            DependencyKind::DataFiles => &[PathKind::Data],
            DependencyKind::EnvironmentFiles => &[PathKind::Environment],
            DependencyKind::ConfigurationFiles => &[PathKind::Configuration],
            DependencyKind::DocumentationFiles => &[PathKind::Documentation],
            DependencyKind::FixtureFiles => &[PathKind::Fixture],
            DependencyKind::BenchmarkFiles => &[PathKind::Benchmark],
            DependencyKind::SloFiles => &[PathKind::Slo],
            DependencyKind::Symbols
            | DependencyKind::TestSymbols
            | DependencyKind::SourceSymbols
            | DependencyKind::FormatSymbols => &[],
        }
    }
}

/// The kinds one declared invalidation dependency reads, or `None` when no record
/// declares it.
///
/// The table below is the whole vocabulary: a record's dependency is one of its
/// entries, and a coverage judgement records the concrete symbols and files of the
/// reviewed change at the scope the entry states.
pub fn dependency_kinds(dependency: &str) -> Option<&'static [DependencyKind]> {
    DEPENDENCY_KINDS
        .iter()
        .find(|(name, _)| *name == dependency)
        .map(|(_, kinds)| *kinds)
}

const SYMBOLS: &[DependencyKind] = &[DependencyKind::Symbols];
const TEST_FILES: &[DependencyKind] = &[DependencyKind::TestFiles];
const TEST_SYMBOLS_AND_FILES: &[DependencyKind] =
    &[DependencyKind::TestSymbols, DependencyKind::TestFiles];

/// A test's external inputs are its own files, the data files it feeds on, the runtime
/// environment it reads and every configuration path, so a changed fixture, data,
/// environment or configuration file invalidates a determinism judgement.
///
/// Configuration is declared deliberately even though most tests never read it: a test
/// may read any configuration file, and the engine cannot know which without the
/// program analysis this design deleted. A test whose behaviour depends on
/// `config/runtime.json` passing while that file changed is exactly the stale verdict
/// this model exists to prevent. The over-selection is the one the rest of the design
/// already accepts, on a file class that changes far less often than data, and it costs
/// a re-review rather than hiding a changed input.
const TEST_INPUTS: &[DependencyKind] = &[
    DependencyKind::TestFiles,
    DependencyKind::DataFiles,
    DependencyKind::EnvironmentFiles,
    DependencyKind::ConfigurationFiles,
];
const SOURCE_SYMBOLS: &[DependencyKind] = &[DependencyKind::SourceSymbols];
const FORMAT_FILES: &[DependencyKind] = &[DependencyKind::FormatFiles];
const FORMAT_SYMBOLS: &[DependencyKind] = &[DependencyKind::FormatSymbols];
const CONFIGURATION_FILES: &[DependencyKind] = &[DependencyKind::ConfigurationFiles];
const DOCUMENTATION_FILES: &[DependencyKind] = &[DependencyKind::DocumentationFiles];
const FIXTURE_FILES: &[DependencyKind] = &[DependencyKind::FixtureFiles];
const BENCHMARK_FILES: &[DependencyKind] = &[DependencyKind::BenchmarkFiles];
/// An SLO judgement rests on the SLO definition and on the deployment and
/// instrumentation configuration that carries it, so both scopes select.
const SLO_SCOPE: &[DependencyKind] =
    &[DependencyKind::SloFiles, DependencyKind::ConfigurationFiles];

/// Every declared invalidation dependency and what it reads.
///
/// A symbol dependency reads the reviewed change only, so `identity symbols` means
/// the changed definitions a reader would judge under that check, not every
/// definition in the repository. A file dependency names a path kind and is
/// kind-wide, so a test check depends on every test, fixture, data, environment and
/// configuration path that changes, a rollback check on every migration, format and
/// configuration path, an SLO check on every SLO and instrumentation path, and a note
/// is none of them.
///
/// Data and configuration are separate kinds because they move for different reasons:
/// a fixture regenerated on every build is data, so it stales the judgement that read
/// it and leaves a security judgement that declares configuration current. A
/// determinism judgement declares configuration too, because a test may read any
/// configuration file and the engine cannot know which; that over-selection is
/// measured in the catalog tests.
const DEPENDENCY_KINDS: &[(&str, &[DependencyKind])] = &[
    // security identity
    ("identity symbols", SYMBOLS),
    ("entrypoints", SYMBOLS),
    ("policy and guard definitions", SYMBOLS),
    // security injection
    ("source and sink symbols", SYMBOLS),
    ("data transformations", SYMBOLS),
    ("sanitization and guard definitions", SYMBOLS),
    // security data
    ("sensitive assets", CONFIGURATION_FILES),
    ("configuration and dependency versions", CONFIGURATION_FILES),
    ("tool and agent boundaries", CONFIGURATION_FILES),
    // correctness
    ("behavior symbols and contracts", SYMBOLS),
    ("state transitions", SYMBOLS),
    ("callers and assertions", SYMBOLS),
    // resilience
    ("failure-path symbols", SYMBOLS),
    ("cleanup and cancellation paths", SYMBOLS),
    ("recovery and observability definitions", SYMBOLS),
    // maintainability
    ("module graph", SYMBOLS),
    ("affected callers", SYMBOLS),
    ("conventions and documentation", DOCUMENTATION_FILES),
    // performance
    ("hot path symbols", SYMBOLS),
    ("workload assumptions", SYMBOLS),
    ("benchmark artifacts", BENCHMARK_FILES),
    // correctness/test_implementation_coupling
    ("test file symbols", TEST_SYMBOLS_AND_FILES),
    ("the production symbols asserted on", SOURCE_SYMBOLS),
    ("their signatures", SOURCE_SYMBOLS),
    // correctness/test_determinism
    ("the external inputs they touch", TEST_INPUTS),
    ("fixtures and setup", FIXTURE_FILES),
    // maintainability/test_scope_cost
    ("test symbols", TEST_SYMBOLS_AND_FILES),
    ("the flows the E2E exercises", SOURCE_SYMBOLS),
    ("the narrower suites present", TEST_FILES),
    // maintainability/dead_code
    ("symbol reachability", SYMBOLS),
    ("callers", SYMBOLS),
    ("exports", SYMBOLS),
    ("configuration references", CONFIGURATION_FILES),
    // maintainability/naming_contract
    ("symbol signature", SYMBOLS),
    ("its callers", SYMBOLS),
    ("the module's existing conventions", DOCUMENTATION_FILES),
    // resilience/rollback_reversibility
    ("migration symbols", FORMAT_SYMBOLS),
    ("schema and format versions", FORMAT_FILES),
    ("deployment configuration", CONFIGURATION_FILES),
    // resilience/slo_compliance
    ("SLO definitions", SLO_SCOPE),
    ("the measured path", SOURCE_SYMBOLS),
    ("its instrumentation", SLO_SCOPE),
    // performance/unmeasured_optimization
    ("the hot path", SYMBOLS),
];

/// The versioned record every check in both catalogs shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckRecord {
    /// The stable namespaced identifier, `<lens>/<check>`.
    pub id: &'static str,
    /// The lens that owns the check.
    pub lens: &'static str,
    /// The property the check evaluates, in one sentence.
    pub purpose: &'static str,
    /// Applicability criteria the router evaluates.
    pub applies_when: AppliesWhen,
    /// Evidence a reviewer must hold before judging.
    pub evidence_required: &'static [Evidence],
    /// Conditions under which a finding may be emitted.
    pub finding_requires: &'static [FindingCondition],
    /// Rules for `passed`, `failed`, `not_applicable` and `inconclusive`.
    pub outcomes: OutcomeRules,
    /// Evidence dependencies used for incremental invalidation.
    pub invalidation: &'static [&'static str],
}

/// Why a record or catalog is not a usable definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogError {
    /// A required text field, or a required list of them, is empty.
    EmptyField {
        /// The check being validated.
        check: &'static str,
        /// The empty field.
        field: &'static str,
    },
    /// A required list item is empty.
    EmptyItem {
        /// The check being validated.
        check: &'static str,
        /// The field holding the list.
        field: &'static str,
        /// The item's position.
        index: usize,
    },
    /// The identifier names a lens other than the record's own.
    LensMismatch {
        /// The record identifier.
        check: &'static str,
        /// The lens the record claims.
        lens: &'static str,
    },
    /// The record claims a lens the catalog does not register.
    UnregisteredLens {
        /// The check being validated.
        check: &'static str,
        /// The lens the record claims.
        lens: &'static str,
    },
    /// An outcome rule's prose names another outcome, so it contradicts itself.
    ContradictoryOutcome {
        /// The check being validated.
        check: &'static str,
        /// The outcome whose rule was read.
        outcome: &'static str,
        /// The other outcome its prose names.
        names: &'static str,
    },
    /// A finding condition requires evidence the record does not declare.
    UnnamedEvidence {
        /// The check being validated.
        check: &'static str,
        /// The finding condition's position.
        condition: usize,
        /// The evidence name that is not declared.
        evidence: &'static str,
    },
    /// The catalog defines one identifier twice.
    DuplicateId {
        /// The duplicated identifier.
        check: &'static str,
    },
    /// A declared invalidation dependency states no part of a change it reads.
    UnclassifiedDependency {
        /// The check being validated.
        check: &'static str,
        /// The dependency no record declares.
        dependency: &'static str,
    },
}

/// The 64-bit FNV-1a offset basis the check version digest starts from.
const DIGEST_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// The 64-bit FNV-1a prime.
const DIGEST_PRIME: u64 = 0x0000_0100_0000_01b3;

/// One 64-bit FNV-1a digest step over `bytes`.
///
/// FNV-1a is used because it is defined by its arithmetic alone: the version is a
/// function of the definition's text, not of a hasher's seeding or of the build.
fn fnv1a(state: u64, bytes: &[u8]) -> u64 {
    let mut hash = state;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(DIGEST_PRIME);
    }
    hash
}

/// The 64-bit FNV-1a digest of `parts`, as hex text, each part separated.
///
/// A separator keeps `ab` + `c` from hashing like `a` + `bc`, so two different
/// lists of fields never share a digest by concatenation. The surface inventory's
/// evidence fingerprint is this digest over the committed facts a unit rests on; it
/// is deliberately not a cryptographic digest, because the value only has to say
/// whether two identifications describe the same evidence.
pub(crate) fn digest(parts: &[&str]) -> String {
    let mut hash = DIGEST_OFFSET;
    for part in parts {
        hash = fnv1a(hash, part.as_bytes());
        hash = fnv1a(hash, &[0xff]);
    }
    format!("{hash:016x}")
}

impl CheckRecord {
    /// This check's version: the digest of the definition that decides its behaviour.
    ///
    /// The fields are the ones FR-28 says a check is defined by and that decide what
    /// it asks and when it can be judged: purpose, applicability, required evidence,
    /// finding conditions, outcome rules and invalidation dependencies. The
    /// identifier and the lens are identity, not behaviour, so renaming or moving a
    /// check does not move its version.
    ///
    /// The digest is the version, so there is no catalog-wide constant to bump: edit
    /// one check and only its units become stale, and a real catalog-wide upgrade is
    /// every digest changing at once. Two records with identical definitions share a
    /// version, which is correct — they ask the same question.
    /// The digest covers the declaration and its resolved dependencies.
    ///
    /// Every declaration is hashed together with the [`DependencyKind`]s and
    /// [`PathKind`]s it resolves to, so changing a mapping — `configuration` to
    /// `data`, say — bumps every check that declares it. A stored row from the earlier
    /// mapping is then stale by version instead of keeping a verdict that the mapping
    /// no longer supports; hashing only the prose left exactly that hole.
    pub fn digest(&self) -> u64 {
        let mut hash = DIGEST_OFFSET;
        let field = |hash: &mut u64, bytes: &[u8]| {
            *hash = fnv1a(*hash, bytes);
            // A separator keeps `ab` + `c` from hashing like `a` + `bc`.
            *hash = fnv1a(*hash, &[0xff]);
        };
        field(&mut hash, self.purpose.as_bytes());
        field(&mut hash, self.applies_when.text().as_bytes());
        for observation in self.applies_when.observations() {
            field(&mut hash, observation.name().as_bytes());
        }
        for evidence in self.evidence_required {
            field(&mut hash, evidence.id.as_bytes());
            field(&mut hash, evidence.description.as_bytes());
        }
        for condition in self.finding_requires {
            field(&mut hash, condition.condition.as_bytes());
            for required in condition.requires {
                field(&mut hash, required.as_bytes());
            }
        }
        for outcome in Outcome::ALL {
            field(&mut hash, self.outcomes.rule(outcome).as_bytes());
        }
        for dependency in self.invalidation {
            field(&mut hash, dependency.as_bytes());
            // The version covers the resolved mapping, not only the declaration text:
            // a declaration whose kinds or path kinds change is a different check, so
            // a row judged under the earlier mapping is stale by version.
            match dependency_kinds(dependency) {
                Some(kinds) => {
                    for kind in kinds {
                        field(&mut hash, kind.name().as_bytes());
                        for path in kind.path_kinds() {
                            field(&mut hash, path.name().as_bytes());
                        }
                    }
                }
                None => field(&mut hash, b"<unmapped>"),
            }
        }
        hash
    }

    /// The version a coverage unit stores and compares: the digest as hex text.
    ///
    /// Text keeps a leading zero of the digest visible, so two versions are never
    /// equal by accident of formatting.
    /// The lens this check belongs to, from FR-05's table.
    pub fn lens(&self) -> &'static str {
        self.lens
    }

    pub fn version(&self) -> String {
        format!("{:016x}", self.digest())
    }

    /// Validate one record, including that every finding rests on evidence the
    /// record names and that no field a reader depends on is empty.
    pub fn validate(&self) -> Result<(), CatalogError> {
        if self.id.trim().is_empty() {
            return Err(CatalogError::EmptyField {
                check: self.id,
                field: "id",
            });
        }
        if self.lens.trim().is_empty() {
            return Err(CatalogError::EmptyField {
                check: self.id,
                field: "lens",
            });
        }
        let prefix = format!("{}/", self.lens);
        if !LENSES.contains(&self.lens) {
            return Err(CatalogError::UnregisteredLens {
                check: self.id,
                lens: self.lens,
            });
        }
        if !self.id.starts_with(&prefix) {
            return Err(CatalogError::LensMismatch {
                check: self.id,
                lens: self.lens,
            });
        }
        for (field, value) in [
            ("purpose", self.purpose),
            ("applies_when", self.applies_when.text()),
            ("outcomes.passed", self.outcomes.passed),
            ("outcomes.failed", self.outcomes.failed),
            ("outcomes.not_applicable", self.outcomes.not_applicable),
            ("outcomes.inconclusive", self.outcomes.inconclusive),
        ] {
            if value.trim().is_empty() {
                return Err(CatalogError::EmptyField {
                    check: self.id,
                    field,
                });
            }
        }
        // A check with no observable criterion could never be selected, so it
        // would silently never be judged; the record refuses to be that shape.
        if self.applies_when.observations().is_empty() {
            return Err(CatalogError::EmptyField {
                check: self.id,
                field: "applies_when.observations",
            });
        }
        // An outcome's rule is prose, but it may not say another outcome holds.
        for outcome in Outcome::ALL {
            let rule = self.outcomes.rule(outcome);
            for other in Outcome::ALL {
                if other != outcome && names_outcome(rule, other.as_str()) {
                    return Err(CatalogError::ContradictoryOutcome {
                        check: self.id,
                        outcome: outcome.as_str(),
                        names: other.as_str(),
                    });
                }
            }
        }
        if self.evidence_required.is_empty() {
            return Err(CatalogError::EmptyField {
                check: self.id,
                field: "evidence_required",
            });
        }
        for (index, evidence) in self.evidence_required.iter().enumerate() {
            if evidence.id.trim().is_empty() {
                return Err(CatalogError::EmptyItem {
                    check: self.id,
                    field: "evidence_required.id",
                    index,
                });
            }
            if evidence.description.trim().is_empty() {
                return Err(CatalogError::EmptyItem {
                    check: self.id,
                    field: "evidence_required.description",
                    index,
                });
            }
        }
        if self.finding_requires.is_empty() {
            return Err(CatalogError::EmptyField {
                check: self.id,
                field: "finding_requires",
            });
        }
        for (index, condition) in self.finding_requires.iter().enumerate() {
            if condition.condition.trim().is_empty() {
                return Err(CatalogError::EmptyItem {
                    check: self.id,
                    field: "finding_requires.condition",
                    index,
                });
            }
            if condition.requires.is_empty() {
                return Err(CatalogError::EmptyItem {
                    check: self.id,
                    field: "finding_requires.requires",
                    index,
                });
            }
            for named in condition.requires {
                if !self
                    .evidence_required
                    .iter()
                    .any(|evidence| evidence.id == *named)
                {
                    return Err(CatalogError::UnnamedEvidence {
                        check: self.id,
                        condition: index,
                        evidence: named,
                    });
                }
            }
        }
        if self.invalidation.is_empty() {
            return Err(CatalogError::EmptyField {
                check: self.id,
                field: "invalidation",
            });
        }
        for (index, dependency) in self.invalidation.iter().enumerate() {
            if dependency.trim().is_empty() {
                return Err(CatalogError::EmptyItem {
                    check: self.id,
                    field: "invalidation",
                    index,
                });
            }
            if dependency_kinds(dependency).is_none() {
                return Err(CatalogError::UnclassifiedDependency {
                    check: self.id,
                    dependency,
                });
            }
        }
        Ok(())
    }
}

/// Whether `text` names `outcome` as a standalone word, ignoring case.
///
/// A word boundary is any character that is not alphanumeric and not `_`.
/// Therefore `PASSED`, `(passed),` and `not_applicable.` name an outcome, while
/// `unsurpassed`, `inconclusively` and `not_applicable_extra` do not.
fn names_outcome(text: &str, outcome: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.match_indices(outcome).any(|(index, matched)| {
        let before = lower[..index].chars().next_back();
        let after = lower[index + matched.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

/// Whether `character` is part of a word for outcome-name matching.
fn is_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Validate a catalog: every record must be usable and every identifier unique.
pub fn validate(checks: &[CheckRecord]) -> Result<(), CatalogError> {
    for (index, check) in checks.iter().enumerate() {
        check.validate()?;
        if checks[..index].iter().any(|earlier| earlier.id == check.id) {
            return Err(CatalogError::DuplicateId { check: check.id });
        }
    }
    Ok(())
}

/// The record the catalog defines for `check`.
pub fn get(check: &str) -> Option<&'static CheckRecord> {
    CHECKS.iter().find(|record| record.id == check)
}

/// Whether `check` is one of the built-in checks.
pub fn known(check: &str) -> bool {
    get(check).is_some()
}

/// Whether `evidence` is one of the evidence names the catalog declares for any check.
///
/// A mapper may cite a declared name instead of a recorded evidence id, so the name has to be
/// one the catalog really declares: a misspelt or invented name resolves from nowhere and is
/// refused like any other unresolvable id rather than stored as opaque text.
pub fn declares_evidence(evidence: &str) -> bool {
    CHECKS
        .iter()
        .any(|record| required_evidence(record).contains(&evidence))
}

/// The labels a submission has to name for one record, in declaration order.
///
/// Each `evidence_required` entry is one requirement and is its own label, so a
/// submission satisfies it by naming that label. Some entries state alternatives in
/// their description — `migration-write-path` (a migration or a write path), `inverse`
/// (an inverse or its absence) and `benchmark-measurement` (a benchmark, a
/// measurement, or an explicit statement that none is present) — but every one of
/// those alternatives is a form of that one label, submitted under it, so the entry
/// stays one requirement. Nothing in this catalog declares an entry another label
/// satisfies, which is why the record's own entries are the whole mapping: the
/// requirement cannot drift from what the reviewer is asked to show.
pub fn required_evidence(record: &CheckRecord) -> Vec<&'static str> {
    record
        .evidence_required
        .iter()
        .map(|entry| entry.id)
        .collect()
}

/// The finding condition every v1 check shares.
const V1_FINDING: &str = "the named evidence shows the defect the purpose states; style preference, a pattern's presence, a metric alone or a file name is not the finding";

/// The shared shape of a v1 check's lens-level row in FR-05.
struct V1Group {
    lens: &'static str,
    purpose: &'static str,
    applies_when: &'static str,
    observations: &'static [Observation],
    evidence: &'static [Evidence],
    finding: &'static [FindingCondition],
    invalidation: &'static [&'static str],
}

/// One v1 check from its FR-05 row.
const fn v1(id: &'static str, group: &'static V1Group) -> CheckRecord {
    CheckRecord {
        id,
        lens: group.lens,
        purpose: group.purpose,
        applies_when: AppliesWhen::new(group.applies_when, group.observations),
        evidence_required: group.evidence,
        finding_requires: group.finding,
        outcomes: OutcomeRules::standard(),
        invalidation: group.invalidation,
    }
}

const SECURITY_IDENTITY: V1Group = V1Group {
    lens: "security",
    purpose: "Identity, access and tenant boundaries hold on every path the change reaches.",
    applies_when: "Changed code or contracts reach an identity, session, authorization or tenant boundary",
    observations: &[Observation::IdentityBoundary],
    evidence: &[Evidence::new(
        "identity-paths",
        "identity, entrypoints, principal/resource/action, policy and guards on every relevant path",
    )],
    finding: &[FindingCondition {
        condition: V1_FINDING,
        requires: &["identity-paths"],
    }],
    invalidation: &[
        "identity symbols",
        "entrypoints",
        "policy and guard definitions",
    ],
};

const SECURITY_INJECTION: V1Group = V1Group {
    lens: "security",
    purpose: "Untrusted input cannot reach a dangerous sink on any relevant path.",
    applies_when: "Changed code handles untrusted input, transforms data, or reaches a sink",
    observations: &[Observation::UntrustedInputPath, Observation::DangerousSink],
    evidence: &[Evidence::new(
        "source-to-sink",
        "source-to-sink trace, data transformations, control and sanitization, contextual defenses",
    )],
    finding: &[FindingCondition {
        condition: V1_FINDING,
        requires: &["source-to-sink"],
    }],
    invalidation: &[
        "source and sink symbols",
        "data transformations",
        "sanitization and guard definitions",
    ],
};

const SECURITY_DATA: V1Group = V1Group {
    lens: "security",
    purpose: "Sensitive assets, configuration and dependencies are not exposed or misused.",
    applies_when: "Changed code or configuration touches secrets, sensitive data, versions, quotas or a tool/agent boundary",
    observations: &[Observation::SensitiveAsset],
    evidence: &[Evidence::new(
        "assets-and-config",
        "sensitive assets, exposure points, config, versions, quotas, tool/agent boundaries where relevant",
    )],
    finding: &[FindingCondition {
        condition: V1_FINDING,
        requires: &["assets-and-config"],
    }],
    invalidation: &[
        "sensitive assets",
        "configuration and dependency versions",
        "tool and agent boundaries",
    ],
};

const CORRECTNESS: V1Group = V1Group {
    lens: "correctness",
    purpose: "Reachable behavior satisfies the expected contract, invariants and state transitions.",
    applies_when: "Changed code or contracts alter behavior, inputs, caller contracts, state or assertions",
    observations: &[Observation::BehaviorChange],
    evidence: &[Evidence::new(
        "intended-vs-observed",
        "intended vs observed behavior, input conditions, caller contracts, state transitions, constraints and assertions",
    )],
    finding: &[FindingCondition {
        condition: V1_FINDING,
        requires: &["intended-vs-observed"],
    }],
    invalidation: &[
        "behavior symbols and contracts",
        "state transitions",
        "callers and assertions",
    ],
};

const RESILIENCE: V1Group = V1Group {
    lens: "resilience",
    purpose: "The system stays safe and recoverable under the failure paths the change reaches.",
    applies_when: "Changed code or contracts affect dependency failures, fault paths, cancellation or recovery",
    observations: &[Observation::FailurePath],
    evidence: &[Evidence::new(
        "failure-paths",
        "dependency failure and fault paths, cleanup and cancellation, bounded recovery, logs/metrics and failure assertions",
    )],
    finding: &[FindingCondition {
        condition: V1_FINDING,
        requires: &["failure-paths"],
    }],
    invalidation: &[
        "failure-path symbols",
        "cleanup and cancellation paths",
        "recovery and observability definitions",
    ],
};

const MAINTAINABILITY: V1Group = V1Group {
    lens: "maintainability",
    purpose: "The change introduces no material design or maintenance cost beyond the existing conventions.",
    applies_when: "Changed code alters module boundaries, callers, conventions or maintenance consequences",
    observations: &[Observation::StructureChange],
    evidence: &[Evidence::new(
        "structure",
        "module graph, existing conventions, concrete affected callers, maintenance consequences",
    )],
    finding: &[FindingCondition {
        condition: V1_FINDING,
        requires: &["structure"],
    }],
    invalidation: &[
        "module graph",
        "affected callers",
        "conventions and documentation",
    ],
};

const PERFORMANCE: V1Group = V1Group {
    lens: "performance",
    purpose: "The change introduces no meaningful resource, latency or scalability regression.",
    applies_when: "Changed code or contracts reach workload-sensitive loops, queries, allocation, caches, contention or call frequency",
    observations: &[Observation::WorkloadSensitive],
    evidence: &[Evidence::new(
        "workload",
        "workload and cardinality assumptions, loops/queries, allocation, call frequency, measurements if available; no invented timings",
    )],
    finding: &[FindingCondition {
        condition: V1_FINDING,
        requires: &["workload"],
    }],
    invalidation: &[
        "hot path symbols",
        "workload assumptions",
        "benchmark artifacts",
    ],
};

const TEST_IMPLEMENTATION_COUPLING: CheckRecord = CheckRecord {
    id: "correctness/test_implementation_coupling",
    lens: "correctness",
    purpose: "Do the tests assert behavior, or private structure that can change without changing behavior?",
    applies_when: AppliesWhen::new(
        "Changed or added tests, or changed code with tests bound to internal shape",
        &[Observation::TestChange, Observation::InternalShapeCoupling],
    ),
    evidence_required: &[
        Evidence::new("test-source", "test source"),
        Evidence::new("assertions", "the assertions in it"),
        Evidence::new("production-symbols", "the production symbols they reach"),
    ],
    finding_requires: &[FindingCondition {
        condition: "An assertion that breaks under a behavior-preserving refactor, shown against the concrete internal symbol",
        requires: &["test-source", "assertions", "production-symbols"],
    }],
    outcomes: OutcomeRules::standard(),
    invalidation: &[
        "test file symbols",
        "the production symbols asserted on",
        "their signatures",
    ],
};

const TEST_DETERMINISM: CheckRecord = CheckRecord {
    id: "correctness/test_determinism",
    lens: "correctness",
    purpose: "Can the test produce different results across runs or environments?",
    applies_when: AppliesWhen::new(
        "Tests touching time, randomness, network, filesystem, concurrency, ordering or shared state",
        &[Observation::UncontrolledTestInput],
    ),
    evidence_required: &[
        Evidence::new("test-source", "test source"),
        Evidence::new("uncontrolled-inputs", "the uncontrolled inputs"),
        Evidence::new("seeding-isolation", "any seeding or isolation in place"),
    ],
    finding_requires: &[FindingCondition {
        condition: "An uncontrolled input that reaches an assertion, or an assertion on a non-deterministic order",
        requires: &["test-source", "uncontrolled-inputs", "seeding-isolation"],
    }],
    outcomes: OutcomeRules::standard(),
    invalidation: &[
        "test file symbols",
        "the external inputs they touch",
        "fixtures and setup",
    ],
};

const TEST_SCOPE_COST: CheckRecord = CheckRecord {
    id: "maintainability/test_scope_cost",
    lens: "maintainability",
    purpose: "Is an end-to-end test standing in for cheaper coverage with no added risk coverage?",
    applies_when: AppliesWhen::new(
        "Added or changed E2E tests, or E2E suites reached by the change",
        &[Observation::E2eTest],
    ),
    evidence_required: &[
        Evidence::new("e2e-test", "the E2E test"),
        Evidence::new("cheaper-coverage", "the cheaper existing coverage"),
        Evidence::new("unique-risk", "the risk only E2E can cover"),
    ],
    finding_requires: &[FindingCondition {
        condition: "No unique risk covered while equivalent narrower coverage exists",
        requires: &["e2e-test", "cheaper-coverage", "unique-risk"],
    }],
    outcomes: OutcomeRules::standard(),
    invalidation: &[
        "test symbols",
        "the flows the E2E exercises",
        "the narrower suites present",
    ],
};

const DEAD_CODE: CheckRecord = CheckRecord {
    id: "maintainability/dead_code",
    lens: "maintainability",
    purpose: "Is code unreachable, unused, or superseded?",
    applies_when: AppliesWhen::new(
        "Added or changed symbols, and symbols whose only caller was removed",
        &[
            Observation::SymbolAdded,
            Observation::SymbolChanged,
            Observation::SoleCallerRemoved,
        ],
    ),
    evidence_required: &[
        Evidence::new("reachability", "reachability over the impact graph"),
        Evidence::new("entrypoints-exports", "entrypoints and exports"),
        Evidence::new("dynamic-dispatch", "dynamic dispatch limits"),
    ],
    finding_requires: &[FindingCondition {
        condition: "No reachable path, no exported or registered use, and no reflection or dynamic-entry allowance",
        requires: &["reachability", "entrypoints-exports", "dynamic-dispatch"],
    }],
    outcomes: OutcomeRules::standard(),
    invalidation: &[
        "symbol reachability",
        "callers",
        "exports",
        "entrypoints",
        "configuration references",
    ],
};

const NAMING_CONTRACT: CheckRecord = CheckRecord {
    id: "maintainability/naming_contract",
    lens: "maintainability",
    purpose: "Do names hide or contradict the intent of the entity?",
    applies_when: AppliesWhen::new(
        "Added or renamed symbols, and changed signatures",
        &[
            Observation::SymbolAdded,
            Observation::SymbolRenamed,
            Observation::SignatureChanged,
        ],
    ),
    evidence_required: &[
        Evidence::new("definition", "the definition"),
        Evidence::new("callers", "its callers"),
        Evidence::new(
            "sibling-conventions",
            "the sibling conventions in the same module",
        ),
    ],
    finding_requires: &[FindingCondition {
        condition: "The name states an action or contract the implementation contradicts, shown by the code path",
        requires: &["definition", "callers", "sibling-conventions"],
    }],
    outcomes: OutcomeRules::standard(),
    invalidation: &[
        "symbol signature",
        "its callers",
        "the module's existing conventions",
    ],
};

const ROLLBACK_REVERSIBILITY: CheckRecord = CheckRecord {
    id: "resilience/rollback_reversibility",
    lens: "resilience",
    purpose: "Can the change be undone or rolled back safely?",
    applies_when: AppliesWhen::new(
        "Migrations, format changes, destructive writes, deploy-order-sensitive changes",
        &[
            Observation::Migration,
            Observation::FormatChange,
            Observation::DestructiveWrite,
            Observation::DeployOrderSensitive,
        ],
    ),
    evidence_required: &[
        Evidence::new("migration-write-path", "the migration or write path"),
        Evidence::new("inverse", "its inverse or absence of one"),
        Evidence::new("deployment-ordering", "the deployment ordering"),
    ],
    finding_requires: &[FindingCondition {
        condition: "No viable inverse and no compensating path, with the affected durable state identified",
        requires: &["migration-write-path", "inverse", "deployment-ordering"],
    }],
    outcomes: OutcomeRules::standard(),
    invalidation: &[
        "migration symbols",
        "schema and format versions",
        "deployment configuration",
    ],
};

const SLO_COMPLIANCE: CheckRecord = CheckRecord {
    id: "resilience/slo_compliance",
    lens: "resilience",
    purpose: "Does the change violate a defined SLO?",
    applies_when: AppliesWhen::new(
        "An SLO is defined for the affected path and the change touches it",
        &[Observation::SloDefined],
    ),
    evidence_required: &[
        Evidence::new("slo-definition", "the SLO definition"),
        Evidence::new("covered-path", "the path it covers"),
        Evidence::new("measured-impact", "measured or derived impact"),
    ],
    finding_requires: &[FindingCondition {
        condition: "A quantifiable breach traceable to the change, not an assumed one",
        requires: &["slo-definition", "covered-path", "measured-impact"],
    }],
    outcomes: OutcomeRules {
        passed: PASSED_RULE,
        failed: FAILED_RULE,
        not_applicable: "no SLO is defined for the affected path, so the check does not apply; this is not a pass",
        inconclusive: INCONCLUSIVE_RULE,
    },
    invalidation: &[
        "SLO definitions",
        "the measured path",
        "its instrumentation",
    ],
};

const UNMEASURED_OPTIMIZATION: CheckRecord = CheckRecord {
    id: "performance/unmeasured_optimization",
    lens: "performance",
    purpose: "Does the change claim a performance effect without evidence?",
    applies_when: AppliesWhen::new(
        "Changed hot paths, added caches, batching, or algorithm changes",
        &[
            Observation::HotPath,
            Observation::CacheAdded,
            Observation::Batching,
            Observation::AlgorithmChange,
        ],
    ),
    evidence_required: &[
        Evidence::new("change", "the change"),
        Evidence::new(
            "workload-assumptions",
            "the workload and cardinality assumptions",
        ),
        Evidence::new(
            "benchmark-measurement",
            "any benchmark or measurement present, or an explicit statement that no measurement is present",
        ),
    ],
    finding_requires: &[FindingCondition {
        condition: "A credible regression, or a claimed improvement presented as fact with no measurement and no way to verify it",
        requires: &["change", "workload-assumptions", "benchmark-measurement"],
    }],
    outcomes: OutcomeRules {
        passed: PASSED_RULE,
        failed: "a credible regression, or a claimed improvement presented as fact with no measurement and no way to verify it; the absence of a benchmark is not by itself a regression",
        not_applicable: NOT_APPLICABLE_RULE,
        inconclusive: INCONCLUSIVE_RULE,
    },
    invalidation: &[
        "benchmark artifacts",
        "the hot path",
        "workload assumptions",
    ],
};

/// The checks each registered lens must own, declared independently of the
/// records.
///
/// Reading ownership back out of [`CHECKS`] would make this guard circular: a
/// record that disappeared would take its own expectation with it, and a lens
/// would silently judge less than the router selected. So the expected
/// ownership is stated here, and [`crate::manifest::validate_ownership`] holds
/// the installed records against it in both directions — a declared check with
/// no record is refused by name, and a record that claims a different lens, or
/// none at all, is refused too.
///
/// Adding, removing, renaming or moving a check updates this table in the same
/// change; a check the table does not name cannot reach a manifest or prompt.
pub const LENS_CHECKS: &[(&str, &[&str])] = &[
    (
        "security",
        &[
            "security/authentication",
            "security/session_security",
            "security/authorization",
            "security/tenant_isolation",
            "security/sql_injection",
            "security/command_injection",
            "security/xss",
            "security/ssrf",
            "security/path_traversal",
            "security/unsafe_deserialization",
            "security/input_validation",
            "security/secret_exposure",
            "security/sensitive_data",
            "security/crypto",
            "security/security_configuration",
            "security/dependency_risk",
            "security/resource_abuse",
            "security/ai_trust_boundary",
        ],
    ),
    (
        "correctness",
        &[
            "correctness/behavior_contract",
            "correctness/business_invariants",
            "correctness/edge_cases",
            "correctness/state_transitions",
            "correctness/api_compatibility",
            "correctness/data_integrity",
            "correctness/transaction_semantics",
            "correctness/ordering_idempotency",
            "correctness/regression_tests",
            "correctness/test_implementation_coupling",
            "correctness/test_determinism",
        ],
    ),
    (
        "resilience",
        &[
            "resilience/error_propagation",
            "resilience/timeout_cancellation",
            "resilience/retry_backoff",
            "resilience/partial_failure",
            "resilience/recovery",
            "resilience/concurrency_safety",
            "resilience/resource_cleanup",
            "resilience/observability",
            "resilience/degradation",
            "resilience/failure_tests",
            "resilience/rollback_reversibility",
            "resilience/slo_compliance",
        ],
    ),
    (
        "maintainability",
        &[
            "maintainability/architecture_boundaries",
            "maintainability/coupling_cohesion",
            "maintainability/complexity",
            "maintainability/duplication",
            "maintainability/abstraction_fit",
            "maintainability/interface_clarity",
            "maintainability/testability",
            "maintainability/documentation_contract",
            "maintainability/test_scope_cost",
            "maintainability/dead_code",
            "maintainability/naming_contract",
        ],
    ),
    (
        "performance",
        &[
            "performance/algorithmic_complexity",
            "performance/query_efficiency",
            "performance/io_roundtrips",
            "performance/memory_allocation",
            "performance/cache_behavior",
            "performance/contention",
            "performance/hot_path",
            "performance/scaling",
            "performance/benchmark_regression",
            "performance/unmeasured_optimization",
        ],
    ),
];

/// Every built-in check record, in catalog order.
pub const CHECKS: &[CheckRecord] = &[
    v1("security/authentication", &SECURITY_IDENTITY),
    v1("security/session_security", &SECURITY_IDENTITY),
    v1("security/authorization", &SECURITY_IDENTITY),
    v1("security/tenant_isolation", &SECURITY_IDENTITY),
    v1("security/sql_injection", &SECURITY_INJECTION),
    v1("security/command_injection", &SECURITY_INJECTION),
    v1("security/xss", &SECURITY_INJECTION),
    v1("security/ssrf", &SECURITY_INJECTION),
    v1("security/path_traversal", &SECURITY_INJECTION),
    v1("security/unsafe_deserialization", &SECURITY_INJECTION),
    v1("security/input_validation", &SECURITY_INJECTION),
    v1("security/secret_exposure", &SECURITY_DATA),
    v1("security/sensitive_data", &SECURITY_DATA),
    v1("security/crypto", &SECURITY_DATA),
    v1("security/security_configuration", &SECURITY_DATA),
    v1("security/dependency_risk", &SECURITY_DATA),
    v1("security/resource_abuse", &SECURITY_DATA),
    v1("security/ai_trust_boundary", &SECURITY_DATA),
    v1("correctness/behavior_contract", &CORRECTNESS),
    v1("correctness/business_invariants", &CORRECTNESS),
    v1("correctness/edge_cases", &CORRECTNESS),
    v1("correctness/state_transitions", &CORRECTNESS),
    v1("correctness/api_compatibility", &CORRECTNESS),
    v1("correctness/data_integrity", &CORRECTNESS),
    v1("correctness/transaction_semantics", &CORRECTNESS),
    v1("correctness/ordering_idempotency", &CORRECTNESS),
    v1("correctness/regression_tests", &CORRECTNESS),
    TEST_IMPLEMENTATION_COUPLING,
    TEST_DETERMINISM,
    v1("resilience/error_propagation", &RESILIENCE),
    v1("resilience/timeout_cancellation", &RESILIENCE),
    v1("resilience/retry_backoff", &RESILIENCE),
    v1("resilience/partial_failure", &RESILIENCE),
    v1("resilience/recovery", &RESILIENCE),
    v1("resilience/concurrency_safety", &RESILIENCE),
    v1("resilience/resource_cleanup", &RESILIENCE),
    v1("resilience/observability", &RESILIENCE),
    v1("resilience/degradation", &RESILIENCE),
    v1("resilience/failure_tests", &RESILIENCE),
    ROLLBACK_REVERSIBILITY,
    SLO_COMPLIANCE,
    v1("maintainability/architecture_boundaries", &MAINTAINABILITY),
    v1("maintainability/coupling_cohesion", &MAINTAINABILITY),
    v1("maintainability/complexity", &MAINTAINABILITY),
    v1("maintainability/duplication", &MAINTAINABILITY),
    v1("maintainability/abstraction_fit", &MAINTAINABILITY),
    v1("maintainability/interface_clarity", &MAINTAINABILITY),
    v1("maintainability/testability", &MAINTAINABILITY),
    v1("maintainability/documentation_contract", &MAINTAINABILITY),
    TEST_SCOPE_COST,
    DEAD_CODE,
    NAMING_CONTRACT,
    v1("performance/algorithmic_complexity", &PERFORMANCE),
    v1("performance/query_efficiency", &PERFORMANCE),
    v1("performance/io_roundtrips", &PERFORMANCE),
    v1("performance/memory_allocation", &PERFORMANCE),
    v1("performance/cache_behavior", &PERFORMANCE),
    v1("performance/contention", &PERFORMANCE),
    v1("performance/hot_path", &PERFORMANCE),
    v1("performance/scaling", &PERFORMANCE),
    v1("performance/benchmark_regression", &PERFORMANCE),
    UNMEASURED_OPTIMIZATION,
];
