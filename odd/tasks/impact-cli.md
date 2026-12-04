# Impact CLI
Sixth slice: expose the verified crate through a real command, so candidate impact is consumable without a test harness.
Product requirements: PRD.md, §11 (CLI contract) and FR-02.

## Specs

- S1 — §11: “Human-readable output is the default; `--json` returns a stable, versioned envelope with `schema_version`, `ok`, `data`, `warnings`, `error` and request ID. Structured output goes to stdout; progress/logs go to stderr.”
- S2 — §11: “Recommended exit codes: 0 success, 2 invalid usage, 3 not ready/pending, 4 incomplete/policy unmet, 5 runtime/integration failure.”
- S3 — “era para saber el alcance impacto de los cambios, y las funciones/simbolos de los cambios, armar el grafo del candidato.”

## Tasks

- T1 — S1–S3 — `reviewgraph impact` over the verified core — `5950c6c`.

## Log

- L1 — “continua con cli”
- L2 — Only the `impact` command ships: commands in §11 that need storage, candidates or findings are not invented early.
- L3 — Worker delivered parsing, envelope, exit codes and five end-to-end tests. Parent readback found computed data hidden from the report: unattributed calls were dropped and lost callers never rendered. Both are now reported, with a warning count in the envelope.
- L4 — Parent also removed a duplicated head-graph build: `ChangeImpact::between` now takes the reach bound, so the CLI no longer rebuilds a graph the library already owns.
- L5 — Parent ran `cargo fmt --check` and `cargo test --locked`: 23 tests green, including the new lost-caller and unattributed-call cases, and a manual run on the five-file example.
