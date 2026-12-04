//! Structural foundation for ReviewGraph's native impact analysis.
//!
//! This crate reads the exact blobs of a Git commit (never the mutable
//! worktree) and answers bounded structural queries over the committed code.
//! Extraction and resolution stay delegated to the pinned `code2graph`
//! adapter; this crate owns the Git-object boundary, the query semantics, and
//! the confidence gate applied to resolved call edges.

mod error;
mod git;
mod graph;
mod impact;

pub use code2graph::SymbolKind;
pub use error::Error;
pub use git::{CommittedSources, read_committed_sources};
pub use graph::{Caller, StructuralGraph, UnresolvedCall};
pub use impact::{ChangeImpact, ChangedSymbol, SymbolChange};
