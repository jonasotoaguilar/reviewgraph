//! Change impact between two committed trees.
//!
//! The report reuses one [`StructuralGraph`] per commit: changed definitions are
//! found by matching file, name and kind, a definition is `Modified` only when
//! its committed definition text changed, and the impact surface is a bounded
//! [`StructuralGraph::reach`] over the existing resolved-call query. Nothing is
//! read from the worktree.

use std::collections::{BTreeMap, BTreeSet};

use code2graph::{Symbol, SymbolKind};

use crate::{Caller, CommittedSources, Error, Reach, StructuralGraph, UnresolvedCall};

/// How one symbol definition differs between the base and the candidate head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolChange {
    /// The definition exists only at the candidate head.
    Added,
    /// The definition exists only at the base.
    Removed,
    /// The definition exists in both commits with different definition text.
    Modified,
}

/// One symbol whose definition changed between the base and candidate head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedSymbol {
    /// Repository-relative path of the file holding the definition.
    pub file: String,
    /// Name of the definition.
    pub name: String,
    /// Element kind of the definition.
    pub kind: SymbolKind,
    /// Whether the definition was added, removed or modified.
    pub change: SymbolChange,
    /// Bounded transitive reach from the changed symbol at the candidate head.
    ///
    /// Distances count resolved call edges, so the direct callers are the rows at
    /// distance 1. The traversal is bounded at the report's fixed depth and its
    /// unresolved expansions stay visible as [`Reach::gaps`], so an incomplete
    /// reach is never read as the whole impact surface. Empty for a removed
    /// symbol, whose impact is reported as [`Self::lost_callers`].
    pub reach: Reach,
    /// Resolved direct callers at the base that are no longer callers at the head.
    ///
    /// Caller identity is file and symbol, so a definition that only moved lines
    /// stays a caller. Rows carry the base definition line. Empty for an added
    /// symbol.
    pub lost_callers: Vec<Caller>,
}

/// Structural change report for one committed base and one committed candidate head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeImpact {
    /// Changed symbols grouped by file, name and kind in that order.
    ///
    /// Definitions that share an identity keep their committed source order.
    pub changed: Vec<ChangedSymbol>,
    /// Unattributed call sites at the candidate head, sorted by file, name, line.
    ///
    /// A changed symbol can have unresolved callers: those call sites stay visible
    /// here instead of being silently absent from the impact surface.
    pub unresolved: Vec<UnresolvedCall>,
}

impl ChangeImpact {
    /// Compare two committed trees and report the changed symbols and their callers.
    ///
    /// Both graphs are built once from the supplied committed sources. Files that
    /// exist in only one commit contribute added or removed symbols; a path rename
    /// is therefore a removal plus an addition, never a matched rename.
    ///
    /// `depth` bounds the reach followed from each changed symbol, so the caller
    /// chooses the bound instead of inheriting a constant, and no second graph is
    /// built to answer a different depth.
    pub fn between(
        base: &CommittedSources,
        candidate: &CommittedSources,
        depth: u32,
    ) -> Result<Self, Error> {
        if depth < 1 {
            return Err(Error::InvalidDepth { depth });
        }
        let base_graph = StructuralGraph::from_sources(base)?;
        let head_graph = StructuralGraph::from_sources(candidate)?;

        let base_groups = group_by_definition(&base_graph);
        let head_groups = group_by_definition(&head_graph);
        let keys: BTreeSet<&DefinitionKey> = base_groups.keys().chain(head_groups.keys()).collect();

        let mut changed = Vec::new();
        for key in keys {
            let base_symbols = base_groups.get(key).map(Vec::as_slice).unwrap_or_default();
            let head_symbols = head_groups.get(key).map(Vec::as_slice).unwrap_or_default();
            let paired = base_symbols.len().min(head_symbols.len());

            for index in 0..paired {
                let before = base_symbols[index];
                let after = head_symbols[index];
                if definition_text(base, before)? != definition_text(candidate, after)? {
                    changed.push(changed_symbol(
                        &base_graph,
                        &head_graph,
                        after,
                        SymbolChange::Modified,
                        depth,
                    )?);
                }
            }
            for symbol in &base_symbols[paired..] {
                changed.push(changed_symbol(
                    &base_graph,
                    &head_graph,
                    symbol,
                    SymbolChange::Removed,
                    depth,
                )?);
            }
            for symbol in &head_symbols[paired..] {
                changed.push(changed_symbol(
                    &base_graph,
                    &head_graph,
                    symbol,
                    SymbolChange::Added,
                    depth,
                )?);
            }
        }

        Ok(Self {
            changed,
            unresolved: head_graph.unresolved_calls(),
        })
    }
}

/// One definition identity: path, name and kind, in a deterministic order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DefinitionKey {
    file: String,
    name: String,
    kind: String,
}

impl DefinitionKey {
    fn of(symbol: &Symbol) -> Self {
        Self {
            file: symbol.file.clone(),
            name: symbol.name.clone(),
            kind: format!("{:?}", symbol.kind),
        }
    }
}

/// Group definitions by identity, keeping each group in source order.
///
/// Module symbols are excluded, matching [`StructuralGraph::direct_callers`]: the
/// module node is the file-level namespace, not a definition of that name.
fn group_by_definition<'graph>(
    graph: &'graph StructuralGraph,
) -> BTreeMap<DefinitionKey, Vec<&'graph Symbol>> {
    let mut groups: BTreeMap<DefinitionKey, Vec<&Symbol>> = BTreeMap::new();
    for symbol in graph.symbols() {
        if symbol.kind == SymbolKind::Module {
            continue;
        }
        groups
            .entry(DefinitionKey::of(symbol))
            .or_default()
            .push(symbol);
    }
    for symbols in groups.values_mut() {
        symbols.sort_by_key(|symbol| (symbol.span.start, symbol.span.end, symbol.line));
    }
    groups
}

/// The exact committed text of one symbol definition.
fn definition_text<'sources>(
    sources: &'sources CommittedSources,
    symbol: &Symbol,
) -> Result<&'sources str, Error> {
    let text = sources
        .files()
        .get(&symbol.file)
        .ok_or_else(|| invalid_span(symbol))?;
    text.get(symbol.span.start..symbol.span.end)
        .ok_or_else(|| invalid_span(symbol))
}

fn invalid_span(symbol: &Symbol) -> Error {
    Error::InvalidSymbolSpan {
        file: symbol.file.clone(),
        name: symbol.name.clone(),
    }
}

fn changed_symbol(
    base_graph: &StructuralGraph,
    head_graph: &StructuralGraph,
    symbol: &Symbol,
    change: SymbolChange,
    depth: u32,
) -> Result<ChangedSymbol, Error> {
    let base_callers = match change {
        SymbolChange::Added => Vec::new(),
        SymbolChange::Removed | SymbolChange::Modified => {
            base_graph.direct_callers(&symbol.file, &symbol.name)?
        }
    };
    let head_callers = match change {
        SymbolChange::Removed => Vec::new(),
        SymbolChange::Added | SymbolChange::Modified => {
            head_graph.direct_callers(&symbol.file, &symbol.name)?
        }
    };
    let present: BTreeSet<(&str, &str)> = head_callers
        .iter()
        .map(|caller| (caller.file.as_str(), caller.symbol.as_str()))
        .collect();
    let lost_callers = base_callers
        .into_iter()
        .filter(|caller| !present.contains(&(caller.file.as_str(), caller.symbol.as_str())))
        .collect();
    let reach = match change {
        SymbolChange::Removed => Reach {
            callers: Vec::new(),
            gaps: Vec::new(),
        },
        SymbolChange::Added | SymbolChange::Modified => {
            head_graph.reach(&symbol.file, &symbol.name, depth)?
        }
    };

    Ok(ChangedSymbol {
        file: symbol.file.clone(),
        name: symbol.name.clone(),
        kind: symbol.kind,
        change,
        reach,
        lost_callers,
    })
}
