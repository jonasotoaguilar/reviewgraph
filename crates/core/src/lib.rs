//! Structural foundation for ReviewGraph's native impact analysis.
//!
//! This crate reads the exact blobs of a Git commit (never the mutable
//! worktree) and answers bounded structural queries over the committed code.
//! Extraction and resolution stay delegated to the pinned `code2graph`
//! adapter; this crate owns the Git-object boundary, the query semantics, and
//! the confidence gate applied to resolved call edges.
//!
//! Known limitation of the pinned extractor: a call whose callee name is one or
//! two characters produces no call reference at all, so it appears in neither
//! [`StructuralGraph::direct_callers`] nor [`StructuralGraph::unresolved_calls`].
//! Observed on 2026-12-04 with `code2graph` 0.1.1 and TypeScript sources: `a()`
//! and `ab()` were invisible while `abc()` resolved normally.

mod error;
mod git;
mod graph;
mod impact;
pub mod paths;
mod size;
// The worker tool contracts are public: the CLI checks documents against them
// and the daemon will read the same shapes.
pub mod catalog;
pub mod contract;
pub mod manifest;
pub mod mapper;
pub mod native;
pub mod reconcile;
pub mod route;
pub mod scan;
pub mod verify;
pub mod worker;

pub use code2graph::SymbolKind;
pub use error::Error;
pub use git::SOURCE_EXTENSIONS;
pub use git::{
    CommitDelta, CommittedSources, DeltaChange, FileDelta, TreeEntry, commit_entry, commit_tree,
    hash_object, is_ancestor, objects, parents, read_commit_delta, read_committed_sources,
    resolve_commit,
};
pub use graph::{
    Callee, Caller, DefinitionView, Reach, ReachGap, ReachGapReason, ReachableCaller, ResolvedCall,
    StructuralGraph, UnresolvedCall, is_query_target_kind, is_resolved_tier,
};
pub use impact::{ChangeImpact, ChangedSymbol, MovedDefinition, OrphanedDefinition, SymbolChange};
pub use size::{
    CommitSize, DEFAULT_MAX_CHANGED_LINES, FileSize, NORMAL_MAX_CHANGED_LINES, SizeClass,
    validate_max_changed_lines,
};
