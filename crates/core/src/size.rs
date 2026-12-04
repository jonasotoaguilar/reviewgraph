//! Commit-size policy: how much of one committed delta a review may take.
//!
//! The policy counts added plus deleted textual lines from a committed diff and
//! classifies the result against the review table. The default maximum is a
//! product decision, not an LLM limit, so a caller may raise it explicitly; the
//! normal band stays fixed because it is the review-unit target.

use crate::Error;
use crate::git::{CommitDelta, DeltaChange};

/// The largest delta the policy classifies as `normal`.
pub const NORMAL_MAX_CHANGED_LINES: u64 = 400;

/// The default ceiling above which a commit is not automatically reviewed.
pub const DEFAULT_MAX_CHANGED_LINES: u64 = 800;

/// Which row of the review-size table a commit falls on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeClass {
    /// Standard routing, partitioning only when evidence exceeds budget.
    Normal,
    /// Partitioned into coherent review units of at most 400 changed lines.
    Large,
    /// Recorded and indexed, with no automatic AI review.
    Oversized,
}

impl SizeClass {
    /// The stable name reports use for this class.
    pub fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Large => "large",
            Self::Oversized => "oversized",
        }
    }

    /// What happens next: the answer the queue reads before scheduling review.
    pub fn automatically_reviewable(self) -> bool {
        !matches!(self, Self::Oversized)
    }
}

/// One changed file and the rule that counted it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSize {
    change: DeltaChange,
    path: String,
    previous_path: Option<String>,
    added: Option<u64>,
    deleted: Option<u64>,
}

impl FileSize {
    /// How the path changed.
    pub fn change(&self) -> DeltaChange {
        self.change
    }

    /// Repository-relative path in the head commit.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Repository-relative path in the base commit, for a rename.
    pub fn previous_path(&self) -> Option<&str> {
        self.previous_path.as_deref()
    }

    /// Lines added, or `None` for a binary file with no line count.
    pub fn added(&self) -> Option<u64> {
        self.added
    }

    /// Lines deleted, or `None` for a binary file with no line count.
    pub fn deleted(&self) -> Option<u64> {
        self.deleted
    }

    /// Whether Git reports this file as binary.
    pub fn is_binary(&self) -> bool {
        self.added.is_none()
    }

    /// Added plus deleted lines, or `None` when the file has no line count.
    pub fn changed_lines(&self) -> Option<u64> {
        match (self.added, self.deleted) {
            (Some(added), Some(deleted)) => Some(added + deleted),
            _ => None,
        }
    }
}

impl From<&crate::git::FileDelta> for FileSize {
    fn from(file: &crate::git::FileDelta) -> Self {
        Self {
            change: file.change(),
            path: file.path().to_owned(),
            previous_path: file.previous_path().map(str::to_owned),
            added: file.added(),
            deleted: file.deleted(),
        }
    }
}

/// The size policy applied to one committed diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitSize {
    base: String,
    head: String,
    max_changed_lines: u64,
    changed_lines: u64,
    class: SizeClass,
    files: Vec<FileSize>,
}

impl CommitSize {
    /// Classify a committed diff without reading the worktree.
    ///
    /// Every changed file keeps its own classification: added and deleted files
    /// count their lines, a rename counts only its content change, and a binary
    /// file carries no line count at all.
    pub fn classify(delta: &CommitDelta, max_changed_lines: u64) -> Result<Self, Error> {
        validate_max_changed_lines(max_changed_lines)?;
        let files = delta.files().iter().map(FileSize::from).collect::<Vec<_>>();
        let changed_lines = files
            .iter()
            .filter_map(FileSize::changed_lines)
            .sum::<u64>();
        let class = if changed_lines <= NORMAL_MAX_CHANGED_LINES {
            SizeClass::Normal
        } else if changed_lines <= max_changed_lines {
            SizeClass::Large
        } else {
            SizeClass::Oversized
        };

        Ok(Self {
            base: delta.base().to_owned(),
            head: delta.head().to_owned(),
            max_changed_lines,
            changed_lines,
            class,
            files,
        })
    }

    /// The full base commit the diff was read against.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The full head commit the diff was read from.
    pub fn head(&self) -> &str {
        &self.head
    }

    /// The maximum this classification applied.
    pub fn max_changed_lines(&self) -> u64 {
        self.max_changed_lines
    }

    /// Added plus deleted textual lines across every counted file.
    pub fn changed_lines(&self) -> u64 {
        self.changed_lines
    }

    /// Which row of the size table the delta falls on.
    pub fn class(&self) -> SizeClass {
        self.class
    }

    /// Every changed file and the rule that counted it, ordered by head path.
    pub fn files(&self) -> &[FileSize] {
        &self.files
    }
}

/// Accept only a maximum that leaves the table's normal band intact.
pub fn validate_max_changed_lines(max_changed_lines: u64) -> Result<(), Error> {
    if max_changed_lines < NORMAL_MAX_CHANGED_LINES {
        return Err(Error::InvalidSizeMaximum {
            max: max_changed_lines,
            minimum: NORMAL_MAX_CHANGED_LINES,
        });
    }
    Ok(())
}
