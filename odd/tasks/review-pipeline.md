# Review pipeline and job queue
W3 of the implementation plan: how a commit becomes a bounded review job, and what happens when it is too big to review at all.
Product requirements: PRD.md, FR-03, FR-06, FR-10 and §11.

## Specs

- S1 — PRD §5 table: “| 0–400 | `normal` | Standard routing; partition only if evidence exceeds budget |” “| 401–800 | `large` | Partition into coherent review units targeting at most 400 changed lines, with shared contracts and cross-partition checks |” “| >800 | `oversized` | Record the commit, index its structure, run native checks and invalidate coverage; do not automatically start AI review |”
- S2 — PRD §5: “The 800-line threshold is a configurable product decision, not a scientifically established LLM limit. A 1,200-line profile may be explicitly selected by the user; the initial default remains 800.”
- S3 — PRD §5: “Review small, coherent commit deltas (target approximately 400 added plus deleted lines), without blocking normal development.”

## Tasks

- T1 — S1–S3 — Writer: commit sizing policy, file classification and the CLI surface that reports it — `f929bbd`, `2d1e48f`; verified.
- T2 — S1 — Writer: durable queue with leases, attempts and generation checks — `7318dd4`, `d23d133`, `0e95f20`, `980f500`, `14889de`; verified.
- T3 — S1 — Writer: router job that submits a plan through `rg_start`, including an empty plan — blocked on the Pi worker boundary (W4): `rg_start` is a Pi-side tool this build cannot call yet.
- T4 — S1 — Writer: finalize that freezes a pinned report and lists every gap — pending.

## Log

- L1 — “continua, no te detengas”
- L2 — W2 closed and verified: hooks, sync and daemon. Delivery shape of this branch is the user's decision; it is far past one reviewable slice.
- L3 — Verification of T1 found that an untracked `.gitattributes` could reclassify a committed delta from 801 oversized lines to zero normal ones. `2d1e48f` pins diff attributes to the head tree; the regression fails when that pinning is removed.
- L4 — Recheck confirmed the classification is now identical with and without the untracked file, and that `impact` output is unchanged from the base commit.
