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

/// One definition that the change moved: the same symbol under another name,
/// another path, or both.
///
/// A pairing is only made on evidence of continuity, in two passes. The first pass
/// pairs a removed and an added definition that share a name, a kind and a body,
/// which is also what makes a swap of identical bodies between files deterministic.
/// The second pass pairs what is left by an identical body once each definition's
/// own name is normalised, and only when that body carries at least
/// [`MIN_PAIRING_TOKENS`] significant code tokens — a trivial one-liner is
/// deliberately reported as an addition and a removal, because two unrelated
/// helpers can share one.
///
/// Bodies are compared with their comments removed and their whitespace collapsed,
/// so a body that only lost or gained a comment is still the same definition, and
/// with the text of string and template literals kept, because a literal is program
/// data and two definitions that throw different messages are not one symbol. The
/// token count behind the threshold removes literal text as well: a sentence in a
/// string is prose, not code substance.
///
/// Where continuity cannot be established the answer is an addition plus a
/// removal, never a pairing: a body equal to more than one candidate on either
/// side is ambiguous and stays unpaired, and a rename that also rewrites the body
/// is reported as an addition and a removal. Over-selecting review is safer than
/// hiding one behind an inferred move.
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
    /// Whether the signature changed while the body survived.
    pub signature_changed: bool,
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

/// The placeholder a definition's own name is replaced with before comparing.
const NAME_PLACEHOLDER: &str = "\u{0}name\u{0}";

/// The committed definition text of `symbol`, with its own name replaced by a
/// placeholder, so two texts compare as the parts a rename does not touch.
fn normalised_text(sources: &CommittedSources, symbol: &Symbol) -> Result<String, Error> {
    Ok(definition_text(sources, symbol)?.replace(&symbol.name, NAME_PLACEHOLDER))
}

/// The part of a definition text before its body.
///
/// A brace opens the body of a function, method or class; an arrow function with
/// no brace starts its body at `=>`; a definition with neither is all signature.
fn signature(text: &str) -> &str {
    if let Some(index) = text.find('{') {
        return &text[..index];
    }
    if let Some(index) = text.find("=>") {
        return &text[..index + 2];
    }
    text
}

/// The part of a definition text from its body on.
fn body(text: &str) -> &str {
    &text[signature(text).len()..]
}

/// The smallest body, in significant code tokens, that may be paired by its text
/// alone.
///
/// A token is significant when it is a run of two or more alphanumeric characters,
/// counted after comments and the text of string and template literals are removed,
/// so `{ return 0; }` has one while
/// `{ const total = attempts.length; return total * baseDelay; }` has seven. A
/// sentence in a string or a comment is not evidence that two definitions are the
/// same symbol, so it does not count: `{ return "account not available"; }` and
/// `{ /* standard default behavior */ return 0; }` both carry one token and are
/// trivial. A trivial one-liner is deliberately reported as an addition and a
/// removal, because two unrelated helpers can share one.
const MIN_PAIRING_TOKENS: usize = 3;

/// Whether a scrub keeps the text of string and template literals.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Literals {
    /// Keep it: what a definition says is part of what it is.
    Keep,
    /// Drop it: a sentence is not code substance.
    Drop,
}

/// `text` with its comments removed and its string and template literals kept or
/// dropped.
///
/// The scanner knows the three quote characters, the two comment forms and
/// backslash escapes; it reads a whole template literal as one literal, its
/// interpolation text included. Anything it does not recognise is copied through,
/// so an unterminated literal or comment simply ends the text.
fn scrub(text: &str, literals: Literals) -> String {
    let source: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut index = 0;
    while index < source.len() {
        let character = source[index];
        let next = source.get(index + 1).copied();
        if character == '/' && next == Some('/') {
            while index < source.len() && source[index] != '\n' {
                index += 1;
            }
            out.push(' ');
        } else if character == '/' && next == Some('*') {
            index += 2;
            while index < source.len()
                && !(source[index] == '*' && source.get(index + 1) == Some(&'/'))
            {
                index += 1;
            }
            index = (index + 2).min(source.len());
            out.push(' ');
        } else if matches!(character, '\'' | '"' | '`') {
            let quote = character;
            index += 1;
            if literals == Literals::Keep {
                out.push(quote);
            }
            while index < source.len() {
                let current = source[index];
                if current == '\\' {
                    if literals == Literals::Keep {
                        out.push(current);
                    }
                    index += 1;
                    if let Some(&escaped) = source.get(index) {
                        if literals == Literals::Keep {
                            out.push(escaped);
                        }
                        index += 1;
                    }
                    continue;
                }
                index += 1;
                if current == quote {
                    if literals == Literals::Keep {
                        out.push(current);
                    }
                    break;
                }
                if literals == Literals::Keep {
                    out.push(current);
                }
            }
            out.push(' ');
        } else {
            out.push(character);
            index += 1;
        }
    }
    out
}

/// How many significant code tokens `body` carries.
fn significant_tokens(body: &str) -> usize {
    scrub(body, Literals::Drop)
        .split(|character: char| !character.is_alphanumeric())
        .filter(|token| token.len() >= 2)
        .count()
}

/// The body two candidates are compared on.
///
/// Comments are removed, because a comment is not part of the program and a body
/// that differs only there is the same definition; runs of whitespace collapse for
/// the same reason, since a comment leaves a gap and reformatting says nothing.
/// String and template literals are kept, because a literal is program data: two
/// definitions that throw different messages do not say the same thing, so they are
/// not one symbol.
fn shape(body: &str) -> String {
    scrub(body, Literals::Keep)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the signature changed between two name-normalised definition texts.
fn signature_changed(before: &str, after: &str) -> bool {
    signature(before) != signature(after)
}

/// Pair the removed and added definitions that are the same symbol under another
/// name or path.
///
/// The name pass comes first: a removed `X` and an added `X` that share a kind and
/// a body are one definition moved, whichever file they sit in, and taking the
/// name first resolves a swap of identical bodies deterministically. The body pass
/// then pairs the rest by an identical, non-trivial body, and only when exactly one
/// candidate sits on each side: an ambiguous body is not evidence of anything.
fn moved_definitions(
    base: &CommittedSources,
    candidate: &CommittedSources,
    removed: &[&Symbol],
    added: &[&Symbol],
) -> Result<Vec<MovedDefinition>, Error> {
    let removed_texts: Vec<String> = removed
        .iter()
        .map(|symbol| normalised_text(base, symbol))
        .collect::<Result<_, _>>()?;
    let added_texts: Vec<String> = added
        .iter()
        .map(|symbol| normalised_text(candidate, symbol))
        .collect::<Result<_, _>>()?;
    let removed_shapes: Vec<String> = removed_texts.iter().map(|text| shape(body(text))).collect();
    let added_shapes: Vec<String> = added_texts.iter().map(|text| shape(body(text))).collect();
    let mut moved = Vec::new();
    let mut removed_used = vec![false; removed_texts.len()];
    let mut added_used = vec![false; added_texts.len()];

    // First pass: the same name, the same kind and the same body, wherever it moved.
    for (index, symbol) in removed.iter().enumerate() {
        let found = added
            .iter()
            .enumerate()
            .position(|(other, candidate_symbol)| {
                !added_used[other]
                    && candidate_symbol.name == symbol.name
                    && candidate_symbol.kind == symbol.kind
                    && added_shapes[other] == removed_shapes[index]
            });
        if let Some(other) = found {
            removed_used[index] = true;
            added_used[other] = true;
            moved.push(moved_definition(
                symbol,
                added[other],
                signature_changed(&removed_texts[index], &added_texts[other]),
            ));
        }
    }

    // Second pass: the same non-trivial body under another name, and only when
    // nothing else could be it.
    let mut removed_bodies: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, shape) in removed_shapes.iter().enumerate() {
        if !removed_used[index] {
            removed_bodies
                .entry(shape.as_str())
                .or_default()
                .push(index);
        }
    }
    let mut added_bodies: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, shape) in added_shapes.iter().enumerate() {
        if !added_used[index] {
            added_bodies.entry(shape.as_str()).or_default().push(index);
        }
    }
    for (shape, removed_at) in removed_bodies {
        if significant_tokens(shape) < MIN_PAIRING_TOKENS {
            continue;
        }
        let Some(added_at) = added_bodies.get(shape) else {
            continue;
        };
        if removed_at.len() != 1 || added_at.len() != 1 {
            continue;
        }
        let (removed_index, added_index) = (removed_at[0], added_at[0]);
        if removed[removed_index].kind != added[added_index].kind {
            continue;
        }
        moved.push(moved_definition(
            removed[removed_index],
            added[added_index],
            signature_changed(&removed_texts[removed_index], &added_texts[added_index]),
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

fn moved_definition(removed: &Symbol, added: &Symbol, signature_changed: bool) -> MovedDefinition {
    MovedDefinition {
        from_file: removed.file.clone(),
        from_name: removed.name.clone(),
        to_file: added.file.clone(),
        to_name: added.name.clone(),
        signature_changed,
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
