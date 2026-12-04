//! Structural graph over committed sources, plus the bounded impact queries.

use std::collections::{BTreeSet, VecDeque};

use code2graph::resolve::{LayeredResolver, Resolver};
use code2graph::{CodeGraph, Confidence, RefRole, Reference, Symbol, SymbolKind, extract_path};

use crate::{CommittedSources, Error};

/// One resolved direct caller of a queried symbol.
///
/// Derived ordering is file, then symbol name, then definition line — the
/// ordering [`StructuralGraph::direct_callers`] returns.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Caller {
    /// Repository-relative path of the file holding the calling symbol.
    pub file: String,
    /// Name of the calling symbol.
    pub symbol: String,
    /// 1-based line where the calling symbol is defined.
    pub line: u32,
}

/// One caller reachable through resolved call edges, with its shortest distance.
///
/// Derived ordering is distance, then file, then symbol name, then definition
/// line — the ordering [`StructuralGraph::reach`] returns.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReachableCaller {
    /// Shortest number of resolved call edges from the queried symbol.
    pub distance: u32,
    /// The reachable caller.
    pub caller: Caller,
}

/// Why one expansion of [`StructuralGraph::reach`] could not continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReachGapReason {
    /// No definition of the caller's name exists in its file.
    Missing,
    /// More than one definition of the caller's name exists in its file.
    Ambiguous {
        /// How many definitions carry that name.
        matches: usize,
    },
}

/// One caller whose own callers could not be resolved, so the reach is incomplete.
///
/// A gap means "reach beyond this caller is unknown", never "this caller has no
/// callers": the traversal cannot expand through a symbol it cannot identify.
///
/// Derived ordering is distance, then file, then symbol name, then definition
/// line — the ordering [`StructuralGraph::reach`] returns.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReachGap {
    /// Shortest distance of the caller whose callers could not be resolved.
    pub distance: u32,
    /// That caller.
    pub caller: Caller,
    /// Why the expansion stopped.
    pub reason: ReachGapReason,
}

/// Bounded transitive reach from one symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reach {
    /// Reachable callers, ordered by distance, then file, then symbol.
    ///
    /// The direct callers are the rows at distance 1. A caller appears at most
    /// once, at its shortest distance.
    pub callers: Vec<ReachableCaller>,
    /// Expansions that stopped unresolved, ordered by distance, then file, then symbol.
    ///
    /// A non-empty list means the reach is incomplete: it must not be read as
    /// the whole impact surface.
    pub gaps: Vec<ReachGap>,
}

/// One call site that produced no resolved call edge.
///
/// Derived ordering is file, then callee name, then call-site line — the
/// ordering [`StructuralGraph::unresolved_calls`] returns.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnresolvedCall {
    /// Repository-relative path of the file holding the call site.
    pub file: String,
    /// The callee name exactly as written at the call site.
    pub name: String,
    /// 1-based line of the call site.
    pub line: u32,
}

/// Structural index of one commit's committed sources.
pub struct StructuralGraph {
    graph: CodeGraph,
    call_sites: Vec<Reference>,
}

impl StructuralGraph {
    /// Extract and resolve the graph of `sources`.
    ///
    /// The graph owns everything it reports, so indexing further commits cannot
    /// change the answers of an already-built graph.
    pub fn from_sources(sources: &CommittedSources) -> Result<Self, Error> {
        let mut facts = Vec::with_capacity(sources.files().len());
        for (file, source) in sources.files() {
            facts.push(extract_path(file, source)?);
        }
        let graph = LayeredResolver::default_scoped().resolve(&facts)?;
        let call_sites = facts
            .iter()
            .flat_map(|facts| facts.references.iter())
            .filter(|reference| reference.role == RefRole::Call)
            .cloned()
            .collect();
        Ok(Self { graph, call_sites })
    }

    /// Every extracted definition, including module namespace symbols.
    pub(crate) fn symbols(&self) -> &[Symbol] {
        &self.graph.symbols
    }

    /// Resolved direct callers of `name` in `file`, sorted by file, symbol, line.
    ///
    /// Only call edges with `Scoped` or `Exact` confidence are callers. A target
    /// that is missing from `file`, or that is ambiguous there, is an error
    /// rather than an empty result: an empty list always means "no resolved
    /// caller", never "unknown target".
    pub fn direct_callers(&self, file: &str, name: &str) -> Result<Vec<Caller>, Error> {
        let target = self.target(file, name)?;
        let mut callers = BTreeSet::new();
        for edge in &self.graph.edges {
            if edge.role != RefRole::Call || !is_resolved_call(edge.confidence) {
                continue;
            }
            if edge.to != target.id {
                continue;
            }
            // Every call edge originates at an extracted symbol; skip synthetic
            // sources so a caller row always names a real definition.
            let Some(caller) = self
                .graph
                .symbols
                .iter()
                .find(|symbol| symbol.id == edge.from)
            else {
                continue;
            };
            callers.insert(Caller {
                file: caller.file.clone(),
                symbol: caller.name.clone(),
                line: caller.line,
            });
        }
        Ok(callers.into_iter().collect())
    }

    /// Every caller reachable from `name` in `file` through at most `depth` resolved call edges.
    ///
    /// The direct callers are the rows at distance 1. Traversal expands only
    /// through call edges that pass the same confidence gate as
    /// [`direct_callers`](Self::direct_callers), stops at `depth`, and visits each
    /// caller once at its shortest distance, so a cycle terminates and no caller
    /// is reported twice.
    ///
    /// An intermediate caller that cannot be identified is reported as a
    /// [`ReachGap`] rather than ending the traversal silently, so a returned
    /// reach is complete only when its gaps are empty. A `depth` below 1 is an
    /// error, as is a target missing from `file` or ambiguous there — a bounded
    /// reach never starts from a guessed origin.
    pub fn reach(&self, file: &str, name: &str, depth: u32) -> Result<Reach, Error> {
        if depth < 1 {
            return Err(Error::InvalidDepth { depth });
        }
        let target = self.target(file, name)?;
        // The queried symbol is the origin of the reach, never one of its own
        // callers, so seeding it as visited also terminates self-recursion.
        let root = Caller {
            file: target.file.clone(),
            symbol: target.name.clone(),
            line: target.line,
        };
        let mut visited = BTreeSet::from([root.clone()]);
        let mut pending = VecDeque::from([(0, root)]);
        let mut callers = Vec::new();
        let mut gaps = BTreeSet::new();
        while let Some((distance, caller)) = pending.pop_front() {
            if distance >= depth {
                continue;
            }
            let found = match self.direct_callers(&caller.file, &caller.symbol) {
                Ok(found) => found,
                Err(Error::TargetNotFound { .. }) => {
                    gaps.insert(ReachGap {
                        distance,
                        caller,
                        reason: ReachGapReason::Missing,
                    });
                    continue;
                }
                Err(Error::AmbiguousTarget { matches, .. }) => {
                    gaps.insert(ReachGap {
                        distance,
                        caller,
                        reason: ReachGapReason::Ambiguous { matches },
                    });
                    continue;
                }
                Err(other) => return Err(other),
            };
            for next in found {
                if !visited.insert(next.clone()) {
                    continue;
                }
                callers.push(ReachableCaller {
                    distance: distance + 1,
                    caller: next.clone(),
                });
                pending.push_back((distance + 1, next));
            }
        }
        callers.sort();
        Ok(Reach {
            callers,
            gaps: gaps.into_iter().collect(),
        })
    }

    /// Every call site that produced no resolved call edge, sorted by file, name, line.
    ///
    /// An edge is attributed to its originating reference by occurrence: the
    /// call reference and the call edge share the file and byte offset of the
    /// call token (byte offsets are unique per token, so this is exact and not a
    /// name-based approximation). One row is reported per call site, so two
    /// identical unresolved calls on one line stay two rows.
    pub fn unresolved_calls(&self) -> Vec<UnresolvedCall> {
        let resolved: BTreeSet<(&str, usize)> = self
            .graph
            .edges
            .iter()
            .filter(|edge| edge.role == RefRole::Call && is_resolved_call(edge.confidence))
            .map(|edge| (edge.occ.file.as_str(), edge.occ.byte))
            .collect();
        let mut unresolved: Vec<UnresolvedCall> = self
            .call_sites
            .iter()
            .filter(|reference| {
                !resolved.contains(&(reference.occ.file.as_str(), reference.occ.byte))
            })
            .map(|reference| UnresolvedCall {
                file: reference.occ.file.clone(),
                name: reference.name.clone(),
                line: reference.occ.line,
            })
            .collect();
        unresolved.sort();
        unresolved
    }

    /// The single symbol named `name` in `file`.
    ///
    /// Module symbols are excluded: a module symbol is the file-level namespace
    /// node named after the file stem, not a definition of that name, and every
    /// file has one — counting it would make the ordinary query
    /// `direct_callers("target.ts", "target")` ambiguous. Every other kind stays
    /// a candidate because call edges can point at non-function definitions the
    /// extractor records (for example an exported arrow function is a `Const`).
    fn target<'graph>(&'graph self, file: &str, name: &str) -> Result<&'graph Symbol, Error> {
        let mut matches = self.graph.symbols.iter().filter(|symbol| {
            symbol.file == file && symbol.name == name && symbol.kind != SymbolKind::Module
        });
        let target = matches.next().ok_or_else(|| Error::TargetNotFound {
            file: file.to_owned(),
            name: name.to_owned(),
        })?;
        let additional = matches.count();
        if additional > 0 {
            return Err(Error::AmbiguousTarget {
                file: file.to_owned(),
                name: name.to_owned(),
                matches: additional + 1,
            });
        }
        Ok(target)
    }
}

/// Whether a call edge is precise enough to report as a resolved call.
///
/// `Confidence` is `#[non_exhaustive]` and ordered
/// `Heuristic < NameOnly < Scoped < Exact`. Only `Scoped` and `Exact` are
/// resolved calls, so the wildcard arm rejects the lower tiers and any variant
/// this crate has not been taught about.
fn is_resolved_call(confidence: Confidence) -> bool {
    match confidence {
        Confidence::Scoped | Confidence::Exact => true,
        _ => false,
    }
}
