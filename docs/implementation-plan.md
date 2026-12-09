# ReviewGraph implementation plan

Plan for building the engine described in `PRD.md`. It turns the product requirements into ordered workstreams with their requirements, tasks, dependencies, tests and acceptance criteria. The PRD owns product intent; this file owns delivery order.

## Quick path

1. Read the current state below to see what already exists on a branch.
2. Pick the next runnable workstream from the dependency table.
3. Open its feature document under `odd/tasks/`, which holds the specs and the progress for that unit.

## Current state

| Area | State | Evidence |
| --- | --- | --- |
| Committed-tree reader and structural index | Implemented | `crates/core`, tests on real Git fixtures |
| Changed-symbol diff and impact surface | Implemented | `ChangeImpact::between` |
| Bounded transitive reach with visible gaps | Implemented | `StructuralGraph::reach` |
| Impact CLI with human and JSON output | Implemented | `reviewgraph impact` |
| Extractor accuracy | Measured: 52 % recall, 68.9 % precision on a 340-file corpus | `odd/tasks/resolver-recall-measurement.md` |
| Pi headless worker boundary | Verified on Pi 1.8.0 with a synthetic provider | `spikes/pi-headless` |
| Repository database, migration, candidate identity and close | Implemented and verified | `crates/storage`, `candidate open`/`status`/`close` |
| Structural graph persisted per revision | Implemented and verified | `store_graph`, `direct_callers`, `graph_counts` |
| Evidence retention and collection | Implemented and verified | `reviewgraph gc`, schema version four |
| Reversible Git hooks and durable event capture | Implemented and verified | `hooks install/status/uninstall`, schema version five |
| Event reconciliation (`sync`) | Implemented and verified | schema version six, detached HEAD disclosed |
| Daemon: reconcile on start, on hooks and on an interval | Implemented and verified | schema version seven, `daemon start|stop|status` |
| Commit sizing policy | Implemented and verified | `size`, thresholds 400/800 |
| Durable job queue with leases | Implemented and verified | `job submit/list/claim/finish/fail`, schema version nine |
| Worker role and capability model | Implemented and verified | `worker roles`, native allowlists |
| Worker tool contracts | Implemented and verified | `worker check`, rg_start/submit/analysis/related/verify_submit |
| Router engine side | Implemented and verified | `router submit`, schema ten; symbol existence and required coverage stay open |
| Headless worker launcher | Implemented and verified | `worker run`, durable row decides, descendants killed on timeout |
| Analysis gate and related-finding selection | Implemented and verified | `job analysis`, `job related`, `job violations`, schema 11 |
| Finding reconciliation operations and history | Implemented and verified | `job reconcile`, `job transitions`, schema 12 |
| Check catalog v2 record | Implemented and verified | `CheckRecord`, 62 records, catalog version 2 |
| Lens manifests and reviewer prompts | Implemented and verified | `catalog manifest`, `catalog prompt`, derived with declared ownership |
| Router selection by applicability | Implemented and verified | `router submit` derives what the commit shows, `router refusals`; schema thirteen |
| Outcome gate and evidence | Implemented and verified | A claim needs the evidence its record names, touching the change at the judged revision; refusals write nothing |
| Coverage units and invalidation | Implemented and verified | `coverage`, `coverage record`; a unit is stale when its check's digest or a declared path kind moved; schema fourteen |
| Candidate finalization report | Implemented and verified | `candidate close` reports published, unverified, triage, rejected count, auto-resolved and elsewhere-recorded findings |
| Independent challenge and verification (W7) | Implemented, verification pending | `create` stores a finding `pending` and hands it to a `verify` job; `job verify` records `static_verified`, `rejected` or `inconclusive`; schema fifteen; a close report states whether verification is complete and exits four when it is not; new evidence re-challenges once; four dimensions stay apart; `catalog verifier`; `job verify --runtime` answers inconclusive |
| Base promotion (W10) | Implemented | `candidate promote`; fast-forward and merge advances decided from Git ancestry alone; keeps the coverage that still applies and names every check that went stale; a branch that does not contain the new base stays pinned |
| Attack surface edges (W9 T2) | Implemented | FR-24's edge set over the persisted structural graph: `calls` from `resolved_calls` with endpoints resolved against `definitions`, `guarded_by` only where a declared control shape is in the same committed path (condition an explicit unknown), `checked_by` only for a judgement recorded at the inventory's own commit and `has_finding` from the projected rows, `may_flow_to` and `crosses_boundary` stamped inferred with their basis and never presented as data flow, `reads`/`writes`/`depends_on`/`exposes` absent and named because no stored row derives them, unresolved calls as unknowns at their definition, four kinds the store cannot decide as standing unknowns, and bounded forward/reverse traversal with cycle detection and summarised components under `surface --depth`; no new table |
| Attack surface inventory (W9 T1) | Implemented | `reviewgraph surface`; the five FR-24 lanes from committed blobs at one ref, shape matching in code text only, provenance `repository_mapping`/`partial_scan` on every entry with scoped lanes and refused scopes, coverage projected per `(surface unit, check, evidence fingerprint, lens version)` from the existing coverage and finding rows, exact finding attachment, and a refused candidate read from the store read-only so a refusal leaves the database file byte-identical; no new table |
| Storage hygiene: reads that leave no trace | Implemented, `candidate_commits` not delivered | Every read-only pre-check and every read a report performs goes through `open_without_sidecars`: `candidate_exists` (`surface --candidate`), `annotation_admission` (`map submit`), `Database::open_projection` (`map show`, a candidate-scoped `surface`) and `stored_graph` (the inventory's stored graph, read after the projection). A clean WAL store is left as one file with its bytes unchanged, a live `-wal` keeps its frames and sidecars, and a store found in DELETE mode stays in DELETE mode; no new table. The PRD's `candidate_commits` table is **not** stored: no command in this build reads a recorded lineage, so `core::reconcile::branch_membership`'s reachability remains the only answer (`odd/tasks/storage-hygiene.md`) |

## Workstreams and dependencies

`W1` runs first because everything persists against its model. The reconciliation and catalog work (`W5`, `W6`) sits after findings exist and does not block the native pipeline.

| ID | Workstream | Depends on | PRD |
| --- | --- | --- | --- |
| W1 | Persistence and candidate identity | — | FR-02, FR-10, §4 |
| W2 | Event capture, hooks and daemon | W1 (done) | FR-01, FR-03 |
| W3 | Review pipeline and job queue (sizing and queue done) | W1, W2 (done) | FR-03, FR-06, FR-10 |
| W4 | Pi worker integration and tool contracts | W3, Pi spike | FR-16 to FR-21 |
| W5 | Unbiased finding reconciliation (done) | W4 | FR-27 |
| W6 | Check catalog v2 and lens manifests | W4 | FR-05, FR-28 |
| W7 | Independent challenge and verification (done) | W4 | FR-22, FR-23 |
| W8 | Native analyzers, secrets and dependencies | W1 | FR-15 |
| W9 | Deep Scan | W5, W7 | FR-24, FR-25 |
| W10 | Base promotion and reconciliation across candidates | W5 | FR-14 |

## W1 — Persistence and candidate identity

**Requirements.** One database per repository under the resolved common Git directory, WAL, foreign keys and migrations. A candidate is a stable identity bound to a base revision and a head, never to a Pi session. Advancing the base never changes a candidate's effective code.

**Tasks.**

1. Done: schema version one with repositories, refs, graph revisions and candidates, an idempotent forward migration, owner-only permissions, WAL and busy timeout, and one immediate transaction per write.
2. Done: candidate identity bound to the full branch ref, a pinned base commit and tree, a head commit and a generation, minted once and stable across restarts.
3. Done: `candidate open` and `candidate status` with the existing envelope and exit codes.
4. Done: `candidate close` with a recorded reason, which needed schema version two.
5. Done: retention and collection, with a dry run that copies the store instead of opening it, since a read-only handle still writes sidecars.
6. Done: persist the structural graph per revision in schema version three, with stored answers proven equal to in-memory answers.

**Tests.** A candidate survives a daemon restart with its base pin unchanged; advancing the base leaves an existing candidate's answers identical; two candidates of the same repository never share graph rows; a migration on an empty database reaches the current version.

**Acceptance.** AC-01, AC-02, AC-03, AC-06.

## W2 — Event capture, hooks and daemon

**Requirements.** Nonblocking, reversible hooks that record durable events and never break a commit. Reconciliation recovers events that hooks missed. Hooks never call a model.

**Tasks.**

1. Hook dispatcher with conflict detection and reversible install and uninstall.
2. Durable event log with deduplication across overlapping hook events.
3. User-level daemon with start, stop and status, plus startup reconciliation.
4. Recovery of amend, rebase, force update, deletion and multi-commit commands.

**Tests.** A commit with hooks failing still succeeds; a lost event is recovered by reconciliation; duplicate events produce one review job; a rebase and a force update do not corrupt candidate state.

**Acceptance.** AC-01, AC-02, AC-20.

## W3 — Review pipeline and job queue

**Requirements.** Durable queue with leases, atomic graph mutation plus enqueue, and stale-result rejection. Oversized commits are recorded, indexed and reported as gaps, never silently approved.

**Tasks.**

1. Commit sizing policy with the 400/800 thresholds and explicit file classification.
2. Job queue with leases, attempts and generation checks.
3. Semantic router job that submits a plan through `rg_start`, including an empty plan.
4. Finalize that freezes a pinned report and lists every gap.

**Tests.** A duplicate submission yields one job; a late result for an old generation is rejected and retained as history; an oversized commit appears as a gap at finalization; a router that never submits falls back conservatively instead of approving.

**Acceptance.** AC-04, AC-05, AC-07 to AC-12, AC-17.

## W4 — Pi worker integration and tool contracts

**Requirements.** Every reviewer is a fresh headless Pi process with exactly the tools its role allows, verified at the effective inventory rather than the parsed arguments. Acknowledgement is never a result.

**Tasks.**

1. Owned Pi package with profiles, prompts and the developer tools.
2. Worker roles with capability-bound tools and no shell, file or graph mutation access.
3. Daemon-side role and capability validation, independent of the prompt.
4. Tool contracts for `rg_start`, `rg_submit`, `rg_analysis`, `rg_related`, `rg_verify_submit`.

**Tests.** The worker's declared inventory equals its allowed set; a submission that never arrives leaves the job incomplete instead of approved; a worker cannot call a tool outside its role; the CLI envelope and exit codes hold under the package.

**Acceptance.** AC-19, AC-21, AC-31.

## W5 — Unbiased finding reconciliation

**Requirements.** FR-27. The reviewer records its independent analysis before history is unlocked, receives only graph-selected related findings, and proposes one operation per finding. The daemon validates and persists; absence is never resolution.

**Tasks.**

1. Record the analysis and gate access to history on it.
2. Graph query that selects related findings from changed and impacted symbols, dependencies and flows.
3. Persist proposals and apply validated operations with SHA and fingerprint checks.
4. History of every transition, with evidence and reason.
5. Finalization output: pending findings plus a summary of auto-resolved ones.

**Tests.** A `rg_related` call before the analysis is recorded is refused and logged; a duplicate finding becomes `enrich` instead of a second finding; a finding that stops appearing stays `open`; a fix made by a worker who never saw the finding is resolved from current code evidence; a stale result cannot overwrite a newer reconciliation; an empty related set skips reconciliation without failing the job.

**Acceptance.** AC-34 to AC-39.

## W6 — Check catalog v2 and lens manifests

**Requirements.** FR-28 and the v2 rows in FR-05. One record shape drives routing, review, invalidation and prompts. No check passes by inheritance and no finding comes from style or from a pattern alone.

**Tasks.**

1. Catalog records with the eight new checks and their declared evidence.
2. Lens manifests and prompts derived from the catalog, versioned together.
3. Router selection from applicability, with the new checks reachable but never forced.
4. Invalidation limited to the evidence dependencies each check declares.

**Tests.** Each new check is selected only when its applicability holds; installing a catalog version invalidates only dependent coverage; a check with no evidence yields `inconclusive`, not `passed`; an E2E test or a missing benchmark alone never produces a finding.

**Acceptance.** AC-40, AC-21.

## W7 — Independent challenge and verification

**Requirements.** FR-22 and FR-23. A hypotéresis is challenged before publication, and verification state is separate from lifecycle state.

**Tasks.** Feature document: `odd/tasks/independent-challenge.md`.

1. W7a: schema fifteen with `verification_status`, hand-over targets and decision history; `create` stores `pending` and joins or opens a `verify` job; `job verify` records the decision; the finalization report separates published, unverified, triage and rejected. Delivered in PR #8.
2. W7b: the report states whether verification is complete and `candidate close` exits four when it is not, without waiting; new evidence re-challenges a hypothesis once; the payload keeps severity, confidence, reachability and exploitability apart and derives the verifier prompt from the contract; a runtime request is answered `inconclusive` and executes nothing.

**Tests.** A hypothesis with a guard the reviewer missed is rejected by the challenger; a runtime check that cannot initialize is inconclusive; finalize never presents a tentative finding as confirmed.

**Acceptance.** AC-22 to AC-24, AC-29, AC-33.

## W8 — Native analyzers, secrets and dependencies

**Requirements.** FR-15. Each module can be disabled, reports `completed`, `skipped`, `unsupported`, `failed` or `stale`, and never runs untrusted project code.

**Tasks.** Rule-backed structural analysis, secret detection with redaction before any provider call, dependency advisories with local caching, local documentation retrieval.

**Tests.** A secret in the diff produces a redacted finding and never reaches a prompt; an analyzer that is disabled reports `skipped`; absence of the advisory cache is visible instead of a silent pass.

**Acceptance.** AC-18.

## W9 — Deep Scan

**Requirements.** FR-24, FR-25. An explicitly authorized, budgeted audit of a pinned tree, resumable after restart, never automatic, over an attack surface map that is a projection of the graphs the store already keeps.

**Tasks.** Feature document: `odd/tasks/deep-scan.md`.

1. T1: the deterministic structural inventory of one pinned ref — the five FR-24 lanes grouped by subsystem, one of the four provenance words on every entry, the applicability of each lane's checks derived from the catalog's own invalidation declarations, and the four coverage labels projected per `(surface unit, check, evidence fingerprint, lens version)` from the shipped coverage and finding rows. `reviewgraph surface --ref`; no table, column or schema move.
2. T2: the FR-24 edge set over the persisted structural graph — `calls`, `guarded_by`, `checked_by`, `has_finding`, with `may_flow_to` and `crosses_boundary` inferred and labelled, the four edge names no stored row derives left undrawn and named, unresolved calls as unknowns at their definition and the four kinds the store cannot decide as standing unknowns, plus bounded forward and reverse traversal with cycle detection and summarised components. The read is read-only; no new table.
3. T3: mapper annotations through `rg_map_submit`, with `mapper` provenance kept apart from `native` and only the engine committing an edge. Schema 18 adds the annotation store (one `annotations` row and five child tables: nodes, edges, check candidates, evidence and gaps), additive only; the contract, the writer and the column each refuse a provenance a submission may not claim and an edge it may not make exact, and an evidence id the store cannot resolve is refused by name rather than stored.
4. T4: the scan run — a scan ID independent of a candidate that pins ref, lens and rule versions, scope and budget, with baseline and delta results entering a candidate's overlay through the same reconciliation a commit review uses. Schema 19 adds the scan ledger (a `scans` row, `scan_tasks`, `scan_units` with their evidence, and `scan_promotions`), additive only. Two decisions carry the shape: **completion is derived** — `state` has no `complete` value, and a finished task is not a judged unit — and the overlay is an **admission and a projection**, never a copy into `coverage_units`, whose one-row-per-check key would let a scan claim a check was judged for a candidate when only some of its units were. Two guarantees compare two rows and so live in the writer, not the schema (a unit's `judged_commit` is the scan's commit; a promotion is admitted only after the candidate's head was read equal to it), and the migration says so where the tables are created. The ref comes from `--ref` or `reviewgraph.scan.base` and is refused when neither is set: a scan never falls back to `HEAD`.
5. T5: the scan report and surface inspection in CLI and Pi. Shipped: `reviewgraph scan report <ID>` renders S18's list — planned/completed/incomplete tasks with a reason per incomplete item, coverage as one partition of the planned units, the inventory's uncertainty **carried** by schema 20's three added `scans` columns rather than recomputed, findings answered `not_attempted` with the reason, exclusions, unknowns, `cost: unmeasured` and the checkpoint — from one derivation shared with `scan status`, so no number can drift between two commands. The surface inspection is the attribution of the existing overlay: every row carries the scan whose promotion admitted it, so `scan` and `native` evidence stay distinguishable and attributable. The Pi half is not delivered: this repository holds no `integrations/pi` package, and no extension was invented in place of one.

**Tests.** A route in a committed file and a route only in the worktree: only the committed one is inventoried; a route in a comment or a string literal is not an entry point; an empty lane keeps its place with a reason, and a scoped pass's reason names the scope instead of claiming the repository; a unit with an open finding and a stale check reads `finding` while showing the stale count; a unit one check short of complete reads `unverified`; a current `inconclusive` judgement counts as evaluated and never as clean; `not_applicable` without a rationale is refused and with one is excluded from the denominator; a judgement citing one exact path covers that unit while a kind-only judgement covers none; finding attachment is exact for paths carrying `:` and `#` and refuses a mismatched ref; an empty, absolute or empty-selecting scope is refused; a non-repository is a Git failure; a refused candidate neither creates a store nor changes an existing one's bytes or journal mode; evaluated and clean-current coverage differ where a supported finding exists; a pass limited to one subsystem never records `full_scan`; a `calls` edge comes from a stored resolved call and a definition that calls nothing has none; an unresolved call site is an unknown at its definition and the kinds the store cannot decide are standing unknowns; `guarded_by` needs a declared control in the same path and never claims the condition it applies under; the inferred edges are marked inferred and refused as data flow in both renderings; forward and reverse traces reach the same pair; a reachable call cycle terminates and is summarised rather than enumerated; at the depth bound the trace is partial, names the bound and does not report a cut pair as an edge that does not exist; an edge type with no stored source is absent and named; reading the graph creates no store; a scan stops at its budget with a resumable checkpoint; a path across partitions is linked or reported as a gap; a scan never freezes an active candidate.

**Acceptance.** AC-23, AC-25 to AC-28, AC-32.

## W10 — Base promotion and cross-candidate reconciliation

**Requirements.** FR-14. Promotion is validated against the integrated tree, never by patch identity alone.

**Tasks.** Feature document: `odd/tasks/base-promotion.md`.

1. T1: resolve and classify the advance from Git ancestry alone — fast-forward, merge, or a refusal naming both commits and the parents Git reported — and refuse anything else as invalid usage before anything is written. `reviewgraph_core::parents` is the one new Git read.
2. T2: the promotion report. One row per judged check (kept with its outcome, or stale with the reason its input moved), a count of checks nobody judged, and the findings partitioned into preserved, confirmed resolutions and unverified fixes with an evidence statement for each open one.
3. T3: the pinned case. A branch that does not yet contain the new base changes nothing and the report names the commit it is missing.
4. T4: `candidate promote` with human and JSON output on the existing envelope, help text and this plan.

**Tests.** A fast-forward that moved nothing a check depends on keeps its coverage; a merge base advance reuses validated coverage; a divergent advance is refused and leaves the store byte-identical; a check whose input moved is stale and named; open findings, confirmed resolutions and unverified fixes are carried as they stand; a branch that has not incorporated the new base keeps it pinned; a merge that moved a judged input promotes no coverage; a repeat promotion writes nothing.

**Acceptance.** AC-13 to AC-16.

**Named limits.** A judgement is invalidated by the symbols and path kinds its check's record declares, so FR-14's "dependency versions, reachability and policy" are validated only where they appear in those dependencies; the store keeps no base-move history of its own, so a `base_promotions` row belongs to a later schema version; a branch whose history was rewritten so that a judged commit is no longer an ancestor of the head is not distinguished from an ordinary advance, because the derivation compares committed trees; cross-candidate evidence reuse is not part of this cut.

## Known limits carried into delivery

| Limit | Consequence | Where recorded |
| --- | --- | --- |
| Callees named with one or two characters produce no reference | Invisible callers | `crates/core` crate docs |
| Nested and locally bound definitions are not addressable | Queries on them fail; the call site appears as a gap | `odd/tasks/local-definition-coverage.md` |
| Resolved edges to local definitions are not in the symbol list | Known but not queryable | `odd/tasks/resolver-recall-measurement.md` |
| External and built-in callees are not classified | Reported as unresolved, adding noise | `odd/tasks/native-impact-foundation.md` |
