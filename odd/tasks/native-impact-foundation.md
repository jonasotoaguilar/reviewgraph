# Native impact foundation
First native slice: index a pinned commit and answer bounded impact queries per revision.
Product requirements: PRD.md, FR-02 and §4.

## Specs

- S1 — FR-02: “Read exact committed blobs from Git, not mutable worktrees.”
- S2 — §4: “Advancing the base must not silently change an existing candidate’s effective code or coverage.”
- S3 — FR-02: “Use confidence/provenance for edges (`exact`, `scoped`, `name_only`, `unresolved`).”

## Tasks

- T1 — S1–S3 — Writer: `crates/core` committed-tree reader, structural index, direct impact query, unresolved references — `227517a`, `8c831cb`; verified.

## Log

- L1 — “continua, porque te detienes”
- L2 — “recuerda comparar resultado con codegraph, en un archivo de ejemplo o algo … era para saber el alcance impacto de los cambios, y las funciones/simbolos de los cambios, armar el grafo del candidato.”
- L3 — Interim: extraction and resolution stay delegated to the pinned `code2graph` 0.1.1 adapter proven by the graph impact spike. The external comparison is a private quality gate, not a product dependency, and no committed file or document names it.
- L4 — T1: workspace plus `reviewgraph-core`. Seven integration tests assert exact rows, staged-edit immunity, base-graph immutability across two candidate heads, unresolved-vs-caller separation, and rejected ambiguous/missing/non-commit targets. Parent reran `cargo fmt --check` and `cargo test --locked`: 7 passed.
- L5 — Private parity on the five-file example (base and candidate): direct callers of `canRead` matched exactly, 2 rows at base and 3 at the candidate. Unresolved calls surfaced `legacyCanRead` (genuinely undefined) and `includes` (an array built-in). Distinguishing external or built-in callees from genuinely unresolved ones is not covered by this slice and stays an open limitation.
- L6 — Independent verification: S1/S2 met on staged-rename, CRLF and tree-id probes. S3 blocked on duplicate unresolved rows for two calls on one line; reproduced as a failing test, fixed in `8c831cb` (one row per call site, sorted), and rechecked green with the crate suite.
