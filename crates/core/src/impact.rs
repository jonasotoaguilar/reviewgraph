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

/// One definition that the change moved: the same symbol under another path.
///
/// The rule is the name and the kind, and nothing else: a removed definition and an
/// added definition with the same name and kind are one symbol moved, whether or not
/// the body changed, because the name is the evidence. That rule cannot be fooled by
/// a string, a comment or a regular expression, because it reads none of them.
///
/// Comparing bodies instead would need a lexer this crate does not have. Every
/// hand-written approximation of one produced a pairing that hid a review: a
/// sentence inside a string counted as code substance, a `//` inside a regex read as
/// a comment, a comment after `return` read as nothing at all though it changes what
/// the statement returns. A rename across names is therefore never inferred — the
/// removal is reported beside the addition it left — and this slice selects review
/// over inference. A rename the engine cannot prove must be declared by the router
/// as `symbol_renamed`, and the reviewer prompt already carries the evidence rules
/// for judging one.
///
/// A pair says the definition moved; it says the departure and the arrival are the
/// same code only when their texts are byte-identical, which the `identical` field
/// reports. The two are different questions and the observations that answer them are
/// not alternatives: a same-name definition that arrives with different code is a
/// move and an addition at once, so a naming review can see the move while the
/// addition keeps the checks that read code visible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedDefinition {
    /// Repository-relative path the definition had at the base.
    pub from_file: String,
    /// Name the definition had at the base.
    pub from_name: String,
    /// Repository-relative path it has at the candidate head.
    pub to_file: String,
    /// Name it has at the candidate head.
    pub to_name: String,
    /// Whether the signature changed while the definition moved.
    pub signature_changed: bool,
    /// Whether the two definition texts are byte-identical.
    ///
    /// Byte equality is the only comparison this crate may make without a lexer: an
    /// identical sequence of bytes cannot be produced by two unrelated definitions,
    /// so it is safe evidence that the same code arrived. Anything weaker — ignoring
    /// whitespace, dropping a comment, comparing a body — needs a lexer to know where
    /// a string, a comment or a regular expression ends, and every approximation of
    /// one produced a pairing that hid a review. Different bytes therefore leave the
    /// addition visible.
    pub identical: bool,
}

/// One definition that still exists and whose only caller no longer calls it.
///
/// The definition itself may be unchanged: the call edge that reached it is what
/// the change removed, so the row is about the edge, not about a changed body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrphanedDefinition {
    /// Repository-relative path of the definition that lost its caller.
    pub file: String,
    /// Name of that definition.
    pub name: String,
}

/// Structural change report for one committed base and one committed candidate head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeImpact {
    /// Changed symbols grouped by file, name and kind in that order.
    ///
    /// Definitions that share an identity keep their committed source order.
    /// A move or rename still appears here as its base and head rows; [`moved`]
    /// is the pairing that says they are one definition.
    ///
    /// [`moved`]: Self::moved
    pub changed: Vec<ChangedSymbol>,
    /// Unattributed call sites at the candidate head, sorted by file, name, line.
    ///
    /// A changed symbol can have unresolved callers: those call sites stay visible
    /// here instead of being silently absent from the impact surface.
    pub unresolved: Vec<UnresolvedCall>,
    /// Definitions that only changed name or path, sorted by base file and name.
    pub moved: Vec<MovedDefinition>,
    /// Definitions that lost their only caller, sorted by file and name.
    pub orphaned: Vec<OrphanedDefinition>,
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
        let mut removed: Vec<&Symbol> = Vec::new();
        let mut added: Vec<&Symbol> = Vec::new();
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
                removed.push(symbol);
                changed.push(changed_symbol(
                    &base_graph,
                    &head_graph,
                    symbol,
                    SymbolChange::Removed,
                    depth,
                )?);
            }
            for symbol in &head_symbols[paired..] {
                added.push(symbol);
                changed.push(changed_symbol(
                    &base_graph,
                    &head_graph,
                    symbol,
                    SymbolChange::Added,
                    depth,
                )?);
            }
        }

        // The base and head rows stay in `changed`; what they mean to a router is
        // decided here, because only the text can tell an add+remove from a move.
        let moved = moved_definitions(base, candidate, &removed, &added)?;
        let head_definitions: BTreeSet<(&str, &str)> = head_groups
            .keys()
            .map(|key| (key.file.as_str(), key.name.as_str()))
            .collect();
        let orphaned = orphaned_definitions(&base_graph, &head_graph, &changed, &head_definitions)?;

        Ok(Self {
            changed,
            unresolved: head_graph.unresolved_calls(),
            moved,
            orphaned,
        })
    }
}

/// The part of a definition text before its body.
///
/// A brace opens the body of a function, method or class; an arrow function with
/// no brace starts its body at `=>`; a definition with neither is all signature.
/// The split only feeds the reported signature flag below: it never decides whether
/// two definitions are the same symbol, so a brace it misreads cannot hide a review.
fn signature(text: &str) -> &str {
    if let Some(index) = text.find('{') {
        return &text[..index];
    }
    if let Some(index) = text.find("=>") {
        return &text[..index + 2];
    }
    text
}

/// Pair the removed and added definitions that are the same symbol under another
/// path.
///
/// One rule, no lexer: the same name and the same kind are the same definition,
/// wherever it now lives and whether or not its body changed. Nothing else is
/// compared, so a string, a comment or a regular expression cannot make two
/// different definitions look alike — see [`MovedDefinition`] for why the
/// alternative was abandoned. Pairs are sorted by base file and name.
fn moved_definitions(
    base: &CommittedSources,
    candidate: &CommittedSources,
    removed: &[&Symbol],
    added: &[&Symbol],
) -> Result<Vec<MovedDefinition>, Error> {
    let mut moved = Vec::new();
    let mut added_used = vec![false; added.len()];
    for symbol in removed {
        let found = added
            .iter()
            .enumerate()
            .position(|(other, candidate_symbol)| {
                !added_used[other]
                    && candidate_symbol.name == symbol.name
                    && candidate_symbol.kind == symbol.kind
            });
        let Some(other) = found else {
            continue;
        };
        added_used[other] = true;
        moved.push(moved_definition(
            symbol,
            added[other],
            definition_text(base, symbol)?,
            definition_text(candidate, added[other])?,
        ));
    }

    moved.sort_by(|left, right| {
        (
            &left.from_file,
            &left.from_name,
            &left.to_file,
            &left.to_name,
        )
            .cmp(&(
                &right.from_file,
                &right.from_name,
                &right.to_file,
                &right.to_name,
            ))
    });
    Ok(moved)
}

/// Build one pair from the two committed texts, which answer the reported flags
/// and nothing else: the pairing itself is already decided by name and kind.
fn moved_definition(
    removed: &Symbol,
    added: &Symbol,
    before: &str,
    after: &str,
) -> MovedDefinition {
    MovedDefinition {
        from_file: removed.file.clone(),
        from_name: removed.name.clone(),
        to_file: added.file.clone(),
        to_name: added.name.clone(),
        signature_changed: signature(before) != signature(after),
        identical: before == after,
    }
}

/// The definitions still present at the head whose only caller no longer calls
/// them, read from the call edges the changed symbols carried at the base.
///
/// A target that is gone from the head was removed, not orphaned, and a target
/// whose callers cannot be resolved is left unclaimed: an incomplete read is
/// never reported as an orphan.
fn orphaned_definitions(
    base_graph: &StructuralGraph,
    head_graph: &StructuralGraph,
    changed: &[ChangedSymbol],
    head_definitions: &BTreeSet<(&str, &str)>,
) -> Result<Vec<OrphanedDefinition>, Error> {
    let mut orphaned: BTreeSet<(String, String)> = BTreeSet::new();
    for symbol in changed {
        if symbol.change == SymbolChange::Added {
            continue;
        }
        for callee in base_graph.direct_callees(&symbol.file, &symbol.name)? {
            if !head_definitions.contains(&(callee.file.as_str(), callee.symbol.as_str())) {
                continue;
            }
            let Ok(before) = base_graph.direct_callers(&callee.file, &callee.symbol) else {
                continue;
            };
            let Ok(after) = head_graph.direct_callers(&callee.file, &callee.symbol) else {
                continue;
            };
            if before.len() == 1 && after.is_empty() {
                orphaned.insert((callee.file, callee.symbol));
            }
        }
    }
    Ok(orphaned
        .into_iter()
        .map(|(file, name)| OrphanedDefinition { file, name })
        .collect())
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
