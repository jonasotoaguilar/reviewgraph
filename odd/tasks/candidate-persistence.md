# Candidate persistence
Seventh native slice, W1 of the implementation plan: a repository database and candidate identity that survive restarts.
Product requirements: PRD.md, §4 and FR-10.

## Specs

- S1 — §4: “The daemon owns orchestration and persistent writes.” and “Store database and artifacts under the resolved common Git directory, e.g. `<git-common-dir>/reviewgraph/`. Use secure permissions, WAL, foreign keys, migrations, bounded transactions and one coordinated logical writer.”
- S2 — §4: “A candidate: stable UUID, associated with a repository, full branch ref, base revision, current committed head, review generation and lifecycle state.” and “Advancing the base must not silently change an existing candidate’s effective code or coverage.”
- S3 — §4: “**Pi session:** optional provenance and UI association only, never the identity of a candidate or job.”

## Tasks

- T1 — S1–S3 — Writer: storage crate with schema version 1, migration, candidate identity, and the `candidate open`/`status` commands — `39eb57f`, `c891bc7`, `87ff888`; verified.

## Log

- L1 — “suma eso al plan y prd, luego reanuda el punto que ibas”
- L2 — Only identity and pinning ship here. Graph rows, jobs, findings and coverage come in later workstreams and are not created speculatively.
- L3 — Parent probes on scratch repositories: a candidate opened at base `ef22ad8` kept that base after main advanced to `0baec6b`; reopening the same branch left two candidates total, not three; a separate clone resolved its own database with zero candidates.
- L4 — Slice boundary: this unit added 1,798 lines including tests and lockfile. It is the first storage slice; `candidate close`, retention and graph persistence remain in W1.
- L5 — The worker's differential check compared seven `impact` invocations against the previous commit: identical stdout with request ids removed, identical stderr and exit codes.
- L6 — Independent verification of `39eb57f` found two S1 defects: four concurrent first opens on a fresh repository failed 17 times out of 32 with `table repositories already exists` or `database is locked`, and a store directory pre-created 0755 stayed 0755. The version was read outside the migration transaction, permissions were only set at creation.
- L7 — Fix in `c891bc7`: the version is read inside the immediate transaction, busy and locked databases retry for about a second, the directory is forced to 0700 on every open, and `candidate open` resolves branch and base before the store exists so a rejected request leaves nothing behind. Regressions cover eight rounds of four parallel processes, the pre-created directory, and the rejected first open.
- L8 — The recheck found the fix incomplete: the version read committed before the migrations ran, so two openers could still act on the same version. `87ff888` reads, applies and bumps inside one immediate transaction.
- L9 — The regression test races five processes over twelve fresh repositories. It passes with the single-transaction fix, but it did not reproduce the defect against the split version, so the guarantee here is structural rather than proven by that test; the independent probe is the evidence that counts.
- L10 — Same commit adds `candidate close` with a recorded reason, which needs schema version two; the migration chain now applies steps in order and a test asserts a version-two database with `closed_reason` and `closed_at`.
