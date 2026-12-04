# Bounded impact reach
Third native slice: report how far a changed symbol's impact reaches, within an explicit bound.
Product requirements: PRD.md, FR-02 and FR-03.

## Specs

- S1 — FR-02: “Use bounded traversal and rank relevant symbols.”
- S2 — “era para saber el alcance impacto de los cambios, y las funciones/simbolos de los cambios, armar el grafo del candidato.”
- S3 — FR-02: “Use confidence/provenance for edges (`exact`, `scoped`, `name_only`, `unresolved`).” A traversal that cannot expand because a symbol is unresolved or ambiguous reports a gap; it never looks like a complete result.

## Tasks

- T1 — S1–S3 — Writer: bounded transitive reach for changed symbols, cycle-safe, gaps visible — `c984350`.

## Log

- L1 — “continua, porque te detienes”
- L2 — Direct callers alone under-report the reach of a change; the next slice answers how far impact travels and where it stops.
- L3 — `StructuralGraph::reach(file, name, depth)` is a BFS over resolved call edges only: shortest distance per caller, root seeded as visited, `depth < 1` rejected, and a `ReachGap` (`Missing`/`Ambiguous`) recorded when expansion cannot continue. `ChangedSymbol.callers` became `reach` with a fixed report depth of three.
- L4 — Parent probe confirmed a material extractor limitation: callees named with one or two characters produce no call reference at all, so they appear in neither callers nor unresolved. Broader precision/recall of the pinned extractor is unmeasured; that needs a real project corpus, not a synthetic fixture.
- L5 — `cargo fmt --check` and `cargo test --locked` passed with 16 tests, including chain depth, cycle termination, depth stop and gap classification.
