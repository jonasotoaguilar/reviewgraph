# Graph impact spike
Phase 0: validate immutable input and call impact before selecting an embedded graph engine.
Product requirements: PRD.md, FR-02 and §17.

## Specs

- S1 — FR-02: “Read exact committed blobs from Git, not mutable worktrees.”
- S2 — FR-02: “Include caller/callee relationships, import and type references, entrypoints, relevant configuration and test associations where available.” This spike exercises TypeScript call impact only; other edge types are not asserted as supported.
- S3 — Compare normalized impact command results on identical committed inputs. The external comparison is a private quality check, not a product dependency or documented integration.

## Tasks

- T1 — S1–S3 — Inline — verified; commits `963da14`, `69f2321`.

## Log

- L1 — “Con todo aclarado, comienza a implementar el roadmap”
- L2 — RED: `cargo test --test impact` exited 101; the stub returned no callers. GREEN: `cargo test --locked` passed after restricting target selection to function symbols.
- L3 — Private parity check: exact direct-caller matches at depth 1 on the base and two candidate snapshots (1, 2, and 0 callers). No comparison of transitive impact, test associations, incremental resolution, or other languages.
- L4 — First independent setup ran zero probes: no committed candidate and tracking path unavailable in the verifier workspace. Corrected setup binds probes to `963da14` and supplies the spec in the handoff.
- L5 — Independent check found an uncommitted tree ID bypassed the intended revision boundary. The regression went RED (exit 101), then `69f2321` required a commit-ish. Independent recheck confirmed committed-only reads, rejection with exit 1 and exact stderr, and unchanged input state. Parent spot check: both integration tests and formatting passed.
- L6 — Next native slice can trial the scoped TypeScript resolver behind an internal boundary: index a pinned base and two candidate heads, expose bounded before/after impact, and make unresolved edges visible. No production adoption claim until incremental resolution and transitive impact are measured. Pi is not a prerequisite.
