//! Native analysis modules: the closed module set, its defaults, its results and the
//! analyzers the engine ships.
//!
//! A module is analysis the engine performs itself, without a model (FR-15). This
//! module owns the lifecycle half of that — which modules exist, which one a person has
//! to ask for, which version each one is, and what status a module reports — and the
//! analysis the engine ships: the secrets module ([`secrets`]), the dependencies
//! module ([`dependencies`]), the rules module ([`rules`]), the documentation module
//! ([`documentation`]) and the tests module ([`tests`]), which associates the change's
//! tests with its production code and executes nothing. Nothing here writes the store.
//!
//! Three rules are structural rather than conventional:
//!
//! - The module set is closed. [`ModuleId`] is the only identity a registry row, a
//!   result or a command may name, so an unknown module is refused instead of
//!   creating one.
//! - A module's status is one of exactly five values (S2), and only [`ModuleStatus::Completed`]
//!   is a completed run. `skipped`, `unsupported`, `failed` and `stale` all mean the
//!   module produced no judgement, and each one states why in its result.
//! - Silence is never a pass (D1). A module that did not run records no judgement, so
//!   the checks it owns keep the coverage they had — `unreviewed` when nothing judged
//!   them — instead of appearing as a clean pass.
//!
//! A module whose analyzer this build does not ship reports [`ModuleStatus::Unsupported`]
//! with a reason that names it; a module whose analyzer ships but has not run for the
//! repository reports `unsupported` too, saying that it has not run. Neither is a
//! completed run, and neither is a pass.

use crate::catalog::Outcome;
use crate::paths::{PathKind, is_source_code, path_kinds};

/// One class of file a module reads, and therefore one class of change that stales
/// every judgement the module made (D7).
///
/// **How the declaration is made.** A module declares its reads by filling in the
/// `reads` field of its [`ModuleDefinition`] in this file, next to the analyzer that
/// performs them: [`SECRETS`] declares [`secrets::READS`], [`DEPENDENCIES`] declares
/// [`dependencies::READS`], [`RULES`] declares [`rules::READS`] and [`DOCUMENTATION`]
/// declares [`documentation::READS`], and a module whose analyzer this build does not
/// ship yet declares none. The declaration is a promise
/// about the module's analyzer, so a test pins it against the analyzer's own file
/// classifier ([`secrets::file_kind`], [`dependencies::file_of`],
/// [`rules::Language::of_path`]).
///
/// **What uses it.** The store records one dependency per declared read on every
/// judgement the module makes, so a change to any of those classes stales the coverage
/// unit and the module itself ([`ModuleStatus::Stale`]), with the reason naming the
/// class and the files that moved. A module that declares none keeps exactly the
/// dependencies its catalog checks declare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ModuleRead {
    /// Source code, by [`is_source_code`].
    ///
    /// Source is not a [`PathKind`]: the classifier keeps a source file out of every
    /// kind so a reviewed source file is never also data, so the read names source
    /// itself rather than a kind.
    Source,
    /// Every file of one [`PathKind`].
    ///
    /// A configuration read covers environment files too: the classifier reads a
    /// `.env` file as both kinds, and a module that reads configuration reads them
    /// both.
    Kind(PathKind),
}

impl ModuleRead {
    /// The stable name the store records this read under and a stale reason states.
    pub const fn name(self) -> &'static str {
        match self {
            ModuleRead::Source => "source",
            ModuleRead::Kind(kind) => kind.name(),
        }
    }

    /// The read `name` spells, or `None` when it names none.
    pub fn from_name(name: &str) -> Option<ModuleRead> {
        if name == "source" {
            return Some(ModuleRead::Source);
        }
        PathKind::from_name(name).map(ModuleRead::Kind)
    }

    /// Whether `path` is a file of this class.
    pub fn matches(self, path: &str) -> bool {
        match self {
            ModuleRead::Source => is_source_code(path),
            ModuleRead::Kind(kind) => path_kinds(path).contains(&kind),
        }
    }
}

/// One native analysis module, from FR-15.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ModuleId {
    /// Added and changed source, config and artifacts scanned for credentials.
    Secrets,
    /// Manifest and lockfile deltas read against a local advisory cache.
    Dependencies,
    /// Rule-backed structural and taint analysis over the changed source.
    Rules,
    /// The changed external API read against the repository's own documentation at the
    /// pinned commit, with the network opt-in recorded and never used silently.
    Documentation,
    /// Static associations between changed tests and changed production code.
    Tests,
}

impl ModuleId {
    /// Every module, in reporting order.
    pub const ALL: [ModuleId; 5] = [
        ModuleId::Secrets,
        ModuleId::Dependencies,
        ModuleId::Rules,
        ModuleId::Documentation,
        ModuleId::Tests,
    ];

    /// The stable identifier the registry, the reports and the commands use.
    pub const fn as_str(self) -> &'static str {
        match self {
            ModuleId::Secrets => "secrets",
            ModuleId::Dependencies => "dependencies",
            ModuleId::Rules => "rules",
            ModuleId::Documentation => "documentation",
            ModuleId::Tests => "tests",
        }
    }

    /// The module `name` spells, or `None` when it names none.
    ///
    /// The identifiers are exact, so `Secrets`, `sast` and `doc` name no module: a
    /// caller that names one is refused before anything is written.
    pub fn parse(name: &str) -> Option<ModuleId> {
        ModuleId::ALL
            .iter()
            .copied()
            .find(|module| module.as_str() == name)
    }
}

/// One status a module reports, from FR-15 and S2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ModuleStatus {
    /// The module ran and its judgements are current.
    Completed,
    /// The module is disabled for this repository, so it did not run.
    Skipped,
    /// The module cannot answer for this repository: no analyzer, or a language or
    /// file the module does not cover.
    Unsupported,
    /// The module ran and could not finish; its reason states what stopped it.
    Failed,
    /// The module's input or its own version moved since its judgement.
    Stale,
}

impl ModuleStatus {
    /// Every status, in the order FR-15 states them.
    pub const ALL: [ModuleStatus; 5] = [
        ModuleStatus::Completed,
        ModuleStatus::Skipped,
        ModuleStatus::Unsupported,
        ModuleStatus::Failed,
        ModuleStatus::Stale,
    ];

    /// The stable name the rows and every report spell this status with.
    pub const fn as_str(self) -> &'static str {
        match self {
            ModuleStatus::Completed => "completed",
            ModuleStatus::Skipped => "skipped",
            ModuleStatus::Unsupported => "unsupported",
            ModuleStatus::Failed => "failed",
            ModuleStatus::Stale => "stale",
        }
    }

    /// The status `name` spells, or `None` when it spells none of them.
    ///
    /// A check's outcome is not a module's status, so `passed`, `not_applicable` and
    /// `inconclusive` name no status and are refused.
    pub fn parse(name: &str) -> Option<ModuleStatus> {
        ModuleStatus::ALL
            .iter()
            .copied()
            .find(|status| status.as_str() == name)
    }

    /// Whether the status reports a module that ran to its end.
    pub const fn is_completed(self) -> bool {
        matches!(self, ModuleStatus::Completed)
    }
}

/// One native analysis module and what it answers about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModuleDefinition {
    id: ModuleId,
    version: u32,
    enabled_by_default: bool,
    has_analyzer: bool,
    checks: &'static [&'static str],
    reads: &'static [ModuleRead],
}

impl ModuleDefinition {
    /// This module's identity.
    pub const fn id(&self) -> ModuleId {
        self.id
    }

    /// The version of the analyzer this build ships.
    ///
    /// It moves when the analysis changes in a way that makes an earlier judgement
    /// describe less than what this build reads, and a judgement made under another
    /// version is stale (D7).
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// Whether this build ships an analyzer for the module.
    ///
    /// A module without one cannot answer here at all; a module with one that has not
    /// run for this repository has no judgement yet. Both are `unsupported`, and the
    /// reason the result states tells the two apart.
    pub const fn has_analyzer(&self) -> bool {
        self.has_analyzer
    }

    /// Whether the module runs for a repository nobody has configured.
    ///
    /// D5: secrets, dependencies and rules are on; documentation and tests stay off
    /// until a person asks for them, because documentation retrieval is a network
    /// question (S8) and test associations are a project-code question (S9).
    ///
    /// Asking is two decisions for the documentation module: whether it runs here, which
    /// is this value, and whether a network retrieval is permitted here, which is the
    /// per-repository opt-in ([`ModuleState::network`]) and is off until a person records
    /// it. No other module has a network path, so no other module can record one.
    pub const fn enabled_by_default(&self) -> bool {
        self.enabled_by_default
    }

    /// The catalog checks this module's judgements cover, in catalog order.
    ///
    /// A module judges real checks, and each check belongs to one module at most, so
    /// a module version move invalidates exactly the coverage units of the checks it
    /// owns (D7).
    pub const fn checks(&self) -> &'static [&'static str] {
        self.checks
    }

    /// The classes of file this module reads, which is what every judgement it makes
    /// depends on ([`ModuleRead`] states how the declaration is made).
    ///
    /// The store records one dependency per declared read, so a change of any of them
    /// between the judged commit and the head stales the unit and the module (D7). An
    /// empty declaration adds no dependency of its own: the judgement keeps exactly
    /// what its catalog check's `invalidation` field declares.
    pub const fn reads(&self) -> &'static [ModuleRead] {
        self.reads
    }
}

const SECRETS: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Secrets,
    version: secrets::RULE_SET_VERSION,
    enabled_by_default: true,
    has_analyzer: true,
    checks: &["security/secret_exposure"],
    reads: secrets::READS,
};

const DEPENDENCIES: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Dependencies,
    version: dependencies::RULE_SET_VERSION,
    enabled_by_default: true,
    has_analyzer: true,
    checks: &["security/dependency_risk"],
    reads: dependencies::READS,
};

const RULES: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Rules,
    version: rules::RULE_SET_VERSION,
    enabled_by_default: true,
    has_analyzer: true,
    checks: &[
        "security/command_injection",
        "security/input_validation",
        "security/path_traversal",
        "security/sql_injection",
        "security/ssrf",
        "security/unsafe_deserialization",
        "security/xss",
    ],
    reads: rules::READS,
};

const DOCUMENTATION: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Documentation,
    version: documentation::RULE_SET_VERSION,
    enabled_by_default: false,
    has_analyzer: true,
    checks: &["maintainability/documentation_contract"],
    reads: documentation::READS,
};

const TESTS: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Tests,
    version: tests::RULE_SET_VERSION,
    enabled_by_default: false,
    has_analyzer: true,
    checks: &["correctness/regression_tests"],
    reads: tests::READS,
};

/// Every native analysis module this build knows, in [`ModuleId::ALL`] order.
pub const MODULES: &[ModuleDefinition] = &[SECRETS, DEPENDENCIES, RULES, DOCUMENTATION, TESTS];

/// The definition of `id`.
pub fn module(id: ModuleId) -> &'static ModuleDefinition {
    MODULES
        .iter()
        .find(|definition| definition.id == id)
        .expect("every module id has one definition")
}

/// Every module identifier, in reporting order, for a refusal or a report.
pub fn module_names() -> Vec<&'static str> {
    ModuleId::ALL.iter().map(|module| module.as_str()).collect()
}

/// Every status name, in FR-15 order, for a refusal or a report.
pub fn status_names() -> Vec<&'static str> {
    ModuleStatus::ALL
        .iter()
        .map(|status| status.as_str())
        .collect()
}

/// The module whose judgement covers `check`, or `None` when no module owns it.
pub fn module_of_check(check: &str) -> Option<&'static ModuleDefinition> {
    MODULES
        .iter()
        .find(|definition| definition.checks.contains(&check))
}

/// The prefix every finding a native module's scan records is keyed under.
///
/// A finding row carries no module column, and the rule is stated in its title and detail
/// in a shape that differs between modules (`secrets/<shape>` for a credential, the
/// advisory's own identifier for an advisory). The deduplication key is the one marker
/// both analyzers mint through this function and the only one a row states exactly, so it
/// is what attributes a native finding to a module: `<prefix><rule and place>`.
/// [`module_of_finding_key`] reads it back.
pub fn native_key_prefix(module: ModuleId) -> String {
    format!("native:{}:", module.as_str())
}

/// The module a finding's deduplication key attributes that finding to, or `None` when the
/// key names no module.
///
/// Only a native analyzer mints a key beginning with a [`native_key_prefix`], so a finding a
/// reviewer or a reconciliation recorded is attributed to no module: none of them can
/// support a module's judgement.
pub fn module_of_finding_key(deduplication_key: &str) -> Option<ModuleId> {
    let rest = deduplication_key.strip_prefix("native:")?;
    let (name, _) = rest.split_once(':')?;
    ModuleId::parse(name)
}

/// One coverage judgement a module produced.
///
/// It carries exactly what a reviewer's submission carries, so a module's judgement
/// becomes coverage through the same gate: the check it judged, the outcome, the
/// evidence it rests on, and the statement a `not_applicable` or `inconclusive`
/// outcome cannot omit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleJudgement {
    /// The catalog check the module judged.
    pub check: String,
    /// The outcome the module reached.
    pub outcome: Outcome,
    /// Evidence ids the judgement rests on.
    pub evidence: Vec<String>,
    /// Why a `not_applicable` outcome does not apply.
    pub reason: Option<String>,
    /// What an `inconclusive` outcome is missing.
    pub missing: Option<String>,
}

/// What one repository's store records for one module.
///
/// `version` is the module version the store's state was recorded under, and
/// `last_status`/`last_reason` are the result of the module's most recent run, when it
/// has run. Both are absent until a module runs or records why it could not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleState {
    /// Whether the module may run for this repository.
    pub enabled: bool,
    /// Whether the module's network opt-in is recorded for this repository.
    ///
    /// Only the documentation module has one (S8, D5): the other modules read the
    /// committed change and the engine's own cache, and no socket is opened anywhere in
    /// this build. The opt-in is a decision about a module that runs, so a disabled module
    /// records none.
    pub network: bool,
    /// The module version the recorded state belongs to.
    pub version: u32,
    /// The status of the module's last result, or `None` when it never produced one.
    pub last_status: Option<ModuleStatus>,
    /// Why that result is not `completed`, when the module produced one. A completed
    /// run may carry the counts it read.
    pub last_reason: Option<String>,
}

impl ModuleState {
    /// The state a repository nobody configured and no module has run in holds.
    pub fn unrecorded(definition: &ModuleDefinition) -> Self {
        ModuleState {
            enabled: definition.enabled_by_default,
            network: false,
            version: definition.version,
            last_status: None,
            last_reason: None,
        }
    }
}

/// One module's result for one repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleResult {
    /// The module this result belongs to.
    pub module: ModuleId,
    /// Whether the module may run for this repository now.
    pub enabled: bool,
    /// Whether the module's network opt-in is recorded for this repository.
    ///
    /// It is stated for every module and can be true only for one whose analyzer has a
    /// network path — the documentation module — so a reader never has to assume either
    /// way.
    pub network: bool,
    /// Whether it runs for a repository nobody configured, from D5.
    pub enabled_by_default: bool,
    /// The module version this build declares.
    pub version: u32,
    /// The status the module reports now.
    pub status: ModuleStatus,
    /// Why the status is not `completed`; `None` only for a completed run. A completed
    /// run may state the counts it read, so a reader sees the scope of its judgement.
    pub reason: Option<String>,
    /// The judgements the module produced in the run that recorded it, which become
    /// coverage through the same gate a reviewer's judgement does. A result read back
    /// later carries none: the judgement lives in the coverage unit it produced.
    pub judgements: Vec<ModuleJudgement>,
}

/// The result one module reports for the state its repository recorded.
///
/// The order decides what a reader sees, because a disabled module must never look
/// like a module that ran:
///
/// 1. A disabled module is `skipped`, whatever an earlier run concluded.
/// 2. A module whose recorded version is not the one this build declares is `stale`:
///    its earlier judgement describes less than what this build reads (D7). The reason
///    states which versions moved and what clears it — a run of the module in this
///    repository — so a reader is not left with a status and no recourse.
/// 3. A module that recorded a result reports that result and its reason.
/// 4. A module that never recorded one is `unsupported`, because it has no judgement
///    for this repository — either because a module with no analyzer cannot answer, or
///    because this build's analyzer has not run here yet. Both are a statement, never
///    a pass.
pub fn result(definition: &ModuleDefinition, state: &ModuleState) -> ModuleResult {
    let id = definition.id;
    let (status, reason) = if !state.enabled {
        (
            ModuleStatus::Skipped,
            Some(format!("module `{}` is disabled", id.as_str())),
        )
    } else if state.version != definition.version {
        (
            ModuleStatus::Stale,
            Some(format!(
                "the module's rule set moved from {} to {}; run analysis again in this \
                 repository to judge it under the current rules",
                state.version, definition.version
            )),
        )
    } else if let Some(status) = state.last_status {
        (status, state.last_reason.clone())
    } else if definition.has_analyzer {
        (
            ModuleStatus::Unsupported,
            Some(format!(
                "module `{}` has not run for this repository yet",
                id.as_str()
            )),
        )
    } else {
        (
            ModuleStatus::Unsupported,
            Some(format!("no analyzer for module `{}` yet", id.as_str())),
        )
    };
    ModuleResult {
        module: id,
        enabled: state.enabled,
        network: state.network,
        enabled_by_default: definition.enabled_by_default,
        version: definition.version,
        status,
        reason,
        judgements: Vec::new(),
    }
}

/// The secrets module of FR-15 (S4): its rule set, its masking scheme and the scan
/// over one committed change.
///
/// D3 is absolute here: the raw value never leaves [`secrets::scan_file`]. A hit
/// carries the path, the line range, the rule and a masked identifier, and the value
/// is dropped when the hit is built, so no later layer can store it, log it or report
/// it.
///
/// The rule set is fixed and versioned ([`secrets::RULE_SET_VERSION`]):
///
/// - `secrets/private_key_block` — a PEM private key block, from its `BEGIN … PRIVATE
///   KEY` line to the first PEM footer that names the same key; critical, high
///   confidence. Any `-----END …-----` line ends the search, so a header whose first
///   footer names another key is unterminated, and running into an unterminated header
///   is itself a finding.
/// - `secrets/aws_access_key_id` — an AWS key id: twenty uppercase characters starting
///   with one of the documented prefixes; critical, high.
/// - `secrets/gcp_api_key` — `AIza` and thirty-five further base64url characters; high,
///   high.
/// - `secrets/azure_storage_key` — an `AccountKey=` value of at least forty base64
///   characters; critical, high.
/// - `secrets/bearer_token` — `Bearer` and a token of at least twenty characters; high,
///   medium.
/// - `secrets/jwt` — three base64url segments whose header decodes as JSON (`eyJ`);
///   high, high.
/// - `secrets/password_assignment` — a `password`, `secret`, `token`, `api_key` or one
///   of their siblings assigned a literal value of at least six characters, in
///   configuration, environment and artifact files but never in source code; high,
///   medium.
/// - `secrets/high_entropy_token` — a token of at least thirty-two characters with four
///   bits of entropy per character, at least one digit and one letter; medium, low.
///
/// A masked identifier is the rule's kind and [`secrets::MASK_HEX_LENGTH`] hex
/// characters of the SHA-256 digest over the value, so it names a repeat of the value
/// without giving it back and states neither its prefix nor its length.
pub mod secrets {
    use std::collections::BTreeSet;
    use std::path::Path;

    use crate::Error;
    use crate::git::{DeltaChange, read_commit_delta, read_committed_files};
    use crate::native::ModuleRead;
    use crate::paths::{PathKind, is_source_code, path_kinds};

    /// The version of the rule set this module ships.
    ///
    /// It is the module's own version ([`super::ModuleDefinition::version`]), so a
    /// rule-set change is a module change and a judgement made under the earlier set
    /// is stale (D7).
    pub const RULE_SET_VERSION: u32 = 4;

    /// How many hex characters of the digest a masked identifier keeps.
    ///
    /// Sixteen hex characters are 64 bits of SHA-256 over the value: enough that two
    /// distinct values do not collide among one repository's findings, and short
    /// enough to read. The mask carries no prefix and no length of the value, so it
    /// narrows neither.
    pub const MASK_HEX_LENGTH: usize = 16;

    /// The shortest generic token the high-entropy rule reports.
    const MIN_HIGH_ENTROPY_LENGTH: usize = 32;
    /// The least Shannon entropy, in bits per character, a generic token needs.
    const MIN_HIGH_ENTROPY_BITS: f64 = 4.0;
    /// The shortest value a password assignment reports.
    const MIN_ASSIGNED_LENGTH: usize = 6;
    /// The shortest bearer token the rule reports.
    const MIN_BEARER_LENGTH: usize = 20;
    /// The shortest `AccountKey` value the rule reports.
    const MIN_AZURE_KEY_LENGTH: usize = 40;
    /// The shortest JSON Web Token the rule reports.
    const MIN_JWT_LENGTH: usize = 40;

    /// One kind of file the module reads, and what it was read as.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum SecretFileKind {
        /// Source code, by the repository's one source extension list.
        Source,
        /// A configuration or environment file.
        Config,
        /// A data artifact: the classifier's fallback for a path that is not source,
        /// documentation, configuration, a format definition or a migration.
        Artifact,
    }

    impl SecretFileKind {
        /// The stable name a report and a finding use.
        pub const fn name(self) -> &'static str {
            match self {
                SecretFileKind::Source => "source",
                SecretFileKind::Config => "config",
                SecretFileKind::Artifact => "artifact",
            }
        }

        /// The class of file this kind is, as a judgement's dependency names it.
        pub const fn read(self) -> ModuleRead {
            match self {
                SecretFileKind::Source => ModuleRead::Source,
                SecretFileKind::Config => ModuleRead::Kind(PathKind::Configuration),
                SecretFileKind::Artifact => ModuleRead::Kind(PathKind::Data),
            }
        }
    }

    /// The file classes this module reads, declared once for the registry.
    ///
    /// [`super::SECRETS`] names this list as its `reads` field, which is what makes a
    /// change to a source, configuration or artifact file stale the unit and the module
    /// ([`ModuleRead`] states the mechanism). It is exactly the set of kinds
    /// [`file_kind`] reports, because each kind names its own read, so the scan and the
    /// judgement's dependencies cannot disagree.
    pub const READS: &[ModuleRead] = &[
        SecretFileKind::Source.read(),
        SecretFileKind::Config.read(),
        SecretFileKind::Artifact.read(),
    ];

    /// The kind the module reads `path` as, or `None` when it does not read it.
    ///
    /// The read this reports is the dependency the judgement records ([`READS`]), kind
    /// by kind, so a file the scan reads is a file the judgement depends on.
    ///
    /// S4 names source, config and artifacts, so the three kinds are the whole set and
    /// the repository's one path classifier decides them: a source file is
    /// [`is_source_code`], a configuration or environment path is `config`, and a
    /// `data` path — the classifier's fallback, which is where a `.pem`, `.key`, `.crt`,
    /// `.tfstate` or loose `.jsonl` artifact lands — is `artifact`. Documentation
    /// (`*.md`, `*.txt`, `docs/…`) is read by no rule here and reports `None`; that is
    /// deliberate, because a documentation file is prose about a credential rather than
    /// a place one is configured, and the rule set has no shape for it.
    pub fn file_kind(path: &str) -> Option<SecretFileKind> {
        if is_source_code(path) {
            return Some(SecretFileKind::Source);
        }
        let kinds = path_kinds(path);
        if kinds.contains(&PathKind::Configuration) || kinds.contains(&PathKind::Environment) {
            return Some(SecretFileKind::Config);
        }
        kinds
            .contains(&PathKind::Data)
            .then_some(SecretFileKind::Artifact)
    }

    /// One credential shape the module recognizes.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct SecretRule {
        /// The stable identifier a finding names this shape with.
        pub id: &'static str,
        /// What the shape is, in the words a finding's detail uses.
        pub description: &'static str,
        /// How bad a hit is: `critical`, `high` or `medium`.
        pub severity: &'static str,
        /// How sure the shape is: `high`, `medium` or `low`.
        pub confidence: &'static str,
        /// Whether the rule reads only files that are not source code.
        ///
        /// A literal assignment is a configuration, environment or artifact shape. In
        /// source code the same text is usually a variable name or a reference, and
        /// that false-positive rate is why the assignment rule stays out of `Source`
        /// while every other rule reads all three kinds.
        pub excludes_source: bool,
    }

    static RULE_PRIVATE_KEY: SecretRule = SecretRule {
        id: "secrets/private_key_block",
        description: "a PEM private key block",
        severity: "critical",
        confidence: "high",
        excludes_source: false,
    };

    static RULE_AWS: SecretRule = SecretRule {
        id: "secrets/aws_access_key_id",
        description: "an AWS access key id",
        severity: "critical",
        confidence: "high",
        excludes_source: false,
    };

    static RULE_GCP: SecretRule = SecretRule {
        id: "secrets/gcp_api_key",
        description: "a Google API key",
        severity: "high",
        confidence: "high",
        excludes_source: false,
    };

    static RULE_AZURE: SecretRule = SecretRule {
        id: "secrets/azure_storage_key",
        description: "an Azure storage account key",
        severity: "critical",
        confidence: "high",
        excludes_source: false,
    };

    static RULE_BEARER: SecretRule = SecretRule {
        id: "secrets/bearer_token",
        description: "a bearer token",
        severity: "high",
        confidence: "medium",
        excludes_source: false,
    };

    static RULE_JWT: SecretRule = SecretRule {
        id: "secrets/jwt",
        description: "a JSON Web Token",
        severity: "high",
        confidence: "high",
        excludes_source: false,
    };

    static RULE_PASSWORD: SecretRule = SecretRule {
        id: "secrets/password_assignment",
        description: "a password or secret assigned a literal value",
        severity: "high",
        confidence: "medium",
        excludes_source: true,
    };

    static RULE_HIGH_ENTROPY: SecretRule = SecretRule {
        id: "secrets/high_entropy_token",
        description: "a long high-entropy token",
        severity: "medium",
        confidence: "low",
        excludes_source: false,
    };

    /// The rule set this module ships, in the order S4 states it.
    ///
    /// It is fixed: a rule is added, removed or reworded only with a
    /// [`RULE_SET_VERSION`] move, so an earlier judgement is recognizably stale (D7).
    /// Every rule is a shape, never a credential check: the module does not verify
    /// that a key is live and does not revoke it (S4).
    pub const RULES: &[SecretRule] = &[
        RULE_PRIVATE_KEY,
        RULE_AWS,
        RULE_GCP,
        RULE_AZURE,
        RULE_BEARER,
        RULE_JWT,
        RULE_PASSWORD,
        RULE_HIGH_ENTROPY,
    ];

    /// One credential shape found in one file, with nothing of the value in it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct SecretHit {
        /// The rule the hit matches.
        pub rule: &'static SecretRule,
        /// Repository-relative path of the file the hit is in.
        pub path: String,
        /// The kind the file was read as.
        pub file_kind: SecretFileKind,
        /// First line of the hit, 1-based.
        pub line_start: usize,
        /// Last line of the hit, 1-based.
        pub line_end: usize,
        /// The masked identifier: the rule's kind and a short digest of the value.
        pub masked: String,
    }

    impl SecretHit {
        /// The stable rule identifier this hit reports.
        pub fn rule_id(&self) -> &'static str {
            self.rule.id
        }

        /// The key the store deduplicates this finding by within one candidate.
        ///
        /// It binds the rule, the masked value, the path and the line range, so a
        /// re-run at the same commit names the same finding and a credential that moves
        /// is a new one. The same value written twice on one line is therefore one
        /// finding — one credential recorded once — while two distinct values on one
        /// line are two findings, told apart by their masks. It opens with
        /// [`super::native_key_prefix`], which is what attributes the finding to this
        /// module.
        pub fn deduplication_key(&self) -> String {
            format!(
                "{}{}:{}:{}:{}-{}",
                super::native_key_prefix(super::ModuleId::Secrets),
                self.rule.id,
                self.path,
                self.masked,
                self.line_start,
                self.line_end
            )
        }

        /// The short title a report shows: the rule id, the path and the first line.
        pub fn title(&self) -> String {
            format!("{}: {}:{}", self.rule.id, self.path, self.line_start)
        }

        /// The stored detail: provenance, rule, place, mask and dimensions.
        ///
        /// It states the rule set the hit was made under, so a reader can tell which
        /// version of the shapes produced it, and it never states the value, a prefix
        /// of it or its length (D3).
        pub fn detail(&self, module_version: u32) -> String {
            format!(
                "origin: native\n\
                 module: secrets version {module_version}\n\
                 rule_set: {RULE_SET_VERSION}\n\
                 rule: {}\n\
                 description: {}\n\
                 path: {}\n\
                 lines: {}-{}\n\
                 file_kind: {}\n\
                 identifier: {}\n\
                 severity: {}\n\
                 confidence: {}",
                self.rule.id,
                self.rule.description,
                self.path,
                self.line_start,
                self.line_end,
                self.file_kind.name(),
                self.masked,
                self.rule.severity,
                self.rule.confidence,
            )
        }
    }

    /// The masked form of one value: the kind and [`MASK_HEX_LENGTH`] hex characters of
    /// the SHA-256 digest over the value.
    ///
    /// The digest is one way and truncated, so the mask identifies a repeat of the same
    /// value without giving the value back; it states no length and no prefix, because
    /// either narrows a guess (D3).
    pub fn mask(kind: &str, value: &str) -> String {
        let digest = sha256(value.as_bytes());
        let hex: String = digest
            .iter()
            .take(MASK_HEX_LENGTH / 2)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("{kind}#{hex}")
    }

    /// One file the scan read.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct SecretFile {
        /// Repository-relative path.
        pub path: String,
        /// The kind it was read as.
        pub kind: SecretFileKind,
    }

    /// What one committed change holds for the secrets module.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct SecretScan {
        commit: String,
        files: Vec<SecretFile>,
        unreadable: Vec<String>,
        hits: Vec<SecretHit>,
    }

    impl SecretScan {
        /// The full object id of the commit the scan read.
        pub fn commit(&self) -> &str {
            &self.commit
        }

        /// The files the scan read, in path order.
        pub fn files(&self) -> &[SecretFile] {
            &self.files
        }

        /// Every hit the scan found, in file and line order.
        pub fn hits(&self) -> &[SecretHit] {
            &self.hits
        }

        /// How many files of `kind` the scan read.
        pub fn count(&self, kind: SecretFileKind) -> usize {
            self.files.iter().filter(|file| file.kind == kind).count()
        }

        /// The reason a completed run states: what it read and what it found.
        pub fn summary(&self, new_findings: usize) -> String {
            let mut summary = format!(
                "scanned {} file(s) ({} source, {} config, {} artifact): {} finding(s), {new_findings} new",
                self.files.len(),
                self.count(SecretFileKind::Source),
                self.count(SecretFileKind::Config),
                self.count(SecretFileKind::Artifact),
                self.hits.len(),
            );
            if !self.unreadable.is_empty() {
                summary.push_str(&format!(
                    "; {} of the change's scannable file(s) carry no readable text: {}",
                    self.unreadable.len(),
                    self.unreadable.join(", ")
                ));
            }
            summary
        }

        /// The reason an `unsupported` run states: why there was nothing to read.
        ///
        /// A module that needs a file the commit does not carry is `unsupported`, never
        /// `failed` (D4), so this states both shapes of "nothing to read".
        pub fn unsupported_reason(&self) -> String {
            if self.files.is_empty() && !self.unreadable.is_empty() {
                return format!(
                    "the pinned commit carries no readable text at the change's scannable paths: {}",
                    self.unreadable.join(", ")
                );
            }
            "the change adds or changes no file the secrets module reads: it reads source, config (configuration and environment) and artifact (data) files, and the delta holds none".to_owned()
        }
    }

    /// Scan the committed text of one file, reporting each shape once.
    ///
    /// The value itself never leaves this function: a hit keeps the rule, the place and
    /// the mask. A private key block's search ends at the first line that is a PEM
    /// footer — `-----END <anything>-----`, whatever it names — and the block closes
    /// there only when that footer names the same key as the header. Any line that is a
    /// footer ends the search: no footer is passed over, so a later `END` of the right
    /// kind never rescues a mismatched one. A header whose first footer names another
    /// key, or which has no footer at all because the file ends, is itself the finding:
    /// its hit covers the header line alone and the scan carries on from the line after
    /// it.
    pub fn scan_file(path: &str, file_kind: SecretFileKind, text: &str) -> Vec<SecretHit> {
        let lines: Vec<&str> = text
            .lines()
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let mut hits = Vec::new();
        let mut block_lines: BTreeSet<usize> = BTreeSet::new();
        let mut index = 0;
        while index < lines.len() {
            let Some(label) = private_key_label(lines[index], "BEGIN") else {
                index += 1;
                continue;
            };
            // The block closes on the first PEM footer after the header, and only when
            // that footer names the same key. The search stops at the first footer of
            // any kind: a later footer naming the right key must not reach back over one
            // that already ended the search. A header whose first footer names another
            // key is unterminated, so it is one hit on its own line and what sits
            // between the two footer lines stays scannable.
            let mut end = index;
            for (following, line) in lines.iter().enumerate().skip(index + 1) {
                let Some(found) = pem_boundary(line, "END") else {
                    continue;
                };
                if found == label {
                    end = following;
                }
                break;
            }
            let body: Vec<&str> = if end > index {
                lines[index + 1..end]
                    .iter()
                    .map(|line| line.trim())
                    .filter(|line| !line.is_empty())
                    .collect()
            } else {
                // No `END` line follows the header inside this file.
                Vec::new()
            };
            // The digest is over the key material, so the same key block keeps its
            // mask wherever its header and footer sit.
            let material = if body.is_empty() {
                lines[index].trim().to_owned()
            } else {
                body.join("\n")
            };
            hits.push(hit(
                &RULE_PRIVATE_KEY,
                path,
                file_kind,
                index + 1,
                end + 1,
                &material,
            ));
            block_lines.extend(index..=end);
            index = end + 1;
        }
        for (offset, line) in lines.iter().enumerate() {
            if block_lines.contains(&offset) {
                continue;
            }
            hits.extend(scan_line(path, file_kind, offset + 1, line));
        }
        let mut seen = BTreeSet::new();
        hits.retain(|hit| seen.insert(hit.deduplication_key()));
        hits
    }

    /// Scan the files one committed change added or modified, at the pinned commit.
    ///
    /// The change is the committed delta of `base..head` — never worktree state — and
    /// the text comes from [`read_committed_files`], the committed-tree reader. A path
    /// the change deleted is not read. A renamed path is read at its head path, because
    /// Git's rename record does not say whether the content changed too, and leaving a
    /// rename-with-edit out of the scan is the worse error. Only a path of a kind the
    /// module reads is asked for, and a path the commit does not carry as UTF-8 text is
    /// reported as unreadable instead of failing the module (D4). A Git failure is an
    /// error: that is the one real failure the module can hit.
    pub fn scan_change(repo: &Path, base: &str, head: &str) -> Result<SecretScan, Error> {
        let delta = read_commit_delta(repo, base, head)?;
        let mut wanted = Vec::new();
        for file in delta.files() {
            if matches!(file.change(), DeltaChange::Deleted) {
                continue;
            }
            if let Some(kind) = file_kind(file.path()) {
                wanted.push(SecretFile {
                    path: file.path().to_owned(),
                    kind,
                });
            }
        }
        let paths: Vec<String> = wanted.iter().map(|file| file.path.clone()).collect();
        let committed = read_committed_files(repo, delta.head(), &paths)?;
        let mut files = Vec::new();
        let mut unreadable = Vec::new();
        let mut hits = Vec::new();
        for file in wanted {
            let Some(text) = committed.files().get(&file.path) else {
                unreadable.push(file.path);
                continue;
            };
            hits.extend(scan_file(&file.path, file.kind, text));
            files.push(file);
        }
        hits.sort_by(|left, right| {
            (&left.path, left.line_start, left.rule.id).cmp(&(
                &right.path,
                right.line_start,
                right.rule.id,
            ))
        });
        Ok(SecretScan {
            commit: delta.head().to_owned(),
            files,
            unreadable,
            hits,
        })
    }

    fn hit(
        rule: &'static SecretRule,
        path: &str,
        file_kind: SecretFileKind,
        line_start: usize,
        line_end: usize,
        value: &str,
    ) -> SecretHit {
        SecretHit {
            rule,
            path: path.to_owned(),
            file_kind,
            line_start,
            line_end,
            masked: mask(mask_kind(rule), value),
        }
    }

    /// The short kind a mask names, taken from the rule id's last segment.
    fn mask_kind(rule: &SecretRule) -> &'static str {
        rule.id.rsplit('/').next().unwrap_or(rule.id)
    }

    /// One line's hits, with the spans already reported, so one value is one finding.
    struct LineScan<'a> {
        path: &'a str,
        file_kind: SecretFileKind,
        number: usize,
        covered: Vec<(usize, usize)>,
        hits: Vec<SecretHit>,
    }

    impl LineScan<'_> {
        fn record(&mut self, rule: &'static SecretRule, span: (usize, usize), value: &str) {
            if self
                .covered
                .iter()
                .any(|&(start, end)| span.0 < end && start < span.1)
            {
                return;
            }
            self.covered.push(span);
            self.hits.push(hit(
                rule,
                self.path,
                self.file_kind,
                self.number,
                self.number,
                value,
            ));
        }
    }

    /// The shapes of one line, most specific first, so one credential is one finding.
    fn scan_line(
        path: &str,
        file_kind: SecretFileKind,
        number: usize,
        line: &str,
    ) -> Vec<SecretHit> {
        let mut scan = LineScan {
            path,
            file_kind,
            number,
            covered: Vec::new(),
            hits: Vec::new(),
        };
        for span in runs(line, |character| character.is_ascii_alphanumeric()) {
            let token = &line[span.0..span.1];
            if is_aws_access_key_id(token) {
                scan.record(&RULE_AWS, span, token);
            }
        }
        for span in runs(line, |character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
        }) {
            let token = &line[span.0..span.1];
            if is_gcp_api_key(token) {
                scan.record(&RULE_GCP, span, token);
            }
        }
        for span in azure_key_spans(line) {
            scan.record(&RULE_AZURE, span, &line[span.0..span.1]);
        }
        for span in jwt_spans(line) {
            scan.record(&RULE_JWT, span, &line[span.0..span.1]);
        }
        for span in bearer_spans(line) {
            scan.record(&RULE_BEARER, span, &line[span.0..span.1]);
        }
        if applies(&RULE_PASSWORD, file_kind) {
            for (span, value) in password_assignments(line) {
                scan.record(&RULE_PASSWORD, span, value);
            }
        }
        for span in runs(line, |character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=' | '-' | '_')
        }) {
            let token = &line[span.0..span.1];
            if is_high_entropy_token(token) {
                scan.record(&RULE_HIGH_ENTROPY, span, token);
            }
        }
        scan.hits
    }

    /// Whether `rule` reads a line of `kind`: a rule that excludes source reads
    /// configuration, environment and artifact files, and every other rule reads all
    /// three kinds.
    fn applies(rule: &SecretRule, kind: SecretFileKind) -> bool {
        !rule.excludes_source || kind != SecretFileKind::Source
    }

    /// Every run of characters `accept` accepts, as byte spans into `line`.
    fn runs(line: &str, accept: impl Fn(char) -> bool) -> Vec<(usize, usize)> {
        let mut spans = Vec::new();
        let mut start: Option<usize> = None;
        for (index, character) in line.char_indices() {
            if accept(character) {
                start.get_or_insert(index);
            } else if let Some(from) = start.take() {
                spans.push((from, index));
            }
        }
        if let Some(from) = start {
            spans.push((from, line.len()));
        }
        spans
    }

    /// The AWS key-id prefixes the rule recognizes.
    const AWS_KEY_PREFIXES: &[&str] = &[
        "AKIA", "ASIA", "AGPA", "AIDA", "AROA", "AIPA", "ANPA", "ANVA",
    ];

    fn is_aws_access_key_id(token: &str) -> bool {
        if token.len() != 20
            || !token
                .chars()
                .all(|character| character.is_ascii_uppercase() || character.is_ascii_digit())
        {
            return false;
        }
        AWS_KEY_PREFIXES
            .iter()
            .any(|prefix| token.starts_with(prefix))
            || (token.starts_with("A3T")
                && token
                    .chars()
                    .nth(3)
                    .is_some_and(|character| character.is_ascii_uppercase()))
    }

    fn is_gcp_api_key(token: &str) -> bool {
        token.len() == 39
            && token.starts_with("AIza")
            && token.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
            })
    }

    /// The spans of `AccountKey=<base64>` values on one line.
    fn azure_key_spans(line: &str) -> Vec<(usize, usize)> {
        let lower = line.to_ascii_lowercase();
        let mut spans = Vec::new();
        let mut from = 0;
        while let Some(index) = lower[from..].find("accountkey") {
            let start = from + index;
            from = start + "accountkey".len();
            let after = &line[from..];
            let trimmed = after.trim_start();
            let separator_offset = from + (after.len() - trimmed.len());
            let Some(separator) = trimmed.chars().next() else {
                continue;
            };
            if !matches!(separator, '=' | ':') {
                continue;
            }
            let rest = &trimmed[separator.len_utf8()..];
            let rest_trimmed = rest.trim_start();
            let offset =
                separator_offset + separator.len_utf8() + (rest.len() - rest_trimmed.len());
            let end = rest_trimmed
                .find(|character: char| {
                    !(character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '='))
                })
                .unwrap_or(rest_trimmed.len());
            if end >= MIN_AZURE_KEY_LENGTH {
                spans.push((offset, offset + end));
            }
        }
        spans
    }

    /// The spans of JSON Web Tokens on one line: three base64url segments of a header
    /// that decodes as a JSON object (`eyJ`).
    fn jwt_spans(line: &str) -> Vec<(usize, usize)> {
        let mut spans = Vec::new();
        let mut from = 0;
        while let Some(index) = line[from..].find("eyJ") {
            let start = from + index;
            let end = start
                + line[start..]
                    .find(|character: char| {
                        !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
                    })
                    .unwrap_or(line.len() - start);
            let token = &line[start..end];
            let parts: Vec<&str> = token.split('.').collect();
            if parts.len() == 3
                && parts.iter().all(|part| !part.is_empty())
                && token.len() >= MIN_JWT_LENGTH
            {
                spans.push((start, end));
            }
            from = end.max(start + 3);
        }
        spans
    }

    /// The spans of `Bearer <token>` values on one line.
    fn bearer_spans(line: &str) -> Vec<(usize, usize)> {
        let lower = line.to_ascii_lowercase();
        let mut spans = Vec::new();
        let mut from = 0;
        while let Some(index) = lower[from..].find("bearer") {
            let start = from + index;
            from = start + "bearer".len();
            if lower[..start]
                .chars()
                .next_back()
                .is_some_and(|character| character.is_ascii_alphanumeric())
            {
                continue;
            }
            let after = &line[from..];
            let trimmed = after.trim_start();
            if trimmed.len() == after.len() {
                continue;
            }
            let offset = from + (after.len() - trimmed.len());
            let end = trimmed
                .find(|character: char| {
                    !(character.is_ascii_alphanumeric()
                        || matches!(character, '-' | '.' | '_' | '~' | '+' | '/'))
                })
                .unwrap_or(trimmed.len());
            if end >= MIN_BEARER_LENGTH {
                spans.push((offset, offset + end));
            }
            from = (offset + end).max(from);
        }
        spans
    }

    /// The key names an assignment rule reads, lowercased.
    const PASSWORD_KEYS: &[&str] = &[
        "password",
        "passwd",
        "passphrase",
        "pwd",
        "secret",
        "client_secret",
        "secret_key",
        "api_key",
        "apikey",
        "access_key",
        "access_key_id",
        "private_key",
        "auth_token",
        "token",
        "credential",
        "credentials",
    ];

    /// The values that are words about a credential rather than one.
    const PLACEHOLDERS: &[&str] = &[
        "changeme",
        "change-me",
        "change_me",
        "password",
        "passwd",
        "secret",
        "example",
        "sample",
        "placeholder",
        "redacted",
        "dummy",
        "xxxxxxxx",
        "********",
        "null",
        "none",
        "true",
        "false",
        "undefined",
        "bearer",
        "basic",
        "token",
    ];

    /// The byte offset and the character of the `=` or `:` that assigns the key name
    /// ending at `from`, or `None` when the name is not followed by one.
    ///
    /// A quoted name closes before the separator, as a JSON document writes it
    /// (`"password": "value"`), and whitespace may sit on either side of both, so all
    /// of that is skipped before the separator is read.
    fn assignment_separator(line: &str, from: usize) -> Option<(usize, char)> {
        let mut rest = &line[from..];
        let mut offset = from;
        loop {
            let trimmed = rest.trim_start();
            offset += rest.len() - trimmed.len();
            rest = trimmed;
            let Some(quoted) = rest.strip_prefix('"') else {
                break;
            };
            offset += 1;
            rest = quoted;
        }
        let separator = rest.chars().next()?;
        matches!(separator, '=' | ':').then_some((offset, separator))
    }

    /// The `key = value` assignments on one line, as the value's span and its text.
    fn password_assignments(line: &str) -> Vec<((usize, usize), &str)> {
        let lower = line.to_ascii_lowercase();
        let mut found = Vec::new();
        for key in PASSWORD_KEYS {
            let mut from = 0;
            while let Some(index) = lower[from..].find(key) {
                let start = from + index;
                from = start + key.len();
                // An underscore may precede the key: an environment variable is named
                // `DB_PASSWORD`, not `db password`.
                if lower[..start]
                    .chars()
                    .next_back()
                    .is_some_and(|character| character.is_ascii_alphanumeric())
                {
                    continue;
                }
                let Some((separator_offset, separator)) = assignment_separator(line, from) else {
                    continue;
                };
                let rest = &line[separator_offset + separator.len_utf8()..];
                let rest_trimmed = rest.trim_start();
                let offset =
                    separator_offset + separator.len_utf8() + (rest.len() - rest_trimmed.len());
                let Some(first) = rest_trimmed.chars().next() else {
                    continue;
                };
                let (value, span) = if first == '"' || first == '\'' {
                    let inner = &rest_trimmed[first.len_utf8()..];
                    let Some(end) = inner.find(first) else {
                        continue;
                    };
                    (
                        &inner[..end],
                        (offset + first.len_utf8(), offset + first.len_utf8() + end),
                    )
                } else {
                    let end = rest_trimmed
                        .find(|character: char| {
                            character.is_whitespace()
                                || matches!(character, ',' | ';' | '#' | '"' | '\'')
                        })
                        .unwrap_or(rest_trimmed.len());
                    (&rest_trimmed[..end], (offset, offset + end))
                };
                if looks_like_literal(value) {
                    found.push((span, value));
                }
            }
        }
        found
    }

    /// Whether a value looks like a credential rather than a reference or a word.
    fn looks_like_literal(value: &str) -> bool {
        let length = value.chars().count();
        if length < MIN_ASSIGNED_LENGTH || is_placeholder(value) {
            return false;
        }
        let has_digit = value.chars().any(|character| character.is_ascii_digit());
        let has_symbol = value
            .chars()
            .any(|character| !character.is_ascii_alphanumeric());
        has_digit || has_symbol || length >= 16
    }

    fn is_placeholder(value: &str) -> bool {
        let lower = value.to_ascii_lowercase();
        if PLACEHOLDERS.contains(&lower.as_str()) {
            return true;
        }
        // A value that names another value is a reference, not a credential.
        value.contains('$') || value.contains('{') || value.contains('<') || value.contains('>')
    }

    fn is_high_entropy_token(token: &str) -> bool {
        let length = token.chars().count();
        length >= MIN_HIGH_ENTROPY_LENGTH
            && entropy(token) >= MIN_HIGH_ENTROPY_BITS
            && token.chars().any(|character| character.is_ascii_digit())
            && token
                .chars()
                .any(|character| character.is_ascii_alphabetic())
    }

    /// Shannon entropy of `value`, in bits per character.
    fn entropy(value: &str) -> f64 {
        let mut counts: std::collections::BTreeMap<char, usize> = std::collections::BTreeMap::new();
        for character in value.chars() {
            *counts.entry(character).or_insert(0) += 1;
        }
        let total = value.chars().count() as f64;
        counts
            .values()
            .map(|&count| {
                let share = count as f64 / total;
                -share * share.log2()
            })
            .sum()
    }

    /// The description between `-----BEGIN `/`-----END ` and the closing dashes.
    ///
    /// Every line of that shape is a PEM boundary whatever it names, which is what lets
    /// a header see that its search for a footer ended at another key's line.
    fn pem_boundary(line: &str, edge: &str) -> Option<String> {
        let trimmed = line.trim().to_ascii_uppercase();
        let label = trimmed
            .strip_prefix(&format!("-----{edge} "))?
            .strip_suffix("-----")?
            .trim();
        (!label.is_empty()).then(|| label.to_owned())
    }

    /// The key description between `BEGIN `/`END ` and the closing dashes.
    ///
    /// The description is what a `BEGIN` and its `END` line have to agree on, so a
    /// header closed by another kind of key is not that header's block.
    fn private_key_label(line: &str, edge: &str) -> Option<String> {
        pem_boundary(line, edge).filter(|label| label.contains("PRIVATE KEY"))
    }

    /// SHA-256 of `bytes`.
    ///
    /// The digest is implemented here rather than added as a dependency: the mask needs
    /// one fixed, one-way function and the workspace ships none (D3, no new crate).
    fn sha256(bytes: &[u8]) -> [u8; 32] {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut state: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut message = bytes.to_vec();
        let bit_length = (bytes.len() as u64) * 8;
        message.push(0x80);
        while message.len() % 64 != 56 {
            message.push(0);
        }
        message.extend_from_slice(&bit_length.to_be_bytes());
        for chunk in message.chunks(64) {
            let mut words = [0u32; 64];
            for (index, word) in chunk.chunks(4).enumerate() {
                words[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
            }
            for index in 16..64 {
                let s0 = words[index - 15].rotate_right(7)
                    ^ words[index - 15].rotate_right(18)
                    ^ (words[index - 15] >> 3);
                let s1 = words[index - 2].rotate_right(17)
                    ^ words[index - 2].rotate_right(19)
                    ^ (words[index - 2] >> 10);
                words[index] = words[index - 16]
                    .wrapping_add(s0)
                    .wrapping_add(words[index - 7])
                    .wrapping_add(s1);
            }
            let mut working = state;
            for index in 0..64 {
                let s1 = working[4].rotate_right(6)
                    ^ working[4].rotate_right(11)
                    ^ working[4].rotate_right(25);
                let choice = (working[4] & working[5]) ^ (!working[4] & working[6]);
                let temp1 = working[7]
                    .wrapping_add(s1)
                    .wrapping_add(choice)
                    .wrapping_add(K[index])
                    .wrapping_add(words[index]);
                let s0 = working[0].rotate_right(2)
                    ^ working[0].rotate_right(13)
                    ^ working[0].rotate_right(22);
                let majority = (working[0] & working[1])
                    ^ (working[0] & working[2])
                    ^ (working[1] & working[2]);
                let temp2 = s0.wrapping_add(majority);
                working[7] = working[6];
                working[6] = working[5];
                working[5] = working[4];
                working[4] = working[3].wrapping_add(temp1);
                working[3] = working[2];
                working[2] = working[1];
                working[1] = working[0];
                working[0] = temp1.wrapping_add(temp2);
            }
            for (index, word) in working.iter().enumerate() {
                state[index] = state[index].wrapping_add(*word);
            }
        }
        let mut digest = [0u8; 32];
        for (index, word) in state.iter().enumerate() {
            digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }
}

/// The dependencies module of FR-15 (S6): the manifests and lockfiles one committed
/// change touches, read against an advisory cache the engine owns.
///
/// **What it reads, and what it deliberately does not.** Two ecosystems, both by exact
/// file name at any depth of the committed tree:
///
/// - `cargo` — `Cargo.toml` (manifest) and `Cargo.lock` (lockfile);
/// - `npm` — `package.json` (manifest) and `package-lock.json` (lockfile), the
///   JavaScript ecosystem the corpus this project reviews is written in.
///
/// A lockfile is parsed for the packages it resolved and the line its entry names each
/// one on:
///
/// - `Cargo.lock` — every `[[package]]` block's `name = "…"` and `version = "…"`, over
///   the block's lines. The file is read by this one shape, not by a TOML parser, so a
///   lockfile written by hand in another layout yields fewer packages and never a wrong
///   one.
/// - `package-lock.json` — lockfile versions two and three by their `packages` object,
///   where an entry is read only when its key names `node_modules/…` (the last such
///   segment is the package name, so a nested install is its own package) and its
///   object carries a string `version`; and lockfile version one by walking its
///   `dependencies` tree, one object per level. A workspace or `link` path names a
///   local package rather than an installed version, so it is not read.
///
/// A manifest is read for one fact: that the change moved dependency declarations. It
/// is never parsed for a version, because what it names is a *requirement* — Cargo's
/// `"1.2.3"` means `^1.2.3` and npm's `"^1.2.3"` is a range — and treating a
/// requirement as a resolved version would both miss hits and invent them. Everything
/// else is deliberately not read: no transitive resolution, no range or wildcard
/// interpretation, no `[patch]`/`[replace]`/git/path dependency, no alternative
/// lockfile format (`yarn.lock`, `pnpm-lock.yaml`, `npm-shrinkwrap.json`), no workspace
/// or feature resolution, and no manifest that is not one of the four names above.
///
/// **The advisory cache** is a JSON document the engine owns at
/// `<git-common-dir>/reviewgraph/advisories.json` — the store directory beside the
/// database ([`dependencies::cache_path`]). Refreshing it is a documented manual step:
/// the engine makes no network call and starts no project tooling (D6), so an advisory
/// database update is a person replacing this file.
///
/// ```json
/// {
///   "fetched_at": "2024-05-01",
///   "advisories": [
///     {
///       "ecosystem": "cargo",
///       "package": "openssl",
///       "id": "RUSTSEC-2023-0071",
///       "severity": "medium",
///       "published": "2023-11-01",
///       "affected": ["0.10.55", "0.10.56"]
///     }
///   ]
/// }
/// ```
///
/// - `fetched_at` — the UTC date the cache was filled, `YYYY-MM-DD`, and required.
/// - `ecosystem` — exactly `cargo` or `npm`; an entry naming another ecosystem is
///   refused rather than read as one of the two (S6, D6).
/// - `package`, `id`, `published` — non-empty strings; `id` is the advisory's own
///   identifier (`RUSTSEC-…`, `GHSA-…`, `CVE-…`), stored and reported as written.
/// - `severity` — one of [`dependencies::SEVERITIES`]: `critical`, `high`, `medium`,
///   `low`.
/// - `affected` — a non-empty list of versions.
///
/// **The lookup rule** is exact, on three keys at once: an advisory matches a locked
/// package when the ecosystem, the package name and the version are each equal by
/// string. Exact version equality is the rule the engine ships because it is the one it
/// can state exactly: semver ranges are not interpreted, and an `affected` entry that is
/// not a plain version (it holds a space, `<`, `>`, `=`, `^`, `~`, `*`, `,` or `|`)
/// matches nothing and is *counted*
/// ([`dependencies::AdvisoryCache::uninterpreted_versions`]) so a run that could not
/// interpret part of its cache says so instead of passing silently.
///
/// **Freshness** is the cache's own `fetched_at`, compared with today's UTC date against
/// [`dependencies::MAX_AGE_DAYS`] (thirty days by default, inclusive). The file's
/// modification time is deliberately not the clock: it says when the file last changed
/// — a copy, an archive restore or a checkout rewrites it — while `fetched_at` is the
/// cache's own statement about the data inside it, and it travels with the file. A cache
/// that is absent, or older than the limit, is [`ModuleStatus::Stale`]: absent coverage
/// is never a silent pass (S6), and neither is coverage from a snapshot the engine no
/// longer trusts.
pub mod dependencies {
    use std::collections::BTreeSet;
    use std::fmt;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::Error;
    use crate::git::{DeltaChange, read_commit_delta, read_committed_files};
    use crate::native::ModuleRead;
    use crate::paths::PathKind;

    /// The version of the rule set this module consults.
    ///
    /// It is the module's own version ([`super::ModuleDefinition::version`]), and it
    /// covers everything that decides a judgement: the two ecosystems and the four file
    /// names in [`DependencyFile`], the shapes [`lockfile_packages`] reads, the cache
    /// schema, the exact lookup rule and the freshness limit. Any of those changing is
    /// a version move, so a judgement made under the earlier set is stale (D7). It moved
    /// to two when the analyzer shipped, and to three when the readers it consults
    /// stopped guessing: the Cargo reader reads a package block only between
    /// `[[package]]` markers and refuses a field it cannot decode exactly, both readers
    /// refuse a key stated twice and a value nested past
    /// [`MAX_NESTING_DEPTH`], and a lockfile either reader cannot understand is reported
    /// as unreadable instead of as a change with nothing to check. Every one of those
    /// decides a judgement, so an earlier one describes less than what this build reads.
    pub const RULE_SET_VERSION: u32 = 3;

    /// The file name of the advisory cache inside the store directory.
    pub const CACHE_FILE: &str = "advisories.json";

    /// How many days a cache may age before the module reports `stale`.
    ///
    /// Thirty days: long enough that a person refreshes it monthly, short enough that a
    /// forgotten cache is visible within a review cycle. A cache fetched exactly this
    /// many days ago is still read.
    pub const MAX_AGE_DAYS: i64 = 30;

    /// The severities the cache may state, worst first.
    pub const SEVERITIES: &[&str] = &["critical", "high", "medium", "low"];

    /// How deeply a value in a cache or a lockfile may nest.
    ///
    /// Sixty-four levels, the document root counted as one: real JSON nests a handful
    /// of levels (an advisory's `affected` list inside an entry inside the document is
    /// three), and a document that nests far deeper than that is describing no lockfile
    /// or cache this build reads. The reader recurses once per level, so the limit is
    /// what keeps a hostile document from exhausting the stack: past it the reader
    /// refuses the document with the limit named, and the module reports a read failure
    /// instead of the process aborting.
    pub const MAX_NESTING_DEPTH: usize = 64;

    /// The advisory cache path inside one store directory, existing or not.
    ///
    /// The caller supplies the store directory the store itself uses, so the cache lives
    /// beside the database instead of this module owning a second idea of where the store
    /// is.
    pub fn cache_path(store_directory: &Path) -> PathBuf {
        store_directory.join(CACHE_FILE)
    }

    /// One ecosystem whose manifests and lockfiles this module reads.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum Ecosystem {
        /// Rust: `Cargo.toml` and `Cargo.lock`.
        Cargo,
        /// JavaScript: `package.json` and `package-lock.json`.
        Npm,
    }

    impl Ecosystem {
        /// Every ecosystem this build reads.
        pub const ALL: [Ecosystem; 2] = [Ecosystem::Cargo, Ecosystem::Npm];

        /// The key the cache schema and a report spell this ecosystem with.
        pub const fn name(self) -> &'static str {
            match self {
                Ecosystem::Cargo => "cargo",
                Ecosystem::Npm => "npm",
            }
        }

        /// The ecosystem `name` spells, or `None` when it names none.
        pub fn parse(name: &str) -> Option<Ecosystem> {
            Ecosystem::ALL
                .into_iter()
                .find(|ecosystem| ecosystem.name() == name)
        }
    }

    /// One manifest or lockfile this module reads.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum DependencyFile {
        /// `Cargo.toml`: the declared requirements, which name no resolved version.
        CargoManifest,
        /// `Cargo.lock`: the resolved packages.
        CargoLock,
        /// `package.json`: the declared requirements.
        NpmManifest,
        /// `package-lock.json`: the resolved packages.
        NpmLock,
    }

    impl DependencyFile {
        /// Every file this module reads, in reporting order.
        pub const ALL: [DependencyFile; 4] = [
            DependencyFile::CargoManifest,
            DependencyFile::CargoLock,
            DependencyFile::NpmManifest,
            DependencyFile::NpmLock,
        ];

        /// The exact file name, which is how a path is recognized.
        pub const fn name(self) -> &'static str {
            match self {
                DependencyFile::CargoManifest => "Cargo.toml",
                DependencyFile::CargoLock => "Cargo.lock",
                DependencyFile::NpmManifest => "package.json",
                DependencyFile::NpmLock => "package-lock.json",
            }
        }

        /// The ecosystem this file belongs to.
        pub const fn ecosystem(self) -> Ecosystem {
            match self {
                DependencyFile::CargoManifest | DependencyFile::CargoLock => Ecosystem::Cargo,
                DependencyFile::NpmManifest | DependencyFile::NpmLock => Ecosystem::Npm,
            }
        }

        /// Whether this file names resolved versions, or only requirements.
        pub const fn is_lockfile(self) -> bool {
            matches!(self, DependencyFile::CargoLock | DependencyFile::NpmLock)
        }

        /// The class of file this is, as a judgement's dependency names it.
        ///
        /// All four are configuration paths by the repository's one classifier, so this
        /// is the read the module declares and the reason a manifest or a lockfile that
        /// moves stales its judgement (D7).
        pub const fn read(self) -> ModuleRead {
            ModuleRead::Kind(PathKind::Configuration)
        }
    }

    /// The file classes this module reads, declared once for the registry.
    ///
    /// It is one class because the repository's classifier reads all four files as
    /// configuration, so a manifest that moves and a lockfile that moves are one kind of
    /// change for the judgement's dependencies ([`DependencyFile::read`]).
    pub const READS: &[ModuleRead] = &[ModuleRead::Kind(PathKind::Configuration)];

    /// The dependency file `path` is, or `None` when it is not one of the four names.
    ///
    /// The match is on the exact base name, case-sensitively: a Git path is
    /// case-sensitive, and `cargo.lock` is not the file Cargo writes.
    pub fn file_of(path: &str) -> Option<DependencyFile> {
        let name = path.rsplit('/').next().unwrap_or(path);
        DependencyFile::ALL
            .into_iter()
            .find(|file| file.name() == name)
    }

    /// One package a lockfile resolved.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct LockedPackage {
        /// The ecosystem whose lockfile named it.
        pub ecosystem: Ecosystem,
        /// The package name, as the lockfile writes it.
        pub name: String,
        /// The resolved version, exactly as the lockfile writes it.
        pub version: String,
        /// Repository-relative path of the lockfile.
        pub path: String,
        /// The line the lockfile names the package on, 1-based.
        pub line_start: usize,
        /// The line the lockfile names its version on, 1-based.
        pub line_end: usize,
    }

    /// The packages `text` resolves as `file`, or `None` when it is a manifest or a
    /// lockfile this build cannot read.
    ///
    /// A lockfile in neither documented shape parses to an error rather than to an
    /// empty list: the store reports that path as one it cannot read, and never as a
    /// change with nothing to check. [`scan_change`] states which shapes are "no
    /// lockfile to read" and which are "a lockfile this build does not understand".
    pub fn lockfile_packages(file: DependencyFile, text: &str) -> Option<Vec<LockedPackage>> {
        let ecosystem = file.ecosystem();
        let mut packages = match file {
            DependencyFile::CargoManifest | DependencyFile::NpmManifest => return None,
            DependencyFile::CargoLock => cargo_packages(text, "", ecosystem).ok()?,
            DependencyFile::NpmLock => npm_packages(text, "", ecosystem).ok()?,
        };
        sort_packages(&mut packages);
        Some(packages)
    }

    /// Order packages by the lockfile and line that name them, so a run reports them
    /// in the order a reader reads the change.
    fn sort_packages(packages: &mut [LockedPackage]) {
        packages.sort_by(|left, right| {
            (
                &left.path,
                left.line_start,
                left.ecosystem,
                &left.name,
                &left.version,
            )
                .cmp(&(
                    &right.path,
                    right.line_start,
                    right.ecosystem,
                    &right.name,
                    &right.version,
                ))
        });
    }

    /// One advisory entry the cache holds.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Advisory {
        /// The ecosystem this advisory is about.
        pub ecosystem: Ecosystem,
        /// The package name, matched exactly.
        pub package: String,
        /// The advisory's own identifier, as its database writes it.
        pub id: String,
        /// One of [`SEVERITIES`].
        pub severity: String,
        /// The date the advisory was published, as the cache writes it.
        pub published: String,
        /// The versions it affects, matched exactly.
        pub affected: Vec<String>,
    }

    /// The advisory cache as one revision of the document holds it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AdvisoryCache {
        /// The UTC date the cache was filled, `YYYY-MM-DD`.
        pub fetched_at: String,
        /// The advisories the cache holds, in document order.
        pub advisories: Vec<Advisory>,
    }

    impl AdvisoryCache {
        /// Read one cache document, refusing a shape this build does not understand.
        ///
        /// The refusal is the statement a `failed` result quotes: it names the field
        /// and the value, and a cache read this way is never a cache read as empty.
        pub fn parse(text: &str) -> Result<AdvisoryCache, String> {
            let root = json::parse(text)?;
            let fetched_at = field(&root, "fetched_at", "")?;
            if day_number(&fetched_at).is_none() {
                return Err(not_a_date(&fetched_at));
            }
            let entries = root
                .member("advisories")
                .and_then(json::Node::as_array)
                .ok_or_else(|| "`advisories` is a required list of entries".to_owned())?;
            let mut advisories = Vec::with_capacity(entries.len());
            for (index, entry) in entries.iter().enumerate() {
                let at = format!("advisories[{index}]");
                let ecosystem_name = field(entry, "ecosystem", &at)?;
                let package = field(entry, "package", &at)?;
                let id = field(entry, "id", &at)?;
                let severity = field(entry, "severity", &at)?;
                let published = field(entry, "published", &at)?;
                let ecosystem = Ecosystem::parse(&ecosystem_name).ok_or_else(|| {
                    format!(
                        "`{at}.ecosystem` is `{ecosystem_name}`, which is no ecosystem this build reads: it reads {}",
                        Ecosystem::ALL
                            .iter()
                            .map(|ecosystem| format!("`{}`", ecosystem.name()))
                            .collect::<Vec<_>>()
                            .join(" and ")
                    )
                })?;
                if !SEVERITIES.contains(&severity.as_str()) {
                    return Err(format!(
                        "`{at}.severity` is `{severity}`, which is none of {}",
                        SEVERITIES.join(", ")
                    ));
                }
                let affected = entry
                    .member("affected")
                    .and_then(json::Node::as_array)
                    .ok_or_else(|| format!("`{at}.affected` is a required list of versions"))?;
                let mut versions = Vec::with_capacity(affected.len());
                for version in affected {
                    let Some(version) = version.as_str() else {
                        return Err(format!(
                            "`{at}.affected` holds an entry that is not a version string"
                        ));
                    };
                    if version.trim().is_empty() {
                        return Err(format!("`{at}.affected` holds an empty version"));
                    }
                    versions.push(version.to_owned());
                }
                if versions.is_empty() {
                    return Err(format!("`{at}.affected` names no version"));
                }
                advisories.push(Advisory {
                    ecosystem,
                    package,
                    id,
                    severity,
                    published,
                    affected: versions,
                });
            }
            Ok(AdvisoryCache {
                fetched_at,
                advisories,
            })
        }

        /// Every hit the cache holds for `packages`, in package order.
        ///
        /// The lookup is exact on all three keys — ecosystem, package and version — so
        /// an advisory for one ecosystem never matches a package of the same name in the
        /// other, and a version the cache does not name is not a hit.
        pub fn hits(&self, packages: &[LockedPackage]) -> Vec<AdvisoryHit> {
            let mut hits = Vec::new();
            let mut seen = BTreeSet::new();
            for package in packages {
                for advisory in &self.advisories {
                    if advisory.ecosystem != package.ecosystem
                        || advisory.package != package.name
                        || !advisory
                            .affected
                            .iter()
                            .any(|version| version == &package.version && is_exact_version(version))
                    {
                        continue;
                    }
                    let hit = AdvisoryHit {
                        ecosystem: package.ecosystem,
                        package: package.name.clone(),
                        version: package.version.clone(),
                        advisory: advisory.id.clone(),
                        severity: advisory.severity.clone(),
                        published: advisory.published.clone(),
                        path: package.path.clone(),
                        line_start: package.line_start,
                        line_end: package.line_end,
                    };
                    if seen.insert(hit.deduplication_key()) {
                        hits.push(hit);
                    }
                }
            }
            hits
        }

        /// How many `affected` entries are not versions this build can match.
        ///
        /// A range is counted rather than interpreted, so a run whose cache holds one
        /// states that part of its cache went unread instead of passing silently.
        pub fn uninterpreted_versions(&self) -> usize {
            self.advisories
                .iter()
                .flat_map(|advisory| advisory.affected.iter())
                .filter(|version| !is_exact_version(version))
                .count()
        }
    }

    /// Whether `text` is a version this build matches exactly.
    ///
    /// A version is letters, digits, `.`, `-`, `+` and `_`; anything else is a range, a
    /// wildcard or prose, and is deliberately not interpreted.
    fn is_exact_version(text: &str) -> bool {
        !text.is_empty()
            && text
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_alphanumeric())
            && text.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '+' | '_')
            })
    }

    /// One advisory that matches one locked package at one place in one lockfile.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AdvisoryHit {
        /// The ecosystem whose lockfile named the package.
        pub ecosystem: Ecosystem,
        /// The package name.
        pub package: String,
        /// The resolved version the advisory affects.
        pub version: String,
        /// The advisory's own identifier.
        pub advisory: String,
        /// How bad the advisory is.
        pub severity: String,
        /// The date the advisory was published.
        pub published: String,
        /// Repository-relative path of the lockfile.
        pub path: String,
        /// First line of the range the lockfile names the package over, 1-based.
        pub line_start: usize,
        /// Last line of that range, 1-based.
        pub line_end: usize,
    }

    impl AdvisoryHit {
        /// The short identity a report shows: the package and the version it resolved.
        pub fn identifier(&self) -> String {
            format!("{}@{}", self.package, self.version)
        }

        /// The key the store deduplicates this finding by within one candidate.
        ///
        /// It binds the advisory, the ecosystem, the package and version, the lockfile
        /// and the line range, so a rescan at the same commit names the same finding and
        /// an upgrade that moves the version or its line is a new one. It opens with
        /// [`super::native_key_prefix`], which is what attributes the finding to this
        /// module.
        pub fn deduplication_key(&self) -> String {
            format!(
                "{}{}:{}:{}:{}:{}-{}",
                super::native_key_prefix(super::ModuleId::Dependencies),
                self.advisory,
                self.ecosystem.name(),
                self.identifier(),
                self.path,
                self.line_start,
                self.line_end
            )
        }

        /// The short title a report shows: the advisory, the package and the place.
        pub fn title(&self) -> String {
            format!(
                "{}: {}: {}:{}",
                self.advisory,
                self.identifier(),
                self.path,
                self.line_start
            )
        }

        /// The stored detail: provenance, advisory, package, place and dimensions.
        ///
        /// It states the rule set the hit was made under, so a reader can tell which
        /// version of the reader and the lookup rule produced it.
        pub fn detail(&self, module_version: u32) -> String {
            format!(
                "origin: native\n\
                 module: dependencies version {module_version}\n\
                 rule_set: {RULE_SET_VERSION}\n\
                 ecosystem: {}\n\
                 package: {}\n\
                 version: {}\n\
                 advisory: {}\n\
                 severity: {}\n\
                 published: {}\n\
                 path: {}\n\
                 lines: {}-{}",
                self.ecosystem.name(),
                self.package,
                self.version,
                self.advisory,
                self.severity,
                self.published,
                self.path,
                self.line_start,
                self.line_end,
            )
        }
    }

    /// What one read of the advisory cache found.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum CacheState {
        /// The cache is present and within [`MAX_AGE_DAYS`].
        Fresh(AdvisoryCache),
        /// No cache file is at the path the engine looked for.
        Absent {
            /// The path that was looked for.
            path: PathBuf,
        },
        /// The cache is present and older than [`MAX_AGE_DAYS`].
        Aged {
            /// The path that was read.
            path: PathBuf,
            /// The date the cache says it was filled.
            fetched_at: String,
            /// How many days ago that was, by the current UTC date.
            age_days: i64,
        },
    }

    /// Why the cache could not be read at all.
    ///
    /// A failure is the one real read error the module reports as
    /// [`super::ModuleStatus::Failed`]: the file is there but this build cannot read it
    /// as a cache. An absent file is [`CacheState::Absent`], never a failure.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CacheFailure {
        /// The path that could not be read.
        pub path: String,
        /// What stopped the read, quoted for the report.
        pub detail: String,
    }

    impl fmt::Display for CacheFailure {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(
                formatter,
                "the advisory cache at {} could not be read: {}",
                self.path, self.detail
            )
        }
    }

    /// Read the advisory cache at `path` as of the UTC day number `today`.
    ///
    /// The day number is passed in rather than read here, so the freshness rule is a
    /// function of its inputs and a test states both sides of the limit exactly.
    pub fn consult(path: &Path, today: i64) -> Result<CacheState, CacheFailure> {
        let failure = |detail: String| CacheFailure {
            path: path.display().to_string(),
            detail,
        };
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CacheState::Absent {
                    path: path.to_path_buf(),
                });
            }
            Err(error) => return Err(failure(format!("the file could not be read: {error}"))),
        };
        let text = String::from_utf8(bytes)
            .map_err(|_| failure("the file is not UTF-8 text".to_owned()))?;
        let cache = AdvisoryCache::parse(&text).map_err(failure)?;
        let fetched =
            day_number(&cache.fetched_at).ok_or_else(|| failure(not_a_date(&cache.fetched_at)))?;
        let age_days = today - fetched;
        if age_days > MAX_AGE_DAYS {
            return Ok(CacheState::Aged {
                path: path.to_path_buf(),
                fetched_at: cache.fetched_at.clone(),
                age_days,
            });
        }
        Ok(CacheState::Fresh(cache))
    }

    /// Days since the Unix epoch for `at`, in UTC.
    pub fn utc_day_number(at: SystemTime) -> i64 {
        match at.duration_since(UNIX_EPOCH) {
            Ok(elapsed) => (elapsed.as_secs() / 86_400) as i64,
            Err(before) => -(before.duration().as_secs().div_ceil(86_400) as i64),
        }
    }

    /// The `YYYY-MM-DD` text of a day number since the Unix epoch, in UTC.
    pub fn day_text(day: i64) -> String {
        let (year, month, date) = civil_from_days(day);
        format!("{year:04}-{month:02}-{date:02}")
    }

    /// The refusal a `fetched_at` that names no calendar day is quoted with.
    fn not_a_date(text: &str) -> String {
        format!(
            "`fetched_at` is `{text}`, which is not a day of the calendar: \
             the schema writes a real day as `YYYY-MM-DD`"
        )
    }

    /// The day number `YYYY-MM-DD` names, or `None` when it names no date.
    ///
    /// A day the month does not have names no date, so the civil date the fields
    /// spell is converted back and has to be the same date: `2026-02-30` and
    /// `2026-11-31` are refused while `2024-02-29` — a leap year's February — is a
    /// day. Nothing here is a month table, so no month length is restated.
    fn day_number(text: &str) -> Option<i64> {
        let bytes = text.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        let number = |range: std::ops::Range<usize>| -> Option<i64> {
            let slice = std::str::from_utf8(&bytes[range]).ok()?;
            if !slice.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            slice.parse().ok()
        };
        let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        let days = days_from_civil(year, month as u32, day as u32);
        if civil_from_days(days) != (year, month as u32, day as u32) {
            return None;
        }
        Some(days)
    }

    /// Days since the Unix epoch to a civil date, without a date library.
    fn civil_from_days(days: i64) -> (i64, u32, u32) {
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let day_of_era = z - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let year = year_of_era + era * 400;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_position = (5 * day_of_year + 2) / 153;
        let day = (day_of_year - (153 * month_position + 2) / 5 + 1) as u32;
        let month = if month_position < 10 {
            month_position + 3
        } else {
            month_position - 9
        } as u32;
        (year + i64::from(month <= 2), month, day)
    }

    /// A civil date to days since the Unix epoch, without a date library.
    fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
        let year = year - i64::from(month <= 2);
        let era = if year >= 0 { year } else { year - 399 } / 400;
        let year_of_era = year - era * 400;
        let month = i64::from(month);
        let day_of_year =
            (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        era * 146_097 + day_of_era - 719_468
    }

    /// One manifest or lockfile the change touched, and what it is.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DependencyFileRead {
        /// Repository-relative path.
        pub path: String,
        /// Which of the four files it is.
        pub file: DependencyFile,
    }

    /// What one committed change holds for the dependencies module.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DependencyScan {
        commit: String,
        files: Vec<DependencyFileRead>,
        unreadable: Vec<String>,
        packages: Vec<LockedPackage>,
    }

    impl DependencyScan {
        /// The full object id of the commit the scan read.
        pub fn commit(&self) -> &str {
            &self.commit
        }

        /// The files the scan read, in path order.
        pub fn files(&self) -> &[DependencyFileRead] {
            &self.files
        }

        /// The packages the change's lockfiles resolved, in path and line order.
        pub fn packages(&self) -> &[LockedPackage] {
            &self.packages
        }

        /// The dependency paths the commit carries no readable text for.
        pub fn unreadable(&self) -> &[String] {
            &self.unreadable
        }

        /// How many manifests the change touched.
        pub fn manifest_count(&self) -> usize {
            self.files
                .iter()
                .filter(|file| !file.file.is_lockfile())
                .count()
        }

        /// How many lockfiles the change touched.
        pub fn lockfile_count(&self) -> usize {
            self.files
                .iter()
                .filter(|file| file.file.is_lockfile())
                .count()
        }

        /// Whether the change resolved a version this module could check.
        ///
        /// A manifest names requirements, never a resolved version, so a change that
        /// only moved manifests cannot answer for a version at all.
        pub fn has_lockfile(&self) -> bool {
            self.lockfile_count() > 0
        }

        /// The reason a completed run states: what it read, what it checked, what it
        /// found, and each shape of gap it left.
        pub fn summary(&self, report: &AdvisoryReport) -> String {
            let mut summary = format!(
                "read {} manifest(s) and {} lockfile(s): checked {} resolved package(s) against {} advisory entr{} fetched on {}: {} advisory hit(s), {} new",
                self.manifest_count(),
                self.lockfile_count(),
                self.packages.len(),
                report.cache_entries,
                if report.cache_entries == 1 {
                    "y"
                } else {
                    "ies"
                },
                report.fetched_at,
                report.hits,
                report.new_findings,
            );
            if report.uninterpreted_versions > 0 {
                summary.push_str(&format!(
                    "; {} affected-version entr{} {} a range this build does not interpret, so {} matched nothing",
                    report.uninterpreted_versions,
                    if report.uninterpreted_versions == 1 {
                        "y"
                    } else {
                        "ies"
                    },
                    if report.uninterpreted_versions == 1 {
                        "is"
                    } else {
                        "are"
                    },
                    if report.uninterpreted_versions == 1 {
                        "it"
                    } else {
                        "they"
                    },
                ));
            }
            if !self.unreadable.is_empty() {
                summary.push_str(&format!(
                    "; {} of the change's dependency path(s) carry no readable text: {}",
                    self.unreadable.len(),
                    self.unreadable.join(", ")
                ));
            }
            summary
        }

        /// The reason an `unsupported` run states: why no resolved version could be
        /// checked.
        ///
        /// A module that needs a file the commit does not carry is `unsupported`, never
        /// `failed` (D4), so this states every shape of "nothing to check": no dependency
        /// path at all, dependency paths whose text is unreadable, and a manifest with no
        /// lockfile beside it.
        pub fn unsupported_reason(&self) -> String {
            let reads = DependencyFile::ALL
                .iter()
                .map(|file| format!("`{}` ({})", file.name(), file.ecosystem().name()))
                .collect::<Vec<_>>()
                .join(", ");
            if self.files.is_empty() && !self.unreadable.is_empty() {
                return format!(
                    "the pinned commit carries no readable text at the change's dependency paths: {}; this module reads {reads}",
                    self.unreadable.join(", ")
                );
            }
            if !self.files.is_empty() && !self.has_lockfile() {
                return format!(
                    "the change moves {} manifest(s) but no lockfile this module reads, so it names no resolved version; this module reads {reads}, and only `Cargo.lock` and `package-lock.json` name a version it can check",
                    self.manifest_count()
                );
            }
            format!(
                "the change adds or changes no dependency manifest or lockfile: this module reads {reads} and the delta holds none"
            )
        }
    }

    /// What one completed run checked and found, for the reason it states.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AdvisoryReport {
        /// The `fetched_at` of the cache the run read.
        pub fetched_at: String,
        /// How many advisory entries the cache held.
        pub cache_entries: usize,
        /// How many `affected` entries the run could not interpret.
        pub uninterpreted_versions: usize,
        /// How many advisories matched a locked package.
        pub hits: usize,
        /// How many of those the store did not already hold.
        pub new_findings: usize,
    }

    /// Scan the dependency files one committed change added or modified, at `head`.
    ///
    /// The change is the committed delta of `base..head` — never worktree state — and
    /// the text comes from [`read_committed_files`], the committed-tree reader. A path
    /// the change deleted is not read, and a renamed path is read at its head path for
    /// the reason the secrets scan reads it there. A Git failure is an error: that is
    /// the one real failure the module can hit.
    ///
    /// **What is "no lockfile to read" and what is "a lockfile this build does not
    /// understand"**, because the two are different statements and neither is a pass:
    ///
    /// - *No lockfile to read*: the change moves no dependency file at all, or moves a
    ///   manifest and no lockfile. A manifest names requirements, never a resolved
    ///   version, so there is nothing to check; the module reports `unsupported` and
    ///   [`DependencyScan::unsupported_reason`] names the four files it reads.
    /// - *A lockfile this build does not understand*: the changed lockfile's committed
    ///   text is not UTF-8, or is a shape the module's Cargo and npm readers refuse
    ///   — an empty file, a `Cargo.lock` with no `[[package]]` block, a `packages` member
    ///   that is a list rather than a map of installed paths, a document stating neither
    ///   documented shape, a field holding an escape this build does not decode, a key
    ///   stated twice, or a value nested past [`MAX_NESTING_DEPTH`]. The path is reported
    ///   as unreadable, the module reports `unsupported`, and the reason names it, so a
    ///   lockfile nobody could read is never a clean change.
    pub fn scan_change(repo: &Path, base: &str, head: &str) -> Result<DependencyScan, Error> {
        let delta = read_commit_delta(repo, base, head)?;
        let mut wanted = Vec::new();
        for file in delta.files() {
            if matches!(file.change(), DeltaChange::Deleted) {
                continue;
            }
            if let Some(kind) = file_of(file.path()) {
                wanted.push(DependencyFileRead {
                    path: file.path().to_owned(),
                    file: kind,
                });
            }
        }
        let paths: Vec<String> = wanted.iter().map(|file| file.path.clone()).collect();
        let committed = read_committed_files(repo, delta.head(), &paths)?;
        let mut files = Vec::new();
        let mut unreadable = Vec::new();
        let mut packages = Vec::new();
        for wanted in wanted {
            let Some(text) = committed.files().get(&wanted.path) else {
                unreadable.push(wanted.path);
                continue;
            };
            match wanted.file {
                DependencyFile::CargoManifest | DependencyFile::NpmManifest => {}
                DependencyFile::CargoLock => {
                    match cargo_packages(text, &wanted.path, wanted.file.ecosystem()) {
                        Ok(mut found) => packages.append(&mut found),
                        Err(cause) => {
                            unreadable.push(format!("`{}` ({cause})", wanted.path));
                            continue;
                        }
                    }
                }
                DependencyFile::NpmLock => {
                    match npm_packages(text, &wanted.path, wanted.file.ecosystem()) {
                        Ok(mut found) => packages.append(&mut found),
                        Err(cause) => {
                            unreadable.push(format!("`{}` ({cause})", wanted.path));
                            continue;
                        }
                    }
                }
            }
            files.push(wanted);
        }
        sort_packages(&mut packages);
        Ok(DependencyScan {
            commit: delta.head().to_owned(),
            files,
            unreadable,
            packages,
        })
    }

    /// The packages a `Cargo.lock` resolves, one `[[package]]` block at a time.
    ///
    /// A package block is read only between a `[[package]]` marker and the next marker
    /// or table header, so a `name`/`version` pair in a preamble or in the `[metadata]`
    /// table a real lockfile ends with belongs to no package. A block names a package
    /// on its `name` line and its version on its `version` line; the range is those two
    /// lines in document order, whichever field comes first, so a block written with
    /// `version` before `name` still spans an ordered range. A block missing either
    /// field, or stating one twice, names no package this module can check.
    ///
    /// A field's value is an escape-free TOML basic string. A value holding an escape
    /// is refused with the line that holds it rather than truncated, because a prefix of
    /// an escaped name names a different package than the lockfile states. A lockfile
    /// with no `[[package]]` block at all is refused for the same reason — this build
    /// understands no package in it — so the caller reports the path as one it cannot
    /// read instead of as a change with nothing to check ([`scan_change`] states which
    /// shapes are "no lockfile to read" and which are "a lockfile this build does not
    /// understand").
    fn cargo_packages(
        text: &str,
        path: &str,
        ecosystem: Ecosystem,
    ) -> Result<Vec<LockedPackage>, String> {
        let mut packages = Vec::new();
        let mut block: Option<BlockFields> = None;
        let mut blocks = 0;
        for (index, line) in text.lines().enumerate() {
            let number = index + 1;
            let trimmed = line.strip_suffix('\r').unwrap_or(line).trim();
            if trimmed == "[[package]]" {
                if let Some(fields) = block.take() {
                    push_block(&mut packages, fields, path, ecosystem);
                }
                blocks += 1;
                block = Some(BlockFields::default());
                continue;
            }
            if trimmed.starts_with('[') {
                // Any other table header closes the open block: what follows it is
                // that table's, not the package's.
                if let Some(fields) = block.take() {
                    push_block(&mut packages, fields, path, ecosystem);
                }
                continue;
            }
            let Some(fields) = block.as_mut() else {
                continue;
            };
            for key in ["name", "version"] {
                if let Some(value) = toml_field(trimmed, key, number)? {
                    fields.set(key, value, number)?;
                }
            }
        }
        if let Some(fields) = block.take() {
            push_block(&mut packages, fields, path, ecosystem);
        }
        if blocks == 0 {
            return Err("the file states no `[[package]]` block, so it resolves no package this build reads".to_owned());
        }
        Ok(packages)
    }

    /// The two fields one `[[package]]` block states, and the lines that state them.
    #[derive(Default)]
    struct BlockFields {
        name: Option<(String, usize)>,
        version: Option<(String, usize)>,
    }

    impl BlockFields {
        /// Record the `key` field this line states, refusing a second statement of it.
        fn set(&mut self, key: &str, value: String, line: usize) -> Result<(), String> {
            let slot = match key {
                "name" => &mut self.name,
                _ => &mut self.version,
            };
            if slot.is_some() {
                return Err(format!(
                    "line {line}: this block states `{key}` twice, which is ambiguous"
                ));
            }
            *slot = Some((value, line));
            Ok(())
        }
    }

    /// The package one closed block states, when it states a whole one.
    fn push_block(
        packages: &mut Vec<LockedPackage>,
        fields: BlockFields,
        path: &str,
        ecosystem: Ecosystem,
    ) {
        let (Some((name, named)), Some((version, numbered))) = (fields.name, fields.version) else {
            return;
        };
        packages.push(LockedPackage {
            ecosystem,
            name,
            version,
            path: path.to_owned(),
            line_start: named.min(numbered),
            line_end: named.max(numbered),
        });
    }

    /// The value a `key = "value"` line states, or `None` when the line states no such
    /// key.
    ///
    /// The reader decodes no TOML escape, so a value holding a `\` is refused with the
    /// line rather than read as the prefix before it: a truncated name is a different
    /// package. A value that is not one quoted string on the line — an empty string, an
    /// unclosed one, trailing text — is refused the same way.
    pub(crate) fn toml_field(
        line: &str,
        key: &str,
        number: usize,
    ) -> Result<Option<String>, String> {
        let Some(rest) = line.strip_prefix(key) else {
            return Ok(None);
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            return Ok(None);
        };
        let Some(rest) = rest.trim_start().strip_prefix('"') else {
            return Err(format!(
                "line {number}: `{key}` is not a quoted string this build reads"
            ));
        };
        let mut value = String::new();
        let mut characters = rest.chars();
        while let Some(character) = characters.next() {
            match character {
                '"' => {
                    let rest = characters.as_str().trim_start();
                    if !rest.is_empty() && !rest.starts_with('#') {
                        return Err(format!(
                            "line {number}: `{key}` is followed by text this build does not read"
                        ));
                    }
                    if value.is_empty() {
                        return Err(format!("line {number}: `{key}` is empty"));
                    }
                    return Ok(Some(value));
                }
                '\\' => {
                    return Err(format!(
                        "line {number}: `{key}` holds an escape this build does not decode, so \
                         the package is refused instead of read as a prefix"
                    ));
                }
                other => value.push(other),
            }
        }
        Err(format!("line {number}: `{key}` is not closed on its line"))
    }

    /// The packages a `package-lock.json` resolves, in either documented shape.
    ///
    /// A document that is not JSON, or whose root states neither a `packages` map nor a
    /// `dependencies` tree, is an error: the caller reports that path as one it cannot
    /// read, never as a lockfile with nothing to check. A `packages` member that is a
    /// list rather than a map of installed paths is refused the same way: no install is
    /// named by a list.
    fn npm_packages(
        text: &str,
        path: &str,
        ecosystem: Ecosystem,
    ) -> Result<Vec<LockedPackage>, String> {
        let root = json::parse(text)?;
        let lines = Lines::new(text);
        let mut packages = Vec::new();
        match root.member("packages") {
            Some(node) => {
                // Lockfile versions two and three: one object per installed path.
                let Some(entries) = node.members() else {
                    return Err(
                        "`packages` is a map of installed paths, not a list, so it names no \
                         installed package this build reads"
                            .to_owned(),
                    );
                };
                for entry in entries {
                    let Some(name) = installed_name(&entry.key) else {
                        continue;
                    };
                    let Some(version) = entry.value.member("version") else {
                        continue;
                    };
                    let Some(version) = version.as_str() else {
                        continue;
                    };
                    let named_at = entry
                        .value
                        .member("version")
                        .map(|node| node.start)
                        .unwrap_or(entry.key_start);
                    packages.push(LockedPackage {
                        ecosystem,
                        name: name.to_owned(),
                        version: version.to_owned(),
                        path: path.to_owned(),
                        line_start: lines.line(entry.key_start),
                        line_end: lines.line(named_at),
                    });
                }
            }
            None => {
                // Lockfile version one: a tree, one object per level of nesting.
                let Some(tree) = root.member("dependencies") else {
                    return Err(
                        "the file states neither a `packages` map nor a `dependencies` tree, \
                         which are the two lockfile shapes this build reads"
                            .to_owned(),
                    );
                };
                collect_npm_tree(tree, ecosystem, path, &lines, &mut packages);
            }
        }
        Ok(packages)
    }

    /// The package name an installed path names, or `None` when it names no install.
    ///
    /// `node_modules/lodash` is lodash, `node_modules/@scope/pkg` is `@scope/pkg`, and
    /// `node_modules/a/node_modules/b` is b, the version that directory resolves. A
    /// workspace or linked path holds no `node_modules/`, and names a local package
    /// rather than a version from a registry.
    fn installed_name(key: &str) -> Option<&str> {
        let name = key.rsplit("node_modules/").next()?;
        (name != key && !name.is_empty()).then_some(name)
    }

    /// Every package one level of a lockfile-version-one `dependencies` tree names.
    fn collect_npm_tree(
        node: &json::Node,
        ecosystem: Ecosystem,
        path: &str,
        lines: &Lines,
        packages: &mut Vec<LockedPackage>,
    ) {
        let Some(entries) = node.members() else {
            return;
        };
        for entry in entries {
            let Some(version) = entry.value.member("version") else {
                continue;
            };
            let Some(version) = version.as_str() else {
                continue;
            };
            let named_at = entry
                .value
                .member("version")
                .map(|node| node.start)
                .unwrap_or(entry.key_start);
            packages.push(LockedPackage {
                ecosystem,
                name: entry.key.clone(),
                version: version.to_owned(),
                path: path.to_owned(),
                line_start: lines.line(entry.key_start),
                line_end: lines.line(named_at),
            });
            if let Some(nested) = entry.value.member("dependencies") {
                collect_npm_tree(nested, ecosystem, path, lines, packages);
            }
        }
    }

    /// The `key` field of `node`, required to be a non-empty string.
    fn field(node: &json::Node, key: &str, at: &str) -> Result<String, String> {
        let field = if at.is_empty() {
            key.to_owned()
        } else {
            format!("{at}.{key}")
        };
        match node.member(key).and_then(json::Node::as_str) {
            Some(text) if !text.trim().is_empty() => Ok(text.to_owned()),
            Some(_) => Err(format!("`{field}` is empty")),
            None => Err(format!("`{field}` is a required string")),
        }
    }

    /// The line each byte offset of one document sits on.
    struct Lines {
        starts: Vec<usize>,
    }

    impl Lines {
        fn new(text: &str) -> Lines {
            let mut starts = vec![0];
            starts.extend(
                text.bytes()
                    .enumerate()
                    .filter(|(_, byte)| *byte == b'\n')
                    .map(|(index, _)| index + 1),
            );
            Lines { starts }
        }

        /// The 1-based line of byte `offset`.
        fn line(&self, offset: usize) -> usize {
            self.starts.partition_point(|start| *start <= offset)
        }
    }

    /// A small JSON reader that keeps the byte range every value spans.
    ///
    /// A lockfile entry's line and the cache's fields both need to say *where* a
    /// document states something, which a parsed value alone does not carry, and this
    /// crate ships no JSON parser to reuse (no new dependency). It reads exactly the
    /// language a lockfile and the cache are written in — objects, arrays, strings,
    /// numbers, `true`, `false`, `null` — and refuses anything else with the byte it
    /// stopped at.
    ///
    /// Two shapes are refused rather than resolved, because choosing would state
    /// something the document does not:
    ///
    /// - A key stated twice at one level. Two statements about one key are ambiguous,
    ///   and picking the first or the last would silently drop one.
    /// - A value nested deeper than [`super::MAX_NESTING_DEPTH`] containers. The reader
    ///   recurses once per level, so the limit is what keeps a hostile document from
    ///   exhausting the stack: past it the document is refused and the module reports a
    ///   read failure instead of the process aborting.
    ///
    /// The JSON reader the lockfile parsing and the documented version share.
    ///
    /// One reader for one format, so a `package.json` and a lockfile cannot be read two
    /// ways.
    pub(crate) mod json {
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum Value {
            Null,
            Bool(bool),
            Number,
            String(String),
            Array(Vec<Node>),
            Object(Vec<Member>),
        }

        /// One value and the byte range it spans in the document.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct Node {
            pub start: usize,
            #[allow(dead_code)]
            pub end: usize,
            pub value: Value,
        }

        /// One object member, with the byte its key starts at.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct Member {
            pub key: String,
            pub key_start: usize,
            pub value: Node,
        }

        impl Node {
            /// The member named `key`, when this value is an object that has one.
            pub fn member(&self, key: &str) -> Option<&Node> {
                self.members()?
                    .iter()
                    .find(|member| member.key == key)
                    .map(|member| &member.value)
            }

            /// The members of this value, when it is an object.
            pub fn members(&self) -> Option<&[Member]> {
                match &self.value {
                    Value::Object(members) => Some(members),
                    _ => None,
                }
            }

            /// The items of this value, when it is an array.
            pub fn as_array(&self) -> Option<&[Node]> {
                match &self.value {
                    Value::Array(items) => Some(items),
                    _ => None,
                }
            }

            /// This value's text, when it is a string.
            pub fn as_str(&self) -> Option<&str> {
                match &self.value {
                    Value::String(text) => Some(text),
                    _ => None,
                }
            }
        }

        pub fn parse(text: &str) -> Result<Node, String> {
            let mut parser = Parser {
                text,
                at: 0,
                depth: 0,
            };
            let node = parser.value()?;
            parser.whitespace();
            if parser.at != text.len() {
                return Err(parser.error("trailing text after the document"));
            }
            Ok(node)
        }

        struct Parser<'a> {
            text: &'a str,
            at: usize,
            /// How many containers enclose the value being parsed, the outermost
            /// counted as one.
            depth: usize,
        }

        impl Parser<'_> {
            fn error(&self, detail: &str) -> String {
                format!("byte {}: {detail}", self.at)
            }

            fn peek(&self) -> Option<u8> {
                self.text.as_bytes().get(self.at).copied()
            }

            fn whitespace(&mut self) {
                while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
                    self.at += 1;
                }
            }

            fn value(&mut self) -> Result<Node, String> {
                self.whitespace();
                let start = self.at;
                let value = match self.peek() {
                    // One recursion per level of nesting, so the depth is counted
                    // here, where a container starts: past the documented limit the
                    // reader refuses the document instead of recursing into it.
                    Some(b'{' | b'[') => {
                        if self.depth >= super::MAX_NESTING_DEPTH {
                            return Err(self.error(&format!(
                                "this value nests deeper than the {}-level limit",
                                super::MAX_NESTING_DEPTH
                            )));
                        }
                        self.depth += 1;
                        let value = if self.peek() == Some(b'{') {
                            self.object()?
                        } else {
                            self.array()?
                        };
                        self.depth -= 1;
                        value
                    }
                    Some(b'"') => Value::String(self.string()?),
                    Some(b't') => {
                        self.literal("true")?;
                        Value::Bool(true)
                    }
                    Some(b'f') => {
                        self.literal("false")?;
                        Value::Bool(false)
                    }
                    Some(b'n') => {
                        self.literal("null")?;
                        Value::Null
                    }
                    Some(b'-' | b'0'..=b'9') => self.number()?,
                    Some(_) => return Err(self.error("this byte starts no value")),
                    None => return Err(self.error("a value ends the document")),
                };
                Ok(Node {
                    start,
                    end: self.at,
                    value,
                })
            }

            fn literal(&mut self, word: &str) -> Result<(), String> {
                if self.text[self.at..].starts_with(word) {
                    self.at += word.len();
                    Ok(())
                } else {
                    Err(self.error(&format!("expected `{word}`")))
                }
            }

            fn object(&mut self) -> Result<Value, String> {
                self.at += 1;
                let mut members = Vec::new();
                // A key stated twice at one level is ambiguous: this reader does not
                // pick one statement over the other, it refuses the document.
                let mut keys: std::collections::BTreeSet<String> =
                    std::collections::BTreeSet::new();
                self.whitespace();
                if self.peek() == Some(b'}') {
                    self.at += 1;
                    return Ok(Value::Object(members));
                }
                loop {
                    self.whitespace();
                    if self.peek() != Some(b'"') {
                        return Err(self.error("an object key is a string"));
                    }
                    let key_start = self.at;
                    let key = self.string()?;
                    if !keys.insert(key.clone()) {
                        return Err(self.error(&format!(
                            "the key `{key}` is stated twice in one object, which is ambiguous"
                        )));
                    }
                    self.whitespace();
                    if self.peek() != Some(b':') {
                        return Err(self.error("an object member needs a `:` after its key"));
                    }
                    self.at += 1;
                    let value = self.value()?;
                    members.push(Member {
                        key,
                        key_start,
                        value,
                    });
                    self.whitespace();
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b'}') => {
                            self.at += 1;
                            return Ok(Value::Object(members));
                        }
                        _ => return Err(self.error("an object member ends with `,` or `}`")),
                    }
                }
            }

            fn array(&mut self) -> Result<Value, String> {
                self.at += 1;
                let mut items = Vec::new();
                self.whitespace();
                if self.peek() == Some(b']') {
                    self.at += 1;
                    return Ok(Value::Array(items));
                }
                loop {
                    items.push(self.value()?);
                    self.whitespace();
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            return Ok(Value::Array(items));
                        }
                        _ => return Err(self.error("an array element ends with `,` or `]`")),
                    }
                }
            }

            fn string(&mut self) -> Result<String, String> {
                self.at += 1;
                let mut text = String::new();
                loop {
                    let Some(byte) = self.peek() else {
                        return Err(self.error("a string ends the document"));
                    };
                    if byte == b'"' {
                        self.at += 1;
                        return Ok(text);
                    }
                    if byte == b'\\' {
                        self.at += 1;
                        let escape = self
                            .peek()
                            .ok_or_else(|| self.error("an escape ends the document"))?;
                        self.at += 1;
                        match escape {
                            b'"' => text.push('"'),
                            b'\\' => text.push('\\'),
                            b'/' => text.push('/'),
                            b'b' => text.push('\u{8}'),
                            b'f' => text.push('\u{c}'),
                            b'n' => text.push('\n'),
                            b'r' => text.push('\r'),
                            b't' => text.push('\t'),
                            b'u' => self.unicode_escape(&mut text)?,
                            _ => return Err(self.error("this escape names no character")),
                        }
                        continue;
                    }
                    let character = self.text[self.at..]
                        .chars()
                        .next()
                        .ok_or_else(|| self.error("a string ends the document"))?;
                    if (character as u32) < 0x20 {
                        return Err(self.error("a control character must be escaped"));
                    }
                    self.at += character.len_utf8();
                    text.push(character);
                }
            }

            fn unicode_escape(&mut self, text: &mut String) -> Result<(), String> {
                let high = self.hex4()?;
                let code = if (0xd800..0xdc00).contains(&high) {
                    if !self.text[self.at.min(self.text.len())..].starts_with("\\u") {
                        return Err(self.error("a high surrogate needs its pair"));
                    }
                    self.at += 2;
                    let low = self.hex4()?;
                    if !(0xdc00..0xe000).contains(&low) {
                        return Err(self.error("a high surrogate needs its pair"));
                    }
                    0x1_0000 + ((high as u32 - 0xd800) << 10) + (low as u32 - 0xdc00)
                } else {
                    high as u32
                };
                text.push(
                    char::from_u32(code)
                        .ok_or_else(|| self.error("this escape is not a character"))?,
                );
                Ok(())
            }

            fn hex4(&mut self) -> Result<u16, String> {
                let end = self.at + 4;
                let digits = self
                    .text
                    .as_bytes()
                    .get(self.at..end)
                    .and_then(|slice| std::str::from_utf8(slice).ok())
                    .ok_or_else(|| self.error("a `\\u` escape needs four hex digits"))?;
                let code = u16::from_str_radix(digits, 16)
                    .map_err(|_| self.error("a `\\u` escape needs four hex digits"))?;
                self.at = end;
                Ok(code)
            }

            fn number(&mut self) -> Result<Value, String> {
                if self.peek() == Some(b'-') {
                    self.at += 1;
                }
                fn digits(parser: &mut Parser<'_>) -> bool {
                    let start = parser.at;
                    while matches!(parser.peek(), Some(b'0'..=b'9')) {
                        parser.at += 1;
                    }
                    parser.at > start
                }
                if !digits(self) {
                    return Err(self.error("a number needs a digit"));
                }
                if self.peek() == Some(b'.') {
                    self.at += 1;
                    if !digits(self) {
                        return Err(self.error("a fraction needs a digit"));
                    }
                }
                if matches!(self.peek(), Some(b'e' | b'E')) {
                    self.at += 1;
                    if matches!(self.peek(), Some(b'+' | b'-')) {
                        self.at += 1;
                    }
                    if !digits(self) {
                        return Err(self.error("an exponent needs a digit"));
                    }
                }
                Ok(Value::Number)
            }
        }
    }
}

/// The rules module of FR-15 (S7): a small native rule catalog over the change's
/// committed source, with the before/after baseline the field requires.
///
/// **What it is.** A rule is a documented shape: a small set of literal fragments that
/// must all appear on one line of the file. A rule that matches says *the shape is
/// here*; it never says a defect is proven. The value may be a constant, already
/// sanitized, or unreachable, and nothing here follows a value from where it enters the
/// program to the sink it reaches — that would be taint analysis, and it is not what
/// this module claims. So every hit is reported as a match, with the fragments it
/// matched, and it is published `proposed` (D2): a reader, or a challenge, decides
/// whether it is a defect (S12).
///
/// **What a finding says.** The stored detail states only what the scan established: the
/// rule, the check it maps to, the literal fragments that appeared on that line, the path
/// and the line range, the baseline occurrence count, and a standing note that a match
/// states the shape is present and not that the value is untrusted, unsanitized or
/// reachable. No phrase names where the value came from, whether it is safe, or whether
/// anything reaches it: the rule, its fragments and their place are the whole claim, and
/// the catalog's own summaries are held to the same wording rule ([`RuleHit::detail`]).
///
/// **What it covers.** The two languages the corpus this project reviews is written in
/// — TypeScript and JavaScript, by the repository's one source classifier — plus Rust,
/// and nothing else. A source file of another language is named in the result's reason
/// with its language and never read; a change that holds no covered source is
/// `unsupported` with the languages it did hold named (D4). A mix runs on the covered
/// files and states the uncovered ones, so a partial scan is visible, never silent.
///
/// **The before/after baseline (S7).** The baseline compares occurrences, not the
/// presence of a rule, so a change cannot hide behind an older match of the same shape.
/// A match is keyed by its rule and the text of its line with whitespace runs collapsed
/// and the ends trimmed; the base commit's version of the same file is counted the same
/// way, and a head occurrence becomes a finding only while it exceeds its count at the
/// base. Three identical matches at the head against one at the base are therefore two
/// findings, a second match on a line of its own is a finding even when the rule already
/// matched elsewhere in that file, and a match that merely moved — same normalized line,
/// the file changed elsewhere — is none of them. The head occurrences consume the base's
/// in document order, so the surplus, the later ones, is what the change introduced. An
/// added file has no base version, so every match in it is a finding. The base
/// occurrences a file consumed are counted and stated in the reason and never published;
/// a match only at the base, a deleted file, and a file that is not covered source are
/// not findings either.
///
/// **One span is one finding.** Two rules can match the same line — a coercion beside a
/// `req.` fragment and a query beside a template-interpolation fragment match both the
/// `input_validation` and the `sql_injection` rule. Exactly one finding is minted for the
/// span: the rule listed first in [`RULES`] wins, [`RULES`] is ordered by the check's
/// position in the module's `checks` list and then by rule id, and the finding states the
/// rule the precedence passed over ([`RuleHit::detail`]). That keeps the store's
/// deduplication key, which binds a rule to a place, from recording one line twice.
///
/// **Precedence decides findings, never a check's outcome.** The catalog order decides how
/// many findings one line yields, and nothing else. Each check is judged from what its own
/// rules matched *before* that precedence: it is `failed` when a rule of it matched a line
/// at the head the baseline does not account for, and `passed` only when none did
/// ([`RuleHit::matched_checks`]). A line two rules match therefore fails both checks while
/// producing one finding, and one check's failure may rest on the same finding another
/// check also rests on. A `passed` check after one of its rules matched would be a false
/// clean, which is the one outcome this engine must never produce.
///
/// **Versioning.** [`RULE_SET_VERSION`] is the module's own version, so any change to
/// the rule set, the covered languages or the baseline rule re-judges: a judgement made
/// under an earlier set is stale (D7).
pub mod rules {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use crate::Error;
    use crate::git::{DeltaChange, read_commit_delta, read_committed_files};
    use crate::native::ModuleRead;

    /// The version of the rule set this module ships.
    ///
    /// It is the module's own version ([`super::ModuleDefinition::version`]), and it
    /// covers everything that decides a judgement: the catalog, the languages it reads,
    /// the sources of the checks it maps to and the baseline rule. It moved to two when
    /// the analyzer shipped — an earlier store's `rules` result was recorded by a build
    /// that read no source at all — and to three when the baseline started comparing
    /// occurrences rather than the presence of a rule, so a judgement made under an
    /// earlier set describes less than what this build reads (D7). It moved to four when
    /// a check's outcome stopped following the catalog precedence: a judgement made under
    /// three could read a check `passed` although one of its own rules had matched the
    /// same line another check's rule was minted for.
    pub const RULE_SET_VERSION: u32 = 4;

    /// The file classes this module reads, declared once for the registry.
    ///
    /// The rule catalog is a scan of source code and nothing else, so this is the one
    /// class the judgement depends on: a source file the change moves after the judged
    /// commit stales the unit and the module ([`ModuleRead`] states the mechanism).
    pub const READS: &[ModuleRead] = &[ModuleRead::Source];

    /// One language the rule set covers.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum Language {
        /// `*.ts`, `*.tsx`, `*.mts`, `*.cts`.
        TypeScript,
        /// `*.js`, `*.jsx`, `*.mjs`, `*.cjs`.
        JavaScript,
        /// `*.rs`.
        Rust,
    }

    impl Language {
        /// Every language the rule set covers, in reporting order.
        pub const ALL: [Language; 3] = [Language::TypeScript, Language::JavaScript, Language::Rust];

        /// The stable name a reason and a finding use.
        pub const fn name(self) -> &'static str {
            match self {
                Language::TypeScript => "typescript",
                Language::JavaScript => "javascript",
                Language::Rust => "rust",
            }
        }

        /// The language `path` is written in, or `None` when the rule set covers none of
        /// its kind.
        ///
        /// The match is on the extension the repository's one source classifier reads,
        /// case-insensitively, so this and `is_source_code` cannot disagree about which
        /// files are source: a path this answers for is source, and a source path of
        /// another language answers `None` and is therefore reported as uncovered rather
        /// than read.
        pub fn of_path(path: &str) -> Option<Language> {
            let extension = extension(path);
            let names = |extensions: &[&str]| {
                extensions
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
            };
            if names(&["ts", "tsx", "mts", "cts"]) {
                return Some(Language::TypeScript);
            }
            if names(&["js", "jsx", "mjs", "cjs"]) {
                return Some(Language::JavaScript);
            }
            names(&["rs"]).then_some(Language::Rust)
        }
    }

    /// The language names a reason states for a source file this rule set does not
    /// cover.
    ///
    /// The table names every source extension the repository's classifier reads, so an
    /// uncovered file is reported as `python` rather than as `py`. A path whose extension
    /// is in no row is named by the extension itself, so nothing is reported without a
    /// language.
    const LANGUAGE_NAMES: &[(&str, &str)] = &[
        ("py", "python"),
        ("pyi", "python"),
        ("go", "go"),
        ("rb", "ruby"),
        ("java", "java"),
        ("kt", "kotlin"),
        ("kts", "kotlin"),
        ("c", "c"),
        ("h", "c"),
        ("cc", "c++"),
        ("cpp", "c++"),
        ("cxx", "c++"),
        ("hpp", "c++"),
        ("hh", "c++"),
        ("cs", "csharp"),
        ("swift", "swift"),
        ("scala", "scala"),
        ("php", "php"),
        ("sh", "shell"),
        ("bash", "shell"),
        ("zsh", "shell"),
        ("fish", "shell"),
        ("lua", "lua"),
        ("pl", "perl"),
        ("pm", "perl"),
        ("ex", "elixir"),
        ("exs", "elixir"),
        ("erl", "erlang"),
        ("hrl", "erlang"),
        ("hs", "haskell"),
        ("ml", "ocaml"),
        ("mli", "ocaml"),
        ("clj", "clojure"),
        ("cljs", "clojure"),
        ("dart", "dart"),
        ("vue", "vue"),
        ("svelte", "svelte"),
        ("sql", "sql"),
        ("proto", "protobuf"),
        ("graphql", "graphql"),
        ("gql", "graphql"),
        ("asm", "assembly"),
        ("s", "assembly"),
        ("zig", "zig"),
        ("nim", "nim"),
        ("r", "r"),
        ("jl", "julia"),
        ("groovy", "groovy"),
        ("gradle", "groovy"),
        ("cmake", "cmake"),
        ("mk", "make"),
        ("wat", "webassembly"),
        ("ts", "typescript"),
        ("tsx", "typescript"),
        ("mts", "typescript"),
        ("cts", "typescript"),
        ("js", "javascript"),
        ("jsx", "javascript"),
        ("mjs", "javascript"),
        ("cjs", "javascript"),
        ("rs", "rust"),
    ];

    /// The name a reason states `path`'s language with: the language its extension
    /// names, or the extension itself when the table has no row for it.
    pub fn language_name(path: &str) -> &str {
        let extension = extension(path);
        match LANGUAGE_NAMES
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(extension))
        {
            Some((_, language)) => language,
            None => extension,
        }
    }

    /// The extension of `path`, as written, empty when it has none.
    fn extension(path: &str) -> &str {
        let name = path.rsplit('/').next().unwrap_or_default();
        name.rsplit_once('.')
            .map(|(_, extension)| extension)
            .unwrap_or_default()
    }

    /// One rule of the catalog.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Rule {
        /// The stable identifier a finding names this rule with.
        pub id: &'static str,
        /// The one catalog check this rule maps to.
        pub check: &'static str,
        /// The languages this rule reads.
        pub languages: &'static [Language],
        /// What the rule matches, stated as the shape and nothing about the value.
        ///
        /// It is the catalog summary a reader sees and it travels into a finding's
        /// detail, so it is held to the same wording rule as [`RuleHit::detail`]: it names
        /// the fragments and their arrangement, never a value's provenance, its safety or
        /// its reachability, because the fragments prove none of them.
        pub description: &'static str,
        /// How bad a match is when it is a defect: `critical`, `high` or `medium`.
        pub severity: &'static str,
        /// How likely a match is to be the defect it names: `medium` or `low`. No rule
        /// claims `high`, because a match is a shape and not a proof.
        pub confidence: &'static str,
        /// The shapes the rule matches, each a set of literal fragments that must all
        /// appear on one line.
        pub shapes: &'static [&'static [&'static str]],
    }

    impl Rule {
        /// Whether this rule reads `language`.
        pub fn reads(&self, language: Language) -> bool {
            self.languages.contains(&language)
        }

        /// Whether any documented shape of this rule matches `line`.
        pub fn matches(&self, line: &str) -> Option<&'static [&'static str]> {
            self.shapes
                .iter()
                .find(|shape| shape.iter().all(|fragment| line.contains(fragment)))
                .copied()
        }
    }

    static RULE_JS_COMMAND: Rule = Rule {
        id: "rules/js/command_injection/dynamic_shell",
        check: "security/command_injection",
        languages: &[Language::TypeScript, Language::JavaScript],
        description: "a line carrying `exec(`, `execSync(` or `spawn(` beside a \
                      template-interpolation or concatenation fragment",
        severity: "critical",
        confidence: "medium",
        shapes: &[
            &["exec(", "${"],
            &["exec(", " + "],
            &["execSync(", "${"],
            &["spawn(", "${"],
        ],
    };

    static RULE_RUST_COMMAND: Rule = Rule {
        id: "rules/rust/command_injection/formatted_command",
        check: "security/command_injection",
        languages: &[Language::Rust],
        description: "a line carrying `Command::new` beside `format!`, or \
                      `Command::new(\"sh\")` beside `\"-c\"`",
        severity: "critical",
        confidence: "medium",
        shapes: &[
            &["Command::new", "format!"],
            &["Command::new(\"sh\")", "\"-c\""],
        ],
    };

    static RULE_JS_INPUT_VALIDATION: Rule = Rule {
        id: "rules/js/input_validation/unvalidated_request_value",
        check: "security/input_validation",
        languages: &[Language::TypeScript, Language::JavaScript],
        description: "a line carrying `Number(` or `parseInt(` beside `req.`, or \
                      holding `req.body` beside ` as `",
        severity: "medium",
        confidence: "low",
        shapes: &[
            &["Number(", "req."],
            &["parseInt(", "req."],
            &["req.body", " as "],
        ],
    };

    static RULE_JS_PATH: Rule = Rule {
        id: "rules/js/path_traversal/request_path",
        check: "security/path_traversal",
        languages: &[Language::TypeScript, Language::JavaScript],
        description: "a line carrying `readFile(`, `sendFile(` or `createReadStream(` \
                      beside `path.join(` or a template-interpolation fragment",
        severity: "high",
        confidence: "medium",
        shapes: &[
            &["readFile(", "path.join("],
            &["readFile(", "${"],
            &["sendFile(", "${"],
            &["createReadStream(", "${"],
        ],
    };

    static RULE_RUST_PATH: Rule = Rule {
        id: "rules/rust/path_traversal/formatted_path",
        check: "security/path_traversal",
        languages: &[Language::Rust],
        description: "a line carrying `File::open` or `Path::new` beside `format!`",
        severity: "high",
        confidence: "medium",
        shapes: &[&["File::open", "format!"], &["Path::new", "format!"]],
    };

    static RULE_JS_SQL: Rule = Rule {
        id: "rules/js/sql_injection/interpolated_query",
        check: "security/sql_injection",
        languages: &[Language::TypeScript, Language::JavaScript],
        description: "a line carrying `query(` or `execute(` beside a \
                      template-interpolation or concatenation fragment",
        severity: "critical",
        confidence: "medium",
        shapes: &[&["query(", "${"], &["query(", " + "], &["execute(", "${"]],
    };

    static RULE_RUST_SQL: Rule = Rule {
        id: "rules/rust/sql_injection/formatted_query",
        check: "security/sql_injection",
        languages: &[Language::Rust],
        description: "a line carrying `query(` or `execute(` beside `format!`",
        severity: "critical",
        confidence: "medium",
        shapes: &[&["query(", "format!"], &["execute(", "format!"]],
    };

    static RULE_JS_SSRF: Rule = Rule {
        id: "rules/js/ssrf/request_url",
        check: "security/ssrf",
        languages: &[Language::TypeScript, Language::JavaScript],
        description: "a line carrying `fetch(` or `axios.get(` beside a \
                      template-interpolation fragment or `req.`",
        severity: "high",
        confidence: "medium",
        shapes: &[
            &["fetch(", "${"],
            &["fetch(", "req."],
            &["axios.get(", "${"],
        ],
    };

    static RULE_JS_DESERIALIZE: Rule = Rule {
        id: "rules/js/unsafe_deserialization/untrusted_parse",
        check: "security/unsafe_deserialization",
        languages: &[Language::TypeScript, Language::JavaScript],
        description: "a line carrying `JSON.parse(` or `unserialize(` beside the \
                      second fragment this rule declares",
        severity: "high",
        confidence: "low",
        shapes: &[
            &["JSON.parse(", "req."],
            &["JSON.parse(", "input"],
            &["unserialize(", "req."],
        ],
    };

    static RULE_RUST_DESERIALIZE: Rule = Rule {
        id: "rules/rust/unsafe_deserialization/untrusted_deserialize",
        check: "security/unsafe_deserialization",
        languages: &[Language::Rust],
        description: "a line carrying `serde_json::from_str`, `serde_json::from_slice` or \
                      `bincode::deserialize`",
        severity: "high",
        confidence: "low",
        shapes: &[
            &["serde_json::from_str"],
            &["serde_json::from_slice"],
            &["bincode::deserialize"],
        ],
    };

    static RULE_JS_XSS: Rule = Rule {
        id: "rules/js/xss/inner_html",
        check: "security/xss",
        languages: &[Language::TypeScript, Language::JavaScript],
        description: "a line carrying `innerHTML` beside `=`, `dangerouslySetInnerHTML`, \
                      or `document.write(` beside a template-interpolation fragment",
        severity: "high",
        confidence: "medium",
        shapes: &[
            &["innerHTML", "="],
            &["dangerouslySetInnerHTML"],
            &["document.write(", "${"],
        ],
    };

    /// The place a [`RuleHit::deduplication_key`] names, or `None` when `key` is not one
    /// this module minted.
    ///
    /// It is the inverse of the key format stated beside [`RuleHit::deduplication_key`], and
    /// it is structural: the rule half must be one of this catalog's identifiers, read from
    /// [`RULES`], and only then is the rest a path and a range. Splitting from the right alone
    /// reads a path that carries a `:` as a shorter path with the rule id glued to it, so a
    /// finding for `prefix:src/leaf#.ts` would name `src/leaf#.ts` and attach to an unrelated
    /// unit. A key that names no catalog rule is no evidence of a place and attaches to nothing.
    ///
    /// The path half may itself carry `:` and `#`; the range is the last `:`-separated part,
    /// which is why the path is everything between the rule and it. A path whose own name ends
    /// with a `:<digits>-<digits>` tail is therefore read as a range — the format cannot tell
    /// the two apart — and that remains the format's stated ambiguity.
    pub fn key_place(key: &str) -> Option<(String, usize, usize)> {
        let rest = key.strip_prefix(&super::native_key_prefix(super::ModuleId::Rules))?;
        for rule in RULES {
            let Some(tail) = rest
                .strip_prefix(rule.id)
                .and_then(|tail| tail.strip_prefix(':'))
            else {
                continue;
            };
            let (path, range) = tail.rsplit_once(':')?;
            if path.is_empty() {
                return None;
            }
            let (start, end) = range.split_once('-')?;
            return Some((path.to_owned(), start.parse().ok()?, end.parse().ok()?));
        }
        None
    }

    /// The rule catalog this module ships.
    ///
    /// The order is the precedence (see the module docs): a rule is listed by the
    /// position of its check in [`super::RULES`]'s `checks` field and then by rule id,
    /// so two rules that match one span are told apart mechanically. Every rule maps to
    /// exactly one of the checks the module owns, and every check the module owns has a
    /// rule in at least one language — a check without a rule for the languages a change
    /// holds is therefore unreviewed, never passed by silence (D1).
    pub const RULES: &[Rule] = &[
        RULE_JS_COMMAND,
        RULE_RUST_COMMAND,
        RULE_JS_INPUT_VALIDATION,
        RULE_JS_PATH,
        RULE_RUST_PATH,
        RULE_JS_SQL,
        RULE_RUST_SQL,
        RULE_JS_SSRF,
        RULE_JS_DESERIALIZE,
        RULE_RUST_DESERIALIZE,
        RULE_JS_XSS,
    ];

    /// One rule match in one file, with the fragments it matched and nothing of the
    /// line's text.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RuleHit {
        /// The rule that matched.
        pub rule: &'static Rule,
        /// Repository-relative path of the file the match is in.
        pub path: String,
        /// The language the file was read as.
        pub language: Language,
        /// First line of the match, 1-based.
        pub line_start: usize,
        /// Last line of the match, 1-based. A shape is matched within one line, so this
        /// is the first line.
        pub line_end: usize,
        /// The fragments of the shape that matched, in the words the finding states.
        pub matched: String,
        /// The rules that matched the same span and are not minted, in catalog order.
        /// The store deduplicates one span by one rule, so the precedence keeps them
        /// out of the store and states them here instead; the checks they map to are still
        /// judged from what they matched ([`RuleHit::matched_checks`]).
        pub also_matched: Vec<&'static str>,
        /// How many matches of this rule the same normalized line already held in the
        /// file's base version.
        ///
        /// Zero for a hit [`scan_file`] mints, because it reads one version of a file.
        /// [`scan_change`] states it for the findings it keeps, so a finding the base
        /// already held the same line for says so instead of claiming the line was new.
        pub base_occurrences: usize,
    }

    impl RuleHit {
        /// The stable rule identifier this match reports.
        pub fn rule_id(&self) -> &'static str {
            self.rule.id
        }

        /// The catalog check this match maps to.
        pub fn check(&self) -> &'static str {
            self.rule.check
        }

        /// The checks whose own rules matched this line, in catalog order, the minted
        /// rule's check first.
        ///
        /// Precedence decides which rule is minted for a span, never what a check's rules
        /// matched: this is every check of a rule that matched the line, including the
        /// ones the precedence passed over ([`RuleHit::also_matched`]). A check is judged
        /// from this set, so a line two rules match fails both checks while producing one
        /// finding.
        pub fn matched_checks(&self) -> Vec<&'static str> {
            let mut checks = vec![self.rule.check];
            for rule in RULES {
                if self.also_matched.contains(&rule.id) && !checks.contains(&rule.check) {
                    checks.push(rule.check);
                }
            }
            checks
        }

        /// The key the store deduplicates this finding by within one candidate.
        ///
        /// It binds the rule, the path and the line range, so a rescan at the same
        /// commit names the same finding and a match that moves is a new one. It opens
        /// with [`super::native_key_prefix`], which is what attributes the finding to
        /// this module.
        pub fn deduplication_key(&self) -> String {
            format!(
                "{}{}:{}:{}-{}",
                super::native_key_prefix(super::ModuleId::Rules),
                self.rule.id,
                self.path,
                self.line_start,
                self.line_end
            )
        }

        /// The short title a report shows: the rule id, the path and the first line.
        pub fn title(&self) -> String {
            format!("{}: {}:{}", self.rule.id, self.path, self.line_start)
        }

        /// The stored detail: provenance, the rule, the check it maps to, the place, the
        /// fragments that matched, the baseline that made it a finding, and what a match
        /// does and does not say.
        ///
        /// It states only what the scan established, because a rule match establishes only
        /// that: the rule, the check it maps to, the literal fragments that appeared on
        /// that line, the path, the line range and the baseline occurrence count, with the
        /// rule's own summary describing the shape and a standing note saying that
        /// presence is not proof. No phrase here names where the value came from, whether
        /// it is safe, or whether anything reaches it — the catalog's summaries are held to
        /// the same rule (see [`Rule::description`]) — because a stored detail is what a
        /// challenge and an independent reader see (S12).
        pub fn detail(&self, module_version: u32, base: &str, head: &str) -> String {
            let baseline = if self.base_occurrences == 0 {
                format!("absent at the base commit {base}, so this match is introduced at {head}")
            } else {
                format!(
                    "{} occurrence(s) of this same line at the base commit {base}, and the \
                     change holds more, so this match is introduced at {head}",
                    self.base_occurrences
                )
            };
            let mut detail = format!(
                "origin: native\n\
                 module: rules version {module_version}\n\
                 rule_set: {RULE_SET_VERSION}\n\
                 rule: {}\n\
                 check: {}\n\
                 description: {}\n\
                 path: {}\n\
                 lines: {}-{}\n\
                 language: {}\n\
                 matched: {}\n\
                 baseline: {baseline}",
                self.rule.id,
                self.rule.check,
                self.rule.description,
                self.path,
                self.line_start,
                self.line_end,
                self.language.name(),
                self.matched,
            );
            if !self.also_matched.is_empty() {
                detail.push_str(&format!("\nalso_matched: {}", self.also_matched.join(", ")));
            }
            detail.push_str(&format!(
                "\nseverity: {}\n\
                 confidence: {}\n\
                 note: a rule match states the shape is present, not that the value is \
                 untrusted, unsanitized or reachable",
                self.rule.severity, self.rule.confidence,
            ));
            detail
        }
    }

    /// One covered source file the scan read.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RuleFile {
        /// Repository-relative path.
        pub path: String,
        /// The language it was read as.
        pub language: Language,
    }

    /// One source file the change touched that no rule of the catalog reads.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct UncoveredSource {
        /// Repository-relative path.
        pub path: String,
        /// The language its extension names.
        pub language: String,
    }

    /// What one committed change holds for the rules module.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RuleScan {
        commit: String,
        base: String,
        files: Vec<RuleFile>,
        uncovered: Vec<UncoveredSource>,
        unreadable: Vec<String>,
        unbaselined: Vec<String>,
        hits: Vec<RuleHit>,
        pre_existing: usize,
    }

    impl RuleScan {
        /// The full object id of the head commit the scan read.
        pub fn commit(&self) -> &str {
            &self.commit
        }

        /// The full object id of the base commit each file's baseline was read at.
        pub fn base(&self) -> &str {
            &self.base
        }

        /// The covered source files the scan read, in path order.
        pub fn files(&self) -> &[RuleFile] {
            &self.files
        }

        /// The source files the change touched that no rule of the catalog reads.
        pub fn uncovered(&self) -> &[UncoveredSource] {
            &self.uncovered
        }

        /// The covered source paths the commit carries no readable text for.
        pub fn unreadable(&self) -> &[String] {
            &self.unreadable
        }

        /// The covered source paths whose base-commit version carries no readable text.
        ///
        /// Nothing in such a file can be baselined, so no match in it becomes a finding:
        /// the comparison needs that version's occurrences, and it cannot be established
        /// here. The path is stated rather than read as "no match at the base".
        pub fn unbaselined(&self) -> &[String] {
            &self.unbaselined
        }

        /// The matches that exceed what the base commit's version of the same file
        /// already held, in path and line order. Every one of them becomes a finding.
        pub fn hits(&self) -> &[RuleHit] {
            &self.hits
        }

        /// How many head occurrences the base commit's version of the same file already
        /// held, and which are therefore counted and stated but never published.
        pub fn pre_existing(&self) -> usize {
            self.pre_existing
        }

        /// How many covered files were read as `language`.
        pub fn count(&self, language: Language) -> usize {
            self.files
                .iter()
                .filter(|file| file.language == language)
                .count()
        }

        /// The checks this run could evaluate: every check the module owns whose catalog
        /// rule reads a language this change holds, in the module's check order.
        ///
        /// A check whose rules this run did not evaluate records no judgement, so its
        /// coverage stays `unreviewed` (D1). That is the module's rule for "matched
        /// nothing": a check is judged `passed` only when a rule of it actually read this
        /// change, and a match nothing had a rule for is never a pass.
        pub fn evaluated_checks(&self) -> Vec<&'static str> {
            let present: BTreeSet<Language> = self.files.iter().map(|file| file.language).collect();
            super::module(super::ModuleId::Rules)
                .checks()
                .iter()
                .copied()
                .filter(|check| {
                    RULES.iter().any(|rule| {
                        rule.check == *check
                            && rule
                                .languages
                                .iter()
                                .any(|language| present.contains(language))
                    })
                })
                .collect()
        }

        /// The reason a completed run states: what it read, both ends of the baseline,
        /// what it found, and each shape of gap it left.
        pub fn summary(&self, new_findings: usize) -> String {
            let mut breakdown = Vec::new();
            for language in Language::ALL {
                let count = self.count(language);
                if count > 0 {
                    breakdown.push(format!("{count} {}", language.name()));
                }
            }
            let mut summary = format!(
                "scanned {} source file(s) ({}): {} rule match(es) introduced, {} pre-existing match(es) at the base, {new_findings} new finding(s)",
                self.files.len(),
                breakdown.join(", "),
                self.hits.len(),
                self.pre_existing,
            );
            if !self.uncovered.is_empty() {
                summary.push_str(&format!(
                    "; {} source file(s) in a language this rule set does not cover: {}",
                    self.uncovered.len(),
                    self.uncovered
                        .iter()
                        .map(|file| format!("`{}` ({})", file.path, file.language))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if !self.unreadable.is_empty() {
                summary.push_str(&format!(
                    "; {} covered source file(s) carry no readable text at the head commit: {}",
                    self.unreadable.len(),
                    self.unreadable.join(", ")
                ));
            }
            if !self.unbaselined.is_empty() {
                summary.push_str(&format!(
                    "; {} covered source file(s) carry no readable text at the base commit, so no match in them can be baselined or reported: {}",
                    self.unbaselined.len(),
                    self.unbaselined.join(", ")
                ));
            }
            summary
        }

        /// The reason an `unsupported` run states: why no rule could read anything.
        ///
        /// A module that needs a file the commit does not carry, a language it does not
        /// cover, or a base version it cannot read is `unsupported`, never `failed` (D4),
        /// so this states every shape of "nothing to read" and names what the change did
        /// hold.
        pub fn unsupported_reason(&self) -> String {
            let covers = format!(
                "this rule set covers {} source",
                Language::ALL
                    .iter()
                    .map(|language| language.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let mut gaps = Vec::new();
            if !self.uncovered.is_empty() {
                gaps.push(format!(
                    "{} source file(s) in a language this rule set does not cover: {}",
                    self.uncovered.len(),
                    self.uncovered
                        .iter()
                        .map(|file| format!("`{}` ({})", file.path, file.language))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if !self.unreadable.is_empty() {
                gaps.push(format!(
                    "{} covered source file(s) carry no readable text at the head commit: {}",
                    self.unreadable.len(),
                    self.unreadable.join(", ")
                ));
            }
            if !self.unbaselined.is_empty() {
                gaps.push(format!(
                    "{} covered source file(s) carry no readable text at the base commit, so no match in them can be baselined: {}",
                    self.unbaselined.len(),
                    self.unbaselined.join(", ")
                ));
            }
            if gaps.is_empty() {
                return format!(
                    "the change adds or changes no source file: {covers}, and the delta holds none"
                );
            }
            format!(
                "the change gives this rule set no covered source it can read and baseline: {}; {covers}",
                gaps.join("; ")
            )
        }
    }

    /// Match the catalog against one file's committed text.
    ///
    /// Every line is matched on its own: all fragments of a shape must appear on that
    /// line, so a hit's range is that line. When several rules match one line, the one
    /// listed first in [`RULES`] is minted and the rest are stated on its hit
    /// ([`RuleHit::also_matched`]), which is the precedence the module documents. That
    /// precedence decides the finding and never a check's outcome: every rule that
    /// matched is still stated by [`RuleHit::matched_checks`], so each check is judged
    /// from what its own rules found.
    pub fn scan_file(path: &str, language: Language, text: &str) -> Vec<RuleHit> {
        let mut hits = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let number = index + 1;
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut matched: Vec<(&'static Rule, &'static [&'static str])> = Vec::new();
            for rule in RULES.iter().filter(|rule| rule.reads(language)) {
                if let Some(shape) = rule.matches(line) {
                    matched.push((rule, shape));
                }
            }
            let Some(((rule, shape), others)) = matched.split_first() else {
                continue;
            };
            hits.push(RuleHit {
                rule,
                path: path.to_owned(),
                language,
                line_start: number,
                line_end: number,
                matched: shape.join(" and "),
                also_matched: others.iter().map(|(rule, _)| rule.id).collect(),
                // One version of one file is read here, so nothing is pre-existing in it.
                base_occurrences: 0,
            });
        }
        hits
    }

    /// Scan the source one committed change added or modified, at the pinned commit.
    ///
    /// The change is the committed delta of `base..head` — never worktree state — and
    /// the text comes from [`read_committed_files`], the committed-tree reader. The
    /// baseline is the base commit's version of the same file, compared by occurrence: a
    /// match is keyed by its rule and the normalized text of its line, the base's matches
    /// are counted the same way, and a head occurrence is kept only while it exceeds its
    /// count there. A match that merely moved is therefore pre-existing, while a second,
    /// different match of a rule the base already carried is a finding of its own. A path
    /// the change deleted is not read. A renamed path is read at its head path and
    /// its baseline at its base path, because Git's rename record does not say whether
    /// the content changed too. Only a source path of a covered language is asked for; a
    /// path the head commit does not carry as UTF-8 text is reported as unreadable, and a
    /// changed path whose *base* version is not readable text is reported as unbaselined
    /// ([`RuleScan::unbaselined`]) — nothing in it becomes a finding — instead of failing
    /// the module (D4). A Git failure is an error: that is the one real failure the module
    /// can hit.
    pub fn scan_change(repo: &Path, base: &str, head: &str) -> Result<RuleScan, Error> {
        let delta = read_commit_delta(repo, base, head)?;
        let mut wanted: Vec<Wanted> = Vec::new();
        let mut uncovered = Vec::new();
        for file in delta.files() {
            if matches!(file.change(), DeltaChange::Deleted) {
                continue;
            }
            if !crate::paths::is_source_code(file.path()) {
                continue;
            }
            let path = file.path().to_owned();
            match Language::of_path(&path) {
                Some(language) => wanted.push(Wanted {
                    baseline: match file.change() {
                        DeltaChange::Renamed => file.previous_path().map(str::to_owned),
                        _ => Some(path.clone()),
                    },
                    // A file the change adds has no base version, so it needs none: a rule
                    // that matches its head version is introduced by definition. Any
                    // other change has a base version, and it decides the baseline.
                    needs_baseline: !matches!(file.change(), DeltaChange::Added),
                    path,
                    language,
                }),
                None => uncovered.push(UncoveredSource {
                    language: language_name(&path).to_owned(),
                    path,
                }),
            }
        }
        let head_paths: Vec<String> = wanted.iter().map(|file| file.path.clone()).collect();
        let base_paths: Vec<String> = wanted
            .iter()
            .filter_map(|file| file.baseline.clone())
            .collect();
        let committed = read_committed_files(repo, delta.head(), &head_paths)?;
        let baseline = read_committed_files(repo, delta.base(), &base_paths)?;
        let mut files = Vec::new();
        let mut unreadable = Vec::new();
        let mut unbaselined = Vec::new();
        let mut hits = Vec::new();
        let mut pre_existing = 0;
        for file in wanted {
            let Some(text) = committed.files().get(&file.path) else {
                unreadable.push(file.path);
                continue;
            };
            let base_text = file
                .baseline
                .as_ref()
                .and_then(|baseline_path| baseline.files().get(baseline_path));
            if file.needs_baseline && base_text.is_none() {
                // The comparison needs the base version's occurrences; an unreadable base
                // version establishes nothing, so nothing in this file is reported
                // instead of reading silence as a clean baseline.
                unbaselined.push(file.path);
                continue;
            }
            // The base version's matches, counted by the rule and the line's normalized
            // text. A file the change adds has no base version, so nothing in it is
            // pre-existing and every match is a finding.
            let base_counts = match (file.baseline.as_deref(), base_text) {
                (Some(baseline_path), Some(base_text)) => {
                    occurrences(baseline_path, file.language, base_text)
                }
                _ => BTreeMap::new(),
            };
            let mut unconsumed = base_counts.clone();
            let lines: Vec<&str> = text.lines().collect();
            // In document order, so the base occurrences consume the earliest head ones
            // and the surplus the change introduced is reported at its own lines.
            for mut hit in scan_file(&file.path, file.language, text) {
                let line = lines.get(hit.line_start - 1).copied().unwrap_or_default();
                let key = (hit.rule.id, normalized_line(line));
                match unconsumed.get_mut(&key) {
                    Some(remaining) if *remaining > 0 => {
                        *remaining -= 1;
                        pre_existing += 1;
                        continue;
                    }
                    _ => {
                        hit.base_occurrences = base_counts.get(&key).copied().unwrap_or(0);
                        hits.push(hit);
                    }
                }
            }
            files.push(RuleFile {
                path: file.path,
                language: file.language,
            });
        }
        Ok(RuleScan {
            commit: delta.head().to_owned(),
            base: delta.base().to_owned(),
            files,
            uncovered,
            unreadable,
            unbaselined,
            hits,
            pre_existing,
        })
    }

    /// One covered source file the scan reads, and the base version that decides its
    /// baseline.
    struct Wanted {
        path: String,
        baseline: Option<String>,
        language: Language,
        needs_baseline: bool,
    }

    /// The matches one version of a file holds, counted by the rule that matched and the
    /// text of the line it matched.
    ///
    /// [`scan_file`] applies the catalog precedence, so a line two rules match is counted
    /// under the rule that is minted for it; the two versions of a file are therefore
    /// counted by the same key and a moved line compares equal.
    fn occurrences(
        path: &str,
        language: Language,
        text: &str,
    ) -> BTreeMap<(&'static str, String), usize> {
        let lines: Vec<&str> = text.lines().collect();
        let mut counts: BTreeMap<(&'static str, String), usize> = BTreeMap::new();
        for hit in scan_file(path, language, text) {
            let line = lines.get(hit.line_start - 1).copied().unwrap_or_default();
            *counts
                .entry((hit.rule.id, normalized_line(line)))
                .or_insert(0) += 1;
        }
        counts
    }

    /// The text a match is compared by: its whitespace runs collapsed and its ends
    /// trimmed, so a line that only moved or was re-indented is the same occurrence. It
    /// states no judgement of its own — two lines that differ in anything but whitespace
    /// are different occurrences.
    fn normalized_line(line: &str) -> String {
        line.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// The documentation module of FR-15 (S8): the change's external API read against the
/// repository's own documentation at the pinned commit.
///
/// **The subject is a declaration the change adds or modifies.** A changed source file of
/// a language this module reads is scanned for the declarations it makes public *to code
/// outside the module*, and nothing else is a subject: an internal helper is not reported
/// however little it is documented, because it is not the API this module answers about.
///
/// **An item this change did not touch is not its subject.** A declaration is the subject
/// of a run only when the change adds or modifies the line it sits on, or when the change
/// adds the file it sits in (nothing in an added file pre-existed). The line is read from
/// Git's own diff of the two committed trees ([`changed_line_ranges`]), so a declaration
/// that only moved because lines were inserted above it is context and not a change. An
/// item that already existed and was already undocumented is therefore not reported,
/// documented or not, and is not counted as judged evidence: this module answers what the
/// change published, never the repository's whole undocumented surface.
///
/// - TypeScript and JavaScript: a line at column one that begins `export ` and then,
///   after at most the modifiers `default`, `async`, `abstract` and `declare`, states one
///   of the declaration keywords `function`, `class`, `const`, `let`, `var`, `interface`,
///   `type`, `enum`, `namespace` or `module`. An exported route handler is an exported
///   symbol like any other. `export { … }`, `export * from …` and `export default` of an
///   expression name no declaration here and are not items.
/// - Rust: a line at column one that begins `pub ` exactly and then states one of the
///   keywords `fn`, `struct`, `enum`, `trait`, `const`, `static`, `type`, `mod` or
///   `union`, possibly after `unsafe`, `async`, `extern` (with its ABI string), `const`
///   before `fn` or `default`. `pub(crate)`, `pub(super)` and `pub(in …)` are not `pub `
///   and are not external; `pub use` re-exports a name declared elsewhere and is not a
///   declaration.
///
/// The item's name is the identifier that begins the token after that keyword, and its
/// range is the declaration's own line: the name is stated there, and the body is not
/// part of the API a reader documents. A declaration that carries no name — a nameless
/// default export — is not an item, because nothing can be searched for it.
///
/// **Only code is read.** The declaration rule runs over code, never over text. A per-file
/// state machine ([`code_lines`]) tracks block comments (`/* … */`, nested for Rust), line
/// comments, and strings and template literals across lines, and a line whose beginning
/// sits inside one of them is not code, so a declaration-shaped line there is never an
/// item. The machine is not a full grammar: regular-expression literals, `${ … }` inside a
/// template literal, and a Rust character literal holding a quote are the shapes it can
/// misread, and they are named where it is defined.
///
/// **Local sources first, and only.** The documentation this build reads is the
/// repository at the pinned commit: a documentation file the repository's own path
/// classifier names ([`PathKind::Documentation`]) or a `README` in any directory, and the
/// doc comment attached above the item's declaration. An item is documented when its own
/// doc comment documents it, or when a documentation file names it as a whole word; the
/// first mention in the file is the one quoted. One association is recorded per item:
/// its own doc comment when that is documentation, otherwise the nearest documentation
/// file that names it.
///
/// Only a doc-comment form (`///`, `//!`, `/** … */`) documents an item by attachment; a
/// plain `//` or `/* … */` comment is documentation only when its text names the item,
/// because an ordinary implementation comment is not a contract with a reader.
///
/// **Network is opt-in, and this build has no client.** Nothing here opens a socket or
/// shells out. The opt-in is a second decision beside the module's enablement, recorded
/// per repository (`analysis_modules.network`, schema seventeen) and defaulted off
/// everywhere: `analysis enable documentation --network` records it and
/// `analysis disable` clears it. With it on, a run reads nothing — no committed tree, no
/// document — and reports `failed` with [`NETWORK_ABSENT_REASON`], so no request is made
/// and nothing in the record claims a retrieval, a remote origin, an instant or a snippet
/// that did not happen.
///
/// **The recorded opt-in is part of the module's input state.** A judgement made with the
/// decision one way does not answer the question the other way asks, so turning it on or
/// off stales the module and invalidates the coverage units that judgement produced, in the
/// same call and exactly as a module version move does (D7). The result states the decision
/// that stands now, so a reader is never shown the reason a run recorded under the opposite
/// one, and the next run is what judges again.
///
/// **The version is never inferred.** Each association records the version the repository
/// declares at that commit for the item's language, and states the section it read it
/// from: the root `package.json`'s `version` for JavaScript and TypeScript, and for Rust
/// the root `Cargo.toml`'s `[package] version` — which wins whenever the package declares
/// one — or, only when the package delegates with `version.workspace = true` or declares
/// no version at all, its `[workspace.package] version`. A commit that carries no such
/// manifest, or one this build cannot read as text, states [`UNVERIFIABLE`] with the
/// reason instead.
///
/// **The recorded version is why a manifest is an input.** The version an association
/// states is read from the commit's manifest, so a manifest that changes after the judged
/// commit can change what the judgement should say; the module therefore declares the
/// configuration class it reads ([`READS`]) beside source and documentation.
///
/// **The budget is bounded** and each limit states what it left unread:
/// [`MAX_DOC_FILES`], [`MAX_SNIPPETS`] and [`MAX_SNIPPET_CHARS`] say why.
///
/// A budget bounds what a run stores, never what counts as documented: an item whose
/// mention the snippet budget left unrecorded is reported in the reason and never as a
/// finding. The file budget is the one limit that bounds what a run *read*, and it
/// therefore bounds what it may claim: when it leaves a single document the commit carries
/// unread, the run mints no undocumented-item finding at all and judges nothing about
/// missing documentation, because an item no read document names may be documented in the
/// one left out. Its reason states the cap, the count of unread documents, their paths, and
/// that the run judged nothing about missing documentation.
///
/// **An undocumented item is a proposal, never a proof.** It becomes one `proposed`
/// finding ([`ExternalItem::deduplication_key`]) whose detail states the item, its
/// declaration, what was searched, the version and the retrieval time, and that a name
/// appearing nowhere in the repository's documentation is not proof that the change is
/// wrong: the repository may document elsewhere, or not at all.
pub mod documentation {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use crate::Error;
    use crate::git::{
        DeltaChange, changed_line_ranges, commit_entry, list_committed_files, read_commit_delta,
        read_committed_files,
    };
    use crate::native::ModuleRead;
    use crate::native::rules::{Language, UncoveredSource, language_name};
    use crate::paths::{PathKind, is_source_code, path_kinds};

    /// The version of this module's rule set.
    ///
    /// It is the module's own version ([`super::ModuleDefinition::version`]) and covers
    /// everything that decides a judgement: the externality rule, the documentation
    /// sources searched, which declarations are subjects, the association rule, the budget
    /// and what it permits a run to claim, the version lookup and the finding's wording, and
    /// the network opt-in's path. It moved to two when the analyzer shipped — a store
    /// recorded under one was written by a build that read nothing at all — to three when
    /// the network opt-in became part of what the module is, so a judgement recorded under
    /// two was made by a build that could not answer an opt-in, and to four when the subject
    /// became the declaration the change adds or modifies, a run that left documents unread
    /// stopped judging missing documentation at all, and the externality rule began reading
    /// code only: each of those makes an earlier judgement describe something this build
    /// would not conclude.
    pub const RULE_SET_VERSION: u32 = 4;

    /// The classes of file this module reads, declared once for the registry.
    ///
    /// The item comes from source code and the mention from the repository's
    /// documentation, so those are two classes a judgement depends on: a change to either
    /// after the judged commit stales the unit and the module ([`ModuleRead`] states the
    /// mechanism).
    ///
    /// The third is configuration, and the manifest is why: every association records the
    /// version the repository declares at the judged commit, read from `package.json` or
    /// `Cargo.toml`, so a manifest that changed afterwards can change what the judgement
    /// should have said. A version bump therefore stales the judgement that recorded the
    /// old one, instead of leaving a stored version that describes no commit of this head.
    pub const READS: &[ModuleRead] = &[
        ModuleRead::Source,
        ModuleRead::Kind(PathKind::Documentation),
        ModuleRead::Kind(PathKind::Configuration),
    ];

    /// How many documentation files one run reads.
    ///
    /// Sixteen is what the nearest documentation of a change fits in: a change names one
    /// or a few items, and the documents that answer for them are the ones beside the
    /// changed files. Reading the rest of a large repository's prose would cost the run
    /// time and store a great deal a reader never needs, and every file past this budget
    /// is named in the reason instead of silently dropped.
    pub const MAX_DOC_FILES: usize = 16;

    /// How many associations one run records.
    ///
    /// Thirty-two covers a change that publishes a handful of names several times over,
    /// and bounds what one run stores when a single file exports a large surface. An
    /// association past the budget is named in the reason with the item and the document
    /// it was found in.
    pub const MAX_SNIPPETS: usize = 32;

    /// How many characters one snippet carries.
    ///
    /// A documented name normally sits on one line of prose; 240 characters is that line
    /// with room to spare and still a quote rather than a copy. A longer line is cut
    /// there, the association states that it was cut, and the path and line it names are
    /// what a reader follows to read the rest.
    pub const MAX_SNIPPET_CHARS: usize = 240;

    /// The origin every association this build records states.
    ///
    /// There is exactly one: the repository at the pinned commit. A network association
    /// would state another, which is why this build states none — see
    /// [`NETWORK_ABSENT_REASON`].
    pub const ORIGIN_LOCAL: &str = "local";

    /// The version statement an association makes when the repository declares none.
    ///
    /// It is a statement, never a guess: a version read from a tag, an installed package
    /// or a nearby manifest would claim what the commit does not say.
    pub const UNVERIFIABLE: &str = "unverifiable";

    /// The statement a run makes when the network opt-in is on.
    ///
    /// The opt-in is a decision a person records, so it is honoured as a decision and
    /// still answered honestly: this build ships no network client, so no request was
    /// made and no association claims one. What an opt-in would need is a client, a
    /// network policy the engine enforces and a bounded, verifiable retrieval — none of
    /// which this module adds.
    pub const NETWORK_ABSENT_REASON: &str = "the network opt-in is on, but this build ships \
         no documentation network client, so no request was made and nothing was retrieved \
         from the network; a network association would need a client, an enforced network \
         policy and a bounded retrieval contract, and the local sources this run reads are \
         the repository's own documentation at the pinned commit";

    /// The stable identifier the finding an undocumented item produces names.
    pub const UNDOCUMENTED_RULE: &str = "documentation/undocumented_external_api";

    /// The declaration keywords a JavaScript or TypeScript `export` may introduce.
    const JS_DECLARATIONS: &[&str] = &[
        "function",
        "class",
        "const",
        "let",
        "var",
        "interface",
        "type",
        "enum",
        "namespace",
        "module",
    ];

    /// The words that may stand between `export` and a JavaScript declaration keyword.
    const JS_MODIFIERS: &[&str] = &["default", "async", "abstract", "declare"];

    /// The declaration keywords a Rust `pub` item may introduce.
    const RUST_DECLARATIONS: &[&str] = &[
        "fn", "struct", "enum", "trait", "static", "type", "mod", "union",
    ];

    /// One documentation comment attached above a declaration.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DocComment {
        /// First line of the comment, 1-based.
        pub line_start: usize,
        /// Last line of the comment, 1-based.
        pub line_end: usize,
        /// The comment's text with its markers removed and its whitespace collapsed.
        pub text: String,
        /// True for a doc-comment form (`///`, `//!`, `/** … */`), false for a plain
        /// comment, which documents an item only when its text names the item.
        pub doc_form: bool,
    }

    /// One declaration a changed source file makes external to its own module.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ExternalItem {
        /// The documented name.
        pub name: String,
        /// Repository-relative path of the declaring file.
        pub path: String,
        /// The language the file was read as.
        pub language: Language,
        /// The declaration's line, 1-based.
        pub line_start: usize,
        /// The declaration's last line, 1-based. The name is stated on the first line, so
        /// this is that line.
        pub line_end: usize,
        /// The documentation comment attached above the declaration, when it has one.
        pub doc_comment: Option<DocComment>,
    }

    impl ExternalItem {
        /// The key the store deduplicates this item's finding by within one candidate.
        ///
        /// It binds the name, the path and the declaration's line range, so a rescan at
        /// the same commit names the same finding and a declaration that moves is a new
        /// one. It opens with [`super::native_key_prefix`], which is what attributes the
        /// finding to this module.
        pub fn deduplication_key(&self) -> String {
            format!(
                "{}{}:{}:{}-{}",
                super::native_key_prefix(super::ModuleId::Documentation),
                self.name,
                self.path,
                self.line_start,
                self.line_end
            )
        }

        /// The short title a report shows: the name, the path and the declaration's line.
        pub fn title(&self) -> String {
            format!(
                "{UNDOCUMENTED_RULE}: {}: {}:{}",
                self.name, self.path, self.line_start
            )
        }
    }

    /// The version the repository declares at one commit, or the statement that it
    /// declares none.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Version {
        /// The version a manifest at the commit declares, with the manifest that states it
        /// and the section it was read from.
        Declared {
            /// The manifest's repository-relative path.
            manifest: String,
            /// The section and field the version was read from, or `None` for a manifest
            /// that has no sections (`package.json`).
            section: Option<&'static str>,
            /// The version it declares, exactly as written.
            version: String,
        },
        /// The repository declares no version this build can read.
        Unverifiable {
            /// Why nothing is verifiable, in the words the association and a finding use.
            reason: String,
        },
    }

    impl Version {
        /// The statement an association or a finding makes about the version.
        pub fn statement(&self) -> String {
            match self {
                Version::Declared {
                    manifest,
                    section: Some(section),
                    version,
                } => format!("{version} (declared by {manifest} {section})"),
                Version::Declared {
                    manifest,
                    section: None,
                    version,
                } => format!("{version} (declared by {manifest})"),
                Version::Unverifiable { reason } => format!("{UNVERIFIABLE} ({reason})"),
            }
        }
    }

    /// One name documented by one local source.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Association {
        /// The documented name: the external item's own.
        pub name: String,
        /// Repository-relative path of the item's declaration.
        pub item_path: String,
        /// The declaration's line range.
        pub item_line_start: usize,
        pub item_line_end: usize,
        /// Repository-relative path of the document the name was found in, or the
        /// declaration's own path when the association is its attached doc comment.
        pub doc_path: String,
        /// The document's line range the snippet quotes.
        pub line_start: usize,
        pub line_end: usize,
        /// Always [`ORIGIN_LOCAL`] in this build.
        pub origin: &'static str,
        /// The run's UTC instant.
        pub retrieved_at: String,
        /// The version the repository declares at that commit.
        pub version: Version,
        /// The quoted documentation, cut at [`MAX_SNIPPET_CHARS`].
        pub snippet: String,
        /// True when the snippet was cut at [`MAX_SNIPPET_CHARS`].
        pub cut: bool,
    }

    impl Association {
        /// The statement this association makes, in the words the reason and the store use.
        pub fn statement(&self) -> String {
            let cut = if self.cut {
                format!(", snippet cut at {MAX_SNIPPET_CHARS} characters")
            } else {
                String::new()
            };
            format!(
                "`{}` declared at {}:{}-{} is documented at {}:{}-{} (origin {}, retrieved \
                 {}, version {}{cut}): {}",
                self.name,
                self.item_path,
                self.item_line_start,
                self.item_line_end,
                self.doc_path,
                self.line_start,
                self.line_end,
                self.origin,
                self.retrieved_at,
                self.version.statement(),
                self.snippet,
            )
        }
    }

    /// What one committed change holds for the documentation module.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DocumentationScan {
        commit: String,
        base: String,
        retrieved_at: String,
        items: Vec<ExternalItem>,
        associations: Vec<Association>,
        doc_files: Vec<String>,
        doc_files_available: usize,
        doc_files_left: Vec<String>,
        snippets_left: Vec<(String, String)>,
        documented_unrecorded: Vec<(String, String, usize)>,
        snippets_cut: usize,
        source_files: usize,
        unreadable: Vec<String>,
        doc_unreadable: Vec<String>,
        uncovered: Vec<UncoveredSource>,
        versions: BTreeMap<&'static str, Version>,
    }

    impl DocumentationScan {
        /// The full object id of the head commit the scan read.
        pub fn commit(&self) -> &str {
            &self.commit
        }

        /// The full object id of the base commit the change was read against.
        pub fn base(&self) -> &str {
            &self.base
        }

        /// The run's UTC instant, which every association records.
        pub fn retrieved_at(&self) -> &str {
            &self.retrieved_at
        }

        /// The external items the change declares, in path and line order.
        pub fn items(&self) -> &[ExternalItem] {
            &self.items
        }

        /// How many changed source files the scan read for declarations.
        pub fn source_files(&self) -> usize {
            self.source_files
        }

        /// The associations the scan recorded, in item order.
        pub fn associations(&self) -> &[Association] {
            &self.associations
        }

        /// The documentation files the scan read, in the order it read them.
        pub fn doc_files(&self) -> &[String] {
            &self.doc_files
        }

        /// The documentation files the commit carries, whether read or not.
        pub fn doc_files_available(&self) -> usize {
            self.doc_files_available
        }

        /// The documentation files left unread by [`MAX_DOC_FILES`].
        pub fn doc_files_left(&self) -> &[String] {
            &self.doc_files_left
        }

        /// Whether [`MAX_DOC_FILES`] left documentation the commit carries unread.
        ///
        /// It decides what a run may claim: an item no *read* document names may still be
        /// documented in a file the budget left out, so a run that left one unread
        /// establishes nothing about missing documentation and mints no undocumented-item
        /// finding. Only this file budget has that consequence; [`MAX_SNIPPETS`] and
        /// [`MAX_SNIPPET_CHARS`] bound what a run stores, never what counts as documented.
        pub fn documentation_left_unread(&self) -> bool {
            !self.doc_files_left.is_empty()
        }

        /// The associations left unrecorded by [`MAX_SNIPPETS`], as the item's name and
        /// the document it was found in.
        pub fn snippets_left(&self) -> &[(String, String)] {
            &self.snippets_left
        }

        /// How many snippets were cut at [`MAX_SNIPPET_CHARS`].
        pub fn snippets_cut(&self) -> usize {
            self.snippets_cut
        }

        /// The changed source paths the commit carries no readable text for.
        pub fn unreadable(&self) -> &[String] {
            &self.unreadable
        }

        /// The documentation files the commit carries no readable text for.
        pub fn doc_unreadable(&self) -> &[String] {
            &self.doc_unreadable
        }

        /// The changed source files in a language this module does not read.
        pub fn uncovered(&self) -> &[UncoveredSource] {
            &self.uncovered
        }

        /// The version the scan recorded for one language, when it recorded one.
        pub fn version(&self, language: Language) -> Option<&Version> {
            self.versions.get(language.name())
        }

        /// The external items no local source documents, in path and line order.
        ///
        /// An item whose documentation was found and left unrecorded by
        /// [`MAX_SNIPPETS`] is documented: the budget bounds what the run stores, never
        /// what counts as missing, so it is not listed here and the reason states it
        /// instead.
        ///
        /// A caller mints no finding from this list while
        /// [`Self::documentation_left_unread`] holds: the item may be documented in a
        /// document the file budget left unread, so the list is not a statement about
        /// documentation at all then.
        pub fn undocumented(&self) -> Vec<&ExternalItem> {
            self.items
                .iter()
                .filter(|item| {
                    let identity = |name: &str, path: &str, line: usize| {
                        name == item.name && path == item.path && line == item.line_start
                    };
                    !self.associations.iter().any(|association| {
                        identity(
                            &association.name,
                            &association.item_path,
                            association.item_line_start,
                        )
                    }) && !self
                        .documented_unrecorded
                        .iter()
                        .any(|(name, path, line)| identity(name, path, *line))
                })
                .collect()
        }

        /// The reason a completed run states: what it read, each association with its
        /// origin, retrieval time and version, and each shape of gap it left.
        ///
        /// It states a count of undocumented items only when the file budget read every
        /// document the commit carries; when it left one unread it says so, names the
        /// documents and the cap, and states that the run therefore judged nothing about
        /// missing documentation.
        pub fn summary(&self, new_findings: usize) -> String {
            let mut summary = format!(
                "read {} documentation file(s) of {} the commit carries and {} changed \
                 source file(s) declaring {} external item(s): {} association(s)",
                self.doc_files.len(),
                self.doc_files_available,
                self.source_files,
                self.items.len(),
                self.associations.len(),
            );
            if !self.documentation_left_unread() {
                summary.push_str(&format!(
                    ", {} item(s) with no local documentation",
                    self.undocumented().len()
                ));
            }
            summary.push_str(&format!(", {new_findings} new finding(s)"));
            for association in &self.associations {
                summary.push_str("; ");
                summary.push_str(&association.statement());
            }
            if !self.doc_files_left.is_empty() {
                summary.push_str(&format!(
                    "; {} documentation file(s) left unread after the {MAX_DOC_FILES}-file \
                     budget: {}",
                    self.doc_files_left.len(),
                    self.doc_files_left.join(", "),
                ));
                summary.push_str(
                    "; the run therefore judged nothing about missing documentation, because \
                     an item may be documented in a file the budget left unread, so no item \
                     is reported as undocumented",
                );
            }
            if !self.snippets_left.is_empty() {
                summary.push_str(&format!(
                    "; {} association(s) left unrecorded after the {MAX_SNIPPETS}-snippet \
                     budget: {}",
                    self.snippets_left.len(),
                    self.snippets_left
                        .iter()
                        .map(|(name, path)| format!("`{name}` in {path}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
            if self.snippets_cut > 0 {
                summary.push_str(&format!(
                    "; {} snippet(s) cut at the {MAX_SNIPPET_CHARS}-character budget, so each \
                     association states the document path and line to read the rest from",
                    self.snippets_cut,
                ));
            }
            if !self.doc_unreadable.is_empty() {
                summary.push_str(&format!(
                    "; {} documentation file(s) carry no readable text at the head commit: {}",
                    self.doc_unreadable.len(),
                    self.doc_unreadable.join(", "),
                ));
            }
            if !self.unreadable.is_empty() {
                summary.push_str(&format!(
                    "; {} changed source file(s) carry no readable text at the head commit: {}",
                    self.unreadable.len(),
                    self.unreadable.join(", "),
                ));
            }
            if !self.uncovered.is_empty() {
                summary.push_str(&format!(
                    "; {} source file(s) in a language this module does not read: {}",
                    self.uncovered.len(),
                    self.uncovered
                        .iter()
                        .map(|file| format!("`{}` ({})", file.path, file.language))
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
            summary
        }

        /// The reason an `unsupported` run states: why the change declares no external
        /// item this module can answer about, and the classes it read looking for one.
        pub fn unsupported_reason(&self) -> String {
            let classes = format!(
                "the classes it reads are {} (source for the item, documentation for the \
                 mention)",
                READS
                    .iter()
                    .map(|read| read.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let mut gaps = Vec::new();
            if !self.uncovered.is_empty() {
                gaps.push(format!(
                    "{} source file(s) in a language this module does not read: {}",
                    self.uncovered.len(),
                    self.uncovered
                        .iter()
                        .map(|file| format!("`{}` ({})", file.path, file.language))
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
            if !self.unreadable.is_empty() {
                gaps.push(format!(
                    "{} changed source file(s) carry no readable text at the head commit: {}",
                    self.unreadable.len(),
                    self.unreadable.join(", "),
                ));
            }
            if gaps.is_empty() {
                return format!(
                    "the change adds or modifies no external declaration, so there is no API \
                     for this module to document: a declaration is the subject only when the \
                     change adds or modifies its line, or adds the file it sits in; {classes}"
                );
            }
            format!(
                "the change gives this module no external item it can read: {}; {classes}",
                gaps.join("; ")
            )
        }

        /// The stored detail for one undocumented item.
        ///
        /// It states what the scan established and nothing more: the item, its
        /// declaration, the documentation sources it searched, the version the repository
        /// declares, the run's instant, and a standing note that a name nothing names is
        /// not proof the change is wrong — the repository may document elsewhere, or not
        /// at all.
        pub fn detail(&self, item: &ExternalItem, module_version: u32) -> String {
            let version = self
                .versions
                .get(item.language.name())
                .map(Version::statement)
                .unwrap_or_else(|| format!("{UNVERIFIABLE} (no manifest this build reads)"));
            let mut searched = format!(
                "searched: {} documentation file(s) at the commit, the doc comment attached \
                 above the declaration, and a README beside the file and in its ancestors",
                self.doc_files.len(),
            );
            if !self.doc_files.is_empty() {
                searched.push_str(&format!(" — {}", self.doc_files.join(", ")));
            }
            if !self.doc_files_left.is_empty() {
                searched.push_str(&format!(
                    "; {} further documentation file(s) were left unread after the \
                     {MAX_DOC_FILES}-file budget",
                    self.doc_files_left.len(),
                ));
            }
            format!(
                "origin: native\n\
                 module: documentation version {module_version}\n\
                 rule_set: {RULE_SET_VERSION}\n\
                 rule: {UNDOCUMENTED_RULE}\n\
                 item: {}\n\
                 path: {}\n\
                 lines: {}-{}\n\
                 language: {}\n\
                 {searched}\n\
                 found: no documentation this run read names `{}`\n\
                 version: {version}\n\
                 retrieved: {}\n\
                 note: a name appearing nowhere in the repository's documentation is not \
                 proof that the change is wrong",
                item.name,
                item.path,
                item.line_start,
                item.line_end,
                item.language.name(),
                item.name,
                self.retrieved_at,
            )
        }
    }

    /// Whether `path` is a documentation file this module searches.
    ///
    /// It is what the repository's own path classifier calls documentation
    /// ([`PathKind::Documentation`]), which includes a `README` in any directory as of
    /// the rule that classifier states, so a change this module reads is exactly a change
    /// its declared reads cover.
    pub fn is_documentation(path: &str) -> bool {
        path_kinds(path).contains(&PathKind::Documentation)
    }

    /// The version the committed text of `manifest` declares, or why it declares none.
    ///
    /// Only the two manifests the FR-15 row names are read, and only for a literal
    /// version: `package.json`'s top-level `version` string and `Cargo.toml`'s own.
    ///
    /// A Cargo manifest states a version in one of three shapes, and which one it used is
    /// part of the answer ([`Version::Declared::section`]): `[package] version` wins
    /// whenever the package declares it, because the workspace's version is another
    /// package's; a package that writes `version.workspace = true` delegates the field and
    /// reads `[workspace.package] version`; and a package that declares no version at all
    /// is read the same way. Anything else — an absent field, a shape this build does not
    /// decode — is [`Version::Unverifiable`] with the reason, because a version read from
    /// a tag or an installed package is a guess.
    pub fn version_in(manifest: &str, text: &str) -> Version {
        let name = manifest.rsplit('/').next().unwrap_or(manifest);
        if name.eq_ignore_ascii_case("package.json") {
            let document = match super::dependencies::json::parse(text) {
                Ok(document) => document,
                Err(detail) => {
                    return Version::Unverifiable {
                        reason: format!("`{manifest}` could not be read: {detail}"),
                    };
                }
            };
            return match document.member("version").and_then(|node| node.as_str()) {
                Some(version) => Version::Declared {
                    manifest: manifest.to_owned(),
                    section: None,
                    version: version.to_owned(),
                },
                None => Version::Unverifiable {
                    reason: format!("`{manifest}` declares no version"),
                },
            };
        }
        if name.eq_ignore_ascii_case("Cargo.toml") {
            let mut section = "";
            let mut package: Option<String> = None;
            let mut workspace: Option<String> = None;
            let mut delegates: Option<bool> = None;
            for (index, line) in text.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.starts_with('[') && trimmed.ends_with(']') {
                    section = trimmed;
                    continue;
                }
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if section != "[package]" && section != "[workspace.package]" {
                    continue;
                }
                match super::dependencies::toml_field(trimmed, "version", index + 1) {
                    Ok(Some(value)) => {
                        let slot = if section == "[package]" {
                            &mut package
                        } else {
                            &mut workspace
                        };
                        if slot.is_none() {
                            *slot = Some(value);
                        }
                    }
                    Ok(None) => {
                        // `version.workspace = true` is a `[package]` line, and it is what
                        // makes the workspace's version this package's own.
                        if section == "[package]"
                            && let Some(delegated) = workspace_delegation(trimmed)
                        {
                            delegates = Some(delegated);
                        }
                    }
                    Err(detail) => {
                        return Version::Unverifiable {
                            reason: format!("`{manifest}` could not be read: {detail}"),
                        };
                    }
                }
            }
            let declared = |section: &'static str, version: String| Version::Declared {
                manifest: manifest.to_owned(),
                section: Some(section),
                version,
            };
            if let Some(version) = package {
                return declared("[package] version", version);
            }
            return match (workspace, delegates) {
                (Some(version), Some(true)) => {
                    declared("[package] version.workspace = true", version)
                }
                (Some(version), _) => declared("[workspace.package] version", version),
                (None, Some(true)) => Version::Unverifiable {
                    reason: format!(
                        "`{manifest}` delegates its version to a workspace that declares none"
                    ),
                },
                (None, _) => Version::Unverifiable {
                    reason: format!("`{manifest}` declares no version"),
                },
            };
        }
        Version::Unverifiable {
            reason: format!("`{manifest}` is no manifest this build reads a version from"),
        }
    }

    /// Whether one `[package]` line delegates the version to the workspace, and whether it
    /// delegates at all: `version.workspace = true` is what makes
    /// `[workspace.package] version` this package's, while any other literal there states
    /// that the package does not.
    fn workspace_delegation(line: &str) -> Option<bool> {
        let rest = line.strip_prefix("version.workspace")?;
        let rest = rest.trim_start().strip_prefix('=')?;
        // A trailing comment is not part of the literal.
        let literal = rest.split('#').next().unwrap_or_default().trim();
        Some(literal == "true")
    }

    /// The external items `text` declares, in line order.
    ///
    /// The rule is the module's own and is stated in full there: a line at column one
    /// that makes a module-level declaration public, with the name the declaration states.
    /// Only a line that begins in code is read ([`code_lines`] states what that means), so a
    /// declaration-shaped line inside a comment, a string or a template literal is text.
    pub fn external_items(path: &str, language: Language, text: &str) -> Vec<ExternalItem> {
        let lines: Vec<&str> = text
            .lines()
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let code = code_lines(&lines, language);
        let mut items = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if !code[index] {
                continue;
            }
            let Some(name) = declaration(line, language) else {
                continue;
            };
            let number = index + 1;
            items.push(ExternalItem {
                name,
                path: path.to_owned(),
                language,
                line_start: number,
                line_end: number,
                doc_comment: doc_comment_above(&lines, index),
            });
        }
        items
    }

    /// The lexical state one source line carries into the next.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Lex {
        /// Ordinary code.
        Code,
        /// Inside a block comment; the depth is what a Rust comment nests with, and one
        /// everywhere else.
        Comment(u32),
        /// Inside a string or a template literal that spans lines.
        Quoted {
            /// What closes it.
            close: Close,
            /// Whether the previous character was a backslash escaping this one.
            escaped: bool,
        },
    }

    /// What closes a string or a template literal.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Close {
        /// A quote character with backslash escapes: a Rust string, a JavaScript string or
        /// a JavaScript template literal.
        Escaped(char),
        /// A Rust raw string: a `"` followed by this many `#`s, with no escapes.
        Raw(usize),
    }

    /// Whether each line of `lines` begins in code, rather than inside a comment, a string
    /// or a template literal.
    ///
    /// The machine reads the whole file in order, so a construct that opens on one line and
    /// closes on another is tracked across the lines between them: block comments (`/* … */`,
    /// nesting for Rust), line comments (which end with their line), Rust strings — including
    /// raw strings, which carry no escapes — and JavaScript template literals. A line that
    /// opens with `/*` is code by this rule and still cannot satisfy the column-one
    /// declaration rule, so the two together decide what is a declaration.
    ///
    /// **What it does not understand**, and may therefore misread in either direction:
    /// regular-expression literals in JavaScript and TypeScript (a `/` that opens a pattern,
    /// or an unmatched `/*` inside one, loses the tracking), an unescaped backtick inside a
    /// `${ … }` expression of a template literal, a Rust character literal that holds a quote
    /// (`'"'` reads as a string opener), and a JavaScript `'` or `"` string written across a
    /// line. Each is a shape the module accepts as unread rather than parsing a whole
    /// grammar.
    pub(super) fn code_lines(lines: &[&str], language: Language) -> Vec<bool> {
        let mut state = Lex::Code;
        let mut code = Vec::with_capacity(lines.len());
        for line in lines {
            code.push(matches!(state, Lex::Code));
            state = scan_line(line, language, state).0;
        }
        code
    }

    /// The code text of each line: every character a comment, a string or a template literal
    /// carries is replaced by a space, and the code around it stays where it was.
    ///
    /// A line that begins inside one of them keeps only what follows its closing delimiter,
    /// which is what a caller matching literal fragments in code needs: a route-shaped line in
    /// a comment or inside a string is text, and neighbouring code on the same line is still
    /// code. One walk decides this and [`code_lines`], so the two readings cannot disagree.
    ///
    /// The mask has the limits [`code_lines`] states, and one of its own: a delimiter that
    /// splits a shape (`app./**/get(`) is masked, so the shape reads as code around a comment
    /// and is not matched. Both are accepted as "unread rather than a whole grammar".
    pub(super) fn code_text(lines: &[&str], language: Language) -> Vec<String> {
        let mut state = Lex::Code;
        let mut text = Vec::with_capacity(lines.len());
        for line in lines {
            let (next, masked) = scan_line(line, language, state);
            text.push(masked);
            state = next;
        }
        text
    }

    /// The state one line leaves behind, given the state it opened in, and the line's code
    /// text with comments, strings and template literals masked to spaces.
    ///
    /// One walk produces both: the state decides [`code_lines`] and the masked text decides
    /// [`code_text`], so a line read as code and a line whose characters survive the mask are
    /// the same decision.
    fn scan_line(line: &str, language: Language, mut state: Lex) -> (Lex, String) {
        let template = matches!(language, Language::TypeScript | Language::JavaScript);
        let raw = matches!(language, Language::Rust);
        let characters: Vec<char> = line.chars().collect();
        let mut masked = String::with_capacity(line.len());
        let mut index = 0;
        while index < characters.len() {
            let character = characters[index];
            let next = characters.get(index + 1).copied();
            match state {
                Lex::Comment(depth) => {
                    masked.push(' ');
                    if character == '*' && next == Some('/') {
                        masked.push(' ');
                        state = if depth <= 1 {
                            Lex::Code
                        } else {
                            Lex::Comment(depth - 1)
                        };
                        index += 2;
                    } else if raw && character == '/' && next == Some('*') {
                        masked.push(' ');
                        state = Lex::Comment(depth + 1);
                        index += 2;
                    } else {
                        index += 1;
                    }
                }
                Lex::Quoted { close, escaped } => {
                    masked.push(' ');
                    if escaped {
                        state = Lex::Quoted {
                            close,
                            escaped: false,
                        };
                        index += 1;
                        continue;
                    }
                    match close {
                        Close::Escaped(_) if character == '\\' => {
                            state = Lex::Quoted {
                                close,
                                escaped: true,
                            };
                            index += 1;
                        }
                        Close::Escaped(quote) if character == quote => {
                            state = Lex::Code;
                            index += 1;
                        }
                        Close::Raw(hashes)
                            if character == '"'
                                && characters.get(index + 1..index + 1 + hashes).is_some_and(
                                    |window| window.iter().all(|character| *character == '#'),
                                ) =>
                        {
                            for _ in 0..hashes {
                                masked.push(' ');
                            }
                            state = Lex::Code;
                            index += 1 + hashes;
                        }
                        _ => index += 1,
                    }
                }
                Lex::Code => {
                    if character == '/' && next == Some('/') {
                        // A line comment ends with its line, so nothing after it is read: it is
                        // masked to the end and the state stays code.
                        for _ in index..characters.len() {
                            masked.push(' ');
                        }
                        return (Lex::Code, masked);
                    }
                    if character == '/' && next == Some('*') {
                        masked.push(' ');
                        masked.push(' ');
                        state = Lex::Comment(1);
                        index += 2;
                        continue;
                    }
                    let close = if template && character == '`' {
                        Some(Close::Escaped('`'))
                    } else if template && character == '\'' {
                        Some(Close::Escaped('\''))
                    } else if character == '"' {
                        match raw.then(|| raw_string_hashes(&characters, index)) {
                            Some(Some(hashes)) => Some(Close::Raw(hashes)),
                            _ => Some(Close::Escaped('"')),
                        }
                    } else {
                        None
                    };
                    match close {
                        Some(close) => {
                            masked.push(' ');
                            state = Lex::Quoted {
                                close,
                                escaped: false,
                            };
                            index += 1;
                        }
                        None => {
                            masked.push(character);
                            index += 1;
                        }
                    }
                }
            }
        }
        // A JavaScript `'` or `"` string ends with its line: carrying the state would read
        // the next line as prose, which it is not.
        let state = match state {
            Lex::Quoted {
                close: Close::Escaped('\'' | '"'),
                ..
            } if template => Lex::Code,
            other => other,
        };
        (state, masked)
    }

    /// How many `#`s precede the `"` at `index` when it opens a Rust raw string, or `None`
    /// when the quote belongs to an ordinary string.
    fn raw_string_hashes(characters: &[char], index: usize) -> Option<usize> {
        let mut hashes = 0;
        while index > hashes && characters[index - 1 - hashes] == '#' {
            hashes += 1;
        }
        let prefix = index.checked_sub(hashes + 1)?;
        let before = prefix.checked_sub(1).and_then(|at| characters.get(at));
        (characters[prefix] == 'r'
            && before.is_none_or(|character| !character.is_alphanumeric() && *character != '_'))
        .then_some(hashes)
    }

    /// The name one line declares as external to its module, or `None`.
    fn declaration(line: &str, language: Language) -> Option<String> {
        match language {
            Language::TypeScript | Language::JavaScript => js_declaration(line),
            Language::Rust => rust_declaration(line),
        }
    }

    /// The name a JavaScript or TypeScript `export` line declares.
    fn js_declaration(line: &str) -> Option<String> {
        let rest = line.strip_prefix("export ")?;
        let mut tokens = rest.split_whitespace();
        let mut token = tokens.next()?;
        while JS_MODIFIERS.contains(&token) {
            token = tokens.next()?;
        }
        if !JS_DECLARATIONS.contains(&token) {
            return None;
        }
        let name = identifier(tokens.next()?);
        (!name.is_empty()).then_some(name)
    }

    /// The name a Rust `pub` line declares.
    ///
    /// `pub(crate)`, `pub(super)` and `pub(in …)` do not begin `pub ` and are therefore
    /// not external, and `pub use` re-exports a name declared elsewhere instead of
    /// declaring one here.
    fn rust_declaration(line: &str) -> Option<String> {
        let rest = line.strip_prefix("pub ")?;
        let mut tokens = rest.split_whitespace();
        loop {
            let token = tokens.next()?;
            match token {
                "unsafe" | "async" | "extern" | "default" => {
                    if token == "extern" {
                        // An ABI string sits between `extern` and `fn`.
                        if tokens
                            .clone()
                            .next()
                            .is_some_and(|next| next.starts_with('"'))
                        {
                            tokens.next();
                        }
                    }
                }
                "const" => {
                    let next = tokens.next()?;
                    let name = if next == "fn" {
                        identifier(tokens.next()?)
                    } else {
                        identifier(next)
                    };
                    return (!name.is_empty()).then_some(name);
                }
                _ if RUST_DECLARATIONS.contains(&token) => {
                    let name = identifier(tokens.next()?);
                    return (!name.is_empty()).then_some(name);
                }
                _ => return None,
            }
        }
    }

    /// The identifier one token begins, with a Rust raw-identifier prefix removed.
    fn identifier(token: &str) -> String {
        let token = token.strip_prefix("r#").unwrap_or(token);
        token
            .chars()
            .take_while(|character| character.is_alphanumeric() || matches!(character, '_' | '$'))
            .collect()
    }

    /// The documentation comment attached above the declaration on `index`, when it has
    /// one.
    ///
    /// The block is the contiguous run of comment lines immediately above the
    /// declaration, with attribute lines skipped, because a Rust doc comment normally sits
    /// above the attributes. It is one comment block only when every line of the run is a
    /// `//` comment, or the run opens with `/*` and closes with `*/`: a line of code that
    /// happens to begin with `*` is then never read as a comment. A blank line, a line of
    /// code or the start of the file detaches the block.
    fn doc_comment_above(lines: &[&str], index: usize) -> Option<DocComment> {
        let mut run: Vec<(usize, &str)> = Vec::new();
        let mut number = index;
        while number > 0 {
            let trimmed = lines[number - 1].trim();
            if trimmed.starts_with("#[") || trimmed.starts_with("#![") {
                number -= 1;
                continue;
            }
            if trimmed.is_empty()
                || !(trimmed.starts_with("//")
                    || trimmed.starts_with("/*")
                    || trimmed.starts_with('*'))
            {
                break;
            }
            run.push((number, trimmed));
            number -= 1;
        }
        if run.is_empty() {
            return None;
        }
        run.reverse();
        let first = run.first()?.1;
        let last = run.last()?.1;
        let line_comment = run.iter().all(|(_, text)| text.starts_with("//"));
        let block_comment = first.starts_with("/*") && last.contains("*/");
        if !line_comment && !block_comment {
            return None;
        }
        let text = run
            .iter()
            .map(|(_, text)| strip_comment_marker(text))
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if text.is_empty() {
            return None;
        }
        let doc_form = if line_comment {
            run.iter()
                .any(|(_, text)| text.starts_with("///") || text.starts_with("//!"))
        } else {
            first.starts_with("/**")
        };
        Some(DocComment {
            line_start: run.first()?.0,
            line_end: run.last()?.0,
            text,
            doc_form,
        })
    }

    /// The text of one comment line, with its marker removed.
    fn strip_comment_marker(trimmed: &str) -> String {
        let mut text = trimmed;
        for marker in ["///", "//!", "/**", "/*", "*/", "//", "*"] {
            if let Some(rest) = text.strip_prefix(marker) {
                text = rest;
                break;
            }
        }
        text.trim().to_owned()
    }

    /// The first line of `text` that names `name`, with its number and text.
    fn mention(text: &str, name: &str) -> Option<(usize, String)> {
        text.lines()
            .enumerate()
            .find(|(_, line)| names(line, name))
            .map(|(index, line)| {
                (
                    index + 1,
                    line.strip_suffix('\r').unwrap_or(line).trim().to_owned(),
                )
            })
    }

    /// Whether `text` names `name` where the name starts and ends at a character an
    /// identifier does not carry, so `item1` is not named by `item10`.
    pub(super) fn names(text: &str, name: &str) -> bool {
        let identifier_character =
            |character: char| character.is_alphanumeric() || matches!(character, '_' | '$');
        let mut from = 0;
        while let Some(index) = text[from..].find(name) {
            let start = from + index;
            let end = start + name.len();
            let starts = text[..start]
                .chars()
                .next_back()
                .is_none_or(|character| !identifier_character(character));
            let ends = text[end..]
                .chars()
                .next()
                .is_none_or(|character| !identifier_character(character));
            if starts && ends {
                return true;
            }
            from = end;
        }
        false
    }

    /// One snippet and whether the character budget cut it.
    fn cut_snippet(text: &str) -> (String, bool) {
        let trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if trimmed.chars().count() <= MAX_SNIPPET_CHARS {
            return (trimmed, false);
        }
        (trimmed.chars().take(MAX_SNIPPET_CHARS).collect(), true)
    }

    /// The manifest that declares the version of one language's repository.
    fn manifest_of(language: Language) -> &'static str {
        match language {
            Language::TypeScript | Language::JavaScript => "package.json",
            Language::Rust => "Cargo.toml",
        }
    }

    /// The directory segments of `path`.
    fn directories(path: &str) -> Vec<&str> {
        let mut segments: Vec<&str> = path.split('/').collect();
        segments.pop();
        segments
    }

    /// How far `path`'s directory is from the nearest directory an item is declared in:
    /// the number of path segments the two do not share.
    fn proximity(path: &str, item_directories: &[Vec<&str>]) -> usize {
        let mine = directories(path);
        item_directories
            .iter()
            .map(|theirs| {
                let shared = mine
                    .iter()
                    .zip(theirs.iter())
                    .take_while(|(left, right)| left == right)
                    .count();
                mine.len() + theirs.len() - 2 * shared
            })
            .min()
            .unwrap_or(0)
    }

    /// Read the external items one committed change declares and the local documentation
    /// that names them, at the pinned commit.
    ///
    /// The change is the committed delta of `base..head` — never worktree state — and the
    /// text comes from [`read_committed_files`], the committed-tree reader. Only a source
    /// path of a language this module reads is asked for; a path the head commit does not
    /// carry as UTF-8 text is named rather than failed on (D4). The documentation is every
    /// file the commit carries that the classifier calls documentation, read in
    /// proximity order up to [`MAX_DOC_FILES`], and each item's own attached comment. The
    /// version comes from the root manifest of the item's language. A Git failure is an
    /// error: that is the one real failure the module can hit.
    pub fn scan_change(
        repo: &Path,
        base: &str,
        head: &str,
        retrieved_at: &str,
    ) -> Result<DocumentationScan, Error> {
        let delta = read_commit_delta(repo, base, head)?;
        let mut wanted: Vec<(String, Language, DeltaChange, Option<String>)> = Vec::new();
        let mut uncovered = Vec::new();
        for file in delta.files() {
            if matches!(file.change(), DeltaChange::Deleted) {
                continue;
            }
            if !is_source_code(file.path()) {
                continue;
            }
            let path = file.path().to_owned();
            match Language::of_path(&path) {
                Some(language) => wanted.push((
                    path,
                    language,
                    file.change(),
                    file.previous_path().map(str::to_owned),
                )),
                None => uncovered.push(UncoveredSource {
                    language: language_name(&path).to_owned(),
                    path,
                }),
            }
        }
        let head_paths: Vec<String> = wanted.iter().map(|wanted| wanted.0.clone()).collect();
        let committed = read_committed_files(repo, delta.head(), &head_paths)?;
        let mut items = Vec::new();
        let mut unreadable = Vec::new();
        let mut source_files = 0;
        let mut languages: BTreeSet<Language> = BTreeSet::new();
        for (path, language, change, previous) in wanted {
            let Some(text) = committed.files().get(&path) else {
                unreadable.push(path);
                continue;
            };
            source_files += 1;
            // The subject is the declaration this change adds or modifies, or any
            // declaration of a file it adds. An item on a line the change left alone is
            // not what this run answers about, so it is not read as one.
            let ranges = if matches!(change, DeltaChange::Added) {
                None
            } else {
                Some(changed_line_ranges(
                    repo,
                    delta.base(),
                    delta.head(),
                    &path,
                    previous.as_deref(),
                )?)
            };
            let found: Vec<ExternalItem> = external_items(&path, language, text)
                .into_iter()
                .filter(|item| match &ranges {
                    None => true,
                    Some(ranges) => ranges
                        .iter()
                        .any(|(start, end)| item.line_start >= *start && item.line_start <= *end),
                })
                .collect();
            if !found.is_empty() {
                languages.insert(language);
            }
            items.extend(found);
        }
        items.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then(left.line_start.cmp(&right.line_start))
        });

        let manifests: Vec<String> = languages
            .iter()
            .map(|language| manifest_of(*language).to_owned())
            .collect();
        let manifest_texts = read_committed_files(repo, delta.head(), &manifests)?;
        let mut versions: BTreeMap<&'static str, Version> = BTreeMap::new();
        for language in &languages {
            let manifest = manifest_of(*language);
            let version = match manifest_texts.files().get(manifest) {
                Some(text) => version_in(manifest, text),
                // A manifest the commit carries but this build cannot read as text is not
                // an absent manifest: the file is there, and calling it absent would
                // misdescribe the commit.
                None => match commit_entry(repo, delta.head(), manifest)? {
                    Some(entry) if entry.is_regular_file() => Version::Unverifiable {
                        reason: format!("the manifest at {manifest} is not readable text"),
                    },
                    _ => Version::Unverifiable {
                        reason: format!(
                            "the commit carries no `{manifest}` at the repository root"
                        ),
                    },
                },
            };
            versions.insert(language.name(), version);
        }

        let mut doc_files_available = 0;
        let mut doc_files: Vec<String> = Vec::new();
        let mut doc_files_left: Vec<String> = Vec::new();
        if !items.is_empty() {
            let item_directories: Vec<Vec<&str>> =
                items.iter().map(|item| directories(&item.path)).collect();
            let mut candidates: Vec<String> = list_committed_files(repo, delta.head())?
                .into_iter()
                .map(|entry| entry.path)
                .filter(|path| is_documentation(path))
                .collect();
            doc_files_available = candidates.len();
            candidates.sort_by(|left, right| {
                proximity(left, &item_directories)
                    .cmp(&proximity(right, &item_directories))
                    .then(left.cmp(right))
            });
            for (index, path) in candidates.into_iter().enumerate() {
                if index < MAX_DOC_FILES {
                    doc_files.push(path);
                } else {
                    doc_files_left.push(path);
                }
            }
        }
        let doc_texts = read_committed_files(repo, delta.head(), &doc_files)?;
        let doc_unreadable: Vec<String> = doc_files
            .iter()
            .filter(|path| !doc_texts.files().contains_key(*path))
            .cloned()
            .collect();

        let mut associations: Vec<Association> = Vec::new();
        let mut snippets_left: Vec<(String, String)> = Vec::new();
        let mut documented_unrecorded: Vec<(String, String, usize)> = Vec::new();
        let mut snippets_cut = 0;
        for item in &items {
            let version =
                versions
                    .get(item.language.name())
                    .cloned()
                    .unwrap_or(Version::Unverifiable {
                        reason: "the repository declares no version for this language".to_owned(),
                    });
            let found = own_documentation(item).or_else(|| {
                doc_files.iter().find_map(|path| {
                    let text = doc_texts.files().get(path)?;
                    let (line, line_text) = mention(text, &item.name)?;
                    let (snippet, cut) = cut_snippet(&line_text);
                    Some((path.clone(), line, line, snippet, cut))
                })
            });
            let Some((doc_path, line_start, line_end, snippet, cut)) = found else {
                continue;
            };
            if associations.len() >= MAX_SNIPPETS {
                documented_unrecorded.push((item.name.clone(), item.path.clone(), item.line_start));
                snippets_left.push((item.name.clone(), doc_path));
                continue;
            }
            if cut {
                snippets_cut += 1;
            }
            associations.push(Association {
                name: item.name.clone(),
                item_path: item.path.clone(),
                item_line_start: item.line_start,
                item_line_end: item.line_end,
                doc_path,
                line_start,
                line_end,
                origin: ORIGIN_LOCAL,
                retrieved_at: retrieved_at.to_owned(),
                version,
                snippet,
                cut,
            });
        }

        Ok(DocumentationScan {
            commit: delta.head().to_owned(),
            base: delta.base().to_owned(),
            retrieved_at: retrieved_at.to_owned(),
            items,
            associations,
            doc_files,
            doc_files_available,
            doc_files_left,
            snippets_left,
            documented_unrecorded,
            snippets_cut,
            source_files,
            unreadable,
            doc_unreadable,
            uncovered,
            versions,
        })
    }

    /// The documentation an item carries itself, when its attached comment documents it.
    ///
    /// A doc-comment form documents the item it is attached to, so its text need not
    /// repeat the name; a plain comment documents it only when its text names the item,
    /// because an ordinary implementation comment is not a contract with a reader.
    fn own_documentation(item: &ExternalItem) -> Option<(String, usize, usize, String, bool)> {
        let comment = item.doc_comment.as_ref()?;
        if !comment.doc_form && !names(&comment.text, &item.name) {
            return None;
        }
        let (snippet, cut) = cut_snippet(&comment.text);
        Some((
            item.path.clone(),
            comment.line_start,
            comment.line_end,
            snippet,
            cut,
        ))
    }
}

/// The tests module of FR-15 (S9): the static associations between a change's tests and
/// its production code.
///
/// **It executes nothing and infers nothing.** No project code, no test runner, no build
/// tool and no shell command is started, and no test result is read from anywhere: the
/// one entry point ([`tests::scan_change`]) reads the committed delta and committed
/// blobs and returns. A static association says nothing about whether a test ran or
/// passed, and neither does the absence of one; the module states that in every reason
/// and in every finding it writes ([`tests::ASSOCIATION_NOTE`]).
///
/// **What a test file is** ([`tests::is_test_file`]): the repository's own path
/// classifier calls it a test *and* the source classifier reads its extension. The
/// classifier's rule is `tests/`, `test/`, `__tests__/`, `spec/` or `specs/` as a
/// directory component, or a file name carrying `.test.`, `.spec.`, `_test.` or
/// `_spec.`, so a Rust integration test under `tests/` and a TypeScript `*.test.ts` are
/// both test files and `tests/fixtures/sample.json` is a fixture. A Rust source file
/// that carries a `#[cfg(test)]` module is read as a test file too, because its tests
/// live in it.
///
/// **What a declaration is** ([`tests::declarations_of`]): a line of code whose first
/// token is a declaration keyword whose next identifier is the declared name. TypeScript
/// and JavaScript read `function`, `class`, `const`, `let`, `var`, `interface`, `type`,
/// `enum`, `namespace` and `module` (with `export`, `default`, `declare`, `abstract` and
/// `async` as modifiers), and Rust reads `fn`, `struct`, `enum`, `trait`, `static`,
/// `type`, `mod` and `union` (with `pub`, `unsafe`, `async`, `default`, `extern` and
/// `const fn` as modifiers). A line that opens inside a comment, a string or a template
/// literal is text, never a declaration ([`documentation::code_lines`]).
///
/// **What an association is** ([`tests::Association`]): a changed test file of the
/// change and a changed production file of the change are associated when the test's
/// committed text names a whole identifier the production file declares, or when the two
/// sit beside each other by the naming convention `tests::beside` states. Names are
/// matched as text, so an import, a call, a type reference and a mention in a comment
/// all count the same; the module never claims which one it saw, and never claims the
/// test covers the declaration.
///
/// **What it deliberately does not associate.** A dynamic import or a module path built
/// at runtime associates only when some declared name appears literally in the test's
/// text. Re-exports, generated tests and snapshot data are read as text like anything
/// else. A test file the head commit carries but this build cannot read as UTF-8 text
/// may name any declaration, so no gap of either kind is established while one exists —
/// not a production file no test names, and not a deleted production file a test is
/// associated with — and a pass is not established either. A production file whose
/// declarations this build does not read (a
/// language outside [`rules::Language`], a declaration shape the reader misses, a file
/// of only statements) produces no gap, and the reason names it. A `#[cfg(all(test, …))]`
/// attribute and a `#[test]` function in a file without `#[cfg(test)]` are not read as an
/// inline test module.
///
/// **What it reports.** Two gaps can be established mechanically, and only these: a
/// changed production file whose declarations no changed test file names and which no
/// changed test sits beside ([`tests::GAP_RULE`]), and a changed test associated with a
/// production file the change deletes ([`tests::DELETED_RULE`]). Each becomes one
/// `proposed` finding and is what its check's failure rests on; the check is judged
/// `passed` only when the module read every changed production file it covers and found
/// no gap, and never otherwise (D1).
pub mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use crate::Error;
    use crate::git::{DeltaChange, read_commit_delta, read_committed_files};
    use crate::native::ModuleRead;
    use crate::native::documentation::{code_lines, names};
    use crate::native::rules::{Language, UncoveredSource, language_name};
    use crate::paths::{PathKind, TEST_DIRECTORIES, TEST_NAMES, is_source_code, path_kinds};

    /// The version of this module's rule set.
    ///
    /// It is the module's own version ([`super::ModuleDefinition::version`]) and covers
    /// everything that decides a judgement: the test-file rule, the languages and shapes
    /// its declaration reader accepts, the named and co-located association rules, the
    /// inline `#[cfg(test)]` rule, what a gap is, and the finding's wording. It moved to
    /// two when the analyzer shipped: version one is the build that shipped no analyzer
    /// at all, so a result or a unit recorded under it describes nothing this build
    /// reads, and D7 makes that `stale` rather than current.
    pub const RULE_SET_VERSION: u32 = 2;

    /// The classes of file this module reads, declared once for the registry.
    ///
    /// A test file is source and a production file is source, so source is the one class
    /// a judgement depends on: a source file the change moves after the judged commit
    /// stales the unit and the module ([`ModuleRead`] states the mechanism).
    pub const READS: &[ModuleRead] = &[ModuleRead::Source];

    /// The statement every reason and every finding makes about what an association is
    /// worth.
    ///
    /// S9 forbids inferring from test source that a test passed; this is the module's own
    /// words for that boundary, and it is stated beside every association it claims and
    /// every gap it reports.
    pub const ASSOCIATION_NOTE: &str = "a static association says nothing about whether a \
        test ran or passed: this module executes no project code and reads no test result";

    /// The stable identifier the finding a changed production file with no associated
    /// changed test names.
    pub const GAP_RULE: &str = "tests/unassociated_production_change";

    /// The stable identifier the finding a changed test associated with a deleted
    /// production file names.
    pub const DELETED_RULE: &str = "tests/associated_production_deleted";

    /// How many associations one reason lists.
    ///
    /// A change names a few tests and a few production files; thirty-two is what a reader
    /// follows without losing the thread of the judgement. An association past it is
    /// counted in the reason instead of named, because the budget bounds what the reason
    /// states, never what the run established.
    pub const MAX_ASSOCIATIONS_LISTED: usize = 32;

    /// The declaration keywords a JavaScript or TypeScript line may open with.
    const SCRIPT_DECLARATIONS: &[&str] = &[
        "function",
        "class",
        "const",
        "let",
        "var",
        "interface",
        "type",
        "enum",
        "namespace",
        "module",
    ];

    /// The words that may stand between `export` and a script declaration keyword.
    const SCRIPT_MODIFIERS: &[&str] = &["default", "declare", "abstract", "async"];

    /// The declaration keywords a Rust line may carry after its modifiers.
    const RUST_DECLARATIONS: &[&str] = &[
        "fn", "struct", "enum", "trait", "static", "type", "mod", "union",
    ];

    /// One name one production file declares, and the line it declares it on.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Declaration {
        /// The declared name, with a Rust raw-identifier prefix removed.
        pub name: String,
        /// Repository-relative path of the declaring file.
        pub path: String,
        /// The declaration line, 1-based.
        pub line_start: usize,
        /// The declaration's last line. The name is stated on its first line, so this is
        /// that line.
        pub line_end: usize,
    }

    /// How one tested production file and one changed test are associated.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum AssociationRule {
        /// The test's text names a whole identifier the production file declares.
        Named,
        /// The test sits beside the production file by the naming convention
        /// [`beside`] states, which includes a file that carries its own test module.
        Beside,
    }

    impl AssociationRule {
        /// The stable name a reason and a finding use.
        pub const fn name(self) -> &'static str {
            match self {
                AssociationRule::Named => "named",
                AssociationRule::Beside => "beside",
            }
        }
    }

    /// One static association between a changed production file and a changed test file.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Association {
        /// Repository-relative path of the changed production file.
        pub production: String,
        /// Repository-relative path of the changed test file.
        pub test: String,
        /// Which rule associated the two.
        pub rule: AssociationRule,
        /// The declarations the test names, empty for a co-located association.
        pub names: Vec<String>,
    }

    impl Association {
        /// The statement this association makes, in the words the reason uses.
        pub fn statement(&self) -> String {
            if self.production == self.test {
                return format!(
                    "`{}` carries its own test module, so the changed test is the file itself",
                    self.production
                );
            }
            match self.rule {
                AssociationRule::Named => format!(
                    "`{}` is named by `{}` ({})",
                    self.production,
                    self.test,
                    self.names
                        .iter()
                        .map(|name| format!("`{name}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                AssociationRule::Beside => format!(
                    "`{}` has the changed test file `{}` beside it by the naming convention",
                    self.production, self.test
                ),
            }
        }
    }

    /// One changed production file whose declarations no changed test is associated with.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Gap {
        /// Repository-relative path of the changed production file.
        pub path: String,
        /// The declarations the module read in it, in line order.
        pub declarations: Vec<Declaration>,
    }

    impl Gap {
        /// The key the store deduplicates this gap's finding by within one candidate.
        ///
        /// It binds the module and the production path, so a rescan at the same commit
        /// names the same finding and a rescan at a later commit that holds the same gap
        /// names it too instead of writing a second row. It opens with
        /// [`super::native_key_prefix`], which is what attributes the finding to this
        /// module.
        pub fn deduplication_key(&self) -> String {
            format!(
                "{}unassociated:{}",
                super::native_key_prefix(super::ModuleId::Tests),
                self.path
            )
        }

        /// The short title a report shows: the rule and the production path.
        pub fn title(&self) -> String {
            format!("{GAP_RULE}: {}", self.path)
        }

        /// The declaration names the module read, as the finding identifies the gap.
        pub fn identifier(&self) -> String {
            self.declarations
                .iter()
                .map(|declaration| declaration.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }

        /// The range of the declarations this gap reports, first to last.
        pub fn line_range(&self) -> (usize, usize) {
            match (self.declarations.first(), self.declarations.last()) {
                (Some(first), Some(last)) => (first.line_start, last.line_end),
                _ => (1, 1),
            }
        }

        /// The stored detail for one gap.
        ///
        /// It states what the scan established and nothing more: the production file, the
        /// declarations it read there, what it searched, and a standing note that an
        /// absence of an association is not proof the change is wrong (D2, S9).
        pub fn detail(&self, module_version: u32, searched: &str) -> String {
            format!(
                "origin: native\n\
                 module: tests version {module_version}\n\
                 rule_set: {RULE_SET_VERSION}\n\
                 rule: {GAP_RULE}\n\
                 path: {}\n\
                 declarations: {}\n\
                 searched: {searched}\n\
                 associated test: none\n\
                 note: a static association says nothing about whether a test ran or passed; \
                 no changed test naming any of these declarations is not proof that the \
                 change is wrong",
                self.path,
                self.declarations
                    .iter()
                    .map(|declaration| format!(
                        "{} at {}-{}",
                        declaration.name, declaration.line_start, declaration.line_end
                    ))
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        }
    }

    /// One changed test associated with a production file the change deletes.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DeletedAssociation {
        /// Repository-relative path of the changed test file.
        pub test: String,
        /// Repository-relative path of the production file the change deletes.
        pub path: String,
        /// Which rule associated the two.
        pub rule: AssociationRule,
        /// The base-commit declarations the test names, empty for a co-located
        /// association.
        pub names: Vec<String>,
        /// First line of the association in the base version of the deleted file.
        pub line_start: usize,
        /// Last line of the association in the base version of the deleted file.
        pub line_end: usize,
    }

    impl DeletedAssociation {
        /// The key the store deduplicates this association's finding by.
        pub fn deduplication_key(&self) -> String {
            format!(
                "{}deleted:{}:{}",
                super::native_key_prefix(super::ModuleId::Tests),
                self.path,
                self.test
            )
        }

        /// The short title a report shows.
        pub fn title(&self) -> String {
            format!("{DELETED_RULE}: {} ({})", self.path, self.test)
        }

        /// The statement this association makes, in the words the reason uses.
        pub fn statement(&self) -> String {
            match self.rule {
                AssociationRule::Named => format!(
                    "`{}` names {} declared at `{}`, which the change deletes",
                    self.test,
                    self.names.join(", "),
                    self.path
                ),
                AssociationRule::Beside => format!(
                    "`{}` sits beside `{}`, which the change deletes",
                    self.test, self.path
                ),
            }
        }

        /// The stored detail for one deleted-production association.
        pub fn detail(&self, module_version: u32) -> String {
            let declarations = if self.names.is_empty() {
                "declarations: none named; the association is the naming convention".to_owned()
            } else {
                format!("declarations: {}", self.names.join(", "))
            };
            format!(
                "origin: native\n\
                 module: tests version {module_version}\n\
                 rule_set: {RULE_SET_VERSION}\n\
                 rule: {DELETED_RULE}\n\
                 path: {}\n\
                 test: {}\n\
                 association: {}\n\
                 {declarations}\n\
                 lines: {}-{} at the base commit, which the head commit no longer carries\n\
                 note: a static association says nothing about whether a test ran or passed; \
                 the deletion and the test were read as committed text, and nothing was \
                 executed",
                self.path,
                self.test,
                self.rule.name(),
                self.line_start,
                self.line_end,
            )
        }
    }

    /// What one committed change holds for the tests module.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TestsScan {
        commit: String,
        base: String,
        files: usize,
        test_files: Vec<String>,
        test_unreadable: Vec<String>,
        production_files: Vec<String>,
        production_readable: Vec<String>,
        production_unreadable: Vec<String>,
        uncovered: Vec<UncoveredSource>,
        undeclared: Vec<String>,
        deleted_files: Vec<String>,
        deleted_unreadable: Vec<String>,
        deleted_uncovered: Vec<UncoveredSource>,
        other: BTreeMap<String, usize>,
        associations: Vec<Association>,
        gaps: Vec<Gap>,
        deleted: Vec<DeletedAssociation>,
    }

    impl TestsScan {
        /// The full object id of the head commit the scan read.
        pub fn commit(&self) -> &str {
            &self.commit
        }

        /// The full object id of the base commit the change was read against.
        pub fn base(&self) -> &str {
            &self.base
        }

        /// How many files the committed change holds.
        pub fn files(&self) -> usize {
            self.files
        }

        /// The changed test files the scan read, in path order.
        pub fn test_files(&self) -> &[String] {
            &self.test_files
        }

        /// The changed test files the head commit carries no readable text for.
        pub fn test_unreadable(&self) -> &[String] {
            &self.test_unreadable
        }

        /// Every changed production source path the change holds, in path order.
        pub fn production_files(&self) -> &[String] {
            &self.production_files
        }

        /// The changed production files the scan read, in path order.
        pub fn production_readable(&self) -> &[String] {
            &self.production_readable
        }

        /// How many distinct changed paths the scan read.
        ///
        /// A path is one file. A Rust source file that carries its own `#[cfg(test)]`
        /// module is read both as a test file and as production code, and it is counted once
        /// here; [`Self::test_files`] and [`Self::production_readable`] state the roles that
        /// one path plays, so their lengths can sum to more than this number and the reason
        /// says so in words.
        pub fn files_read(&self) -> usize {
            self.test_files
                .iter()
                .chain(self.production_readable.iter())
                .collect::<BTreeSet<&String>>()
                .len()
        }

        /// How many read paths play both roles: a changed test file and production code.
        pub fn both_roles(&self) -> usize {
            self.test_files
                .iter()
                .filter(|path| self.production_readable.contains(path))
                .count()
        }

        /// The changed production files the head commit carries no readable text for.
        pub fn production_unreadable(&self) -> &[String] {
            &self.production_unreadable
        }

        /// The changed production files in a language this build reads no declarations
        /// in.
        pub fn uncovered(&self) -> &[UncoveredSource] {
            &self.uncovered
        }

        /// The changed production files the scan read but found no declaration in.
        pub fn undeclared(&self) -> &[String] {
            &self.undeclared
        }

        /// The production source files the change deletes, in path order.
        pub fn deleted_files(&self) -> &[String] {
            &self.deleted_files
        }

        /// The associations the scan established, in production and test path order.
        pub fn associations(&self) -> &[Association] {
            &self.associations
        }

        /// The gaps the scan established, in path order.
        pub fn gaps(&self) -> &[Gap] {
            &self.gaps
        }

        /// The deleted-production associations the scan established.
        ///
        /// Empty while any changed test is unreadable: such a test may name a declaration of
        /// a deleted production file too, so it blocks this gap kind exactly as it blocks an
        /// absence-based one.
        pub fn deleted(&self) -> &[DeletedAssociation] {
            &self.deleted
        }

        /// Whether the change holds no test file and no production file this build can
        /// read, so there is nothing to associate.
        pub fn reads_nothing(&self) -> bool {
            self.test_files.is_empty() && self.production_readable.is_empty()
        }

        /// Whether a `passed` judgement rests on a complete read of the change's
        /// production code.
        ///
        /// A pass is a claim that no gap exists, so it needs every changed production file
        /// the classifier calls source to be read: a file this build cannot read, a
        /// language it reads no declarations in, a file whose declarations it did not find
        /// and a changed test it could not read (which may name any declaration) each mean
        /// the run establishes nothing about gaps. When this is false the run records no
        /// judgement at all, and [`Self::pass_blocker`] says what stopped it (D1).
        pub fn pass_establishable(&self) -> bool {
            !self.production_readable.is_empty()
                && self.production_unreadable.is_empty()
                && self.uncovered.is_empty()
                && self.undeclared.is_empty()
                && self.test_unreadable.is_empty()
        }

        /// Why a `passed` judgement is not established by this run.
        pub fn pass_blocker(&self) -> String {
            let mut blocked = Vec::new();
            if self.production_files.is_empty() {
                blocked.push("the change holds no changed production source file".to_owned());
            }
            if !self.test_unreadable.is_empty() {
                blocked.push(format!(
                    "{} changed test file(s) carry no readable text at the head commit and may \
                     name any declaration, so no gap of either kind is established: {}",
                    self.test_unreadable.len(),
                    self.test_unreadable.join(", "),
                ));
            }
            if !self.production_unreadable.is_empty() {
                blocked.push(format!(
                    "{} changed production file(s) carry no readable text at the head commit: {}",
                    self.production_unreadable.len(),
                    self.production_unreadable.join(", "),
                ));
            }
            if !self.uncovered.is_empty() {
                blocked.push(format!(
                    "{} changed production file(s) are in a language this build reads no \
                     declarations in: {}",
                    self.uncovered.len(),
                    self.uncovered
                        .iter()
                        .map(|file| format!("`{}` ({})", file.path, file.language))
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
            if !self.undeclared.is_empty() {
                blocked.push(format!(
                    "{} changed production file(s) declare nothing this build reads: {}",
                    self.undeclared.len(),
                    self.undeclared.join(", "),
                ));
            }
            blocked.join("; ")
        }

        /// The statement one gap's finding makes about what the scan searched.
        pub fn searched_statement(&self, production: &str) -> String {
            let tests = if self.test_files.is_empty() {
                "no changed test file".to_owned()
            } else {
                format!(
                    "{} changed test file(s) ({})",
                    self.test_files.len(),
                    self.test_files.join(", "),
                )
            };
            format!(
                "{tests} of the change at the head commit for each declaration name, and a \
                 test file beside `{production}` by the naming convention this module reads: \
                 a marker name (`*.test.*`, `*.spec.*`, `*_test.*`, `*_spec.*`) in the same \
                 directory, a test directory removed, or `src/` in place of a `tests/` \
                 directory"
            )
        }

        /// The reason a completed run states: what it read, each association, each gap and
        /// each shape it could not read.
        pub fn summary(&self, new_findings: usize) -> String {
            let mut summary = format!(
                "read {} changed file(s) of a change holding {} file(s): {} in a test role, {} \
                 in a production role, {} of them in both; {} association(s), {} gap finding(s) \
                 ({new_findings} new), {} deleted-production association(s); {ASSOCIATION_NOTE}",
                self.files_read(),
                self.files,
                self.test_files.len(),
                self.production_readable.len(),
                self.both_roles(),
                self.associations.len(),
                self.gaps.len(),
                self.deleted.len(),
            );
            for association in self.associations.iter().take(MAX_ASSOCIATIONS_LISTED) {
                summary.push_str("; ");
                summary.push_str(&association.statement());
            }
            if self.associations.len() > MAX_ASSOCIATIONS_LISTED {
                summary.push_str(&format!(
                    "; {} further association(s) left unlisted after the \
                     {MAX_ASSOCIATIONS_LISTED}-association budget",
                    self.associations.len() - MAX_ASSOCIATIONS_LISTED,
                ));
            }
            for gap in &self.gaps {
                summary.push_str("; ");
                summary.push_str(&format!(
                    "`{}` has no changed test that names any declaration it declares ({})",
                    gap.path,
                    gap.identifier(),
                ));
            }
            for deleted in &self.deleted {
                summary.push_str("; ");
                summary.push_str(&deleted.statement());
            }
            if !self.test_unreadable.is_empty() {
                summary.push_str(&format!(
                    "; {} changed test file(s) carry no readable text at the head commit: {}",
                    self.test_unreadable.len(),
                    self.test_unreadable.join(", "),
                ));
            }
            if !self.production_unreadable.is_empty() {
                summary.push_str(&format!(
                    "; {} changed production file(s) carry no readable text at the head \
                     commit: {}",
                    self.production_unreadable.len(),
                    self.production_unreadable.join(", "),
                ));
            }
            if !self.uncovered.is_empty() {
                summary.push_str(&format!(
                    "; {} changed production file(s) are in a language this build reads no \
                     declarations in: {}",
                    self.uncovered.len(),
                    self.uncovered
                        .iter()
                        .map(|file| format!("`{}` ({})", file.path, file.language))
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
            if !self.undeclared.is_empty() {
                summary.push_str(&format!(
                    "; {} changed production file(s) declare nothing this build reads: {}",
                    self.undeclared.len(),
                    self.undeclared.join(", "),
                ));
            }
            if !self.deleted_files.is_empty() {
                summary.push_str(&format!(
                    "; the change deletes {} production source file(s): {}",
                    self.deleted_files.len(),
                    self.deleted_files.join(", "),
                ));
            }
            if !self.deleted_unreadable.is_empty() {
                summary.push_str(&format!(
                    "; {} production file(s) the change deletes carry no readable text at the \
                     base commit: {}",
                    self.deleted_unreadable.len(),
                    self.deleted_unreadable.join(", "),
                ));
            }
            if !self.deleted_uncovered.is_empty() {
                summary.push_str(&format!(
                    "; {} production file(s) the change deletes are in a language this build \
                     reads no declarations in: {}",
                    self.deleted_uncovered.len(),
                    self.deleted_uncovered
                        .iter()
                        .map(|file| format!("`{}` ({})", file.path, file.language))
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
            summary
        }

        /// The reason an `unsupported` run states: why the change holds nothing this
        /// module can associate, the classes it reads, and what the change did hold.
        pub fn unsupported_reason(&self) -> String {
            let classes = "the classes it reads are source: a changed test file by the path \
                 convention (`tests/`, `test/`, `__tests__/`, `spec/` or `specs/` as a \
                 directory component, or a `*.test.*`, `*.spec.*`, `*_test.*` or `*_spec.*` \
                 name over a source file) and every other source file as production code";
            let mut gaps = Vec::new();
            if !self.test_unreadable.is_empty() {
                gaps.push(format!(
                    "{} changed test file(s) carry no readable text at the head commit: {}",
                    self.test_unreadable.len(),
                    self.test_unreadable.join(", "),
                ));
            }
            if !self.production_unreadable.is_empty() {
                gaps.push(format!(
                    "{} changed production file(s) carry no readable text at the head commit: {}",
                    self.production_unreadable.len(),
                    self.production_unreadable.join(", "),
                ));
            }
            if !self.uncovered.is_empty() {
                gaps.push(format!(
                    "{} changed production file(s) are in a language this build reads no \
                     declarations in: {}",
                    self.uncovered.len(),
                    self.uncovered
                        .iter()
                        .map(|file| format!("`{}` ({})", file.path, file.language))
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
            if !self.deleted_files.is_empty() {
                gaps.push(format!(
                    "the change deletes {} production source file(s) at the head commit ({}), \
                     and a deleted production file is associated only with a changed test",
                    self.deleted_files.len(),
                    self.deleted_files.join(", "),
                ));
            }
            let other = if self.other.is_empty() {
                String::new()
            } else {
                format!(
                    "; the change's other changed files are {}",
                    self.other
                        .iter()
                        .map(|(kind, count)| format!("{kind} {count}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                )
            };
            if gaps.is_empty() {
                format!(
                    "the change holds no changed test file and no changed production source \
                     file: {classes}{other}; {ASSOCIATION_NOTE}"
                )
            } else {
                format!(
                    "the change holds nothing this module can associate: {}; {classes}{other}; \
                     {ASSOCIATION_NOTE}",
                    gaps.join("; "),
                )
            }
        }
    }

    /// Whether `path` is a test file by the repository's own conventions.
    ///
    /// The rule is two classifiers agreeing: [`path_kinds`] calls the path a test (a
    /// `tests/`, `test/`, `__tests__/`, `spec/` or `specs/` directory component, or a name
    /// carrying `.test.`, `.spec.`, `_test.` or `_spec.`) and [`is_source_code`] reads its
    /// extension as source. A fixture under `tests/fixtures/` and a document named
    /// `guide.test.md` are therefore not tests, and a Rust integration test file under
    /// `tests/` is.
    pub fn is_test_file(path: &str) -> bool {
        is_source_code(path) && path_kinds(path).contains(&PathKind::Test)
    }

    /// The declarations `text` makes in `path`, in line order.
    ///
    /// Only a line that begins in code is read ([`code_lines`] states what that means), so
    /// a declaration shape inside a comment, a string or a template literal is text. What
    /// counts as a declaration is the module's own rule, stated in [`super::tests`].
    pub fn declarations_of(path: &str, language: Language, text: &str) -> Vec<Declaration> {
        let lines: Vec<&str> = text
            .lines()
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let code = code_lines(&lines, language);
        let mut declarations = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if !code[index] {
                continue;
            }
            let Some(name) = declared_name(line, language) else {
                continue;
            };
            let number = index + 1;
            declarations.push(Declaration {
                name,
                path: path.to_owned(),
                line_start: number,
                line_end: number,
            });
        }
        declarations
    }

    /// Whether `test` sits beside `production` by the naming convention the module reads.
    ///
    /// The convention is four shapes, all stated in the module's documentation:
    ///
    /// - the same file, which is how a file that carries its own test module is beside
    ///   itself;
    /// - a marker name in the same directory: `render.test.ts`, `render.spec.ts`,
    ///   `render_test.rs` and `render_spec.ts` are beside `render.ts` and `render.rs`;
    /// - a test directory removed: `src/__tests__/render.ts` is beside `src/render.ts`;
    /// - `src/` in place of a test directory: `crates/x/tests/render.rs` is beside
    ///   `crates/x/src/render.rs`.
    ///
    /// Nothing else associates two paths, so a test with no convention relating it to the
    /// file is associated only when it names a declaration.
    pub fn beside(production: &str, test: &str) -> bool {
        if production == test {
            return true;
        }
        beside_candidates(test)
            .iter()
            .any(|candidate| candidate == production)
    }

    /// The production paths one test path can sit beside, by [`beside`]'s convention.
    fn beside_candidates(test: &str) -> Vec<String> {
        let mut candidates: BTreeSet<String> = BTreeSet::new();
        push_candidate(&mut candidates, test);
        let segments: Vec<&str> = test.split('/').collect();
        let lowered: Vec<String> = segments
            .iter()
            .map(|segment| segment.to_ascii_lowercase())
            .collect();
        if let Some(index) = lowered
            .iter()
            .position(|segment| TEST_DIRECTORIES.contains(&segment.as_str()))
        {
            let mut rest: Vec<&str> = segments.clone();
            rest.remove(index);
            push_candidate(&mut candidates, &rest.join("/"));
            // A test directory mirrors a source root, so the file is also beside its
            // `src/` counterpart at the directory the test directory was removed from.
            let mut mirrored = rest;
            mirrored.insert(index.min(mirrored.len()), "src");
            push_candidate(&mut candidates, &mirrored.join("/"));
        }
        candidates.remove(test);
        candidates.into_iter().collect()
    }

    /// Add one path to `candidates`, with the test marker removed when it carries one.
    fn push_candidate(candidates: &mut BTreeSet<String>, path: &str) {
        candidates.insert(path.to_owned());
        if let Some(stripped) = strip_test_marker(path) {
            candidates.insert(stripped);
        }
    }

    /// The path with one test marker removed from its file name, or `None` when it carries
    /// none.
    fn strip_test_marker(path: &str) -> Option<String> {
        let (directory, name) = match path.rsplit_once('/') {
            Some((directory, name)) => (Some(directory), name),
            None => (None, path),
        };
        for marker in TEST_NAMES {
            let Some((stem, rest)) = name.split_once(marker) else {
                continue;
            };
            if stem.is_empty() || rest.is_empty() {
                continue;
            }
            let replaced = format!("{stem}.{rest}");
            return Some(match directory {
                Some(directory) => format!("{directory}/{replaced}"),
                None => replaced,
            });
        }
        None
    }

    /// Whether a Rust file carries a `#[cfg(test)]` module.
    ///
    /// Only the attribute exactly spelled `#[cfg(test)]` is read, on a line that begins in
    /// code: `#[cfg(all(test, feature = "x"))]`, `#[cfg(test)]` inside a comment and a file
    /// whose tests carry only `#[test]` are not read as one.
    fn carries_inline_tests(text: &str) -> bool {
        let lines: Vec<&str> = text
            .lines()
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let code = code_lines(&lines, Language::Rust);
        lines
            .iter()
            .enumerate()
            .any(|(index, line)| code[index] && line.trim_start().starts_with("#[cfg(test)]"))
    }

    /// The name one line declares, or `None` when it declares none.
    fn declared_name(line: &str, language: Language) -> Option<String> {
        match language {
            Language::TypeScript | Language::JavaScript => script_name(line),
            Language::Rust => rust_name(line),
        }
    }

    /// The name a JavaScript or TypeScript declaration line states.
    fn script_name(line: &str) -> Option<String> {
        let mut tokens = line.split_whitespace();
        let mut token = tokens.next()?;
        if token == "export" {
            token = tokens.next()?;
        }
        while SCRIPT_MODIFIERS.contains(&token) {
            token = tokens.next()?;
        }
        // `function*` declares a generator, and the star is not part of the keyword.
        if !SCRIPT_DECLARATIONS.contains(&token.trim_end_matches('*')) {
            return None;
        }
        let name = identifier(tokens.next()?);
        (!name.is_empty()).then_some(name)
    }

    /// The name a Rust declaration line states.
    ///
    /// `pub` is a modifier, so `pub fn add` and `fn add` both declare `add`; `pub(crate)`,
    /// `pub(super)` and `pub(in ...)` do not begin `pub ` and are therefore not read, and
    /// `impl`, `use` and `macro_rules!` declare no name this rule reads.
    fn rust_name(line: &str) -> Option<String> {
        let mut tokens = line.split_whitespace();
        let mut token = tokens.next()?;
        loop {
            match token {
                "pub" | "unsafe" | "async" | "default" => token = tokens.next()?,
                "extern" => {
                    token = tokens.next()?;
                    // An ABI string sits between `extern` and `fn`.
                    if token.starts_with('"') {
                        token = tokens.next()?;
                    }
                }
                "const" => {
                    let next = tokens.next()?;
                    let name = if next == "fn" {
                        identifier(tokens.next()?)
                    } else {
                        identifier(next)
                    };
                    return (!name.is_empty()).then_some(name);
                }
                _ if RUST_DECLARATIONS.contains(&token) => {
                    let name = identifier(tokens.next()?);
                    return (!name.is_empty()).then_some(name);
                }
                _ => return None,
            }
        }
    }

    /// The identifier one token begins, with a Rust raw-identifier prefix removed.
    fn identifier(token: &str) -> String {
        let token = token.strip_prefix("r#").unwrap_or(token);
        token
            .chars()
            .take_while(|character| character.is_alphanumeric() || matches!(character, '_' | '$'))
            .collect()
    }

    /// The path kinds one changed file the module does not read shows, for the reason an
    /// `unsupported` run states.
    fn kind_names(path: &str) -> String {
        let kinds: Vec<&str> = path_kinds(path).iter().map(|kind| kind.name()).collect();
        if kinds.is_empty() {
            "unclassified".to_owned()
        } else {
            kinds.join("+")
        }
    }

    /// Read the changed tests and changed production files of one committed change, and
    /// associate them statically, at the pinned commit.
    ///
    /// The change is the committed delta of `base..head` -- never worktree state -- and
    /// the text comes from [`read_committed_files`], the committed-tree reader. Nothing is
    /// executed and no test result is read (S9, D6): a file the head commit does not carry
    /// as UTF-8 text is named rather than failed on (D4), and a Git failure is the one real
    /// error.
    pub fn scan_change(repo: &Path, base: &str, head: &str) -> Result<TestsScan, Error> {
        let delta = read_commit_delta(repo, base, head)?;
        let mut test_paths: Vec<String> = Vec::new();
        let mut production_paths: Vec<String> = Vec::new();
        let mut deleted_production: Vec<String> = Vec::new();
        let mut other: BTreeMap<String, usize> = BTreeMap::new();
        for file in delta.files() {
            let path = file.path();
            if matches!(file.change(), DeltaChange::Deleted) {
                if is_source_code(path) && !is_test_file(path) {
                    deleted_production.push(path.to_owned());
                }
                continue;
            }
            if is_test_file(path) {
                test_paths.push(path.to_owned());
            } else if is_source_code(path) {
                production_paths.push(path.to_owned());
            } else {
                *other.entry(kind_names(path)).or_insert(0) += 1;
            }
        }
        let mut reading: Vec<String> = test_paths
            .iter()
            .chain(production_paths.iter())
            .cloned()
            .collect();
        reading.sort();
        reading.dedup();
        let committed = read_committed_files(repo, delta.head(), &reading)?;
        let deleted_base = if deleted_production.is_empty() {
            None
        } else {
            Some(read_committed_files(
                repo,
                delta.base(),
                &deleted_production,
            )?)
        };

        let mut test_files = Vec::new();
        let mut test_unreadable = Vec::new();
        for path in test_paths {
            if committed.files().contains_key(&path) {
                test_files.push(path);
            } else {
                test_unreadable.push(path);
            }
        }
        let mut production_readable = Vec::new();
        let mut production_unreadable = Vec::new();
        let mut uncovered = Vec::new();
        let mut undeclared = Vec::new();
        let mut declarations: BTreeMap<String, Vec<Declaration>> = BTreeMap::new();
        for path in &production_paths {
            let Some(text) = committed.files().get(path) else {
                production_unreadable.push(path.clone());
                continue;
            };
            let Some(language) = Language::of_path(path) else {
                uncovered.push(UncoveredSource {
                    path: path.clone(),
                    language: language_name(path).to_owned(),
                });
                continue;
            };
            production_readable.push(path.clone());
            let found = declarations_of(path, language, text);
            if found.is_empty() {
                undeclared.push(path.clone());
            } else {
                declarations.insert(path.clone(), found);
            }
            // A Rust file that carries its own test module holds its tests in itself, so
            // it is read as a test file too.
            if language == Language::Rust && carries_inline_tests(text) {
                test_files.push(path.clone());
            }
        }
        test_files.sort();
        test_files.dedup();

        let mut associations = Vec::new();
        for production in &production_readable {
            let Some(found) = declarations.get(production) else {
                continue;
            };
            for test in &test_files {
                let named: Vec<String> = if production == test {
                    Vec::new()
                } else {
                    match committed.files().get(test) {
                        Some(text) => found
                            .iter()
                            .filter(|declaration| names(text, &declaration.name))
                            .map(|declaration| declaration.name.clone())
                            .collect(),
                        None => Vec::new(),
                    }
                };
                let beside = beside(production, test);
                if named.is_empty() && !beside {
                    continue;
                }
                associations.push(Association {
                    production: production.clone(),
                    test: test.clone(),
                    rule: if named.is_empty() {
                        AssociationRule::Beside
                    } else {
                        AssociationRule::Named
                    },
                    names: named,
                });
            }
        }
        associations.sort_by(|left, right| {
            left.production
                .cmp(&right.production)
                .then(left.test.cmp(&right.test))
        });

        let mut gaps = Vec::new();
        if test_unreadable.is_empty() {
            for production in &production_readable {
                let Some(found) = declarations.get(production) else {
                    continue;
                };
                if associations
                    .iter()
                    .any(|association| association.production == *production)
                {
                    continue;
                }
                gaps.push(Gap {
                    path: production.clone(),
                    declarations: found.clone(),
                });
            }
        }
        gaps.sort_by(|left, right| left.path.cmp(&right.path));

        let mut deleted = Vec::new();
        let mut deleted_unreadable = Vec::new();
        let mut deleted_uncovered = Vec::new();
        if let Some(base_texts) = &deleted_base {
            for path in &deleted_production {
                let Some(text) = base_texts.files().get(path) else {
                    deleted_unreadable.push(path.clone());
                    continue;
                };
                let Some(language) = Language::of_path(path) else {
                    deleted_uncovered.push(UncoveredSource {
                        path: path.clone(),
                        language: language_name(path).to_owned(),
                    });
                    continue;
                };
                let found = declarations_of(path, language, text);
                // A changed test this build cannot read may name a declaration of a deleted
                // production file, so no association with one is established either (S9).
                if !test_unreadable.is_empty() {
                    continue;
                }
                for test in &test_files {
                    let Some(test_text) = committed.files().get(test) else {
                        continue;
                    };
                    let named: Vec<String> = found
                        .iter()
                        .filter(|declaration| names(test_text, &declaration.name))
                        .map(|declaration| declaration.name.clone())
                        .collect();
                    let beside = beside(path, test);
                    if named.is_empty() && !beside {
                        continue;
                    }
                    let named_declarations: Vec<&Declaration> = found
                        .iter()
                        .filter(|declaration| named.contains(&declaration.name))
                        .collect();
                    let (line_start, line_end) =
                        match (named_declarations.first(), named_declarations.last()) {
                            (Some(first), Some(last)) => (first.line_start, last.line_end),
                            _ => (1, text.lines().count().max(1)),
                        };
                    deleted.push(DeletedAssociation {
                        test: test.clone(),
                        path: path.clone(),
                        rule: if named.is_empty() {
                            AssociationRule::Beside
                        } else {
                            AssociationRule::Named
                        },
                        names: named,
                        line_start,
                        line_end,
                    });
                }
            }
        }
        deleted.sort_by(|left, right| left.path.cmp(&right.path).then(left.test.cmp(&right.test)));
        production_paths.sort();

        Ok(TestsScan {
            commit: delta.head().to_owned(),
            base: delta.base().to_owned(),
            files: delta.files().len(),
            test_files,
            test_unreadable,
            production_files: production_paths,
            production_readable,
            production_unreadable,
            uncovered,
            undeclared,
            deleted_files: deleted_production.clone(),
            deleted_unreadable,
            deleted_uncovered,
            other,
            associations,
            gaps,
            deleted,
        })
    }
}

/// The attack surface map's structural inventory (FR-24, T1 of W9).
///
/// **What this reads.** One committed tree, at one resolved commit, from Git objects only:
/// [`crate::git::list_committed_files`] says what the tree holds and
/// [`crate::git::read_committed_files`] reads the text of the source paths this pass
/// selects. Staged, unstaged and untracked worktree state never participates.
///
/// **What it establishes.** Five lanes, in FR-24's order, grouped by the entry's own
/// directory ([`Mapping::subsystem`] states why):
///
/// - **Entry points** — a line carrying one of the declared registration shapes in
///   [`SHAPES`]: an HTTP route call, an exported `GET`/`POST`/… handler, an argument
///   reader, a queue subscription.
/// - **Trust boundaries** — a line carrying a declared middleware registration. Which
///   requests cross it is not established here; the map records the declaration point and
///   the limit list says the corridor is the edges task's.
/// - **Access controls** — a line carrying a declared control shape, in one of six stated
///   families (authentication, authorization, validation, sanitization, resource limit,
///   encryption).
/// - **Sinks** — a line matching one rule of [`super::rules::RULES`]. This module mints no
///   second rule catalog: the sink's check is the rule's own check, its severity and
///   confidence are the catalog's, and a match is a shape and not a proven defect.
/// - **Security configuration** — a committed path the repository's one classifier calls
///   configuration or data, as a supporting node of the lane. A test, fixture or
///   documentation path is not an asset here.
///
/// Each lane is always present. A lane with nothing discovered states why, and the reason
/// names the unknowns that bound the absence: an empty lane in a partially read tree is not
/// the same statement as an empty lane in a tree that was read whole.
///
/// **Declared shapes are one line of literal fragments, matched in code only.** A shape matches
/// when every fragment appears on one line's *code text*: comments and the contents of string and
/// template literals are masked, by the same state-machine walk the documentation and tests
/// modules use, so a route inside a comment or a string is text and code beside a string is still
/// code. The shapes are literal and documented; a registration whose route, handler or middleware
/// is computed, generated or registered from a table is not discovered, and [`LIMITS`] states that
/// as a limit rather than leaving it implicit. Shapes are matched in table order and a line
/// matching two shapes of the same kind and family yields one entry, so the map never doubles a
/// node because two of its shapes overlap. The sink lane is the deliberate exception: it keeps the
/// rules module's own matching of a line of committed text, so the map cannot disagree with the
/// module that mints the finding about whether a sink shape is there.
///
/// **Provenance is the read, not the product** (FR-24's second paragraph). This cut produces
/// exactly two of the four words:
///
/// - [`Provenance::RepositoryMapping`] — the pass read every committed source file of a
///   language this build reads and left nothing it selects unread. It is a structural map:
///   no check was run, no model was asked, and it says nothing about whether anything is
///   safe.
/// - [`Provenance::PartialScan`] — the pass was limited by `--scope` or left committed paths
///   unread (unreadable text, a language this build does not read, or the read budget). The
///   unread paths are explicit [`Unknown`]s.
///
/// It never produces [`Provenance::FullScan`] — that word means every selected in-scope
/// check was attempted inside a budget (FR-25), which is the scan run's claim — and never
/// [`Provenance::ReviewedChanges`], which describes an inventory built from a reviewed
/// delta. Every entry carries the inventory's own word, so 100% of a known subset can never
/// read as repository-wide coverage.
///
/// **Applicability comes from the catalog** ([`applicable_checks`]): a lane's checks are the
/// security-lens checks whose own `invalidation` declarations name the scope that lane is
/// about, so editing the catalog moves the map with it and nothing here keeps a parallel
/// list. A sink's applicable check is its rule's check.
///
/// **The read is bounded and the bound is stated** ([`MAX_SOURCE_FILES`]). A path left
/// unread is an unknown, never silence, and any unknown turns the inventory's provenance to
/// [`Provenance::PartialScan`].
pub mod surface {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::rules::Language;
    use crate::Error;
    use crate::git::{list_committed_files, read_committed_files, resolve_commit};
    use crate::paths::{PathKind, is_source_code, path_kinds};

    /// The most committed source files one pass reads.
    ///
    /// The bound exists so an explicit inventory of a very large tree finishes: every path
    /// costs one Git object read. Paths left over are [`Unknown`]s of kind
    /// [`UNREAD_BUDGET`] and make the inventory a [`Provenance::PartialScan`], so the bound
    /// costs a stated gap and never a silent truncation.
    pub const MAX_SOURCE_FILES: usize = 2_000;

    /// The unknown kind of a committed path this pass did not read because of the budget.
    pub const UNREAD_BUDGET: &str = "unread_budget";
    /// The unknown kind of a committed path that is source code in a language this build
    /// does not read.
    pub const UNSUPPORTED_LANGUAGE: &str = "unsupported_language";
    /// The unknown kind of a committed path the reader got no UTF-8 text for.
    pub const UNREADABLE_PATH: &str = "unreadable_path";

    /// The five presentation lanes of FR-24, in the order the PRD states them.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum Lane {
        /// Routes, handlers, argument readers and queue subscriptions.
        EntryPoints,
        /// Declared middleware registration points.
        TrustBoundaries,
        /// Declared authentication, authorization, validation, sanitization, limit and
        /// encryption shapes.
        AccessControls,
        /// A match of one catalog rule.
        Sinks,
        /// A committed configuration or data path, as a supporting node.
        SecurityConfiguration,
    }

    impl Lane {
        /// Every lane, in FR-24's order.
        pub const ALL: [Lane; 5] = [
            Lane::EntryPoints,
            Lane::TrustBoundaries,
            Lane::AccessControls,
            Lane::Sinks,
            Lane::SecurityConfiguration,
        ];

        /// The stable name the report and the envelope spell this lane with.
        pub const fn name(self) -> &'static str {
            match self {
                Lane::EntryPoints => "entry_points",
                Lane::TrustBoundaries => "trust_boundaries",
                Lane::AccessControls => "access_controls",
                Lane::Sinks => "sinks",
                Lane::SecurityConfiguration => "security_configuration",
            }
        }

        /// What an empty lane reports it looked for, so absence reads as a statement.
        pub const fn searched(self) -> &'static str {
            match self {
                Lane::EntryPoints => "entry-point declaration",
                Lane::TrustBoundaries => "trust-boundary declaration",
                Lane::AccessControls => "access-control declaration",
                Lane::Sinks => "sink shape of the rule catalog",
                Lane::SecurityConfiguration => "configuration or data path",
            }
        }
    }

    /// How much of the repository the read that produced an entry saw (FR-24).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Provenance {
        /// The inventory was built from a reviewed change and its files.
        ReviewedChanges,
        /// The whole tree this build reads was mapped deterministically, with no checks run.
        RepositoryMapping,
        /// Every selected in-scope check was attempted inside a budget.
        FullScan,
        /// The read covered part of the tree, and the unknowns say what it left out.
        PartialScan,
    }

    impl Provenance {
        /// Every provenance word, in FR-24's order.
        pub const ALL: [Provenance; 4] = [
            Provenance::ReviewedChanges,
            Provenance::RepositoryMapping,
            Provenance::FullScan,
            Provenance::PartialScan,
        ];

        /// The stable name the report and every entry spell it with.
        pub const fn name(self) -> &'static str {
            match self {
                Provenance::ReviewedChanges => "reviewed_changes",
                Provenance::RepositoryMapping => "repository_mapping",
                Provenance::FullScan => "full_scan",
                Provenance::PartialScan => "partial_scan",
            }
        }
    }

    /// The node types this cut can establish, named after FR-24's node table.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum NodeKind {
        /// An HTTP route registration call.
        Route,
        /// An exported handler the repository's framework dispatches to.
        HandlerExport,
        /// A process argument reader.
        CliInput,
        /// A queue subscription.
        QueueRegistration,
        /// A declared middleware registration point.
        Middleware,
        /// A declared control shape; [`Unit::family`] names which family.
        Control,
        /// A matched catalog rule.
        Sink,
        /// A committed path the classifier calls configuration.
        ConfigurationFile,
        /// A committed path the classifier calls data.
        DataAsset,
    }

    impl NodeKind {
        /// The stable name the report and the envelope spell this kind with.
        pub const fn name(self) -> &'static str {
            match self {
                NodeKind::Route => "route",
                NodeKind::HandlerExport => "handler_export",
                NodeKind::CliInput => "cli_input",
                NodeKind::QueueRegistration => "queue_registration",
                NodeKind::Middleware => "middleware",
                NodeKind::Control => "control",
                NodeKind::Sink => "sink",
                NodeKind::ConfigurationFile => "configuration_file",
                NodeKind::DataAsset => "data_asset",
            }
        }
    }

    /// The fields one entry of the attack surface map carries.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Unit {
        /// The lane the entry is presented in.
        pub lane: Lane,
        /// The node type the entry is.
        pub kind: NodeKind,
        /// The control family or sink language class, when the kind has one.
        pub family: Option<&'static str>,
        /// The directory the entry's path sits in, `.` at the root.
        pub subsystem: String,
        /// Repository-relative path of the file the entry is in.
        pub path: String,
        /// First line of the entry, 1-based, or absent when the entry is a path rather
        /// than a line (a configuration or data asset).
        pub line_start: Option<usize>,
        /// Last line of the entry, or absent for a path. A declared shape is matched within
        /// one line, so this is that line.
        pub line_end: Option<usize>,
        /// What the entry is: the literal fragments that matched, in the catalog's wording.
        pub shape: String,
        /// The entry's own symbol identity `{path}#{name}`, when its line declares a name.
        ///
        /// Containment is not parsed: a shape inside a declaration's body carries no
        /// identity, and the projection therefore under-claims rather than widening a
        /// judgement over a file.
        pub symbol: Option<String>,
        /// The catalog rule a sink matched.
        pub rule: Option<&'static str>,
        /// The catalog check a sink's rule maps to.
        pub check: Option<&'static str>,
        /// The catalog checks this entry is a review unit for.
        pub checks: Vec<&'static str>,
        /// The repository classifier's kinds for the entry's path.
        pub path_kinds: Vec<&'static str>,
        /// How much of the repository the read that produced this entry saw.
        pub provenance: Provenance,
        /// The evidence fingerprint: a digest of the committed facts above.
        pub evidence: String,
    }

    /// One lane and the entries discovered in it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct LaneView {
        /// The lane.
        pub lane: Lane,
        /// The entries, sorted by subsystem, path, line and kind.
        pub units: Vec<Unit>,
        /// Why the lane is empty, or `None` when it is not.
        pub reason: Option<String>,
    }

    /// Something this pass knows it did not establish.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Unknown {
        /// One of [`UNREAD_BUDGET`], [`UNSUPPORTED_LANGUAGE`] or [`UNREADABLE_PATH`].
        pub kind: &'static str,
        /// Repository-relative path the unknown is about.
        pub path: String,
        /// The language the path is written in, when the unknown is about one.
        pub language: Option<String>,
        /// What is unknown and why, in one sentence a reader can act on.
        pub reason: String,
    }

    /// One committed tree's structural inventory.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Inventory {
        /// The reference exactly as the caller spelled it.
        pub reference: String,
        /// The commit the reference resolved to.
        pub commit: String,
        /// The repository-relative scope the pass was limited to, or `None`.
        pub scope: Option<String>,
        /// How much of the repository the pass read.
        pub provenance: Provenance,
        /// Why the provenance is what it is, naming the bound that decided it.
        pub provenance_reason: String,
        /// The five lanes, in FR-24's order, each present whether or not it holds entries.
        pub lanes: Vec<LaneView>,
        /// Every path the pass knows it did not establish, in path order.
        pub unknowns: Vec<Unknown>,
        /// What this cut cannot establish, stated once for every report.
        pub limits: &'static [&'static str],
    }

    impl Inventory {
        /// Every entry of every lane, in report order.
        pub fn units(&self) -> impl Iterator<Item = &Unit> {
            self.lanes.iter().flat_map(|lane| lane.units.iter())
        }
    }

    /// What this cut cannot establish, stated once for every report.
    ///
    /// Each line is a limit of the read, not a disclaimer: it names the shape that is not
    /// discovered or the question the map does not answer, so a reader knows what the
    /// absence of an entry means.
    pub const LIMITS: &[&str] = &[
        "a sink is a matched shape of the rules catalog, not a proven defect, and the catalog \
         reads TypeScript, JavaScript and Rust only: a sink in another language is an unknown, \
         never silence",
        "an entry point, trust boundary or control is a declared literal shape on one line's code \
         text: comments and string literals are masked, a shape a delimiter splits is not matched, \
         and a registration whose route, handler or middleware is computed, generated or \
         registered from a table is not discovered",
        "an entry carries a symbol identity only when its own line declares a name; containment \
         is not parsed, so a symbol-scoped judgement covers an entry only when it recorded \
         exactly that identity, and a shape inside a declaration's body is under-claimed",
        "a configuration or data entry is discovered by path and its content is never read, so a \
         credential reference, policy flag or dependency version inside one is not established; a \
         judgement covers such an entry only when its evidence cites that exact path at the judged \
         commit, never because it declares the entry's kind",
        "an edge is drawn only where a stored row derives it: `calls` from a resolved call row of \
         the persisted graph, `guarded_by` from a declared control shape in the same committed \
         path, `checked_by` and `has_finding` from the candidate's coverage and finding rows; a \
         control's condition is an unknown because no row records it, and `reads`, `writes`, \
         `depends_on` and `exposes` have no stored source in this build and are named as not \
         drawn instead of guessed",
        "`may_flow_to` and `crosses_boundary` are inferred: a call path and a declared boundary \
         shape, never data flow, and both renderings say so wherever they print one; a trace is \
         bounded, states its bound and its truncation, detects cycles and summarises the \
         component rather than enumerating paths, so no report claims exhaustive path \
         enumeration",
        "an unresolved call site is an explicit unknown at the definition it sits in, and \
         reflection, generated code, dynamic dispatch and external service contracts are not \
         recorded by the persisted graph at all: they are stated as unknowns in every report, so \
         their absence from the edge set is never evidence that none exists",
        "the inventory reads committed blobs of the resolved commit only; a dirty worktree never \
         participates, and a path the commit does not carry is absent rather than unreadable",
    ];

    /// One declared shape: the fragments that must all appear on one code line.
    #[derive(Debug, Clone, Copy)]
    pub struct Shape {
        /// The lane the shape's entries are presented in.
        pub lane: Lane,
        /// The node type of the entry the shape establishes.
        pub kind: NodeKind,
        /// The control family, for a control shape.
        pub family: Option<&'static str>,
        /// The languages the shape is read in.
        pub languages: &'static [Language],
        /// The literal fragments that must all appear on one line.
        pub fragments: &'static [&'static str],
    }

    const TS_JS: &[Language] = &[Language::TypeScript, Language::JavaScript];
    const RUST: &[Language] = &[Language::Rust];

    const fn shape(
        lane: Lane,
        kind: NodeKind,
        family: Option<&'static str>,
        languages: &'static [Language],
        fragments: &'static [&'static str],
    ) -> Shape {
        Shape {
            lane,
            kind,
            family,
            languages,
            fragments,
        }
    }

    const fn route(fragments: &'static [&'static str]) -> Shape {
        shape(Lane::EntryPoints, NodeKind::Route, None, TS_JS, fragments)
    }

    const fn rest_route(fragments: &'static [&'static str]) -> Shape {
        shape(Lane::EntryPoints, NodeKind::Route, None, RUST, fragments)
    }

    const fn handler(fragments: &'static [&'static str]) -> Shape {
        shape(
            Lane::EntryPoints,
            NodeKind::HandlerExport,
            None,
            TS_JS,
            fragments,
        )
    }

    const fn argument_reader(
        languages: &'static [Language],
        fragments: &'static [&'static str],
    ) -> Shape {
        shape(
            Lane::EntryPoints,
            NodeKind::CliInput,
            None,
            languages,
            fragments,
        )
    }

    const fn subscription(fragments: &'static [&'static str]) -> Shape {
        shape(
            Lane::EntryPoints,
            NodeKind::QueueRegistration,
            None,
            TS_JS,
            fragments,
        )
    }

    const fn middleware(
        languages: &'static [Language],
        fragments: &'static [&'static str],
    ) -> Shape {
        shape(
            Lane::TrustBoundaries,
            NodeKind::Middleware,
            None,
            languages,
            fragments,
        )
    }

    const fn control(
        family: &'static str,
        languages: &'static [Language],
        fragments: &'static [&'static str],
    ) -> Shape {
        shape(
            Lane::AccessControls,
            NodeKind::Control,
            Some(family),
            languages,
            fragments,
        )
    }

    /// The declared shapes this cut reads, in match order.
    ///
    /// It is the one catalog this deliverable adds, because no shipped catalog knows a route
    /// from a middleware registration. Every entry is literal fragments on one line: a match
    /// establishes that the line carries them and nothing about reachability, and
    /// [`LIMITS`] says which registrations are therefore not discovered. Shapes are matched
    /// in this order, and a line matching two shapes of one kind and family yields one entry
    /// with the first shape's wording, so overlapping fragments never double a node.
    pub const SHAPES: &[Shape] = &[
        // Entry points: route registration.
        route(&["app.get("]),
        route(&["app.post("]),
        route(&["app.put("]),
        route(&["app.delete("]),
        route(&["app.patch("]),
        route(&["router.get("]),
        route(&["router.post("]),
        route(&["router.put("]),
        route(&["router.delete("]),
        route(&["router.patch("]),
        route(&["server.get("]),
        route(&["server.post("]),
        rest_route(&["#[get("]),
        rest_route(&["#[post("]),
        rest_route(&["#[put("]),
        rest_route(&["#[delete("]),
        rest_route(&["#[patch("]),
        // Entry points: an exported handler the framework dispatches to.
        handler(&["export ", "function GET("]),
        handler(&["export ", "function POST("]),
        handler(&["export ", "function PUT("]),
        handler(&["export ", "function DELETE("]),
        handler(&["export ", "function PATCH("]),
        // Entry points: argument readers.
        argument_reader(TS_JS, &["process.argv"]),
        argument_reader(RUST, &["env::args("]),
        argument_reader(RUST, &["env::args_os("]),
        argument_reader(RUST, &["#[arg("]),
        // Entry points: queue subscriptions.
        subscription(&["consumer.subscribe("]),
        subscription(&["channel.consume("]),
        subscription(&["queue.process("]),
        // Trust boundaries: a declared middleware registration point.
        middleware(TS_JS, &["app.use("]),
        middleware(TS_JS, &["router.use("]),
        middleware(TS_JS, &["server.use("]),
        middleware(RUST, &[".layer("]),
        // Access controls, by family.
        control("authentication", TS_JS, &["passport.authenticate("]),
        control("authentication", TS_JS, &["requireAuth("]),
        control("authentication", TS_JS, &["verifyToken("]),
        control("authentication", TS_JS, &["authenticate("]),
        control("authentication", RUST, &["login_required"]),
        control("authorization", TS_JS, &["checkPermission("]),
        control("authorization", TS_JS, &["hasPermission("]),
        control("authorization", TS_JS, &["requireRole("]),
        control("authorization", TS_JS, &["authorize("]),
        control("validation", TS_JS, &["schema.validate("]),
        control("validation", TS_JS, &["safeParse("]),
        control("validation", TS_JS, &["validate("]),
        control("sanitization", TS_JS, &["DOMPurify."]),
        control("sanitization", TS_JS, &["escapeHtml("]),
        control("sanitization", TS_JS, &["sanitize("]),
        control("resource_limit", TS_JS, &["rateLimit("]),
        control("resource_limit", TS_JS, &["RateLimiter("]),
        control("resource_limit", TS_JS, &["max_connections"]),
        control("encryption", TS_JS, &["createCipheriv("]),
        control("encryption", TS_JS, &["encrypt("]),
        control("encryption", TS_JS, &["decrypt("]),
    ];

    /// The text a shape reports: its literal fragments, in the catalog's wording.
    fn shape_text(shape: &Shape) -> String {
        format!(
            "a line carrying {}",
            shape
                .fragments
                .iter()
                .map(|fragment| format!("`{fragment}`"))
                .collect::<Vec<_>>()
                .join(" beside ")
        )
    }

    /// The security-lens checks whose own declarations name `scope`, in catalog order.
    ///
    /// This is the applicability rule: a lane states the scope it is about as the
    /// declaration names the catalog uses, and the checks that declare that scope are the
    /// review units of every entry in the lane. Editing a check's `invalidation` field
    /// therefore moves the map, and nothing here restates the catalog.
    pub fn checks_declaring(scope: &[&str]) -> Vec<&'static str> {
        crate::catalog::CHECKS
            .iter()
            .filter(|record| record.lens == "security")
            .filter(|record| {
                record
                    .invalidation
                    .iter()
                    .any(|dependency| scope.contains(dependency))
            })
            .map(|record| record.id)
            .collect()
    }

    /// The catalog checks one entry is a review unit for.
    fn applicable_checks(lane: Lane, check: Option<&'static str>) -> Vec<&'static str> {
        match lane {
            Lane::Sinks => check.into_iter().collect(),
            // A boundary and a control are about the identity and guard scopes their records
            // declare; an entry point is the scope its identity checks name outright.
            Lane::EntryPoints | Lane::TrustBoundaries => checks_declaring(&["entrypoints"]),
            Lane::AccessControls => checks_declaring(&["policy and guard definitions"]),
            Lane::SecurityConfiguration => checks_declaring(&[
                "sensitive assets",
                "configuration and dependency versions",
                "tool and agent boundaries",
            ]),
        }
    }

    /// The subsystem an entry belongs to: its own directory, `.` at the root.
    ///
    /// No manifest in this project declares subsystems, so the mechanical rule a reader can
    /// reproduce is the parent directory of the entry's path. Grouping is presentation only:
    /// it never changes an entry's identity, its fingerprint or its coverage.
    pub fn subsystem(path: &str) -> String {
        match path.rsplit_once('/') {
            Some((directory, _)) => {
                if directory.is_empty() {
                    ".".to_owned()
                } else {
                    directory.to_owned()
                }
            }
            None => ".".to_owned(),
        }
    }

    /// The attack surface map's structural inventory of `reference`, limited to `scope`.
    ///
    /// It resolves `reference` to a commit, lists the commit's regular files, selects the
    /// source paths of the languages the rule catalog reads and the configuration and data
    /// paths the classifier names, and reads the selected source text from the commit's
    /// blobs. Nothing else is read: no check is run, no judgement is made and no store is
    /// written.
    ///
    /// A `scope` limits the pass to one repository-relative path and everything below it.
    /// A source file the read leaves unread or cannot decode, a source file in a language
    /// this build does not read, and a file left over by [`MAX_SOURCE_FILES`] are explicit
    /// [`Unknown`]s and make the inventory a [`Provenance::PartialScan`].
    pub fn inventory(
        repo: &Path,
        reference: &str,
        scope: Option<&str>,
    ) -> Result<Inventory, Error> {
        let requested = scope;
        let scope = match requested {
            None => None,
            Some(raw) => Some(validate_scope(raw)?),
        };
        let commit = resolve_commit(repo, reference)?;
        let listing = list_committed_files(repo, &commit)?;
        let in_scope = |path: &str| match scope.as_deref() {
            None => true,
            Some(prefix) => path == prefix || path.starts_with(&format!("{prefix}/")),
        };
        // A selection that matches nothing is refused, before anything is reported: a
        // misspelled scope would otherwise read as a complete inventory of an empty scope.
        if let (Some(raw), Some(_)) = (requested, scope.as_deref())
            && !listing.iter().any(|entry| in_scope(&entry.path))
        {
            return Err(Error::EmptySurfaceScope {
                scope: raw.to_owned(),
                commit,
            });
        }
        let mut wanted: Vec<(String, Language)> = Vec::new();
        let mut assets: Vec<(String, Vec<&'static str>)> = Vec::new();
        let mut unknowns: Vec<Unknown> = Vec::new();
        for entry in &listing {
            let path = entry.path.as_str();
            if !in_scope(path) {
                continue;
            }
            if is_source_code(path) {
                match Language::of_path(path) {
                    Some(language) => wanted.push((path.to_owned(), language)),
                    None => unknowns.push(Unknown {
                        kind: UNSUPPORTED_LANGUAGE,
                        path: path.to_owned(),
                        language: Some(super::rules::language_name(path).to_owned()),
                        reason: format!(
                            "the commit carries this source file in {}, and the rule set reads \
                             TypeScript, JavaScript and Rust only: no sink or entry point in it \
                             is established",
                            super::rules::language_name(path)
                        ),
                    }),
                }
            } else {
                let kinds = path_kinds(path);
                if kinds.contains(&PathKind::Test) {
                    // A test, a fixture a test reads and a test's data are not production
                    // assets; the map is about what a running system exposes.
                    continue;
                }
                let named: Vec<&'static str> = kinds
                    .iter()
                    .filter(|kind| matches!(kind, PathKind::Configuration | PathKind::Data))
                    .map(|kind| kind.name())
                    .collect();
                if !named.is_empty() {
                    assets.push((path.to_owned(), named));
                }
            }
        }
        // The listing is path-ordered, so the budget keeps a stable prefix and names the
        // rest; `split_off` needs the boundary to be at a real element.
        if wanted.len() > MAX_SOURCE_FILES {
            for (path, _) in wanted.split_off(MAX_SOURCE_FILES) {
                unknowns.push(Unknown {
                    kind: UNREAD_BUDGET,
                    path,
                    language: None,
                    reason: format!(
                        "the pass reads at most {MAX_SOURCE_FILES} committed source files and \
                         left this one unread: nothing about it is established"
                    ),
                });
            }
        }
        let paths: Vec<String> = wanted.iter().map(|(path, _)| path.clone()).collect();
        let committed = read_committed_files(repo, &commit, &paths)?;
        let mut units: Vec<Unit> = Vec::new();
        for (path, language) in &wanted {
            let Some(text) = committed.files().get(path) else {
                unknowns.push(Unknown {
                    kind: UNREADABLE_PATH,
                    path: path.clone(),
                    language: None,
                    reason: "the commit carries this path and the reader got no UTF-8 text for \
                             it: it is unreadable, which is not the same statement as absent"
                        .to_owned(),
                });
                continue;
            };
            units.extend(read_source(path, *language, text));
        }
        for (path, kinds) in assets {
            let lane = Lane::SecurityConfiguration;
            let kind = if kinds.contains(&"configuration") {
                NodeKind::ConfigurationFile
            } else {
                NodeKind::DataAsset
            };
            units.push(Unit {
                lane,
                kind,
                family: None,
                subsystem: subsystem(&path),
                path: path.clone(),
                line_start: None,
                line_end: None,
                shape: format!(
                    "a committed path the classifier calls {}",
                    kinds.join(" and ")
                ),
                symbol: None,
                rule: None,
                check: None,
                checks: applicable_checks(lane, None),
                path_kinds: kinds,
                provenance: Provenance::PartialScan,
                evidence: String::new(),
            });
        }
        // The provenance is the read: a scope or any unknown means the pass saw part of the
        // tree, and nothing else does.
        let (provenance, provenance_reason) = match (&scope, unknowns.len()) {
            (None, 0) => (
                Provenance::RepositoryMapping,
                "the pass read every committed source file of a language this build reads \
                 and left no committed source file it selects unread; configuration and data \
                 paths are inventoried by path and their content is never read; no check was \
                 run, so this is a structural map of the tree and not a scan"
                    .to_owned(),
            ),
            (None, count) => (
                Provenance::PartialScan,
                format!(
                    "the pass left {count} committed path(s) it selects unread or \
                     unestablished; the unknowns name each one, and nothing here says a path \
                     it did not read is empty"
                ),
            ),
            (Some(prefix), count) => (
                Provenance::PartialScan,
                format!(
                    "the pass was limited to `{prefix}`, so it read part of the commit's tree, \
                     with {count} unknown(s) bounding what it could not read"
                ),
            ),
        };
        for unit in &mut units {
            unit.provenance = provenance;
            unit.evidence = evidence(unit);
        }
        unknowns.sort_by(|left, right| left.path.cmp(&right.path).then(left.kind.cmp(right.kind)));
        let lanes = Lane::ALL
            .iter()
            .map(|lane| {
                let mut selected: Vec<Unit> = units
                    .iter()
                    .filter(|unit| unit.lane == *lane)
                    .cloned()
                    .collect();
                selected.sort_by(|left, right| {
                    left.subsystem
                        .cmp(&right.subsystem)
                        .then(left.path.cmp(&right.path))
                        .then(left.line_start.cmp(&right.line_start))
                        .then(left.kind.cmp(&right.kind))
                        .then(left.rule.cmp(&right.rule))
                });
                let reason = selected
                    .is_empty()
                    .then(|| empty_reason(*lane, &unknowns, scope.as_deref()));
                LaneView {
                    lane: *lane,
                    units: selected,
                    reason,
                }
            })
            .collect();
        Ok(Inventory {
            reference: reference.to_owned(),
            commit,
            scope,
            provenance,
            provenance_reason,
            lanes,
            unknowns,
            limits: LIMITS,
        })
    }

    /// Why a lane holds nothing, in a sentence that names the bound on the absence.
    ///
    /// A scoped pass states what its scope holds and nothing about the repository: the
    /// repository-wide wording is only true when there is no scope, and a limited pass that
    /// borrowed it would claim a read it never made (FR-24's provenance rule, from the lane
    /// level).
    fn empty_reason(lane: Lane, unknowns: &[Unknown], scope: Option<&str>) -> String {
        let searched = lane.searched();
        match (scope, unknowns.is_empty()) {
            (None, true) => format!(
                "no {searched} this build reads appears in the content this pass read, and the \
                 pass read every committed source file of a language it reads at this commit: \
                 the lane is empty, not unreported"
            ),
            (None, false) => format!(
                "no {searched} this build reads appears in the content this pass read; \
                 {} committed path(s) are unknown to it, so their absence from this lane states \
                 nothing about them",
                unknowns.len()
            ),
            (Some(prefix), true) => format!(
                "no {searched} this build reads appears in the committed content of \
                 `{prefix}`; the pass read every committed source file of a language it reads \
                 within that scope and nothing outside it, so this lane states what the scope \
                 holds, not what the repository holds"
            ),
            (Some(prefix), false) => format!(
                "no {searched} this build reads appears in the committed content of \
                 `{prefix}`; {} committed path(s) within the scope are unknown to the pass, so \
                 their absence from this lane states nothing about them",
                unknowns.len()
            ),
        }
    }

    /// The scope this pass reads, or why the caller's spelling is not one.
    ///
    /// A scope narrows a read and never widens one. The rule is the store's own plain-path
    /// rule: a repository-relative path that is not absolute, has no `.` or `..` segment, no
    /// empty segment and no NUL, with a trailing `/` normalized away because it names the same
    /// path. An empty scope and an absolute scope are refused rather than read as "no scope":
    /// `--scope ''` and `--scope /` used to select the whole tree silently, and reporting that
    /// as a repository-wide read claims a scope the caller never gave. The way to inventory
    /// the whole tree is to omit `--scope`.
    fn validate_scope(scope: &str) -> Result<String, Error> {
        // Surrounding whitespace and a trailing `/` name the same path a caller meant; nothing
        // else about the spelling is normalized, so a scope is read as written.
        let trimmed = scope.trim();
        let path = trimmed.trim_end_matches('/');
        let reason = if trimmed.is_empty() {
            "an empty scope names no path; omit `--scope` to inventory the whole tree"
        } else if trimmed.starts_with('/') {
            "an absolute path is not repository-relative; omit `--scope` to inventory the whole \
             tree"
        } else if !crate::reconcile::plain_path(path) {
            "a scope is a plain repository-relative path: no `.` or `..` segment, no empty \
             segment and no NUL"
        } else {
            return Ok(path.to_owned());
        };
        Err(Error::InvalidSurfaceScope {
            scope: scope.to_owned(),
            reason,
        })
    }

    /// The evidence fingerprint of one entry: a digest of the committed facts it rests on.
    fn evidence(unit: &Unit) -> String {
        // A path-level entry states no line, so its fingerprint states none either: `-` is a
        // value no line number can be, which keeps a path unit's fingerprint from ever
        // colliding with a line unit's.
        let line = |line: Option<usize>| match line {
            Some(number) => number.to_string(),
            None => "-".to_owned(),
        };
        let mut parts: Vec<String> = vec![
            unit.lane.name().to_owned(),
            unit.kind.name().to_owned(),
            unit.path.clone(),
            line(unit.line_start),
            line(unit.line_end),
            unit.shape.clone(),
        ];
        if let Some(family) = unit.family {
            parts.push("family".to_owned());
            parts.push(family.to_owned());
        }
        if let Some(symbol) = unit.symbol.as_deref() {
            parts.push("symbol".to_owned());
            parts.push(symbol.to_owned());
        }
        if let Some(rule) = unit.rule {
            parts.push("rule".to_owned());
            parts.push(rule.to_owned());
        }
        let fields: Vec<&str> = parts.iter().map(String::as_str).collect();
        crate::catalog::digest(&fields)
    }

    /// The entries one committed source file establishes, in line order.
    fn read_source(path: &str, language: Language, text: &str) -> Vec<Unit> {
        let lines: Vec<&str> = text
            .lines()
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let code = super::documentation::code_lines(&lines, language);
        // The entry-point, boundary and control shapes are matched in the line's code text:
        // a route in a comment or inside a string literal is text, and code beside a string on
        // the same line is still code.
        let masked = super::documentation::code_text(&lines, language);
        let declarations: BTreeMap<usize, String> =
            super::tests::declarations_of(path, language, text)
                .into_iter()
                .map(|declaration| (declaration.line_start, declaration.name))
                .collect();
        let kinds: Vec<&'static str> = path_kinds(path).iter().map(|kind| kind.name()).collect();
        let subsystem = subsystem(path);
        let mut units = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let number = index + 1;
            let symbol = declarations
                .get(&number)
                .map(|name| format!("{path}#{name}"));
            // A line yields one entry per kind and family: two shapes of one kind and
            // family that both match describe one node, and the first in table order names
            // it.
            let mut matched: Vec<(NodeKind, Option<&'static str>, String)> = Vec::new();
            for shape in SHAPES {
                if !shape.languages.contains(&language)
                    || !line_has(&masked[index], shape.fragments)
                {
                    continue;
                }
                if matched
                    .iter()
                    .any(|(kind, family, _)| *kind == shape.kind && *family == shape.family)
                {
                    continue;
                }
                matched.push((shape.kind, shape.family, shape_text(shape)));
            }
            for (kind, family, shape) in matched {
                let lane = match kind {
                    NodeKind::Route
                    | NodeKind::HandlerExport
                    | NodeKind::CliInput
                    | NodeKind::QueueRegistration => Lane::EntryPoints,
                    NodeKind::Middleware => Lane::TrustBoundaries,
                    NodeKind::Control => Lane::AccessControls,
                    NodeKind::Sink | NodeKind::ConfigurationFile | NodeKind::DataAsset => {
                        continue;
                    }
                };
                units.push(Unit {
                    lane,
                    kind,
                    family,
                    subsystem: subsystem.clone(),
                    path: path.to_owned(),
                    line_start: Some(number),
                    line_end: Some(number),
                    shape,
                    symbol: symbol.clone(),
                    rule: None,
                    check: None,
                    checks: applicable_checks(lane, None),
                    path_kinds: kinds.clone(),
                    provenance: Provenance::PartialScan,
                    evidence: String::new(),
                });
            }
            // A sink is one entry per rule that matched: two rules name two checks, and the
            // row that decides each one's coverage is its own. The rules catalog matches a
            // line of committed text, so this lane keeps the module's own matching — masked to
            // lines that begin in code, so a match inside a block comment is not a node here —
            // because the sink lane must not disagree with the module that mints the finding.
            if !code[index] {
                continue;
            }
            for rule in super::rules::RULES
                .iter()
                .filter(|rule| rule.reads(language))
            {
                if rule.matches(line).is_none() {
                    continue;
                }
                units.push(Unit {
                    lane: Lane::Sinks,
                    kind: NodeKind::Sink,
                    family: None,
                    subsystem: subsystem.clone(),
                    path: path.to_owned(),
                    line_start: Some(number),
                    line_end: Some(number),
                    shape: rule.description.to_owned(),
                    symbol: symbol.clone(),
                    rule: Some(rule.id),
                    check: Some(rule.check),
                    checks: applicable_checks(Lane::Sinks, Some(rule.check)),
                    path_kinds: kinds.clone(),
                    provenance: Provenance::PartialScan,
                    evidence: String::new(),
                });
            }
        }
        units
    }

    /// What one coverage row's stored state says, as the four FR-24 labels and the
    /// excluded case.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RowLabel {
        /// The check's judgement covers this unit, is current and passed.
        Verified,
        /// The check's judgement covers this unit, is current and failed. The store refuses a
        /// failure with no finding behind it, so this is a supported failure and never a pass.
        Failed,
        /// The judgement covering this unit was invalidated.
        Stale,
        /// Nothing covers the unit, nothing was judged, or the judgement is `inconclusive`.
        Unverified,
        /// The check does not apply here: excluded from the applicable rows, never a pass.
        NotApplicable,
    }

    impl RowLabel {
        /// The stable name the report and the envelope spell this row with.
        pub const fn name(self) -> &'static str {
            match self {
                RowLabel::Verified => "verified",
                RowLabel::Failed => "failed",
                RowLabel::Stale => "stale",
                RowLabel::Unverified => "unverified",
                RowLabel::NotApplicable => "not_applicable",
            }
        }
    }

    /// The four labels one unit's summary shows, plus the excluded case.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Label {
        /// A currently supported open finding, or a current failed judgement.
        Finding,
        /// Evidence that covered something here was invalidated.
        Stale,
        /// Unknown, pending, incomplete or not yet assessed.
        Unverified,
        /// Every required scoped check is current and passed, with no unresolved finding.
        Verified,
        /// Every applicable check does not apply, so the unit is outside the denominator.
        Excluded,
    }

    impl Label {
        /// The stable name the report and the envelope spell this label with.
        pub const fn name(self) -> &'static str {
            match self {
                Label::Finding => "finding",
                Label::Stale => "stale",
                Label::Unverified => "unverified",
                Label::Verified => "verified",
                Label::Excluded => "excluded",
            }
        }

        /// The one-color precedence FR-24 states: `finding > stale > unverified > verified`.
        ///
        /// A larger number wins. [`Label::Excluded`] is not on the ladder: a unit with no
        /// applicable check is excluded scope, shown apart rather than ranked.
        pub const fn precedence(self) -> u8 {
            match self {
                Label::Finding => 4,
                Label::Stale => 3,
                Label::Unverified => 2,
                Label::Verified => 1,
                Label::Excluded => 0,
            }
        }
    }

    /// What one unit's rows and attached findings add up to.
    ///
    /// The counts are reported independently of the label: a unit can carry a finding and
    /// stale checks at once, and hiding either behind the other is what FR-24 forbids.
    /// `findings` counts the open attached findings, `unresolved_findings` every attached
    /// finding that is not resolved or obsolete, and `published_findings` the attached ones
    /// whose verification is `static_verified` or `runtime_confirmed`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct UnitCounts {
        /// Open findings attached to the unit.
        pub findings: usize,
        /// Attached findings whose state is neither `resolved` nor `obsolete`.
        pub unresolved_findings: usize,
        /// Attached findings published as `static_verified` or `runtime_confirmed`.
        pub published_findings: usize,
        /// Rows whose judgement is current and failed.
        pub failed_checks: usize,
        /// Rows whose judgement was invalidated.
        pub stale_checks: usize,
        /// Rows with nothing covering them, nothing judged, or an inconclusive judgement.
        ///
        /// It is the count behind the `unverified` label and includes
        /// [`UnitCounts::inconclusive_checks`].
        pub unverified_checks: usize,
        /// Of the unverified rows, the ones a current judgement concluded `inconclusive` about.
        ///
        /// The label is still `unverified` (FR-24's gloss covers "incomplete"), but the row is
        /// not unjudged: a judgement with an outcome was made, so the unit counts as evaluated
        /// and never as clean.
        pub inconclusive_checks: usize,
        /// Rows whose judgement is current and passed.
        pub verified_checks: usize,
        /// Rows the check does not apply to.
        pub excluded_checks: usize,
    }

    impl UnitCounts {
        /// The applicable rows: every row except the ones the check does not apply to.
        pub const fn applicable(&self) -> usize {
            self.failed_checks + self.stale_checks + self.unverified_checks + self.verified_checks
        }

        /// The displayed label, by FR-24's precedence.
        ///
        /// A unit whose every row is `not_applicable` has no applicable row and is excluded
        /// scope; a unit with no row at all is `unverified`, because nothing was assessed.
        pub fn label(&self) -> Label {
            if self.findings > 0 || self.failed_checks > 0 {
                return Label::Finding;
            }
            if self.stale_checks > 0 {
                return Label::Stale;
            }
            if self.unverified_checks > 0 {
                return Label::Unverified;
            }
            if self.verified_checks > 0 {
                return Label::Verified;
            }
            if self.excluded_checks > 0 {
                return Label::Excluded;
            }
            Label::Unverified
        }

        /// Whether the unit counts as evaluated: a current judgement of any outcome covers it,
        /// or a published finding is attached to it.
        ///
        /// "Any outcome" includes `inconclusive`: a judgement that could not decide is still a
        /// judgement that was made, so the unit is evaluated and never clean. A static-verified
        /// finding counts as evaluated and is explicitly not clean; a merely proposed one is
        /// unresolved and counts as neither.
        pub fn is_evaluated(&self) -> bool {
            self.verified_checks + self.failed_checks + self.inconclusive_checks > 0
                || self.published_findings > 0
        }

        /// Whether the unit is clean-current: every applicable row is current and passed, and
        /// no unresolved finding is attached.
        pub fn is_clean(&self) -> bool {
            self.verified_checks > 0
                && self.failed_checks == 0
                && self.stale_checks == 0
                && self.unverified_checks == 0
                && self.unresolved_findings == 0
        }
    }

    /// The denominators one inventory's coverage is reported against.
    ///
    /// `discovered_units` is every entry; `denominator_units` is the discovered in-scope
    /// units — those with at least one applicable row — and `excluded_units` is what
    /// `not_applicable` removed from it. Evaluated and clean-current are counted over the
    /// denominator and reported apart, because a unit can be evaluated without being clean.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Totals {
        /// Every discovered entry.
        pub discovered_units: usize,
        /// Discovered entries with at least one applicable row.
        pub denominator_units: usize,
        /// Discovered entries whose every row is `not_applicable`.
        pub excluded_units: usize,
        /// Units with a current judgement or a published attached finding.
        pub evaluated_units: usize,
        /// Units whose every applicable row is current and passed, with no unresolved finding.
        pub clean_units: usize,
        /// Rows that count towards the denominator.
        pub applicable_rows: usize,
        /// Rows a check does not apply to.
        pub excluded_rows: usize,
        /// Rows whose judgement is current and passed.
        pub verified_rows: usize,
        /// Rows whose judgement is current and failed.
        pub failed_rows: usize,
        /// Rows whose judgement was invalidated.
        pub stale_rows: usize,
        /// Rows with nothing covering them, nothing judged, or an inconclusive judgement.
        pub unverified_rows: usize,
        /// Of the unverified rows, the ones a current judgement concluded `inconclusive` about.
        pub inconclusive_rows: usize,
        /// Findings attached to a discovered unit, each counted once whatever its state.
        ///
        /// [`Totals::add`] does not touch it: a per-unit sum counts attachments, and one finding
        /// that attaches to two units is still one finding. The projection fills it from the
        /// distinct set it built while attaching, so this number and the unattached list describe
        /// the same population — the candidate's findings.
        pub attached_findings: usize,
    }

    impl Totals {
        /// Count one unit into the totals.
        pub fn add(&mut self, counts: &UnitCounts) {
            self.discovered_units += 1;
            if counts.applicable() == 0 {
                self.excluded_units += 1;
            } else {
                self.denominator_units += 1;
                if counts.is_evaluated() {
                    self.evaluated_units += 1;
                }
                if counts.is_clean() {
                    self.clean_units += 1;
                }
            }
            self.applicable_rows += counts.applicable();
            self.excluded_rows += counts.excluded_checks;
            self.verified_rows += counts.verified_checks;
            self.failed_rows += counts.failed_checks;
            self.stale_rows += counts.stale_checks;
            self.unverified_rows += counts.unverified_checks;
            self.inconclusive_rows += counts.inconclusive_checks;
        }
    }

    /// Whether `line` carries every fragment of a shape.
    fn line_has(line: &str, fragments: &[&str]) -> bool {
        fragments.iter().all(|fragment| line.contains(fragment))
    }
}

/// FR-24's edge set over the persisted structural graph, its inferred edges, its explicit
/// unknowns and its bounded traversal.
///
/// The edges are a projection and not a second graph: every row this module draws comes from
/// the store's `definitions`, `resolved_calls` and `unresolved_call_sites` rows of one graph
/// revision, or from the coverage and finding rows the inventory already projects (the two
/// edge kinds the report adds from there are named where they are built). An edge this build
/// cannot derive from a stored row is **not drawn**, and the report names it with the reason,
/// because an invented edge is worse than a missing one.
pub mod edges {
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::path::Path;

    use super::surface::{Inventory, Lane};
    use crate::Error;
    use crate::git::read_committed_files;

    /// The most call edges one traversal expands from one start, in one direction.
    ///
    /// The bound exists so a trace of a large graph finishes: it is stated in the report, and
    /// reaching it makes the trace partial with the truncation named. It is never a silent
    /// truncation and never a claim that the pairs beyond it do not exist.
    pub const MAX_TRACE_DEPTH: usize = 24;

    /// The most nodes one traversal reports from one start.
    pub const MAX_TRACE_NODES: usize = 2_000;

    /// The most traces one report carries, forward and reverse together.
    pub const MAX_TRACES: usize = 64;

    /// One stored definition, as the persistence layer read it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Definition {
        /// Repository-relative path of the file holding the definition.
        pub path: String,
        /// Name of the definition.
        pub name: String,
        /// Element kind as a stable lowercase name, `module` for a file namespace symbol.
        pub kind: String,
        /// 1-based line the definition starts on.
        pub line: usize,
        /// Byte offset where the definition starts in its committed file.
        pub span_start: usize,
        /// Byte offset where the definition ends in its committed file.
        pub span_end: usize,
    }

    /// One stored resolved call edge.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Call {
        /// Path of the file holding the calling definition.
        pub caller_path: String,
        /// Name of the calling definition.
        pub caller_name: String,
        /// 1-based line of the calling definition.
        pub caller_line: usize,
        /// Path of the file holding the called definition.
        pub callee_path: String,
        /// Name of the called definition.
        pub callee_name: String,
        /// Confidence tier the resolver recorded.
        pub confidence: String,
    }

    /// One stored call site that produced no resolved call edge.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CallSite {
        /// Path of the file holding the call site.
        pub path: String,
        /// The callee name exactly as written at the call site.
        pub name: String,
        /// 1-based line of the call site.
        pub line: usize,
    }

    /// The persisted structural graph of one commit, as its three tables hold it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Rows {
        /// The commit the graph revision is stored for.
        pub commit: String,
        /// The stored definitions.
        pub definitions: Vec<Definition>,
        /// The stored resolved calls.
        pub calls: Vec<Call>,
        /// The stored unresolved call sites.
        pub unresolved: Vec<CallSite>,
        /// The tables the reader cut short, empty when it read every row.
        pub truncated: Vec<&'static str>,
    }

    /// The store holds no revision row for this commit.
    pub const GRAPH_NOT_STORED: &str = "graph_not_stored";
    /// The store holds a revision row for this commit and no graph rows in it.
    pub const GRAPH_EMPTY: &str = "graph_empty";
    /// The stored graph holds definitions, and none of them inside the inventory's scope.
    pub const NO_NODES_IN_SCOPE: &str = "no_nodes_in_scope";
    /// The reader stopped at its row bound, so the edge set is partial.
    pub const GRAPH_TRUNCATED: &str = "graph_truncated";
    /// A call site the resolver could not place.
    pub const UNRESOLVED_CALL: &str = "unresolved_call";
    /// A call row naming a definition no stored row holds.
    pub const MISSING_DEFINITION: &str = "missing_definition";
    /// A call row naming a definition identity more than one stored row carries.
    pub const AMBIGUOUS_DEFINITION: &str = "ambiguous_definition";
    /// An inventory unit whose line belongs to no stored definition.
    pub const NO_STORED_DEFINITION: &str = "no_stored_definition";
    /// A call row whose endpoint is outside the scope the inventory read.
    pub const OUT_OF_SCOPE: &str = "out_of_scope";
    /// A traversal that reached its bound, so pairs beyond it are not established.
    pub const TRACE_BOUND: &str = "trace_bound";
    /// The condition a declared control applies under, which no stored row records.
    pub const CONTROL_CONDITIONS: &str = "control_conditions";
    /// A definition's committed file text could not be read, so containment is not established.
    pub const UNREADABLE_DEFINITION_FILE: &str = "unreadable_definition_file";

    /// FR-24's edge names, in the order the PRD lists them.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum EdgeKind {
        /// One definition calls another, from a stored resolved call row.
        Calls,
        /// A unit may carry a value to another, inferred from call reachability.
        MayFlowTo,
        /// A traversed path passes a declared trust-boundary shape.
        CrossesBoundary,
        /// A declared control shape is in the same committed path.
        GuardedBy,
        /// A unit reads a resource. No stored row derives it in this build.
        Reads,
        /// A unit writes a resource. No stored row derives it in this build.
        Writes,
        /// A unit depends on another. No stored row derives it in this build.
        DependsOn,
        /// A unit exposes an entry. No stored row derives it in this build.
        Exposes,
        /// A unit is a review unit for a catalog check.
        CheckedBy,
        /// A finding is attached to a unit.
        HasFinding,
    }

    impl EdgeKind {
        /// Every edge name, in FR-24's order.
        pub const ALL: [EdgeKind; 10] = [
            EdgeKind::Calls,
            EdgeKind::MayFlowTo,
            EdgeKind::CrossesBoundary,
            EdgeKind::GuardedBy,
            EdgeKind::Reads,
            EdgeKind::Writes,
            EdgeKind::DependsOn,
            EdgeKind::Exposes,
            EdgeKind::CheckedBy,
            EdgeKind::HasFinding,
        ];

        /// The stable name the report and the envelope spell this edge with.
        pub const fn name(self) -> &'static str {
            match self {
                EdgeKind::Calls => "calls",
                EdgeKind::MayFlowTo => "may_flow_to",
                EdgeKind::CrossesBoundary => "crosses_boundary",
                EdgeKind::GuardedBy => "guarded_by",
                EdgeKind::Reads => "reads",
                EdgeKind::Writes => "writes",
                EdgeKind::DependsOn => "depends_on",
                EdgeKind::Exposes => "exposes",
                EdgeKind::CheckedBy => "checked_by",
                EdgeKind::HasFinding => "has_finding",
            }
        }

        /// The table or derivation this edge comes from, or `None` when it has no stored
        /// source in this build.
        ///
        /// This is the edge's provenance stated once, so a reader can tell a stored fact from
        /// an inferred one without reading the report's prose.
        pub const fn source(self) -> Option<&'static str> {
            match self {
                EdgeKind::Calls => Some("resolved_calls"),
                EdgeKind::GuardedBy => Some("declared control shape in the same committed path"),
                EdgeKind::CheckedBy => Some("coverage_units"),
                EdgeKind::HasFinding => Some("findings"),
                EdgeKind::MayFlowTo => Some("traversal over calls edges"),
                EdgeKind::CrossesBoundary => {
                    Some("declared trust-boundary shape on the traversed path")
                }
                EdgeKind::Reads | EdgeKind::Writes | EdgeKind::DependsOn | EdgeKind::Exposes => {
                    None
                }
            }
        }

        /// Whether this edge is inferred rather than read from a stored row.
        pub const fn inferred(self) -> bool {
            matches!(self, EdgeKind::MayFlowTo | EdgeKind::CrossesBoundary)
        }
    }

    /// Whether an edge is a stored fact or an inference this build draws.
    ///
    /// `Inferred` is not a weaker label for the same claim: an inferred edge is a different
    /// statement — a call path, a declared shape — and FR-24 forbids reading it as data flow.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum Derivation {
        /// Read from a stored row.
        Exact,
        /// Drawn by this build from a stated basis.
        Inferred,
    }

    impl Derivation {
        /// The stable name the report spells this derivation with.
        pub const fn name(self) -> &'static str {
            match self {
                Derivation::Exact => "exact",
                Derivation::Inferred => "inferred",
            }
        }
    }

    /// One edge of the map.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Edge {
        /// The edge name.
        pub kind: EdgeKind,
        /// The node the edge starts at.
        pub from: String,
        /// The node the edge ends at.
        pub to: String,
        /// Whether the edge is a stored fact or an inference.
        pub derivation: Derivation,
        /// What the inference rests on, absent for an exact edge.
        pub basis: Option<String>,
        /// The stored facts the edge names, in one line a reader can check.
        pub evidence: String,
    }

    /// One node of the map: a stored definition the inventory's units sit on.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Node {
        /// The identity `{path}#{name}`, which is how the stored call rows name a definition.
        pub id: String,
        /// Repository-relative path of the file holding the definition.
        pub path: String,
        /// Name of the definition.
        pub name: String,
        /// Element kind, `module` for a file namespace symbol.
        pub kind: String,
        /// 1-based first line of the definition.
        pub line: usize,
        /// 1-based last line of the definition, from its committed byte span.
        pub last_line: usize,
    }

    impl Node {
        /// Whether this node is a file namespace symbol rather than a definition.
        ///
        /// A module symbol spans its whole file and carries no name a control or a check is
        /// about, so it takes part in calls (the extractor attributes a module-level call to
        /// it) but never receives a `guarded_by` or `checked_by` edge.
        pub fn is_module(&self) -> bool {
            self.kind == "module"
        }
    }

    /// Something the edge set knows it did not establish.
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    pub struct GraphUnknown {
        /// One of this module's unknown kinds.
        pub kind: &'static str,
        /// The node the unknown sits at, when one is established.
        pub node: Option<String>,
        /// Repository-relative path it is about, when one is established.
        pub path: Option<String>,
        /// 1-based line it is about, when one is established.
        pub line: Option<usize>,
        /// The name at the site, for a call site.
        pub name: Option<String>,
        /// What is unknown and why, in one sentence a reader can act on.
        pub note: String,
    }

    /// One strongly connected component of the call graph.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Component {
        /// How many definitions the component holds.
        pub size: usize,
        /// Its members, in identity order.
        pub nodes: Vec<String>,
        /// The summary the report shows instead of enumerating the paths through it.
        pub summary: String,
    }

    /// Which way a traversal walks the call edges.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum Direction {
        /// Entry point to sink: along the calls a definition makes.
        Forward,
        /// Sink to entry point: along the calls made to a definition.
        Reverse,
    }

    impl Direction {
        /// The stable name the report and the envelope spell this direction with.
        pub const fn name(self) -> &'static str {
            match self {
                Direction::Forward => "forward",
                Direction::Reverse => "reverse",
            }
        }
    }

    /// One node a traversal reached, with its shortest distance and how it was reached.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Step {
        /// The node.
        pub node: String,
        /// Shortest number of call edges from the start.
        pub distance: usize,
        /// The node one edge closer to the start, absent for the start itself.
        pub parent: Option<String>,
    }

    /// One bounded traversal.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Trace {
        /// The node the traversal started from.
        pub start: String,
        /// Which way it walked.
        pub direction: Direction,
        /// Every node it reached, once, at its shortest distance.
        pub steps: Vec<Step>,
        /// Whether the bound stopped it before the reachable set was exhausted.
        pub partial: bool,
        /// What stopped it, when the bound did.
        pub stopped_at: Option<String>,
        /// How many edges it did not expand at the bound.
        pub dropped: usize,
        /// The summary of the component the start sits in, when it sits in one.
        pub component: Option<String>,
    }

    /// The edge set of one inventory, over one stored graph.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Graph {
        /// The commit the stored graph is of.
        pub commit: String,
        /// Whether the store holds a revision row for the commit.
        ///
        /// A revision row is the store's identity for a commit, written by whoever pins it, so
        /// it exists long before — and without — any extracted graph. `stored` is the stronger
        /// statement: rows were read and they hold something.
        pub revision: bool,
        /// Whether a stored graph with rows was read at all.
        pub stored: bool,
        /// The tables the reader cut short, empty when it read every row.
        pub truncated: Vec<&'static str>,
        /// Every node, in identity order.
        pub nodes: Vec<Node>,
        /// The exact edges, sorted by kind, then endpoints.
        pub edges: Vec<Edge>,
        /// The inferred edges, sorted by kind, then endpoints.
        pub inferred: Vec<Edge>,
        /// The edges this build does not draw, with the reason.
        pub not_drawn: Vec<(EdgeKind, &'static str)>,
        /// What the edge set knows it did not establish.
        pub unknowns: Vec<GraphUnknown>,
        /// The kinds no stored row records, stated for every report.
        pub standing: Vec<GraphUnknown>,
        /// The call graph's cycles, summarised.
        pub components: Vec<Component>,
        /// The bounded traversals, forward first.
        pub traces: Vec<Trace>,
        /// How many start nodes the trace budget left out.
        pub starts_truncated: usize,
        /// The traversal bound.
        pub depth: usize,
        /// The per-trace node bound.
        pub max_nodes: usize,
        /// The trace bound.
        pub max_traces: usize,
        /// The node each inventory unit sits on, keyed by the unit's evidence fingerprint.
        pub unit_nodes: BTreeMap<String, String>,
    }

    impl Graph {
        /// The node an inventory unit sits on, when one is established.
        pub fn node_of(&self, unit_evidence: &str) -> Option<&str> {
            self.unit_nodes.get(unit_evidence).map(String::as_str)
        }

        /// The component summary for one node, when it sits in a cycle.
        pub fn component_of(&self, node: &str) -> Option<&Component> {
            self.components
                .iter()
                .find(|component| component.nodes.iter().any(|member| member == node))
        }
    }

    /// FR-24's edge set over the stored graph of `inventory`'s commit.
    ///
    /// `rows` is the persisted graph of the commit, or `None` when the store holds none: a
    /// tree whose graph was never stored reports that and draws no edge, because an edge set
    /// built from the sources instead would be a second graph rather than the projection
    /// FR-24 asks for.
    ///
    /// `depth` bounds every traversal; it is the caller's, and `0` is refused because an empty
    /// result would read as "nothing is reachable".
    pub fn project(
        repo: &Path,
        inventory: &Inventory,
        rows: Option<Rows>,
        depth: usize,
    ) -> Result<Graph, Error> {
        if depth < 1 {
            return Err(Error::InvalidTraceDepth { depth });
        }
        let mut graph = Graph {
            commit: inventory.commit.clone(),
            revision: false,
            stored: false,
            truncated: Vec::new(),
            nodes: Vec::new(),
            edges: Vec::new(),
            inferred: Vec::new(),
            not_drawn: EdgeKind::ALL
                .iter()
                .filter(|kind| kind.source().is_none())
                .map(|kind| {
                    (*kind, "no stored source in this build: the persisted structural graph records definitions and resolved calls only, so this edge is not drawn rather than guessed")
                })
                .collect(),
            unknowns: Vec::new(),
            standing: standing_unknowns(),
            components: Vec::new(),
            traces: Vec::new(),
            starts_truncated: 0,
            depth,
            max_nodes: MAX_TRACE_NODES,
            max_traces: MAX_TRACES,
            unit_nodes: BTreeMap::new(),
        };
        let Some(rows) = rows else {
            graph.unknowns.push(GraphUnknown {
                kind: GRAPH_NOT_STORED,
                node: None,
                path: None,
                line: None,
                name: None,
                note: format!(
                    "no structural graph is stored for {}: the surface command reads the \
                     persisted graph and never builds one, so no edge is drawn and nothing \
                     here says a call does not exist",
                    inventory.commit
                ),
            });
            return Ok(graph);
        };
        graph.revision = true;
        graph.commit = rows.commit.clone();
        // A revision row is not a graph: it is the identity a pinned commit gets, and nothing in
        // this build stores definitions or calls behind it unless a graph was extracted. An empty
        // edge set here is not a statement about the code, so it is said in those words.
        if rows.definitions.is_empty() && rows.calls.is_empty() && rows.unresolved.is_empty() {
            graph.unknowns.push(GraphUnknown {
                kind: GRAPH_EMPTY,
                node: None,
                path: None,
                line: None,
                name: None,
                note: "the store holds a revision row for this commit and no definitions, \
                       resolved calls or unresolved call sites: either no graph was extracted \
                       for it or the commit holds no source this build extracts, and the two \
                       cannot be told apart here, so no edge is drawn and this empty edge set \
                       says nothing about the code"
                    .to_owned(),
            });
            return Ok(graph);
        }
        graph.stored = true;
        graph.truncated = rows.truncated.clone();
        if !rows.truncated.is_empty() {
            graph.unknowns.push(GraphUnknown {
                kind: GRAPH_TRUNCATED,
                node: None,
                path: None,
                line: None,
                name: None,
                note: format!(
                    "the stored graph of {} holds more rows than this read takes for {}: the \
                     edge set is partial, and an edge that is absent here is not evidence that \
                     the call does not exist",
                    rows.commit,
                    rows.truncated.join(", ")
                ),
            });
        }
        let scope = inventory.scope.as_deref();
        let in_scope = |path: &str| match scope {
            None => true,
            Some(prefix) => path == prefix || path.starts_with(&format!("{prefix}/")),
        };
        // The committed text of the files that hold definitions: its spans are byte offsets, so
        // the text is what turns a span into the last line it covers. A file the reader cannot
        // read leaves containment unestablished, which is an unknown and never an absent
        // definition.
        let paths: Vec<String> = rows
            .definitions
            .iter()
            .map(|definition| definition.path.clone())
            .filter(|path| in_scope(path))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let texts = match read_committed_files(repo, &rows.commit, &paths) {
            Ok(committed) => committed.files().clone(),
            Err(Error::RevisionNotCommit { .. }) => BTreeMap::new(),
            Err(error) => return Err(error),
        };
        let mut ambiguous: BTreeSet<String> = BTreeSet::new();
        let mut identities: BTreeMap<String, usize> = BTreeMap::new();
        for definition in rows.definitions.iter().filter(|d| in_scope(&d.path)) {
            *identities
                .entry(format!("{}#{}", definition.path, definition.name))
                .or_default() += 1;
        }
        for (identity, count) in &identities {
            if *count > 1 {
                ambiguous.insert(identity.clone());
            }
        }
        for definition in rows.definitions.iter().filter(|d| in_scope(&d.path)) {
            let id = format!("{}#{}", definition.path, definition.name);
            if ambiguous.contains(&id) {
                continue;
            }
            // A file whose text was not read leaves the definition at its own line, which
            // under-claims containment rather than guessing it.
            let last_line = match texts.get(&definition.path) {
                Some(text) => line_of(text, definition.span_end),
                None => definition.line,
            };
            graph.nodes.push(Node {
                id,
                path: definition.path.clone(),
                name: definition.name.clone(),
                kind: definition.kind.clone(),
                line: definition.line,
                last_line: last_line.max(definition.line),
            });
        }
        for identity in &ambiguous {
            let (path, name) = identity
                .rsplit_once('#')
                .map(|(path, name)| (path.to_owned(), name.to_owned()))
                .unwrap_or((identity.clone(), String::new()));
            graph.unknowns.push(GraphUnknown {
                kind: AMBIGUOUS_DEFINITION,
                node: Some(identity.clone()),
                path: Some(path),
                line: None,
                name: Some(name),
                note: "more than one stored definition carries this identity, so no call edge \
                       is drawn through it: the graph cannot say which definition a call means"
                    .to_owned(),
            });
        }
        if paths.iter().any(|path| !texts.contains_key(path.as_str())) {
            let missing: Vec<String> = paths
                .iter()
                .filter(|path| !texts.contains_key(path.as_str()))
                .cloned()
                .collect();
            for path in missing {
                graph.unknowns.push(GraphUnknown {
                    kind: UNREADABLE_DEFINITION_FILE,
                    node: None,
                    path: Some(path.clone()),
                    line: None,
                    name: None,
                    note: "the commit holds this file and the reader got no text for it: the \
                           line range of its definitions is not established, so a unit inside \
                           one of them is not placed on a node"
                        .to_owned(),
                });
            }
        }
        graph.nodes.sort_by(|left, right| left.id.cmp(&right.id));
        if graph.nodes.is_empty()
            && let Some(prefix) = scope
        {
            graph.unknowns.push(GraphUnknown {
                kind: NO_NODES_IN_SCOPE,
                node: None,
                path: Some(prefix.to_owned()),
                line: None,
                name: None,
                note: format!(
                    "the stored graph of this commit holds definitions and none of them is \
                     inside `{prefix}`: no edge is drawn inside the scope, and that says \
                     nothing about the code outside it"
                ),
            });
        }
        let node_paths: BTreeMap<String, (String, bool)> = graph
            .nodes
            .iter()
            .map(|node| (node.id.clone(), (node.path.clone(), node.is_module())))
            .collect();
        // --- the units sit on nodes ---------------------------------------------------
        let mut unit_nodes: BTreeMap<String, String> = BTreeMap::new();
        let mut boundary: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for unit in inventory.units() {
            let Some(line) = unit.line_start else {
                continue;
            };
            let placed = match unit.symbol.as_deref() {
                Some(symbol) if node_paths.contains_key(symbol) => Some(symbol.to_owned()),
                _ => enclosing(&graph.nodes, &unit.path, line),
            };
            let Some(node) = placed else {
                graph.unknowns.push(GraphUnknown {
                    kind: NO_STORED_DEFINITION,
                    node: None,
                    path: Some(unit.path.clone()),
                    line: Some(line),
                    name: unit.symbol.clone(),
                    note: format!(
                        "no stored definition of this commit covers this {} unit's line, so no \
                         edge starts or ends at it: an empty edge list here is not evidence \
                         that nothing reaches it",
                        unit.kind.name()
                    ),
                });
                continue;
            };
            unit_nodes.insert(unit.evidence.clone(), node.clone());
            if unit.lane == Lane::TrustBoundaries {
                boundary.entry(node).or_default().push(line);
            }
        }
        graph.unit_nodes = unit_nodes.clone();
        // --- calls, from the stored rows ----------------------------------------------
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut incoming: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut seen_edges: BTreeSet<(String, String)> = BTreeSet::new();
        for call in &rows.calls {
            // The store keeps the rows the resolver reported; a tier below the resolved gate is
            // not a call this map may draw, exactly as the store's own query refuses it.
            if !crate::is_resolved_tier(&call.confidence) {
                continue;
            }
            let from = format!("{}#{}", call.caller_path, call.caller_name);
            let to = format!("{}#{}", call.callee_path, call.callee_name);
            let mut refused = false;
            let callee_line = graph
                .nodes
                .iter()
                .find(|node| node.id == to)
                .map(|node| node.line);
            for (identity, path, line) in [
                (&from, &call.caller_path, Some(call.caller_line)),
                (&to, &call.callee_path, callee_line),
            ] {
                if !in_scope(path) {
                    graph.unknowns.push(GraphUnknown {
                        kind: OUT_OF_SCOPE,
                        node: Some(identity.clone()),
                        path: Some(path.clone()),
                        line,
                        name: None,
                        note: format!(
                            "this call row names a definition outside the scope the inventory \
                             read (`{path}`): the traversal does not follow it, so the reach is \
                             bounded by the scope and not by the code"
                        ),
                    });
                    refused = true;
                } else if ambiguous.contains(identity) {
                    refused = true;
                } else if !node_paths.contains_key(identity) {
                    graph.unknowns.push(GraphUnknown {
                        kind: MISSING_DEFINITION,
                        node: Some(identity.clone()),
                        path: Some(path.clone()),
                        line,
                        name: None,
                        note: "a stored call row names this definition and no stored definition \
                               row holds it: the edge is not drawn rather than guessed"
                            .to_owned(),
                    });
                    refused = true;
                }
            }
            if refused {
                continue;
            }
            // One edge per (caller, callee) pair, and a definition that calls itself is a pair
            // like any other: the recursion is the self-loop the component summary reports.
            if !seen_edges.insert((from.clone(), to.clone())) {
                continue;
            }
            out.entry(from.clone()).or_default().insert(to.clone());
            incoming.entry(to.clone()).or_default().insert(from.clone());
            graph.edges.push(Edge {
                kind: EdgeKind::Calls,
                from: from.clone(),
                to: to.clone(),
                derivation: Derivation::Exact,
                basis: None,
                evidence: format!(
                    "{}:{} calls it ({})",
                    call.caller_path, call.caller_line, call.confidence
                ),
            });
        }
        // --- a declared control shape guards the definitions of its own path ---------
        for unit in inventory.units() {
            let (Some(line), Lane::AccessControls) = (unit.line_start, unit.lane) else {
                continue;
            };
            let control = format!("control:{}:{line}", unit.path);
            for node in graph
                .nodes
                .iter()
                .filter(|node| !node.is_module() && node.path == unit.path)
            {
                graph.edges.push(Edge {
                    kind: EdgeKind::GuardedBy,
                    from: node.id.clone(),
                    to: control.clone(),
                    derivation: Derivation::Exact,
                    basis: None,
                    evidence: format!(
                        "{}:{} declares the control shape {} in this path; a declared control \
                         shape records where it is declared, and the condition it applies under \
                         is not recorded",
                        unit.path, line, unit.shape
                    ),
                });
            }
            graph.unknowns.push(GraphUnknown {
                kind: CONTROL_CONDITIONS,
                node: None,
                path: Some(unit.path.clone()),
                line: Some(line),
                name: unit.family.map(str::to_owned),
                note: "a declared control shape names a control, not the request condition it \
                       applies under: the stored rows hold no condition, so a `guarded_by` edge \
                       states the declaration and never that the control runs"
                    .to_owned(),
            });
        }
        // --- unresolved call sites, as explicit unknowns -------------------------------
        for site in &rows.unresolved {
            if !in_scope(&site.path) {
                continue;
            }
            let node = enclosing(&graph.nodes, &site.path, site.line);
            graph.unknowns.push(GraphUnknown {
                kind: UNRESOLVED_CALL,
                node,
                path: Some(site.path.clone()),
                line: Some(site.line),
                name: Some(site.name.clone()),
                note: "no resolved call edge exists for this call site, so the graph cannot say \
                       where this call goes: an absent edge here is unknown, not absent code"
                    .to_owned(),
            });
        }
        // --- cycles, summarised --------------------------------------------------------
        graph.components = components(&out, &incoming);
        // --- bounded traversal in both directions -------------------------------------
        let entry_nodes: Vec<String> = inventory
            .units()
            .filter(|unit| unit.lane == Lane::EntryPoints)
            .filter_map(|unit| unit_nodes.get(&unit.evidence).cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let sink_nodes: Vec<String> = inventory
            .units()
            .filter(|unit| unit.lane == Lane::Sinks)
            .filter_map(|unit| unit_nodes.get(&unit.evidence).cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let sink_set: BTreeSet<String> = sink_nodes.iter().cloned().collect();
        let mut starts: Vec<(Direction, String)> = entry_nodes
            .iter()
            .map(|node| (Direction::Forward, node.clone()))
            .chain(
                sink_nodes
                    .iter()
                    .map(|node| (Direction::Reverse, node.clone())),
            )
            .collect();
        if starts.len() > MAX_TRACES {
            graph.starts_truncated = starts.len() - MAX_TRACES;
            starts.truncate(MAX_TRACES);
        }
        for (direction, start) in &starts {
            let trace = walk(
                &out,
                &incoming,
                *direction,
                start,
                depth,
                graph.component_of(start).map(|found| found.summary.clone()),
            );
            // Both directions state their truncation: a reverse trace cut by the bound hides a
            // reachable entry point exactly as a forward trace hides a sink.
            if trace.partial {
                graph.unknowns.push(GraphUnknown {
                    kind: TRACE_BOUND,
                    node: Some(start.clone()),
                    path: None,
                    line: None,
                    name: None,
                    note: format!(
                        "the {} traversal from {start} stopped at {}: pairs beyond it are not \
                         established, which is not the same statement as 'no path exists'",
                        direction.name(),
                        trace.stopped_at.as_deref().unwrap_or("the bound")
                    ),
                });
            }
            graph.traces.push(trace);
        }
        // --- the inferred edges the traversals support --------------------------------
        for trace in graph
            .traces
            .iter()
            .filter(|trace| trace.direction == Direction::Forward && !trace.partial)
        {
            for step in trace
                .steps
                .iter()
                .filter(|step| sink_set.contains(&step.node))
            {
                let path = shortest_path(trace, &step.node);
                let crossing = path
                    .iter()
                    .find_map(|node| boundary.get(node).map(|lines| (node, lines)));
                graph.inferred.push(Edge {
                    kind: EdgeKind::MayFlowTo,
                    from: trace.start.clone(),
                    to: step.node.clone(),
                    derivation: Derivation::Inferred,
                    basis: Some(match step.distance {
                        0 => "the sink sits inside the entry's own definition, with no call edge \
                              between them; that is a place, not data flow, and no value \
                              analysis was performed"
                            .to_owned(),
                        distance => format!(
                            "the sink is call-reachable from the entry in {distance} resolved \
                             call edge(s) within the depth bound of {depth}; call reachability is \
                             not data flow and no value analysis was performed"
                        ),
                    }),
                    evidence: format!("calls path {}", path.join(" -> ")),
                });
                if let Some((node, lines)) = crossing {
                    let line = lines.first().copied().unwrap_or_default();
                    let path_of = graph
                        .nodes
                        .iter()
                        .find(|candidate| &candidate.id == node)
                        .map(|candidate| candidate.path.clone())
                        .unwrap_or_default();
                    graph.inferred.push(Edge {
                        kind: EdgeKind::CrossesBoundary,
                        from: trace.start.clone(),
                        to: step.node.clone(),
                        derivation: Derivation::Inferred,
                        basis: Some(format!(
                            "the shortest call path from the entry to the sink passes a declared \
                             trust-boundary shape at {path_of}:{line}; a declared shape records a \
                             boundary line, not that data crossed it: this is not data flow and \
                             not a data crossing"
                        )),
                        evidence: format!("calls path {}", path.join(" -> ")),
                    });
                }
            }
        }
        // --- stable order, so two runs of the same store print the same report ---------
        graph.edges.sort_by(|left, right| {
            left.kind
                .cmp(&right.kind)
                .then(left.from.cmp(&right.from))
                .then(left.to.cmp(&right.to))
        });
        graph.inferred.sort_by(|left, right| {
            left.kind
                .cmp(&right.kind)
                .then(left.from.cmp(&right.from))
                .then(left.to.cmp(&right.to))
        });
        graph.unknowns.sort();
        graph.unknowns.dedup();
        Ok(graph)
    }

    /// The kinds no stored row records, stated for every report.
    ///
    /// FR-24 names these as explicit unknowns. The persisted graph records a call site that did
    /// not resolve, but not *why* it did not, and no marker for generated code, a dynamic
    /// dispatch or an external contract. Saying so is the honest answer: the kinds are named
    /// for every report, and no edge or unknown asserts that one of them is present or absent.
    fn standing_unknowns() -> Vec<GraphUnknown> {
        [
            "reflection",
            "generated_code",
            "dynamic_dispatch",
            "external_contract",
        ]
        .into_iter()
        .map(|kind| GraphUnknown {
            kind,
            node: None,
            path: None,
            line: None,
            name: None,
            note: "not recorded by the persisted graph: it keeps the definitions and the calls \
                   that resolved and the call sites that did not, but no reason for a failure \
                   and no marker for this kind, so no edge here is not evidence that none exists"
                .to_owned(),
        })
        .collect()
    }

    /// The line a byte offset falls on, 1-based.
    fn line_of(text: &str, offset: usize) -> usize {
        let bytes = text.as_bytes();
        let end = offset.min(bytes.len());
        1 + bytes[..end].iter().filter(|byte| **byte == b'\n').count()
    }

    /// The innermost definition of one path that covers one line.
    ///
    /// Containment is the stored byte span of the definition, read against the committed text.
    /// A module symbol covers its whole file, so the innermost (latest starting, then smallest)
    /// definition wins and a unit inside a body sits on that body's definition.
    fn enclosing(nodes: &[Node], path: &str, line: usize) -> Option<String> {
        nodes
            .iter()
            .filter(|node| node.path == path && node.line <= line && line <= node.last_line)
            .max_by(|left, right| {
                left.line
                    .cmp(&right.line)
                    .then(right.last_line.cmp(&left.last_line))
                    .then(right.id.cmp(&left.id))
            })
            .map(|node| node.id.clone())
    }

    /// One bounded breadth-first walk over the call edges, in one direction.
    ///
    /// Each node is visited once at its shortest distance, so a cycle terminates: the edges
    /// that point back into the visited set are the cycle, and the component summary says so
    /// instead of the walk enumerating the paths round it.
    fn walk(
        out: &BTreeMap<String, BTreeSet<String>>,
        incoming: &BTreeMap<String, BTreeSet<String>>,
        direction: Direction,
        start: &str,
        depth: usize,
        component: Option<String>,
    ) -> Trace {
        let edges = match direction {
            Direction::Forward => out,
            Direction::Reverse => incoming,
        };
        let mut steps = vec![Step {
            node: start.to_owned(),
            distance: 0,
            parent: None,
        }];
        let mut visited: BTreeSet<String> = BTreeSet::from([start.to_owned()]);
        let mut pending: VecDeque<(String, usize)> = VecDeque::from([(start.to_owned(), 0)]);
        let mut partial = false;
        let mut stopped_at: Option<String> = None;
        let mut dropped = 0;
        'walk: while let Some((node, distance)) = pending.pop_front() {
            let children = edges.get(&node);
            if distance >= depth {
                // The node is reported and its edges are not expanded. Only an edge to a node
                // the walk has **not** reached is cut: a node reached once is reached at its
                // shortest distance, so an edge back into the visited set is the cycle the walk
                // already found, and counting it as truncation would report a complete reach as
                // partial.
                let unseen = children
                    .map(|children| {
                        children
                            .iter()
                            .filter(|child| !visited.contains(*child))
                            .count()
                    })
                    .unwrap_or_default();
                if unseen > 0 {
                    partial = true;
                    stopped_at.get_or_insert_with(|| format!("depth {depth}"));
                    dropped += unseen;
                }
                continue;
            }
            let Some(children) = children else {
                continue;
            };
            for (index, child) in children.iter().enumerate() {
                if visited.contains(child) {
                    continue;
                }
                // The cap is checked per node reported, not per node expanded: the loop below
                // can add a whole fan-out at once, so a check outside it would let the trace
                // pass the bound it declares.
                if steps.len() >= MAX_TRACE_NODES {
                    partial = true;
                    stopped_at.get_or_insert_with(|| format!("node bound {MAX_TRACE_NODES}"));
                    dropped += children
                        .iter()
                        .skip(index)
                        .filter(|child| !visited.contains(*child))
                        .count();
                    dropped += pending
                        .iter()
                        .map(|(waiting, _)| {
                            edges
                                .get(waiting)
                                .map(|children| {
                                    children
                                        .iter()
                                        .filter(|child| !visited.contains(*child))
                                        .count()
                                })
                                .unwrap_or_default()
                        })
                        .sum::<usize>();
                    break 'walk;
                }
                visited.insert(child.clone());
                steps.push(Step {
                    node: child.clone(),
                    distance: distance + 1,
                    parent: Some(node.clone()),
                });
                pending.push_back((child.clone(), distance + 1));
            }
        }
        Trace {
            start: start.to_owned(),
            direction,
            steps,
            partial,
            stopped_at,
            dropped,
            component,
        }
    }

    /// The shortest path from a trace's start to one reached node, as node identities.
    fn shortest_path(trace: &Trace, node: &str) -> Vec<String> {
        let mut path = vec![node.to_owned()];
        let mut current = node;
        while let Some(step) = trace.steps.iter().find(|step| step.node == current) {
            match &step.parent {
                Some(parent) => {
                    path.push(parent.clone());
                    current = parent;
                }
                None => break,
            }
        }
        path.reverse();
        path
    }

    /// The call graph's cycles, as summarised strongly connected components.
    ///
    /// Kosaraju's two passes, iteratively: a recursive walk would be bounded by the stack, and
    /// a definition graph can be larger than it. A component of one node is a cycle only when
    /// the node calls itself, and it is summarised like any other, so a recursion is detected
    /// rather than reported as one more edge.
    fn components(
        out: &BTreeMap<String, BTreeSet<String>>,
        incoming: &BTreeMap<String, BTreeSet<String>>,
    ) -> Vec<Component> {
        let mut nodes: BTreeSet<&String> = BTreeSet::new();
        nodes.extend(out.keys());
        for children in out.values() {
            nodes.extend(children.iter());
        }
        let mut order: Vec<String> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for node in &nodes {
            if seen.contains(*node) {
                continue;
            }
            let mut stack: Vec<(String, bool)> = vec![((*node).clone(), false)];
            while let Some((current, finished)) = stack.pop() {
                if finished {
                    order.push(current);
                    continue;
                }
                if !seen.insert(current.clone()) {
                    continue;
                }
                stack.push((current.clone(), true));
                for child in out.get(&current).into_iter().flatten() {
                    if !seen.contains(child) {
                        stack.push((child.clone(), false));
                    }
                }
            }
        }
        let mut assigned: BTreeSet<String> = BTreeSet::new();
        let mut found: Vec<Component> = Vec::new();
        for node in order.iter().rev() {
            if assigned.contains(node) {
                continue;
            }
            let mut members: Vec<String> = Vec::new();
            let mut stack = vec![node.clone()];
            while let Some(current) = stack.pop() {
                if !assigned.insert(current.clone()) {
                    continue;
                }
                members.push(current.clone());
                for parent in incoming.get(&current).into_iter().flatten() {
                    if !assigned.contains(parent) {
                        stack.push(parent.clone());
                    }
                }
            }
            members.sort();
            let self_call = members.len() == 1
                && out
                    .get(&members[0])
                    .is_some_and(|children| children.contains(&members[0]));
            if members.len() < 2 && !self_call {
                continue;
            }
            found.push(Component {
                size: members.len(),
                summary: format!(
                    "a {}-definition call cycle, summarised by its size and members rather than \
                     enumerated",
                    members.len()
                ),
                nodes: members,
            });
        }
        found.sort_by(|left, right| left.nodes.cmp(&right.nodes));
        found
    }
}
