# Finding reconciliation

W5 of the implementation plan: a reviewer judges a change on its own evidence before it may see history. PRD.md FR-27, AC-34 to AC-39.

## Specs

- S1 — FR-27: “The daemon persists that analysis and only then unlocks history for this job.”
- S2 — FR-27: “Historical findings stay inaccessible until the analysis is recorded. A query before that point fails and is recorded as a protocol violation.”
- S3 — FR-27: “The reviewer ... receives only the findings whose scope intersects this commit ... The complete candidate history is never sent, and the selection is computed by the engine from the graph, not chosen by the model.”
- S4 — FR-27: “When no related finding exists, step 2 returns an empty set and reconciliation is skipped; the analysis still stands as recorded.”
- S5 — FR-27: “Absence of a finding in a later review is never a resolution.”
- S6 — FR-27: “Every operation is validated against the pinned commit SHA and the evidence fingerprint ... Stale results are retained as history and never applied.”
- S7 — FR-27: “A proposed operation is a request, not a mutation.”
- S8 — FR-27: “At finalization the orchestrator receives the findings that remain pending plus a summary of the findings resolved automatically, with their evidence.”

## Tasks

- T1 — S1, S2, S4 — Writer: record the analysis and gate history on it; a query before it is refused and logged as a protocol violation.
- T2 — S3 — Writer: select related findings from changed and impacted symbols of the pinned commit; empty set skips reconciliation.
- T3 — S5, S6, S7 — Writer: persist proposals and apply validated operations with SHA and fingerprint checks.
- T4 — S6 — Writer: history of every transition with evidence and reason.
- T5 — S8 — Writer: finalization output of pending findings and a summary of auto-resolved ones.

## Progress

- T1, T2 — delivered, `efb38df`, `57785be`, `7ecd46c`; verified three times, the first two rejected. Defects found and fixed: the gate was keyed by job and not by claim, so a replacement reviewer inherited the unlock; selection was by file and followed callers only; it needed a graph nothing populated; a refusal created the store; a symbolic commit drifted after the analysis was recorded.
- T3, T4, T5 — pending.

## Named limits

- The engine proves a necessary condition only: the scope's committed bytes changed, disappeared, or came back. A comment-only or whitespace change satisfies it, and a change from `-1` to `-2` satisfies it. Whether the change is a fix is the independent challenge of FR-23, W7.
- `obsolete` rests on the scope symbols disappearing and on their text not reappearing elsewhere. A rename with the same body is caught; a rename plus an edit is not.
- A citation proves that an exact, in-scope regular-file entry exists in the pinned tree and, for `obsolete`, that the path was a regular file at the scope's seen commit. It does not prove the reviewer read it or that the defect is fixed.
- `create` deduplicates against what the claim was shown, of this candidate or another. A candidate whose only match is another candidate's finding owns no row for it until W10 promotes or reconciles across candidates; the refused create keeps `duplicate_of` so finalization can cite it.
- A refusal or stale report never carries state of a finding the claim was not shown. A stale report does carry the current fingerprint of one it was shown, because the reviewer already held that finding and needs to know its view is out of date.

- Findings are read live at each `rg_related` call, so a finding recorded after the analysis appears on the next query. The graph scope is pinned; the finding set is not.
- Indirect dependency traversal stops at depth 2. A relevant flow longer than that is not selected.
- `job submit` accepts a commit that is not on the candidate branch. FR-10 judges a candidate at its pinned head; this predates the slice and is open.
- The lease token is stored in plain text in `jobs.lease_token` since schema 9. No worker tool reads the store.
- A refusal on a schema-10 store upgrades it to 11 first, because knowing the job requires the store.
- A store created by `efb38df` advertises schema 11 without the `attempt` column and must be recreated; nothing ships it.
- History is gated by the engine, not by the filesystem: a process that opens the SQLite file directly is outside the gate.
