//! Native analysis modules: the closed module set, its defaults and its results.
//!
//! A module is analysis the engine performs itself, without a model (FR-15). This
//! module owns the lifecycle half of that: which modules exist, which one a person
//! has to ask for, which version each one is, and what status a module reports. The
//! analysis a module performs belongs to the module that ships it; nothing here reads
//! a commit, starts a process or writes the store.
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
//! A result can be computed for a module that has no analyzer yet: such a module
//! reports [`ModuleStatus::Unsupported`] with a reason that names it, which is what a
//! reader sees until the module ships.

use crate::catalog::Outcome;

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
    checks: &'static [&'static str],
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
    /// version is stale (D7). Every module starts at one.
    pub const fn version(&self) -> u32 {
        self.version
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
}

const SECRETS: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Secrets,
    version: 1,
    enabled_by_default: true,
    checks: &["security/secret_exposure"],
};

const DEPENDENCIES: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Dependencies,
    version: 1,
    enabled_by_default: true,
    checks: &["security/dependency_risk"],
};

const RULES: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Rules,
    version: 1,
    enabled_by_default: true,
    checks: &[
        "security/command_injection",
        "security/input_validation",
        "security/path_traversal",
        "security/sql_injection",
        "security/ssrf",
        "security/unsafe_deserialization",
        "security/xss",
    ],
};

const DOCUMENTATION: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Documentation,
    version: 1,
    enabled_by_default: false,
    checks: &["maintainability/documentation_contract"],
};

const TESTS: ModuleDefinition = ModuleDefinition {
    id: ModuleId::Tests,
    version: 1,
    enabled_by_default: false,
    checks: &["correctness/regression_tests"],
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
    /// Why that result is not `completed`, when the module produced one.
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
    /// Why the status is not `completed`; `None` only for a completed run.
    pub reason: Option<String>,
    /// The judgements the module produced, which become coverage through the same
    /// gate a reviewer's judgement does.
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
/// 4. A module that never recorded one is `unsupported`, because a module with no
///    analyzer cannot answer — and that is a statement, never a pass.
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
