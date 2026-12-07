# Base promotion

W10 of the implementation plan: when the tracked base reference advances, the engine re-anchors a
candidate's base and says which of its evidence still applies to the integrated tree. PRD.md FR-14.

## Quick path

One delivery.

| Delivery | What a reader can do afterwards | Tasks |
| --- | --- | --- |
| W10 | Promote a candidate's base along a fast-forward or a merge and read, in one report, which coverage kept, which checks must be judged again, and which findings and fixes were carried unchanged | T1 to T4 |

## Starting point (main `f97b7dc`, schema 16)

- A candidate pins `base_revision` and `base_commit_id` when it opens and nothing moves them
  afterwards; `open_candidate` on a branch that already has a candidate returns the stored row
  untouched, so an advanced base ref never re-pins it (`advancing_the_base_ref_leaves_a_stored_candidate_pinned`).
- Coverage is a current judgement per (candidate, check) with the symbols and path kinds it rests on.
  Its state — `current`, `stale`, `unreviewed` — is derived on every read from the judged commit and
  the pinned head, never stored twice (`coverage_staleness`).
- A finding carries a lifecycle `state` and a separate `verification_status`; a resolution is a
  reconcile `resolve` whose code-changed precondition is judged from the scope hashes recorded when
  the finding was first seen (`operation_refusal`).
- Git ancestry is already the engine's own question: `reviewgraph_core::git::is_ancestor` asks
  `git merge-base --is-ancestor`. Nothing reads a commit's parents.

## Specs

- S1 — FR-14: "When the tracked base reference advances, resolve the new tree and identify candidate
  evidence by ancestry, commit lineage, patch identity and affected symbol/flow fingerprints."
- S2 — FR-14: "Fast-forward and merge commits are the first supported promotion paths."
- S3 — FR-14: "Squash/rebase/cherry-pick may change SHA: `git patch-id --stable` and cumulative diff
  matching are discovery hints, not evidence of equivalence."
- S4 — FR-14: "Validate every promoted check against the final integrated tree, including new
  cross-candidate interactions, dependency versions, reachability and policy. Unknown equivalence
  causes invalidation, not promotion."
- S5 — FR-14: "Promote compatible passed/failed coverage and confirmed finding resolutions."
- S6 — FR-14: "Preserve existing open findings where their evidence remains applicable; carry
  unverified fixes as such."
- S7 — FR-14: "Mark changed or uncertain checks stale and schedule only necessary reconciliation work,
  subject to size/budget policy. For merges, reuse validated candidate coverage before calculating
  remaining review work."
- S8 — FR-14: "Keep candidate base revisions pinned until their own branch actually incorporates the
  new base. Reconcile rebase/merge events when observed, rather than altering candidate code."
- S9 — FR-14: "Handle force-push/divergent base history by building a new graph revision and
  validating reusable evidence; preserve historical revisions for audit."
- S10 — §11: "`0` success, `2` invalid usage, `3` not ready/pending, `4` incomplete/policy unmet,
  `5` runtime/integration failure." A command that prints a report but leaves work owed exits `4`,
  as `candidate close` already does.

## Decisions

- D1 — Classification is mechanical and only from Git ancestry (S1, S2, S3). The merge shape is
  asked first: an advance is a merge when the new base commit has more than one parent and the
  pinned base commit is one of them, and a fast-forward when the pinned base is an ancestor of the
  new base commit. The order matters because a merge whose parent is the pinned base is also its
  descendant, and the two shapes are reported apart. Everything else is refused. A `patch-id` or a
  cumulative diff is never consulted, and no code path in this slice computes one: a discovery hint
  that agreed with a guess would still be a guess (S3).
- D2 — The evidence a promotion reports is the store's own derived state, not a second record of it
  (S4, S7). After the base row moves, the promotion reads exactly what `coverage` and
  `candidate close` read: a judged unit is `current` when nothing it depends on moved between its
  judged commit and the pinned head, and `stale` otherwise, with the derived reason naming what
  moved. Keeping this derived means a later `coverage` read cannot disagree with the promotion
  report, and it needs no column: `SCHEMA_VERSION` stays 16 because schema 17 belongs to the
  native-analysis slice. The promotion is recorded by the base binding itself — `base_revision` and
  `base_commit_id` move in one transaction — and by nothing else. FR-14's "new cross-candidate
  interactions, dependency versions, reachability and policy" are only as validated as the
  dependencies a judgement records, which is the whole vocabulary this store has (named limit
  below).
- D3 — The base row moves only when the candidate's own branch already incorporates the new base
  (S8). When it does not, the promotion writes nothing, reports `pinned`, names the commit the branch
  is missing, and exits `4` (S10): the request was valid and the work is owed, so it is neither a
  refusal nor a success. No commit, ref or file of the candidate's code is written by this command,
  ever (S8).
- D4 — A promotion of a closed candidate is allowed and changes no lifecycle state (FR-11 keeps a
  closed candidate's evidence available for base promotion). What it reports is the same evidence
  statement, and the candidate row keeps its state and its closure reason.
- D5 — A promotion never rewrites a finding (S6). Open findings keep their state and their evidence;
  a resolution whose verification is confirmed stays confirmed; a fix whose verification is not
  confirmed is carried as unverified and is never counted as resolved. The report states, for every
  open finding, whether its own primary symbol spans still hold the code they were seen with at the
  head — a `no_baseline` scope counts as not established, because unknown equivalence invalidates
  (S4) and a promotion may not claim more than the rows say.
- D6 — Exit codes (S10): `2` for a revision that does not resolve and for an advance that classifies
  as neither path; `4` for a pinned candidate and for an applied promotion that leaves at least one
  judged check to be judged again; `0` when the base moved and every judged check kept; `5` for a Git
  or store failure. A refusal writes nothing, so the store hash of a refused promotion is unchanged.
- D7 — The command is `reviewgraph candidate promote --candidate <id> --to <ref>`, with `--repo`
  defaulting to the current directory and `--json`. It is a `candidate` subcommand because it edits
  one candidate's binding, it takes an explicit `--candidate` id for the same reason `candidate
  close` does (the PRD's "unambiguous targeting" rule: no command implicitly selects another
  candidate), and `--to` names the reference the base advances to rather than a base being re-pinned
  from scratch, which is what `candidate open --base` already means.
- D8 — Idempotence is a property of the stored base: a promotion to the commit the candidate already
  pins writes nothing and reports `unchanged` with the same report shape. A repeat can therefore be
  run by a daemon or a person without growing state.

## Tasks

- T1 — S1, S2, S3, S4, S10, D1, D6, D8 — Writer: resolve `--to`, classify the advance from Git
  ancestry (fast-forward, merge, or refusal naming both commits and the parents Git reported) and
  refuse an unclassifiable advance with `invalid_usage` before anything is written. Add
  `reviewgraph_core::git::parents` as the only new Git read.
- T2 — S4, S5, S6, S7, D2, D5 — Writer: the promotion report. One row per judged check (kept with its
  outcome, or stale with the derived reason naming what moved), one row per unreviewed check count,
  and the findings partitioned into preserved, confirmed resolutions and unverified fixes, with an
  `evidence_current` statement for each open one.
- T3 — S8, D3 — Writer: the pinned case. A branch that does not contain the new base changes nothing;
  the report says which commit it is missing and the command exits `4`.
- T4 — S10, D6, D7 — Writer: `candidate promote` with human and JSON output on the existing envelope,
  the CLI documentation, the implementation-plan row for W10 and the lifecycle paragraph that
  `candidate --help` and the store's own docs describe.

## Out of scope

- Squash, rebase and cherry-pick promotion (S2). Their SHA changes make equivalence a discovery
  question, and this slice deliberately has no machinery that could answer it.
- Building a new graph revision for a divergent base history (S9). A divergent advance is refused;
  the store already keeps one revision per commit, and no command rewrites history here.
- Cross-candidate evidence reuse. S7's "for merges, reuse validated candidate coverage" is honoured
  inside one candidate; reusing another candidate's coverage of a different change is a separate
  question with its own trust boundary.
- Cross-machine sync, export and import: the store is local to the clone (FR-14's last paragraph).

## Progress

- Cut decided; document written.
- T1 — `reviewgraph_core::parents` is the one new Git read; `Database::promote_candidate` resolves the
  reference, classifies the advance and refuses an unclassifiable one with
  `Error::BaseAdvanceUnclassified` before anything is written.
- T2 — `PromotionReport` carries the kept and stale checks from the store's own derivation and the
  findings in three sections; the CLI prints `candidate promote` in human form and on the existing
  envelope.
- T3 — the pinned case writes nothing, names the missing commit and exits 4.
- T4 — help text, this document, `docs/implementation-plan.md`, the `§11` proposed-command row in
  `PRD.md` and the store's own doc comment.
- RED observed before implementation: all eight rule tests failed on `unrecognized subcommand
  'promote'`. GREEN after: 8 CLI tests and 3 storage tests pass; the workspace suite is 704 passing
  (694 on the base plus ten new).
- Differential check of the shared code: `open_candidate`'s revision insert was extracted into
  `revision_id` and is now shared with the promotion. `candidate open` (first time, repeat with a new
  intent, refused base), `candidate status` (human and JSON) and `candidate close` of an unknown id
  produce byte-identical output, after normalizing the repository path and request id, and identical
  exit codes against a copy of the base commit.

## Named limits carried in

- A judgement depends on the symbols and path kinds its check's record declares. FR-14's "dependency
  versions, reachability and policy" are validated only where they show up in those dependencies;
  a dependency version that changed inside a manifest is a configuration path kind, not a parsed
  version comparison.
- The promotion report is derived from the current rows and is not itself stored: the store keeps no
  base-move history, so the previous base commit is only known to the command that moved it (and to
  the unreferenced `graph_revisions` row until collection reclaims it). A `base_promotions` row is
  what a later schema version should add; schema 17 belongs to the native-analysis branch, so this
  slice does not take that version.
- Only one candidate is promoted per invocation; a repository-wide "advance every candidate to the
  new base" sweep is not implemented.
- A branch whose history was rewritten so that its judged commit is no longer an ancestor of the head
  is not distinguished from an ordinary head advance: the derivation compares committed trees, not
  SHA lineage, so an identical tree keeps its coverage.

## Log

- L2 — the parent approved the one-line re-export of `parents` in `crates/core/src/lib.rs` (the private
  `mod git` needs it, and duplicating a Git-object boundary in the store to avoid it would be the worse
  code) and widened the surfaces to add that line and the `PRD.md` `§11` row. Both are in. Only the
  focused promotion suites and `cargo fmt --check` were re-run for them.
- L1 — the request that opened this unit, verbatim:

```text
Feature: base promotion (FR-14). This is W10 of the project roadmap, starting now in parallel with the native-analysis modules work.

Work in /home/jona/dev/projects/reviewgraph-worktrees/base-promotion (branch feat/base-promotion, off main f97b7dc). Stay inside this worktree, relative paths. Do NOT commit. Baseline: `cargo test --workspace` on main is 694 passing; use CARGO_TARGET_DIR=/tmp/rg-w10-target only (small tmpfs, one build dir, TMPDIR unset).

Read first: `PRD.md` FR-14 (line 362) and its bullets in full, `PRD.md` FR-02/FR-03 (candidate lifecycle and base pinning) and the exit-code table, then the existing code: `crates/storage/src/lib.rs` (candidate lifecycle, coverage units, findings, the catalog staleness machinery, `Database::open`), `crates/cli/src/main.rs` (candidate subcommands), and `docs/implementation-plan.md`. Also read `odd/tasks/native-analysis-modules.md` for the project's own conventions of spec/decision/limit writing and follow them in a new document `odd/tasks/base-promotion.md` (a short header, `## Specs` quoting FR-14's own words verbatim as S1..Sn, `## Decisions` D1..Dn, `## Tasks` T1..Tn, `## Log` with L1 = this request verbatim).

Scope for this task — FR-14's first supported promotion paths only: fast-forward and merge. Do not implement squash/rebase promotion, cross-machine sync, export/import, or force-push graph revisions beyond stating what happens (an unknown equivalence invalidates, it never promotes).

Deliver:
1. `reviewgraph candidate promote --candidate ID --to <ref>` (or the shape that matches the existing CLI conventions — state why) that advances a candidate's tracked base to a resolved new reference, and refuses with the project's exit codes when the move is not a fast-forward or a merge it can classify.
2. Resolution and classification: resolve the new base tree; classify the advance as fast-forward (old base is an ancestor of the new) or merge (the new base has two parents and the old base is one of them) — mechanically, from Git ancestry only. Anything else is refused, not guessed: `patch-id` and cumulative diff matching are DISCOVERY HINTS, never evidence of equivalence (FR-14 says so explicitly).
3. Evidence handling at promotion, each stated in the store and in the JSON report:
   - a check whose evidence still applies to the new base tree keeps its coverage, with the promotion recorded;
   - a check whose input moved becomes `stale` and is named;
   - open findings whose evidence remains applicable are preserved; resolutions that are confirmed stay confirmed; unverified fixes are carried as unverified, not as resolved;
   - a candidate whose own branch does not yet incorporate the new base keeps its base pinned (FR-14's bullet) — say what the command does in that case.
4. Unknown equivalence invalidates. When the engine cannot establish that evidence still applies, the unit becomes `stale` and the report names it; there is no "probably fine" path.
5. The report: a JSON envelope like the other commands, and human output naming what kept, what went stale, what was carried as unverified, and what the promotion cost in reconciliation work. Exit codes per the PRD table (a refusal is `invalid_usage`, a policy-incomplete promotion is `EXIT_INCOMPLETE`, a real Git failure is the runtime class).

TEST FIRST, RED OBSERVED, one test per rule:
(a) a fast-forward promotion keeps coverage whose evidence still applies and exits 0;
(b) a merge promotion (new base is a merge whose one parent is the old base) classifies as merge and keeps reusable coverage;
(c) a divergent advance (no ancestry relationship) is refused with `invalid_usage` and changes nothing: store hash identical, base revision unchanged;
(d) a check whose input moved becomes `stale` and is named in the report and the JSON;
(e) an open finding with applicable evidence is preserved; a confirmed resolution stays confirmed; an unverified fix stays unverified — three assertions;
(f) a candidate whose branch has not incorporated the new base keeps its base pinned, and the report says so;
(g) unknown equivalence: an advance the engine cannot validate invalidates rather than promotes (construct a case where ancestry says merge but the tree changed under a judged unit), with the unit `stale` and no coverage promoted;
(h) idempotence: promoting to the same base twice writes nothing the second time.

Also: update the CLI help and any docs that describe the candidate lifecycle, and add the promotion to the JSON envelope documentation if the project documents envelopes.

Full verification as usual: focused files, `cargo test --workspace --no-fail-fast`, `cargo clippy --workspace --all-targets`, `cargo fmt --check` with the target dir above. Known flake: crates/cli/tests/daemon.rs::the_last_reconciliation_survives_killing_the_process_and_starting_again; rerun alone before calling it a failure.

Report: the feature document path and its task list, the classification rule as implemented, per-row RED evidence, files changed, GREEN counts, existing tests changed and why, and every limit you had to name. No commit.
```
