# Deep Scan and the attack surface map

W9 of the implementation plan: an explicit, separately requested audit of an already committed
tree, and the attack surface map it builds first. PRD.md FR-24 and FR-25.

## Quick path

Five deliveries.

| Delivery | What a reader can do afterwards | Tasks |
| --- | --- | --- |
| T1 | Read a deterministic structural inventory of the tree at one pinned ref — the five FR-24 lanes grouped by subsystem, one of the four provenance words on every entry, four coverage labels projected from stored check state, evaluated and clean-current coverage reported apart | T1 |
| T2 | Follow the inventory's relations: the FR-24 edge set over the persisted structural graph, with unresolved calls and dynamic dispatch recorded as explicit unknowns | T2 |
| T3 | Let a mapper propose evidence-backed annotations, and see them kept apart from what the engine established natively | T3 |
| T4 | Start a scan that pins ref, lens/rule versions, scope and budget, run baseline and delta, and let its results enter a candidate overlay through the same reconciliation a commit review uses | T4 |
| T5 | Read the scan's report in the CLI: planned/completed/incomplete counts with a reason per incomplete item, evaluated and clean coverage at the pin, the inventory's carried uncertainty, findings by severity and verification (`not_attempted`, with the reason), exclusions, unknowns, cost (`unmeasured`) and the checkpoint — and see which overlay rows are `scan`, which are `native` and which are `stale`, and which scan each came from (the Pi tool is named by FR-17 but this repository has no Pi package; D29) | T5 |

## Starting point (main `6f579b2`, schema 17)

- No attack surface map and no Deep Scan exist. Nothing reads a whole committed tree; every
  analysis surface answers about one candidate's `base..head` change. `reviewgraph analyze` is not
  a command; `analysis run` judges a candidate's change at its pinned head.
- The store already holds the three graphs FR-24 says the map is a projection of: the structural
  graph per revision (`graph_revisions`, `definitions`, `resolved_calls`,
  `unresolved_call_sites`), coverage per (candidate, check) with its recorded dependencies, its
  history and its derived `current`/`stale`/`unreviewed` state (`coverage_units`,
  `coverage_dependencies`, `coverage_evidence`, `coverage_history*`), and findings with their
  lifecycle state, verification state and symbol scopes (`findings`, `finding_symbols`,
  `verification_runs`).
- The readers the inventory reuses are shipped: the committed-tree listing and blob readers
  (`list_committed_files`, `read_committed_files`), the one path classifier (`paths::path_kinds`,
  `paths::is_source_code`), the rules module's language and rule catalog (`rules::Language`,
  `rules::RULES`), the code-only reader the documentation and tests modules share and this cut's
  shape table reuses for masked code text (`documentation::code_lines`,
  `documentation::code_text`, `tests::declarations_of`), and the per-check version digest the
  catalog already keys coverage by (`CheckRecord::version`).

## Specs

- S1 — FR-24: "Organize the map into five presentation lanes: Entry points, Trust boundaries,
  Access controls, Sinks, and Security configuration, grouped by subsystem. Assets can be connected
  supporting nodes."
- S2 — FR-24: "Record inventory provenance (`reviewed_changes`, `repository_mapping`, `full_scan`,
  `partial_scan`) so users cannot confuse 100% of a known subset with repository-wide coverage."
- S3 — FR-24: "The ASM is a security projection of the versioned structural, coverage and finding
  graphs, not a second independent database. Build a structural inventory deterministically where
  possible and enrich it with evidence-backed mapper annotations. It tracks the scope that was
  actually discovered and evaluated."
- S4 — FR-24: "Security annotations carry provenance (`native`, `mapper`, `reviewer`, `user`),
  confidence, evidence dependencies and revision; the daemon must never treat an inferred edge as
  an exact data-flow fact."
- S5 — FR-24: "Edges include `calls`, `may_flow_to`, `crosses_boundary`, `guarded_by`, `reads`,
  `writes`, `depends_on`, `exposes`, `checked_by`, `has_finding`. A control edge requires evidence
  of where and under what conditions it applies. Include route registration, middleware and
  configuration in incoming reachability. Model both forward entry-to-sink tracing and reverse
  sink-to-entry analysis."
- S6 — FR-24: "Record unresolved calls, reflection, generated code, dynamic dispatch and external
  service contracts as explicit unknowns. Use bounded traversal, cycle detection, and summarized
  strongly connected components; do not claim exhaustive path enumeration."
- S7 — FR-24: "Coverage is tracked per applicable `(surface unit, check, evidence fingerprint, lens
  version)` rather than per file."
- S8 — FR-24: "The surface UI derives four primary labels: `verified` (all required scoped checks
  currently completed, with no unresolved finding; a limited evidence assertion), `unverified`
  (unknown, pending, incomplete, not yet assessed), `stale` (previously reviewed evidence
  invalidated), and `finding` (currently supported open finding). These are projections, not
  substitutes for detailed check state."
- S9 — FR-24: "A node can have both a finding and stale/unverified checks; show badges/counts
  independently, not hide gaps behind a finding. Display precedence finding > stale > unverified >
  verified for one-color summaries. Rejected hypotheses and accepted risks do not magically verify a
  node."
- S10 — FR-24: "Show excluded scope separately; percentages use discovered in-scope review units as
  denominator and distinguish unknown inventory completeness. `not_applicable` requires rationale
  and is excluded from applicable-unit coverage, not counted as passed. Static-verified findings
  count as evaluated but not clean. Report evaluated coverage and clean-current coverage
  separately."
- S11 — FR-24: "When a candidate or base tree changes, recompute affected structural and ASM
  relations, invalidate checks tied to changed guards/entrypoints/sinks/config/edges, and preserve
  valid unchanged evidence. A new external entry path invalidates existing reachability checks even
  if the sink source is unchanged. Finding status stays historical until revalidated. Maps and
  evidence from scans are revision-bound and enter base/candidate overlays through the same
  reconciliation algorithm as commit reviews."
- S12 — FR-25: "Deep Scan is an explicit separate mode to investigate existing committed code,
  including issues predating adoption."
- S13 — FR-25: "Security is the default lens."
- S14 — FR-25: "An AI-disabled installation can build and inspect a native surface inventory and run
  static analysis; semantic Deep Scan requires AI setup and an explicit budget."
- S15 — FR-25: "No automatic whole-repository model sweep on installation."
- S16 — FR-25: "A scan ID is independent of a development candidate and pins an exact committed
  tree, lens/rule versions, scope and budget. Default ref is configured base; explicit
  branch/commit is supported. If the base advances while scanning, results are historical until
  compatible evidence is promoted; no direct overwrite of current coverage."
- S17 — FR-25: "A full scan initializes the baseline inventory and attempts all selected in-scope
  checks within budget; a delta scan targets added/changed files plus stale/unverified units and
  affected paths." and "A baseline is not complete simply because all started jobs finished."
- S18 — FR-25: "Return counts of planned/completed/incomplete tasks, current evaluated/clean
  coverage, inventory uncertainty, findings by severity and verification, exclusions, unknowns,
  cost, elapsed time and checkpoint."

## Decisions

- D1 — Provenance is a statement about the read, never about the product (S2). Every inventory
  entry records one of the four words, and the report states the same word for the inventory as a
  whole. This cut can produce exactly two of them:
  - `repository_mapping` — the pass read every committed source file it selects at the ref and left
    no selected source file unread: a deterministic structural read of the whole tree with no hunts
    and no checks. A configuration or data path is inventoried by path and its content is never read,
    which the reason states in those words.
  - `partial_scan` — the pass read less than that, because a `--scope` limited it or because a
    selected source path could not be read (undecodable text, a language this build does not read,
    or the read budget).
  It never produces `full_scan` and never `reviewed_changes`: `full_scan` means every selected
  in-scope check was attempted inside a budget (S17), which is the scan run's claim and not a
  structural read's, and `reviewed_changes` describes an inventory built from a reviewed delta,
  which this deliverable does not read. A test asserts a pass that read one subsystem never
  records `full_scan` and never records `repository_mapping`. The whole tree is reachable only by
  omitting `--scope` (D12): no spelling of a scope is read as "no scope".
- D2 — The inventory reuses the shipped classifiers and the shipped rule catalog and invents no
  second one (S3). Source classification is `paths::is_source_code` plus `rules::Language::of_path`;
  a sink is a match of `rules::RULES`, so its check is the rule's own check and the catalog is the
  same eleven rules the rules module ships; code-only reading is the `code_lines` state machine the
  documentation and tests modules share, so a route in a comment or a string is not an entry point.
  The one new catalog is the entry-point, boundary and control shape table, because no shipped
  catalog knows those shapes; each shape is a set of literal fragments on one line, and a match
  establishes that the line carries those fragments — never that the route is reachable, the
  boundary is crossed or the control applies. That table is matched in the line's **code text**
  only (D13): a route-shaped line in a comment or inside a string literal is text, and code beside
  a string on the same line is still code. The sink lane keeps the rules module's own matching of
  a line of committed text, so the map can never disagree with the module that mints the finding
  about whether a sink shape is there.
- D3 — Applicability is derived from the catalog, not restated (S7). A lane's applicable checks are
  the security-lens checks whose own `invalidation` declarations name the scope that lane is about:
  `entrypoints` for entry points and trust boundaries, `policy and guard definitions` for access
  controls, `sensitive assets`/`configuration and dependency versions`/`tool and agent boundaries`
  for security configuration and assets. A sink's applicable check is its rule's check. Editing the
  catalog therefore moves the map's rows with it; nothing here keeps a parallel list of which check
  applies to what. A check a module owns also carries that module's declared reads, so the row is
  stale exactly when the store says its unit is.
- D4 — Entries are read from committed blobs of the resolved ref, never from the worktree (S3,
  S11). `list_committed_files` establishes what the tree holds; `read_committed_files` reads the
  source text of the paths this pass selects, and only those: a configuration or data path is a node
  the listing establishes without reading its content. A selected source path with no readable text
  is unreadable and recorded as an explicit unknown, never treated as absent: the two are different
  statements and the report keeps them apart. A source file in a language the rule set does not
  read is an explicit unsupported unknown with its language, not silence.
- D5 — A coverage row is a projection and there is no second store (S3, S7). Its key is
  `(surface unit, check, evidence fingerprint, lens version)`: the check and its version come from
  the catalog (`CheckRecord::version`, the digest of that check's definition), the surface unit is
  the inventory entry, and the evidence fingerprint is a digest this build computes from the entry's
  committed evidence (lane, kind, path, line range, the shape it matched and its symbol). The row's
  state is read from the existing `coverage_units`/`findings` rows of the candidate that pins the
  ref: no table, column or schema version is added, and `SCHEMA_VERSION` stays 17.
  - **Reused, unchanged:** `coverage_units` with `coverage_dependencies` and `coverage_evidence` for
    the judgement, its outcome and its recorded scope; the store's own `coverage_state` derivation
    for `current`/`stale`/`unreviewed`; `findings` with `finding_symbols` for the lifecycle state,
    the verification state and the symbol scopes. `definitions`, `resolved_calls`,
    `unresolved_call_sites` and `graph_revisions` are read by nothing here: this cut reads committed
    blobs directly, draws no edge and resolves no call, and the persisted structural graph is what
    T2's edges will read.
  - **Added:** in-memory types only — the inventory and its lanes, the provenance word, the
    evidence fingerprint, the row label, and the totals. No migration, no column, no index and no
    second file in the store directory. A scan-keyed coverage ledger (a scan ID that is independent
    of a candidate, S16) is T4's, because it needs a schema version and that decision is the
    parent's.
- D6 — A row's label is derived, and the four labels keep the precedence S9 states
  (`finding > stale > unverified > verified`). The row is `verified` only when a stored judgement
  covers the unit and is current with outcome `passed`; `failed` when it is current and `failed`
  (the store refuses a failure with no finding behind it, so a failure is a supported finding);
  `stale` when the judgement was invalidated; `unverified` when nothing covers the unit, the unit
  was never judged, or the judgement is `inconclusive`. `not_applicable` is neither: it is excluded
  from the applicable rows and shown with its rationale, and a unit whose every row is
  `not_applicable` is excluded scope, not a passed unit (S10). Badges and counts are reported
  independently of the displayed label, so a node with a finding and stale checks shows both.
- D7 — "Covers" is a read, not an invalidation scope, and never a file-wide guess (S7, S10).
  Three statements, and only these:
  1. A judgement covers the unit whose own symbol identity `{path}#{name}` it recorded. A unit's
     symbol identity is established only when the unit's own line is a declaration line, read
     through `tests::declarations_of`; containment is not parsed.
  2. A judgement whose evidence cites the unit's own path at the judged commit covers it. The
     `<sha>:<path>` citation is contact with that file made by the judgement itself, and the store
     records it exactly; a citation of one path covers no other path.
  3. A judgement of a check a native module owns covers every unit of a file in which it recorded a
     changed definition — the module read that file's whole text, so its judgement is about all of
     it. The rules module, for example, matches every line of the changed file it scanned.
  A recorded path kind — `configuration`, `data`, `source` — is **not** read as coverage. The store
  records a kind dependency to say what *invalidates* a judgement, not which files it read, and
  reading it as read-scope would report every configuration file as assessed because one judgement
  declared the configuration class. That is exactly the "100% of a known subset" error S2 forbids, so
  this cut under-claims: a configuration or data unit reads `unverified` unless a judgement cites
  its path (statement 2) or a module recorded a change in it (statement 3), and the row's note names
  the scopes the judgement did record together with the unit's kinds. An earlier cut had only
  statements 1 and 3, so a path-exact citation read `unverified`; that is fixed here and both halves
  are pinned by a test — the kind-only judgement still reads `unverified`, the exact-path one reads
  `verified`, and a citation of one path leaves its neighbour unverified.
  A finding is attached to a unit when a native `rules` finding's deduplication key names the unit's
  exact path and an overlapping line range, or when a finding's recorded symbol scope equals the
  unit's own declaration identity. The key is read **structurally**: its rule half must be one of
  the catalog's own identifiers and the path half is everything between that and the last
  `:<start>-<end>`, so a path carrying `:` or `#` survives (`prefix:src/leaf#.ts` is that file and
  not `src/leaf#.ts`), and a key naming no catalog rule attaches to nothing. When the candidate's
  pinned head is not the inventory's ref the rows cover nothing, and nothing attaches either: an
  attachment is the same evidence claim the row refused, so one rule decides both. A finding that
  attaches to no discovered unit is reported as unattached, never spread across a file.
- D8 — Evaluated and clean-current are separate counts over the same denominator (S10). The
  denominator is the discovered in-scope units: units with at least one applicable row, after
  `not_applicable` rows are removed. A unit is evaluated when a judgement covers it and is current
  with **any** outcome — `passed`, `failed` and `inconclusive` all count, because a judgement that
  could not decide is still a judgement that was made — or when an attached finding's verification
  is `static_verified` or `runtime_confirmed`; it is clean-current only when every applicable row is
  current and `passed` and no unresolved finding is attached. An `inconclusive` row keeps the
  `unverified` label FR-24 gives it and is counted separately as `inconclusive_checks`, so the
  report shows the gap and the evaluation it came from. A proposed finding is unresolved and blocks
  clean; a static-verified finding counts as evaluated and is explicitly not clean.
- D9 — The command is `reviewgraph surface --ref <REV> [--candidate <ID>] [--scope <PATH>]
  [--json]`. `--ref` defaults to `HEAD`; the inventory is a read of one committed tree, so the ref
  is the primary input. `--candidate` names the candidate whose stored coverage and findings are
  projected; without it the inventory is printed with every row `unverified` and the report says so,
  because an inventory of a bare tree has no judgements behind it. A `--candidate` whose pinned head
  is not the ref's commit does not refuse: its judgements are reported as not covering the ref, with
  both commits named, and nothing attaches (D7). Exit codes: `0` for a printed report; `2` for a
  reference that does not resolve inside a repository this build could open, for a scope that is
  not a usable scope or selects no committed file (D12), and for a candidate that does not exist;
  `5` for a Git or store failure, a directory that is not a repository included. A candidate that
  cannot exist is refused **before** the store is opened for writing: `Database::open` creates,
  migrates and sets `journal_mode = WAL`, which rewrites the header of a store left in another
  mode, so the lookup goes through a connection opened read-only (`candidate_exists`), which cannot
  change the journal mode and never writes the database file. A repository with no store answers
  from that same read without creating one. When the read-only handle cannot establish either
  answer — an unreadable file, a store from another build, a busy write-ahead log — the ordinary
  path opens the store and refuses there, because failing to answer must never refuse a candidate
  the store really holds; a read-only handle to a write-ahead-log store can create its `-shm`
  index beside it, and the database file is untouched either way. A successful read is work: it
  opens the store read-write and leaves it in the documented mode.
- D10 — Bounded reads are stated, never silent (S6, S10). The pass selects source files of the
  three languages the rule set reads and reads their committed text up to a documented file budget;
  the paths it leaves unread, the languages it does not read and the files it cannot decode are
  explicit unknowns in the report, and any of them turns the inventory's provenance to
  `partial_scan`. The lanes are always all five: an empty lane keeps its place with a reason that
  says what the pass looked for and names the unknowns that bound the absence.
- D11 — Subsystem is the entry's own directory, the parent component of its path (`.` at the root),
  because no manifest in this project declares subsystems and a mechanical rule that a reader can
  reproduce beats a guess. Grouping is presentation only: it never changes a unit's identity, its
  evidence fingerprint or its coverage.

- D12 — A `--scope` narrows a read and never widens one. It is a plain repository-relative path by
  the store's own plain-path rule (not absolute, no `.` or `..` segment, no empty segment, no NUL),
  read as written apart from surrounding whitespace and one trailing `/`, which name the same path.
  An empty scope and an absolute scope are refused as invalid usage rather than read as "no scope":
  `--scope ''` and `--scope /` used to select the whole tree silently and report it as
  `repository_mapping`, which is a provenance claim the caller never made. A scope that matches no
  committed file is **refused** as well, naming the scope and the commit: an empty selection
  reported as an inventory would be indistinguishable from a tree that holds nothing. The whole
  tree is the absence of `--scope`, which is the one case that may legitimately reach
  `repository_mapping`. A lane emptied by a scoped pass states the scope it read and says nothing
  about the repository (D2's lane reason), so the lane level cannot claim more than the read either.
- D13 — Code-only reading, for the shape table, means the line's **code text**: comments and the
  contents of string and template literals are masked, and the code around them stays where it was.
  One walk of the module's existing state machine produces both the per-line code boolean the
  documentation and tests modules use and this masked text, so the two readings cannot disagree, and
  the machine's stated limits (regular-expression literals, `${ … }` expressions, a Rust character
  literal holding a quote) carry over. A route, middleware or control shape in a comment or inside a
  string literal is therefore text, and a shape split by a delimiter (`app./**/get(`) is read as
  "unread rather than a whole grammar" — it is not matched. The sink lane is the one exception, and
  it is deliberate: it keeps the rules module's own matching of a line of committed text, gated to
  lines that begin in code, because the map must not disagree with the module that mints the
  finding.

- D14 — The edge set is a projection of the persisted structural graph, and every edge names the
  row it comes from or says it is not drawn (S3, S5). The edges are read from the graph revision
  the store keeps for the inventory's commit — `definitions`, `resolved_calls` and
  `unresolved_call_sites` — plus the two tables the inventory already projects. This is the table
  the report prints, and it is the whole of the edge set:

  | edge | source | provenance |
  | --- | --- | --- |
  | `calls` | a `resolved_calls` row of the stored revision, gated by the shared resolved-confidence rule, with both endpoints resolved against `definitions` | exact |
  | `guarded_by` | a declared control shape from the access-control lane, in the same committed path as the definition | exact declaration, **condition unknown** |
  | `checked_by` | `coverage_units`: the applicability derivation names a check for the unit, **and** the store holds a judgement of that check recorded at this inventory's own commit (full id or an abbreviation of it) that covers the unit. The edge is a judgement of *this tree* and its evidence says whether the store holds it as `current` or `stale` — a stale judgement of this commit is still a judgement of this tree, just invalidated, and is never a pass. Everything else draws nothing, and the four counts in `checked_by` are minted from the same predicate as the edges: `unrecorded` (no judgement of the check at all, the only category whose row says nothing was assessed), `other_tree` (a judgement recorded at another commit, its commit named in the unknown), `unscoped` (a judgement of this commit that covers other units) and `unplaced` (the unit sits on no stored definition, so no node starts an edge) | exact |
  | `has_finding` | `findings`, through the attachment rule D7 states | exact |
  | `may_flow_to` | the bounded traversal over `calls` edges | inferred |
  | `crosses_boundary` | a declared trust-boundary shape on the traversal's shortest call path | inferred |
  | `reads`, `writes`, `depends_on`, `exposes` | no stored source in this build | **not drawn**, named with the reason |

  A covering judgement of this commit whose derived state is stale keeps its `checked_by` edge: it
  is a judgement of this tree, invalidated, and never a pass. That state is reachable through a
  public command — `analysis disable <module>` writes the invalidation marker on the candidate's own
  judgement — so the classification is pinned by a test that produces the state, not argued from the
  predicate alone.
  **Pairs and edges are different counts.** `checked_by.pairs` counts `(unit, check)` pairs —
  `drawn`, `unrecorded`, `other_tree`, `unscoped`, `unplaced` — and `checked_by.edges` counts the
  distinct graph edges those drawn pairs produced. The invariant a reader can check from the report
  alone is: **summing the five pair fields gives the number of pairs the report considered, every
  pair in exactly one of them, and `edges` is at most `pairs.drawn` because two units of one node
  reviewed by one check share one edge.** Counting edges as if they were pairs dropped the second
  pair from the accounting; counting pairs as edges would inflate the graph, which is why the two
  numbers are stated separately instead of one being derived from the other.
  Nothing infers an edge from a plausible neighbour: a call row whose endpoint no stored
  definition holds is a `missing_definition` unknown, one whose identity two definitions share is
  an `ambiguous_definition` unknown, and a row whose endpoint is outside the inventory's scope is
  an `out_of_scope` unknown the traversal does not follow — so `--scope` narrows the graph the
  same way it narrows the inventory (D12). The read is bounded at 20 000 rows per table and the
  report names the tables it cut, which makes the edge set partial and never silently smaller.
  The read is read-only for D9's reason: a report never changes the store it reads.
  A revision row is not a graph: pinning a commit writes the store's identity row for it, and
  nothing extracts definitions or calls behind that row in this build (only the store's own
  `store_graph`, which the tests call). The report therefore keeps three states apart — `not
  stored` (no revision row), `revision only` (a row with no definitions and no calls, an explicit
  `graph_empty` unknown) and `stored` — because an empty edge set read as "the graph holds
  nothing" is the same absence-versus-emptiness mistake D4 refuses for files.
  **A limit carried openly:** no shipped command extracts a graph, so a real repository reports
  `revision only` or `not stored` until an indexing path calls `store_graph`. T2 ships the
  projection and proves it against stored rows; it does not ship the writer, which is not its
  task.
- D15 — An inferred edge is a different statement, not a weaker exact one (S4, S5). Exactly two
  edges are inferred, and each carries its basis wherever it is printed:
  - `may_flow_to(entry, sink)` — the sink is call-reachable from the entry in N resolved call
    edges within the bound. The basis says what that is: **call reachability is not data flow and
    no value analysis was performed**.
  - `crosses_boundary(entry, sink)` — the shortest traced call path passes a definition whose
    committed line carries a declared trust-boundary shape. The basis names that `path:line` and
    says a declared shape records a boundary line, **not that data crossed it**.
  What would make either exact is a value-provenance analysis this daemon does not have and must
  not imitate; a mapper annotation (T3) would still be `mapper` provenance and still not exact
  data flow, which is precisely S4's rule. In the data an inferred edge is
  `derivation: inferred` with `exact: false` and a `basis`; in the human report it is printed
  under `inferred` with that basis, and the exact list never holds one.
- D16 — The traversal is bounded, detects cycles, summarises components and runs both ways (S5,
  S6). Forward traces start at each entry unit's node and walk the `calls` edges; reverse traces
  start at each sink unit's node and walk the same edges backwards. The bounds are `--depth`
  (default 24, a depth of 0 refused as invalid usage), 2 000 nodes per trace and 64 traces per
  report; the bound is printed with the report and every trace states whether it is partial, what
  stopped it and how many edges it did not expand. A pair beyond the bound is **not established**
  and **both directions** record the same `trace_bound` unknown with the direction named, so a
  reverse trace cut by the bound cannot be quieter than a forward one. A partial trace draws no
  inferred edge, because a truncated reach is not an absence.
  - The node cap holds **exactly**: it is checked per node reported, inside the loop that adds a
    node, because a check outside it lets a whole fan-out through and a trace can pass the bound it
    prints. The rule to reuse: a bound is enforced where the collection grows, never before it.
  - A cycle is not a truncation. At the depth limit an edge back to a node the trace already
    reached adds nothing — breadth-first search reaches every node at its shortest distance, so a
    node visited once is reached for good — and only an edge to an **unreached** node is a cut.
    Counting a back-edge as truncation reports a complete reach as partial, which is the same
    over-claim as hiding a gap. The rule to reuse: a bound is partial only where it hides a node,
    never where it re-encounters one.
  Each node is visited once at its shortest distance, so a cycle terminates; the strongly connected
  components are computed iteratively (recursion would be bounded by the stack) and every cycle is
  summarised by its size and members rather than enumerated — including a **self-loop**, which is a
  component of one node calling itself. The sentence the report renders, and the one a test pins
  exactly, is `a {n}-definition call cycle, summarised by its size and members rather than
  enumerated`: the summary and this decision are one string, so they cannot drift apart. The
  report's bound line states that it makes no exhaustive path enumeration claim anywhere. D14's
  `checked_by` state rule is pinned the same way: a test produces the stale-of-this-commit state
  through a public command rather than arguing it from the predicate.
- D17 — The unknowns are stated, never silent (S6). The exact ones come from rows: an
  `unresolved_call` per stored unresolved call site, at the definition that encloses it (or with
  no node when none does), plus the structural gaps `missing_definition`, `ambiguous_definition`,
  `no_stored_definition`, `out_of_scope`, `unreadable_definition_file`, `graph_truncated`,
  `graph_not_stored`, `graph_empty` (a revision row with no definitions or calls is not a stored
  graph), `no_nodes_in_scope`, `checked_by_unrecorded`, `checked_by_other_tree` (naming the commit
  the judgement was recorded at), `checked_by_unscoped`, `trace_bound` and `control_conditions`. The four kinds the store cannot
  decide — `reflection`, `generated_code`, `dynamic_dispatch`, `external_contract` — are
  **standing unknowns in every report**: the persisted graph keeps the calls that resolved and
  the call sites that did not, but no reason for a failure and no marker for these kinds, so T2
  states that it cannot establish them and never guesses a classifier that would. This is the
  part of S6 that cannot be delivered as per-site detection, and saying so is the honest
  maximum: the absence of an edge here is never evidence that none exists.

- D18 — The annotation store is schema 18: one `annotations` row and its five typed child
tables, added and never altered (S4). The
  parent approved a new migration after T3 proved no existing table could hold a mapper
  annotation: `coverage_units` is candidate-keyed, one row per `(candidate, check)` and carries an
  *outcome*, so a check a mapper only *proposes* would enter the coverage state machine as a
  native judgement; `findings` is a lifecycle fact with a dedup key and a severity; `analyses` is a
  job/attempt payload and not queryable per annotation; and no table anywhere has a
  provenance-and-evidence shape. A JSON blob was rejected for the reason the decision was asked
  for: this codebase stores typed rows, and T5 has to query annotations by provenance, revision
  and node. So `MIGRATION_18` adds `annotations` plus `annotation_nodes`, `annotation_edges`,
  `annotation_checks`, `annotation_evidence` and `annotation_gaps`; `SCHEMA_VERSION` becomes 18; no
  earlier table is altered and no earlier column reused, so a store at 17 upgrades and keeps every
  row (pinned by `an_upgrade_from_seventeen_keeps_every_row`). The provenance column admits
  `mapper`, `reviewer` and `user` and **excludes `native` by CHECK**: a native annotation is the
  projection of the store's own graph, coverage and finding rows (S3), so a stored row claiming it
  would be an impersonation of that projection with no source behind it. `reviewer` and `user` are
  admitted with no writer in this cut, so the vocabulary is one and an empty category is visibly
  unused rather than read as a missing feature. `annotation_edges.inferred` is `NOT NULL
  DEFAULT 1 CHECK (inferred = 1)`: a submitted edge has no representation as an exact one, so the
  guarantee holds even if the code above it is wrong. One submission is one row, unique on
  `(repository, commit, candidate, tool, document)`, so the same document again is `duplicate:
  true` and writes nothing (D6), and no `UPDATE` path exists at all: a later submission is a
  different annotation, never a rewrite or a promotion of an earlier one. A submission is
  revision-bound (`commit_sha`, `tree_sha`, both compared with the resolved ref) and candidate-
  scoped when the caller names a candidate. Exit codes follow the PRD's own table: `2` for
  everything the document or the caller got wrong (malformed, non-`mapper` provenance, an exact
  edge claimed, a check outside the catalog, unresolvable evidence ids, a ref that does not
  resolve, a candidate this repository does not hold), `3` for a commit the store has not indexed,
  `5` for a Git or store failure including a directory that is not a repository. The `3` is
  deliberate and the message says the revision is **not indexed** — the commit is real, and saying
  "does not exist" would send a reader to `git fsck` for a store-shaped problem. A refusal and a
  duplicate are both decided **before the store is opened**, through a read-only connection
  (`annotation_admission`): `Database::open` sets `journal_mode = WAL`, which rewrites a store left
  in another mode, so a command that exits 2 — or exits 0 because the document is already stored —
  must leave the main database file byte-identical and add no sidecar. The shape is the one
  `candidate_exists` proved for `surface --candidate` (D9), with the same three kinds of answer: a
  definite refusal, a definite duplicate, and `Unknown` for a read that cannot establish anything
  (no store, another build's version, an unreadable file, no repository row), where the caller
  keeps its ordinary path rather than refusing something real. The pre-check asks the writer's own
  questions in the writer's own order — revision indexed, candidate present, every evidence id
  resolvable, document already stored — so the same refusal wins either way, and a refusal that
  reaches the writer instead is still correct, one journal-mode conversion later.
- D19 — Provenance separation and engine validation are three mechanical layers, not a convention
  (S4). **The contract** (`crates/core/src/contract.rs`, the `MAP` entry) declares the shape and
  refuses at read time: an unknown or missing field, a wrong type or an empty string by name;
  `provenance` is a `Choice` of exactly `["mapper"]`, so `"provenance": "native"` is refused with
  the field named and nothing reaches the store; and an edge object that says `"inferred": false`
  is refused by a cross-field rule that names `edges[<i>].inferred`, because the claim itself is
  what fails, not the edge. `crates/core/src/mapper.rs` then refuses what only the whole document
  can show, also naming the field: a duplicate node key, an edge or check naming a node key the
  submission does not declare, a check the catalog does not define, a commit or tree that is not a
  reference, an evidence id citing another commit or a path that is not plain, and a scope that is
  not a plain relative path. **The writer** (`Database::record_annotation`) takes the provenance
  from `mapper::PROVENANCE[0]` and never from the document — pinned by
  `the_writer_stores_mapper_provenance_whatever_the_submission_claims`, which hands it a submission
  whose own field says `native` and gets `mapper` stored — and it writes every edge with
  `inferred = 1` literally. **The schema** is the third layer: the two CHECKs above, pinned by
  `an_annotation_cannot_claim_native_provenance` and `an_annotation_edge_cannot_be_stored_exact`,
  which try the forbidden values through a raw connection and get the column's own refusal. The
  engine, not the mapper, commits the edge: an edge is stored only after the submission's non-empty
  `basis`, its declared confidence, both endpoint keys, its check ids and its evidence ids were
  accepted, and **any failure refuses the whole submission** with every offending item named in one
  refusal — a partially applied document would let a mapper learn by probing and would leave a
  document half-true. Evidence resolves from four sources in a fixed order:
  `coverage` (a recorded `coverage_evidence` id of the candidate **judged at this same commit** — a
  judgement of another tree is not evidence about this one), `finding` (a recorded
  `finding_evidence` id of the candidate), `declared` (an evidence name the check catalog
  declares), and `path` (`<commit>:<path>` naming a regular file the pinned commit's tree carries).
  An id that resolves from none is refused with **every** unresolved id listed; it is never stored
  as opaque text. `map show` states, per source, whether a submission about this scope could
  resolve from it and how many of this annotation's ids did, so a bare-ref submission's narrower
  reach is visible rather than inferred (the parent's addition to D3). A mapper's confidence is
  stored and reported as given and never recomputed into certainty; `unknown` is deliberately not
  on the mapper's scale, because a mapper that cannot measure says so in a gap. Gaps are their own
  rows, sharing the surface graph's unknown vocabulary (`unresolved_call`, `reflection`,
  `generated_code`, `dynamic_dispatch`, `external_contract`) plus `scope` and `other`, so a gap and
  an unknown speak one language and a reader can tell what the mapper could not establish from what
  it could. **The native side is not a row, so there is nothing to overwrite.** T3's rule (c) first
  read "a submission overwriting an existing native annotation is refused and the native annotation
  is byte-identical afterwards"; no such object exists, because a native annotation is the
  projection `surface` draws from the store's graph, coverage and finding rows. The stronger
  property is the one pinned: the native projection is byte-identical after a mapper submission
  (`a_mapper_annotation_never_replaces_the_native_projection` compares the exact-edge list before
  and after), the mapper's edge on the same endpoints and kind is a separate object labelled
  `mapper` and `inferred`, and no command merges the two lists — the map report holds the mapper
  edge and nothing native, the surface report holds the native edge and no mapper edge.
  Impersonation is impossible rather than detected. The limit this leaves: nothing promotes a
  mapper annotation to a native fact, and nothing should — an exact edge is what the engine
  derived from stored rows, and a reading stays a reading. **Evidence sources are stated per
  submission, not per query.** The availability of a source and the number of ids it supplied are
  one statement computed in one pass (`Annotation::sources`), so a report cannot call coverage
  unavailable while counting the coverage ids an earlier candidate-scoped submission resolved — the
  contradiction a mixed-scope `map show` had. A source is available when the submission could
  consult it (recorded coverage and finding evidence need a candidate; a declared catalog name and
  a committed path do not) or when it supplied an id, which makes "unavailable" and "counted ids"
  mutually exclusive by construction. And an offending evidence id never travels alone: the ids a
  document cannot support as written (another commit, a path that is not plain) and the ids the
  store cannot resolve are refused in **one** refusal naming every one of them with its reason, so
  an author cannot learn the document's problems one attempt at a time.

- D20 — One rule decides whether a reference names the pinned commit, and the engine's resolved
  identity is what gets stored (S4). `reconcile::same_commit` is that rule: the same id, or a
  hexadecimal abbreviation of at least seven digits the full id starts with, in either case — and
  every reader compares with it. T3 shipped with a bypass: `ref.commit` was compared through the
  rule, while the store looked the revision up by the document's own spelling — so an abbreviated
  ref was refused as "not indexed" — and `commit_path`, which decides whether an evidence id
  `<sha>:<path>` cites this revision, demanded the full id with `eq_ignore_ascii_case`. Two
  comparisons of one question, disagreeing. The fix has two halves: `commit_path` now calls
  `same_commit`, so an abbreviation names the pin in a citation exactly as it does in `ref`; and
  the command substitutes the **resolved** commit and tree into the submission before the store
  sees it, so the stored row, the revision lookup and the evidence resolution all name one
  identity the engine established, while the document's spelling was only a claim compared for
  agreement. The rule's cases are pinned once in `crates/core/tests/mapper.rs` — full id,
  abbreviation, upper case, non-prefix, another commit, non-hexadecimal, shorter than a reference
  and longer than the pin — so a reader that invents a second comparison fails there instead of in
  one command's behaviour. The consequence for FR-27's evidence grammar is deliberate:
  `commit_path` is the same function the finding path uses, so a finding may cite
  `<abbreviation>:<path>` too, and `a_path_evidence_names_a_plain_repository_relative_path` was
  updated with the rule rather than left pinning the old one. **The rule covers both halves, and
  it is symmetric.** The two comparisons are the `ref.commit` agreement check and the evidence
  citation, and both call `same_commit` against the **resolved** commit — never against the
  document's own spelling, because a document may abbreviate the pin while a citation spells it in
  full, or the reverse. `same_commit` therefore takes neither side as the longer one: two
  references are the same commit when each is a hexadecimal reference of at least seven digits and
  one is a prefix of the other, in either case. Round 1's version required the first argument to
  be no longer than the second, which refused a full-length citation under a seven-digit `ref` —
  a second comparison wearing the rule's name. A second comparison of the same question is the
  defect this decision names: a reader that wants to ask whether two spellings are one commit
  calls this function, and one that needs to know what a spelling *names* — an object that exists,
  and exactly one — asks the store, as `bound_to_pin` and `cited_commit` do on the FR-27 finding
  and coverage paths with `git` object resolution. Those are not a second spelling rule: they
  answer a stronger question about an ambiguous prefix, and they are deliberately left alone.

- D21 — The scan ledger is schema 19, additive, and a scan's evidence reaches a candidate as an
  **admission and a projection**, never as a copy into `coverage_units` (S11, S12). Five tables:
  `scans` (one row per request: `reference`, `commit_sha`, `tree_sha`, `lens`, `lens_version`,
  `rules_version`, `catalog_version`, `scope`, `mode` `full`/`delta`, `baseline_scan_id`, the
  declared budget, `state`, `stop_reason`, and the inventory's own state at plan time),
  `scan_tasks` (the plan's partitions, their lifecycle and the tokens a worker **reports**),
  `scan_units` (one planned row per `(path, name, check, evidence fingerprint)`, its
  `check_version`, `judged_commit`, nullable `outcome`, `reason` and `missing`), `scan_evidence`
  (the evidence ids a judgement rested on) and `scan_promotions` (one decision per
  `(scan, candidate, generation)`, stored whether it was admitted or refused). Nothing existing
  changed: no column added, no row rewritten, and a schema-18 store upgrades with every row it
  had. **The copy into `coverage_units` was rejected on the data model's own terms.**
  `coverage_units` is keyed `(candidate, check)` and carries one standing per check for the whole
  candidate; a scan's truth is per unit — `src/api/routes.ts#GET /orders` judged and
  `src/api/routes.ts#POST /orders` not judged is the ordinary case. Copying a scan's judgements in
  would collapse that: the row would claim the check was judged for the candidate when only some
  of its units were, which is exactly the overclaim S7 forbids, and it would let a scan overwrite
  a native judgement it never made. The overlay is therefore derived at read time —
  `promoted_scan_units(candidate)` joins admitted promotions to judged units, and
  `SurfaceProjection::row` reports a promoted unit **beside** the native coverage with
  `provenance: scan` — so the two provenances are two objects in one report rather than one number
  with two sources (D23). **Completion is derived, and the schema has no `complete` state.** A
  `state` of `complete` would be a claim the writer could set while units were unjudged; instead
  `state` holds only `running`, `stopped`, `cancelled` and `exhausted` (`CHECK`), and the report
  computes completion from the units and the plan (D25). **Two guarantees are the writer's, not the
  schema's, and the document says so where the schema is defined.**
  `scan_units.judged_commit` must equal its scan's `commit_sha`, and a promotion may be stored as
  `promoted` only after the candidate's pinned head was read equal to the scan's commit; SQLite
  cannot express either, because both compare two rows (a `CHECK` sees one). The writer holds
  both — `record_scan_unit` takes **no commit parameter at all**, so the value is the scan's, and
  `promote_scan` reads the head itself — and each has its own test
  (`the_writer_judges_a_unit_at_the_scan_commit`,
  `the_writer_promotes_only_when_the_candidates_head_is_the_scan_commit`), each shown to fail when
  the writer's half is removed. A reader who assumed the schema covered them would be reading a
  guarantee that is not there. **Three departures from the shape proposed for approval**, each
  because a report statement needed a home the proposal did not give it: `stop_reason` (S14's
  "no worker runs in this build" is a reason, not an empty field), and
  `inventory_provenance`/`inventory_unknowns` (S18 requires the report to state the inventory's
  uncertainty, and recomputing it at report time would report today's inventory rather than the
  one the scan planned). The two identity uniquenesses are `CREATE UNIQUE INDEX` statements
  rather than table-level `UNIQUE` clauses because SQLite forbids an expression — `ifnull(scope,
  '')`, `ifnull(name, '')` — inside a `UNIQUE` constraint, and a NULL scope must still collide
  with itself: two full scans of one tree are one scan, not one per NULL. **The identity does not
  include the budget, so the duplicate branch compares it.** Reusing the recorded scan while the
  caller named other limits would report a run that was never started, so `create_scan` refuses a
  duplicate whose explicit limits differ from the recorded ones (`ScanLimitsDiffer`, naming the
  recorded scan and both limit sets) and returns the stored scan only when they match — round 1's
  defect 5, which silently ignored them. **One word, one object, in the report as well.** `mode`
  (`full` or `delta`) is the single statement of what a scan's own work is, and `baseline` is the
  only field where the word "baseline" names an object — the scan a delta measures against. The
  report therefore has no second field restating the mode (the shipped `origin:
  "baseline"|"delta"` is gone, round 1's defect 3), and no sentence calls the scan's own plan "the
  baseline": an incomplete delta says which of *its own* units are unjudged, because its baseline
  may be complete while it is not. **`scan_findings` is not
  part of this cut.** `findings` requires a candidate, and this cut launches no hunter; the report
  answers with a `findings` section whose `attempted` is `false`, whose severity and verification
  are each `not_attempted`, and whose reason says why (D28), because an empty list would read as
  "none found".
- D22 — The scan's ref is named or configured, and never defaulted to `HEAD` (S16). `scan start`
  takes `--ref`; without it the base comes from `git config reviewgraph.scan.base`, and without
  **that** the command is refused with exit 2, naming the key, the flag and the reason: a scan
  that fell back to `HEAD` would make "scan this repository" mean "scan whatever is checked out",
  which is the one thing the pin exists to prevent. The stored row keeps the reference **as it was
  named** and the commit and tree it resolved to, so a reader can audit the claim against the
  identity. `pinned_head`-style live resolution is deliberately not used anywhere in the run: the
  scan is of a commit, and a branch that moves afterwards does not move the scan.
- D23 — Scan evidence enters a candidate's overlay as a separate object with its own provenance
  (S11). A promoted unit's row carries `provenance: scan`; a native row carries
  `provenance: native`. Neither is merged into the other, and the report never sums them: the
  coverage totals are the native ones, and a scan row is visible as a row. A scan row is offered
  only where the native projection has no judgement covering the unit — a native judgement that
  covers a unit is what that unit's standing is, and a scan of the same commit is not allowed to
  replace it — and where it is offered it is **substitute evidence, not a merge**: one row, one
  provenance. **The unit it is offered about is identified by its full fingerprint.** A surface
  unit is one shape at one place, so one path can hold two shapes under one check, each with its
  own evidence fingerprint; matching on path, symbol and check alone let a judgement of one shape
  cover a sibling nothing was judged about — the same overclaim the copy into `coverage_units`
  would have made one level up. `SurfaceProjection::row` therefore takes the inventory's
  fingerprint and a promoted unit must equal it (round 1's defect 4; the fixture pins one judged
  fingerprint and one `unverified` sibling). Three rules decide whether it is `current`, and any of them failing makes it
  `stale`, never `verified`: the unit was judged at this inventory's commit; the check's
  definition version has not moved since; and the promotion that admitted it exists (a unit with no
  promoted promotion is not projected at all). A `not_applicable` from a scan is excluded scope
  exactly as a native one is, and it still needs its rationale (D25). The two staleness reasons
  are named in the row's `stale_reason` — `the scan judged this unit at <commit>, not at this
  inventory's commit <commit>` or `the check's definition moved from <version> to <version>` — so
  a reader sees which of the two moved, not merely that something did.
- D24 — The budget is declared, stored and reported as declared, and cost is `unmeasured` (S17,
  S18). `--max-tokens` is required and must exceed zero, `--max-seconds` is optional, and
  `--concurrency` defaults to 2 with a `CHECK` between 1 and 8, and a stated `--max-seconds` must
  be above zero (`ScanSeconds`, refused where the token rule is refused, because zero seconds is a
  bound no run can honour rather than one it respects); all three are stored on the scan row and
  reported with the run. There is deliberately **no `--max-cost`**: nothing in this build
  measures money, so a money budget would be a number with no measurement behind it. For the same
  reason `tokens_used` is nullable and never defaulted to zero, the report's `cost` is
  `unmeasured` rather than `0`, and exhaustion is **reported usage ≥ declared budget with work
  remaining** — a statement about what a worker said, never about what the engine measured.
  **Work remaining means both kinds of work**: tasks still planned or claimed *and* planned units
  with no outcome. A run whose tasks all finished having spent the budget cannot judge the units it
  planned, so it is `exhausted` with that reason rather than merely incomplete by default (round
  1's defect 2, which counted tasks alone and reported `stopped`). The engine measures nothing: it
  compares a number a worker submitted against a number the caller declared, and the report says
  so. **A resume cannot add a wall-clock cap where the scan declares none.** No cap is an
  unbounded budget, so writing one narrows it, and a zero-second cap is not a bound at all: both
  are refused (`ScanSecondsUnbounded`) with a message that says the scan can widen its **token
  budget only**, instead of reporting a no-op success (round 1's defect 5, second half — a resume
  that wrote `budget_seconds = 0` where the column was NULL).
- D25 — Four outcomes, no fifth state, and a worker can only judge a row the plan selected
  (S10, S17). `scan_units.outcome` admits `passed`, `failed`, `not_applicable` and
  `inconclusive` — the catalog's own vocabulary — and `not_applicable` requires a non-empty
  rationale **by `CHECK`**, so excluded scope cannot be claimed without a reason. An unjudged unit
  is the **absence of an outcome on a planned row**, not a value: there is no `not_judged` state to
  count, and the report derives `incomplete` as planned minus judged. A judgement names a
  path/symbol/check and the plan's own evidence fingerprint; the fingerprint is resolved from the
  plan, never supplied by the worker, and an unplanned triple is refused (`ScanUnitNotPlanned`), so
  a worker cannot invent a unit the plan did not select. When the plan holds more than one row for
  a triple — two shapes of one path under one check — the command refuses and names each
  fingerprint instead of choosing one. **A task result never moves a cancelled scan, and completion
  is never derived for one.** Cancelling is an operator's decision, so a worker that reports
  afterwards records its own task and leaves the scan `cancelled` with the reason the operator
  gave (`scan_task` returns the stored state unchanged when the scan is `cancelled`; round 1's
  defect 1, where a late `finished` reset it to `running` and the report then derived completion); no command leaves `cancelled`: a resume there widens a budget and
  leaves the scan cancelled (D26 is the rule; the earlier wording that a resume clears it was
  wrong). A `stopped` scan is deliberately not in that set — this
  build records one because no worker runs — so a spent budget there still reads `exhausted`.
- D26 — `scan resume` widens the budget only (S17). It never narrows a budget and never changes
  the pin: `widen_scan_budget` refuses a smaller token or second budget
  (`ScanBudgetNotWidened`), refuses a wall-clock cap where the scan declares none
  (`ScanSecondsUnbounded`, D24), touches no commit, tree, scope, lens or version, and lifts an
  `exhausted` scan back to `running` because the reason it stopped no longer holds. A resume that
  states no budget at all is an invalid request, not a silent no-op. Cancellation is not a budget,
  so a resume does not clear it: `widen_scan_budget` leaves a `cancelled` scan cancelled, and the
  operator's decision is undone by nothing in this cut — there is no `scan uncancel`, and inventing
  one would be the "resume that changes the pin" this decision refuses one field over.

- D27 — The inventory's uncertainty is **carried**, so schema 20 adds three columns to `scans`
  (S18). A report of a scan must state what that scan read, not what a later build's bound would
  read; recomputing the inventory would answer a different question and would also make a report
  depend on the worktree, the catalog of the day and the reader's own machine. Added, additive
  only: `inventory_reason` (the inventory's own `provenance_reason`, naming the bound or the scope
  that decided the provenance), `inventory_truncated` (whether the bounded read stopped before the
  tree was exhausted, read from the inventory's `unread_budget` unknowns) and `inventory_limit`
  (the bound it stopped at, present exactly when it stopped). The count `inventory_unknowns`
  already existed and is written from the same plan. A schema-19 store upgrades in place and its
  scans read an empty reason with `false`/`NULL`: the report then says the plan **predates the
  record** rather than inventing a whole-tree read, which is the same absence-versus-unreadability
  rule the rest of this document applies. Truncation is never inferred from a count — a count
  cannot tell a truncated read from a scope — so it is the inventory's own statement, carried.
- D28 — The report is **one derivation over stored rows**, and it states values rather than
  omissions (S18). `scan_report` is the only builder: `scan_completeness` decides completion (and
  is the same rule the baseline section applies to the referenced scan), `scan_coverage` decides
  coverage, `scan_scope_statement` decides what the counts describe, and `task_incomplete_reason`
  decides why one task is not completed. `scan status` and `scan report` return that one shape, so
  a number cannot drift between two commands, and no count is recomputed in the human renderer.
  Coverage is a **partition** of the planned units and the report says so in its own numbers:
  `planned = unjudged + stale + excluded + evaluated` and
  `evaluated = clean + failed + inconclusive`, with `denominator = planned - excluded` because a
  `not_applicable` is excluded scope and never a pass. A unit judged under a check definition that
  has since moved is `stale` whatever its outcome, so the four fields really do partition the plan
  (`the_coverage_counts_reconcile_with_the_units` checks both sums and that the exclusion and
  inconclusive lists have the counts the coverage block reports). Tasks carry S18's own triple —
  `total`, `completed`, `incomplete` — beside the per-state counts, and every incomplete item
  states why: a failed task's reason, a stopped one's, "still claimed by a worker" or "never
  started". `findings` is `{attempted: false, reason, by_severity: not_attempted,
  by_verification: not_attempted}`: a finding needs a candidate and this cut launches no hunter, so
  severity and verification are answered with the same not_attempted rather than an empty map that
  would read as "none". `unknowns` carries the inconclusive judgements with what they lacked and
  the failed or stopped tasks, and states `map: not_carried` with its reason rather than a zero,
  because the map's standing unknowns belong to the inventory and are read by `surface --ref`.
  `cost` is `unmeasured` in JSON and in the human line, never `0`; `elapsed_seconds` is the
  store's own `updated_at - created_at`, not a clock the report reads. A delta names its baseline
  as an object (`scan`, `commit`, `complete`, `incomplete_reason`), the same completeness rule
  applied to that scan's own rows, and `scope_statement` says in words that a delta's counts are
  the delta's and a scoped pass's are the scope's, so neither can be read as the whole tree.
  **The coverage claim is one predicate, and a bounded read may not be called the tree's.**
  `covering(scan)` is that value: a full, unscoped, **untruncated** pass may say its plan is the
  whole tree's, and every other case says what its plan actually is — the delta's paths, the
  scope's, or what the bounded read reached — with the truncation clause, the bound and the number
  of committed paths the read could not establish taken from the same value, so the sentence cannot
  contradict the uncertainty block beside it (round 1's defect 1, where a truncated scan reported
  five unread paths and "are the whole tree's" in one report). **The count and the pointer are the
  same set.** The clause names the command that lists those paths — `surface --ref <commit>` for an
  unscoped pass, `surface --ref <commit> --scope <scope>` for a scoped one — and that command string
  is `Covering::unestablished_command`, produced from the same value as the number, so a scoped
  report cannot count five paths and then point at an unscoped list of six (round 2's defect). The
  number counts every kind of path the read could not establish — unread at the bound, in a language
  this build does not read, or unreadable — which is exactly what that command prints, and the
  clause says so in those words rather than calling them all "unread". D27 carries the count and the
  bound on the `scans` row, not the paths themselves, which is why the report points at the reader
  that lists them instead of reproducing them. **Currency has one predicate too.** `unit_current(unit)` decides whether a judgement
  was made under the check definition installed now; `scan_coverage`, the `exclusions` list, the
  `unknowns.inconclusive` list and each unit row's `stale` statement all read it, so a stale
  judgement appears in exactly one place — its own row, marked `stale` — and in
  `coverage.stale` alone, never in a list that says "excluded" or "inconclusive now" (round 1's
  defect 2, where a stale `not_applicable` was listed as an exclusion while `coverage.excluded`
  counted zero). The units block's outcome tallies are deliberately the **recorded** judgements,
  whatever version they were made under, and its doc comment says so: the two blocks answer
  different questions and are never summed.
- D29 — The report is a CLI command, and the Pi-facing tool the PRD names is **not** delivered
  here. FR-17 lists `rg_deep_scan`, `rg_scan_status` and `rg_scan_report` among the developer's
  tools and FR-16 describes the package layout, but this repository has no `integrations/pi`
  directory: the Pi extension is not part of this cut, so writing one would be inventing a
  surface nothing in this repository builds, versions or tests. The command the tool would call
  is `reviewgraph scan report <ID> --json`, which is what the plan's `| T5 |` row promises in the
  CLI half and what a Pi tool would wrap. Recorded rather than silently skipped, so an empty
  `integrations/` is not read as an omission by accident.
- D30 — The surface inspection T5 owes is the **attribution** of an existing projection, not a
  second command (S18). `reviewgraph surface --candidate <ID>` already renders each row with its
  `provenance` (`native` or `scan`), its `state` and its `stale_reason`, which is the overlay T5
  asks a reader to inspect; what it could not say is *which* scan a `scan` row came from, so a
  candidate with two promoted scans had unattributable evidence. Every row therefore carries
  `scan: Option<String>` — the scan whose promotion admitted it, `None` for a native row — and a
  test pins one attributed row beside native rows that carry none. No `surface --scan` filter was
  added: filtering an existing projection is a query the reader can make from the field, while a
  second command that rebuilt the overlay would be a second copy of the derivation this cut keeps
  in one place.

## Tasks

- T1 — S1, S2, S3, S7, S8, S9, S10, S13, D1, D2, D3, D4, D5, D6, D7, D8, D9, D10, D11 — Writer:
  the deterministic structural inventory of one pinned ref, the five lanes with their empty reasons,
  the provenance word per entry and per inventory, the applicability derivation from the catalog,
  the coverage projection with the four labels and their precedence, evaluated and clean-current
  totals, and `reviewgraph surface` on the existing envelope with human output. No new table, no
  column, no schema move.
- T2 — S5, S6, D7, D14, D15, D16, D17 — Writer: the FR-24 edge set over the persisted structural
  graph (`calls`, `guarded_by` only where a declared control shape is in the same path,
  `checked_by`, `has_finding`, and `may_flow_to`/`crosses_boundary` recorded as inferred and never
  as exact data flow), the four edge names no stored row derives left out and named, unresolved
  calls as explicit unknowns at their definition and reflection, generated code, dynamic dispatch
  and external contracts as standing unknowns, bounded forward and reverse traversal with cycle
  detection and summarised components, in the report and in `reviewgraph surface --depth`.
- T3 — S4 — Writer: the mapper submission contract (`rg_map_submit`) and the annotation store:
  scope, nodes, edges, check candidates, evidence ids, confidence and gaps, with `mapper` provenance
  kept apart from `native`, and the engine — not the mapper — validating and committing an edge.
  Shipped: the `MAP` contract, `core::mapper::submission` validation, schema 18's six tables,
  `Database::record_annotation` and `annotations`, and `reviewgraph map submit` / `map show`; the
  shape is D18 and the three refusal layers are D19.
- T4 — S11, S12, S14, S15, S16, S17 — Writer: the scan run. A scan ID independent of a candidate
  that pins ref, lens and rule versions, scope and budget; a baseline and a delta; persisted,
  revision-bound scan coverage that enters a candidate's overlay through the reconciliation the
  commit path uses; no automatic sweep, and an AI-disabled installation stops after the native
  inventory and static analysis. Shipped: schema 19's five tables, `core::scan::plan` (the
  inventory at the pin, narrowed by the lens, the scope and — for a delta — what changed since the
  baseline), the derived completion, `reviewgraph scan start|status|task|unit|resume|cancel|promote`,
  the configured base and the overlay projection with `provenance: scan`; the shape is D21, the ref
  rule D22, the overlay D23, the budget D24, the four outcomes D25 and the resume D26.
- T5 — S18 — Writer: the scan report and surface inspection in CLI and Pi: planned, completed and
  incomplete tasks, evaluated and clean coverage, inventory uncertainty, findings by severity and
  verification, exclusions, unknowns, cost, elapsed time and checkpoint. Shipped:
  `reviewgraph scan report <ID>` rendering S18's list from stored rows in one derivation
  (`scan_completeness`, `scan_coverage`, `scan_scope_statement`, `task_incomplete_reason`), the
  inventory's uncertainty carried by schema 20's three added columns, and a `scan` field on every
  surface row so the overlay's scan evidence is attributable. `scan status` returns the same report
  shape; the human forms differ only in how much they print. The Pi tool `rg_scan_report` is
  **not** part of this cut: the repository holds no `integrations/pi` package, and a TypeScript
  extension was not invented to stand in for one (D29).

## Out of scope

- The mapper and hunter fleet itself (T3, T4). T1 ships the inventory without a model: FR-25's
  "AI-disabled installation can build and inspect a native surface inventory" (S14) is exactly the
  surface this cut reads.
- Any additional database. The map is the projection S3 states, and a scan-keyed coverage ledger
  would be a new table, so it belongs to T4 with the parent's decision on a schema version.
- Non-security lenses (S13). The inventory's lanes and applicability are the security lens's; a
  quality audit over the same shapes needs the lens registry's scope and is later work.
- Whole-repository reachability or exhaustive path enumeration (S6). T2 draws the edge set and
  traverses it in both directions inside a stated bound; it never claims to have enumerated the
  paths through a graph, and a pair beyond the bound is reported as not established.
- Any change to the five analysis modules, the coverage gate, `FailedSupport` or schema 17.

## Known limits

- **A successful `map show` and a candidate-scoped `surface` are read-only behaviour now, and the store they read is left as it was found.** The follow-up shape this entry named was taken by `odd/tasks/storage-hygiene.md` (D3, C1): the projection is computed through `Database::open_projection`, a handle opened through `open_without_sidecars` that creates no store, migrates none and sets no journal mode. A store found in DELETE mode is left in DELETE mode, byte-identical where nothing else changed; a WAL store is left as one file, or with its live `-wal` untouched. D18's rule is unchanged — a refusal or a duplicate is still decided before the store is opened — and the successful read now follows it. Two bounds are kept rather than implied: a store at another schema version falls back to `Database::open`, because migrating it is a write, and a store whose `-wal` holds no frames is read `immutable=1`, a snapshot without locks. Both
  open the store read-write, so `Database::open` sets `journal_mode = WAL` and a store left in
  DELETE mode is converted by a command that only reads. Refusals and duplicates are decided
  before the store is opened (D18) and leave the file byte-identical; this is the successful-read
  case that remains. The decision is to accept it for now: both commands need read-write for the
  projection they compute (`surface` loads the coverage and finding rows into a projection; `map
  show` reads through `Database`). The follow-up shape, when it is taken: a read-only projection
  path — every read these two perform expressed against a read-only connection, with the store
  left in the journal mode it was found in — which is a change to both commands at once, not a
  flag on one of them. The verifier's wording is the honest one: this is **not read-only
  behavior**.
- **A scan does not attempt its semantic tasks in this build, and nothing claims it does.** S14's
  AI-disabled path is the one delivered: `scan start` plans the units and records the run, and
  `scan task`/`scan unit` are where a fleet reports progress and judgements. The report's
  `semantic_tasks` is `not_attempted` with the reason and `findings` is `not_attempted` with the
  reason, and `stop_reason` records the same statement on the row. S17's "attempts all selected
  in-scope checks" is therefore **not shown**: no worker runs, so no attempt exists to report, and
  a `finished` task is not evidence of one (it is why completion is derived from units instead).
  There is also no separate enablement flag to turn the semantic half on: the absence of a worker
  *is* the AI-disabled installation, and a flag that nothing reads would be a second, weaker
  statement of the same fact.
- **The token budget is declared, not enforced.** Nothing in this build measures tokens; the engine
  compares a number a worker reported against the number the caller declared and reports both. A
  scan cannot spend more than its budget *because nothing here spends anything*, and once a worker
  exists the comparison is all that stands between a run and an overspend. `cost` is `unmeasured`
  for the same reason — never `0`, which would be a measurement nobody took.
- **A delta plan rests on `read_commit_delta`, `affected_symbols` and the baseline's own ledger.**
  Those are the shipped readers, so a change that no stored row and no symbol identity reaches is a
  change the delta does not replan. The plan states its paths; it does not claim to have found
  every consequence of a commit. The delta's "introduced commit" is likewise unknown unless a
  reader established it, and this cut's plan does not.
- **Promotion admits a scan's judgements into one candidate's overlay and never merges them into
  its coverage.** Two consequences: a scan row is `stale` the moment the candidate's head moves,
  which is correct and means a long-lived candidate re-promotes a scan per head; and nothing turns
  scan evidence into a native judgement, because a native judgement is a check the candidate's own
  pipeline recorded, not a statement about a commit that a scan can supply on its behalf.
- **A scan's report cannot show findings, and it says so.** S18 asks for findings by severity and
  verification; a finding requires a candidate (FR-23's lifecycle is candidate-scoped) and this cut
  launches no hunter, so `findings` is `attempted: false` with both dimensions `not_attempted` and
  a reason. The honest alternative — an empty severity map — would read as "none found", which is
  a stronger and false statement about a scan that never looked.
- **The map's standing unknowns are not part of a scan.** `reflection`, `generated_code`,
  `dynamic_dispatch` and `external_contract` belong to the inventory at a commit and are read by
  `surface --ref`, which re-reads the tree; a scan does not carry them, so its report states
  `map: not_carried` with that reason instead of `0`.
- **A scan's `stale` count is zero unless a check definition moved after the scan.** Staleness is
  read from the installed check version against the version recorded with each judged unit, so a
  report of a scan whose checks have not changed reports `stale: 0` — a true zero, not a
  placeholder. A fixture cannot move a catalog version, so the stale path is pinned on the surface
  overlay (T1/T4) rather than here.
- **A scan planned by a schema-19 build cannot state its inventory's reason.** The three columns
  D27 adds arrive with schema 20; a scan from before them reads an empty reason and the report says
  the plan predates the record. It does not guess a whole-tree read from a `false`.
- **The Pi-facing tool is not in this cut.** FR-17 names `rg_scan_report` (and `rg_deep_scan`,
  `rg_scan_status`) and FR-16 the package layout, but this repository holds no `integrations/pi`
  package, so no extension was written to stand in for one (D29). The CLI command it would call is
  shipped and tested.
- **Schema 19 is additive only, and two of the scan ledger's guarantees live in the writer**
  (D21). A direct `INSERT` through a raw connection can store a `judged_commit` other than the
  scan's commit, and a hand-written `promoted` row need not have matched a head. Those two are
  writer-enforced and tested there; a reader who assumes the schema covers them is wrong, and the
  migration's own comment says so at the point the tables are created.

## Progress

- Cut decided; document written.
- T1 — RED against the pre-change build: all seven rule tests failed with `unrecognized
  subcommand 'surface'` and exit 2. The tests were authored after the first implementation draft, so
  the RED came from one run with the implementation stashed and restored byte-identically (the diff
  hash matched); the order deviation is stated in the handoff rather than hidden. GREEN: 7 CLI tests,
  the workspace at 825 passing (818 on the base plus seven), clippy exit 0 with no new warning and
  `cargo fmt --check` clean.
- T1 round 1 — the independent verification found nine defects, each fixed with its test written
  first and its RED observed against the previous build (nine new tests, one per defect):
  1. A scope that selected everything lied about provenance: `--scope ''` and `--scope /` returned
     the whole tree as `repository_mapping`, exit 0. A scope is now validated (D12): empty and
     absolute scopes are refused as invalid usage, a scope selecting no committed file is refused
     naming the scope and the commit, and only the absence of `--scope` can reach
     `repository_mapping`.
  2. A limited pass claimed it read everything: a scoped run's empty-lane reasons borrowed the
     repository-wide wording. The reason now names the scope and says the statement is about what
     the scope holds (D2, D12).
  3. Finding attachment mis-parsed a key: a finding for `prefix:src/leaf#.ts` attached to a unit at
     `src/leaf#.ts`, because the key was split from the right. The parse is now structural — the
     rule half must be a catalog identifier — and both a `:` and a `#` in a path are pinned by
     tests, with an unknown rule id attaching to nothing (D7).
  4. Entry-point shapes matched inside comments and string literals. The shape table is now matched
     in the line's code text, from the same state-machine walk the documentation and tests modules
     use, so a route in a comment or a string is text while code beside a string is still code
     (D13). The sink lane deliberately keeps the rules module's own matching (D13).
  5. A current `inconclusive` judgement was not counted evaluated, contradicting D8. It now counts
     as evaluated, is never clean, keeps the `unverified` label and is counted as
     `inconclusive_checks`.
  6. D7's under-claim hid a real judgement: a judgement citing `<commit>:<path>` was stripped. A
     path-exact citation now covers its unit (D7); the kind-only under-claim is kept, and a test
     pins both halves and that a citation of one path leaves its neighbour unverified.
  7. A non-repository was reported as an unresolved ref: `resolve_commit` masked every Git failure.
     It now asks for the repository first, so "no repository here" is a Git failure and exits 5
     while an unresolved reference inside a repository stays invalid usage (D9).
  8. The store was created before the command could refuse: `surface --candidate <missing>` left a
     new database behind. The candidate is refused from the store path before the open, and a test
     asserts no store file exists afterwards (D9).
  9. Findings attached on a mismatched ref: with `--ref` other than the candidate's pinned head the
     rows were blocked but a finding still attached. Attachment is now gated on the same ref, so one
     rule decides both (D7).
- T1 round 2 — one blocker left, in defect 8's place: the refusal stopped *creating* a store but
  still opened an existing one read-write before looking the candidate up, and `Database::open` sets
  `journal_mode = WAL`, so a schema-17 store in DELETE mode had its bytes rewritten by a command
  that exited 2. The lookup is now `candidate_exists`, a read-only connection that cannot change the
  journal mode and never writes the database file; the read-write open happens only once the command
  is going to work. Three answers, because a read-only handle can be refused where a read-write one
  is not: `Some(true)`, `Some(false)`, and `None` for "could not establish", which keeps the
  ordinary path and refuses there rather than risk refusing a candidate the store holds. Pinned by
  two tests — the CLI's byte-identity repro in both journal modes (with the successful read still
  leaving the store in WAL) and a storage test that the lookup answers from a WAL store and changes
  neither the file nor the mode. Known and documented: SQLite creates the `-shm` index (and an empty
  `-wal`) beside a write-ahead-log store even for a read-only handle; the database file is what a
  refusal owes, and it is byte-identical.

- T2 — the edge set over the persisted structural graph. Eight rule tests were written first and
  each RED was observed against the T1 build: the `graph` key was absent from the envelope and
  `--depth` was an unknown argument, so every row failed on its own missing statement rather than
  on a compile error.
  (a) a `calls` edge carries its endpoints from a resolved call row of the stored graph and says
      its source, a definition that calls nothing has no outgoing call edge, and `checked_by` and
      `has_finding` come from the rows T1 already projects;
  (b) an unresolved call site is an `unresolved_call` unknown at the definition that encloses it,
      and the four kinds the store does not record are standing unknowns in every report;
  (c) `guarded_by` is drawn only where a declared control shape is in the same committed path,
      with the condition it applies under an explicit `control_conditions` unknown;
  (d) `may_flow_to` and `crosses_boundary` carry `derivation: inferred`, `exact: false` and a
      basis that refuses the data-flow reading, in the envelope and in the human report, and the
      exact list never holds one;
  (e) forward entry-to-sink and reverse sink-to-entry traces reach the same pair over the same
      graph, and both are printed;
  (f) a reachable two-file call cycle terminates with every node reported once, is detected, and
      the report summarises the component instead of enumerating it;
  (g) `--depth 1` cuts the corridor: the trace is partial, names `depth 1`, counts the edges it
      did not expand, draws no inferred edge for the cut pair and records a `trace_bound` unknown
      that says the pair is not established; `--depth 0` is refused as invalid usage;
  (h) `reads`, `writes`, `depends_on` and `exposes` are absent from both edge lists and named in
      `not_drawn` with the reason, never invented from a plausible neighbour.
  A ninth test guards the read itself: `surface` without a candidate on a repository that never
  had a store prints the inventory, reports `graph_not_stored` and creates no store, and a tenth
  pins the absence-versus-emptiness rule: a revision row written by pinning a commit is not a
  stored graph, so it reads `revision only` with a `graph_empty` unknown rather than "stored".
  GREEN: 27 focused tests, the workspace at 846 passing (836 before, plus eight rule tests and the
  two read tests), clippy exit 0 with no new warning, `cargo fmt --check` clean.
  Two limits found while building it, both recorded rather than papered over (D14, D17): the
  persisted graph has no shipped producer in this build, so a real repository reports
  `graph_not_stored` until an indexing path calls `Database::store_graph`; and reflection,
  generated code, dynamic dispatch and external service contracts cannot be decided from a
  stored row, so they are standing unknowns instead of per-site detections.

- T2 round 1 — the independent verification found six defects; each was fixed with its test
  written first and its RED observed against the previous build (five CLI tests and one core
  test). Two of them share a root cause, which is why the fix is one line of consequence:
  1. A stored **self-call** was dropped. The deduplication guard inserted the pair while testing
     it, so by the time the edge was pushed the pair already looked seen — for `from == to` only,
     which is exactly why no other edge was affected. RED: `a_stored_self_call_is_an_edge` found
     no `calls` edge from `src/x.ts#GET` to itself. The pair is now inserted once, after the
     refusal check, and the self-call is an edge like any other.
  2. `checked_by` was drawn from the applicability derivation alone, so a unit read as reviewed by
     checks the store had never judged — an edge out of an empty table. RED:
     `checked_by_needs_a_stored_coverage_unit` found thirteen edges with no coverage recorded. The
     edge now needs a stored judgement that covers the unit (`not_applicable` excluded), and the
     pairs it cannot draw are counted into a `checked_by_unrecorded` unknown that says the store
     holds nothing for them.
  3. Because of 1, a self-loop never reached the component summaries. RED:
     `a_self_loop_is_summarised_as_a_component` found none; with the edge drawn, the component is
     one node with a self-loop and is summarised like any other cycle. No code was needed beyond
     1 — which is the point worth keeping: a dropped edge also drops the cycle it forms.
  4. The **node cap was exceeded**: 2,501 nodes under a declared 2,000-node bound, because the
     check ran once per expanded node and the child loop then added a whole fan-out. RED:
     `the_node_bound_holds_exactly` (core, synthetic rows) got 2,501. The cap is now checked where
     each node is added, holds exactly, and `stopped_at` names it with the unexpanded edges
     counted.
  5. A **back-edge at the depth limit falsely marked a complete trace partial**: the depth branch
     counted every child of the last node, including the one that leads straight back into the
     visited set. RED: `a_back_edge_at_the_depth_limit_is_a_cycle_not_a_truncation` got
     `partial: true, stopped_at: "depth 1"` on a two-node cycle. Only an edge to a node the trace
     has not reached is a cut now; breadth-first order means a visited node is reached for good,
     so the back-edge is the cycle, not a truncation.
  6. **Reverse-only truncation was silent**: the `trace_bound` unknown was pushed for forward
     traces only, so a reverse trace cut by the bound reported nothing. RED:
     `a_reverse_trace_reports_its_truncation_too` found the forward unknown and none for the
     sink's start. Both directions now record it with the direction named in the note.
  GREEN: 32 CLI tests and the core edge test, the workspace at 852 passing (846 before, plus six),
  clippy exit 0 with no new warning, `cargo fmt --check` clean.

- T2 round 2 — the verification found one blocker in round 1's defect-2 fix and two smaller
  items; each was fixed with its test written first and its RED observed against the previous
  build (three CLI tests and one unit test).
  - The blocker: `checked_by` still drew an edge for a judgement recorded at **another commit** —
    a stale row with a `judged_commit` that is not the inventory's ref. `judged_commit.is_some()`
    was the predicate the round-1 note described as "covers this tree", and it only asks whether
    a judgement covers the unit's *scope*; the store's own row for a head advance keeps covering
    and turns `stale`. RED: `checked_by_needs_a_judgement_of_the_inventorys_commit` moved the
    branch head after the analysis ran and found the edge, with `(stale)` in its evidence. The
    predicate is now the ref rule: a judgement recorded at the inventory's own commit, by full id
    or a hex abbreviation of it (`same_commit`, pinned by a unit test), covering the unit. The row
    grew `recorded_commit` — the commit a judgement was recorded at whether or not it covers the
    unit — so the three non-drawn categories are distinguishable, and the edge's evidence names
    the state the store holds (`current` or `stale`): a stale judgement of this commit keeps its
    edge because it is a judgement of this tree, just invalidated, and is never read as a pass.
    A judgement of another commit now lands in `checked_by_other_tree`, whose note names both
    commits, so a reader sees "there is a judgement, of another tree" rather than silence.
  - The count drifted from the rows: `checked_by_unrecorded` counted every pair the edge could not
    draw, including `not_applicable` exclusions and other-tree judgements, while the row's own
    note stays "nothing was assessed" only for a pair with no judgement at all. Every `checked_by`
    decision now lands in one field of a single `checked_by` struct — `edges`, `unrecorded`,
    `other_tree`, `unscoped`, `unplaced` — and the unknowns are minted from those same fields, so
    the number and the reason cannot disagree. `checked_by_needs_a_stored_coverage_unit` pins the
    equality: the report's `unrecorded` equals the number of rows whose note says no judgement is
    recorded, and the unknown states the same number.
  - E6 wording drift: the round-1 shortening of the cycle summary left the code's sentence without
    the clause D16 states. The code now renders exactly `a {n}-definition call cycle, summarised by
    its size and members rather than enumerated`, D16 quotes that string, and
    `the_cycle_summary_is_the_documented_sentence` asserts it word for word for a two-node cycle
    and for a self-loop.
  - The stale-judgement-of-this-commit branch is implemented and is the only branch the store can
    produce for a judgement of the inventory's commit in the ordinary case: staleness is derived
    against the head, so a judgement recorded at the head reads `current`. A row that is both
    stale **and** of this commit would need an invalidation the read-time derivation does not
    produce, so that branch is pinned by the predicate and by the `current` case, and this is
    stated rather than claimed as a fixture.
  GREEN: 35 CLI tests, the binary's 1 unit test and the core edge test, the workspace at 856
  passing (852 before, plus four), clippy exit 0 with no new warning, `cargo fmt --check` clean.

- T2 round 3 — the stale-of-this-commit classification is now produced and pinned, not argued.
  The state turned out to be **reachable through a public command**, so nothing needed a
  hand-written row and no constraint had to be recorded as blocking: `analysis disable <module>`
  writes the module's invalidation marker on the candidate's own judged units, which keeps the
  judgement at the commit it was recorded at and over the scope it covered and makes the store
  derive `stale`. `a_stale_judgement_of_this_commit_keeps_its_edge_and_is_never_clean` disables
  the rules module after the analysis ran, then asserts the row reads `state: stale` with
  `judged_commit` equal to the inventory's commit, the `checked_by` edge is drawn with evidence
  naming `stale`, `checked_by` counts one edge and no `other_tree` pair, and nothing calls it a
  pass or clean (`verified_rows 0`, `evaluated_units 0`, `clean_current_units 0`, and the human
  report prints the row as `stale` and `clean-current 0 (0%)`).
  The test was green on its first run, because the branch was implemented in round 2; to show it
  is not decorative it was run once against a deliberately loosened predicate (an edge only for a
  `current` row), where it failed at exactly the edge assertion with
  `checked_by {edges: 0, unscoped: 1}`, and the predicate was then restored byte-identically
  (sha256 checked). That loosening is the rot the test exists to catch.
  No RED was available for this row: the behaviour it pins is already shipped, and its motivating
  RED was round 2's `a_judgement_of_the_inventorys_commit_keeps_its_edge`, which failed on the
  evidence wording before the state was named.

- T2 round 4 — the accounting counted edges where it should have counted pairs. Two covered
  `(unit, check)` pairs on one node for one check share a graph edge; the edge was drawn once and
  counted once, and the second pair was counted nowhere. RED:
  `a_shared_graph_edge_keeps_every_pair_in_the_accounting` sums `checked_by` against the rows the
  report considered and fails with `{"edges":1,"unrecorded":9,…}` summing to 10 against 12 pairs —
  the assertion names the invariant: every considered pair lands in exactly one category.
  The shape now separates the two objects: `checked_by.pairs` carries `drawn`, `unrecorded`,
  `other_tree`, `unscoped` and `unplaced` — one field per considered pair, so the five sum to the
  pair count — and `checked_by.edges` carries the distinct graph edges the drawn pairs produced,
  `≤ pairs.drawn`. A pair is counted `drawn` whether or not it needed a new edge. The invariant a
  reader checks from the report alone is stated in D14 and asserted in five tests: the shared-edge
  fixture (`pairs.drawn 3`, `edges 1`), the ordinary case (`pairs.drawn 1`, `edges 1`), and one
  fixture per non-drawn reason — `unrecorded` (no judgement of the check), `other_tree` (judged at
  another commit), `unscoped` (a judgement of this commit whose recorded change touches no
  discovered unit) and `unplaced` (a covered unit on no stored definition).
  Two siblings of the same class were found while auditing, and both are fixed:
  - `coverage.attached_findings` counted attached findings **in state `open`** while
    `unattached_findings` counted unattached findings of **any** state, so a resolved attached
    finding was in neither number and the two did not partition the candidate's findings. Both now
    count findings of any state, each counted once; a unit's own `open_findings` stays about its open
    findings, which is what its name says. The sibling one layer down: `Totals::add` was still
    summing per-unit **attachments** into the same field the report overwrote with the **distinct
    finding** count — two meanings for one name. The accumulation is gone and the field's doc says
    where its value comes from, so the name has one meaning.
  - The `checked_by` edge's evidence string carried a run of 26 spaces where a line continuation
    had been flattened into the literal — a cosmetic sibling of the same "text and claim drifted"
    class, repaired while the string was in hand.
  GREEN: 39 CLI tests, the binary unit test and the core edge test, the workspace at 860 passing
  (857 before, plus three), clippy exit 0 with no new warning, `cargo fmt --check` clean.

- T3 — the mapper submission contract and the annotation store (S4). Tests written first, one per
  rule; RED observed against the build before the change:
  - (a) `a_submission_is_stored_with_mapper_provenance_and_its_evidence`
  - (b) `a_submission_claiming_native_provenance_is_refused_and_stores_nothing`
  - (c) `a_mapper_annotation_never_replaces_the_native_projection` (restated — see D19)
  - (d) `a_mapper_edge_is_inferred_and_never_reported_exact`
  - (e) `an_unresolvable_evidence_id_is_refused_by_name`
  - (f) `a_mappers_confidence_is_carried_and_never_promoted`
  - (g) `gaps_are_stored_apart_from_nodes_and_edges`
  - (h) `the_ports_refuse_unknown_refs_malformed_documents_and_unknown_revisions`
  plus `a_revision_with_no_annotations_reads_as_empty` and
  `candidate_scoped_evidence_resolves_from_coverage_and_the_report_says_so` for D3's addition.
  RED: all nine `map` tests failed at once with clap's `unrecognized subcommand 'map'` (exit 2 for
  the tests expecting 0), and the storage pins failed with `no such table: annotations` and, for
  the upgrade, `left: 18 right: 17`. The three refusal layers needed no separate RED: each new
  test that asserts a refusal was watched failing at its own assertion before the layer existed.
  Shape shipped, per the approved option 1: `MIGRATION_18` adds `annotations`, `annotation_nodes`,
  `annotation_edges`, `annotation_checks`, `annotation_evidence` and `annotation_gaps`, additive
  only, with `SCHEMA_VERSION = 18` (D18). The `MAP` contract is the sixth entry in the contract
  table and `rg_map_submit` is the tool the `rg-map` role already held, so no role table changed.
  The engine owns everything the mapper proposes *about*: the writer takes the provenance from its
  own constant, the schema refuses `native` and any exact edge, and a failing item refuses the
  whole document with the field or the ids named (D19).
  Working through it also required updating the fixtures that pin the migration ladder, which is
  the pattern this repository already uses for a new version: five storage test files and one CLI
  test rewind a store by dropping the tables added after their version, so each now drops the
  annotation tables too, and the assertions that pinned "the ladder reaches seventeen" now read
  eighteen. `an_upgrade_from_seventeen_keeps_every_row` builds the real 17 shape (drops the six
  tables, claims 17) rather than faking a version over this build's tables, and pins that a row
  written before the upgrade survives it. The one test whose meaning changed is
  `a_store_claiming_seventeen_without_the_network_column_is_refused_at_open`: the `SchemaShape`
  refusal names the version the store *recorded before this open* (17), not the version the ladder
  reached (18), because `migrate` reports `found` and rolls the ladder back — so the assertion and
  its message were left alone apart from the annotation drops, and the reasoning is recorded here
  so a later reader does not "fix" it back.
  GREEN: `cargo test -p reviewgraph --test map` 10 passed; `cargo test -p reviewgraph-storage
  --test annotations` 8 passed; `cargo test -p reviewgraph-core --test contract` 27 passed;
  `cargo test --workspace --no-fail-fast` 878 passed, 0 failed (860 before, plus 10 and 8);
  clippy exit 0 with 27 warnings, the baseline set and no new location; `cargo fmt --check` clean.
  No commit.

- T3 round 1 — the verification found four defects; each was fixed with its test written first and
  its RED observed:
  1. **A refused or duplicate submission rewrote a DELETE-mode store.** RED:
     `a_refused_or_duplicate_submission_leaves_the_store_as_it_found_it` panicked at
     "`unresolvable evidence` changed the store's bytes": `Database::open` set
     `journal_mode = WAL` before the refusal path ran. It is the class
     `surface --candidate <missing>` had in T1 and it takes that fix's shape:
     `annotation_admission` opens the store **read-only**, asks the writer's four questions in the
     writer's order, and answers with a definite refusal, a definite duplicate or `Unknown` — the
     last falling back to the ordinary path so an unanswerable read never refuses something real.
     The test drives three refusals (evidence, candidate, unindexed revision) and one duplicate
     through a store forced into DELETE mode and asserts, after each, byte-identical contents, the
     mode still `delete`, and no `-wal`/`-shm`.
  2. **Revision abbreviations were handled inconsistently.** RED:
     `one_abbreviated_commit_names_the_ref_and_its_evidence` exited 3 with "revision
     `4A42CA7BCE` is not indexed in this store" — the ref was compared through
     `reconcile::same_commit` while the store looked the revision up by the document's own spelling,
     and `commit_path` demanded the full id. Fixed by D20: `commit_path` now calls `same_commit`,
     and the command substitutes the resolved commit and tree before the store sees the
     submission. The rule itself is pinned once, in `crates/core/tests/mapper.rs` (full id,
     abbreviation, upper case, non-prefix, another commit, non-hex, shorter than a reference,
     longer than the pin), and the FR-27 test that pinned the old full-id demand was updated with
     the rule.
  3. **A mixed-scope report contradicted itself**, printing `coverage unavailable (2)` while
     listing two resolved coverage ids. RED:
     `a_mixed_scope_report_keeps_each_submissions_sources_with_its_ids` failed at "each annotation
     states its own sources". The statement moved from the query to the submission
     (`Annotation::sources`), where availability and the count are one pass: a source is available
     when the submission could consult it or when it supplied an id, so "unavailable" beside a
     non-zero count is impossible by construction. The sentence is pinned for both submissions of
     the mixed fixture, and the report is asserted to contain no `unavailable (1)` or
     `unavailable (2)`.
  4. **A submission with several unusable evidence ids named only some.** RED:
     `every_unusable_evidence_id_appears_in_one_refusal` failed with only the first id named. The
     ids a document cannot support (another commit, a non-plain path) are no longer refused one at
     a time: `mapper::submission` keeps them in `unusable_evidence` with their reasons, and the
     store refuses them in the same `AnnotationEvidenceUnresolved` as its own unresolved ids, so
     one refusal names every offending id with why.
  GREEN: `cargo test -p reviewgraph --test map` 14 passed; `cargo test -p reviewgraph-storage
  --test annotations` 8 passed; `cargo test -p reviewgraph-core --test mapper` 2 passed;
  `cargo test --workspace --no-fail-fast` 884 passed, 0 failed (878 before, plus four rule tests
  and two core rule pins); clippy exit 0 with 27 warnings, the baseline set and no new location;
  `cargo fmt --check` clean. No commit.

- T3 round 2 — one blocker left, the same rule as round 1's defect 2 applied to the other half.
  **RED:** `one_rule_decides_the_ref_and_its_evidence_in_both_directions_of_length` failed on its
  first case — a seven-digit `ref.commit` with a full-length citation — with exit 2 and
  "`…:src/api/routes.ts`, whose commit is not this submission's commit a8061d5". The citation was
  compared with the document's spelling through a `same_commit` that required its first argument
  to be no longer than its second, so a longer spelling of the same commit was refused.
  **Fix:** `same_commit` is now symmetric — both sides must be hexadecimal references of at least
  seven digits and one must prefix the other — and the citation's commit half is decided in one
  place, `mapper::classify_evidence`, called by `map submit` with the **resolved** commit after the
  ref agreement check, which also compares against the resolved commit. There is no separate
  prefix comparison left on either half. A citation naming another commit, or a non-hexadecimal
  spelling, is still refused and named; both travel to `unusable_evidence` and are refused in the
  same `AnnotationEvidenceUnresolved` as the store's own unresolved ids.
  The one test carries all five cases so the rule cannot drift again: short ref with full
  citation, full ref with short citation, equal spellings (each stored as a `path` evidence id),
  another commit refused, and a non-hex spelling refused, with the refused documents leaving
  nothing behind. Pinning the rule's own cases flipped one assertion in the CLI unit test
  (`a value longer than the commit is not one of its abbreviations`), which was the same
  asymmetry written down; it now pins that one prefix of the other is the rule and that past the
  reference length nothing is a reference.
  GREEN: `cargo test -p reviewgraph --test map` 15 passed; `cargo test -p reviewgraph-storage
  --test annotations` 8 passed; `cargo test -p reviewgraph-core --test mapper` 2 passed;
  `cargo test -p reviewgraph --bin reviewgraph` 1 passed; `cargo test --workspace --no-fail-fast`
  885 passed, 0 failed (884 before, plus the one rule test); clippy exit 0 with 27 warnings, the
  baseline set and no new location; `cargo fmt --check` clean. No commit.
  Also recorded then, and fixed since: a successful `map show` and a candidate-scoped `surface` used to convert a DELETE-mode store to WAL. `odd/tasks/storage-hygiene.md` (D3, C1) took the follow-up shape this entry described — a read-only projection path for both commands at once — so the entry in `## Known limits` now states that the read is read-only behaviour.

- T4 — the scan run (S11, S12, S14, S15, S16, S17). Schema 19, additive: `scans`, `scan_tasks`,
  `scan_units`, `scan_evidence`, `scan_promotions`, plus two `CREATE UNIQUE INDEX` statements
  (SQLite forbids an expression inside a table-level `UNIQUE`, and a NULL scope must still collide
  with itself); the shape, and why a copy into `coverage_units` was rejected, are D21. Two
  guarantees are the writer's and say so at the migration: `scan_units.judged_commit` equals the
  scan's `commit_sha` (`record_scan_unit` takes no commit parameter) and a `promoted` row could
  only be written after the candidate's head was read equal to the scan's commit.
  `core::scan::{plan, lens_version, rules_version, validate_lens, validate_concurrency}` read the
  committed tree through the shipped inventory, narrow by lens and scope, and — for a delta —
  by what changed since the baseline, what `affected_symbols` reaches and what the baseline left
  unjudged or under a check version that has moved. `reviewgraph scan start|status|task|unit|resume|
  cancel|promote` carry the run; the ref comes from `--ref` or `reviewgraph.scan.base` and is
  refused with exit 2 when neither is set (D22); the report derives `complete` from the units, the
  tasks, the state and the budget, never from a task's terminal state, and reports `semantic_tasks:
  not_attempted`, `findings: not_attempted` and `cost: unmeasured` with their reasons. A promoted
  unit enters `surface` as a row with `provenance: scan`, current only when the judgement is of this
  commit and the check version has not moved (D23); budgets are declared, stored and reported
  (D24); the four outcomes carry the catalog's names and an unjudged unit is the absence of an
  outcome (D25); a resume widens only (D26).
  **RED (by mutation, honestly labelled).** The implementation and its tests were written in one
  pass in this round, so a test-first RED was not available for most rows; instead each rule's test
  was shown to fail against a build with that rule removed, and restored byte-identically
  afterwards (sha256-checked):
  completion derived from tasks instead of units → `a_finished_task_that_judged_nothing_leaves_the_scan_incomplete`
  failed at "a finished task is not a judged unit"; the promotion head comparison skipped →
  `the_writer_promotes_only_when_the_candidates_head_is_the_scan_commit` failed on
  `outcome == "promoted"`; an unset base falling back to `HEAD` →
  `a_scan_without_a_ref_requires_a_configured_base` failed at exit `Some(101)`-free assertion on the
  computed exit code; the `not_applicable` rationale `CHECK` dropped → the schema test's raw
  `UPDATE` succeeded where it expects a refusal; scan evidence treated as current regardless of
  the tree → `promoted_scan_evidence_of_another_tree_reads_stale` failed on `state == "stale"`.
  The genuine construction REDs came from the fixtures themselves: every one of the twelve CLI rows
  and nine storage rows failed first on the parts that did not exist yet (no `scan` subcommand; a
  table-level `UNIQUE` with an expression rejected by SQLite; a table-level `CHECK` placed between
  column definitions, which SQLite's grammar refuses; a plan that holds two rows for one
  `(path, name, check)` triple, which is why `--fingerprint` exists), and each fix named its cause.
  GREEN: `cargo test -p reviewgraph --test scan` 12 passed; `cargo test -p reviewgraph-storage
  --test scan` 9 passed; `cargo test -p reviewgraph --test surface` 39 passed (unchanged);
  `cargo test --workspace --no-fail-fast` 906 passed, 0 failed (885 before, plus the 21 new rule
  rows); clippy exit 0 with the baseline's 15 warning locations and no new one (a dead test helper
  was removed rather than counted); `cargo fmt --check` clean. No commit.
  Migration-ladder fixtures moved to 19: `crates/storage/tests/{analysis,annotations,candidates,
  reconciliation,transitions,verification}.rs` and `crates/cli/tests/analysis.rs` drop the five scan
  tables and their two indexes when they rewind, and every assertion that pinned "eighteen" or the
  version `18` reads nineteen or `19`, **except** `a_store_claiming_seventeen_without_the_network_column_is_refused_at_open`,
  which still expects `SchemaShape { version: 17 }` because `migrate` reports the version recorded
  *before* the open and rolls back.

- T4 round 1 — five defects, each RED observed against the shipped build before its fix.
  **(1) A late task cleared a cancellation.** RED: `a_late_task_result_does_not_clear_cancellation`
  reported `state: running` and `stop_reason: null` after a `finished` result on a scan cancelled
  with `operator-stop`, and `complete` was then derived from a scan nobody was running. Fix: a
  `cancelled` scan is held — the task is recorded and the scan's state and reason are preserved; a
  `stopped` scan is not in that set, because this build records that state for "no worker runs" and
  a spent budget there must still read `exhausted`. Pinned at the writer too
  (`a_late_task_never_moves_a_cancelled_scan`).
  **(2) A spent budget with only unjudged units reported no exhaustion.** RED:
  `cap_reached_with_unjudged_units_still_reports_exhaustion` (scoped to one subsystem so the plan
  holds one task) read `state: stopped` with a reason that never named the budget. Fix: work
  remaining counts planned or claimed tasks **and** planned units with no outcome, and the scan's
  `stop_reason` names both counts.
  **(3) A delta called its own progress "the baseline".** RED:
  `an_incomplete_delta_does_not_describe_its_progress_as_a_baseline` found "did not complete the
  baseline" in a delta's `incomplete_reason` while the referenced baseline scan was complete. Fix:
  the sentence says "this scan's own plan", and the redundant `origin` field is gone, so `mode` is
  the one statement of what a scan is and `baseline` the only object the word names.
  **(4) One fingerprint verified a sibling route.** RED:
  `evidence_of_one_fingerprint_does_not_cover_a_sibling_route` counted two `provenance: scan`,
  `state: current` rows where one unit had been judged. Fix: `SurfaceProjection::row` takes the
  inventory's evidence fingerprint and `scan_row` matches the full identity, path + symbol + check +
  fingerprint.
  **(5) A duplicate start ignored explicit limits, and a resume added a cap that narrows.** RED:
  `duplicate_start_cannot_silently_ignore_explicit_limits` got `duplicate: true` with the recorded
  1000/no-cap/2 while asking for 1100/8/3, and `resume_cannot_add_a_zero_seconds_limit` got exit 0
  with `budget_seconds: 0` written where the column was NULL, plus
  `a_resume_cannot_add_a_wall_clock_cap` and `a_duplicate_start_with_different_limits_is_refused`
  at the writer. Fix: the duplicate branch compares the explicit limits and refuses with
  `ScanLimitsDiffer` naming the recorded scan and both limit sets; a wall-clock cap on a scan that
  declares none is refused with `ScanSecondsUnbounded`, whose message says the scan can widen its
  token budget only. Both are exit 2, and the stored scan is unchanged in either case.
  GREEN: `cargo test -p reviewgraph --test scan` 18 passed; `cargo test -p reviewgraph-storage
  --test scan` 12 passed; `cargo test --workspace --no-fail-fast` 915 passed, 0 failed (906 before,
  plus the six CLI rows and three writer rows); clippy exit 0 with the baseline's fifteen warning
  locations and no new one (two `assert_eq!`-with-literal-bool warnings the new writer test
  introduced were rewritten rather than counted); `cargo fmt --check` clean. No commit.

- T5 — the scan report and the surface attribution (S18, D27–D30). `reviewgraph scan report <ID>`
  renders S18's list from stored rows in one derivation; schema 20 adds the three carried
  uncertainty columns; every surface row carries the scan whose promotion admitted it. The Pi tool
  the PRD names is not part of this cut (D29) and the doc says so rather than leaving an empty
  directory to be read as an oversight.
  **RED:** the eight CLI rows were written before the command existed and each failed on
  `error: unrecognized subcommand 'report'` — the construction RED for a new command — while
  `a_scan_row_names_the_scan_that_produced_it` failed on `row["scan"]` being `Null` where the scan
  id was expected, and the three storage rows failed to compile on
  `no field `inventory_truncated` on type `Scan`` and
  `missing fields `inventory_limit`, `inventory_reason` and `inventory_truncated` in initializer of
  `NewScan``, which is the API those rows require. Every overclaim row then passed on its first
  run against the completed code, so the RED recorded here is the construction RED plus the
  compile-time one — not a behavioural failure caught after the fact. Two of the new assertions
  were wrong about the fixture and were corrected in the test, not worked around in the code: the
  delta row first compared *unit* counts ("a delta plans fewer units than the whole tree"), which is
  false when the changed file grew — it carried 12 units against the baseline's 9 — so it compares
  **paths** (one against two), which is what "the delta's counts are the delta's" claims; and the
  coverage row built its `scan unit` arguments by inserting into the middle of them, which put a
  reason where a flag belonged.
  **Corrections to existing assertions**, each because the shape it pinned changed for a reason the
  document decided: `findings` is a section rather than the bare string `not_attempted` (two
  assertions), and `baseline` is an object rather than an id (two assertions, both still asserting
  that a delta names its baseline).
  GREEN: `cargo test -p reviewgraph --test scan` 26 passed; `cargo test -p reviewgraph-storage
  --test scan` 15 passed; `cargo test --workspace --no-fail-fast` 926 passed, 0 failed (915 before,
  plus the eight CLI rows and three storage rows); clippy exit 0 with the baseline's fifteen
  warning locations and no new one (three warnings the new rows introduced — a `len() > 0`, two
  `assert_eq!`-with-literal-bool — were rewritten rather than counted); `cargo fmt --check` clean.
  Migration-ladder fixtures moved to 20, and one deliberate rewind to 19 (`an_upgrade_from_nineteen_keeps_every_scan`)
  drops the three columns so the upgrade is observed rather than assumed. No commit.

- T5 round 1 — two defects, both in the report's own statements, each RED observed against the
  shipped build. **(1) A truncated scan called its plan the whole tree's.** RED:
  `a_bounded_unscoped_report_does_not_claim_the_whole_tree` (a 2005-file fixture, so the inventory's
  bound stops the read) found "a full pass over every in-scope unit … are the whole tree's" beside
  an uncertainty block reporting `truncated: true`, `limit: 2000` and five unread paths — two
  statements in one report contradicting each other. Fix: `covering(scan)` decides the sentence once
  (full + unscoped + untruncated is the only case that may say the tree's), and the same value
  supplies the truncation clause with the bound and the count of unread paths, pointing at
  `surface --ref <commit>` for the paths themselves.
  **(2) Stale judgements populated the current-coverage lists.** RED:
  `stale_outcomes_do_not_populate_current_coverage_details` (two units moved to an earlier check
  version through a raw connection) failed on `exclusions` holding the stale `not_applicable` and
  `unknowns.inconclusive` holding the stale `inconclusive`, while `coverage.stale` was 2 and both
  current buckets were 0. Fix: one `unit_current` predicate decides coverage, both lists and each
  unit row's new `stale` statement, so a stale judgement appears exactly once — in its row — and in
  `coverage.stale` alone. `report` and `status` are compared field by field in that test, so the
  two commands cannot report different arithmetic.
  GREEN: `cargo test -p reviewgraph --test scan` 28 passed (26 before, plus the two regression
  rows); `cargo test --workspace --no-fail-fast` 928 passed, 0 failed; clippy exit 0 with the
  baseline's fifteen warning locations and no new one; `cargo fmt --check` clean. No commit.

- T5 round 2 — one defect left, the same class as round 1 in the scoped case: the count and the
  pointer were about different sets. **RED:**
  `a_bounded_scoped_report_points_to_its_own_unread_paths` (2005 files in `src/many`, plus one in
  `src/early` so an out-of-scope path sorts first, scanned with `--scope src/many`) read the
  sentence's own backticked command, ran it, and compared what it lists with what the scope's
  surface read lists: the sentence counted 5 committed paths while the unscoped pointer listed 6
  (`left: ["src/many/file994.ts", …]`, `right: ["src/many/file995.ts", …]`). **Fix:** the scope moved
  into `Covering` beside the truncation, and the clause's command is
  `Covering::unestablished_command` — the same value that supplies the number, carrying the scan's
  own scope whenever it has one. The clause now also says which set it counts: every path the read
  could not establish (unread at the bound, in a language this build does not read, or unreadable),
  which is exactly the rows that command prints; the number was already the inventory's whole
  unknown count, so the wording and the pointer now agree with it instead of calling all of them
  "unread".
  GREEN: `cargo test -p reviewgraph --test scan` 29 passed (28 before, plus the scoped regression
  row); `cargo test --workspace --no-fail-fast` 929 passed, 0 failed; clippy exit 0 with the
  baseline's fifteen warning locations and no new one; `cargo fmt --check` clean. No commit.

## Verification

- T5 round 2 focused: `cargo test -p reviewgraph --test scan` — 29 passed, 0 failed (the scoped
  row above, which extracts the command from the sentence it is checking, runs it, and requires its
  paths to equal the scope's, so the number and the pointer cannot drift apart again).
- T5 round 1 focused: `cargo test -p reviewgraph --test scan` — 28 passed, 0 failed (the two
  verifier-authored regression rows: a bounded unscoped report that never claims the whole tree,
  and stale outcomes that stay out of the current-coverage lists, asserted with `report == status`
  and with the unit row as the one place staleness is stated).
- T5 focused: `cargo test -p reviewgraph --test scan` — 26 passed, 0 failed (the eight S18 rows:
  an incomplete item named with its reason, an empty uncertainty block for a whole read, truncation
  stated when the bounded read stopped, a delta naming its baseline and its own counts, cost never
  `0`, the coverage partition reconciling with the units, the scan id on an overlay row, and
  findings not attempted with their reason); `cargo test -p reviewgraph-storage --test scan` — 15
  passed (the report schema, the upgrade from nineteen keeping every scan and defaulting the new
  columns, and the writer carrying the plan's uncertainty).
- T4 round 1 focused: `cargo test -p reviewgraph --test scan` — 18 passed, 0 failed (the six
  verifier-authored regression rows — cancellation, duplicate limits, a zero-second resume, a
  delta's own progress, one fingerprint against its sibling, and exhaustion with unjudged units —
  plus the twelve from the first cut, four of whose assertions were corrected: three asserted the
  removed `origin` field, and one asserted that a single judgement covers *every* row of a check,
  which is the overclaim defect 4 names); `cargo test -p reviewgraph-storage --test scan` — 12
  passed (nine from the first cut plus the writer's cancellation hold, the duplicate-limits refusal
  and the unbounded-cap refusal).
- T4 focused: `cargo test -p reviewgraph --test scan` — 12 passed, 0 failed (the six named
  overclaim rows: hooks-and-reconcile starts no scan, a finished task judging nothing, a delta that
  is never full, a promotion on another tree refused and recorded, the overlay's `provenance: scan`
  and its staleness, and the AI-disabled run's `not_attempted`; plus the pinned tree, the configured
  base, a failed task, an exhausted budget, the delta plan's targets and `status` reading the same
  ledger); `cargo test -p reviewgraph-storage --test scan` — 9 passed (the schema and its upgrade
  from 18, the delta/baseline `CHECK`, the absent `complete` state, the `not_applicable` rationale
  `CHECK`, and the two writer guarantees with their own tests plus the plan-membership and
  resume-widening rules); `cargo test -p reviewgraph --test surface` — 39 passed, unchanged by the
  new `provenance` field.
- T3 round 2 focused: `cargo test -p reviewgraph --test map` — 15 passed, 0 failed (round 1's
  four defect tests and the one rule test carrying all five spelling cases),
  `cargo test -p reviewgraph-core --test mapper` — 2 passed, `cargo test -p reviewgraph --bin
  reviewgraph` — 1 passed, and `cargo test -p reviewgraph-storage --test annotations` — 8 passed.
- T3 round 1 focused: `cargo test -p reviewgraph --test map` — 14 passed, 0 failed (the four
  defects' tests included), `cargo test -p reviewgraph-storage --test annotations` — 8 passed, and
  `cargo test -p reviewgraph-core --test mapper` — 2 passed (the one commit rule and the citation
  that follows it). Each defect's RED is recorded in its Progress entry.
- T3 focused: `cargo test -p reviewgraph --test map` — 10 passed, 0 failed (one per rule (a) to (h),
  one for the restated rule (c), plus the empty-revision read and D3's candidate-scoped evidence
  test), and `cargo test -p reviewgraph-storage --test annotations` — 8 passed (the schema, the
  upgrade from 17, the two CHECK refusals, the writer's provenance, the duplicate, the unindexed
  revision and evidence resolution), and `cargo test -p reviewgraph-core --test contract` — 27
  passed (the tool table now names six contracts). RED for the ten CLI tests was observed together
  before the change: every one failed on the missing `map` subcommand.
- T1/T2 focused: `cargo test --test surface` — 39 passed, 0 failed, plus `cargo test -p reviewgraph
  --bin reviewgraph` — 1 passed, and `cargo test -p reviewgraph-core --test edges` — 1 passed: one
  test per rule (a) to (g) of T1, one per defect of round 1, round 2's byte-identity repro, one per
  rule (a) to (h) of T2, T2's two read tests, T2 round 1's six defect tests, round 2's three items,
  round 3's state pin (green on its first run, shown to fail under a loosened predicate) and round
  4's pair-and-edge accounting tests, each other with its RED observed against the build before its
  fix.
- Workspace: `cargo test --workspace --no-fail-fast` — 929 passed, 0 failed after T5 round 2 (one
  new row); 928 after T5 round 1 (two new rows); 926 after T5 (eleven new rows); 915 after T4
  round 1 (nine new rows); 906 before it. Earlier: 906 passed, 0 failed after T4 (818 on the
  base, seven for T1, nine for round 1, two for round 2, eight for T2, two for its read tests, six
  for T2 round 1, four for T2 round 2, one for round 3, three for round 4, eighteen for T3, six for
  T3 round 1, one for round 2 and twenty-one for T4); the known daemon flake did not fire. The
  migration-ladder fixtures were rewritten for nineteen, and one transient failure
  (`crates/storage/tests/transitions.rs::an_evidence_id_with_a_colon_is_always_a_commit_path_citation`,
  seen once in a full run and passing alone twice afterwards) is recorded as a flake, not a defect.
- `cargo clippy --workspace --all-targets` — exit 0 after T4 with the baseline's fifteen warning
  locations and no new one; the one the new CLI test file introduced (an unused `status` helper,
  before `status` was exercised) was removed by using it rather than counted. Earlier: exit 0,
  27 warnings after T3 as well (the four T3
  introduced — a `manual_contains`, a complex tuple type, an elidable lifetime in a test helper and
  two boolean `assert_eq!`s — were removed rather than counted), every one of them pre-existing and
  none in the files this cut adds to (`catalog.rs` digest helper, `native::surface`,
  `native::edges`, `Database::findings`, `stored_graph` and the projections, `reviewgraph surface`
  with `--depth`). No existing command, option, parser or helper was changed, so no differential
  re-check was owed; the one new warning T2 introduced (an elidable lifetime in a test helper) was
  removed rather than counted.
- `cargo fmt --check` — exit 0.
- Manual read of the report against a scratch fixture outside the worktree: a worktree-only route
  stays out of the inventory, an empty lane keeps its reason in JSON and in the human report, and a
  scoped pass reports `partial_scan` with its scope named. T2's manual read stored a graph revision
  with the three tables directly in the fixture's store: the human report printed the five `calls`
  edges, the `guarded_by` edge with its condition unknown, eight `checked_by` edges, both inferred
  edges with their bases, the summarised cycle, the unresolved call at its node, the four standing
  unknowns, the bound and both traces — and reported `graph_not_stored` on the same fixture before
  the rows were there.

## Log

- L1 — the request that opened this unit, verbatim:

```text
Feature: W9, Deep Scan and the attack surface map (PRD FR-24 and FR-25). First cut, task T1.

Work in /home/jona/dev/projects/reviewgraph-worktrees/deep-scan (branch feat/deep-scan, off main `6f579b2`). Stay inside this worktree, relative paths. Do NOT commit. Baseline: `cargo test --workspace` on main is 818 passing. CARGO_TARGET_DIR=/tmp/rg-w9-target only (one build dir, TMPDIR unset, /tmp is a small tmpfs shared with other jobs).

## First, the feature document — you draft it, the parent will review it
Create `odd/tasks/deep-scan.md` following the conventions of `odd/tasks/native-analysis-modules.md` and `odd/tasks/base-promotion.md`: a short header, then `## Specs` with numbered S# that quote **verbatim** from `PRD.md` FR-24 and FR-25 (the five lanes, the provenance vocabulary, the four coverage labels and their precedence, the edge names, the unknowns and bounded traversal wording, "explicit separate mode", the security default, the AI-disabled path, no automatic whole-repository sweep), then `## Decisions` D# for the choices you had to make, `## Tasks` T1..T5 with the route and spec links, and `## Log` with L1 = this request verbatim. Quote the PRD's own words; do not paraphrase a requirement into your own sentence.

## Then T1 only — the structural inventory and its provenance
1. A deterministic inventory of the repository at a pinned ref, read from committed blobs only: entry points (routes/handlers/CLI input/queue or webhook registrations you can establish mechanically, by the same classifier and code-only reading the shipped rules module uses), sinks (the dangerous shapes the rules catalog already knows, so do not invent a second catalog), assets/config (files the classifier calls configuration or data), and trust boundaries/controls only where you can establish them from a declared shape.
2. The five lanes of FR-24: Entry points, Trust boundaries, Access controls, Sinks, Security configuration, grouped by subsystem. A lane with nothing discovered is shown empty with a reason, never omitted.
3. **Provenance is the deliverable's heart:** every inventory entry records one of `reviewed_changes`, `repository_mapping`, `full_scan`, `partial_scan`, so nobody can read 100% of a known subset as repository-wide coverage. Name which of the four this first cut produces and why; never claim more than the scan read.
4. Coverage per applicable `(surface unit, check, evidence fingerprint, lens version)` rather than per file, with the four labels as PROJECTIONS derived from stored check state — `verified` only when all required scoped checks are currently complete with no unresolved finding, `unverified`, `stale`, `finding` — and the documented display precedence `finding > stale > unverified > verified`. A node can carry a finding and stale checks at once; show them independently. `not_applicable` requires a rationale and is excluded from the denominator. Report evaluated coverage and clean-current coverage separately.
5. Nothing here invents a second database: it is a projection over the existing structural, coverage and finding tables. State in the doc what you reused and what you added.
6. An explicit `reviewgraph` command to build and print the inventory for a ref, in the project's JSON envelope plus human output, with the provenance visible in both.

TEST FIRST, RED OBSERVED, one test per rule:
(a) the inventory of a fixture repository lists its entry points and sinks with provenance, grouped by subsystem, from committed content (not the worktree);
(b) an empty lane appears with its reason, and is never silently dropped;
(c) the four labels are projections: a unit with an open finding reads `finding` even when it also has stale checks, and the display precedence holds;
(d) `verified` requires all required scoped checks complete and no open finding — show the case that is one check short;
(e) `not_applicable` without a rationale is refused and excluded from the denominator when it has one;
(f) evaluated coverage and clean-current coverage are reported separately and differ in a fixture where they must;
(g) provenance is never stronger than what was read: a scan that read one subsystem never records `full_scan`.
Observe each RED for the right reason before the code.
Run focused files, then `cargo test --workspace --no-fail-fast`, `cargo clippy --workspace --all-targets`, `cargo fmt --check` with the target dir above. Known flake: crates/cli/tests/daemon.rs::the_last_reconciliation_survives_killing_the_process_and_starting_again; rerun alone before calling it a failure.

The four defect families this project keeps finding, as a checklist: (a) wording that claims more than the evidence proves — never "verified" for a subset, never "no findings" for "none found this run"; (b) a check that reads `passed` after contact; (c) absence confused with unreadability; (d) invalidation must declare everything the answer really reads.

Report: the feature document path and its task list, the provenance taxonomy as implemented, what you reused from the existing tables, per-row RED, files changed, GREEN counts, existing tests changed and why, every limit you had to name. No commit.

## Allowed edit surfaces
- odd/tasks/deep-scan.md
- crates/core/src/**
- crates/storage/src/**
- crates/cli/src/main.rs
- crates/core/tests/**
- crates/storage/tests/**
- crates/cli/tests/**
- docs/implementation-plan.md

## Limits on those surfaces
No new dependency, no network, no shelling out to project tooling, no executing project code. Do not change the five analysis modules' behaviour, the coverage gate, `FailedSupport` or schema 17 — a new column or a new schema version needs the parent's decision, so stop and report if you believe you need one. Do not implement FR-25's Deep Scan run itself in this task: T1 is the inventory, the lanes and the projections.
```
