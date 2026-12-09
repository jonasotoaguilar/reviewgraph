# Storage hygiene: recorded lineage and reads that leave no trace

Three items carried as one delivery and one PR. The PRD's `candidate_commits` table (§4), the
latent sidecar behaviour two read-only pre-checks inherited from `job submit` (FR-10's T3 note), and
the successful-read case that still converts a DELETE-mode store to WAL (`map show` and a
candidate-scoped `surface`, FR-24/FR-27).

B and C are delivered. **A is not deliverable in this build** and nothing was written for it: the
table the PRD names can be filled, but the consumer FR-12 names to validate against it does not
exist here, and a table no reader validates against is the second truth this project has spent two
sessions removing. D1 is the decision and the evidence; the last of its paragraphs is what a future
delivery needs to unblock it.

## Quick path

| Delivery | What a reader can do afterwards | Tasks |
| --- | --- | --- |
| A | Read, in D1, why the PRD's `candidate_commits` table is **not deliverable in this build** — the consumer FR-12 names has no command, no stored fix commit and no writer — and what a future delivery needs before it can be built | A1, A2 |
| B | Run `surface --candidate` and `rg_map_submit` and get a clean WAL store back as **one file** — for a refusal and for an ordinary successful read alike — while a live `-wal` keeps its frames and its sidecars | B1 |
| C | Read `map show` and a candidate-scoped `surface` against a DELETE-mode store and find it still in DELETE mode, byte-identical, because the projection is computed through a connection that cannot convert it — and against a clean WAL store and find it still one file, because every read the report performs is such a connection | C1 |

## Starting point (main `3b47a50`, schema 20, 949 passing)

- **A.** `candidates` records the branch (`branch_ref`), the base revision (`base_revision`), the
  base graph revision (`base_commit_id`), the head it was opened at (`head_commit`), the generation
  and the state (`crates/storage/src/lib.rs:181`). No migration creates `candidate_commits`: the
  PRD's §4 "commit lineage" is not stored anywhere. `core::reconcile::branch_membership`
  (`crates/core/src/reconcile.rs:869`) admits a commit by **reachability** from `branch_ref`, and its
  own doc comment says so — "nothing in this build stores the list of commits a candidate reviewed"
  (`:845`). `odd/tasks/fr10-foreign-commit.md` records the missing table as its pending T3.
- **B.** `open_read_only` (`crates/storage/src/lib.rs:12653`) is a plain read-only connection, and
  SQLite materialises `-wal` and `-shm` beside a WAL store when they are absent. `candidate_exists`
  (`:12681`, `surface --candidate`) and `annotation_admission` (`:12920`, `rg_map_submit`) still call
  it directly. `open_without_sidecars` (`:12839`) is the read that creates neither, and `job submit`
  was moved onto it when the same defect was found there.
- **C.** `surface_report` (`crates/cli/src/main.rs:6501`) and `map_show` (`:8411`) compute their
  projection through `Database::open` (`crates/storage/src/lib.rs:3520`), which runs
  `connect_with` (`:9894`) and therefore `PRAGMA journal_mode = WAL` before any read happens. So a
  store left in DELETE mode is rewritten by a command that only reads, and its bytes with it.
- Baseline: `cargo test --workspace --no-fail-fast` 949 passed.

## Specs

- S1 — PRD §4, logical database schema, verbatim:

  ```text
  | `candidates`, `candidate_commits` | UUID, branch, base revision, head, generation, state, commit lineage |
  ```

- S2 — PRD FR-12, verbatim: “`findings resolve` associates finding IDs with a fix SHA, explanation
  and evidence. Validate that the fix exists in the relevant candidate lineage.”

- S3 — PRD FR-11, verbatim: “A commit arriving after the pinned target is recorded and shown as
  unreviewed drift; it must not silently change the finalized report.”

- S4 — the Known-limit entry this delivery closes for B, `odd/tasks/fr10-foreign-commit.md`,
  verbatim: “**`candidate_exists` (`surface --candidate`) and `annotation_admission`
  (`rg_map_submit`) use the same read-only open and have the same latent sidecar behaviour.** They
  are different commands with their own tests, so they were not changed here;
  `open_without_sidecars` is the function to reach for when their turn comes.”

- S5 — the Known-limit entry this delivery closes for C, `odd/tasks/deep-scan.md`, verbatim:
  “**A successful `map show` and a candidate-scoped `surface` are not read-only behaviour.** Both
  open the store read-write, so `Database::open` sets `journal_mode = WAL` and a store left in
  DELETE mode is converted by a command that only reads. Refusals and duplicates are decided
  before the store is opened (D18) and leave the file byte-identical; this is the successful-read
  case that remains. The decision is to accept it for now: both commands need read-write for the
  projection they compute (`surface` loads the coverage and finding rows into a projection; `map
  show` reads through `Database`). The follow-up shape, when it is taken: a read-only projection
  path — every read these two perform expressed against a read-only connection, with the store
  left in the journal mode it was found in — which is a change to both commands at once, not a
  flag on one of them. The verifier's wording is the honest one: this is **not read-only
  behavior**.”

## Decisions made

- **D1 — A is not deliverable in this build, and the table is therefore not built.** S1 names the
  table and S2 names the consumer — `findings resolve`, which "validates that the fix exists in the
  relevant candidate lineage". The table itself is fillable: `candidate open` runs when a candidate
  is created, and Git can enumerate the commits of the branch history it was opened over. **The
  consumer cannot be delivered here**, and the evidence is four facts:
  1. There is no `findings` command. The command surface is `impact`, `size`, `candidate`, `gc`,
     `hooks`, `sync`, `daemon`, `job`, `router`, `worker`, `catalog`, `coverage`, `analysis`,
     `surface`, `scan`, `map` (`crates/cli/src/main.rs:99`–`:165`).
  2. The `findings` table has no fix-commit column (`crates/storage/src/lib.rs:431`–`:442`), and a
     fix is stored only as a reconciliation `resolve` transition, which carries no SHA
     (`promotion_findings`, `:3929`).
  3. The `finding_occurrences` and `resolutions` tables of the same PRD table row exist in no
     migration — the same absence, one row over.
  4. Nothing in the build validates a commit against a candidate's recorded lineage, so no existing
     consumer could be pointed at the table without becoming its second truth.

  So the two deliverable shapes were both rejected on their own terms, and the choice between them
  was the parent's: a table with a write path and no reader is the same defect as a table nobody
  fills, one table over; and building FR-12's `findings resolve` — its arguments, its fix
  association, its verification policy and its exit codes (PRD.md:435, PRD.md:354) — or S3's drift
  report turns a note into a feature inside a hygiene delivery. **The decision is to deliver A as a
  declared absence**, not as pending work: no migration, no `candidate_commits`, `SCHEMA_VERSION`
  stays 20, and `core::reconcile::branch_membership`'s reachability remains the only answer to "is
  this commit the candidate's".

  **What a future delivery needs to unblock it,** in the order that decides it: (a) a consumer that
  asks the question the table answers — FR-12's `findings resolve` (a fix SHA associated with a
  finding, plus its verification policy) or FR-11's drift report (commits reachable from the branch
  but absent from the recorded lineage) — with its exit codes and stored fields decided, since
  either one fixes what the rows must say; (b) the write path that keeps the rows truthful at every
  moment they claim: `candidate open` recording the reviewed span, plus whatever a base promotion
  or a reopened generation does to it; (c) the two questions then stated apart in one place —
  reachability *admits* a submission, the recorded list *reports* what was reviewed — so a reader
  cannot mistake one for the other. Until (a) exists there is no shape to decide (b) and (c)
  against, which is exactly why the table is absent rather than empty.
- **D2 — B is one substitution, in both functions, and the guarantee is the file set, not the
  index.** `candidate_exists` and `annotation_admission` now open through `open_without_sidecars`,
  which reads a WAL store whose `-wal` holds no frames `immutable=1` (no lock, no sidecar) and every
  other store read-only (it is not in WAL mode, or its `-wal` is already beside it). The measurable
  rule is the store's file set and the main file's bytes: a clean WAL store stays one file, a live
  `-wal` is neither checkpointed, truncated, deleted nor appended to, and `-shm` — the WAL index,
  which every reader moves — is present but never compared byte for byte.
- **D3 — C is a read-only projection handle, not a flag.** `Database::open_projection` opens an
  existing store through the same `open_without_sidecars`, refuses to create or migrate one, and
  answers `None` when the store has to be created or migrated, so the ordinary path still owns that.
  `map show` and the candidate-scoped branch of `surface` use it; the projection code itself is
  unchanged, because it was always read-only — only the connection it ran on was not. A store found
  in DELETE mode is left in DELETE mode, byte-identical where nothing else changed.
- **D4 — A successful read is now bounded by `immutable=1`'s snapshot rule, and the document says
  so.** The read that creates no sidecar on a clean WAL store takes no lock, so a write committed by
  another process between the header read and the open is not seen by that read. It is the
  consequence `job_admission` already accepted; it is now the consequence of a report too, and a
  report that misses the newest write states an older store rather than a wrong one.
- **D5 — One shipped acceptance is reversed, by name.** `crates/cli/tests/surface.rs`'s
  `a_refused_candidate_leaves_an_existing_store_byte_identical` ends by asserting that a successful
  candidate-scoped read leaves the store in WAL — that is S5's defect pinned as intended behaviour.
  The test keeps its refusal half unchanged and its successful-read half now asserts the truth C
  delivers. Nothing else about it is removed.
- **D6 — The guarantee is about every read a report performs, not about the connection it starts
  with.** Round 1 closed the projection's connection and declared a successful read sidecar-free;
  it was not. `surface_report` reads the store **twice** — once for the projection and once for the
  inventory's stored graph — and `stored_graph` was still a plain read-only connection, which
  materialises `-wal` and `-shm` beside a clean WAL store. The candidate-left file set showed it:
  a successful `surface --candidate` on a clean WAL store returned with three files, exactly as the
  control did, because the second read was never the one under test. So the rule is stated where it
  has to hold: **every read the command performs** uses `open_without_sidecars`, and the test is
  written against the command's observable result — the store's bytes and its file set after a
  successful read — instead of against the function that was meant to be the only reader.
  `stored_graph` moved onto that read, and the same result is pinned for `map show`, which has only
  the profile read and passed already: two commands, two tests, one rule.

## What was built

- **B — `candidate_exists` and `annotation_admission` read without sidecars.** Both call
  `open_without_sidecars` instead of `open_read_only`, and both doc comments now state what the read
  leaves behind: a clean WAL store as one file, a live `-wal` untouched. `open_read_only`'s own
  comment says which read is the one that creates nothing.- **C — `Database::open_projection`, and `stored_graph` on the same read.** A read-only handle to an
  existing store at this build's schema version, with the repository row read instead of upserted
  (`select_repository`) and no `ensure_modules`, no `migrate` and no journal-mode pragma. `map show`
  and the candidate-scoped branch of `surface` use it and fall back to `Database::open` only when a
  store must be created or migrated, which is a write either way. The report's own graph read,
  `stored_graph`, moved onto `open_without_sidecars` too (D6): it is a second read of the same store,
  and a report that reads twice owes the file set twice.
- **A — declared absent, nothing built.** D1 is the decision: no migration, no `candidate_commits`,
  no schema move. A future delivery's unblocking conditions are stated there.

## Tasks

- A1 — S1 — **Not deliverable in this build** (D1). Record the commits of a candidate's branch
  history when it is opened. Not built: no consumer exists to validate against the rows, and a
  table no reader validates is the second truth this delivery exists to remove. The schema move
  (20 → 21) is the first thing the future delivery that unblocks A costs.
- A2 — S2 — **Not deliverable in this build** (D1). The second consumer the FR-10 T3 note names,
  `findings resolve`, has no command, no fix-commit column and no writer in this tree.
- B1 — S4 — Done. `crates/storage/tests/candidates.rs::a_candidate_lookup_leaves_a_clean_wal_store_as_one_file`,
  `::a_candidate_lookup_keeps_a_live_wal_and_its_sidecars`,
  `crates/storage/tests/annotations.rs::an_admission_leaves_a_clean_wal_store_as_one_file`,
  `::an_admission_keeps_a_live_wal_and_its_sidecars`.
- C1 — S5, D6 — Done. `crates/cli/tests/map.rs::a_successful_map_show_leaves_a_delete_mode_store_alone`,
  `::a_successful_map_show_leaves_a_clean_wal_store_as_one_file`,
  `crates/cli/tests/surface.rs::a_candidate_scoped_surface_leaves_a_delete_mode_store_alone`,
  `::a_successful_candidate_surface_leaves_a_clean_wal_store_as_one_file` (which also stores a call
  the committed tree cannot resolve and asserts the report returns it, so a graph read that quietly
  answered nothing cannot pass on the file set alone), and D5's reversal in
  `::a_refused_candidate_leaves_an_existing_store_byte_identical`.

## Named limits

- **`-shm` is not compared byte for byte.** It is the WAL index and every reader moves its read
  marks, so a correct implementation cannot hold its bytes still. The tests compare the main file,
  the `-wal`, and the set of files present.
- **`immutable=1` is a snapshot without locks** (D4). A read that must create no sidecar cannot see
  a write committed after it opened, and a checkpoint completing during that read is not waited for.
- **A store this build must migrate is still converted.** `map show` and a candidate-scoped
  `surface` against a store at another schema version fall back to `Database::open`, which migrates
  it and sets WAL. That is a write command's cost, and it happens because the store's shape is not
  this build's to read as it stands.
- **The documents this delivery closed were updated by their owner, and the record here is the
  decision they point at.** The two Known-limit entries S4 and S5 live in
  `odd/tasks/fr10-foreign-commit.md` and `odd/tasks/deep-scan.md`, and so does the T3 row A closes;
  those edits are the owner's, and this delivery's surfaces do not include them. Where one of those
  files still carries a leftover fragment of the old wording, the authority is this document (D1–D6)
  and the source file's own owner applies the remainder.
- **A is not delivered, and that is a decision with a reason, not a queued task.**
  `candidate_commits` does not exist in this tree and no command reads a recorded lineage, because
  the consumer that would read it does not exist either (D1). `branch_membership`'s reachability
  remains the only answer to "is this commit the candidate's", and the two questions the future
  table must keep apart — reachability *admits*, a recorded list *reports* — are stated in D1 so
  the next reader does not build one believing it answers the other.

## Progress

- **B.** RED observed on the current code: `a_candidate_lookup_leaves_a_clean_wal_store_as_one_file`
  found `["reviewgraph.sqlite3", "reviewgraph.sqlite3-shm", "reviewgraph.sqlite3-wal"]` where one file
  was required, and `an_admission_leaves_a_clean_wal_store_as_one_file` found the same three on a
  second fixture. GREEN after the substitution: both pass, `crates/storage/tests/candidates.rs` 13
  passed and `crates/storage/tests/annotations.rs` 10 passed. PRESERVE: the two live-WAL tests
  (`a_candidate_lookup_keeps_a_live_wal_and_its_sidecars`,
  `an_admission_keeps_a_live_wal_and_its_sidecars`) passed before and after, which is what says the
  new read neither checkpoints nor truncates.
- **C.** RED observed on the current code: `a_successful_map_show_leaves_a_delete_mode_store_alone`
  failed on “a successful `map show` changed the store's bytes”,
  `a_candidate_scoped_surface_leaves_a_delete_mode_store_alone` failed the same way, and D5's
  reversal in `a_refused_candidate_leaves_an_existing_store_byte_identical` failed on “a successful
  read changed a DELETE-mode store's bytes”. GREEN after `Database::open_projection`: all three
  pass, and the 39 other `surface` tests and 15 other `map` tests are unchanged.
- **C, verification round 1 (D6).** The successful-read half on a clean WAL store was still wrong:
  `a_successful_candidate_surface_leaves_a_clean_wal_store_as_one_file` failed with
  `["reviewgraph.sqlite3", "reviewgraph.sqlite3-shm", "reviewgraph.sqlite3-wal"]` where one file
  was required, while the store's bytes were unchanged — a second read of the same store, not a
  write. Green after `stored_graph` moved onto `open_without_sidecars`; the same result for
  `map show` (`a_successful_map_show_leaves_a_clean_wal_store_as_one_file`) passed on the first run,
  because that command reads the store once and that read was already fixed.
- **C, hardening row.** D6's test now proves the second read **returns** the stored graph, not only
  that it leaves the file set alone: the row stores a definition (`src/base.ts#StoredOnlyMarker`) and
  a `resolved_calls` row the committed tree cannot resolve, then asserts `graph.stored` and an edge
  onto that definition. Neither name exists anywhere else in the tree, so the assertion can only be
  satisfied by the stored read. Proved non-vacuous by pointing the fixture at a commit that holds no
  rows: the same test then failed on `graph.stored` (`Bool(false)` where `true` was required) and
  passed again once the fixture named its own head. No new test case; the row grew.
- **A.** Declared absent, nothing built (D1). Nothing in this delivery moves the schema:
  `SCHEMA_VERSION` stays 20, and `crates/storage/tests/annotations.rs::the_store_reaches_the_annotation_schema`
  keeps asserting 20 because 20 is what this build reads.

## Verification

- `cargo test --workspace --no-fail-fast` — 957 passed, 0 failed, 56 test binaries (baseline 949: the eight added tests are the four named in B1, the four in C1, and D5 changed an assertion rather than adding a case).
- `cargo clippy --workspace --all-targets` — 15 warning locations, the pre-existing set; none of
  them in the code this delivery touched.
- `cargo fmt --check` — clean.
- `CARGO_TARGET_DIR=/tmp/rg-target`, `TMPDIR` unset, no new dependency, no network.

## Log

- L1 — the request that opened this unit, verbatim:

```text
pr y merge de todo
single pr nomas
```

- L2 — the decision round that closed this unit, in summary: B and C as described above; A is
  **not deliverable in this build** and is delivered as a declared absence rather than as pending
  work, because the consumer FR-12 names has no command, no stored fix commit and no writer, and a
  table no reader validates against is exactly the second truth this project has been removing.
  Nothing in this delivery moves the schema.
