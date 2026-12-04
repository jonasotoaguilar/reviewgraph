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
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RevisionNotCommit { rev } => {
                write!(formatter, "revision `{rev}` does not resolve to a commit")
            }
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
