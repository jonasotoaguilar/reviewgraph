//! Failures of repository discovery, schema migration and candidate state.

use std::error::Error as StdError;
use std::fmt;
use std::path::PathBuf;

/// A failure of the store or of the Git identity it is keyed by.
#[non_exhaustive]
#[derive(Debug)]
pub enum Error {
    /// A `git` invocation needed for repository identity exited unsuccessfully.
    Git {
        /// The invocation, without the repository argument.
        command: String,
        /// Trimmed standard error reported by Git.
        stderr: String,
    },
    /// Spawning `git`, reading its output, or touching the store failed.
    Io(std::io::Error),
    /// A SQLite statement or transaction failed.
    Sqlite(rusqlite::Error),
    /// SQLite did not accept write-ahead journaling for this database.
    JournalMode {
        /// The journal mode SQLite reported instead.
        mode: String,
    },
    /// The canonical common directory is not valid UTF-8 and cannot key a row.
    NonUtf8Path {
        /// The path as displayed, lossily decoded.
        path: PathBuf,
    },
    /// A stored database was written by a newer schema than this build knows.
    UnsupportedSchema {
        /// The version recorded in the database.
        found: i64,
        /// The version this build writes.
        supported: u32,
    },
    /// `HEAD` is detached, so no branch exists to bind.
    DetachedHead,
    /// The bound branch does not resolve to a commit in the repository.
    BranchNotCommit {
        /// The full symbolic ref name that was bound.
        branch: String,
    },
    /// The supplied base revision does not resolve to a commit.
    RevisionNotCommit {
        /// The revision exactly as supplied by the caller.
        rev: String,
    },
    /// No candidate with that identifier is stored for this repository.
    CandidateNotFound {
        /// The identifier exactly as supplied by the caller.
        id: String,
    },
    /// The candidate is already closed and cannot be closed again.
    CandidateAlreadyClosed {
        /// The identifier exactly as supplied by the caller.
        id: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git { command, stderr } => write!(formatter, "{command}: {stderr}"),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Sqlite(error) => write!(formatter, "database error: {error}"),
            Self::JournalMode { mode } => write!(
                formatter,
                "could not enable write-ahead journaling; SQLite reported `{mode}`"
            ),
            Self::NonUtf8Path { path } => write!(
                formatter,
                "repository path `{}` is not valid UTF-8",
                path.display()
            ),
            Self::UnsupportedSchema { found, supported } => write!(
                formatter,
                "database schema version {found} is newer than the supported version {supported}"
            ),
            Self::DetachedHead => write!(
                formatter,
                "HEAD is detached; pass a branch to bind a candidate"
            ),
            Self::BranchNotCommit { branch } => {
                write!(formatter, "branch `{branch}` does not resolve to a commit")
            }
            Self::RevisionNotCommit { rev } => {
                write!(formatter, "revision `{rev}` does not resolve to a commit")
            }
            Self::CandidateNotFound { id } => {
                write!(formatter, "no candidate `{id}` in this repository")
            }
            Self::CandidateAlreadyClosed { id } => {
                write!(formatter, "candidate `{id}` is already closed")
            }
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
