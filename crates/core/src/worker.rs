//! Private worker roles: the tools each one may call and what none may do.
//!
//! The PRD grants every worker exactly the tools its role needs and nothing
//! else. This module is the native half of that boundary: a caller hands it a
//! role or a job kind and the tool a worker claims to call, and it decides
//! whether the call is inside the role. An unknown role or a job kind no role
//! covers is refused; nothing here falls back to a general allowance.
//!
//! The decision reads only these tables. It never starts a process, reads a
//! prompt or writes the store, so a prompt that grants itself a tool changes
//! nothing and a tool outside the role cannot be reached by naming it.

use crate::Error;

/// What a worker role may never be given, whatever its allowlist says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Prohibition {
    /// Developer tools, which only the developer session owns.
    DeveloperTools,
    /// Direct database writes, which only the daemon performs.
    DirectDatabaseWrites,
    /// Arbitrary command execution.
    ArbitraryCommandExecution,
    /// Unrestricted delegation to further sessions.
    UnrestrictedDelegation,
}

impl Prohibition {
    /// The stable name the report uses for this prohibition.
    pub fn name(self) -> &'static str {
        match self {
            Self::DeveloperTools => "developer_tools",
            Self::DirectDatabaseWrites => "direct_database_writes",
            Self::ArbitraryCommandExecution => "arbitrary_command_execution",
            Self::UnrestrictedDelegation => "unrestricted_delegation",
        }
    }
}

/// Every private worker tool this build knows how to place on a worker.
///
/// A role's allowlist is read from this table, never from a prompt or a caller:
/// a name outside it is refused before a process is started.
pub const WORKER_TOOLS: &[&str] = &[
    "rg_start",
    "rg_analysis",
    "rg_related",
    "rg_submit",
    "rg_map_submit",
    "rg_evidence",
    "rg_verify_submit",
];

/// The worker tools whose successful execution is a durable job submission.
///
/// The analysis, related and evidence tools return acknowledgements or reads;
/// they never stand in for the job's result.
pub const SUBMISSION_TOOLS: &[&str] =
    &["rg_start", "rg_submit", "rg_map_submit", "rg_verify_submit"];

/// Every prohibition a worker carries, in reporting order.
pub const WORKER_PROHIBITIONS: &[Prohibition] = &[
    Prohibition::DeveloperTools,
    Prohibition::DirectDatabaseWrites,
    Prohibition::ArbitraryCommandExecution,
    Prohibition::UnrestrictedDelegation,
];

/// One private worker role and the tools it alone may call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Role {
    name: &'static str,
    tools: &'static [&'static str],
    prohibitions: &'static [Prohibition],
}

impl Role {
    /// The stable name of this role.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Exactly the tools this role may call, in reporting order.
    pub fn tools(&self) -> &'static [&'static str] {
        self.tools
    }

    /// What this role may never be given.
    pub fn prohibitions(&self) -> &'static [Prohibition] {
        self.prohibitions
    }

    /// Whether `tool` is one of this role's tools.
    fn allows(&self, tool: &str) -> bool {
        self.tools.contains(&tool)
    }

    /// Refuse a role that names a tool this build does not know.
    ///
    /// The check reads the role table, so a caller cannot widen an allowlist by
    /// supplying one, and an unknown name is caught before launch rather than
    /// handed to the process.
    pub fn validate_inventory(&self) -> Result<(), Error> {
        validate_role_tools(self.name, self.tools)
    }

    /// Exactly the tools whose successful execution is this role's submission.
    pub fn submission_tools(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.tools
            .iter()
            .copied()
            .filter(|tool| SUBMISSION_TOOLS.contains(tool))
    }

    /// Accept `tool` only when this role's allowlist names it.
    pub fn authorize(&self, tool: &str) -> Result<(), Error> {
        if self.allows(tool) {
            return Ok(());
        }
        Err(Error::ToolNotInRole {
            role: self.name,
            tool: tool.to_owned(),
            allowed: self.tools.to_vec(),
        })
    }
}

/// The router role: it proposes a plan with `rg_start` and nothing else.
const ROUTER: Role = Role {
    name: "rg-router",
    tools: &["rg_start"],
    prohibitions: WORKER_PROHIBITIONS,
};

/// Every registered lens reviewer: one submission, its analysis and history.
const LENS_REVIEWER: Role = Role {
    name: "lens-reviewer",
    tools: &["rg_analysis", "rg_related", "rg_submit"],
    prohibitions: WORKER_PROHIBITIONS,
};

/// The Deep Scan mapper: only bounded evidence and its scoped submission.
const MAPPER: Role = Role {
    name: "rg-map",
    tools: &["rg_map_submit", "rg_evidence"],
    prohibitions: WORKER_PROHIBITIONS,
};

/// The Deep Scan hunter: only a submission and bounded evidence.
const HUNTER: Role = Role {
    name: "rg-hunt",
    tools: &["rg_submit", "rg_evidence"],
    prohibitions: WORKER_PROHIBITIONS,
};

/// The independent verifier: only its decision and bounded evidence.
const VERIFIER: Role = Role {
    name: "rg-verify",
    tools: &["rg_verify_submit", "rg_evidence"],
    prohibitions: WORKER_PROHIBITIONS,
};

/// Every private worker role, in the order the PRD's role table lists them.
pub const WORKER_ROLES: &[Role] = &[ROUTER, LENS_REVIEWER, MAPPER, HUNTER, VERIFIER];

/// Every job kind a worker executes and the role it binds that worker to.
///
/// A kind missing here binds no role, so it is refused rather than handed a
/// general allowance. Review work is one kind per lens, because FR-10
/// deduplicates work by candidate, generation and lens; the lens names are the
/// normalized ones of [`crate::route::review_kind`].
pub const JOB_ROLES: &[(&str, &str)] = &[
    ("route", "rg-router"),
    ("review", "lens-reviewer"),
    ("review.security", "lens-reviewer"),
    ("review.correctness", "lens-reviewer"),
    ("review.resilience", "lens-reviewer"),
    ("review.maintainability", "lens-reviewer"),
    ("review.performance", "lens-reviewer"),
    ("map", "rg-map"),
    ("hunt", "rg-hunt"),
    ("verify", "rg-verify"),
];

/// Accept a role's tool list only when every name is a known worker tool.
///
/// This is a check over a handed-in list, not an authorization: the launcher
/// passes the tools of a resolved [`Role`], so the allowlist still comes from the
/// role model rather than from a caller.
pub fn validate_role_tools(role: &str, tools: &[&str]) -> Result<(), Error> {
    for tool in tools {
        if !WORKER_TOOLS.contains(tool) {
            return Err(Error::UnknownWorkerRoleTool {
                role: role.to_owned(),
                tool: (*tool).to_owned(),
                known: WORKER_TOOLS.to_vec(),
            });
        }
    }
    Ok(())
}

/// The role that carries `name`, refusing a name no role carries.
pub fn role(name: &str) -> Result<&'static Role, Error> {
    WORKER_ROLES
        .iter()
        .find(|role| role.name == name)
        .ok_or_else(|| Error::UnknownWorkerRole {
            role: name.to_owned(),
            known: WORKER_ROLES.iter().map(|role| role.name).collect(),
        })
}

/// Accept `tool` for a worker that claims `name`, refusing an unknown role.
pub fn authorize_tool(name: &str, tool: &str) -> Result<(), Error> {
    role(name)?.authorize(tool)
}

/// The role one job kind binds a worker to, refusing a kind no role covers.
///
/// A kind may carry a suffix after its first `:`, which is how a second batch of
/// the same snapshot's work keeps a distinct job identity: `verify` and
/// `verify:2` are both verifier work, so the role is read from the part before the
/// first colon. The suffix names no work family of its own.
pub fn job_role(kind: &str) -> Result<&'static Role, Error> {
    let family = kind.split(':').next().unwrap_or(kind);
    let (_, name) = JOB_ROLES
        .iter()
        .find(|(candidate, _)| *candidate == family)
        .ok_or_else(|| Error::UnknownJobKind {
            kind: kind.to_owned(),
            known: JOB_ROLES.iter().map(|(kind, _)| *kind).collect(),
        })?;
    role(name)
}

/// Accept `tool` for a worker bound to `kind`, refusing a kind with no role.
pub fn authorize_job_tool(kind: &str, tool: &str) -> Result<(), Error> {
    job_role(kind)?.authorize(tool)
}
