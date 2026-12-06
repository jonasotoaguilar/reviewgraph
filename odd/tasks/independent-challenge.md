# Independent challenge and verification

W7 of the implementation plan: a proposed finding is challenged by a fresh session before it is published, and verification state is separate from lifecycle state. PRD.md FR-22, FR-23, AC-22 to AC-24, AC-29, AC-33.

## Quick path

The work ships in two deliveries. W7a makes the challenge exist and makes the report honest about it. W7b makes the report wait for it and tightens the finding payload.

| Delivery | What a reader can do afterwards | Tasks |
| --- | --- | --- |
| W7a | A created finding is `pending`, a verifier decision moves it to `static_verified`, `rejected` or `inconclusive`, and the finalization report shows only verified findings as findings | T1 to T4 |
| W7b | The report states whether verification is complete and the command exits four when it is not, without waiting; a decided hypothesis is re-challenged once when new evidence arrives; the four dimensions stay apart, both reports carry them and `catalog verifier` prints the verifier prompt; a runtime request is answered `inconclusive` and executes nothing | T5 to T8 |

## Starting point (main `9cbeb0b`, schema 14)

- `create` in a reconciliation inserts the finding as `open` through `insert_finding`. No staging, no hypothesis, no verification column exists. `reconcile.rs` and `finalization()` name the challenge as W7's.
- `rg_verify_submit` exists as a contract and as a role tool (`rg-verify`); no storage method consumes it and no CLI subcommand carries it.
- A `verify` job kind can already be submitted and claimed, because `jobs.kind` is free text, and `JOB_ROLES` maps it to `rg-verify`. Nothing handles its result.
- `candidate close` and the finalization report ignore queued and claimed jobs.

## Specs

- S1 — FR-23: “The daemon stages AI findings, validates source ranges, evidence IDs, check scope, roles and revision, and groups duplicates before scheduling `rg-verify`. Independent challenge is the default for all newly proposed AI findings, not for every passed check.”
- S2 — FR-23: “`verification_status` is separate from finding lifecycle: `proposed`, `pending`, `static_verified`, `rejected`, `inconclusive`, `runtime_confirmed`, `runtime_refuted`.”
- S3 — FR-23: “`rg_verify_submit` accepts a capability-bound `hypothesis_id` or authorized batch, decision (`confirmed`, `rejected`, `inconclusive`), source/guard/path evidence IDs, preconditions, counterevidence and rationale. Only the daemon translates decisions to graph state.”
- S4 — FR-23: “A verifier cannot mutate a foreign hypothesis, declare unrelated coverage passed, or overwrite newer evidence. An accepted submission is durable and idempotent.”
- S5 — FR-23: “A rejected hypothesis must cite decisive counterevidence; rejection does not automatically pass all associated checks.”
- S6 — FR-23: “Inconclusive hypotheses appear in a clearly labeled triage section and coverage gaps, not as confirmed findings. If evidence is missing, return inconclusive.”
- S7 — FR-23: “Batches of up to five closely related hypotheses are an initial configurable target, never mixed across snapshots.”
- S8 — FR-23 and AC-33: “At finalization wait for mandatory verification jobs as well as review jobs; timeout/budget exhaustion yields incomplete, never a false clean report.” “Finalize while verifier queued: wait for required verifier work or return incomplete; no tentative finding represented as confirmed.”
- S9 — FR-23: “While verification is pending, the associated check remains incomplete or pending; only supported terminal evidence can set a current pass or fail.”
- S10 — FR-22: “Severity expresses consequence and realistic conditions, while confidence expresses support for the claim. These dimensions are separate and do not automatically imply one another.” “Unknown is not low.”
- S11 — FR-22: reachability `unreachable` is reserved for a justified negative conclusion; “rejected/unreachable hypotheses cannot become published exploitable findings.”
- S12 — FR-23: “`runtime_refuted` is scoped to the tested claim/environment.” Runtime is optional, never required for a normal review, and “if the environment cannot be safely provisioned … report unsupported/inconclusive; never fall back to the live system.” AC-29: no successful verification from an exit code alone.
- S13 — FR-23: “An independent fresh session is required.” The verifier receives the hypothesis and the evidence, not the reviewer's reasoning or conversation.
- S14 — AC-22: “Independent verifier cites guard and rejects hypothesis; no published false finding or implicit pass.”

## Decisions that bind the design

- D1 — The engine checks presence and contact, never sufficiency. A confirmation or a rejection is the verifier's judgement; the engine refuses a decision that cites nothing, cites evidence that does not exist or does not touch the judged revision, or targets a hypothesis it was not handed. It never decides that a guard is adequate.
- D2 — Verifier evidence is held to presence, not to touch. The reviewer's evidence must touch the change (W6 T5), but the very thing that refutes a hypothesis, a global middleware, a scoped query, a policy, lives in code the change did not touch, so the touch rule would forbid citing the guard AC-22 asks the verifier to cite. A verifier citation is therefore `<judged-commit>:<path>` naming a regular file in the judged commit's tree, or an identifier already attached to the finding. A bare commit, another revision, a missing path, a directory, a symlink and an opaque identifier the finding does not hold are refused. A rejection needs at least one such code citation as counterevidence, because prose alone is not decisive; a confirmation needs at least one citation or attached identifier. Whether the cited code is the right code is the verifier's judgement, and a second verifier is the only check on it.
- D3 — A hypothesis is handed to a verify job by a durable target row written in the same transaction that creates the finding, carrying the revision and fingerprint the finding had then. A decision against a finding whose revision or fingerprint has moved is stored as history and not applied, exactly as a stale reconciliation is. This is what “overwrite newer evidence” means mechanically.
- D4 — Publication is derived from `verification_status`, not stored twice. A finding is published when it is `static_verified` or `runtime_confirmed`. `proposed` and `pending` are shown as unverified, `inconclusive` as triage, and `rejected` is retained with its counterevidence and shown nowhere as a finding.
- D5 — A rejection touches no check and no coverage. It does not move the finding's lifecycle state either; lifecycle is the reconciliation protocol's.
- D6 — Nothing in W7 sets `runtime_confirmed` or `runtime_refuted`. The states exist in the schema, and the engine refuses to write them until an executor with a tested isolation backend exists. Writing them from a model's claim would be the exit-code-only success AC-29 forbids.
- D7 — Legacy rows: a finding stored before this migration was never challenged, so it becomes `proposed`, not `static_verified`. Backfilling a verification is the same mistake as backfilling an existence claim in schema 12.
- D8 — `candidate close` keeps reporting instead of waiting. It waits for nothing and refuses nothing because of a queued or claimed `verify` job; the report carries `verification_complete` and the count of outstanding verifications, and the command exits with the code the PRD reserves for an incomplete report only in that case, so a script cannot read a report with unfinished challenges as final. The count is per hypothesis, never per job: a batch whose hypotheses are all decided owes nothing, and a claimed batch whose lease ran out still owes every hypothesis it was handed.
- D9 — Re-queue is bounded per hypothesis: one further challenge after new evidence. An `enrich` that adds evidence the finding did not hold returns a `pending`, `inconclusive` or `rejected` finding to `pending`, writes a new target and opens or joins a verify job; the earlier decision stays. Nothing opens a third challenge in this delivery.

## Tasks

### W7a — the challenge exists and the report is honest

- T1 — S2, S4, D3, D7 — Writer: migration 15. `findings.verification_status` with the seven values and default `proposed`; a `verification_targets` table (finding, job, revision, fingerprint); a `verification_runs` table that keeps every decision, applied or not, with decision, evidence, preconditions, counterevidence, rationale, the revision and fingerprint seen and the rejection reason. Schema 14 stores upgrade in place.
- T2 — S1, S7, S9 — Writer: `create` stores the finding `pending`, writes its target row and submits the `verify` job for the same candidate, commit and generation in the one transaction. One job per snapshot; a second `create` at the same commit joins the same job. A batch never crosses commits. The batch cap is a stored, configurable number with default five.
- T3 — S3, S4, S5, S6, D1, D2, D5, D6 — Writer: `job verify`, the storage method behind `rg_verify_submit`. It accepts a claimed `verify` job with a live lease, a single hypothesis or a batch, and nothing else. It refuses a hypothesis that is not a target of this job, a foreign candidate, a hypothesis already decided differently, a confirmation or rejection citing no evidence, evidence that fails the verifier citation rule of D2, a rejection with no counterevidence, an inconclusive with no statement of what is missing and any `runtime_*` decision. A batch naming one hypothesis twice is refused as `duplicate_hypothesis`. The unit of idempotency is the hypothesis within a claim attempt, because the contract carries one decision per call and a verifier holding a mixed batch must call more than once: an identical repeat of a decided member is reported `replayed` and writes nothing, a different payload for it refuses the whole call, and a new member of the same call applies. A refusal writes nothing to the findings, the coverage or the transitions.
- T4 — S2, S6, D4 — Writer: the finalization report partitions findings by verification status into published, unverified, triage and the count of rejected. `candidate close` and `finalization` carry the same partition. A finding that is not published is never counted in `pending`.

### W7b — the report waits and the payload is strict

- T5 — S8, S9, D8 — Writer: the report carries `verification_complete` and the outstanding count while a `verify` job for the candidate is queued or claimed, or while a finding is `pending` with no live job; `candidate close` reports it without waiting and exits non-zero only then. A lease that expired without a result yields incomplete, never clean.
- T6 — S4, S6, D9 — Writer: re-queue after new evidence, bounded to one further challenge per hypothesis; the earlier decision stays in `verification_runs`.
- T7 — S10, S11, S13 — Writer: the finding payload contract keeps severity, confidence, reachability and exploitability as independent fields, accepts `unknown` for blast radius without reading it as `low`, refuses `unreachable` with no stated scope and refuses a published exploitable claim from a hypothesis whose status is `rejected`. The verifier prompt derives from the catalog, hands over the hypothesis and its evidence only, and says it must look for guards, alternate paths, unrealistic preconditions and test-only code.
- T8 — S12, D6 — Writer: `verify --runtime` is a recorded request that returns `inconclusive` with the reason that no isolation backend is configured, and never executes anything.

## Out of scope

- `rg_evidence`, the bounded evidence tool the verifier role lists. It also serves the Deep Scan mapper and hunters, so it ships with W9.
- The runtime executor and its isolation backend (FR-23 stage 7). T8 only fixes what its absence reports.
- Challenging native analyzer findings (W8) and the promotion of verified findings across candidates (W10).

## Progress

- Cut decided; document written.
- T1 — delivered `19515ab`. Schema fifteen, a real forward migration; a schema-fourteen store upgrades in place and its findings read `proposed`.
- T2 — delivered `6803b81`. The second job of a snapshot is `verify:2`, `verify:3`, resolved to the same role by the part before the colon, because the jobs identity includes the kind. The batch limit is a constant of five and a setter; the CLI does not expose it yet.
- T3 — delivered `ba00afa` and `29ac3dc` as two halves, storage and CLI. The design changed once on the way: D2 first demanded that verifier evidence touch the change, which would have forbidden citing the guard that refutes a hypothesis. It is now presence at the judged commit.
- T4 — delivered `865567d`. Five existing assertions moved, each because a finding that was `pending` is now `unverified`.
- Round one of the independent verification passed all eighteen listed cases and raised three blockers. Two were accepted: a duplicated target was acknowledged twice while one run was written, and a batch extending an earlier decision reported the decided member as applied again. Both were fixed by making the answer true, `duplicate_hypothesis` and a `replayed` outcome, not by forbidding a verifier to decide its batch in several calls. The third was declined: a refused `job verify` on a store still at schema fourteen migrates it, because `Database::open` migrates for every command that opens a store.
- Round two passed all nineteen rows on binaries built from `git archive 1db33ae` (candidate `b1a7dd6a`, base `c5fb810e`), with no blockers. The sandbox forbids the verifier from writing to the Cargo cache, so the parent built the binaries and ran the suite (592 passed, clippy 0 errors, fmt clean) from the same archive; the verifier only drove the binaries. The probes also showed that a refused `job reconcile` and a successful `job list` migrate a schema-fourteen store exactly as a refused `job verify` does, which supports declining that blocker. One regression the verifier proposed was added as a test: a conflict on a decided member rolls back a new member listed before it.
- Delivery shape: W7a shipped as a single PR (#8, nine commits) with about 6.6k changed lines, most of them tests: the migration, the hand-over, the decision and the report only mean something together. W7b follows in its own PR.
- T5 — delivered `ec0060a`. The count is per hypothesis, because a job's own state says nothing about the work it holds; the exit code is four, which the PRD reserves for an incomplete report; a closed candidate keeps its report incomplete, because a closed candidate refuses a decision.
- T6 — delivered `5df6cf9`. The bound is two target rows per finding, counted from the table. The exhausted case applies the enrichment and records `rechallenge_exhausted` in the transition, because refusing it would drop evidence a reviewer really gathered. `open_verify_job` now skips a queued job that already holds the finding, so a second hand-over writes its own target row instead of colliding with the first.
- T7 — delivered `f6ced06`. `security.reachability_scope` is the one addition: no existing field can state the scope of a negative reachability conclusion, and `blast_radius.scope` and `path_status` belong to other dimensions. The verifier prompt has no catalog record of its own — a check record is one lens's rubric, and a verifier challenges hypotheses from any lens — so it derives from the verification contract and carries the catalog version. One exact-key-set assertion in the close-report test gained the five stored dimensions; that was the only existing assertion the rule required.
- T8 — delivered `c286482`. `job verify --runtime --hypothesis` records the request as an `inconclusive` decision whose rationale is the stable `RUNTIME_UNSUPPORTED_REASON`, so no column and no status was added. `--runtime` with `--file`, `--runtime` with no hypothesis and `--hypothesis` without `--runtime` are refused before the store is opened.

## Named limits carried in

- Opening a store migrates it, so a refusal that needs the store (not a malformed document, which is refused first) upgrades a schema-fourteen store while writing nothing to findings, targets, runs or transitions. Lazy migration would be a change to every command.
- An identical repeat after a reclaim reports the earlier attempt's outcome with `duplicate` true instead of `replayed`.
- The batch limit has no CLI flag: production always uses five.
- The resolved section reports a closure whatever the finding's own challenge said. The challenge of a resolution is W7b and FR-27.
- A rejected finding keeps its deduplication key, so a later `create` of the same key is refused as a duplicate until T6 lets new evidence re-open it.
- A finding retained across later commits is verified once, at the commit that created it. Re-verification after the code moved is the reconciliation protocol's `needs_revalidation`, not this feature's.
- A re-challenged finding keeps its first target in the earlier queued job, so a verifier that claims that job decides the older revision and is told `stale`. A target row is the record of one hand-over, and a new row is what makes the count-based bound work.
- A finding whose two targets were both consumed stays `pending` with no live job, because D9 opens no third challenge. The report then stays incomplete rather than falsely clean.
- The four dimensions are read from the stored `rg_submit` payload, one indexed query per report entry; they are not columns on the finding.
- `runtime_confirmed` and `runtime_refuted` remain unreachable: nothing writes them until a tested isolation backend exists.
