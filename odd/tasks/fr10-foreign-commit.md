# A commit outside the candidate's branch

The last open item on the roadmap: `job submit` accepts any commit that resolves, including one that
is not in the candidate's own history, and stores a promise to review it. PRD.md FR-10, §4, FR-11,
AC-02, AC-03.

## Quick path

Two deliveries, one rule.

| Delivery | What a reader can do afterwards | Tasks |
| --- | --- | --- |
| T1 | Ask for a job on a commit of another branch and be refused, with the candidate, the commit and the branch named, and nothing written — through the command and through the store alike | T1, T2 |

## Starting point (main `012b87a`, schema 20)

- The defect is recorded, still open, in `odd/tasks/finding-reconciliation.md` under its named
  limits: “`job submit` accepts a commit that is not on the candidate branch. FR-10 judges a
  candidate at its pinned head; this predates the slice and is open.”
- `candidates` records the branch (`branch_ref`, `lib.rs:184`), the base revision (`base_revision`,
  `:185`), the base graph revision (`base_commit_id`, `:186`), the head it was opened at
  (`head_commit`, `:187`), the generation and the state. The PRD's `candidate_commits` table — §4's
  “commit lineage” — **does not exist** in any migration: no commit list is stored.
- `jobs` stores `candidate_id`, `commit_sha`, `generation` and `kind` (`lib.rs:313`–`328`) with
  `UNIQUE (repository_id, candidate_id, commit_sha, generation, kind)` and no relation between
  `commit_sha` and the candidate.
- `core::git::is_ancestor(repo, ancestor, descendant)` already exists (`git.rs:613`) and is the one
  Git read an ancestry rule needs. `pinned_head` (`lib.rs:11103`) already reads the candidate's head
  as `branch_ref^{commit}` — live, not the stored column — which is the shape a branch membership
  rule would follow.

## Specs

- S1 — §4: “**Candidate:** stable UUID, associated with a repository, full branch ref, base
  revision, current committed head, review generation and lifecycle state. One active candidate per
  branch initially; historical candidates remain queryable.”
- S2 — §4: “**Commit:** immutable execution boundary. Every job binds a commit, parent/base,
  candidate generation, evidence fingerprint and policy version.”
- S3 — FR-10: “Jobs carry a lease, attempt ID, immutable SHA, candidate generation and evidence
  hash.”
- S4 — FR-11, `open`: “Automatic semantic review of admitted commits; native analysis and
  structural indexing active”.
- S5 — FR-11: “A commit arriving after the pinned target is recorded and shown as unreviewed drift;
  it must not silently change the finalized report.”
- S6 — FR-12: “Validate that the fix exists in the relevant candidate lineage.”
- S7 — §4 schema: “| `candidates`, `candidate_commits` | UUID, branch, base revision, head,
  generation, state, commit lineage |”
- S8 — AC-02: “Commit A, B, C from Pi or terminal | Correct branch candidate, immutable evidence, no
  blocked developer loop”.
- S9 — AC-03: “Two linked worktrees and two sessions | Shared repository database, distinct branch
  candidates, no session-dependent attribution”.
- S10 — §11: “Commands must never implicitly select another repository or another candidate.”
- S11 — §11: “Recommended exit codes: 0 success, 2 invalid usage, 3 not ready/pending, 4
  incomplete/policy unmet, 5 runtime/integration failure.”

## The defect, reproduced (main `012b87a` binary, `/tmp/rg-bin/w9-t5r3`)

```text
$ git init -b main; commit base 5b130b0; reviewgraph candidate open --base 5b130b0
$ git checkout -b side; commit "a commit on a side branch" -> 4229711; git checkout main
$ reviewgraph job submit --candidate 0d2dca00-… --commit 4229711 --kind review --json
exit 0
{"ok":true,…"job":{"candidate_id":"0d2dca00-…","commit":"4229711d…","generation":1,
 "kind":"review","state":"queued","attempts":0,…},"duplicate":false}
$ git merge-base --is-ancestor 4229711 main  ->  not an ancestor
```

The stored rows prove the promise was made: one `jobs` row
`('606ce50d-…', '0d2dca00-…', '4229711d…', 'review', 'queued', 1)`. The candidate is
`refs/heads/main` with base and head `5b130b0`, and `4229711` is reachable from neither.

## Where acceptance was decided (main `012b87a`)

- Command: `reviewgraph job submit --candidate <ID> --commit <SHA> --kind <KIND>`
  (`crates/cli/src/main.rs:1843` → `submit_job`, `:2683`).
- The CLI resolves the commit before touching the store (`:2697`): that proves the commit **exists**,
  nothing about the candidate. The empty-kind check beside it (`:2686`) is the only input rule
  today.
- `Database::submit_job` (`crates/storage/src/lib.rs:4323`) then reads the candidate's `generation`
  (`candidate_generation`, `:10273`, `SELECT generation FROM candidates WHERE …`) and inserts the job
  (`insert_job`, `:10309`, `INSERT INTO jobs … VALUES (…, ?4 commit_sha, …)`, `:10318`).
- **The comparison that is missing:** nothing compares `commit` with `branch_ref`, with
  `head_commit`, or with the base. `candidate_generation` returning a row is the whole candidate
  check, so "the candidate exists" is read as "the commit belongs to it".
- The only other writers of `jobs` are internal and inherit an admitted commit:
  the router's lens jobs (`:5449`) and the verify jobs (`:10449`) both pass `job.candidate_id` and
  `job.commit` from a parent job. One refusal at the entry point covers them.
- The branch identity **is** recorded (`branch_ref`), but the commit lineage is not: no
  `candidate_commits` table exists, so "on the candidate's branch" cannot be a stored list today.
  The honest readings available are:
  1. **Reachable from the branch** — `is_ancestor(repo, commit, branch_ref)`: membership of the
     branch's history as Git knows it now. Accepts a commit the developer made after `open` (S5
     requires that it be *recorded*, not refused) and a commit the branch merged from elsewhere
     (it is part of the branch's history).
  2. **Within the recorded span** — the commit is in `base_revision..head_commit`: membership of
     what was reviewed when the candidate was opened. Refuses a commit made after `open` until a
     reconciliation moves `head_commit`, which contradicts S5's "recorded and shown as unreviewed
     drift".
  3. **Equal to the pinned head** — refuses everything but `head_commit`; same contradiction,
     and it would also refuse the base commit itself.
  4. **The ref the candidate was opened on** — this is what `branch_ref` records, so this reading
     *is* 1 with Git asked for the history rather than a second ref column.

## Decisions made

- **D1 — “The candidate's branch” is reachability from `branch_ref`.** A commit belongs to the
  candidate when it is reachable from `candidates.branch_ref`, decided with the existing
  `core::git::is_ancestor`. Reachability, not lineage, is what this build can honestly decide: no
  `candidate_commits` table exists, so there is no stored list to compare against, and reading 2
  (the recorded `base..head` span) and reading 3 (equality with the pinned head) both refuse work
  S5 admits. Reading 4 (the ref the candidate was opened on) is reading 1. T3 — recording
  `candidate_commits` — is what would make lineage itself a stored fact; until then the store says
  what it can prove and no more.
- **D2 — The refusal exits 2.** The commit is real but is not this candidate's input, and nothing
  is written. Exit 4 would claim the candidate's policy has unfinished work, which it does not.
- **D3 — An unknown candidate also exits 2, a behaviour change.** Before this unit an unknown
  candidate was `Failure::runtime` (exit 5) while an unknown revision was exit 2 in the same
  function: two answers to one question — *is this input usable?* — and only one of them honest.
  Exit 5 means a runtime or integration failure, and a caller who names a candidate this
  repository does not hold chose a name that cannot be used. All three refusals (`unknown
  revision`, `unknown candidate`, `commit not in the branch`) are invalid usage with exit 2, and a
  fourth consequence follows: a refusal in a repository with no store no longer creates one,
  because a store that does not exist holds no candidate.
- **D4 — The refusal is decided before `Database::open`.** `job_admission` asks the store and Git
  through a read-only connection, `candidate_exists` being the shipped precedent: three answers,
  and a read that cannot establish anything falls back to the ordinary path rather than refusing
  something real. A refusal therefore leaves the store byte-identical and adds no sidecar. The
  writer asks the same question again, so a library caller cannot bypass it. The T4 Known limit
  about a successful read converting the store to WAL is separate and stays accepted.

## What was built

- **One rule, in core.** `core::reconcile::branch_membership(repo, commit, branch_ref, recorded_head)`
  answers `BranchMembership::{In, Out, Unestablished}`. The branch ref is resolved first, so a
  branch that moved on since `open` still decides (that is S5's admitted drift); when the ref no
  longer resolves — merged and renamed, or deleted — the recorded head stands in for it, because
  that is the history the candidate actually reviewed; when neither resolves the answer is
  `Unestablished`, never `In`, so nothing is admitted on a guess.
- **The pre-check.** `reviewgraph_storage::job_admission(repo, candidate, revision)` returns
  `JobAdmission::{Unknown, Refused, Ready { commit }}` and decides every question the command asks
  in one read: the candidate and the branch it recorded, the commit the revision names (Git), and
  whether that commit is in the branch's history (Git). `Ready` carries the resolved commit, so the
  command resolves it once. A refusal carries the store's own error, so there is one message for
  the two layers.
- **A read that leaves the store alone.** `open_without_sidecars` opens the store for that read:
  when the store is in WAL mode and its `-wal` holds no frames, the main file is the whole database
  and it is opened `immutable=1` — no lock, no sidecar — because SQLite otherwise materialises
  `-wal` and `-shm` beside a store found as one file. Every other store is opened read-only, and
  creates nothing because either it is not in WAL mode or its `-wal` is already beside it.
- **The writer.** `Database::submit_job` reads the candidate's generation, `branch_ref` and
  `head_commit` in one row (`candidate_scope`) and refuses with
  `Error::JobCommitNotOnBranch { candidate, commit, branch }` or
  `Error::JobBranchUnestablished { candidate, commit, branch, head }`. The three refusals that were
  not in that shape yet — `JobCandidateNotFound { candidate, commit }`,
  `JobRevisionNotCommit { candidate, revision, branch }` and
  `JobHistory { candidate, commit, branch, error }` — name the same three facts, so a caller never
  has to guess which of them was wrong. The history read's failure is one of them: it is Git's
  question, so it is decided here and not by a path that has already opened the store.
- **The command.** `job submit` asks `job_admission` before `Database::open`, and maps
  `JobCandidateNotFound`, `JobRevisionNotCommit`, `JobCommitNotOnBranch` and
  `JobBranchUnestablished` to exit 2 (`job_storage_failure`, the shape `scan_storage_failure` and
  `candidate_failure` already use); `JobHistory` stays a runtime failure, exit 5, decided before
  the store is opened. `--commit`'s help text states the constraint.

## Tasks

- T1 — S1, S2, S3, S4, S5, S8, S9, S10, S11 — Done. The writer refuses a job for a commit that is
  not reachable from the candidate's recorded branch, naming the commit, the branch and the
  candidate, and writes nothing. Covered by
  `crates/storage/tests/jobs.rs::the_writer_refuses_a_commit_of_another_branch`,
  `::the_writer_admits_a_commit_behind_the_branch_tip` and
  `::the_writer_refuses_when_the_branch_and_head_are_unresolvable`.
- T2 — D4 — Done. The same refusal through a read-only pre-check
  (`reviewgraph_storage::job_admission`), so a refused submission leaves the store byte-identical
  and creates no store; the byte-identity is asserted in
  `crates/cli/tests/job.rs::a_commit_on_another_branch_is_refused_and_writes_nothing`,
  `::a_commit_ahead_of_the_head_and_unreachable_is_refused`,
  `::a_commit_reachable_from_the_base_but_not_the_branch_is_refused`,
  `::an_unknown_candidate_is_refused_with_exit_two`,
  `::an_unresolvable_branch_and_head_is_refused_by_name` and `::a_refusal_creates_no_store`.
- T3 — S6, S7 — **Not deliverable in this build**, decided in `odd/tasks/storage-hygiene.md` (D1). `candidate_commits` is the PRD's §4 table and `findings resolve` is its consumer, but this build has no `findings` command, no fix-commit column on `findings`, and none of the `finding_occurrences`/`resolutions` tables FR-12 implies, so a stored lineage would have no reader that validates against it. No migration was added and `SCHEMA_VERSION` stays 20; `branch_membership`'s reachability remains the only answer. D1 states what a future delivery needs before the table can be built.

## Named limits

- **The revision and candidate refusals now read the store to name the branch.** An unknown
  revision used to be refused before anything touched the store; it is refused the same way, but the
  branch in its message comes from a read-only store read, so the answer costs one read. A store
  this build cannot read at its version answers `Unknown`, and the command then refuses the
  revision with the candidate named and the branch stated as unread.
- **The empty-kind refusal names the kind only.** It is decided before any store read and before any
  revision is resolved, so naming a branch there would mean opening the store for a malformed flag.
  It is a refusal *about the flag*, and the caller cannot mistake which fact was wrong.
- **`candidate_exists` (`surface --candidate`) and `annotation_admission` (`rg_map_submit`) no longer leave a sidecar; their turn came in the storage-hygiene delivery.** Both read through `open_without_sidecars`, the function this entry named: a WAL store whose `-wal` holds no frames is read `immutable=1` and stays the single file it was, every other store is read read-only and needs no sidecar, and a live `-wal` keeps its frames and its `-shm` exactly as found. That holds for a refusal and for an ordinary successful read alike. `odd/tasks/storage-hygiene.md` (D2, B1) is the decision and the tests; `-shm` is the WAL index, so it is asserted present and never compared byte for byte.
  same read-only open and have the same latent sidecar behaviour.** They are different commands with
  their own tests, so they were not changed here; `open_without_sidecars` is the function to reach
  for when their turn comes.
- **`immutable=1` is a snapshot without locks.** If another process writes between the header read
  and the open, the admission can read the state before that write. The consequence is bounded to a
  refusal (which a caller retries) or to `Ready`, which the writer re-checks under a write
  transaction before storing anything.

## Progress

- T1, T2 — delivered, uncommitted at the time of writing (main `012b87a`, schema 20). Every rule
  had a RED observed before the code that satisfies it: the seven refusal tests failed on exit
  codes (`Some(0)` for a foreign commit, `Some(5)` for an unknown candidate, `Some(5)` for a
  refusal that created a store) and the two writer tests failed with a stored job returned where a
  refusal was required. GREEN: `crates/cli/tests/job.rs` 21 passed, `crates/storage/tests/jobs.rs`
  12 passed, workspace 943 passed / 0 failed (baseline 929). PRESERVE: the two acceptance tests
  (`a_commit_in_the_branch_history_is_accepted`, `a_repeated_submission_is_a_duplicate_and_writes_nothing`)
  passed before and after, and the pre-existing job, coverage, reconciliation and transitions
  suites keep their behaviour; two fixtures in `reconciliation.rs`/`transitions.rs` that stored a
  legacy job row (a symbolic commit, a 64-hex id Git does not have, another branch's commit) now
  write the row through the store and move it afterwards, because the store no longer writes those
  rows — exactly the "an older build stored this" case those tests are about.
- Verification round 1 (`bd4efd7`): three defects, all in the refusals' own hygiene, repaired with
  a RED observed for each.
  1. **A history Git could not read was decided after the store was opened.** The admission handed
     that case back as `Unknown`, so the ordinary path opened the store for writing and answered
     from there; on a store left in rollback mode it came back in WAL mode with different bytes.
     The history question is Git's and needs no database, so `job_admission` now answers it with
     `Refused(Error::JobHistory …)` and the store is never opened. RED:
     `an_unreadable_history_is_refused_without_opening_the_store` failed on "the store is
     byte-identical"; `an_unreadable_history_is_a_refusal_and_not_an_unknown` failed on `Unknown`.
  2. **A refusal left `-wal` and `-shm` behind on a WAL store.** A read-only connection materialises
     both when they are absent, so a store found as one file was left as three. `job_admission` now
     reads a WAL store whose `-wal` holds no frames `immutable=1`, which creates neither. RED:
     `a_refusal_leaves_the_wal_store_with_no_sidecar` found
     `["reviewgraph.sqlite3", "reviewgraph.sqlite3-shm", "reviewgraph.sqlite3-wal"]` where one file
     was required. **What cannot be promised:** a `-wal` with uncheckpointed frames whose `-shm` is
     missing. Reading that store means rebuilding the index, which creates `-shm`, and no clean
     close produces the state — a live WAL always has its `-shm`. The other two answers — a store
     that is not in WAL mode, and a WAL store whose `-wal` is present — create nothing at all.
  3. **The unknown-revision and unknown-candidate refusals named one fact.** Both now name the
     commit (or the revision as supplied), the branch and the candidate; where the branch cannot be
     established — there is no candidate row to record one — the refusal says so and why. RED:
     `every_refusal_names_the_commit_the_branch_and_the_candidate` failed on "unknown candidate
     omits the commit".
- T3 — pending, as its task says.

## Verification

- `cargo test --workspace --no-fail-fast` — 949 passed (the live-WAL hardening test is new), 0 failed (24 CLI job tests, 14 storage job
  tests; baseline 943).
- `cargo clippy --workspace --all-targets` — 15 warning locations, the same pre-existing set as
  before this unit; no new location. The `Error` enum is the one thing that can move this number:
  a variant carrying a `reviewgraph_core::Error` inline pushed it past `clippy::result_large_err`
  and produced 279 new warnings, so `JobHistory` boxes its cause.
- `cargo fmt --check` — clean.
- `CARGO_TARGET_DIR=/tmp/rg-target`, `TMPDIR` unset, no new dependency, no network.

## Log

- L1 — the request that opened this unit, verbatim:

```text
el abierto FR-10 (un commit fuera de la rama del candidato se acepta)
```

- L2 — the decision round that authorised T1 and T2, in summary: D1 reachability from `branch_ref`;
  D2 exit 2; D3 the unknown candidate becomes exit 2 too, named in the document as a behaviour
  change of the exit code; D4 yes to the read-only pre-check, with `candidate_exists` as the
  precedent and an unanswerable read falling back to the ordinary path; T3 stays a follow-up
  because `candidate_commits` is a schema move and `findings resolve` is not blocked by FR-10.

## Named limits

- A live WAL's `-shm` is the WAL index, not data: every reader moves its read marks. A refusal is therefore measured by the main file, the `-wal` and the set of files present, never by `-shm`'s bytes — no correct implementation can hold those still.
- `candidate_exists` (`surface --candidate`) and `annotation_admission` (`rg_map_submit`) were moved onto `open_without_sidecars` by `odd/tasks/storage-hygiene.md` (D2, B1): a refusal and an ordinary successful read each leave a clean WAL store as one file, and a live `-wal` keeps its frames and its sidecars. Fixed there, not left latent here. and have the same latent sidecar behaviour this round fixed for `job submit`. `open_without_sidecars` is the function to reuse when their turn comes. Reported, not silently fixed.
