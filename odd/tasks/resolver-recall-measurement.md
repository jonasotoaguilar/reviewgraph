# Resolver recall measurement
Fourth slice: measure how much of a real codebase's call graph the embedded extractor recovers, and pick the resolver tier.
Product requirements: PRD.md, FR-02.

## Specs

- S1 — FR-02: “Use confidence/provenance for edges (`exact`, `scoped`, `name_only`, `unresolved`).”
- S2 — FR-02: “Resolve impacted imports/references, including additions, deletions, renamed paths, changed edges and unresolved/dynamic calls.”
- S3 — A measured limitation is reported with its numbers, never hidden behind a green build.

## Tasks

- T1 — S1–S3 — Measured three resolver tiers on a real corpus and committed the best balanced tier — `e547f90`.

## Log

- L1 — “ya, entiendo, quedo tranquilo, sigue con el trabajo”
- L2 — Corpus: a TypeScript repository of 340 source files and 1,498 indexed files, one commit, read from Git objects only. Reference: an independent index of the same snapshot queried for resolved call edges, restricted to edges whose two endpoints are TypeScript files. The reference is a comparator, not ground truth.
- L3 — Scope-only resolver: 18,441 edges, 12,985 shared, recall 42.6 %, precision 70.4 %.
- L4 — Precise layered stack (`Scoped`/`Exact` only): 22,958 edges, 15,827 shared, recall 52.0 %, precision 68.9 %. Committed as the default.
- L5 — Dense stack (adds `NameOnly`/`Heuristic`): 176,325 edges, recall 57.1 %, precision 9.9 %. Rejected as a default: the added recall costs almost all precision.
- L6 — 15,488 resolved call edges point at local definitions that the resolved symbol list does not contain (nested functions, locally bound arrows), so they are paid for but not queryable. This is the largest internal gap and the next candidate for work.
- L7 — Remaining reference-only edges concentrate on calls reached through external dependency types, native modules and interface-typed receivers, not on scattered noise.
