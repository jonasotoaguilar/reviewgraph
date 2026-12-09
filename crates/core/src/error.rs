//! Errors surfaced at the Git-object boundary and by the structural index.

use std::error::Error as StdError;
use std::fmt;

/// A failure of a committed-tree read or of a query over the structural graph.
#[non_exhaustive]
#[derive(Debug)]
pub enum Error {
    /// The supplied revision does not resolve to a commit in the repository.
    RevisionNotCommit {
        /// The revision exactly as supplied by the caller.
        rev: String,
    },
    /// A `git diff` report could not be attributed to its changed files.
    InvalidDiffOutput {
        /// What could not be attributed, exactly as observed.
        detail: String,
    },
    /// The configured size maximum leaves no room for the policy's normal band.
    InvalidSizeMaximum {
        /// The maximum exactly as supplied by the caller.
        max: u64,
        /// The smallest maximum the policy accepts.
        minimum: u64,
    },
    /// A `git` invocation exited unsuccessfully.
    Git {
        /// The invocation, without the repository argument.
        command: String,
        /// Trimmed standard error reported by Git.
        stderr: String,
    },
    /// Spawning `git` or reading its output failed.
    Io(std::io::Error),
    /// A `git ls-tree` entry could not be classified.
    InvalidTreeEntry {
        /// The entry as read, lossily decoded for the message.
        entry: String,
    },
    /// A selected committed file is not valid UTF-8 text.
    NonUtf8Source {
        /// Repository-relative path of the offending file.
        path: String,
    },
    /// The surface inventory's scope is not a plain repository-relative path.
    ///
    /// A scope narrows a read; it never widens one. An empty scope and an absolute scope both
    /// select everything or something outside the repository, and reading them as "no scope"
    /// would report a whole-tree read the caller never asked for (FR-24's provenance rule).
    InvalidSurfaceScope {
        /// The scope exactly as the caller supplied it.
        scope: String,
        /// Why it is refused, in one sentence a caller can act on.
        reason: &'static str,
    },
    /// A lens the registry does not declare was asked for.
    ///
    /// A scan reads under one lens, and a name no lens carries would select nothing while looking
    /// like a complete plan of nothing.
    UnknownScanLens {
        /// The lens exactly as supplied.
        lens: String,
        /// Every lens this build declares.
        known: Vec<&'static str>,
    },
    /// A scan concurrency outside the range a run allows.
    InvalidScanConcurrency {
        /// The concurrency exactly as supplied.
        concurrency: usize,
    },
    /// A lens manifest could not be built, so no version could be pinned for it.
    ScanLensManifest {
        /// The lens the manifest was for.
        lens: String,
        /// What the registry said.
        reason: String,
    },
    /// The traversal depth the caller asked for is not a bound.
    ///
    /// A depth of zero is not a bound a traversal can honour: it is the absence of a
    /// traversal, and reporting an empty result for it would read as "nothing is reachable".
    InvalidTraceDepth {
        /// The depth exactly as the caller supplied it.
        depth: usize,
    },
    /// The surface inventory's scope selects no committed file.
    ///
    /// A selection that matches nothing is refused instead of reported: an ordinary scope that
    /// happened to be misspelled would otherwise be indistinguishable from a tree that holds
    /// nothing, and both would read as a complete inventory of an empty scope.
    EmptySurfaceScope {
        /// The scope exactly as the caller supplied it.
        scope: String,
        /// The commit the reference resolved to.
        commit: String,
    },
    /// Extraction or resolution of the committed sources failed.
    Code(code2graph::CodegraphError),
    /// The selected file has no symbol of that name.
    TargetNotFound {
        /// Repository-relative path of the selected file.
        file: String,
        /// The requested symbol name.
        name: String,
    },
    /// The selected file has more than one symbol of that name.
    AmbiguousTarget {
        /// Repository-relative path of the selected file.
        file: String,
        /// The requested symbol name.
        name: String,
        /// How many symbols in the file carry that name.
        matches: usize,
    },
    /// A symbol's recorded byte span does not fit its committed source text.
    InvalidSymbolSpan {
        /// Repository-relative path of the offending file.
        file: String,
        /// Name of the offending symbol.
        name: String,
    },
    /// A reach query asked for less than one call edge of distance.
    InvalidDepth {
        /// The depth exactly as supplied by the caller.
        depth: u32,
    },
    /// A worker role name no role carries was supplied.
    UnknownWorkerRole {
        /// The role name exactly as supplied by the caller.
        role: String,
        /// The role names this build defines.
        known: Vec<&'static str>,
    },
    /// A worker claimed a tool its role does not allow.
    ToolNotInRole {
        /// Name of the role the call was checked against.
        role: &'static str,
        /// The tool exactly as supplied by the caller.
        tool: String,
        /// The tools the role does allow.
        allowed: Vec<&'static str>,
    },
    /// A job kind binds no worker role.
    UnknownJobKind {
        /// The job kind exactly as supplied by the caller.
        kind: String,
        /// The job kinds that do bind a role.
        known: Vec<&'static str>,
    },
    /// No worker tool contract covers the supplied tool name.
    UnknownWorkerTool {
        /// The tool name exactly as supplied by the caller.
        tool: String,
        /// The tools this build contracts.
        known: Vec<&'static str>,
    },
    /// A worker document does not match its tool contract.
    InvalidWorkerDocument {
        /// The tool whose contract refused the document.
        tool: String,
        /// What is wrong, naming the offending field by its path.
        detail: String,
    },
    /// A worker role names a tool this build does not know.
    UnknownWorkerRoleTool {
        /// Name of the role that names the tool.
        role: String,
        /// The tool exactly as the role table declares it.
        tool: String,
        /// Every worker tool this build knows.
        known: Vec<&'static str>,
    },
}

/// The role and job-kind names as one comma-separated list for a refusal reason.
fn join(names: &[&str]) -> String {
    names.join(", ")
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RevisionNotCommit { rev } => {
                write!(formatter, "revision `{rev}` does not resolve to a commit")
            }
            Self::InvalidSurfaceScope { scope, reason } => {
                write!(
                    formatter,
                    "the scope `{scope}` is not a usable scope: {reason}"
                )
            }
            Self::UnknownScanLens { lens, known } => write!(
                formatter,
                "`{lens}` is not a registered lens; a scan reads under one of: {}",
                known.join(", ")
            ),
            Self::InvalidScanConcurrency { concurrency } => write!(
                formatter,
                "a concurrency of {concurrency} is outside the range a scan allows (1 to 8)"
            ),
            Self::ScanLensManifest { lens, reason } => write!(
                formatter,
                "the `{lens}` lens manifest could not be built, so the scan's lens cannot be \
                 pinned: {reason}"
            ),
            Self::InvalidTraceDepth { depth } => write!(
                formatter,
                "a traversal depth of {depth} is not a usable bound: a depth of zero would \
                 report an empty result as nothing being reachable"
            ),
            Self::EmptySurfaceScope { scope, commit } => write!(
                formatter,
                "the scope `{scope}` selects no committed file at {commit}: a selection that \
                 matches nothing is refused rather than reported as an inventory"
            ),
            Self::InvalidDiffOutput { detail } => {
                write!(formatter, "invalid Git diff output: {detail}")
            }
            Self::InvalidSizeMaximum { max, minimum } => write!(
                formatter,
                "the size maximum must be at least {minimum} changed lines, got {max}"
            ),
            Self::Git { command, stderr } => write!(formatter, "{command}: {stderr}"),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::InvalidTreeEntry { entry } => {
                write!(formatter, "invalid Git tree entry `{entry}`")
            }
            Self::NonUtf8Source { path } => {
                write!(formatter, "committed source `{path}` is not valid UTF-8")
            }
            Self::Code(error) => write!(formatter, "{error}"),
            Self::TargetNotFound { file, name } => {
                write!(formatter, "no symbol named `{name}` in `{file}`")
            }
            Self::AmbiguousTarget {
                file,
                name,
                matches,
            } => {
                write!(formatter, "{matches} symbols named `{name}` in `{file}`")
            }
            Self::InvalidSymbolSpan { file, name } => {
                write!(
                    formatter,
                    "symbol `{name}` in `{file}` has a span outside its committed source"
                )
            }
            Self::InvalidDepth { depth } => {
                write!(formatter, "reach depth must be at least 1, got {depth}")
            }
            Self::UnknownWorkerRole { role, known } => {
                write!(
                    formatter,
                    "unknown worker role `{role}`; known roles are: {}",
                    join(known)
                )
            }
            Self::ToolNotInRole {
                role,
                tool,
                allowed,
            } => write!(
                formatter,
                "worker role `{role}` may not call `{tool}`; it allows: {}",
                join(allowed)
            ),
            Self::UnknownJobKind { kind, known } => write!(
                formatter,
                "job kind `{kind}` binds no worker role; worker job kinds are: {}",
                join(known)
            ),
            Self::UnknownWorkerTool { tool, known } => write!(
                formatter,
                "no worker tool contract for `{tool}`; contracted tools are: {}",
                join(known)
            ),
            Self::InvalidWorkerDocument { tool, detail } => {
                write!(formatter, "{tool}: {detail}")
            }
            Self::UnknownWorkerRoleTool { role, tool, known } => write!(
                formatter,
                "worker role `{role}` names `{tool}`, which is not a known worker tool; known worker tools are: {}",
                join(known)
            ),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Code(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<code2graph::CodegraphError> for Error {
    fn from(error: code2graph::CodegraphError) -> Self {
        Self::Code(error)
    }
}
