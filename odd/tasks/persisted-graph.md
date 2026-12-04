# Persisted structural graph
Eighth native slice, W1: the structural index of a revision survives a restart and answers the same queries.
Product requirements: PRD.md, FR-02 and FR-09 storage model.

## Specs

- S1 — FR-10: “Use a durable outbox/job queue. Graph mutation, invalidation and enqueue must commit atomically.”
- S2 — §4: “Structural indexing may initially scan the base tree to resolve dependencies” and “Base graph revisions are bound to exact Git trees.”
- S3 — §7: “SQLite is authoritative” — a query answered from the store must equal the query answered from the freshly built graph.

## Tasks

- T1 — S1–S3 — Writer: read-only graph views in core, schema version three, store and reload a revision graph — `3b005cf`, `440f88c`; verified.

## Log

- L1 — “continua, no te detengas”
- L2 — Only whole-revision persistence ships here. Incremental per-blob reuse, caching and retention arrive later; no speculative tables.
- L3 — Independent verification found that store_graph accepted sources from one commit with a graph built from another, storing the wrong graph under the first commit's tree. 440f88c removes the second argument: the graph records its own commit when built, so the mismatch no longer compiles.
- L4 — Separate-process reopen was blocked for the verifier by a path policy, so the parent ran it in three processes: store, query, query. All agreed on 4 definitions, 1 resolved call, 0 unresolved sites, and the same caller row.
- L5 — Parent note: the retention worker was launched on the same files while this fix was being written, which entangled both edits. It was cancelled and its uncommitted work discarded; retention is relaunched on a clean base.
