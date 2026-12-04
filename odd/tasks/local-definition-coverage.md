# Local definition coverage
Fifth slice: establish whether nested and locally bound definitions can be queried, before building on them.
Product requirements: PRD.md, FR-02.

## Specs

- S1 — FR-02: “Include caller/callee relationships … where available.” A definition the graph cannot address is a gap, reported as such.
- S2 — A limitation whose fix would require per-language work is reported before any implementation.

## Tasks

- T1 — S1–S2 — Establish the boundary with evidence; no implementation until the cost is known — closed, no commit.

## Log

- L1 — “ya, entiendo, quedo tranquilo, sigue con el trabajo”
- L2 — Corpus evidence: 15,488 resolved call edges point at local definition ids the resolved symbol list does not contain.
- L3 — Minimal reproduction: a nested function and a locally bound arrow inside one top-level function are both `TargetNotFound`; the nested call is reported as an unresolved gap on its own line. So the gap is visible, not silent, but the definition itself is not addressable.
- L4 — Closing it means maintaining our own local-scope index over bindings and scopes per language, or waiting for the dependency to expose those definitions. Neither is justified without a requirement that names nested definitions as review targets. Reported, not implemented.
