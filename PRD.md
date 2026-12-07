# ReviewGraph — Product Requirements Document

| Field | Value |
| --- | --- |
| Status | Proposed specification — implementation pending |
| Revision | 0.3.1 |
| Review protocol | Graph-Driven Review (GDR) |
| Lens framework | 5L — four core lenses plus selective Performance |
| Date | 2026-12-04 |
| Product | ReviewGraph (`reviewgraph`, `reviewgraphd`) |
| Pi package | `pi-reviewgraph` (working name) |
| Primary platform | Linux; other platforms after compatibility validation |
| Implementation | Rust core and CLI; TypeScript Pi extension |

## 1. Executive summary

ReviewGraph is a local-first, Git-native, incremental code intelligence and review engine. It maintains a versioned structural graph, review coverage, and findings across commits, worktrees, candidates, and the repository's base branch. It runs automatically in the background as developers and coding agents create commits. A developer can continue working without receiving individual review messages, then retrieve a consolidated, frozen report before opening a pull request.

The core is self-contained: embedded Rust libraries provide code intelligence and analysis without requiring separate analysis applications, AI, or Pi. Optional AI review uses Pi's native headless execution and a self-contained Pi package shipped by ReviewGraph. The package owns its agent profiles, prompts, tools, and installation lifecycle and requires no additional agent plugins or tool servers.

The review protocol is named **Graph-Driven Review (GDR)**: map the immutable code, plan scoped checks, evaluate or hunt, challenge proposed findings, persist evidence, remediate, and reconcile. The built-in **5L** framework contains Security, Correctness, Resilience, Maintainability and selectively routed Performance. Deep Scan is an explicitly budgeted baseline or delta audit of existing committed code, not a larger automatic commit review.

The product's distinguishing feature is persistent **review evidence**, rather than persistent reviewer conversations: the engine reuses applicable coverage, invalidates affected checks, accumulates findings, and promotes compatible evidence into the base graph when a candidate is merged.

## 2. Problem and objectives

Current agent-assisted review workflows frequently block implementation, re-explore the same code, repeatedly pay for unchanged context, and discard useful review evidence when a session or branch ends. Reviewing only a complete PR can also create a large late-stage feedback loop.

ReviewGraph MUST:

- Automatically capture committed changes regardless of the authoring agent or terminal.
- Review small, coherent commit deltas (target approximately 400 added plus deleted lines), without blocking normal development.
- Route semantic work only to applicable review lenses, with conservative handling of uncertainty.
- Deliver evidence-rich, deduplicated, actionable findings at the candidate boundary.
- Preserve reusable review knowledge through subsequent commits and merges.
- Work across linked Git worktrees, independent Pi sessions, and manual commits.
- Expose a native CLI and an optional Pi integration, with reproducible configuration and no mandatory external analysis services.

### Non-goals

- Proving absence of defects, security vulnerabilities, or semantic regressions.
- Implementing a complete compiler, universal whole-program taint analysis, or general-purpose scanning beyond the defined product scope.
- Automatically editing developer worktrees, rewriting history, pushing branches, or creating PRs.
- Reviewing uncommitted edits by default; replacing Git hosting or CI branch protection.
- Relying on persistent LLM sessions, third-party subagent plugins, or model compliance for scheduling and storage correctness.

### Users and workflows

Primary user: an agent-assisted developer working on feature branches and linked worktrees. Secondary users: manual developers and CI consumers. A candidate represents one coherent unit of work, not an individual Pi session. Related specification changes can reopen a candidate; unrelated work starts a new candidate.

## 3. Product architecture

```mermaid
graph TD
    G[Git hooks and ref reconciliation] --> D[ReviewGraph daemon]
    C[Native CLI] --> D
    P[Pi developer extension] --> C
    D --> I[Native code intelligence]
    I --> S[(Versioned SQLite graph)]
    D --> A[Native analysis modules]
    A --> S
    D --> R{AI review enabled?}
    R -->|No| S
    R -->|Yes| T[AST filter and semantic router]
    T --> Q[Durable review job queue]
    Q --> L[Pi headless selected lens sessions]
    L --> V[Validated results API]
    V --> H[Finding challenge when needed]
    H --> S
    D --> DS[Explicit Deep Scan planner]
    DS --> Q
    S --> B[Base graph reconciler]
    B --> S
```

| Component | Ownership and responsibilities |
| --- | --- |
| `reviewgraph` | CLI, configuration, installer, typed JSON output, hooks management and IPC client |
| `reviewgraphd` | One user-level scheduler, persistent event processing, job execution, graph mutations, recovery and provider budgets |
| Intelligence | Git-object reader, parsers, structural diff, symbol extraction, resolution, impact and test mapping |
| Graph | Structural, coverage and finding layers; candidate overlays; base reconciliation |
| Native analysis | Embeddable SAST, secrets, dependency advisories and local documentation retrieval |
| AI | Optional router and independent lens jobs; Pi execution adapter and validated result contracts |
| `pi-reviewgraph` | Developer tools, compact rules, optional TUI, managed agent profiles and private worker tools |

The daemon owns orchestration and persistent writes. Pi sessions never write SQLite directly. The CLI is the stable integration surface; IPC may use a versioned Unix socket protocol with JSON messages. No file watcher on SQLite is needed: graph updates and job creation are explicit engine operations.

## 4. Repository, candidate and revision identity

- **Repository:** canonical local Git common directory, plus persistent installation ID. Separate clones have separate databases unless a future exchange mechanism is added.
- **Base:** configurable reference, initially `refs/remotes/origin/main` when present; an explicitly selected local branch is supported. Base graph revisions are bound to exact Git trees.
- **Candidate:** stable UUID, associated with a repository, full branch ref, base revision, current committed head, review generation and lifecycle state. One active candidate per branch initially; historical candidates remain queryable.
- **Worktree:** execution context only. Discover with `git rev-parse --git-common-dir` and full symbolic ref; linked worktrees share repository state. Detached HEAD requires explicit candidate binding.
- **Pi session:** optional provenance and UI association only, never the identity of a candidate or job.
- **Commit:** immutable execution boundary. Every job binds a commit, parent/base, candidate generation, evidence fingerprint and policy version.

Store database and artifacts under the resolved common Git directory, e.g. `<git-common-dir>/reviewgraph/`. Use secure permissions, WAL, foreign keys, migrations, bounded transactions and one coordinated logical writer. The user-level daemon handles multiple repositories; do not share a live SQLite WAL database across network filesystems or separate machines.

```mermaid
graph TD
    M0[Base revision M0] --> CA[Candidate A overlay]
    M0 --> CB[Candidate B overlay]
    CA --> A1[Commit A1]
    A1 --> A2[Commit A2]
    A2 --> A3[Commit A3 and frozen report]
    A3 --> X[Merge and reconcile]
    M0 --> X
    X --> M1[Base revision M1]
    CB --> Y[Keep pinned base until branch incorporates M1]
```

Structural indexing may initially scan the base tree to resolve dependencies, but **initial AI coverage is empty** unless an explicit baseline review is requested. Candidates inherit the base revision compatible with their ancestry, then store copy-on-write deltas. Advancing the base must not silently change an existing candidate's effective code or coverage.

## 5. Git integration and incremental pipeline

### FR-01 — Event capture

Install nonblocking hooks without overwriting existing hooks or silently changing `core.hooksPath`. Support a reversible chain/dispatcher; detect conflicts and report unsupported hook layouts. Capture `post-commit`, committed-phase `reference-transaction`, `post-rewrite`, and `post-merge` as applicable. Hooks record durable events and return quickly; they do not call models. Failures must be logged and recovered by reconciliation rather than breaking normal commits by default.

The daemon reconciles configured refs at startup, on hook events and periodically. A remote PR merge is visible locally after fetch or another ref update; optional fetch polling is opt-in. Hooks cannot observe remote changes that have not been fetched. Deduplicate overlapping hook events and handle multiple commits created by one command, ref deletion, force updates, rebases, amend and branch rename. Retain necessary Git objects with managed refs or evidence snapshots until jobs complete, then garbage collect safely.

### FR-02 — Structural index

Read exact committed blobs from Git, not mutable worktrees. Compare parent and target tree (for merges, reconcile the previous tracked tree against the new integrated tree). Parse changed blobs; reuse content-addressed parse results keyed by blob, grammar and extractor version. Resolve impacted imports/references, including additions, deletions, renamed paths, changed edges and unresolved/dynamic calls. A parsed blob can be shared; cross-file resolution is revision-specific.

Tree-sitter supplies syntax, not guaranteed semantic resolution. Use confidence/provenance for edges (`exact`, `scoped`, `name_only`, `unresolved`). Include caller/callee relationships, import and type references, entrypoints, relevant configuration and test associations where available. Use bounded traversal and rank relevant symbols. A new dependency edge or newly reachable entrypoint can invalidate earlier evidence even if a function's source did not change.

### FR-03 — Review pipeline

```mermaid
graph TD
    A[Commit captured] --> B[Read immutable Git objects]
    B --> C[AST diff and structural graph delta]
    C --> E[Invalidate affected evidence]
    E --> N[Run applicable native analyzers]
    N --> X{AI enabled and candidate open?}
    X -->|No| Z[Persist native state]
    X -->|Yes| F{Proven trivial and no invalidated checks?}
    F -->|Yes| Z
    F -->|No| R[Ephemeral Pi semantic router]
    R --> T[rg_start validates plan and enqueues]
    T --> Q[Parallel lens jobs]
    Q --> W[rg_submit records terminal result]
    W --> V[Validate evidence and generation]
    V --> H{New finding hypotheses?}
    H -->|Yes| J[Independent challenge]
    H -->|No| Z
    J --> Z
```

### FR-03a — Commit-size policy and bounded review

Count added plus deleted textual lines from `git diff --numstat` against the appropriate parent. Modified lines normally count twice; this metric is deliberately conservative and is not identical to the LOC metric used in human review research. Record raw churn, reviewed semantic churn, file count and estimated input tokens separately. Do not silently exclude lockfiles, generated artifacts, migrations or binary changes; classify them explicitly and use specialized analyzers or report unsupported evidence. Pure renames with identical content can have zero churn but may still affect imports/configuration. The first commit uses the empty tree; merge reconciliation uses the tracked tree delta.

| Changed lines (default) | Commit admission | Semantic review policy |
| --- | --- | --- |
| 0–400 | `normal` | Standard routing; partition only if evidence exceeds budget |
| 401–800 | `large` | Partition into coherent review units targeting at most 400 changed lines, with shared contracts and cross-partition checks |
| >800 | `oversized` | Record the commit, index its structure, run native checks and invalidate coverage; do not automatically start AI review |

The 800-line threshold is a configurable product decision, not a scientifically established LLM limit. A 1,200-line profile may be explicitly selected by the user; the initial default remains 800. The SmartBear/Cisco human peer-review study supports keeping review batches small (roughly 200–400 LOC), but does not establish an optimal LLM commit size. Benchmark 200/400/800/1,200-line policies against real agent-reviewed commits before changing defaults.

Oversized commits remain part of the candidate and produce a coverage gap, not an ordinary code defect or pass. Report their SHA, churn, reason and recovery options at finalization. An explicit `commit review --partition` operation may authorize bounded review of an oversized commit; it does not rewrite Git history. Native analysis and graph updates continue. Partition by changed symbols and connected behavioral flows, not arbitrary line ranges; review shared interfaces and interactions between partitions. If a single indivisible flow exceeds context budget, mark incomplete and require manual review or explicit escalation. Enforce both raw-churn limits and total estimated prompt budgets (diff + graph + source + tests + analysis + docs); never silently truncate required evidence. Unsupported files, parse errors, generated code, configuration, build directives, and meaningful comments must not be silently treated as trivial. A PR-ready report must surface all unresolved oversized/incomplete coverage; later commits do not automatically erase the gap.

## 6. Routing and reviewer design

### FR-04 — Semantic router

Default AI routing: conservative deterministic triviality filter, followed by one cheap, ephemeral semantic router for each nontrivial commit or coalesced delta. No persistent router conversation per candidate. A future hybrid policy can bypass the router for proven, fully classified changes using accumulated evidence; it must be validated before becoming default.

The filter may skip ordinary comments or formatting only if language-sensitive checks show no relevant semantic/configuration/directive change and no stale mandatory evidence. A path such as `auth.js` is not by itself a reason to start Security. Unknown syntax or inadequate evidence goes to the router, not a skip.

Router input: candidate intent if provided, exact commit and parent, diff/AST change summary, compact impact graph, affected checks, applicable prior coverage, static signals and explicit unknowns. The router selects risk (`low`, `medium`, `high`), lenses, check IDs, focused symbols/flows and a short reason. Risk level is independent of lens count. It may choose zero lenses for a justified nonfunctional change.

The router MUST call `rg_start` once with its proposed plan (including an empty plan when no lens applies). The engine validates candidate/commit, review generation, known lens IDs and required invalidated checks. Static findings remain recorded regardless of routing. A model cannot suppress mandatory checks or declare coverage passed. If the router exits without submitting, times out, or returns an invalid plan, retry within budget then apply conservative routing or mark incomplete; never silently approve.

### FR-05 — Five review lenses (5L)

Risk is a routing attribute, not a lens. All five lenses share the same immutable evidence graph and may evaluate different properties of the same symbol. Performance is built in but only selected when a credible performance-sensitive change warrants it. No lens is scheduled solely because a file name matches. All agents are ephemeral and receive check-specific projections; tests are cross-cutting, not a sixth lens. The protocol name GDR and the 5L shorthand are proposed product terminology, not a standard or verified trademark.

| Lens / profile | Primary question | Default reasoning (provider-dependent) |
| --- | --- | --- |
| Security / `rg-security` | Can trust, access or data protection be violated? | high |
| Correctness / `rg-correctness` | Does the reachable behavior satisfy the expected contract and invariants? | medium/high |
| Resilience / `rg-resilience` | Does the system remain safe and recoverable under failure? | medium |
| Maintainability / `rg-maintainability` | Does the change introduce material design or maintenance costs? | low/medium |
| Performance / `rg-performance` | Does the change introduce a meaningful resource, latency or scalability regression? | medium; selective |

#### Built-in check catalog v1

Each check has a stable namespaced ID, version, applicability criteria, evidence requirements and outcome. These are initial review rubrics, not claims of complete analyzer or CWE coverage. A check can be scoped to a symbol, contract, entry-to-sink flow, failure path or architectural boundary. The router selects specific checks; reviewers may propose additional checks within their lens with supporting scope, but may not mark unassigned checks passed. The daemon records unassigned/new checks as unreviewed until evaluated.

| Lens | Check IDs (prefix with lens ID) | Required evidence / focus |
| --- | --- | --- |
| Security | `authentication`, `session_security`, `authorization`, `tenant_isolation` | Identity, entrypoints, principal/resource/action, policy and guards on every relevant path |
| Security | `sql_injection`, `command_injection`, `xss`, `ssrf`, `path_traversal`, `unsafe_deserialization`, `input_validation` | Source-to-sink trace, data transformations, control and sanitization; contextual defenses |
| Security | `secret_exposure`, `sensitive_data`, `crypto`, `security_configuration`, `dependency_risk`, `resource_abuse`, `ai_trust_boundary` | Sensitive assets, exposure points, config, versions, quotas, tool/agent boundaries where relevant |
| Correctness | `behavior_contract`, `business_invariants`, `edge_cases`, `state_transitions`, `api_compatibility`, `data_integrity`, `transaction_semantics`, `ordering_idempotency`, `regression_tests` | Intended vs observed behavior, input conditions, caller contracts, state transitions, constraints and assertions |
| Resilience | `error_propagation`, `timeout_cancellation`, `retry_backoff`, `partial_failure`, `recovery`, `concurrency_safety`, `resource_cleanup`, `observability`, `degradation`, `failure_tests` | Dependency failure and fault paths, cleanup and cancellation, bounded recovery, logs/metrics and failure assertions |
| Maintainability | `architecture_boundaries`, `coupling_cohesion`, `complexity`, `duplication`, `abstraction_fit`, `interface_clarity`, `testability`, `documentation_contract` | Module graph, existing conventions, concrete affected callers, maintenance consequences; no formatting-only or subjective noise |
| Performance | `algorithmic_complexity`, `query_efficiency`, `io_roundtrips`, `memory_allocation`, `cache_behavior`, `contention`, `hot_path`, `scaling`, `benchmark_regression` | Workload and cardinality assumptions, loops/queries, allocation, call frequency, measurements if available; no invented timings |

#### Check catalog v2 additions

These checks extend the v1 catalog above and use the same namespaced identifiers, versioning and evidence rules. They are review rubrics, not analyzer coverage claims, and each requires affirmative evidence of the defect rather than the mere presence of a code smell.

| Lens | Check ID | Question | Applies when | Required evidence | Finding requires | Invalidation dependencies |
| --- | --- | --- | --- | --- | --- | --- |
| Correctness | `test_implementation_coupling` | Do the tests assert behavior, or private structure that can change without changing behavior? | Changed or added tests, or changed code with tests bound to internal shape | Test source, the assertions in it, and the production symbols they reach | An assertion that breaks under a behavior-preserving refactor, shown against the concrete internal symbol | Test file symbols, the production symbols asserted on, their signatures |
| Correctness | `test_determinism` | Can the test produce different results across runs or environments? | Tests touching time, randomness, network, filesystem, concurrency, ordering or shared state | Test source, the uncontrolled inputs, and any seeding or isolation in place | An uncontrolled input that reaches an assertion, or an assertion on a non-deterministic order | Test file symbols, the external inputs they touch, fixtures and setup |
| Maintainability | `test_scope_cost` | Is an end-to-end test standing in for cheaper coverage with no added risk coverage? | Added or changed E2E tests, or E2E suites reached by the change | The E2E test, the cheaper existing coverage, and the risk only E2E can cover | No unique risk covered while equivalent narrower coverage exists | Test symbols, the flows the E2E exercises, the narrower suites present |
| Maintainability | `dead_code` | Is code unreachable, unused, or superseded? | Added or changed symbols, and symbols whose only caller was removed | Reachability over the impact graph, entrypoints, exports, and dynamic dispatch limits | No reachable path, no exported or registered use, and no reflection or dynamic-entry allowance | Symbol reachability, callers, exports, entrypoints, configuration references |
| Maintainability | `naming_contract` | Do names hide or contradict the intent of the entity? | Added or renamed symbols, and changed signatures | Definition, its callers, and the sibling conventions in the same module | The name states an action or contract the implementation contradicts, shown by the code path | Symbol signature, its callers, the module's existing conventions |
| Resilience | `rollback_reversibility` | Can the change be undone or rolled back safely? | Migrations, format changes, destructive writes, deploy-order-sensitive changes | The migration or write path, its inverse or absence of one, and the deployment ordering | No viable inverse and no compensating path, with the affected durable state identified | Migration symbols, schema and format versions, deployment configuration |
| Resilience | `slo_compliance` | Does the change violate a defined SLO? | An SLO is defined for the affected path and the change touches it | The SLO definition, the path it covers, and measured or derived impact | A quantifiable breach traceable to the change, not an assumed one | SLO definitions, the measured path, its instrumentation |
| Performance | `unmeasured_optimization` | Does the change claim a performance effect without evidence? | Changed hot paths, added caches, batching, or algorithm changes | The change, the workload and cardinality assumptions, and any benchmark or measurement present | A credible regression, or a claimed improvement presented as fact with no measurement and no way to verify it | Benchmark artifacts, the hot path, workload assumptions |

Absence of a benchmark is not by itself a regression, and the presence of an E2E test is not by itself a defect: each check needs the evidence named in its row. `slo_compliance` does not apply where no SLO is defined.

#### Check definition record

Every check in both catalogs is versioned with the same record, so the router, the reviewers, the daemon and the Pi package read one shape:

| Field | Purpose |
| --- | --- |
| `id`, `version`, `lens` | Stable namespaced identity and the lens that owns it |
| `purpose` | The property the check evaluates, in one sentence |
| `applies_when` | Applicability criteria the router evaluates |
| `evidence_required` | Evidence a reviewer must hold before judging |
| `finding_requires` | Conditions under which a finding may be emitted |
| `outcomes` | Rules for `passed`, `failed`, `not_applicable` and `inconclusive` |
| `invalidation` | Evidence dependencies used for incremental invalidation |

Tests are reviewed within the property they exercise; overlap is intentional only when distinct properties are at stake; e.g. retry correctness vs recovery vs retry amplification. Cross-lens duplicates share one finding identity and multiple observations rather than being emitted as separate defects.

#### Routing matrix

P = principal candidate lens; C = conditional on semantic evidence; — = not normally selected. This is guidance for `rg-router`, not an unconditional dispatch table. The triviality filter and retained coverage still apply.

| Change | SEC | COR | RES | MNT | PER |
| --- | --- | --- | --- | --- | --- |
| Authentication / authorization | P | P | C | — | — |
| Domain logic / contracts | C | P | C | — | — |
| Database migrations | C | P | P | — | C |
| Observability / logging | C | C | P | — | C |
| Error handling | C | C | P | — | — |
| Concurrency | C | P | P | — | C |
| Structural refactor | C | P | C | P | C |
| Architecture changes | C | C | C | P | C |
| Optimization / cache | C | P | C | — | P |
| New external API / dependency | P | P | C | C | C |
| Tests | C | P | C | C | C |
| Proven ordinary comment / formatting only | — | — | — | — | — |

`rg-router` receives catalog summaries, relevant previous coverage, semantic changes and the impact map. For each selected check it specifies scope and rationale, not a verdict. The daemon enforces required stale checks and validates applicable manifest versions. A new check or lens never inherits a pass from an unrelated check. Unknown reachability, uncertain contracts or unresolved references must be explicit.

### FR-06 — Independent background sessions

Every router and lens run is a fresh headless Pi process; no shared session history and no nested subagent plugin. The Rust daemon starts processes asynchronously, owns timeouts, cancellation, concurrency and retries, and builds every input. The router's `rg_start` returns immediately after durable scheduling; the router never waits for or reads lens results. The daemon runs selected lens sessions in parallel subject to configured provider and global limits.

Reviewer sessions receive complete evidence in the prompt and have exactly one domain tool, `rg_submit`, to report a structured terminal result. They have no shell, file reader/editor, MCP, code mode, arbitrary delegation or graph mutation tools. A submission is a single logical result, not a stream of independent unvalidated writes. Proposed findings are staged for validation under FR-23; `rg_submit` does not directly publish them. A tool call may cause Pi to make an additional final inference; measure this overhead. A later optional tool-free JSON-output adapter may optimize it, but is not the initial integration contract.

If a reviewer lacks evidence, it reports `insufficient_context`. The daemon may make one bounded expansion and launch a fresh session; otherwise the check remains incomplete. Do not reward speculative findings or treat lack of context as pass.

## 7. Evidence and persistent graph semantics

### FR-07 — Evidence pack

Build a shared immutable artifact per commit/delta and a small lens-specific projection. Include:

- Commit, parent, candidate, graph revision, intended behavior (when available), exact diff and affected symbol IDs.
- Relevant complete symbol bodies or sufficient surrounding snippets, ranked caller/callee paths, changed contracts and tests.
- Native analyzer findings with provenance, redacted secrets, version-specific external API evidence if locally available, and explicit gaps.
- New/stale review units, relevant open findings and concise valid coverage; omit unrelated historical conversation and duplicate code.

Initial target: router 2–6K input tokens; reviewer 4–10K; adaptive limits and chunking for larger changes. These are hypotheses, not measured guarantees. Never silently truncate a changed security-critical path. Use a stable common prefix only where provider caching supports it; do not depend on cache hits or shared conversation.

### FR-08 — Coverage units and invalidation

A review unit is a property evaluated against a symbol, multi-symbol flow or contract under one lens (e.g. `security/sql_injection` on a request-to-query flow). A lens-level pass on an entire function is too coarse. Each coverage record stores exact evidence dependencies, scope, status, reviewed SHA, analyzer/model/prompt/policy versions, confidence and limitations.

Status: `unreviewed`, `queued`, `running`, `passed`, `failed`, `not_applicable`, `stale`, `incomplete`. `not_applicable` requires a scoped rationale; an unselected lens is not automatically passed or not applicable. A pass means no finding was identified in the reviewed evidence, not a security guarantee.

Use canonical, versioned BLAKE3 fingerprints over relevant source/blob ranges, graph edges and incoming reachability, dependencies/contracts, configuration, test evidence where applicable and review policy. Reuse only when the engine establishes equivalence. Uncertain resolution or missing dependency provenance invalidates conservatively; a model's selected scope cannot alone establish completeness.

Example: a logging-only change should not repeat an unchanged SQL-injection check if the entire recorded query flow and relevant trust boundaries still match. A new caller that bypasses authentication, a changed validator, or new reachability invalidates that check even if the query itself is identical. Begin with conservative symbol/edge invalidation; finer property-specific reuse is a later optimization.

### FR-09 — Findings

Use the shared finding envelope and lens-specific evidence contracts in FR-22. Candidate findings are not automatically actionable until challenged according to FR-23. Finding lifecycle and verification state are separate.

Finding identity uses a stable internal UUID and a deduplication key based on check category, root cause, affected symbol/flow and evidence anchors, not line numbers alone. Different issues on the same symbol remain distinct. Record severity, confidence, description, causal evidence, affected files/ranges, suggestions, first/last seen SHA, review run, status and resolution history. Support cross-lens duplicates with multiple evidence sources; do not merge different root causes.

Finding lifecycle: `open`, `fix_reported`, `resolved`, `accepted`, `obsolete`, `inconclusive`, `needs_revalidation`. An agent's claim is not independent verification. A removed symbol is obsolete only with evidence that the affected path disappeared; stale results must remain historical and may require revalidation. Waivers require explicit justification and configured authorization.

Lifecycle transitions are owned by the daemon through the reconciliation protocol in FR-27. Absence of a finding in a later review is never a transition by itself: `resolved` and `obsolete` require explicit evidence recorded with the transition, and every transition keeps its history.

### FR-10 — Concurrency and persistence

Use a durable outbox/job queue. Graph mutation, invalidation and enqueue must commit atomically. Jobs carry a lease, attempt ID, immutable SHA, candidate generation and evidence hash. Deduplicate by candidate/generation/check/lens/evidence. Serialize structural updates per candidate/ref; independent candidates and lens jobs may run concurrently. Coalesce superseded queued work only when the newer job covers all outstanding checks. Accept late results as current only if the evidence and generation are still applicable; otherwise preserve history and leave affected coverage stale. Crash recovery reclaims expired leases and prevents duplicate terminal writes.

### Logical database schema

| Table | Key data |
| --- | --- |
| `repositories`, `refs` | Repository ID, common path, tracked refs and last seen SHA |
| `graph_revisions` | Revision ID, parent revision, Git tree/SHA, graph and policy version |
| `candidates`, `candidate_commits` | UUID, branch, base revision, head, generation, state, commit lineage |
| `blobs`, `symbol_versions`, `edge_versions` | Content hash, source location, stable symbol IDs, resolved edge confidence/provenance |
| `review_units`, `coverage`, `coverage_dependencies` | Lens/check/flow, evidence hash, status, dependencies and reviewed SHA |
| `findings`, `finding_occurrences`, `resolutions` | Identity, observations, severity, evidence, fix commits, verification |
| `finding_analyses`, `finding_reconciliations`, `finding_history` | Independent reviewer analysis, requested operations with their evidence, and every transition with its SHA and fingerprint |
| `evidence`, `routing_decisions` | Content-addressed artifacts, scope, policy, decision reason |
| `git_events`, `jobs`, `attempts` | Durable event IDs, leases, states, retry budgets, tokens and elapsed time |
| `candidate_overlays`, `promotion_records` | Base inheritance, sparse deltas, validated promotion provenance |
| `lens_manifests`, `check_definitions` | Versioned catalog and prompt fingerprints |
| `surface_nodes`, `surface_edges`, `surface_units` | Revision-bound entrypoints, assets, controls, paths and inventory coverage |
| `finding_hypotheses`, `verification_runs`, `verification_evidence` | Staged reports, challenge decisions, counterevidence and optional runtime evidence |
| `scan_runs`, `scan_partitions`, `scan_checkpoints` | Pinned snapshot, plan, budget, scope, progress and continuation |

SQLite is authoritative; large redacted artifacts may live in a content-addressed local directory with transactional references. Use indexed adjacency and dependency tables, recursive SQL or bounded in-memory graph traversal. No graph database or vector database is required.

## 8. Candidate lifecycle and developer workflow

### FR-11 — Lifecycle

```mermaid
stateDiagram-v2
    [*] --> Open
    Open --> Draining: finalize captures head
    Draining --> Frozen: pending work settled
    Draining --> Draining: timeout or pending work
    Frozen --> Remediating: fixes recorded
    Frozen --> Open: reopen
    Remediating --> Open: reopen
    Frozen --> Closed: close checks satisfied
    Remediating --> Closed: close checks satisfied
```

| State | Contract |
| --- | --- |
| `open` | Automatic semantic review of admitted commits; native analysis and structural indexing active |
| `draining` | Pin target SHA and generation; reconcile missed events, settle eligible jobs, report unfinished/failed work |
| `frozen` | Immutable report for target SHA; automatic semantic review suspended for this candidate |
| `remediating` | Record subsequent fix commits and resolution evidence; native analysis remains enabled; no automatic full lens reviews |
| `closed` | Explicit terminal record; historical evidence remains available for base promotion; new work creates a new candidate |

`finalize` is idempotent for the same target and waits for pending router/reviewer and mandatory verifier jobs, including jobs discovered by reconciliation, up to the configured bounded deadline. It may return `pending` with remaining jobs and a retry token, or `incomplete` with coverage gaps; it must not mark an unfinished report as ready. A commit arriving after the pinned target is recorded and shown as unreviewed drift; it must not silently change the finalized report. `reopen` increments generation, preserves applicable coverage and replays the frozen-period delta; related new specs belong to the same candidate. New unrelated specs use a new candidate. `close` is distinct from merge and checks unresolved findings, unverified resolutions, head drift, coverage gaps and policy. Advisory mode allows explicit accepted exceptions; enforced mode denies readiness when configured requirements are unmet.

### FR-12 — Remediation

The developer/orchestrator receives findings only at the explicit candidate boundary by default; the optional TUI may show counts but does not inject a model turn. Critical early alerts are opt-in. Group findings by root cause and overlapping symbols. Developer agents may fix directly or independently delegate their existing implementation workflow. ReviewGraph does not require or implement a third-party fixer/subagent plugin in v1. Independent fixes can use separate worktrees based on the latest compatible committed head; overlapping changes must be coordinated. Never amend, rebase or cherry-pick into an actively edited worktree automatically. Integrate corrective commits using normal developer-controlled Git operations. No automatic full re-review is triggered for frozen-candidate fixes.

`findings resolve` associates finding IDs with a fix SHA, explanation and evidence. Validate that the fix exists in the relevant candidate lineage. Native checks and supplied regression-test results can support verification; optional targeted semantic verification is explicit and bounded. `fix_reported` is not `resolved` unless the configured verification policy is satisfied. Record new native findings and any unrelated semantic drift even while frozen. The developer must reopen for new functional scope; finalization/close must not claim coverage for new or unverified changes. Verification failures are not an automatic infinite fix loop. Two explicit retry attempts are a suggested initial limit before escalation.

### FR-13 — Pull-request boundary

The developer profile receives a short instruction to finalize before creating or updating a delivery PR, address or explicitly disposition findings, and reopen if scope changes. The default policy is advisory, not a universal push/PR blocker. A CLI readiness check and optional CI enforcement may be enabled independently. No PR creation tool is required, and the extension never opens a PR itself. An agent ignoring instructions can bypass an advisory gate; an enforced CI policy is required for a stronger guarantee.

## 9. Base graph and synchronization

### FR-14 — Base reconciliation

When the tracked base reference advances, resolve the new tree and identify candidate evidence by ancestry, commit lineage, patch identity and affected symbol/flow fingerprints. Fast-forward and merge commits are the first supported promotion paths. Squash/rebase/cherry-pick may change SHA: `git patch-id --stable` and cumulative diff matching are discovery hints, not evidence of equivalence. Validate every promoted check against the final integrated tree, including new cross-candidate interactions, dependency versions, reachability and policy. Unknown equivalence causes invalidation, not promotion.

- Promote compatible passed/failed coverage and confirmed finding resolutions.
- Preserve existing open findings where their evidence remains applicable; carry unverified fixes as such.
- Mark changed or uncertain checks stale and schedule only necessary reconciliation work, subject to size/budget policy. For merges, reuse validated candidate coverage before calculating remaining review work.
- External commits with no known candidate are indexed and routed according to base-review policy; never invent historical coverage.
- Keep candidate base revisions pinned until their own branch actually incorporates the new base. Reconcile rebase/merge events when observed, rather than altering candidate code.
- Handle force-push/divergent base history by building a new graph revision and validating reusable evidence; preserve historical revisions for audit.

The database is local to the clone/common Git directory; a remote merge does not transport another developer's SQLite state. If evidence is unavailable locally, the engine treats the relevant delta as unreviewed. Future export/import would require provenance, redaction and trust controls; no cross-machine sync in MVP.

## 10. Native Rust implementation and dependency evaluation

Rust is selected for the native engine, CLI and daemon. TypeScript is used only for the optional Pi extension. Prefer a Cargo workspace, embedded parsers/rules and a single distributable executable (the daemon may be a subcommand or second binary from the same distribution). Git is an explicit runtime dependency for MVP. AI adds Pi, a supported provider and configured credentials; do not ship an LLM or require Node for core operation.

| Responsibility | Preferred library | Adoption decision / fallback |
| --- | --- | --- |
| CLI | [`clap`](https://crates.io/crates/clap) | Standard choice |
| Async jobs, subprocesses, IPC | [`tokio`](https://crates.io/crates/tokio) | Standard choice; bounded blocking pools for SQLite/parsing |
| Persistence | [`rusqlite`](https://crates.io/crates/rusqlite) (`bundled`) | Embedded SQLite; WAL, migrations, prepared queries |
| Git | Git CLI; [`gix`](https://crates.io/crates/gix) evaluated later | Start with Git's own semantics for refs/hooks/diffs; use argv, never shell interpolation |
| Parsing | [`tree-sitter`](https://crates.io/crates/tree-sitter) and pinned language grammars | Required; begin TypeScript/JavaScript; extend through tested adapters |
| Structural diff | [`syndiff`](https://docs.rs/syndiff/latest/syndiff/) | Spike; fallback own bounded tree/hash comparison, conservative text diff |
| Symbol graph | [`code2graph`](https://docs.rs/code2graph/latest/code2graph/) | Spike; plain-data extraction, confidence-tagged cross-file resolution; alternative embedded extractor: `cartog-languages` |
| Graph traversal | [`petgraph`](https://crates.io/crates/petgraph) | Bounded traversals over revision-specific subgraphs; SQLite authoritative |
| Structural rules | [`ast-grep-core`](https://crates.io/crates/ast-grep-core), `ast-grep-config` | Spike; small native rule catalog; do not confuse pattern matches with proven semantic defects |
| Static application security testing (SAST) | [`foxguard`](https://docs.rs/foxguard/latest/foxguard/) | Spike; evaluate embeddable API, rule license, source-in-memory/immutable snapshot and taint coverage; fallback small structural checks |
| Secret detection | [Kingfisher](https://github.com/mongodb/kingfisher), `kingfisher-scanner` if compatible | Spike; local detection only, no live credential checks; fallback embedded vetted regex/entropy rules or `secrets_scanner` |
| Dependency vulnerability scanning | [`graphy-deps`](https://docs.rs/graphy-deps/latest/graphy_deps/), [`rustsec`](https://crates.io/crates/rustsec), OSV data/API | Spike graphy-deps adapters; fallback parse supported lockfiles + OSV query/cache; container and infrastructure scanning are outside this module's initial scope |
| Version-aware dependency documentation | `lockdocs-core` (candidate; verify availability/API), local source/README extraction + FTS5/BM25 | Spike; fallback native local extractor, optional version-aware remote fetching through `reqwest` |
| HTTP | [`reqwest`](https://crates.io/crates/reqwest) | Optional outbound adapters with timeouts and explicit network policy |
| Serialization/schema | `serde`, `serde_json`, `schemars` or validated typed contracts | Versioned JSON IPC and tool contracts |
| Fingerprints | [`blake3`](https://crates.io/crates/blake3) | Versioned canonical encodings; no model-generated hashes |
| Config and observability | `toml`, `tracing`, `tracing-subscriber` | Structured redacted logs and layered config |
| Pi package | TypeScript, Pi extension API and supported schema helpers | No third-party subagent/agent-definition package |

Dependency choices marked **Spike** are candidates, not accepted dependencies or claims of full compatibility. Before adoption, test pinned versions, licenses (including bundled rules/grammars), maintenance, build reproducibility, offline behavior, memory, language accuracy, parser ABI compatibility and integration with immutable Git blobs. Keep each behind a narrow internal adapter; avoid importing an external daemon or a second authoritative graph database. The project may reuse permissively licensed source after verifying the specific files' licenses and preserving notices. Document the actual supported capabilities, language coverage, limitations and validation results for each embedded module.

### FR-15 — Native analysis modules

| Module | Trigger | Output / limitations |
| --- | --- | --- |
| SAST | Changed source and impacted relevant rules | Rule matches/taint evidence with rule IDs, before/after baseline and provenance; unsupported language reported |
| Secrets | Added/changed source, config and artifacts | Redacted findings; never send raw secrets to provider or store them in prompts/logs; no credential verification or revocation |
| Dependencies | Manifest/lockfile delta or advisory database update | Package/version/advisory, affected references when available; dependency advisory freshness visible; no silent pass if offline cache absent |
| Documentation | Relevant changed external API | Exact version when verifiable, snippets, origin and retrieval time; local source first, network opt-in, bounded token budget |
| Tests | Relevant changed tests and available test evidence | Static test associations only by default; do not automatically execute untrusted project code or infer tests passed from test source |

Each module can be disabled independently. Native analyzers consume immutable committed content or a read-only materialization controlled by the engine, never arbitrary dirty source. They report `completed`, `skipped`, `unsupported`, `failed` or `stale`; missing coverage is visible. No standalone analysis CLI is required. If an adapter cannot meet embedding/security requirements, ship the narrower native fallback rather than introducing a mandatory external executable.

## 11. CLI contract

All names below are proposed public interfaces, not commands that exist today. Human-readable output is the default; `--json` returns a stable, versioned envelope with `schema_version`, `ok`, `data`, `warnings`, `error` and request ID. Structured output goes to stdout; progress/logs go to stderr. Use `--repo <path>` and `--candidate <id>` for unambiguous targeting; default to the current Git worktree/ref, with optional `--branch <full-ref-or-name>` resolved deterministically. A detached HEAD needs explicit binding. Commands must never implicitly select another repository or another candidate.

| Command | Behavior |
| --- | --- |
| `reviewgraph init` | Register repository, configure base, initialize schema, opt-in hook installation |
| `reviewgraph hooks install\|status\|uninstall` | Manage reversible chained hooks |
| `reviewgraph daemon start\|stop\|status` | Manage user service or foreground daemon |
| `reviewgraph sync [--fetch]` | Reconcile tracked refs; fetch only when explicitly authorized |
| `reviewgraph graph status\|inspect` | Structural, base and coverage summaries; include revision and limitations |
| `reviewgraph candidate open [--branch ...] [--intent ...]` | Create/select active candidate explicitly; automatic first-commit creation also supported |
| `reviewgraph candidate status` | State, head, counts, pending/oversized/incomplete work |
| `reviewgraph candidate finalize [--timeout 120s]` | Pin target, drain, freeze and return consolidated report; repeat safely |
| `reviewgraph candidate reopen [--intent ...]` | Resume review generation and replay frozen-period changes |
| `reviewgraph candidate promote --candidate <id> --to <ref>` | Advance the tracked base along a fast-forward or a merge, keeping the coverage that still applies and marking the checks whose input moved stale; any other advance is refused and a branch that does not yet contain the new base stays pinned |
| `reviewgraph candidate close [--reason ...]` | Close after policy checks; preserve history |
| `reviewgraph commit inspect <sha>` | Churn, size class, coverage and scheduled jobs |
| `reviewgraph commit review <sha> --partition` | Explicitly schedule bounded review for oversized or uncovered commit |
| `reviewgraph findings list [--severity ...] [--status ...]` | Current relevant findings with pagination and coverage warnings |
| `reviewgraph findings inspect <id>` | Evidence, causal path and resolution history |
| `reviewgraph findings resolve <id> --commit <sha> --evidence ...` | Record proposed fix; optionally request targeted verification |
| `reviewgraph findings accept <id> --reason ...` | Authorized waiver; never aliases `resolved` |
| `reviewgraph findings verify <id> [--runtime]` | Queue independent recheck; runtime requires separately authorized isolated environment |
| `reviewgraph scan start [--ref ...] [--lenses ...] [--scope ...] [--max-tokens ...] [--mode full/delta]` | Start explicit Deep Scan against committed snapshot; security default; preflight and budget required |
| `reviewgraph scan status <id>` | Scope, map coverage, jobs, validation and budget |
| `reviewgraph scan resume <id>` | Resume pinned scan with explicit remaining/new budget; new ref requires new scan |
| `reviewgraph scan cancel <id>` | Stop new work, retain completed evidence and gaps |
| `reviewgraph scan report <id>` | Findings, coverage gaps, excluded scope and evidence |
| `reviewgraph surface status\|inspect` | Attack Surface Map and paths by revision, with coverage and findings |
| `reviewgraph lens list\|inspect` | Discover manifests, checks, versions and enabled state |
| `reviewgraph lens add <path>` | Validate and explicitly install a data-only lens package |
| `reviewgraph lens enable\|disable <id>` | Toggle a registered lens subject to policy; record gaps |
| `reviewgraph jobs status\|retry\|cancel` | Persistent queue management and audit |
| `reviewgraph analysis status\|enable\|disable` | Module-level settings |
| `reviewgraph ai setup --backend pi` | Validate/install owned Pi integration with approval |
| `reviewgraph ai enable\|disable\|status` | Toggle AI per repository; disabling stops new semantic jobs, cancel/drain policy explicit |
| `reviewgraph doctor` | Git, hooks, database, daemon, dependencies, Pi and provider compatibility diagnostics |
| `reviewgraph gc` | Safe removal of unreferenced evidence/refs after retention period |

Private worker endpoints (IPC or internal CLI) accept capability-bound `submit-plan`, `submit-result`, `submit-map`, `submit-verification` and bounded `get-evidence` operations, not arbitrary SQL or arbitrary subprocesses. Return an acknowledgement only after persistence. Recommended exit codes: 0 success, 2 invalid usage, 3 not ready/pending, 4 incomplete/policy unmet, 5 runtime/integration failure. A successful finalize command is not automatically an approved candidate: inspect the explicit report status.

## 12. Pi package specification

### FR-16 — Package and installation

`pi-reviewgraph` is an owned package with its own TypeScript extension(s), brief developer guidance, and a managed registry of role and lens profiles. It is self-contained and requires no additional agent plugins or tool servers. Namespace all tools with `rg_`, agents with `rg-`, and commands with `/rg` to avoid naming collisions with user-installed components. Do not replace user-defined agents, global rules or provider credentials.

`reviewgraph ai setup --backend pi` checks Pi's version and CLI capabilities, asks permission to install/update its package and provision model profiles, installs from a versioned local or packaged source using native `pi install` where supported, then runs a minimal headless smoke test. An installer manifest tracks owned files and supports rollback/uninstall. If Pi is missing, core works; enablement fails with a clear installation requirement. The plugin can be installed for native findings consumption without AI enabled. Configuration of providers remains under Pi/user control. Custom provider extensions may be explicitly allowlisted when required; never load all user extensions by default into workers.

Proposed package layout:

```text
integrations/pi/
  package.json
  extensions/developer.ts
  workers/router.ts
  workers/reviewer.ts
  profiles/rg-router.toml
  profiles/rg-security.toml
  profiles/rg-correctness.toml
  profiles/rg-resilience.toml
  profiles/rg-maintainability.toml
  profiles/rg-performance.toml
  profiles/rg-map.toml
  profiles/rg-hunt.toml
  profiles/rg-verify.toml
  prompts/router.md
  prompts/security.md
  prompts/correctness.md
  prompts/resilience.md
  prompts/maintainability.md
  prompts/performance.md
  prompts/map.md
  prompts/hunt.md
  prompts/verify.md
  workers/scanner.ts
  workers/verifier.ts
  lenses/                 # Built-in declarative manifests
  schemas/
```

Profiles are ReviewGraph-owned manifests, not a claim that stock Pi has a native named-agent registry. Resolve each profile to a system prompt, explicit model/provider, thinking level and tool allowlist. Worker extensions are loaded explicitly and must not be auto-loaded into normal developer sessions.

### FR-17 — Role-specific tool exposure

| Role | Allowed ReviewGraph tools | Other tools |
| --- | --- | --- |
| Developer/orchestrator | `rg_status`, `rg_findings`, `rg_inspect`, `rg_finalize`, `rg_reopen`, `rg_resolve`, `rg_close`, optional `rg_open`, `rg_deep_scan`, `rg_scan_status`, `rg_scan_report`, `rg_verify` | Normal user-configured developer tools |
| `rg-router` | `rg_start` only | None |
| Each registered lens reviewer | `rg_analysis`, `rg_related`, `rg_submit` only | None |
| Deep Scan mapper | `rg_map_submit`, bounded `rg_evidence` | None |
| Deep Scan hunter | `rg_submit`, bounded `rg_evidence` | None |
| Independent verifier | `rg_verify_submit`, bounded `rg_evidence` | None; runtime separate |

Developer tools are registered through Pi's extension API and call the Rust CLI/IPC. Private worker tools are absent from the developer session; developer tools are absent from workers. The daemon validates role and job-scoped capability, not merely tool name or prompt instructions. Never expose direct database writes, arbitrary command execution or unrestricted delegation to workers. Tool allowlisting is not an operating-system sandbox; any explicitly loaded extension remains trusted executable code.

### FR-18 — Developer tool contracts

| Tool | Inputs | Result |
| --- | --- | --- |
| `rg_open` | `branch?`, `intent?` | Candidate identity and base |
| `rg_status` | `candidate_id?`, `branch?` | Counts, state, pending, coverage gaps |
| `rg_findings` | `candidate_id?`, `branch?`, `wait?` (default true), `limit?`, `cursor?` | Consolidated current findings; if waiting, drain eligible jobs for a pinned head; read-only unless explicitly finalizing |
| `rg_inspect` | `finding_id`, `candidate_id?` | Evidence and resolution history |
| `rg_finalize` | `candidate_id?`, `branch?`, `timeout_ms?` | Wait for jobs, freeze pinned report, return findings and all gaps; preferred PR-boundary tool |
| `rg_reopen` | `candidate_id?`, `branch?`, `intent?` | Resume candidate; enqueue necessary deltas |
| `rg_resolve` | `finding_ids[]`, `fix_commit`, `evidence`, `verify?` | Resolution states; optional bounded verification |
| `rg_close` | `candidate_id?`, `branch?`, `reason?` | Close or report unmet requirements |
| `rg_deep_scan` | `ref?`, `lenses?`, `scope?`, `mode?`, `max_tokens`, `approval_token?` | Explicitly authorized background scan; returns scan ID, pinned SHA and budget |
| `rg_scan_status` | `scan_id` | Progress, coverage, jobs and remaining budget |
| `rg_scan_report` | `scan_id`, `wait?`, `cursor?` | Paginated report; bounded wait, never candidate freeze |
| `rg_verify` | `finding_id`, `runtime?`, `ref?` | Queue scoped independent validation; runtime requires separate user authorization |

The extension resolves repository and branch from Pi's session working directory when omitted. If both branch and candidate are supplied, validate they match. Cross-branch queries require explicit target. Results include candidate UUID, pinned SHA, report generation, status, findings, pending count, incomplete checks and oversized commits. Paginate large reports; never send the complete database to the model. `rg_findings` and `rg_finalize` wait for running and queued work within a bounded timeout; tool cancellation cancels only the caller's wait, not shared daemon jobs. `rg_finalize` is the normal tool before PR creation.

### Managed developer guidance (brief)

```text
Before opening or updating a delivery PR, call rg_finalize for the current candidate.
Wait for pending reviews; if the report is pending or incomplete, retry or address the reported gaps. Do not claim a clean review when coverage is incomplete.
Resolve actionable findings, record fixes with rg_resolve, and close the candidate when policy allows.
If new related requirements are added after freezing, call rg_reopen before continuing implementation.
Keep commits coherent; target 400 changed lines and avoid exceeding the configured automatic-review limit.
Deep Scan is an explicit repository audit; do not start it or runtime verification without user authorization and a budget.
```

Inject these rules only in developer sessions for enabled repositories, using the extension's supported prompt guidance API; do not rewrite unrelated `AGENTS.md`. Optional `/rg status` and `/rg settings` UI commands display lightweight state. Normal commit creation must not trigger a developer-model message or new turn.

### FR-19 — Router tool: `rg_start`

The daemon starts a router session for an admitted nontrivial commit/partition. Its only job is to choose risk, applicable lenses and focus. It invokes one namespaced tool with the following logical schema (illustrative JSON):

```json
{
  "candidate_id": "candidate-uuid",
  "commit": "full-git-sha",
  "risk": "high",
  "reviews": [
    {
      "lens": "security",
      "checks": ["security/authorization", "security/session_security"],
      "symbols": ["symbol-id-1"],
      "reason": "Session ownership contract changed"
    },
    {
      "lens": "correctness",
      "checks": ["correctness/behavior_contract"],
      "symbols": ["symbol-id-1"],
      "reason": "Refresh behavior changed"
    }
  ],
  "skipped": [{"lens": "maintainability", "reason": "No structural maintainability impact identified"}]
}
```

The trusted worker context binds repository, job, commit, candidate generation and partition. The engine validates all supplied IDs, mandatory coverage and supported scope, constructs inputs automatically from the pinned graph/evidence, then atomically enqueues jobs. Return `{accepted, job_ids, status: "queued"}` immediately. A duplicate call is idempotent. The router does not receive reviewer responses, supervise their conversations or call arbitrary subagents. If no lenses apply, submit an empty `reviews` array with justification; the engine records the routing decision separately from coverage. Scheduling is daemon-owned, not performed by the LLM or a Git hook.

### FR-20 — Reviewer tool: `rg_submit`

Each reviewer receives a lens profile, immutable evidence pack, assigned checks and existing relevant findings. It submits one structured result; the daemon derives job/commit/role from the capability and validates any redundant identifiers. Example:

```json
{
  "verdict": "findings",
  "checks": [
    {
      "id": "check-id-1",
      "status": "failed",
      "evidence_ids": ["source-fragment-7", "edge-3"],
      "reason": "Ownership is not validated before access"
    },
    {
      "id": "check-id-2",
      "status": "passed",
      "evidence_ids": ["source-fragment-9"],
      "reason": "Parameterized query on reviewed path"
    }
  ],
  "findings": [
    {
      "check_id": "check-id-1",
      "category": "authorization",
      "severity": "high",
      "confidence": "high",
      "symbol_id": "symbol-id-1",
      "path": "src/auth/session.ts",
      "line_start": 84,
      "line_end": 88,
      "title": "Missing session ownership validation",
      "evidence_ids": ["source-fragment-7", "edge-3"],
      "causal_explanation": "The caller can select a session before the ownership check.",
      "suggestion": "Validate resource ownership before the operation.",
      "security": {
        "cwe_ids": ["CWE-862"],
        "reachability": "external",
        "exploitability": "moderate",
        "blast_radius": {"level": "medium", "scope": "affected session resources"},
        "source_control": {"evidence_ids": ["source-fragment-7"]},
        "sink_decision": {"evidence_ids": ["edge-3"]},
        "missing_mitigation": {"description": "Ownership guard absent on reviewed path"},
        "path_status": "inferred",
        "preconditions": ["authenticated caller", "reachable session operation"]
      }
    }
  ],
  "limitations": []
}
```

Allowed terminal verdicts: `passed`, `findings`, `not_applicable`, `insufficient_context`; check-level statuses are scoped to assigned units. Validate schema, evidence IDs, source ranges, severity, required check completeness and verdict consistency. The tool cannot arbitrarily close findings or mutate coverage for another job. The daemon computes fingerprints, deduplicates proposed findings, enqueues required independent verification and applies validated graph mutations. Unverified hypotheses remain separate from published findings; it stores the immutable result. A submission acknowledgement lets the process exit; do not assume zero further inference in stock Pi. On malformed output, bounded retry or mark incomplete. Findings and passed checks are submitted directly to ReviewGraph, never routed through the semantic router.

### FR-21 — Native headless Pi execution

The executor uses an argument array, a controlled working directory, immutable prompt files, inherited authorized provider configuration and machine-readable stdout. An illustrative launch on a compatible Pi version (actual flags verified by `doctor` and integration tests):

```bash
pi --mode json --no-session \
  --no-extensions --extension /absolute/path/workers/router.ts \
  --no-skills --no-context-files --no-prompt-templates --no-mcp \
  --no-tools --tools rg_start \
  --model "$MODEL" --thinking low \
  --system-prompt /absolute/path/prompts/router.md \
  @/absolute/path/evidence.json \
  'Classify this commit and submit the review plan.'
```

The reviewer uses `workers/reviewer.ts`, `--tools rg_submit`, the selected lens prompt and configured model. Current Pi supports headless JSON mode, ephemeral sessions, explicit extensions and tool allowlists; flag precedence and custom provider requirements must be tested against supported versions. If a version interprets `--no-tools` differently, use its supported exact allowlist or SDK adapter; fail closed if tool inventory cannot be restricted. Do not use `--no-tools` alone while expecting submission tools to remain active. The adapter consumes JSONL, terminal events, usage and process exit status; success requires accepted durable submission, not just a zero exit code. Background execution is owned by Rust/Tokio, not a Pi background flag. Use per-job capability tokens over local IPC; do not place tokens into model prompts. Strip unnecessary environment variables; disable unrelated extensions/skills/context. Never expose raw secrets in evidence. No persistent agent conversations are required.

```mermaid
sequenceDiagram
    participant Dev as Pi developer
    participant Git as Git hooks
    participant RG as ReviewGraph daemon
    participant Router as Pi rg-router
    participant Lens as Pi lens sessions
    Dev->>Git: Commit A
    Git->>RG: Durable event
    RG->>RG: Index, native analysis, size filter
    RG->>Router: Spawn with A evidence
    Router->>RG: rg_start(candidate,A,lenses)
    RG-->>Router: Queued; router exits
    par Parallel reviewers
        RG->>Lens: Spawn selected sessions with evidence
        Lens->>RG: rg_submit(checks,findings)
    and Continued development
        Dev->>Git: Commit B and C
        Git->>RG: Durable events
    end
    Dev->>RG: rg_finalize before PR
    RG->>RG: Pin head, drain reviews and verification, freeze
    RG-->>Dev: Consolidated findings and coverage gaps
    Dev->>Git: Corrective commits
    Dev->>RG: rg_resolve and rg_close
```

## 12A. GDR evidence, verification, Deep Scan and extension registry

### FR-22 — Evidence contracts for findings (all lenses)

A finding is a falsifiable claim about a pinned revision. It MUST describe the triggering condition, the relevant expected property, the observed or inferred behavior, the causal chain, the consequence, and the proposed mitigation. The common envelope contains `finding_id` (engine-issued), `lens_id`, `check_id`, `origin` (`commit`, `baseline_scan`, `delta_scan`, `native`), `introduced_by` (nullable; never infer attribution just from discovery), `commit`, `graph_revision`, `evidence_hash`, `severity`, `confidence`, `title`, `location`, `affected_symbols`, `evidence_ids`, `causal_explanation`, `assumptions`, `limitations`, `suggestion`, `verification_status`, and the lens-specific payload. Locations use blob-bound path and line ranges. A finding can include multiple observations from different lenses.

All findings carry a blast radius with `level: low|medium|high|unknown`, affected assets/components/contracts/users where known, downstream symbol IDs, boundaries crossed, and rationale. Low = localized operation with bounded consequences; medium = several connected components or a materially affected subset of users/data; high = broad cross-component, privilege, tenant, persistent data or system-wide impact. Unknown is not low. Count of callers alone is not impact. Severity (`info|low|medium|high|critical`) expresses consequence and realistic conditions, while confidence (`low|medium|high|unknown`) expresses support for the claim. These dimensions are separate and do not automatically imply one another.

#### Security finding payload

GDR security findings MUST provide a trace from a source or security-relevant control to a sensitive sink or decision, identify the missing or ineffective mitigation, and assess reachability, exploitability and blast radius. Independent verification challenges the causal claim before publication.

| Field | Contract |
| --- | --- |
| `category`, `cwe_ids` | Weakness class and applicable MITRE CWE IDs; use null/empty with rationale if mapping is not established. CWE-862 for missing authorization, CWE-89 for SQL injection. Do not invent CVEs or CWE mappings. |
| `reachability` | `external`, `internal`, `local`, `unreachable`, `unknown`; classify by supported entry context, not file type. Use `unknown` when a path cannot be resolved; reserve `unreachable` for a justified negative conclusion within stated scope. Record authenticated/unauthenticated/privileged prerequisites separately. Internal does not mean safe. |
| `exploitability` | `trivial`, `moderate`, `difficult`, `theoretical`, `unknown`, `not_applicable`; justify required access, preconditions, controllability and defenses. These are GDR-specific states, not a CVSS score. Rejected/unreachable hypotheses cannot become published exploitable findings. |
| `source_control` | Origin of attacker-controlled data or security-relevant decision inputs, actor/trust level, source location and evidence. |
| `sink_decision` | Sensitive operation, state transition, authorization decision, output or resource affected, with evidence. |
| `missing_mitigation` | Absent, ineffective or bypassed control and the reason it does not protect the relevant path; not merely the absence of a familiar pattern. |
| `reachability_path` | Ordered node/edge IDs, with location, step role, data/control transformation and confidence at each hop; unresolved hops explicit. |
| `safeguards` | Observed guards/sanitizers/constraints, location and applicability, evidence supporting or refuting their effectiveness. |
| `preconditions`, `impact`, `blast_radius` | Preconditions required for the issue, consequence to confidentiality/integrity/availability or domain assets and bounded impact scope. |
| `validation` | Independent reasoning result; optional reproducible runtime evidence, with limitations. Static verification never implies demonstrated runtime exploitation. |

Example (synthetic, no actual repository claim): `GET /sessions/{id}` → request handler → session service → repository read. Source/control is the caller-selected session identifier; sink/decision is access to a session record; missing mitigation is an ownership check on the reachable path. A verifier must inspect global middleware, resource-scoped queries, role restrictions and downstream controls before confirming CWE-862. A database filter or policy already enforcing ownership can invalidate the hypothesis. A static call graph alone does not establish attacker control, feasible execution, missing defense or exposure. Parameterized SQL prevents one injection class, not authorization failures.

#### Non-security finding payloads and graph connections

Use the same causal envelope for every lens, without forcing security-only concepts such as CWE or exploitability onto quality defects.

| Lens | Required specific fields | Graph path to attach | Challenge before publication |
| --- | --- | --- | --- |
| Correctness | `expected_behavior`, `actual_behavior`, `trigger`, `violated_invariant`, `contract_source`, `test_evidence` | Caller/input → branch or state transition → incorrect output/state → affected consumer | Is the input valid, branch feasible, expectation actually required, and is a downstream constraint already correcting it? |
| Resilience | `failure_mode`, `trigger`, `propagation`, `recovery_expected`, `recovery_actual`, `resource_or_service`, `fault_test_evidence` | Fault source → handling/retry/cancellation → failed recovery or resource leak → impacted component | Is the failure feasible, already recovered upstream/downstream, or deliberately propagated? Are timeouts/cleanup/limits configured elsewhere? |
| Maintainability | `violated_boundary_or_convention`, `design_evidence`, `change_cost`, `affected_consumers`, `alternative`, `tradeoffs` | Changed module → dependency/interface → violated boundary or avoidable coupling → affected maintenance scope | Is the rule documented or the cost concrete? Is complexity justified by an actual constraint? Avoid subjective naming/style and speculative future requirements. |
| Performance | `workload`, `hot_path_evidence`, `resource`, `baseline`, `expected_regression`, `measurement_status`, `benchmark_evidence` | Request/workload → repeated operation or allocation → expensive resource → affected consumer | Is the path hot, workload realistic, cost amortized, cached or bounded? No invented measurements. Static complexity estimates are not benchmark results. |

A check records counterevidence as well as supporting evidence. A correctness test, fault-injection test or benchmark can corroborate a finding, but an absent test alone does not prove a defect. Only report missing tests when a concrete changed property or documented requirement is not adequately exercised. A cross-lens issue such as unbounded retries may have resilience, performance and security (resource abuse) observations; correlate a shared root cause rather than double counting.

### FR-23 — Independent challenge and optional runtime verification

GDR requires an independent verifier to reexamine evidence, check actual reachability, overlooked safeguards and feasible triggering conditions, and reject unsupported hypotheses. This cross-lens challenge phase is scoped to proposed findings rather than repeating a full review for each commit. Runtime verification is a separate optional capability.

```mermaid
flowchart TD
    A[Reviewer or hunter] --> B[Staged hypotheses]
    B --> C[Schema and evidence validation]
    C --> D[Deduplicate and group by path or root cause]
    D --> E[Independent verifier]
    E --> F{Evidence supports claim?}
    F -->|Yes| G[Publish static-verified finding]
    F -->|No| H[Reject and retain counterevidence]
    F -->|Unclear| I[Inconclusive and coverage gap]
    G --> J{Runtime authorized and feasible?}
    J -->|Yes| K[Isolated regression test]
    J -->|No| L[Keep static evidence]
    K --> M[Runtime confirmed or inconclusive or refuted]
```

The daemon stages AI findings, validates source ranges, evidence IDs, check scope, roles and revision, and groups duplicates before scheduling `rg-verify`. Independent challenge is the default for all newly proposed AI findings, not for every passed check; batches of up to five closely related hypotheses are an initial configurable target, never mixed across snapshots. Native analyzer findings retain their own provenance; they may be challenged explicitly and cannot be erased silently by an LLM. Verifier sees the hypothesis and actual source/graph evidence, not the reviewer's private reasoning or conversation. It must look for counterexamples, alternate paths, existing guards, documented behavior, unrealistic preconditions and test-only/unreachable code. Optional one bounded evidence expansion is permitted; no open-ended exploration in ordinary commit reviews. If evidence is missing, return inconclusive. An independent fresh session is required; using a different model is optional and does not guarantee independence of errors.

While verification is pending, the associated check remains incomplete or pending; only supported terminal evidence can set a current pass or fail. `verification_status` is separate from finding lifecycle: `proposed`, `pending`, `static_verified`, `rejected`, `inconclusive`, `runtime_confirmed`, `runtime_refuted`. Store verifier rationale, evidence IDs, checks attempted, limitations, model and prompt version, and any runtime artifact. `runtime_refuted` is scoped to the tested claim/environment; a failed reproduction alone does not prove absence of a defect. A rejected hypothesis must cite decisive counterevidence; rejection does not automatically pass all associated checks. Inconclusive hypotheses appear in a clearly labeled triage section and coverage gaps, not as confirmed findings. At finalization wait for mandatory verification jobs as well as review jobs; timeout/budget exhaustion yields incomplete, never a false clean report.

`rg_verify_submit` accepts a capability-bound `hypothesis_id` or authorized batch, decision (`confirmed`, `rejected`, `inconclusive`), source/guard/path evidence IDs, preconditions, counterevidence and rationale. Only the daemon translates decisions to graph state. A verifier cannot mutate a foreign hypothesis, declare unrelated coverage passed, or overwrite newer evidence. An accepted submission is durable and idempotent.

Runtime validation is **not required for normal reviews or baseline scans**. It is an optional later-stage feature for authorized repositories with a prepared disposable environment. The verifier can propose a regression test specification; the user or configured policy must approve execution. Do not execute generated shell commands directly from model output. A dedicated executor runs approved test commands via argument arrays in an isolated copy of the pinned revision, with synthetic fixtures, read-only source or disposable writable copy, no production credentials, no access to host/home/SSH/daemon socket, no network by default, time/memory/process/output limits, and cleanup. Local service-to-service tests may use an isolated internal network with no external egress. A worktree or Pi tool allowlist alone is not a sandbox. If the environment cannot be safely provisioned or dependencies unavailable offline, report unsupported/inconclusive; never fall back to the live system. Actual test execution is opt-in and requires a tested OS isolation backend (e.g. Linux namespace/container adapter, explicitly provisioned; not a mandatory core dependency). No autonomous live exploitation, remote targets, data exfiltration, persistence, destructive testing or arbitrary Bash in reviewers/hunters. Existing tests may be run by the developer separately and supplied as evidence with provenance. A successful test command is not sufficient: verify the intended assertion, fixture, request path and relevant result. Runtime artifacts must be redacted.

### FR-24 — Attack Surface Map (ASM)

Organize the map into five presentation lanes: Entry points, Trust boundaries, Access controls, Sinks, and Security configuration, grouped by subsystem. Assets can be connected supporting nodes. Record inventory provenance (`reviewed_changes`, `repository_mapping`, `full_scan`, `partial_scan`) so users cannot confuse 100% of a known subset with repository-wide coverage.

The ASM is a security projection of the versioned structural, coverage and finding graphs, not a second independent database. Build a structural inventory deterministically where possible and enrich it with evidence-backed mapper annotations. It tracks the scope that was actually discovered and evaluated. Security annotations carry provenance (`native`, `mapper`, `reviewer`, `user`), confidence, evidence dependencies and revision; the daemon must never treat an inferred edge as an exact data-flow fact.

| Node type | Examples |
| --- | --- |
| Entry point | HTTP routes, RPC/MCP tools, CLI input, queue handlers, webhooks, scheduled jobs, file/config inputs |
| Trust boundary | Anonymous/authenticated, service-to-service, tenant, process, filesystem, plugin/tool boundary |
| Control | Authentication, authorization, validation, sanitization, resource limits, encryption, policy checks |
| Sink / decision | Query, file read/write, external request, command execution, privileged operation, disclosure, state update |
| Asset / configuration | Sensitive data, secret reference (never raw value), session, policy/config flag, dependency or security setting |

Edges include `calls`, `may_flow_to`, `crosses_boundary`, `guarded_by`, `reads`, `writes`, `depends_on`, `exposes`, `checked_by`, `has_finding`. A control edge requires evidence of where and under what conditions it applies. Include route registration, middleware and configuration in incoming reachability. Model both forward entry-to-sink tracing and reverse sink-to-entry analysis. Record unresolved calls, reflection, generated code, dynamic dispatch and external service contracts as explicit unknowns. Use bounded traversal, cycle detection, and summarized strongly connected components; do not claim exhaustive path enumeration.

```mermaid
flowchart TD
    E[Entry point] --> T[Trust boundary]
    T --> G[Observed access control]
    G --> S[Sensitive sink or decision]
    S --> A[Asset]
    E -. alternative inferred path .-> S
    S --> U[Authorization review unit]
    U --> F[Finding or valid coverage]
```

Coverage is tracked per applicable `(surface unit, check, evidence fingerprint, lens version)` rather than per file. The surface UI derives four primary labels: `verified` (all required scoped checks currently completed, with no unresolved finding; a limited evidence assertion), `unverified` (unknown, pending, incomplete, not yet assessed), `stale` (previously reviewed evidence invalidated), and `finding` (currently supported open finding). These are projections, not substitutes for detailed check state. A node can have both a finding and stale/unverified checks; show badges/counts independently, not hide gaps behind a finding. Display precedence finding > stale > unverified > verified for one-color summaries. Rejected hypotheses and accepted risks do not magically verify a node. Show excluded scope separately; percentages use discovered in-scope review units as denominator and distinguish unknown inventory completeness. `not_applicable` requires rationale and is excluded from applicable-unit coverage, not counted as passed. Static-verified findings count as evaluated but not clean. Report evaluated coverage and clean-current coverage separately.

When a candidate or base tree changes, recompute affected structural and ASM relations, invalidate checks tied to changed guards/entrypoints/sinks/config/edges, and preserve valid unchanged evidence. A new external entry path invalidates existing reachability checks even if the sink source is unchanged. Finding status stays historical until revalidated. Maps and evidence from scans are revision-bound and enter base/candidate overlays through the same reconciliation algorithm as commit reviews.

### FR-25 — Deep Scan: repository baseline and delta audits

Deep Scan is an explicit separate mode to investigate existing committed code, including issues predating adoption. Security is the default lens. Other 5L lenses can be selected for a repository quality audit, using the same inventory/planner/verification architecture with lens-specific scope; they are not automatically part of the red-team scan. Initial release supports Security Deep Scan first. An AI-disabled installation can build and inspect a native surface inventory and run static analysis; semantic Deep Scan requires AI setup and an explicit budget. No automatic whole-repository model sweep on installation.

```mermaid
flowchart TD
    A[Explicit Deep Scan request] --> B[Pin ref and scan budget]
    B --> C[Native structural inventory and ASM seed]
    C --> D[Parallel mapper tasks]
    D --> E[Daemon merges map and plans bounded paths]
    E --> F[Parallel adversarial hunters]
    F --> G[Independent challenge]
    G --> H[Persist coverage and findings]
    H --> I[Report and checkpoint]
    I --> J[Future delta scan]
    J --> E
```

**Map → Hunt → Verify → Persist** is the scan protocol within GDR. Fixes stay in the normal candidate workflow. Developer tool requests must obtain explicit authorization through a trusted user-facing approval or preconfigured policy; a model-supplied boolean is not authorization. A scan ID is independent of a development candidate and pins an exact committed tree, lens/rule versions, scope and budget. Default ref is configured base; explicit branch/commit is supported. If the base advances while scanning, results are historical until compatible evidence is promoted; no direct overwrite of current coverage. Deep Scan does not automatically freeze an active candidate and does not block normal commits. Report origin as baseline/delta and introduced commit as unknown unless established; surface inherited existing findings separately from new regressions. Existing findings outside the active candidate are backlog by default, not silently imposed on a feature PR; policy may elevate relevant critical inherited issues.

#### Fleet and task planning

| Role | Purpose | Input / permissions |
| --- | --- | --- |
| `rg-map` | Identify entrypoints, assets, trust boundaries, security controls and unresolved relations in assigned modules | Bounded structural inventory, local source and config evidence; `rg_evidence`, `rg_map_submit` |
| `rg-hunt` | Defensive adversarial reasoning, challenge assumptions and search for plausible weakness hypotheses | Assigned entry-to-sink paths, controls, relevant code and checks; `rg_evidence`, `rg_submit` |
| `rg-verify` | Independently challenge hypotheses and optionally propose local regression tests | Hypotheses, primary code and counterevidence; `rg_evidence`, `rg_verify_submit` |
| Native planner/scheduler | Build tasks, partition, deduplicate, budget and merge results | Rust-owned; no AI orchestration required |

A hunt profile is an additional role, not a sixth normal review lens. Instantiate it with the Security rubric and explicit focus (access control/authentication, injection, sensitive data, configuration/trust boundaries, business logic abuse, resource abuse). Hunters reason like attackers to discover defects in the authorized snapshot; they do not attack running systems. For non-security quality scans, reuse normal lens profiles or a scoped audit variant. The mapper proposes annotations; only the engine validates and commits graph edges. `rg_map_submit` accepts scoped nodes/edges/check candidates with evidence IDs, confidence and gaps. `rg_evidence` returns bounded immutable snippets/adjacency/config/tests from the pinned tree via engine-issued IDs, with limits on requests, bytes and depth; no arbitrary paths, shell, write access, remote retrieval, session delegation or mutable filesystem. Normal commit reviewers keep the original single-submit-tool contract.

Partition by connected security-relevant components and flows, not arbitrary 400-line file chunks. The planner inventories entrypoints and sinks first; group shared middleware and guards, create tasks per trust boundary and entry-to-sink corridor, and prioritize high-impact assets and paths with unresolved controls. Use connected subgraphs or module clusters, strongly connected components for cycles, overlapping shared interface evidence, and separate cross-partition connector tasks. Assign one canonical owner to each review unit and deduplicate by property/path/evidence. Long paths are summarized with exact evidence anchors; fetch relevant source lazily via `rg_evidence`. A partition's local pass cannot imply the safety of an unreviewed cross-partition path. The daemon tracks unassigned entries, unresolved edges, omitted files and unsupported constructs. Run a second reconciliation pass for newly discovered links, limited by budget. Never silently split an indivisible security path and mark it verified.

Initial context targets: 10K input tokens per scan task, 16K hard cap, measured including instructions and all evidence; at most two concurrent scan workers by default under the global provider limit, with configurable bounded evidence retrieval. These are provisional settings. Unlike commit review, Deep Scan does not apply the 800-line commit gate; it partitions a large existing tree into coherent units. User specifies total token/cost budget, optional scope, concurrency and duration; estimate before launch, account for mapper/hunter/verifier usage and stop scheduling when remaining budget is insufficient. A partial scan is resumable on the pinned tree; a new tree uses a delta scan/reconciliation. Keep commit review higher priority than discretionary scan work so finalization is not starved.

A full scan initializes the baseline inventory and attempts all selected in-scope checks within budget; a delta scan targets added/changed files plus stale/unverified units and affected paths. Delta can also be triggered explicitly when rule/prompt versions or security configuration change. Optional scheduled/coverage-triggered scans are later opt-in, with user-set budget, not default. A baseline is not complete simply because all started jobs finished. Return counts of planned/completed/incomplete tasks, current evaluated/clean coverage, inventory uncertainty, findings by severity and verification, exclusions, unknowns, cost, elapsed time and checkpoint. Expose report and surface inspection in CLI and Pi. No cross-repository scan in first release; unresolved external contracts remain explicit gaps.

### FR-26 — Extensible lens registry (CLI and Pi)

Store built-in and custom lenses in one data-only registry owned by the Rust engine. Pi does not need new TypeScript code or a new tool per lens: it loads the same generic reviewer worker, resolves the selected manifest and injects the prompt and evidence projection. A custom lens can be installed, inspected, enabled/disabled and versioned independently of Pi; AI execution requires enabled backend. Built-ins cannot be overwritten implicitly. Custom IDs use a namespace such as `acme/accessibility`; check IDs are namespaced by lens. Registry modifications require explicit user approval; repository-supplied manifests are untrusted and not auto-activated.

Example manifest (proposed schema, not executable plugin code):

```toml
schema_version = 1
id = "acme/accessibility"
version = "1.0.0"
name = "Accessibility"
description = "Review observable accessibility regressions in UI changes"
prompt = "prompt.md"
selection = "selective"
modes = ["commit", "deep_scan"]
evidence = ["diff", "symbols", "callers", "tests", "ui_contracts"]
thinking = "medium"
[[checks]]
id = "keyboard_navigation"
description = "Keyboard reachability and focus behavior"
required_evidence = ["component_source", "interaction_contract"]
```

A manifest declares stable ID, version, compatible schema, description, check definitions, applicability guidance, evidence selectors from an allowlisted vocabulary, prompt, optional provider/model/effort overrides and supported modes. Validate schema, namespace uniqueness, path containment, sizes and supported capabilities; reject executable code, arbitrary commands, remote imports and tool permissions. The registry supplies summaries to the router, full rubric only to selected reviewers, and a typed common finding envelope with constrained extension fields. Changes in prompt/check/policy/evidence selectors invalidate dependent coverage; disabling a lens retains history and reports disabled/unreviewed coverage, not pass. Custom lenses may not weaken mandatory built-in controls. Preserve old manifest versions for reproducibility. Test a data-only custom lens end-to-end without rebuilding the Rust binary or installing another Pi plugin. Native analyzer extensions and arbitrary tool-bearing plugins are outside v1 scope.

### FR-27 — Unbiased incremental finding reconciliation

A reviewer first judges the change on its own evidence, and only then compares its conclusions with the findings already recorded for related scope. Reviewing with the historical findings in view invites confirmation bias: a prior finding anchors the analysis, and a prior resolution discourages looking again. The engine enforces the order instead of trusting a prompt to follow it.

Ordering is mechanical and observable:

1. The reviewer inspects the change and records its independent analysis through `rg_analysis`, naming the checks it evaluated, their outcomes and its own findings with evidence. The daemon persists that analysis and only then unlocks history for this job.
2. The reviewer calls `rg_related` and receives only the findings whose scope intersects this commit: changed and impacted symbols, related functions, classes and components, relevant direct and indirect dependencies, data and execution flows, and related features where a real evidence relationship exists. The complete candidate history is never sent, and the selection is computed by the engine from the graph, not chosen by the model.
3. The reviewer compares both and proposes operations on existing findings through `rg_submit`, alongside any new ones.
4. The daemon validates each proposal, applies the ones that hold, and keeps the rest with their reason.

When no related finding exists, step 2 returns an empty set and reconciliation is skipped; the analysis still stands as recorded.

| Operation | Meaning | Requires |
| --- | --- | --- |
| `create` | Record a finding not represented by any related finding | Evidence and a deduplication key that matches nothing already open |
| `retain` | Keep an existing finding without duplicating it | The condition still present in current code |
| `enrich` | Add evidence, detail, affected symbols, scope or impact to an existing finding | New evidence not already attached |
| `resolve` | Close a finding because current code corrects the problem | Explicit correction evidence at the pinned SHA |
| `obsolete` | Close a finding because the affected behavior no longer exists or no longer applies | Evidence that the path disappeared, not merely absence of the call |
| `reopen` | Reactivate a resolved finding whose problem has returned | Evidence of the returned condition |
| `inconclusive` | Keep the finding pending because evidence is insufficient | What is missing and what would resolve it |

Rules the engine enforces:

- Reconciliation happens inside the reviewer's own ephemeral session, reusing the context it already built; no second session is launched to compare.
- Historical findings stay inaccessible until the analysis is recorded. A query before that point fails and is recorded as a protocol violation.
- Absence of a finding in a later review is never a resolution. `resolved` and `obsolete` require explicit evidence attached to the transition.
- A `resolve` moves the finding to `resolved` and its corresponding check to `passed` only when the evidence is sufficient; otherwise the check stays incomplete.
- Corrections a development worker made without ever seeing the findings are found by the reviewer reading current code, which is exactly what the ordering protects.
- Every operation is validated against the pinned commit SHA and the evidence fingerprint, so a delayed reviewer result cannot overwrite a newer reconciliation. Stale results are retained as history and never applied.
- The daemon owns validation and persistence; reviewers never write the database. A proposed operation is a request, not a mutation.
- New findings and resolutions that need it pass through the independent challenge in FR-23 before they are published.
- The protocol applies to the five built-in lenses, to custom lenses from FR-26 and to Deep Scan hunters in FR-25.
- At finalization the orchestrator receives the findings that remain pending plus a summary of the findings resolved automatically, with their evidence.

### FR-28 — Check catalog v2 and its lifecycle

The v2 additions in FR-05 and every check in the v1 catalog are defined by the same record: identity and lens, purpose, applicability, required evidence, conditions for emitting a finding, rules for each outcome, and the evidence dependencies used for invalidation. Router selection reads `applies_when`; reviewers read `evidence_required` and `finding_requires`; invalidation reads `invalidation` only.

Rules:

- A check never passes by inheritance. A new or changed check starts unreviewed until evaluated at the current revision.
- `not_applicable` and `inconclusive` are distinct outcomes; neither is a pass, and both stay visible in coverage.
- Catalog changes carry a version; installing or editing a check invalidates only the coverage units that depend on it.
- Prompts, lens manifests and router guidance derive from the catalog record, so a check cannot drift between what the router selects and what the reviewer is asked to judge.
- No check may emit a finding from style preference, from the mere presence of a pattern, or from a metric without the evidence its row names.

## 13. Configuration defaults

Illustrative TOML; configuration is layered (global, repository, explicit CLI overrides), versioned and validated. Do not store provider secrets here.

```toml
schema_version = 1
[repository]
base_ref = "refs/remotes/origin/main"
[git]
auto_candidates = true
reconcile_on_start = true
fetch_periodic = false
[review]
commit_target_lines = 400
commit_auto_max_lines = 800
large_commit_policy = "partition"
oversized_policy = "record_and_skip_ai"
partition_target_lines = 400
router_input_target_tokens = 6000
reviewer_input_target_tokens = 10000
reviewer_input_max_tokens = 16000
finalize_timeout_seconds = 120
[analysis.sast]
enabled = true
[analysis.secrets]
enabled = true
remote_validation = false
[analysis.dependencies]
enabled = true
network = false
[analysis.documentation]
enabled = true
network = false
[ai]
enabled = false
backend = "pi"
max_concurrency = 4
max_router_concurrency = 2
max_retries = 1
job_timeout_seconds = 180
context_expansions = 1
[ai.router]
strategy = "semantic_after_trivial_filter"
thinking = "low"
[ai.reviewers.security]
thinking = "high"
[ai.reviewers.correctness]
thinking = "medium"
[ai.reviewers.resilience]
thinking = "medium"
[ai.reviewers.maintainability]
thinking = "low"
[ai.reviewers.performance]
thinking = "medium"
selection = "selective"
[verification]
mode = "independent_for_findings"
batch_max_findings = 5
context_expansions = 1
runtime_enabled = false
[scan]
mode = "manual"
default_lenses = ["security"]
max_concurrency = 2
partition_input_target_tokens = 10000
partition_input_max_tokens = 16000
require_explicit_budget = true
[scan.runtime]
enabled = false
network = false
[lenses]
allow_custom = true
[policy]
mode = "advisory"
early_critical_notifications = false
require_verified_high_findings = true
```

Model/provider assignments are required for AI enablement; thinking values are validated against model capabilities. Per-provider rate limits and optional candidate token/cost budgets are configurable. Exhaustion is a visible incomplete state. Global concurrency includes router and reviewer processes; avoid starvation between repositories and prioritize mandatory/high-risk checks. AI disabled does not mean passed. Enabling AI offers explicit backfill of outstanding coverage rather than unexpectedly spending on full history.

## 14. Non-functional requirements

| ID | Requirement | Initial acceptance target (to validate) |
| --- | --- | --- |
| NFR-01 | Nonblocking commit hooks | p95 added hook latency <100 ms on local SSD under normal conditions; no network/model call |
| NFR-02 | Responsiveness | CLI status p95 <250 ms against a warm local daemon on reference fixture |
| NFR-03 | Bounded resources | Configurable worker counts, memory and prompt budgets; no unbounded graph traversal or log growth |
| NFR-04 | Durability | No lost durable job after simulated crash; recover missed Git events on sync; no duplicate terminal application |
| NFR-05 | Correctness | All evidence tied to exact tree/revision; stale results cannot mark current checks passed |
| NFR-06 | Privacy | Core offline-capable; explicit network opt-in for advisory/docs fetch; AI enablement clearly discloses source transmission to selected provider |
| NFR-07 | Security | Private socket and file permissions, scoped job capabilities, redacted findings, strict schemas, no automatic execution of repo code |
| NFR-08 | Reproducibility | Locked dependencies, pinned grammar/rule versions, deterministic structural fingerprints, versioned policies |
| NFR-09 | Portability | Linux-first (including linked worktrees); macOS/Windows support only after hook/IPC/packaging validation |
| NFR-10 | Observability | Per-candidate token usage, cached input if reported, output/reasoning, job latency, routing reasons, reused/stale checks and gaps |

Treat repo contents, comments, docs and diffs as untrusted evidence, not instructions. Worker prompts explicitly prohibit following embedded instructions. Redact sensitive data before building any AI-bound artifact, including raw diff context; if redaction cannot be made safe, block that submission and report a gap. No telemetry by default. Avoid automatic installation or configuration changes without consent. Threat model includes malicious repository content and unreliable model outputs; same-user arbitrary code execution is outside the protection offered by a Pi tool allowlist alone.

## 15. Success metrics and validation plan

Establish a labeled fixture corpus of real or reproducible commits (ordinary comments in auth, removed auth guards, new caller bypass, changed lockfile, retry changes, overlapping fixes, large commits, merge interactions, squash/rebase). Measure against full five-lens baseline, semantic router and deterministic-only alternatives. Report defect recall, precision/actionability, missed applicable lenses, false coverage reuse, input/output/reasoning tokens, cache hit rate, review and finalization latency, oversized frequency, queue backlog and native resource usage. Use ground-truth labeled defects and human adjudication; five-lens output is a comparison baseline, not ground truth.

Proposed launch goals: zero false promotion in deterministic fixtures; zero silently skipped required jobs; lower median token use than five-lens baseline without materially reducing labeled high-severity recall. Do not publish percentage savings until measured. Test 200/400/800/1,200-line limits and complete-context token budgets independently. Audit a configurable sample of routing decisions against additional lenses only when explicitly enabled and budgeted.

Deep Scan validation uses intentionally vulnerable and patched fixtures (including unreachable branches and protected flows), known labeled vulnerabilities on pinned snapshots without revealing fixes to reviewers, and synthetic non-security defects. Compare raw hypotheses vs verified findings, false positive rejection, retained true positives, unknown/gap rates, attack surface inventory recall, inter-partition path completeness, runtime reproducibility, verifier cost and scan resumability. Measure Performance against benchmarks where available. Use separate budgets and quality metrics for commit reviews and Deep Scan; No external benchmark substitutes for validating this implementation.

## 16. Acceptance criteria

| ID | Scenario | Required result |
| --- | --- | --- |
| AC-01 | Install core without Pi or external scanners | Index, native checks, candidates and CLI work; AI remains disabled |
| AC-02 | Commit A, B, C from Pi or terminal | Correct branch candidate, immutable evidence, no blocked developer loop |
| AC-03 | Two linked worktrees and two sessions | Shared repository database, distinct branch candidates, no session-dependent attribution |
| AC-04 | Ordinary comment-only `auth.js` edit | Skip only if safely classified; retain valid coverage; no automatic Security from path alone |
| AC-05 | Remove auth guard or add external caller | Applicable Security/Correctness scope selected or mandatory fallback; affected prior checks invalidated |
| AC-06 | 400, 401, 800 and 801 changed lines | Correct size classification; 401–800 partition; 801 oversized recorded, no auto AI; final report shows gap |
| AC-07 | Large diff/graph exceeds prompt budget | Partition or mark incomplete, no silent truncation or pass |
| AC-08 | Router selects two lenses | Exactly two eligible jobs queued concurrently; router receives no results; retry dedup works |
| AC-09 | Reviewer tries Bash or unrelated tool | Tool unavailable; unrelated job mutation rejected by daemon |
| AC-10 | Malformed/missing result, timeout or provider failure | Bounded retry then incomplete; no false pass |
| AC-11 | A result arrives after newer B changes evidence | Historical result retained; current coverage not overwritten |
| AC-12 | Finalize before PR with active reviewers | Wait for queued/running work, return complete frozen report or explicit pending/incomplete; no false ready |
| AC-13 | Corrective commits after freeze | Native state updates, no automatic full semantic review; resolution linked to fix SHA |
| AC-14 | Related specs added after freeze | Reopen preserves compatible coverage and replays uncovered deltas |
| AC-15 | Merge reviewed candidate into base | Promote only compatible evidence; queue gaps; keep unrelated candidate pinned |
| AC-16 | Squash/rebase changes commit SHA | Discover equivalent changes, validate against integrated tree; uncertain evidence stays stale |
| AC-17 | Daemon crash, missed hooks, repeat delivery | Recovery and deduplication; no corrupted or lost state |
| AC-18 | Secret introduced in diff | Native redacted finding; no raw credential in prompt/log/artifact |
| AC-19 | AI disable/enable and third-party Pi plugins present | Core unaffected; no unintended third-party tools in workers; explicit backfill |
| AC-20 | Hook already installed, hook path customized | Preserve existing behavior, support reversible setup or report conflict |

| AC-21 | Router selects Performance only when applicable | Five registered lenses, check-specific routing, no mandatory fifth inference |
| AC-22 | Security hypothesis overlooks a guard | Independent verifier cites guard and rejects hypothesis; no published false finding or implicit pass |
| AC-23 | External path cannot be resolved | Unknown reachability/exploitability, explicit gap; no fabricated chain or verified label |
| AC-24 | Security finding with source, sink and missing control | Typed path evidence, CWE where appropriate, distinct severity/reachability/exploitability/blast radius |
| AC-25 | Baseline scan finds pre-existing issue | Finding bound to base SHA and origin; not misattributed to next candidate |
| AC-26 | Deep Scan path crosses partition boundaries | Linked path task, shared evidence and deduplication; unresolved link becomes gap |
| AC-27 | Scan budget exhausted, daemon restart | Durable checkpoint, partial coverage, resumable pinned scan; no silent approval |
| AC-28 | Changed shared guard after scan | Relevant surface and check units stale, unaffected evidence retained |
| AC-29 | Runtime validation cannot initialize environment | Inconclusive, no successful verification based on exit code alone; no execution outside sandbox |
| AC-30 | Custom lens installed or version changed | Manifest validation, namespaced checks, bounded tools, only dependent coverage invalidated |
| AC-31 | AI disabled or no Pi, scan requested | Native inventory available; semantic scan fails clearly without scheduling or claiming pass |
| AC-32 | Multiple concurrent scans and commit reviews | Separate scopes/budgets, shared scheduler prioritizes delivery, stale results cannot overwrite current state |
| AC-33 | Finalize while verifier queued | Wait for required verifier work or return incomplete; no tentative finding represented as confirmed |
| AC-34 | Reviewer runs before its analysis is recorded and asks for related findings | Engine refuses the query; analysis must be recorded first |
| AC-35 | Reviewer analysis duplicates, enriches or resolves an existing finding | One reconciliation operation per finding with evidence, no duplicate finding created, history kept |
| AC-36 | A finding stops appearing in later reviews | It stays `open` or `needs_revalidation`, never `resolved`, without explicit correction evidence |
| AC-37 | Worker already fixed the issue without seeing the finding | Reviewer resolves it from current code evidence and the transition is recorded |
| AC-38 | Delayed reviewer result arrives after a newer generation | Result rejected as stale; no overwrite of newer reconciliation |
| AC-39 | Candidate finalizes with resolved findings | Orchestrator receives pending findings plus a summary of auto-resolved ones |
| AC-40 | Check catalog v2 installed | Router selects the new checks from applicability, each with its invalidation dependencies; unrelated coverage keeps its state |

## 17. Delivery roadmap

| Phase | Scope | Exit criteria |
| --- | --- | --- |
| 0 — Technical spikes | Pi worker allowlists, headless submissions, model auth; code2graph/syndiff accuracy; native analyzer embedding and licenses | Supported versions pinned; fallbacks selected; no mandatory external analysis executable |
| 1 — Native foundation | Rust CLI/daemon, Git hooks, SQLite, structural graph, JS/TS indexing, candidates, commit sizing, evidence store | AC-01/02/03/06/17/20 pass |
| 2 — AI integration | Owned Pi package, profiles, semantic routing, rg_start/rg_submit, durable jobs, finalization and usage reporting | AC-04/05/07–12/19 pass; quality/cost baseline collected |
| 3 — Review memory | Fine-grained coverage, conservative invalidation, findings deduplication, freeze/reopen/resolve, merge promotion, unbiased reconciliation and check catalog v2 | AC-11/13/14/15/34–37/40 pass |
| 4 — Native enrichment | SAST, secrets, SCA, local docs, analyzer lifecycle; expand supported languages | AC-18 and module-specific fixture suites pass |
| 5 — Advanced reconciliation | Squash/rebase, cross-candidate interactions, targeted verification, CI policy, optimization and packaging | AC-16 passes; measured routing and review-size quality report |
| 6 — Deep Scan | Attack Surface Map, pinned full/delta scan planner, map/hunt/verify workers, bounded graph traversal, resumable budgets and baseline promotion | AC-23–28/31/32 pass; labeled benchmark and false-positive evaluation |
| 7 — Extensibility and runtime | Data-only lens manifests, independent scoped runtime validation adapter with sandbox preflight, optional quality scans | AC-29/30 pass; no unsafe fallback |

MVP definition: phases 0–3 plus basic local secret redaction/detection before any AI submission, 5L catalog and independent static challenge of proposed findings (AC-21/22/24/33); Deep Scan and runtime validation ship in later phases; remaining advanced analysis modules can follow. Core-only mode must remain usable throughout. Avoid prematurely implementing a full general-purpose code graph product or an autonomous fixer platform.

### Suggested monorepo

```text
reviewgraph/
  Cargo.toml
  Cargo.lock
  crates/
    cli/ daemon/ core/ git/ storage/
    intelligence/ graph/ candidates/ analysis/
    router/ scheduler/ executor/ protocol/
  integrations/pi/
  grammars/
  rules/
  schemas/
  fixtures/
  tests/
  docs/
  PRD.md
```

Start with fewer crates if that reduces build and API overhead; module boundaries matter more than workspace fragmentation.

## 18. Decisions and unresolved risks

| Decision | Rationale / open validation |
| --- | --- |
| Native Rust engine, optional TypeScript Pi package | Standalone operation; no measured Rust vs Go benchmark yet |
| One DB per local repository, graph per candidate, versioned base | Worktree independence and reusable evidence; cross-clone sharing deferred |
| Semantic router after conservative AST filter | Avoid brittle framework-specific routing; measure false negatives and token overhead |
| Router/reviewer sessions stateless, role tools scoped | Persistent knowledge lives in SQLite; tool submission can add an inference compared to pure JSON output |
| Target 400, default automatic cap 800 | Initial policy, based on small-review motivation rather than a validated LLM threshold; measure before tuning |
| No full auto review after freeze | Preserve nonblocking remediation; explicit targeted verification and coverage gaps avoid false approval |
| Initial graph index can cover base code, initial AI coverage empty | Keep adoption cheap; inherited coverage must actually exist |
| Merge promotion validated against final tree | Prevent false reuse from SHA or patch equivalence alone; conservative invalidation until proven |
| Native analyzer libraries behind adapters | Unverified embedding/license/compatibility must not become release blockers for core; no promised scanner parity |
| GDR / 5L | Proposed naming; four core lenses plus selective Performance, check-level coverage |
| Independent challenge before publication | Added inference only for findings; batch and measure false-negative/false-positive tradeoff |
| Deep Scan as opt-in mode | Separate baseline scope and budget, same evidence graph; no automatic whole-repo AI scan |
| Data-only lens manifests | Same registry for Rust and Pi; no arbitrary executable extensions from lens packages |
| Linux first, local-only storage and advisory default | Practical initial scope; enforce delivery only via explicit policy/CI |

Remaining implementation decisions: product/package-name availability, exact supported Pi version and provider profile schema, exact Rust crate versions, parser language coverage, canonical symbol identity across renames, conservative invalidation granularity, storage retention and platform performance baselines. This is an implementable specification proposal, not tested software. All illustrative commands, tool schemas and thresholds require implementation and compatibility testing.

## 19. Technical references and validation background

- Pi upstream CLI flags: https://github.com/earendil-works/pi/blob/main/packages/coding-agent/src/cli/args.ts ; package docs: https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/packages.md ; extension API: https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md . Check against the supported installed version.
- Git hooks: https://git-scm.com/docs/githooks ; Git patch identity: https://git-scm.com/docs/git-patch-id ; worktrees: https://git-scm.com/docs/git-worktree .
- SmartBear/Cisco human peer review size guidance: https://smartbear.com/learn/code-review/what-is-code-review/ . This motivates small review units but does not validate 400/800 LOC limits for LLMs.
- Rust library API references are linked in section 10. All candidate integrations require the phase-0 spike.

- Google Engineering Practices, review rubric and small changes: https://google.github.io/eng-practices/review/reviewer/looking-for.html ; https://google.github.io/eng-practices/review/developer/small-cls.html .
- MITRE CWE: https://cwe.mitre.org/data/definitions/862.html (missing authorization), https://cwe.mitre.org/data/definitions/89.html (SQL injection), https://cwe.mitre.org/data/definitions/284.html (improper access control). CWE is a weakness taxonomy, not proof of exploitability.
