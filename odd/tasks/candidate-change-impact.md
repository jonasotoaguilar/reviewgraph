# Candidate change impact
Second native slice: report what a candidate changed and the impact surface of those changes.
Product requirements: PRD.md, FR-02 and FR-03.

## Specs

- S1 — FR-02: “Compare parent and target tree (for merges, reconcile the previous tracked tree against the new integrated tree).”
- S2 — “era para saber el alcance impacto de los cambios, y las funciones/simbolos de los cambios, armar el grafo del candidato.”
- S3 — FR-02: “Use confidence/provenance for edges (`exact`, `scoped`, `name_only`, `unresolved`).” A changed symbol whose callers cannot be resolved is a reported gap, never a clean result.

## Tasks

- T1 — S1–S3 — Writer: changed-symbol diff between two commits and per-change impact — `f0b9a14`.

## Log

- L1 — “recuerda comparar resultado con codegraph, en un archivo de ejemplo o algo … era para saber el alcance impacto de los cambios, y las funciones/simbolos de los cambios, armar el grafo del candidato.”
- L2 — Symbol identity across renames stays open per PRD §18: a rename is a removal plus an addition, never a matched rename. Only whole-symbol change is reported in this slice, not line-level churn.
- L3 — `ChangeImpact::between` builds one graph per commit, marks `Modified` only on differing committed definition text, and reports head callers plus lost base callers. Existing graph queries stay unchanged, so the previous eight tests still pass and no differential check applied.
- L4 — Same-name/same-kind definitions in one file are paired in committed source order; distinguishing them is the open §18 identity risk, not a solved case here.
- L5 — Parent check: `cargo fmt --check` and `cargo test --locked` passed (9 tests). Private run on the five-file example reported the added `auditWrite`, no caller change, and the two unresolved gaps. No comparator dependency or committed mention.
