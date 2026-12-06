//! Native analysis modules: the closed module set, its defaults, its results and the
//! analyzers the engine ships.
//!
//! A module is analysis the engine performs itself, without a model (FR-15). This
//! module owns the lifecycle half of that — which modules exist, which one a person has
//! to ask for, which version each one is, and what status a module reports — and the
//! analysis the engine ships for the secrets module ([`secrets`]). The other modules
//! have no analyzer yet; nothing here writes the store.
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
/// performs them: [`SECRETS`] declares [`secrets::READS`], and a module whose analyzer
/// this build does not ship yet declares none (W8b declares its own there). The
/// declaration is a promise about the module's analyzer, so a test pins it against the
/// analyzer's own file classifier ([`secrets::file_kind`]).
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
    /// The changed external API read against the repository's own documentation.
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
    version: 1,
    enabled_by_default: true,
    has_analyzer: false,
    checks: &["security/dependency_risk"],
    reads: &[],
};

const RULES: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Rules,
    version: 1,
    enabled_by_default: true,
    has_analyzer: false,
    checks: &[
        "security/command_injection",
        "security/input_validation",
        "security/path_traversal",
        "security/sql_injection",
        "security/ssrf",
        "security/unsafe_deserialization",
        "security/xss",
    ],
    reads: &[],
};

const DOCUMENTATION: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Documentation,
    version: 1,
    enabled_by_default: false,
    has_analyzer: false,
    checks: &["maintainability/documentation_contract"],
    reads: &[],
};

const TESTS: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Tests,
    version: 1,
    enabled_by_default: false,
    has_analyzer: false,
    checks: &["correctness/regression_tests"],
    reads: &[],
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
///    its earlier judgement describes less than what this build reads (D7).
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
                "the module version changed: version {} is declared, {} was recorded",
                definition.version, state.version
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
        /// line are two findings, told apart by their masks.
        pub fn deduplication_key(&self) -> String {
            format!(
                "native:secrets:{}:{}:{}:{}-{}",
                self.rule.id, self.path, self.masked, self.line_start, self.line_end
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
