//! Repository-scoped persistence for ReviewGraph.
//!
//! One SQLite database per repository lives under the resolved common Git
//! directory (`<git-common-dir>/reviewgraph/`), so every linked worktree of one
//! clone shares it while separate clones do not. A repository row is keyed by
//! the canonical common directory; refs record their full symbolic name and last
//! seen commit; and a candidate is a stable identity bound to a repository, a
//! branch ref, a pinned base revision and the committed head it was opened at.
//!
//! Every connection enables write-ahead journaling and foreign keys, every write
//! is one bounded immediate transaction, and no Pi session identifier takes part
//! in candidate identity. A commit's structural graph is persisted per revision
//! and answered from the store with the same rules the in-memory graph applies.
//! A stored revision no candidate references is removed only when retention is
//! asked for and measures it as old; opening the store never collects. A hook
//! event is stored once per repository, kind and ref or commit it concerns, so a
//! repeated observation is recognized instead of recorded twice. Reconciliation
//! compares those events with the commits the repository's refs reach, recording
//! misses and marking events whose commit no ref reaches any more. The daemon
//! that runs that reconciliation records when it started, when it last
//! reconciled and when it last failed with the reason it reported, so its status
//! survives the process and the machine. A review job is stored once per
//! candidate, commit, generation and kind; claiming one takes a lease and grows
//! its attempt count, and a result is accepted only while its generation is
//! still current. A router's plan is recorded once as that job's decision, with
//! one review job per selected lens and the lenses it set aside. A reviewer's
//! analysis is recorded once per claim attempt with the validated payload it
//! submitted, and only then does the related history of the job's commit unlock
//! for that attempt: the findings whose symbols intersect the change computed
//! from the committed trees of the job's commit and its candidate base, selected
//! by the engine instead of by the model. A related query before that point is
//! refused and that refusal is recorded as a protocol violation. The read also
//! records the snapshot it returned, and reconciliation validates each proposal
//! against that snapshot and the stored state only: a finding the claim was not
//! shown is refused, a fingerprint shown for another finding is a protocol
//! violation, and a proposal the finding has moved past is kept as stale history
//! instead of overwriting a newer reconciliation. A finding's fingerprint is bound
//! to its own identifier and revision, so every applied change — a state-only one
//! included — moves it, and two claims holding the same value cannot both apply.
//! Every proposal is recorded, applied or not, and a finding no proposal names is
//! never transitioned.
//!
//! Coverage is tracked per check and candidate: one current unit per pair, with the
//! check's own version (the digest of its definition), judged commit, outcome,
//! evidence and the dependencies the check's `invalidation` field declares at judging
//! time, plus the file classes the native module that owns the check declares it reads.
//! A symbol dependency is the reviewed change's changed definition; a file dependency
//! is a path kind or the source class, so any file of a declared dependency that
//! changes invalidates the unit. The state a read reports is derived, never written: a
//! unit is stale when the check's definition version moved or a recorded dependency
//! changed between the judged commit and the candidate's head, and a superseded
//! judgement is kept in history instead of being overwritten.
//! The router refuses a plan that names a stale check, because an old verdict is not
//! a current one.
//!
//! A judgement only becomes coverage through the outcome gate in
//! [`Database::record_coverage`], and a refused submission writes nothing at all. A
//! pass has to name evidence, and evidence has to touch the reviewed change: it is a
//! name the judged check's record declares, a `<commit>:<path>` citation of the judged
//! revision alone whose path is source code the change shows or a kind the check
//! declares, or an identifier recorded at the judged commit and bound to a symbol the
//! change shows (or to a changed file of a declared kind). A bare revision, a different
//! revision — the base included — an unrelated file, a touched file of a kind the check
//! does not read, an unchanged neighbour of the change and an opaque label are refused
//! with a reason naming them, at the coverage gate and at `create` alike.
//! A claim also has to name the whole set its check's record requires: reachability
//! alone does not satisfy a dead-code judgement that also asks for entrypoints and
//! dynamic dispatch, and the reason lists every requirement still missing.
//! `not_applicable` has to state why the check does not apply and `inconclusive` what
//! it is missing; both are stored, reported, and never a pass. A `failed` outcome has
//! to have a finding behind it, because a failure with no finding is a claim about
//! nothing.
//!
//! That rule checks that the required evidence is present and touches the change,
//! never that it proves the claim. Sufficiency is the reviewer's judgement, and the
//! independent challenge of a finding is W7.
//!
//! Three things this model deliberately does not do. The independent challenge of a
//! finding before it is published is W7, and this store only hands a created finding
//! to it; native analyzers, secrets and dependency
//! advisories are W8; Deep Scan is W9. Promotion of coverage across candidates, and
//! its conservative invalidation on merge, is W10.

pub mod daemon;
mod error;
mod git;
pub mod hooks;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as StdError;
use std::fmt;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reviewgraph_core::catalog::{self, DependencyKind, Outcome};
use reviewgraph_core::contract::Document;
use reviewgraph_core::native::{
    self, ModuleId, ModuleJudgement, ModuleRead, ModuleResult, ModuleState, ModuleStatus,
    surface::RowLabel,
};
use reviewgraph_core::paths::{PathKind, is_source_code, path_kinds};
use reviewgraph_core::reconcile::{
    ANALYSIS_MISSING_REASON, BranchMembership, CANDIDATE_CLOSED_REASON, CODE_UNCHANGED_REASON,
    CONDITION_NOT_RETURNED_REASON, DUPLICATE_OF_PREFIX, EVIDENCE_ALREADY_ATTACHED_REASON,
    EVIDENCE_NOT_AT_COMMIT_REASON, EVIDENCE_NOT_IN_SCOPE_REASON, EVIDENCE_NOT_VERIFIABLE_REASON,
    EVIDENCE_PATH_NOT_FOUND_REASON, FINDING_NOT_SHOWN_REASON, FINDING_OTHER_CANDIDATE_REASON,
    FINGERPRINT_NOT_SHOWN_REASON, INVALID_STATE_REASON, MISSING_EVIDENCE_REASON,
    MISSING_REASON_REASON, NO_BASELINE_REASON, OBSOLESCENCE_NOT_EVIDENT_REASON, Operation,
    OperationKind, RELATED_TOOL, RESOLVE_TARGET_GONE_REASON, STALE_REASON, SUBMIT_TOOL,
    SYMBOL_NOT_FOUND_REASON, branch_membership, commit_path_shape, commit_reference, duplicate_of,
    finding_fingerprint, missing_symbols, plain_path, scope_file, source_hash, symbol_id,
    symbol_sources,
};
use reviewgraph_core::route::{self, ChangeEvidence, RoutingPlan, SkippedLens};
use reviewgraph_core::verify::{
    Decision, JOB_KIND, Submission, runtime_submission, verification_payload,
};
use reviewgraph_core::{Caller, StructuralGraph, is_query_target_kind, is_resolved_tier};
use reviewgraph_core::{ChangeImpact, commit_entry, is_ancestor, objects, resolve_commit};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub use error::Error;

/// The schema version this build writes and understands.
pub const SCHEMA_VERSION: u32 = 20;

/// The default number of findings one verify job is handed (FR-23 S7).
///
/// A batch of closely related hypotheses is a review-efficiency target, so it is a
/// configurable number rather than a fixed one: [`Database::set_verification_batch_limit`]
/// is where a caller reads its own target in.
pub const DEFAULT_VERIFICATION_BATCH_LIMIT: usize = 5;

/// Directory, relative to the common Git directory, that holds the store.
const STORE_DIRECTORY: &str = "reviewgraph";

/// Database file name inside [`STORE_DIRECTORY`].
const DATABASE_FILE: &str = "reviewgraph.sqlite3";

/// How long a writer waits for the one coordinated writer before failing.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Write timeout for a hook, which runs inside someone else's Git command.
const HOOK_BUSY_TIMEOUT: Duration = Duration::from_millis(200);

/// Longest lease the store can record: the last second SQLite can represent,
/// so a claim always writes an expiry instead of a null one it can never compare.
const MAX_LEASE_SECONDS: u64 = 253_402_300_799;

/// How many times a busy database is retried before the failure surfaces.
const BUSY_RETRIES: u32 = 40;

/// How long to wait between those retries.
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(25);

/// Schema version one: repositories, refs, graph revisions and candidates.
const MIGRATION_1: &str = "
CREATE TABLE repositories (
    id INTEGER PRIMARY KEY,
    common_dir TEXT NOT NULL UNIQUE
);

CREATE TABLE refs (
    id INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    name TEXT NOT NULL,
    last_seen_commit TEXT NOT NULL,
    UNIQUE (repository_id, name)
);

CREATE TABLE graph_revisions (
    id INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    commit_sha TEXT NOT NULL,
    tree_sha TEXT NOT NULL,
    UNIQUE (repository_id, commit_sha)
);

CREATE TABLE candidates (
    id TEXT PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    branch_ref TEXT NOT NULL,
    base_revision TEXT NOT NULL,
    base_commit_id INTEGER NOT NULL REFERENCES graph_revisions (id),
    head_commit TEXT NOT NULL,
    generation INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('open', 'draining', 'frozen', 'remediating', 'closed')),
    intent TEXT
);

CREATE UNIQUE INDEX candidates_active_branch
    ON candidates (repository_id, branch_ref)
    WHERE state <> 'closed';
";

/// Schema version two: closing a candidate records why and when.
const MIGRATION_2: &str = "
ALTER TABLE candidates ADD COLUMN closed_reason TEXT;
ALTER TABLE candidates ADD COLUMN closed_at TEXT;
";

/// Schema version three: the structural graph of a stored revision.
///
/// Every row is keyed by the graph revision already stored for a commit, so a
/// candidate's base revision and its persisted graph share one identity. Table
/// rows describe the graph as extracted; no rule about which definitions or
/// edges answer a query lives here.
const MIGRATION_3: &str = "
CREATE TABLE definitions (
    graph_revision_id INTEGER NOT NULL REFERENCES graph_revisions (id),
    file TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    line INTEGER NOT NULL,
    span_start INTEGER NOT NULL,
    span_end INTEGER NOT NULL
);

CREATE INDEX definitions_by_name
    ON definitions (graph_revision_id, file, name);

CREATE TABLE resolved_calls (
    graph_revision_id INTEGER NOT NULL REFERENCES graph_revisions (id),
    caller_file TEXT NOT NULL,
    caller_name TEXT NOT NULL,
    caller_line INTEGER NOT NULL,
    callee_file TEXT NOT NULL,
    callee_name TEXT NOT NULL,
    confidence TEXT NOT NULL
);

CREATE INDEX resolved_calls_by_callee
    ON resolved_calls (graph_revision_id, callee_file, callee_name);

CREATE TABLE unresolved_call_sites (
    graph_revision_id INTEGER NOT NULL REFERENCES graph_revisions (id),
    file TEXT NOT NULL,
    name TEXT NOT NULL,
    line INTEGER NOT NULL
);
";

/// Schema version four: the moment each stored revision was written.
///
/// Retention measures the age of a revision from this timestamp, so every row
/// that stores a revision records it. SQLite refuses a non-constant default on
/// `ADD COLUMN`, so the column has no declared default; both insert paths set
/// the timestamp explicitly and the rows written before this version are dated
/// at the moment of the upgrade. A row with no timestamp has no measurable age
/// and is never collected.
const MIGRATION_4: &str = "
ALTER TABLE graph_revisions ADD COLUMN created_at TEXT;
UPDATE graph_revisions SET created_at = datetime('now') WHERE created_at IS NULL;
";

/// Schema version five: the durable hook events.
///
/// One row is one observation: the repository, the kind of hook that saw it, the
/// ref or commit it concerns and when it was recorded. The unique key is the
/// deduplication rule: recording an identical event again matches the row that
/// is already stored instead of adding a second one.
const MIGRATION_5: &str = "
CREATE TABLE events (
    id INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    kind TEXT NOT NULL,
    reference TEXT NOT NULL,
    recorded_at TEXT NOT NULL,
    UNIQUE (repository_id, kind, reference)
);
";

/// Schema version six: whether a recorded event's commit is still reachable.
///
/// Reconciliation marks an event whose commit no ref reaches any more instead
/// of deleting it, so the stored history stays honest. The column describes the
/// current state in both directions: a commit that becomes reachable again is
/// present again.
const MIGRATION_6: &str = "
ALTER TABLE events ADD COLUMN present INTEGER NOT NULL DEFAULT 1;
";

/// Schema version seven: the durable record of the repository daemon.
///
/// One row per repository describes the daemon that last ran there: whether it
/// recorded a start or a stop, when it started and ended, and when its last
/// reconciliation succeeded or failed with the reason it reported. The row is
/// what status answers from after the process, and the machine, are gone; which
/// daemon is running right now is the store directory's lock file, not this row.
const MIGRATION_7: &str = "
CREATE TABLE daemon (
    repository_id INTEGER PRIMARY KEY REFERENCES repositories (id),
    state TEXT NOT NULL CHECK (state IN ('running', 'stopped')),
    started_at TEXT NOT NULL,
    stopped_at TEXT,
    last_reconciled_at TEXT,
    last_failure_at TEXT,
    last_failure_reason TEXT
);
";

/// Schema version eight: the durable review queue.
///
/// A job is one unit of review work bound to the candidate and generation it
/// was created for, the immutable commit it reviews and its kind. The unique key
/// is the submission identity: submitting the same work twice finds the stored
/// row instead of writing a second one. A claim records when its lease ends and
/// how many attempts the job has taken; a result is stored once per job, either
/// accepted for the current generation or kept as rejected history.
const MIGRATION_8: &str = "
CREATE TABLE jobs (
    id TEXT PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    candidate_id TEXT NOT NULL REFERENCES candidates (id),
    commit_sha TEXT NOT NULL,
    generation INTEGER NOT NULL,
    kind TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued', 'claimed', 'finished', 'failed')),
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 3,
    lease_expires_at TEXT,
    failure_reason TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (repository_id, candidate_id, commit_sha, generation, kind)
);

CREATE INDEX jobs_due
    ON jobs (repository_id, state, lease_expires_at);

CREATE TABLE job_results (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL UNIQUE REFERENCES jobs (id),
    generation INTEGER NOT NULL,
    accepted INTEGER NOT NULL CHECK (accepted IN (0, 1)),
    reason TEXT,
    recorded_at TEXT NOT NULL
);
";

const MIGRATION_9: &str = "
ALTER TABLE jobs ADD COLUMN lease_token TEXT;
";

/// Schema version ten: the durable routing decision of FR-19.
///
/// One row is one router job's whole decision: the risk it selected and the
/// candidate, commit and generation it decided for. A review row is one selected
/// lens with the review job it owns, its checks and its focus symbols; a skipped
/// row is one lens that was set aside with the justification that records it. The
/// unique router job is the idempotency rule: a repeated submission finds the
/// decision instead of recording a second one.
const MIGRATION_10: &str = "
CREATE TABLE routing_decisions (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL UNIQUE REFERENCES jobs (id),
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    candidate_id TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    generation INTEGER NOT NULL,
    risk TEXT NOT NULL,
    recorded_at TEXT NOT NULL
);

CREATE TABLE routing_reviews (
    decision_id INTEGER NOT NULL REFERENCES routing_decisions (id),
    position INTEGER NOT NULL,
    lens TEXT NOT NULL,
    reason TEXT,
    job_id TEXT NOT NULL REFERENCES jobs (id),
    PRIMARY KEY (decision_id, position)
);

CREATE TABLE routing_checks (
    decision_id INTEGER NOT NULL,
    review_position INTEGER NOT NULL,
    position INTEGER NOT NULL,
    check_id TEXT NOT NULL,
    PRIMARY KEY (decision_id, review_position, position),
    FOREIGN KEY (decision_id, review_position)
        REFERENCES routing_reviews (decision_id, position)
);

CREATE TABLE routing_symbols (
    decision_id INTEGER NOT NULL,
    review_position INTEGER NOT NULL,
    position INTEGER NOT NULL,
    symbol_id TEXT NOT NULL,
    PRIMARY KEY (decision_id, review_position, position),
    FOREIGN KEY (decision_id, review_position)
        REFERENCES routing_reviews (decision_id, position)
);

CREATE TABLE routing_skipped (
    decision_id INTEGER NOT NULL REFERENCES routing_decisions (id),
    position INTEGER NOT NULL,
    lens TEXT NOT NULL,
    reason TEXT NOT NULL,
    PRIMARY KEY (decision_id, position)
);
";

/// Schema version eleven: the recorded analysis and the findings it unlocks.
///
/// One analysis row is one claim attempt's validated payload, with the commit and
/// generation it was recorded at; the unique job and attempt is the rule that one
/// claim records one analysis, so a replacement claimant records its own before
/// history opens for it, while earlier attempts stay as history. A finding row is one
/// reconciled finding of one candidate, keyed by the deduplication key its
/// producer chose, carrying the state of its reconciliation lifecycle and the
/// evidence fingerprint it was last seen with; the symbols it concerns are one
/// row each. A protocol violation row records a refused reviewer query with the
/// tool that made it and the reason it was refused, so a breach of the ordering
/// FR-27 requires survives the process that committed it.
const MIGRATION_11: &str = "
CREATE TABLE analyses (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs (id),
    attempt INTEGER NOT NULL,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    candidate_id TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    generation INTEGER NOT NULL,
    payload TEXT NOT NULL,
    recorded_at TEXT NOT NULL,
    UNIQUE (job_id, attempt)
);

CREATE TABLE findings (
    id TEXT PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    candidate_id TEXT NOT NULL REFERENCES candidates (id),
    deduplication_key TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('open', 'resolved', 'obsolete', 'needs_revalidation')),
    first_seen_commit TEXT NOT NULL,
    evidence_fingerprint TEXT NOT NULL,
    title TEXT NOT NULL,
    detail TEXT NOT NULL,
    UNIQUE (repository_id, candidate_id, deduplication_key)
);

CREATE TABLE finding_symbols (
    finding_id TEXT NOT NULL REFERENCES findings (id),
    position INTEGER NOT NULL,
    symbol_id TEXT NOT NULL,
    PRIMARY KEY (finding_id, position)
);

CREATE INDEX finding_symbols_by_symbol
    ON finding_symbols (symbol_id);

CREATE TABLE protocol_violations (
    id INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    job_id TEXT NOT NULL REFERENCES jobs (id),
    tool TEXT NOT NULL,
    reason TEXT NOT NULL,
    recorded_at TEXT NOT NULL
);

CREATE INDEX protocol_violations_by_job
    ON protocol_violations (job_id);
";

/// Schema version twelve: the reconciliation of a reviewer's proposals.
///
/// A reconciliation row is one claim attempt's validated payload, with the commit
/// and generation it was validated against; the unique job and attempt is the rule
/// that one claim reconciles once, so an identical repeat is a replay and a
/// different payload is refused. A transition row is one proposal, applied or not,
/// with the states it moved between, the evidence and reason it carried, the pinned
/// commit it was validated against and the fingerprint it echoed beside the one the
/// finding held: a stale proposal is therefore kept as history instead of being
/// dropped or applied. An evidence row is one identifier attached to a finding, so
/// `enrich` can refuse evidence that is already attached instead of counting it
/// twice. A `related_shown` row is one finding the engine sent a claim, with the
/// fingerprint it carried at that moment: reconciliation validates a proposal
/// against what the claim was shown instead of recomputing history from live rows.
/// A finding carries the revision its fingerprint is bound to, so every applied
/// transition — including a state-only one — moves it. A transition that refuses a
/// `create` as a duplicate keeps the shown finding's id in
/// `duplicate_finding_id`, while a refusal against a key the claim was not shown
/// leaves it NULL: finalization cites only a finding that was really shown instead
/// of guessing from the reason text. The analysis row gains the
/// moment its claim successfully read history, which is what gates reconciliation
/// on the read the ordering requires.
///
/// This version is still unmerged and is written in place. A store created by an
/// earlier schema-12 build advertises version 12 without the columns and tables
/// this one adds — `findings.revision` and `related_shown` (`6b67c60`),
/// `finding_symbols.seen_commit` (`6b67c60`), `finding_symbols.origin` with
/// `finding_symbols.seen_hash` (`b9350e0`) and
/// `finding_transitions.duplicate_finding_id` (`0adbb51`) — so it is not upgraded
/// by this build and must be recreated.
const MIGRATION_12: &str = "
ALTER TABLE analyses ADD COLUMN related_at TEXT;

ALTER TABLE findings ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;

CREATE TABLE reconciliations (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs (id),
    attempt INTEGER NOT NULL,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    candidate_id TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    generation INTEGER NOT NULL,
    payload TEXT NOT NULL,
    recorded_at TEXT NOT NULL,
    UNIQUE (job_id, attempt)
);

CREATE TABLE finding_transitions (
    id INTEGER PRIMARY KEY,
    finding_id TEXT REFERENCES findings (id),
    job_id TEXT NOT NULL REFERENCES jobs (id),
    claim_attempt INTEGER NOT NULL,
    operation TEXT NOT NULL,
    from_state TEXT,
    to_state TEXT,
    applied INTEGER NOT NULL CHECK (applied IN (0, 1)),
    rejection_reason TEXT,
    duplicate_finding_id TEXT REFERENCES findings (id),
    evidence TEXT NOT NULL,
    reason TEXT,
    commit_sha TEXT NOT NULL,
    fingerprint_seen TEXT,
    fingerprint_current TEXT,
    recorded_at TEXT NOT NULL
);

CREATE INDEX finding_transitions_by_finding
    ON finding_transitions (finding_id, id);

CREATE INDEX finding_transitions_by_attempt
    ON finding_transitions (job_id, claim_attempt, id);

CREATE TABLE finding_evidence (
    finding_id TEXT NOT NULL REFERENCES findings (id),
    evidence_id TEXT NOT NULL,
    PRIMARY KEY (finding_id, evidence_id)
);

ALTER TABLE finding_symbols ADD COLUMN seen_commit TEXT;

ALTER TABLE finding_symbols
    ADD COLUMN origin TEXT NOT NULL DEFAULT 'primary'
        CHECK (origin IN ('primary', 'enriched'));

ALTER TABLE finding_symbols ADD COLUMN seen_hash TEXT;

-- The seeing commit is carried over as the finding's own record, but no source
-- hash is inferred for a row this store never read: a legacy scope stays
-- `no_baseline` on purpose until a verification writes one, because backfilling
-- an existence claim is what let a never-defined scope justify a closure.
UPDATE finding_symbols
   SET seen_commit = (
        SELECT first_seen_commit FROM findings
         WHERE findings.id = finding_symbols.finding_id
   );

CREATE TABLE related_shown (
    job_id TEXT NOT NULL REFERENCES jobs (id),
    claim_attempt INTEGER NOT NULL,
    position INTEGER NOT NULL,
    finding_id TEXT NOT NULL REFERENCES findings (id),
    fingerprint TEXT NOT NULL,
    PRIMARY KEY (job_id, claim_attempt, position),
    UNIQUE (job_id, claim_attempt, finding_id)
);
";

/// Schema version thirteen: what a routing decision rests on, and what was
/// refused.
///
/// An observation row is one property of the change a decision relied on, with
/// the source it came from: `derived` when the engine read it from the pinned
/// commit, `declared` when the router had to say it because the engine cannot.
/// The `reason` is the router's justification and is NULL for a derived row, so a
/// later reader can tell what the router claimed from what the engine observed.
/// A refusal row is one plan the engine would not route, with the job, candidate,
/// commit and generation it was written for and the refusal text: a refused plan
/// therefore stays in history without becoming a decision, and the claim can
/// still submit a corrected plan.
const MIGRATION_13: &str = "
CREATE TABLE routing_observations (
    decision_id INTEGER NOT NULL REFERENCES routing_decisions (id),
    position INTEGER NOT NULL,
    observation TEXT NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('derived', 'declared')),
    reason TEXT,
    PRIMARY KEY (decision_id, position)
);

CREATE TABLE routing_refusals (
    id INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    job_id TEXT NOT NULL REFERENCES jobs (id),
    candidate_id TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    generation INTEGER NOT NULL,
    check_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    recorded_at TEXT NOT NULL
);

CREATE INDEX routing_refusals_by_job
    ON routing_refusals (job_id);
";

/// Schema version fourteen: the coverage units of FR-28 and their invalidation.
///
/// A unit row is one current judgement of one check for one candidate: the check's
/// own version it was judged under, the commit it was judged at, its outcome and the
/// evidence it rests on. The version is the digest of that check's definition
/// (`CheckRecord::version`), not a catalog-wide constant, so editing one check
/// invalidates only the units that depend on it. The outcome is nullable because a
/// unit can exist before it is judged; a NULL is `unreviewed`, never a pass. A
/// dependency row is one symbol identity (`{file}#{name}`) or one path kind (`test`,
/// `fixture`, `data`, `configuration`, `slo`, ...) the check declares at judging time.
/// Data and configuration are separate kinds, so a regenerated fixture stales the
/// judgement that read it and leaves a security judgement that declares configuration
/// current. A file dependency is a kind, not a path a file reads: what a program
/// reads needs program analysis, so the unit depends on every file of that kind, and
/// the derived reason names the kind and the files that moved it. The state a read reports — current,
/// stale or unreviewed — is derived from those rows and the pinned commits; no read
/// rewrites a unit.
///
/// This version is still unmerged and is written in place: a store created by an
/// earlier schema-14 build of this slice stores `catalog_version` or file paths where
/// this build stores `check_version` and path kinds, and lacks the `reason` and
/// `missing` columns this build writes, so it must be recreated.
///
/// The history tables keep every superseded judgement with the dependencies and
/// evidence it rested on, so replacing a verdict never erases what was believed
/// before. A history row with a NULL `superseded_by` is a judgement the caller
/// recorded as historical: it was never the current verdict.
///
/// `reason` and `missing` carry what the two non-pass outcomes have to state:
/// why a `not_applicable` check does not apply, and what an `inconclusive` one is
/// missing. They are stored beside the outcome rather than derived, because a
/// reader has to be able to tell the two apart and neither may read as a pass.
const MIGRATION_14: &str = "
CREATE TABLE coverage_units (
    id INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    candidate_id TEXT NOT NULL REFERENCES candidates (id),
    check_id TEXT NOT NULL,
    check_version TEXT NOT NULL,
    judged_commit TEXT NOT NULL,
    outcome TEXT CHECK (outcome IN ('passed', 'failed', 'not_applicable', 'inconclusive')),
    reason TEXT,
    missing TEXT,
    recorded_at TEXT NOT NULL,
    UNIQUE (repository_id, candidate_id, check_id)
);

CREATE TABLE coverage_dependencies (
    unit_id INTEGER NOT NULL REFERENCES coverage_units (id),
    position INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('symbol', 'path_kind')),
    value TEXT NOT NULL,
    PRIMARY KEY (unit_id, position)
);

CREATE TABLE coverage_evidence (
    unit_id INTEGER NOT NULL REFERENCES coverage_units (id),
    position INTEGER NOT NULL,
    evidence_id TEXT NOT NULL,
    PRIMARY KEY (unit_id, position)
);

CREATE TABLE coverage_history (
    id INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    candidate_id TEXT NOT NULL,
    check_id TEXT NOT NULL,
    check_version TEXT NOT NULL,
    judged_commit TEXT NOT NULL,
    outcome TEXT CHECK (outcome IN ('passed', 'failed', 'not_applicable', 'inconclusive')),
    reason TEXT,
    missing TEXT,
    recorded_at TEXT NOT NULL,
    superseded_by INTEGER,
    superseded_at TEXT
);

CREATE INDEX coverage_history_by_unit
    ON coverage_history (repository_id, candidate_id, check_id);

CREATE TABLE coverage_history_dependencies (
    history_id INTEGER NOT NULL REFERENCES coverage_history (id),
    position INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('symbol', 'path_kind')),
    value TEXT NOT NULL,
    PRIMARY KEY (history_id, position)
);

CREATE TABLE coverage_history_evidence (
    history_id INTEGER NOT NULL REFERENCES coverage_history (id),
    position INTEGER NOT NULL,
    evidence_id TEXT NOT NULL,
    PRIMARY KEY (history_id, position)
);
";

/// Schema version fifteen: the independent challenge's state, its hand-over and
/// every decision it made.
///
/// `findings.verification_status` is the verification state of FR-23 S2, and it is
/// deliberately not the lifecycle state: `state` is what the reconciliation
/// protocol moves and this is what an independent verifier concluded. The check
/// constraint holds exactly the seven states FR-23 names. The column defaults to
/// `proposed`, which is also what every row stored before this version becomes: a
/// finding nobody challenged was never verified, and backfilling a verification is
/// the same mistake as backfilling an existence claim in schema 12.
///
/// A `verification_targets` row is one finding this store handed to one verify job,
/// carrying the `revision` and `evidence_fingerprint` the finding held at the
/// moment it was handed over. It is written beside the finding, in the transaction
/// that creates it, so a decision is judged against what the verifier was given
/// rather than against rows that may have moved since. One row per job and finding
/// makes the hand-over idempotent.
///
/// A `verification_runs` row is one decision attempt, applied or not, with the
/// decision, the evidence, preconditions and counterevidence as canonical JSON
/// text, the rationale, the pinned commit, and the revision and fingerprint the
/// verifier saw beside the ones the finding held: a decision against moved evidence
/// is therefore kept as history instead of overwriting newer state, exactly as a
/// stale reconciliation is. `applied` with a `rejection_reason` is the same pair a
/// finding transition records, so a refused decision stays readable without being
/// mistaken for one that took effect.
///
/// This is a forward migration: a schema-fourteen store is upgraded in place by
/// these statements, and no row it holds is rewritten.
const MIGRATION_15: &str = "
ALTER TABLE findings
    ADD COLUMN verification_status TEXT NOT NULL DEFAULT 'proposed'
        CHECK (verification_status IN (
            'proposed', 'pending', 'static_verified', 'rejected',
            'inconclusive', 'runtime_confirmed', 'runtime_refuted'
        ));

CREATE TABLE verification_targets (
    job_id TEXT NOT NULL REFERENCES jobs (id),
    finding_id TEXT NOT NULL REFERENCES findings (id),
    revision INTEGER NOT NULL,
    evidence_fingerprint TEXT NOT NULL,
    PRIMARY KEY (job_id, finding_id)
);

CREATE TABLE verification_runs (
    id INTEGER PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs (id),
    claim_attempt INTEGER NOT NULL,
    finding_id TEXT NOT NULL REFERENCES findings (id),
    decision TEXT NOT NULL CHECK (decision IN ('confirmed', 'rejected', 'inconclusive')),
    evidence TEXT NOT NULL,
    preconditions TEXT NOT NULL,
    counterevidence TEXT NOT NULL,
    rationale TEXT,
    commit_sha TEXT NOT NULL,
    revision_seen INTEGER,
    fingerprint_seen TEXT,
    revision_current INTEGER,
    fingerprint_current TEXT,
    applied INTEGER NOT NULL CHECK (applied IN (0, 1)),
    rejection_reason TEXT,
    recorded_at TEXT NOT NULL
);

CREATE INDEX verification_runs_by_finding
    ON verification_runs (finding_id, id);

CREATE INDEX verification_runs_by_attempt
    ON verification_runs (job_id, claim_attempt, id);
";

/// Schema version sixteen: the native analysis modules of FR-15 and their lifecycle.
///
/// One row per repository and module: whether the module may run here, the module
/// version the row's state belongs to, and — once a module has run or stated why it
/// could not — the status and reason of that result. The enablement defaults come from
/// D5: secrets, dependencies and rules are on, and documentation and tests are off
/// until a person asks for them, because documentation retrieval is a network question
/// (S8) and test associations are a project-code question (S9).
///
/// The seeded version is the one this build declares, so a repository that arrives with
/// this schema holds no judgement from an earlier build and none of its modules is
/// `stale` on arrival. The version moves with the module ([`native::MODULES`]) and is
/// the one the build that last ran or configured it declared; a later build that
/// declares another one reports the module `stale` (D7). A module version bump
/// therefore also updates the literal below, which is the maintenance step a version
/// move carries.
///
/// The status column holds exactly the five statuses FR-15 names. `enabled` is a
/// boolean flag stored as one so a row cannot hold a third answer. The reason is
/// nullable because a `completed` module may state nothing; every other status has one,
/// and the store refuses a result that omits it. A completed run may state the counts it
/// read, so its scope is visible instead of implied clean.
///
/// The table is a registry, not a log: a module's last result replaces its previous
/// one, and the judgements a module produced are coverage units, where every
/// superseded judgement is kept in the history tables like a reviewer's. Nothing here
/// is derived from a commit, so the rows survive a rebase of the review history.
///
/// A module's result is one repository-wide fact and is the only thing this table
/// holds. What a judgement of a module-owned check means is not: a unit is invalidated
/// by a disable, and moves `stale` when the module's version does, so both are recorded
/// on the unit itself (`coverage_units.module_version` and
/// `coverage_units.module_invalidated_reason`), where each belongs to one candidate's
/// judgement. Reading them from this row would let a run in one candidate revive a
/// judgement in another that was never re-judged.
///
/// This is a forward migration: a schema-fifteen store is upgraded in place, no row it
/// holds is rewritten, and every repository it already stores is registered at the D5
/// defaults and at the version each module declares here. A repository created afterwards
/// is registered when its store is opened, through the same function, so a row a person
/// disabled is never reset and a recorded version is never rewritten.
///
/// This version is still unmerged and was written in place. A store created by an earlier
/// schema-16 build advertises version 16 without `coverage_units.module_version` and
/// `coverage_units.module_invalidated_reason`, so it never runs the `ALTER TABLE`s below
/// and is not upgraded by this build: it must be recreated. A guard inside the migration
/// would hide that — a store missing the columns would then look healthy while its rows
/// hold no module facts — so the version stays as it is and the store is rebuilt instead.
/// Opening such a store fails with [`Error::SchemaShape`], which names the missing column
/// and that remedy.
const MIGRATION_16: &str = "
CREATE TABLE analysis_modules (
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    module_id TEXT NOT NULL CHECK (module_id IN (
        'secrets', 'dependencies', 'rules', 'documentation', 'tests'
    )),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    version INTEGER NOT NULL,
    last_status TEXT CHECK (last_status IS NULL OR last_status IN (
        'completed', 'skipped', 'unsupported', 'failed', 'stale'
    )),
    last_reason TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (repository_id, module_id)
);

INSERT INTO analysis_modules (repository_id, module_id, enabled, version, updated_at)
    SELECT id, 'secrets', 1, 4, datetime('now') FROM repositories;

INSERT INTO analysis_modules (repository_id, module_id, enabled, version, updated_at)
    SELECT id, 'dependencies', 1, 3, datetime('now') FROM repositories;

INSERT INTO analysis_modules (repository_id, module_id, enabled, version, updated_at)
    SELECT id, 'rules', 1, 4, datetime('now') FROM repositories;

INSERT INTO analysis_modules (repository_id, module_id, enabled, version, updated_at)
    SELECT id, 'documentation', 0, 2, datetime('now') FROM repositories;

INSERT INTO analysis_modules (repository_id, module_id, enabled, version, updated_at)
    SELECT id, 'tests', 0, 1, datetime('now') FROM repositories;

ALTER TABLE coverage_units ADD COLUMN module_version INTEGER;

ALTER TABLE coverage_units ADD COLUMN module_invalidated_reason TEXT;
";

/// Schema version seventeen: the documentation module's network opt-in.
///
/// The documentation module of FR-15 (S8) is the one module with a network path, and D5
/// keeps it opted out until a person asks for it. Asking is two decisions, not one: the
/// module runs here, and a network retrieval is permitted here. The first lives in
/// `enabled` and the second in this column, so a person can enable the module and keep it
/// local, which is the only state this build's analyzer can actually serve — it ships no
/// network client and states that in
/// [`native::documentation::NETWORK_ABSENT_REASON`].
///
/// This is its own version rather than an edit of sixteen because sixteen is released:
/// stores created by the build in `main` advertise it, and rewriting its shape in place
/// would refuse them at open with a remedy pointing at a migration that never shipped
/// without the column. Sixteen stays exactly as it was written, and this migration adds
/// one column to it, so a store at sixteen upgrades by the ordinary ladder.
///
/// The column is a boolean the schema holds a boolean in, so a row cannot record a third
/// answer, and it carries the module's own lifecycle in its CHECK: an opt-in exists only
/// for a module that runs, so no row can hold `network = 1` while `enabled = 0`. The store
/// enforces that rather than trusting every writer to remember it, and disabling a module
/// clears the opt-in in the same statement that disables it. It defaults to zero, which is
/// the documented default for every module and the only state a store arriving from
/// sixteen could mean: nothing in that store asked for a network retrieval. Nothing else
/// about a sixteen row is rewritten — not `enabled`, not `last_status`, not `last_reason`
/// — and the one value this migration moves is the
/// documentation module's `version`, whose bump to four is the maintenance step a module
/// version move carries. A row that never recorded a result moves with it, because it
/// holds no judgement of the earlier build; a row that did keeps the version it judged
/// under and therefore reports `stale` with the move and the remedy (D7), instead of
/// passing an earlier build's judgement off as this build's.
const MIGRATION_17: &str = "
ALTER TABLE analysis_modules
    ADD COLUMN network INTEGER NOT NULL DEFAULT 0
        CHECK (network IN (0, 1) AND (network = 0 OR enabled = 1));

UPDATE analysis_modules SET version = 4
 WHERE module_id = 'documentation' AND last_status IS NULL;
";

/// The annotation store of FR-24, added in schema 18.
///
/// One mapper submission is one row, with the nodes, edges, check candidates, evidence ids and
/// gaps it reported beside it. The migration is additive only: no earlier table is altered and no
/// earlier column is reused, so a store at 17 upgrades and keeps every row it holds. The proposal
/// is kept beside the graph rather than in it, because the structural rows the engine derived are
/// facts and a submission is a reading of them.
const MIGRATION_18: &str = "
CREATE TABLE annotations (
    id INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    commit_sha TEXT NOT NULL,
    tree_sha TEXT NOT NULL,
    candidate_id TEXT REFERENCES candidates (id),
    -- `native` is deliberately absent from this set. A native annotation is the projection of
    -- the store's own graph, coverage and finding rows (S3), so a stored row claiming it would be
    -- an impersonation of that projection with no source behind it. The column admits the three
    -- provenances that are proposals: `mapper` is the one this build writes, and `reviewer` and
    -- `user` are admitted with no writer yet so the vocabulary is one.
    provenance TEXT NOT NULL CHECK (provenance IN ('mapper', 'reviewer', 'user')),
    confidence TEXT NOT NULL CHECK (confidence IN ('low', 'medium', 'high')),
    tool TEXT NOT NULL CHECK (tool = 'rg_map_submit'),
    scope TEXT,
    document TEXT NOT NULL,
    submitted_at TEXT NOT NULL
);
CREATE UNIQUE INDEX annotations_by_submission
    ON annotations (repository_id, commit_sha, ifnull(candidate_id, ''), tool, document);
CREATE INDEX annotations_by_revision ON annotations (repository_id, commit_sha);

CREATE TABLE annotation_nodes (
    annotation_id INTEGER NOT NULL REFERENCES annotations (id),
    position INTEGER NOT NULL,
    node_key TEXT NOT NULL,
    path TEXT NOT NULL,
    name TEXT,
    line_start INTEGER,
    line_end INTEGER,
    kind TEXT NOT NULL,
    note TEXT NOT NULL,
    PRIMARY KEY (annotation_id, position)
);

CREATE TABLE annotation_edges (
    annotation_id INTEGER NOT NULL REFERENCES annotations (id),
    position INTEGER NOT NULL,
    from_key TEXT NOT NULL,
    to_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    -- A submitted edge has no exact representation at all: the only value this column holds is
    -- 1, so a bug above it still cannot store a mapper's reading as an established fact.
    inferred INTEGER NOT NULL DEFAULT 1 CHECK (inferred = 1),
    confidence TEXT NOT NULL CHECK (confidence IN ('low', 'medium', 'high')),
    basis TEXT NOT NULL,
    PRIMARY KEY (annotation_id, position)
);

CREATE TABLE annotation_checks (
    annotation_id INTEGER NOT NULL REFERENCES annotations (id),
    position INTEGER NOT NULL,
    node_key TEXT NOT NULL,
    check_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    PRIMARY KEY (annotation_id, position)
);

CREATE TABLE annotation_evidence (
    annotation_id INTEGER NOT NULL REFERENCES annotations (id),
    position INTEGER NOT NULL,
    evidence_id TEXT NOT NULL,
    -- What the id resolved to when the engine accepted it, so a reader can tell a recorded id
    -- from a declared name from a committed path without re-resolving anything.
    resolved TEXT NOT NULL CHECK (resolved IN ('coverage', 'finding', 'declared', 'path')),
    PRIMARY KEY (annotation_id, position)
);

CREATE TABLE annotation_gaps (
    annotation_id INTEGER NOT NULL REFERENCES annotations (id),
    position INTEGER NOT NULL,
    kind TEXT NOT NULL,
    path TEXT,
    line INTEGER,
    note TEXT NOT NULL,
    PRIMARY KEY (annotation_id, position)
);
";

/// The Deep Scan ledger of FR-25, added in schema 19.
///
/// A scan is independent of every development candidate: it pins one committed tree, the lens and
/// its versions, the scope and the budget. The PRD plans exactly these rows (`scan_runs`,
/// `scan_partitions`, `scan_checkpoints`), split here into a scan, its tasks, its per-unit
/// judgements, their evidence and the promotions that admit them into a candidate overlay.
///
/// Additive only: no earlier table is altered and no earlier column is reused. The CHECKs make
/// the guarantees that SQL can hold into facts — a delta cannot exist without a baseline, a scan
/// has no "complete" state to assert, a `not_applicable` needs a rationale. Two guarantees cannot
/// be CHECKs, because they compare a row with another row, and they are enforced by the writer
/// instead: a unit's `judged_commit` is the scan's own commit (`record_scan_unit` takes no commit
/// from its caller), and a promotion is written as `promoted` only after the candidate's head was
/// read and found equal to the scan's commit (`promote_scan`). A reader must not assume the schema
/// covers those two.
const MIGRATION_19: &str = "
CREATE TABLE scans (
    id TEXT PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    -- the ref exactly as it was named, for audit; the pin is the commit and tree below
    reference TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    tree_sha TEXT NOT NULL,
    lens TEXT NOT NULL,
    lens_version TEXT NOT NULL,
    rules_version TEXT NOT NULL,
    catalog_version INTEGER NOT NULL,
    scope TEXT,
    mode TEXT NOT NULL CHECK (mode IN ('full', 'delta')),
    baseline_scan_id TEXT REFERENCES scans (id),
    budget_tokens INTEGER NOT NULL CHECK (budget_tokens > 0),
    budget_seconds INTEGER,
    concurrency INTEGER NOT NULL CHECK (concurrency BETWEEN 1 AND 8),
    -- completion is derived from units and the plan, so there is no 'complete' value to set
    state TEXT NOT NULL CHECK (state IN ('running', 'stopped', 'cancelled', 'exhausted')),
    stop_reason TEXT,
    -- the inventory's own state when the plan was read: recomputing it later would report
    -- today's inventory, not the one this scan planned
    inventory_provenance TEXT NOT NULL,
    inventory_unknowns INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    -- a delta cannot exist without a baseline, and a full scan cannot carry one
    CHECK ((mode = 'delta') = (baseline_scan_id IS NOT NULL))
);
-- The same request names the same scan. The index is separate from the table because a UNIQUE
-- constraint cannot hold an expression, and a NULL scope or baseline must still collide with
-- itself: two full scans of one tree are one scan, not one per NULL.
CREATE UNIQUE INDEX scans_identity ON scans (
    repository_id, commit_sha, lens, ifnull(scope, ''), mode, ifnull(baseline_scan_id, '')
);

CREATE TABLE scan_tasks (
    id TEXT PRIMARY KEY,
    scan_id TEXT NOT NULL REFERENCES scans (id),
    partition TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('map', 'hunt', 'verify')),
    state TEXT NOT NULL CHECK (state IN ('planned', 'claimed', 'finished', 'failed', 'stopped')),
    attempts INTEGER NOT NULL DEFAULT 0,
    failure_reason TEXT,
    -- null until a worker reports its own usage: never defaulted to zero
    tokens_used INTEGER,
    started_at TEXT,
    finished_at TEXT,
    UNIQUE (scan_id, partition, kind)
);

CREATE TABLE scan_units (
    id INTEGER PRIMARY KEY,
    scan_id TEXT NOT NULL REFERENCES scans (id),
    path TEXT NOT NULL,
    name TEXT,
    check_id TEXT NOT NULL,
    check_version TEXT NOT NULL,
    evidence_fingerprint TEXT NOT NULL,
    lens_version TEXT NOT NULL,
    outcome TEXT CHECK (outcome IN ('passed', 'failed', 'not_applicable', 'inconclusive')),
    reason TEXT,
    missing TEXT,
    judged_commit TEXT NOT NULL,
    recorded_at TEXT NOT NULL,
    -- S10: a not_applicable is excluded scope only with a rationale
    CHECK (outcome IS NULL OR outcome <> 'not_applicable'
           OR (reason IS NOT NULL AND trim(reason) <> ''))
);
CREATE UNIQUE INDEX scan_units_identity ON scan_units (
    scan_id, path, ifnull(name, ''), check_id, evidence_fingerprint
);

CREATE TABLE scan_evidence (
    scan_unit_id INTEGER NOT NULL REFERENCES scan_units (id),
    position INTEGER NOT NULL,
    evidence_id TEXT NOT NULL,
    PRIMARY KEY (scan_unit_id, position)
);

CREATE TABLE scan_promotions (
    id INTEGER PRIMARY KEY,
    scan_id TEXT NOT NULL REFERENCES scans (id),
    candidate_id TEXT NOT NULL REFERENCES candidates (id),
    generation INTEGER NOT NULL,
    validated_commit TEXT NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN ('promoted', 'refused')),
    reason TEXT,
    recorded_at TEXT NOT NULL,
    UNIQUE (scan_id, candidate_id, generation)
);
";

/// The inventory's own uncertainty, carried with the scan that planned under it.
///
/// A report must state what the scan read, not what a later build's bound would read, so the
/// reason the provenance is what it is, whether the bounded read stopped, and the bound it stopped
/// at are all stored with the scan. Additive only: a store from schema 19 keeps every scan and
/// reads an empty reason and `false`/`NULL` for the two facts it never recorded — which is the
/// honest value, since that plan did not record them, and the report says so instead of inventing
/// a whole-tree read.
const MIGRATION_20: &str = "
ALTER TABLE scans ADD COLUMN inventory_reason TEXT NOT NULL DEFAULT '';
ALTER TABLE scans ADD COLUMN inventory_truncated INTEGER NOT NULL DEFAULT 0;
ALTER TABLE scans ADD COLUMN inventory_limit INTEGER;
";

/// Every forward migration, applied in order until [`SCHEMA_VERSION`] is reached.
const MIGRATIONS: [&str; SCHEMA_VERSION as usize] = [
    MIGRATION_1,
    MIGRATION_2,
    MIGRATION_3,
    MIGRATION_4,
    MIGRATION_5,
    MIGRATION_6,
    MIGRATION_7,
    MIGRATION_8,
    MIGRATION_9,
    MIGRATION_10,
    MIGRATION_11,
    MIGRATION_12,
    MIGRATION_13,
    MIGRATION_14,
    MIGRATION_15,
    MIGRATION_16,
    MIGRATION_17,
    MIGRATION_18,
    MIGRATION_19,
    MIGRATION_20,
];

/// The columns this build reads and writes at [`SCHEMA_VERSION`].
///
/// A column a migration adds in place while its version is unmerged is named here
/// once: a store an earlier build of that version created advertises the version
/// without the column, so the version alone does not say what the store holds.
/// [`check_shape`] reads this at open, and a missing part is reported there instead of
/// by the first query that reads it.
const REQUIRED_COLUMNS: [(&str, &str); 3] = [
    ("coverage_units", "module_version"),
    ("coverage_units", "module_invalidated_reason"),
    ("analysis_modules", "network"),
];

/// One node of a stored mapper annotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationNode {
    /// The submission-local key edges and checks refer to.
    pub key: String,
    /// Repository-relative path the node sits in.
    pub path: String,
    /// The symbol's name, when the mapper stated one.
    pub name: Option<String>,
    /// First line of the node, when the mapper stated one.
    pub line_start: Option<usize>,
    /// Last line of the node, when the mapper stated one.
    pub line_end: Option<usize>,
    /// The node kind the mapper named.
    pub kind: String,
    /// Why the mapper put this node in the map.
    pub note: String,
}

/// One edge of a stored mapper annotation. Always inferred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationEdge {
    /// The key of the node the edge leaves.
    pub from: String,
    /// The key of the node the edge reaches.
    pub to: String,
    /// The edge kind the mapper named.
    pub kind: String,
    /// The mapper's confidence in this edge.
    pub confidence: String,
    /// What the mapper's reading rests on.
    pub basis: String,
}

/// One check candidate of a stored mapper annotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationCheck {
    /// The key of the node the check would be about.
    pub node: String,
    /// A catalog check id.
    pub check: String,
    /// Why the check applies here.
    pub reason: String,
}

/// One evidence id of a stored mapper annotation, with what it resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationEvidence {
    /// The id exactly as the mapper cited it.
    pub id: String,
    /// What it resolved to: `coverage`, `finding`, `declared` or `path`.
    pub source: String,
}

/// One gap of a stored mapper annotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationGap {
    /// What kind of gap it is.
    pub kind: String,
    /// Where the gap is, when the mapper could place it.
    pub path: Option<String>,
    /// The line the gap is at, when the mapper stated one.
    pub line: Option<usize>,
    /// What could not be established.
    pub note: String,
}

/// One stored mapper annotation, whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Annotation {
    /// The store's row id.
    pub id: i64,
    /// The commit the annotation is about.
    pub commit: String,
    /// That commit's tree, as the mapper stated it.
    pub tree: String,
    /// The candidate whose scan proposed it, when there was one.
    pub candidate: Option<String>,
    /// `mapper`, `reviewer` or `user`; never `native`, which is a projection.
    pub provenance: String,
    /// The mapper's own confidence.
    pub confidence: String,
    /// The tool the submission came through.
    pub tool: String,
    /// The scope the mapper read, when it stated one.
    pub scope: Option<String>,
    /// When the store accepted it.
    pub submitted_at: String,
    /// The nodes the mapper proposed.
    pub nodes: Vec<AnnotationNode>,
    /// The edges the mapper proposed, all inferred.
    pub edges: Vec<AnnotationEdge>,
    /// The checks the mapper wants applied.
    pub checks: Vec<AnnotationCheck>,
    /// The evidence ids it cited, with what each resolved to.
    pub evidence: Vec<AnnotationEvidence>,
    /// The gaps it reported.
    pub gaps: Vec<AnnotationGap>,
}

/// One accepted submission, as `record_annotation` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedAnnotation {
    /// The store's row id.
    pub id: i64,
    /// The commit the annotation is about.
    pub commit: String,
    /// That commit's tree, as the mapper stated it.
    pub tree: String,
    /// The candidate it was recorded for, when there was one.
    pub candidate: Option<String>,
    /// `mapper`.
    pub provenance: String,
    /// The mapper's own confidence.
    pub confidence: String,
    /// The scope the mapper read, when it stated one.
    pub scope: Option<String>,
    /// How many nodes were stored.
    pub nodes: usize,
    /// How many edges were stored.
    pub edges: usize,
    /// How many check candidates were stored.
    pub checks: usize,
    /// How many evidence ids resolved.
    pub evidence: usize,
    /// How many gaps were stored.
    pub gaps: usize,
    /// True when this exact submission was already stored, so nothing was written.
    pub duplicate: bool,
    /// When the store accepted it (the first acceptance, for a duplicate).
    pub submitted_at: String,
}

/// One evidence source of one annotation: whether that submission could consult it, and how many
/// of the annotation's ids resolved from it.
///
/// The two are computed together by [`Annotation::sources`], so a report can never call a source
/// unavailable while counting the ids that came from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnnotationSource {
    /// `coverage`, `finding`, `declared` or `path`.
    pub source: &'static str,
    /// Whether this submission could resolve an id from this source.
    pub available: bool,
    /// How many of this annotation's evidence ids resolved from it.
    pub ids: usize,
}

impl Annotation {
    /// The evidence sources this submission could consult, with what it resolved from each.
    ///
    /// Availability is a property of the submission, not of the query that reads it: recorded
    /// coverage and finding evidence hangs off a candidate, so an annotation bound to one could
    /// cite it and one bound to a bare revision could not. A declared catalog name and a committed
    /// path need no candidate. The count comes from the same pass, so `available` is false only
    /// when the count is zero — the contradiction a report had when a mixed-scope query stated
    /// availability from the query while counting ids from the submissions.
    pub fn sources(&self) -> [AnnotationSource; 4] {
        let scoped = self.candidate.is_some();
        let mut sources = [AnnotationSource {
            source: reviewgraph_core::mapper::EVIDENCE_SOURCES[0],
            available: false,
            ids: 0,
        }; 4];
        for (index, name) in reviewgraph_core::mapper::EVIDENCE_SOURCES
            .iter()
            .enumerate()
        {
            let ids = self
                .evidence
                .iter()
                .filter(|evidence| evidence.source == *name)
                .count();
            let could = scoped || matches!(*name, "declared" | "path");
            sources[index] = AnnotationSource {
                source: name,
                available: could || ids > 0,
                ids,
            };
        }
        sources
    }
}

/// A repository as keyed by its canonical common Git directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    id: i64,
    common_dir: PathBuf,
}

impl Repository {
    /// Canonical absolute path of the common Git directory.
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }
}

/// One candidate: a stable identity bound to a branch, a pinned base and a head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Stable identifier minted once and preserved across restarts.
    pub id: String,
    /// Full symbolic name of the bound branch, e.g. `refs/heads/feature`.
    pub branch_ref: String,
    /// Base revision exactly as supplied when the candidate was opened.
    pub base_revision: String,
    /// Commit the base revision resolved to when the candidate was opened.
    pub base_commit: String,
    /// Commit the bound branch resolved to when the candidate was opened.
    pub head_commit: String,
    /// Review generation of this candidate.
    pub generation: i64,
    /// Lifecycle state, `open` for a freshly opened candidate.
    pub state: String,
    /// Optional statement of intent supplied when the candidate was opened.
    pub intent: Option<String>,
    /// Why the candidate was closed, when it was closed with a reason.
    pub closed_reason: Option<String>,
}

/// What to bind when opening a candidate.
#[derive(Debug, Clone, Copy)]
pub struct OpenCandidate<'a> {
    /// Base revision to pin to the commit it resolves to now.
    pub base: &'a str,
    /// Branch to bind: a full ref name, a short branch name, or `None` for the
    /// branch checked out in the worktree the candidate is opened from.
    pub branch: Option<&'a str>,
    /// Optional statement of intent recorded with the candidate.
    pub intent: Option<&'a str>,
}

/// How a candidate's tracked base advanced to the commit it now pins.
///
/// FR-14 admits these two shapes as its first promotion paths, and both are decided
/// from Git ancestry alone: a patch identity and a cumulative diff are discovery hints,
/// never evidence of equivalence, so no advance outside them is promoted at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseAdvance {
    /// The pinned base commit is an ancestor of the new base commit.
    FastForward,
    /// The new base commit is a merge whose parents include the pinned base commit.
    Merge,
}

impl BaseAdvance {
    /// The stable name a report and a JSON envelope spell this shape with.
    pub fn name(self) -> &'static str {
        match self {
            Self::FastForward => "fast_forward",
            Self::Merge => "merge",
        }
    }
}

/// What one promotion did to a candidate's pinned base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromotionOutcome {
    /// The base moved, and every judged check was read against the promoted tree.
    Applied,
    /// The branch does not incorporate the new base, so the base stays pinned.
    Pinned,
    /// The candidate already pins the commit the reference resolves to.
    Unchanged,
}

impl PromotionOutcome {
    /// The stable name a report and a JSON envelope spell this outcome with.
    pub fn name(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Pinned => "pinned",
            Self::Unchanged => "unchanged",
        }
    }
}

/// One finding a promotion carries, and whether its own evidence still stands.
///
/// A promotion never rewrites a finding: this is what the stored rows already state,
/// read against the head the promotion validated. `evidence_current` is true only when
/// every primary scope still holds the code it was seen with at that head; a scope with
/// no baseline, or one whose code moved, is not established, and an unestablished
/// evidence is never reported as applicable (FR-14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotedFinding {
    /// Stable identifier minted when the finding was first recorded.
    pub id: String,
    /// Key the finding's producer deduplicates it by.
    pub deduplication_key: String,
    /// Lifecycle state the finding holds now, unchanged by the promotion.
    pub state: String,
    /// Verification state the finding holds now, unchanged by the promotion.
    pub verification_status: VerificationStatus,
    /// True when every primary scope still holds the code it was seen with at the head.
    pub evidence_current: bool,
}

/// The findings one promotion carries, partitioned by what their rows state.
///
/// The three sections are disjoint and decided from the stored state alone: a
/// lifecycle-open finding is preserved wherever its evidence stands, a closure whose
/// verification is confirmed stays confirmed, and every other recorded fix is carried
/// as unverified — it is never counted as resolved by a promotion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotionFindings {
    /// Findings in `open` or `needs_revalidation`, in deduplication-key order.
    pub preserved: Vec<PromotedFinding>,
    /// Closures whose challenge confirmed them, in deduplication-key order.
    pub confirmed_resolutions: Vec<PromotedFinding>,
    /// Recorded fixes nobody confirmed, in deduplication-key order.
    pub unverified_fixes: Vec<PromotedFinding>,
}

/// What one promotion did, and what it did to the candidate's evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotionReport {
    /// The candidate row after the promotion, which is the row before it when the
    /// promotion was pinned or unchanged.
    pub candidate: Candidate,
    /// Base revision the candidate pinned before the promotion.
    pub from_revision: String,
    /// Base commit the candidate pinned before the promotion.
    pub from_base: String,
    /// The reference exactly as the caller supplied it.
    pub to_revision: String,
    /// The commit that reference resolved to now.
    pub to_base: String,
    /// The commit the candidate's branch resolves to now.
    pub head: String,
    /// How the advance relates to the pinned base, decided from Git ancestry alone.
    pub advance: BaseAdvance,
    /// What the promotion did.
    pub outcome: PromotionOutcome,
    /// True when the promotion wrote nothing because the base already pinned it.
    pub duplicate: bool,
    /// Why the base did not move, when it did not.
    pub reason: Option<String>,
    /// Every judged check and the state it has against the promoted tree, empty when
    /// the base did not move.
    pub coverage: Vec<CoverageUnit>,
    /// The findings the promotion carries, and whether their evidence stands.
    pub findings: PromotionFindings,
}

impl PromotionReport {
    /// Every judged check whose coverage the promotion keeps.
    pub fn kept(&self) -> impl Iterator<Item = &CoverageUnit> {
        self.coverage
            .iter()
            .filter(|unit| unit.state == CoverageState::Current)
    }

    /// Every judged check whose input moved, so it has to be judged again.
    pub fn stale(&self) -> impl Iterator<Item = &CoverageUnit> {
        self.coverage
            .iter()
            .filter(|unit| unit.state == CoverageState::Stale)
    }

    /// Every check nobody judged, whose state is neither a pass nor a loss.
    pub fn unreviewed(&self) -> impl Iterator<Item = &CoverageUnit> {
        self.coverage
            .iter()
            .filter(|unit| unit.state == CoverageState::Unreviewed)
    }

    /// True when the promotion left work owed: it was pinned, or a check must be judged
    /// again before the candidate's coverage describes its tree.
    pub fn incomplete(&self) -> bool {
        self.outcome == PromotionOutcome::Pinned || self.stale().next().is_some()
    }
}

/// Rows of stored graph revisions selected by the retention rule.
///
/// A collection reports the same shape as a dry run of the same rule at the
/// same cutoff, so the counts are comparable across the two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retention {
    /// The cutoff the rule applied, in the form the store records timestamps.
    pub cutoff: String,
    /// Stored revisions older than the cutoff that no candidate references.
    pub graph_revisions: u64,
    /// Definitions that belong to those revisions.
    pub definitions: u64,
    /// Resolved call edges that belong to those revisions.
    pub resolved_calls: u64,
    /// Unresolved call sites that belong to those revisions.
    pub unresolved_call_sites: u64,
}

/// What a dry run can tell about collection without touching the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetentionPreview {
    /// No store exists yet, so nothing can be collected.
    NoStore,
    /// The store predates the retention column and cannot answer until upgraded.
    Outdated {
        /// The schema version found on disk.
        version: i64,
    },
    /// The store answered the same rule collection would apply.
    Store(Retention),
}

/// The number of rows persisted for one graph revision.
///
/// A caller compares these counts across two stores of the same revision to see
/// that the rows were replaced rather than duplicated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphCounts {
    /// Extracted definitions, including module namespace symbols.
    pub definitions: u64,
    /// Resolved call edges stored for the revision.
    pub resolved_calls: u64,
    /// Call sites that produced no resolved call edge.
    pub unresolved_call_sites: u64,
}

/// One durable hook event as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Row identifier inside this store.
    pub id: i64,
    /// Hook that observed it, e.g. `post-commit`.
    pub kind: String,
    /// The ref or commit the event concerns.
    pub reference: String,
    /// When the store recorded it, in the form the store dates rows.
    pub recorded_at: String,
}

/// The event a recording stored, and whether it had already been recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedEvent {
    /// The stored row, whether this recording wrote it or found it.
    pub event: Event,
    /// True when an identical event was already stored, so nothing was written.
    pub duplicate: bool,
}

/// The outcome of reconciling stored events with the commits Git's refs reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventSync {
    /// Whether `HEAD` is detached in the worktree the reconciliation ran in.
    ///
    /// A detached commit is on no branch, so it is not recorded: saying so is
    /// what keeps its absence from looking like a clean result.
    pub detached_head: bool,
    /// Commits that had no event before this reconciliation.
    pub recorded: u64,
    /// Reachable commits whose event was already stored.
    pub already_recorded: u64,
    /// Stored events whose commit no current ref reaches any more.
    pub marked_missing: u64,
}

/// What the store knows about this repository's daemon, across restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonRecord {
    /// `running` while the daemon recorded its start, `stopped` once it ended.
    pub state: String,
    /// When the daemon last recorded its start, in the form the store dates rows.
    pub started_at: Option<String>,
    /// When the daemon last recorded its end, if it ended cleanly.
    pub stopped_at: Option<String>,
    /// When a reconciliation last completed successfully.
    pub last_reconciled_at: Option<String>,
    /// When a reconciliation last failed.
    pub last_failure_at: Option<String>,
    /// Why that reconciliation failed, exactly as the daemon reported it.
    pub last_failure_reason: Option<String>,
}

/// One durable review job as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// Stable identifier minted when the job was first submitted.
    pub id: String,
    /// Candidate the job reviews for.
    pub candidate_id: String,
    /// Immutable commit the job reviews.
    pub commit: String,
    /// Candidate generation the job was created for.
    pub generation: i64,
    /// Kind of work, e.g. `review` or `native`.
    pub kind: String,
    /// Lifecycle state: `queued`, `claimed`, `finished` or `failed`.
    pub state: String,
    /// How many claims the job has taken.
    pub attempts: i64,
    /// How many claims the job may take before it is exhausted.
    pub max_attempts: i64,
    /// When the current lease ends, in the form the store dates rows.
    pub lease_expires_at: Option<String>,
    /// Why the job failed, when it failed with a recorded reason.
    pub failure_reason: Option<String>,
    /// When the job was first submitted, in the form the store dates rows.
    pub created_at: String,
}

/// The job a submission stored, and whether it had already been stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmittedJob {
    /// The stored row, whether this submission wrote it or found it.
    pub job: Job,
    /// True when the same job was already stored, so nothing was written.
    pub duplicate: bool,
}

/// What asking the queue for one job produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// The job this claim now holds, with its lease and attempt count updated,
    /// and the token that proves this claimant is the one holding it.
    Claimed { job: Job, token: String },
    /// Nothing was due, because every stored job is finished, failed or leased.
    Empty,
    /// A due job reached its attempt limit and was not handed out again.
    Exhausted(Job),
}

/// What became of one result submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultOutcome {
    /// The result belonged to the current generation and was stored now.
    Accepted,
    /// The result had already been accepted, so nothing was written twice.
    Duplicate,
    /// The job's generation is no longer current; the result is history only.
    Rejected {
        /// Generation the job was created for.
        job_generation: i64,
        /// Generation the candidate holds now.
        candidate_generation: i64,
    },
}

/// The job whose result was submitted, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedJob {
    /// The stored job after the submission.
    pub job: Job,
    /// Whether the result was accepted, repeated or rejected as stale.
    pub outcome: ResultOutcome,
    /// Generation the candidate holds now.
    pub candidate_generation: i64,
}

/// One stored result row of a job: the durable fact a worker run may be judged by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobResult {
    /// Candidate generation the result was submitted for.
    pub generation: i64,
    /// True when the result belonged to the current generation and was accepted.
    pub accepted: bool,
    /// Why the result was rejected, when it was.
    pub reason: Option<String>,
    /// When the result was recorded, in the form the store dates rows.
    pub recorded_at: String,
}

/// The job a failure marked, and whether it had already failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedJob {
    /// The stored job after the failure.
    pub job: Job,
    /// True when the job had already failed, so nothing was rewritten.
    pub duplicate: bool,
}

/// One lens the router selected, as the store recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedReview {
    /// The built-in lens name.
    pub lens: String,
    /// The queued review job this lens owns.
    pub job_id: String,
    /// The checks the reviewer must judge.
    pub checks: Vec<String>,
    /// The symbols the review focuses on.
    pub symbols: Vec<String>,
    /// Why the lens applies, when the router said so.
    pub reason: Option<String>,
}

/// One accepted routing decision and the review work it owns.
///
/// The reply is the whole answer, whether the decision was recorded now or
/// found already stored: a duplicate submission reports the same jobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedPlan {
    /// The router job after the submission.
    pub job: Job,
    /// Risk the router selected.
    pub risk: String,
    /// One entry per selected lens, in plan order.
    pub reviews: Vec<RoutedReview>,
    /// One entry per set-aside lens, in plan order.
    pub skipped: Vec<SkippedLens>,
    /// What the decision rests on: the engine's reads and the router's claims.
    pub observations: Vec<RouteObservation>,
    /// True when the decision was already stored, so nothing was written.
    pub duplicate: bool,
}

/// Where one observation of a routing decision came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationSource {
    /// The engine read it from the pinned commit.
    Derived,
    /// The router declared it, because the engine cannot read it.
    Declared,
}

impl ObservationSource {
    /// The stable name reports and rows use.
    pub fn name(self) -> &'static str {
        match self {
            ObservationSource::Derived => "derived",
            ObservationSource::Declared => "declared",
        }
    }

    /// The source `name` spells, or `None` when it names none.
    fn parse(name: &str) -> Option<ObservationSource> {
        match name {
            "derived" => Some(ObservationSource::Derived),
            "declared" => Some(ObservationSource::Declared),
            _ => None,
        }
    }
}

/// One property of the change a routing decision rests on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteObservation {
    /// The observation, in the catalog's spelling.
    pub observation: String,
    /// Whether the engine read it or the router declared it.
    pub source: ObservationSource,
    /// The router's justification, absent when the engine read the observation.
    pub reason: Option<String>,
}

/// One plan the engine refused to route, kept as history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteRefusal {
    /// The router job whose plan was refused.
    pub job_id: String,
    /// Candidate the plan claimed to route.
    pub candidate_id: String,
    /// Commit the plan claimed to route.
    pub commit: String,
    /// Candidate generation the refusal was recorded for.
    pub generation: i64,
    /// The check the plan named that the change does not make applicable.
    pub check: String,
    /// Why the plan was not routed.
    pub reason: String,
    /// When the store recorded the refusal.
    pub recorded_at: String,
}

/// The stable reason a coverage submission is refused for passing with no evidence.
///
/// An uncited pass is the inheritance FR-28 S1 forbids, so the store refuses it
/// instead of recording a verdict that every read would treat as success.
pub const COVERAGE_MISSING_EVIDENCE_REASON: &str = "missing_evidence";

/// The stable reason a coverage submission is refused for failing with no finding.
///
/// A failure states that a defect exists; without a stored finding of this
/// candidate at the judged commit, there is nothing the verdict is about.
pub const COVERAGE_MISSING_FINDING_REASON: &str = "missing_finding";

/// The stable reason a coverage submission is refused for not saying why a check
/// does not apply.
pub const COVERAGE_MISSING_REASON_REASON: &str = "missing_reason";

/// The stable reason a coverage submission is refused for not saying what an
/// inconclusive check is missing.
pub const COVERAGE_MISSING_GAP_REASON: &str = "missing_gap";

/// Prefix of the reason an evidence id earns when nothing resolves it.
///
/// The reason carries the id itself, so the reviewer learns which citation named
/// nothing instead of only that one of them did.
pub const COVERAGE_UNKNOWN_EVIDENCE_PREFIX: &str = "evidence_not_found:";

/// Prefix of the reason an evidence id earns when it belongs to another candidate.
pub const COVERAGE_EVIDENCE_OTHER_CANDIDATE_PREFIX: &str = "evidence_other_candidate:";

/// Prefix of the reason a commit citation earns when it names another revision.
pub const COVERAGE_EVIDENCE_NOT_AT_COMMIT_PREFIX: &str = "evidence_not_at_commit:";

/// Prefix of the reason an evidence id earns when only another check declares it.
///
/// Evidence names are declared per check, so an id another check's row owns is a
/// check the submission does not name, and it cannot justify this verdict.
pub const COVERAGE_EVIDENCE_OTHER_CHECK_PREFIX: &str = "evidence_other_check:";

/// Prefix of the reason a citation earns when it names a revision but no path.
///
/// A revision alone says where to look and nothing about what to read, so it is the
/// same opacity an opaque label is: the rule refuses it instead of counting the
/// reviewed commit as evidence.
pub const COVERAGE_EVIDENCE_NO_PATH_PREFIX: &str = "evidence_no_path:";

/// Prefix of the reason a citation earns when its path is not evidence for the check.
///
/// A path the change touched is still not evidence for a check unless it is source
/// code or a kind the check's own record declares: a touched note is not what a
/// behavior judgement reads.
pub const COVERAGE_EVIDENCE_KIND_PREFIX: &str = "evidence_kind_not_declared:";

/// Prefix of the reason a submission earns when it leaves one of its check's required
/// evidence entries unsatisfied.
///
/// A check's record names the evidence it reads, so a claim that omits one of those
/// entries rests on less than the check states. The reason lists every entry still
/// missing, because "something is absent" tells the reviewer nothing they can act on.
pub const COVERAGE_EVIDENCE_REQUIRED_PREFIX: &str = "evidence_required_missing:";

/// Prefix of the reason an evidence id earns when it resolves but does not touch the
/// reviewed change.
///
/// The reason carries the id and, after it, what makes it irrelevant: a citation of a
/// path the change does not show, a stored identifier recorded at another revision, or
/// a stored finding bound to no symbol the change shows. The engine checks that
/// evidence *touches* the change, never that it proves the claim.
pub const COVERAGE_EVIDENCE_NOT_IN_CHANGE_PREFIX: &str = "evidence_not_in_change:";

/// The reason a module's last result carries once the module is disabled.
///
/// Disabling invalidates the result rather than deleting it: the module never runs
/// again until a person enables it, and a result that stayed `completed` would keep
/// passing by inheritance, which D1 forbids. The reason states what happened and that a
/// later run is what restores the judgement, so a re-enabled module reports `stale`
/// instead of inheriting its old verdict.
pub const DISABLED_RESULT_REASON: &str =
    "the module was disabled after this result, so it no longer stands; the next run judges again";

/// The reason a module's last result carries when the call that disabled it also cleared the
/// network decision that result was judged under.
///
/// Disabling clears the documentation module's recorded opt-in in the same statement that
/// disables it ([`Database::set_module_enabled`]), so a result already stating the opt-in as
/// on would keep stating a decision the store no longer holds. The sentence names the
/// disablement, the decision the call cleared, and the remedy, and the result stays `stale`,
/// so the invalidation a disablement records is not lost.
pub const DISABLED_NETWORK_CLEARED_RESULT_REASON: &str = "the module was disabled after this \
     result and the network opt-in it held was cleared with it, so the result no longer stands \
     and the next run judges again without it";

/// The reason the documentation module's result carries once its network opt-in is turned
/// on.
///
/// The opt-in is part of the module's input state (D7): a judgement recorded with the local
/// sources only describes a different question than a run that may read the network, so
/// turning the decision on invalidates the result it judged under and the coverage units
/// that judgement produced, exactly as a module version move does. The sentence names both
/// facts a reader needs — the decision that stands now, and that the result recorded before
/// it no longer stands — and the remedy, which is the next run. It states no decision the
/// earlier result was recorded under, because two decisions with no run between them would
/// make that claim false.
pub const NETWORK_OPT_IN_ON_RESULT_REASON: &str = "the documentation module's network opt-in \
     is on now, so the result recorded before this decision no longer stands and the next run \
     judges the change with the opt-in on";

/// The reason the documentation module's result carries once its network opt-in is turned
/// off. It states the decision that stands now, so a reader is never shown the one a later
/// decision superseded — two decisions with no run between them leave the second one here.
pub const NETWORK_OPT_IN_OFF_RESULT_REASON: &str = "the documentation module's network opt-in \
     is off now, so the result recorded before this decision no longer stands and the next run \
     judges the change against the local sources again";

/// What a coverage unit's recorded judgement currently means for the candidate.
///
/// The state is derived on every read from the stored row, the check's catalog
/// version and the commits between the judgement and the pinned head, so no read
/// rewrites a unit and a superseded verdict is history rather than an edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageState {
    /// Nothing was judged for this unit yet, so routing may ask for it.
    Unreviewed,
    /// The judgement was made at the current head from current dependencies.
    Current,
    /// A dependency or the check's definition version moved after the judgement.
    Stale,
}

impl CoverageState {
    /// The stable name reports and rows use.
    pub fn name(self) -> &'static str {
        match self {
            CoverageState::Unreviewed => "unreviewed",
            CoverageState::Current => "current",
            CoverageState::Stale => "stale",
        }
    }
}

/// Why a recorded judgement no longer describes the pinned head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Staleness {
    /// The check's definition changed since the judgement.
    CheckVersion {
        /// The digest recorded with the judgement.
        judged: String,
        /// The digest the installed check carries now.
        installed: String,
    },
    /// A promoted scan unit's judgement belongs to another tree or another check definition.
    ///
    /// The scan's evidence is revision-bound: when the candidate's head is no longer the commit
    /// the scan judged, or the check's definition has moved since, the unit is historical and
    /// reads `stale`. It never reads `verified`, because it never becomes a native pass.
    Scan {
        /// The commit the scan judged the unit at, or the check version it recorded.
        judged: String,
        /// The commit the inventory was read at, or the check version installed now.
        current: String,
        /// What moved: `commit` or `check_version`.
        moved: &'static str,
    },
    /// The check the judgement was made under is no longer installed.
    Retired {
        /// The digest recorded with the judgement.
        judged: String,
    },
    /// A symbol identity the judgement depended on changed after it was judged.
    Symbol {
        /// The `{file}#{name}` identity that changed.
        id: String,
    },
    /// A file of a path kind the judgement depends on changed after it was judged.
    ///
    /// The kind is reported whole: a changed fixture stales every test check that
    /// declares fixtures, and the reason names the kind and each file that moved so a
    /// reader sees that cost instead of a single hidden path.
    PathKind {
        /// The path kind that moved.
        kind: PathKind,
        /// Every changed file of that kind, sorted.
        files: Vec<String>,
    },
    /// Source code the judgement depends on changed after it was judged.
    ///
    /// Source is not a [`PathKind`]: the classifier keeps a reviewed source file out of
    /// every kind so it is never also data, so a native module that declares it reads
    /// source names the files themselves rather than a kind. A judgement depends on it
    /// only when its module declares the read (D7), and the reason names every changed
    /// file for the same reason a kind does.
    SourceFiles {
        /// Every changed source file, sorted.
        files: Vec<String>,
    },
    /// The module that owns the judged check moved to another version.
    ///
    /// A module's own status being `stale` (D7) is the module-level statement of this;
    /// the unit is the same fact seen from the judgement it was made under, and it is
    /// invalidated exactly as a catalog change invalidates one.
    ModuleVersion {
        /// The module whose version moved.
        module: String,
        /// The version the store recorded for the judgement.
        recorded: u32,
        /// The version the engine declares now.
        declared: u32,
    },
    /// The judgement predates the module facts this store records.
    ///
    /// A unit written before the store kept the module version it was judged under has
    /// no recorded fact to compare, and an unknown version is not a current one: nothing
    /// says which analyzer read the change, so the check has to be judged again (D7). A
    /// later fact recorded on the unit itself — an invalidation — is reported as
    /// [`Staleness::ModuleInvalidated`] instead, because it says more than the absence
    /// does.
    ModuleUntracked {
        /// The module that owns the judged check.
        module: String,
    },
    /// The module that owns the judged check does not stand behind a completed run.
    ///
    /// It is `skipped` because a person disabled it, `stale` because the module reported
    /// `stale` since — its input or its own version moved (D7) — or `stale` because it
    /// was disabled after its last result and has not run since: none is a completed
    /// run, so the judgement it produced is not current and the check has to be judged
    /// again (D1, D7).
    ModuleInvalidated {
        /// The module whose judgement no longer stands.
        module: String,
        /// The status the module reports now.
        status: ModuleStatus,
        /// Why the module reports that status.
        reason: String,
    },
}

impl Staleness {
    /// The stable reason this staleness reports, naming what moved.
    pub fn message(&self) -> String {
        match self {
            Staleness::CheckVersion { judged, installed } => format!(
                "the check's definition changed: version {installed} is installed, {judged} was judged"
            ),
            Staleness::Retired { judged } => format!(
                "the check is no longer installed; the judgement was made under version {judged}"
            ),
            Staleness::Scan {
                judged,
                current,
                moved,
            } => match *moved {
                "check_version" => format!(
                    "the check's definition moved from {judged} to {current} since the scan judged \
                     this unit"
                ),
                _ => format!(
                    "the scan judged this unit at {judged}, not at this inventory's commit \
                     {current}"
                ),
            },
            Staleness::Symbol { id } => format!("`{id}` changed after the judgement"),
            Staleness::PathKind { kind, files } => format!(
                "files of kind `{}` changed after the judgement: {}",
                kind.name(),
                files.join(", ")
            ),
            Staleness::SourceFiles { files } => format!(
                "source code changed after the judgement: {}",
                files.join(", ")
            ),
            Staleness::ModuleVersion {
                module,
                recorded,
                declared,
            } => format!(
                "the `{module}` module version changed: version {declared} is declared, {recorded} was recorded"
            ),
            Staleness::ModuleUntracked { module } => format!(
                "the unit predates the module facts: the `{module}` module version it was judged under was not recorded"
            ),
            Staleness::ModuleInvalidated {
                module,
                status,
                reason,
            } => format!(
                "the `{module}` module reports `{}`: {reason}",
                status.as_str()
            ),
        }
    }
}

/// How narrow a file dependency is, so a stale reason names the scope that moved rather
/// than the broadest one that also covers it. `source` is the narrowest, because a
/// source file is exactly what a module read; `configuration` is last because it covers
/// whole families of files and therefore says the least about a specific change; `data`
/// is just above it for the same reason.
fn specificity(read: ModuleRead) -> u8 {
    match read {
        ModuleRead::Source => 11,
        ModuleRead::Kind(kind) => match kind {
            PathKind::Slo => 10,
            PathKind::Migration => 9,
            PathKind::Fixture => 8,
            PathKind::Environment => 7,
            PathKind::Benchmark => 6,
            PathKind::Test => 5,
            PathKind::Format => 4,
            PathKind::Documentation => 3,
            PathKind::Data => 2,
            PathKind::Configuration => 1,
        },
    }
}

/// One judgement recorded for a coverage unit.
///
/// The outcome is `None` for a unit that exists but was never judged; that is
/// `unreviewed`, and it is never a pass. `symbols` and `path_kinds` are the concrete
/// dependencies of the reviewed change at the scope the check's `invalidation` field
/// declares at judging time, plus the file classes the native module that owns the check
/// declares it reads. A symbol dependency is the changed definition; a file dependency
/// is a path kind or the source class, so `not_applicable` and `inconclusive` rest on
/// the same evidence a `passed` would.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageJudgement {
    /// Candidate the judgement belongs to.
    pub candidate_id: String,
    /// The check whose unit this is.
    pub check: String,
    /// The check's own version (the digest of its definition) when it was judged.
    pub check_version: String,
    /// The commit the unit was judged at.
    pub judged_commit: String,
    /// The recorded outcome; `None` is an unreviewed unit.
    pub outcome: Option<Outcome>,
    /// Why a `not_applicable` check does not apply; `None` for every other outcome.
    pub reason: Option<String>,
    /// What an `inconclusive` check is missing; `None` for every other outcome.
    pub missing: Option<String>,
    /// The evidence ids the judgement rests on, in recorded order.
    pub evidence: Vec<String>,
    /// The `{file}#{name}` symbols the judgement depends on, in recorded order.
    pub symbols: Vec<String>,
    /// The file dependencies the judgement depends on, as stable names in sorted order:
    /// a path kind, or `source` for the source class a native module declares it reads.
    pub path_kinds: Vec<String>,
    /// The version of the native analysis module that owns the check, as this build
    /// declared it when the judgement was recorded; `None` for a check no module owns
    /// and for a judgement made before the store recorded it.
    pub module_version: Option<u32>,
    /// The reason a disabled module invalidated this judgement, or `None`. A
    /// re-judgement of the unit replaces it, which is what makes it a fact about this
    /// candidate's judgement alone.
    pub module_invalidated_reason: Option<String>,
    /// When the store recorded the judgement.
    pub recorded_at: String,
}

/// One reviewer submission's judgement of one check, as it reaches the gate.
///
/// This is the only shape that becomes coverage. The evidence ids are the citations
/// the reviewer's submission holds for the check; `reason` and `missing` are the
/// statements the two non-pass outcomes cannot omit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverageSubmission<'a> {
    /// Outcome the check reached, as the catalog spells it.
    pub outcome: &'a str,
    /// Evidence ids the judgement rests on.
    pub evidence: &'a [&'a str],
    /// Why a `not_applicable` check does not apply; required for that outcome.
    pub reason: Option<&'a str>,
    /// What an `inconclusive` check is missing; required for that outcome.
    pub missing: Option<&'a str>,
    /// True when the caller states the judgement is history, never the current verdict.
    pub historical: bool,
}

/// What a `failed` outcome rests on, which the outcome gate checks before the judgement
/// becomes coverage.
///
/// The gate requires a failure to have a finding behind it, because a failure states
/// that a defect exists. What that finding has to be differs between the two things that
/// can state a failure, and the difference is stated here rather than inferred from the
/// check's owner, so no caller can drift into the weaker rule by accident:
///
/// - A reviewer's failure rests on a finding **first seen at the judged commit** (W7). A
///   finding reported at an earlier commit is not evidence that the defect is still
///   there, and letting a reviewer restate an old finding at a new head would turn
///   presence into a fresh verdict. That is [`FailedSupport::JudgedCommit`], and it is
///   what [`Database::record_coverage`] states.
/// - A native module re-runs its own scan, so it has contact a reviewer does not: at a new
///   head its scan may re-find, character for character, a hit whose finding this
///   candidate already holds from the commit that first saw it. Restating the failure
///   would otherwise be impossible, and the coverage unit would stay stale for a defect
///   the engine can still see. That is [`FailedSupport::ReFoundScan`], reachable only
///   through [`Database::record_native_coverage`].
///
/// Neither is sufficiency. The module case is the whole predicate in
/// [`Database::failure_rests_on_finding`], and it is narrower than the reviewer's rule, not
/// wider: presence plus contact, per module. The gate still does not learn that the finding
/// proves the failure; it learns that the analyzer looked again and found the same thing at
/// the same place, in its own scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedSupport<'a> {
    /// A reviewer's failure: a finding of this candidate first seen at the judged commit.
    JudgedCommit,
    /// A native module's re-judgement: the module that owns the judged check, and every
    /// deduplication key its own scan produced at the judged commit.
    ReFoundScan {
        /// The module whose finding the failure may rest on, or `None` when no module owns
        /// the check being judged.
        module: Option<ModuleId>,
        /// Every key the module's own scan produced at the judged commit.
        keys: &'a [String],
    },
}

impl<'a> FailedSupport<'a> {
    /// The support a native module's judgement has: the module that owns `check`, and the
    /// keys its own scan produced at the judged commit.
    ///
    /// The module is derived from the check the judgement is about rather than named by the
    /// caller, so a module never presents another module's scan keys as the contact for its
    /// own failure: only the owner of a check can judge it, and a check no module owns has
    /// no module, so no finding is attributable to it.
    pub fn re_found_scan(check: &str, keys: &'a [String]) -> Self {
        FailedSupport::ReFoundScan {
            module: native::module_of_check(check).map(native::ModuleDefinition::id),
            keys,
        }
    }
}

/// One current coverage unit and the state its row has now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageUnit {
    /// The recorded judgement.
    pub judgement: CoverageJudgement,
    /// The state derived for the candidate's pinned head.
    pub state: CoverageState,
    /// Why the judgement is stale, absent when it is current or unreviewed.
    pub staleness: Option<Staleness>,
}

/// The provenance of a row the candidate's own coverage supplies.
pub const PROVENANCE_NATIVE: &str = "native";

/// The provenance of a row a promoted scan unit supplies.
pub const PROVENANCE_SCAN: &str = "scan";

/// One stored judgement projected onto one attack surface unit's coverage row.
///
/// The row is not a stored thing: it is what the store's own coverage row says about one
/// `(surface unit, check, evidence fingerprint, lens version)` of the surface inventory
/// (FR-24). `covers` is the question the store alone can answer — whether the judgement's
/// recorded dependency scope includes this unit — and `note` states why it does not when it
/// does not, so an uncovered unit reads `unverified` with a reason instead of a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceRow {
    /// The catalog check the row is about.
    pub check: String,
    /// The version of the installed check definition, which is the row's lens version.
    pub lens_version: String,
    /// The stored outcome, absent when nothing was judged or the unit is unreviewed.
    pub outcome: Option<Outcome>,
    /// The state the store derives for the judgement.
    pub state: CoverageState,
    /// Why the judgement is stale, absent when it is current or unreviewed.
    pub staleness: Option<Staleness>,
    /// The statement a `not_applicable` judgement carries; the row is excluded scope.
    pub reason: Option<String>,
    /// What an `inconclusive` judgement is missing.
    pub missing: Option<String>,
    /// The commit the judgement was made at, present only when the judgement covers this unit.
    pub judged_commit: Option<String>,
    /// The commit any stored judgement of this check was recorded at, whether or not it covers
    /// this unit, or `None` when the store holds no judgement of the check at all.
    ///
    /// The two fields answer different questions: `judged_commit` says "this judgement is about
    /// this unit", and `recorded_commit` says "a judgement exists, and this is the tree it was
    /// made of". A caller that must not claim a judgement of another tree as its own reads this
    /// one, and a caller reporting the absence of any judgement reads `None`.
    pub recorded_commit: Option<String>,
    /// Whether the judgement's recorded scope includes this unit.
    pub covers: bool,
    /// Why the judgement does not cover this unit, absent when it does not cover it.
    pub note: Option<String>,
    /// What the row's evidence is: `native` for a judgement the candidate's own coverage holds,
    /// `scan` for a unit a promotion admitted from a scan. The two are never merged into one
    /// number, so a reader can always tell which standing a row has.
    pub provenance: &'static str,
    /// The scan whose promotion admitted this row, absent for a native row. Two scans can promote
    /// evidence for one candidate, so a scan row that named no scan would be unattributable.
    pub scan: Option<String>,
}

/// The stored coverage and findings of one candidate, projected onto a surface inventory.
///
/// It is a read model over the tables that already exist — `coverage_units` with its
/// dependencies and its derived state, and `findings` with its scopes — so the attack
/// surface map is the projection FR-24 describes and not a second store. Loading it once per
/// report keeps the derivation in one place: [`Database::coverage_state`] decides what a
/// judgement's state is now, and this decides what a judgement says about one inventory
/// unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceProjection {
    candidate_id: String,
    head: String,
    base: String,
    judged: BTreeMap<String, CoverageUnit>,
    findings: Vec<Finding>,
    /// The scan units a promotion admitted for this candidate, projected beside the native
    /// coverage rather than copied into it.
    promoted: Vec<PromotedScanUnit>,
}

impl SurfaceProjection {
    /// Load the candidate's stored coverage and findings.
    pub fn load(database: &Database, candidate: &str) -> Result<Self, Error> {
        let stored = database
            .candidate(candidate)?
            .ok_or_else(|| Error::CandidateNotFound {
                id: candidate.to_owned(),
            })?;
        let head = database.pinned_head(&stored)?;
        let mut judged = BTreeMap::new();
        for unit in database.coverage_state(candidate)? {
            judged.insert(unit.judgement.check.clone(), unit);
        }
        Ok(Self {
            candidate_id: candidate.to_owned(),
            head,
            base: stored.base_commit.clone(),
            judged,
            findings: database.findings(candidate)?,
            promoted: database.promoted_scan_units(candidate)?,
        })
    }

    /// The candidate the projection was loaded for.
    pub fn candidate_id(&self) -> &str {
        &self.candidate_id
    }

    /// The candidate's pinned head, which is the commit its judgements describe.
    pub fn head(&self) -> &str {
        &self.head
    }

    /// The candidate's pinned base.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Every finding of the candidate, whether or not it attaches to a unit.
    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    /// The row the store's own coverage says about one unit and one check.
    ///
    /// `ref_commit` is the commit the inventory was read at. A judgement made about another
    /// commit covers nothing here: the report says so with both commits named, because
    /// evidence of a different tree is not evidence of this one.
    pub fn row(
        &self,
        ref_commit: &str,
        check: &str,
        path: &str,
        symbol: Option<&str>,
        evidence: &str,
        path_kinds: &[&str],
    ) -> SurfaceRow {
        let installed = catalog::get(check).map(catalog::CheckRecord::version);
        let Some(unit) = self.judged.get(check) else {
            // Nothing native covers this check at all. A promoted scan unit may still be
            // evidence about this unit, and it is reported as scan evidence, not as a native
            // pass — and never when the row's tree is not the tree it judged.
            if let Some(row) = self.scan_row(ref_commit, check, path, symbol, evidence) {
                return row;
            }
            return SurfaceRow {
                check: check.to_owned(),
                lens_version: installed.unwrap_or_default(),
                outcome: None,
                state: CoverageState::Unreviewed,
                staleness: None,
                reason: None,
                missing: None,
                judged_commit: None,
                recorded_commit: None,
                covers: false,
                note: Some(
                    "no judgement of this check is recorded for the candidate, so nothing was \
                     assessed"
                        .to_owned(),
                ),
                provenance: PROVENANCE_NATIVE,
                scan: None,
            };
        };
        let judgement = &unit.judgement;
        let covers = self.head == ref_commit && covers(judgement, path, symbol);
        let note = if self.head != ref_commit {
            Some(format!(
                "the candidate's pinned head is {}, not this inventory's commit {ref_commit}: \
                 the judgement describes another tree and covers nothing here",
                self.head
            ))
        } else if !covers {
            // The recorded scopes are named, and the kinds are stated as what they are: the
            // class whose change invalidates the judgement, never evidence that the unit was
            // read. A reader has to be able to see why nothing covers this unit.
            let kinds = if path_kinds.is_empty() {
                "none".to_owned()
            } else {
                path_kinds.join(", ")
            };
            Some(format!(
                "the judgement's recorded scope does not include this unit (recorded symbols: \
                 {}; recorded invalidation scopes: {}; this unit's kinds: {})",
                list(&judgement.symbols),
                list(&judgement.path_kinds),
                kinds
            ))
        } else {
            None
        };
        let lens_version = installed.unwrap_or_else(|| judgement.check_version.clone());
        if !covers {
            // A promoted scan unit about this exact surface unit is evidence of its own; it is
            // reported beside the judgement that does not cover the unit, never as that
            // judgement's outcome.
            if let Some(row) = self.scan_row(ref_commit, check, path, symbol, evidence) {
                return row;
            }
            // The judgement is not about this unit, so none of its facts may be reported as
            // this unit's: the row states that nothing covers it and the note says why.
            return SurfaceRow {
                check: check.to_owned(),
                lens_version,
                outcome: None,
                state: CoverageState::Unreviewed,
                staleness: None,
                reason: None,
                missing: None,
                judged_commit: None,
                recorded_commit: Some(judgement.judged_commit.clone()),
                covers: false,
                note,
                provenance: PROVENANCE_NATIVE,
                scan: None,
            };
        }
        SurfaceRow {
            check: check.to_owned(),
            lens_version,
            outcome: judgement.outcome,
            state: unit.state,
            staleness: unit.staleness.clone(),
            reason: judgement.reason.clone(),
            missing: judgement.missing.clone(),
            judged_commit: Some(judgement.judged_commit.clone()),
            recorded_commit: Some(judgement.judged_commit.clone()),
            covers: true,
            note: None,
            provenance: PROVENANCE_NATIVE,
            scan: None,
        }
    }

    /// The row a promoted scan unit supplies about this unit, when one does.
    ///
    /// The unit is matched by its **full identity** — path, symbol name, check and the inventory's
    /// evidence fingerprint — because the fingerprint is what tells two shapes at one path apart.
    /// A judgement about one shape is not evidence about its sibling, so matching on path and
    /// check alone would let one fingerprinted judgement cover a unit nothing was judged about.
    /// The row is current only when the scan judged this very commit and the check's definition
    /// has not moved since: either difference makes it evidence about another tree or another rule
    /// set, which reads `stale` and never `verified`.
    fn scan_row(
        &self,
        ref_commit: &str,
        check: &str,
        path: &str,
        symbol: Option<&str>,
        evidence: &str,
    ) -> Option<SurfaceRow> {
        let name = symbol
            .and_then(|symbol| symbol.split_once('#'))
            .map(|(_, name)| name);
        let unit = self.promoted.iter().find(|unit| {
            unit.check == check
                && unit.path == path
                && unit.name.as_deref() == name
                && unit.evidence == evidence
        })?;
        let outcome = Outcome::from_name(&unit.outcome)?;
        let installed = catalog::get(check).map(catalog::CheckRecord::version);
        let current = unit.judged_commit == ref_commit
            && installed.as_deref() == Some(unit.check_version.as_str());
        let (state, staleness) = if current {
            (CoverageState::Current, None)
        } else if unit.judged_commit != ref_commit {
            (
                CoverageState::Stale,
                Some(Staleness::Scan {
                    judged: unit.judged_commit.clone(),
                    current: ref_commit.to_owned(),
                    moved: "commit",
                }),
            )
        } else {
            (
                CoverageState::Stale,
                Some(Staleness::Scan {
                    judged: unit.check_version.clone(),
                    current: installed.clone().unwrap_or_default(),
                    moved: "check_version",
                }),
            )
        };
        Some(SurfaceRow {
            check: check.to_owned(),
            lens_version: installed.unwrap_or_else(|| unit.check_version.clone()),
            outcome: Some(outcome),
            state,
            staleness,
            reason: unit.reason.clone(),
            // An inconclusive judgement's statement of what it lacked travels with it: the row is
            // the whole of what the scan said about this unit.
            missing: unit.missing.clone(),
            judged_commit: Some(unit.judged_commit.clone()),
            recorded_commit: Some(unit.judged_commit.clone()),
            covers: true,
            note: None,
            provenance: PROVENANCE_SCAN,
            scan: Some(unit.scan.clone()),
        })
    }

    /// The findings that attach to one unit, by the two rules the projection documents.
    ///
    /// A native `rules` finding attaches when its deduplication key names this unit's exact
    /// path and a line range that overlaps the unit's line. Any finding attaches when one of
    /// its recorded symbol scopes equals the unit's own declaration identity. Nothing
    /// attaches by file: a finding about one symbol is not evidence about a neighbour, and a
    /// finding that attaches to no unit is reported as unattached instead of spread.
    ///
    /// `ref_commit` is the commit the inventory was read at. When the candidate's pinned head
    /// is another commit the rows cover nothing, and neither does any attachment: an attachment
    /// is the same evidence claim the row refused, so one rule decides both.
    pub fn attached(
        &self,
        ref_commit: &str,
        path: &str,
        line_start: usize,
        line_end: usize,
        symbol: Option<&str>,
    ) -> Vec<&Finding> {
        if self.head != ref_commit {
            return Vec::new();
        }
        self.findings
            .iter()
            .filter(|finding| {
                if let Some(symbol) = symbol
                    && finding.symbols.iter().any(|scope| scope == symbol)
                {
                    return true;
                }
                match native::rules::key_place(&finding.deduplication_key) {
                    Some((finding_path, start, end)) => {
                        finding_path == path && start <= line_end && line_start <= end
                    }
                    None => false,
                }
            })
            .collect()
    }
}

/// The scope a coverage judgement covers.
///
/// Three statements, and only these:
///
/// 1. A symbol dependency is the identity a judgement was made on, so it covers the unit that
///    carries that identity and nothing else.
/// 2. A judgement whose evidence cites the unit's own path at the judged commit covers it. The
///    citation is contact with that file made by the judgement itself, and it is recorded
///    exactly; a citation of one path covers no other path.
/// 3. A native module that scanned a changed file read that file's whole text — the rules
///    module matches every line of it — so a module's judgement covers every unit of a file
///    whose changed definition it recorded, because the module says so by recording a symbol
///    in that file.
///
/// A recorded path kind does **not** cover a unit. The store records a kind dependency to say
/// what *invalidates* a judgement — any file of that kind that changes — and not which files
/// the judgement read, because what a program reads needs program analysis the design deleted
/// (see the store's own coverage documentation). Reading it as read-scope would claim every
/// configuration file was assessed because one judgement declared the configuration class, and
/// that is exactly the "100% of a known subset" error FR-24 forbids. A source-class dependency
/// is the same statement in the other direction: it says a source change invalidates the
/// judgement, not that the scan read every source file.
///
/// The cost is stated rather than hidden: a configuration or data unit carries no symbol, so it
/// reads `unverified` unless a judgement cites its path (statement 2) or a module recorded a
/// change in it (statement 3), and the row's note says which scopes the judgement did record.
fn covers(judgement: &CoverageJudgement, path: &str, symbol: Option<&str>) -> bool {
    if let Some(symbol) = symbol
        && judgement.symbols.iter().any(|recorded| recorded == symbol)
    {
        return true;
    }
    if judgement
        .evidence
        .iter()
        .any(|id| cited_path(id, &judgement.judged_commit) == Some(path))
    {
        return true;
    }
    if let Some(definition) = native::module_of_check(&judgement.check) {
        let reads_this_file = definition.reads().iter().any(|read| match read {
            ModuleRead::Source => is_source_code(path),
            ModuleRead::Kind(kind) => path_kinds(path).contains(kind),
        });
        let recorded_file = judgement
            .symbols
            .iter()
            .any(|recorded| recorded.rsplit_once('#').map(|(file, _)| file) == Some(path));
        if reads_this_file && recorded_file {
            return true;
        }
    }
    false
}

impl SurfaceRow {
    /// What this row's stored state says, in FR-24's four labels plus the excluded case.
    ///
    /// A judgement whose recorded scope does not include the unit says nothing about it, so
    /// the row is `unverified` whatever the judgement itself concluded — that is the whole
    /// point of projecting coverage per surface unit instead of per file. A stale
    /// judgement that does cover the unit is `stale`, an unjudged unit is `unverified`, and a
    /// current judgement is `verified` only when it passed: `failed` is a supported failure
    /// (the store refuses one with no finding behind it), `not_applicable` is excluded scope,
    /// and `inconclusive` is a gap, never a pass.
    /// Whether this row is a judgement that covers the unit, is current and concluded
    /// `inconclusive`.
    ///
    /// The row is labelled `unverified` — FR-24's gloss for it is "unknown, pending, incomplete,
    /// not yet assessed" — but it is not unjudged: a judgement with an outcome was made, so the
    /// unit counts as evaluated and never as clean.
    pub fn is_inconclusive_current(&self) -> bool {
        self.covers
            && self.state == CoverageState::Current
            && self.outcome == Some(Outcome::Inconclusive)
    }

    pub fn label(&self) -> RowLabel {
        if !self.covers {
            return RowLabel::Unverified;
        }
        match self.state {
            CoverageState::Stale => RowLabel::Stale,
            CoverageState::Unreviewed => RowLabel::Unverified,
            CoverageState::Current => match self.outcome {
                Some(Outcome::Passed) => RowLabel::Verified,
                Some(Outcome::Failed) => RowLabel::Failed,
                Some(Outcome::NotApplicable) => RowLabel::NotApplicable,
                Some(Outcome::Inconclusive) | None => RowLabel::Unverified,
            },
        }
    }
}

/// The path one evidence identifier cites at `commit`, when it cites one.
///
/// The shape is the store's `<sha>:<path>` form, read exhaustively as the gate reads it: an id
/// with a colon is a citation and never opaque text. The commit half has to be hex digits and to
/// name the judged commit — the full id, or an abbreviation the judged id starts with, which is
/// the same binding the store accepted when it recorded the judgement. A citation of another
/// commit names no path here, and a bare identifier (a declared evidence name) cites none.
fn cited_path<'a>(evidence_id: &'a str, commit: &str) -> Option<&'a str> {
    let (sha, path) = commit_path_shape(evidence_id)?;
    if !commit_reference(sha) || sha.len() > commit.len() {
        return None;
    }
    commit
        .to_ascii_lowercase()
        .starts_with(&sha.to_ascii_lowercase())
        .then_some(path)
}

/// One list of names as a sentence, or a statement that the list is empty.
fn list(names: &[String]) -> String {
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    }
}

/// The result of recording one judgement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedCoverage {
    /// The current judgement of that unit after the write, or the historical one
    /// when no current judgement exists.
    pub judgement: CoverageJudgement,
    /// The unit's state after the write.
    pub state: CoverageState,
    /// Why the unit's current judgement is stale, absent when it is not.
    pub staleness: Option<Staleness>,
    /// True when the identical judgement was already stored, so nothing was written.
    pub duplicate: bool,
    /// True when the caller stated the judgement is historical, so it never became current.
    pub historical: bool,
}

/// One native analysis module's state after a change, and whether the change moved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleChange {
    /// The result the module reports now.
    pub module: ModuleResult,
    /// True when the write moved the row; a repeat of the stored state writes nothing.
    pub changed: bool,
}

/// One native analysis module as one candidate's report has to state it.
///
/// [`Database::analysis`] answers for the repository: it is the setting view, and what it
/// reports is the newest judgement any candidate made. A report about one candidate must
/// not claim another candidate's verdict, so [`Database::candidate_analysis`] states the
/// verdict this candidate holds and carries the repository's own result beside it instead
/// of in place of it: a module that failed or went stale elsewhere stays visible without
/// being read as this candidate's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateAnalysis {
    /// The verdict this candidate holds, derived from its own judgements.
    pub candidate: ModuleResult,
    /// The repository-wide result of the same module, as [`Database::analysis`] derives it.
    pub repository: ModuleResult,
}

/// What one native analysis module did at one candidate's pinned commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeAnalysisRun {
    /// The result the module reports after the run.
    pub module: ModuleResult,
    /// The pinned commit the module read.
    pub commit: String,
    /// What the run read and found; absent when the module did not scan.
    pub scan: Option<NativeScan>,
    /// The redacted findings the run reported, in path and line order.
    pub findings: Vec<NativeFinding>,
}

/// How much one module read, and how much of it the store did not already hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeScan {
    /// Files of a kind the module reads that the change added or modified.
    pub files_read: usize,
    /// Of those, source files.
    pub source_files: usize,
    /// Of those, configuration and environment files.
    pub config_files: usize,
    /// Of those, data artifacts.
    pub artifact_files: usize,
    /// The hits the scan found: a credential shape for the secrets module, a matched
    /// advisory for the dependencies module, a rule match the base commit did not already
    /// hold for the rules module, an undocumented item for the documentation module, and a
    /// gap or a deleted-production association for the tests module.
    pub findings: usize,
    /// Hits the store did not already hold.
    pub new_findings: usize,
}

/// One redacted finding a native module reported.
///
/// It carries what the finding row carries and nothing of a value: the rule, the place,
/// the module's identifier for the hit and the two dimensions (D3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFinding {
    /// The stable rule identifier that matched, or the advisory's own identifier.
    pub rule: String,
    /// Repository-relative path of the file.
    pub path: String,
    /// First line of the hit, 1-based.
    pub line_start: usize,
    /// Last line of the hit, 1-based.
    pub line_end: usize,
    /// The module's identifier for the hit: the masked value for a credential shape,
    /// `package@version` for a dependency advisory, and the catalog check a matched rule
    /// maps to for a rule match.
    pub identifier: String,
    /// How bad the hit is: the rule's severity, or the advisory's.
    pub severity: String,
    /// How sure the hit is: the rule's confidence for a credential shape, `high` for an
    /// advisory matched exactly against a fresh cache, and the rule's own confidence —
    /// never `high` — for a rule match.
    pub confidence: String,
    /// The key the store deduplicated it by.
    pub deduplication_key: String,
    /// True when this run wrote the finding; false when the store already held it.
    pub new: bool,
}

/// The analysis one claim attempt recorded, as the store persisted it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedAnalysis {
    /// The job whose analysis this is.
    pub job_id: String,
    /// The commit the analysis was recorded for.
    pub commit: String,
    /// The claim attempt the analysis was recorded for.
    pub attempt: i64,
    /// The candidate generation the analysis was recorded for.
    pub generation: i64,
    /// When the store recorded it, in the form the store dates rows.
    pub recorded_at: String,
    /// True when the identical payload was already recorded, so nothing was written.
    pub duplicate: bool,
}

/// The states a finding may hold in its reconciliation lifecycle.
pub const FINDING_STATES: &[&str] = &["open", "resolved", "obsolete", "needs_revalidation"];

/// Refusal: the job a verifier submission names is not verifier work.
pub const JOB_NOT_VERIFY_REASON: &str = "job_not_verify";

/// Refusal: the document names no hypothesis at all.
pub const MISSING_HYPOTHESIS_REASON: &str = "missing_hypothesis";

/// Refusal: a named hypothesis is not a target of this verify job.
pub const HYPOTHESIS_NOT_TARGET_REASON: &str = "hypothesis_not_target";

/// Refusal: the decision names the same hypothesis more than once.
pub const DUPLICATE_HYPOTHESIS_REASON: &str = "duplicate_hypothesis";

/// Refusal: the submission holds more hypotheses than one batch may carry.
pub const BATCH_TOO_LARGE_REASON: &str = "batch_too_large";

/// Refusal: a rejection cites no counterevidence.
pub const MISSING_COUNTEREVIDENCE_REASON: &str = "missing_counterevidence";

/// Refusal: a rejection's counterevidence holds no code citation of the pin.
pub const COUNTEREVIDENCE_NOT_CODE_REASON: &str = "counterevidence_not_code";

/// Refusal: a verifier citation is a bare commit id, not a commit-path citation.
pub const EVIDENCE_BARE_COMMIT_REASON: &str = "evidence_bare_commit";

/// Refusal: an evidence identifier is not attached to the finding it is cited for.
pub const EVIDENCE_NOT_ATTACHED_REASON: &str = "evidence_not_attached";

/// Refusal: the same attempt already recorded a different decision for the finding.
pub const CONFLICTING_RESUBMISSION_REASON: &str = "conflicting_resubmission";

/// The recorded reason a decision is refused because the finding left `pending`.
pub const ALREADY_DECIDED_REASON: &str = "already_decided";

/// The transition reason an applied `enrich` records when the finding already spent
/// its one further challenge (D9), so no third hand-over was written.
pub const RECHALLENGE_EXHAUSTED_REASON: &str = "rechallenge_exhausted";

/// The verification state of a finding, from FR-23 S2.
///
/// It is not the finding's lifecycle: [`FINDING_STATES`] is what the reconciliation
/// protocol moves, and this is what the independent challenge concluded. A state
/// says whether a finding may be published, not whether the reviewer closed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationStatus {
    /// Nobody has challenged the finding yet, which is every finding this slice
    /// records and every finding stored before this state existed.
    Proposed,
    /// A verify job holds the finding and has not decided it.
    Pending,
    /// An independent verifier confirmed the finding from the evidence it read.
    StaticVerified,
    /// An independent verifier rejected the finding, citing counterevidence.
    Rejected,
    /// The evidence the verifier was given did not decide the hypothesis.
    Inconclusive,
    /// A runtime execution confirmed the claim in the environment it tested.
    RuntimeConfirmed,
    /// A runtime execution refuted the claim in the environment it tested.
    RuntimeRefuted,
}

impl VerificationStatus {
    /// The stable name the row and every report spell this state with.
    pub fn as_str(self) -> &'static str {
        match self {
            VerificationStatus::Proposed => "proposed",
            VerificationStatus::Pending => "pending",
            VerificationStatus::StaticVerified => "static_verified",
            VerificationStatus::Rejected => "rejected",
            VerificationStatus::Inconclusive => "inconclusive",
            VerificationStatus::RuntimeConfirmed => "runtime_confirmed",
            VerificationStatus::RuntimeRefuted => "runtime_refuted",
        }
    }

    /// The state `name` spells, or `None` when it spells none of them.
    pub fn parse(name: &str) -> Option<VerificationStatus> {
        match name {
            "proposed" => Some(VerificationStatus::Proposed),
            "pending" => Some(VerificationStatus::Pending),
            "static_verified" => Some(VerificationStatus::StaticVerified),
            "rejected" => Some(VerificationStatus::Rejected),
            "inconclusive" => Some(VerificationStatus::Inconclusive),
            "runtime_confirmed" => Some(VerificationStatus::RuntimeConfirmed),
            "runtime_refuted" => Some(VerificationStatus::RuntimeRefuted),
            _ => None,
        }
    }
}

/// What became of one hypothesis of a verifier submission.
///
/// A batch applies one decision to every hypothesis it names, so each one is
/// reported with its own outcome: a finding that moved on stays in the history
/// while the others are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationOutcome {
    /// The finding was `pending` and the decision moved its verification state.
    Applied,
    /// This claim attempt already recorded this identical decision, so nothing was
    /// written and the finding still holds what that decision left it in.
    Replayed,
    /// The finding's revision or fingerprint moved after the hand-over.
    Stale,
    /// The finding already held a decision that this submission does not repeat.
    AlreadyDecided,
    /// The candidate is closed, so no decision may change its findings.
    Closed,
}

impl VerificationOutcome {
    /// The stable name an acknowledgement spells this outcome with.
    pub fn name(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Replayed => "replayed",
            Self::Stale => "stale",
            Self::AlreadyDecided => "already_decided",
            Self::Closed => "closed",
        }
    }
}

/// One hypothesis's outcome and the verification state it holds afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HypothesisOutcome {
    /// The finding the decision concerned.
    pub finding_id: String,
    /// Whether the decision was applied, or why it was only recorded.
    pub outcome: VerificationOutcome,
    /// The finding's verification state after the submission.
    pub verification_status: VerificationStatus,
}

/// One accepted `rg_verify_submit` document and what it did.
///
/// Every named hypothesis is listed in submission order, whether its decision was
/// applied or recorded as history. `duplicate` is true only when every one of them
/// was an identical replay, so a partly replayed batch reports the outcome of each
/// hypothesis instead of hiding the work it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    /// The verify job whose claim submitted the decision.
    pub job_id: String,
    /// The pinned commit the decision was validated against.
    pub commit: String,
    /// The claim attempt that submitted it.
    pub attempt: i64,
    /// True when every hypothesis repeated a decision already recorded, so nothing
    /// was written.
    pub duplicate: bool,
    /// One outcome per named hypothesis, in submission order.
    pub outcomes: Vec<HypothesisOutcome>,
}

/// Why a verifier submission was refused, or which store read failed.
///
/// A refusal is a whole-document answer: it writes no finding, run, transition or
/// coverage row, so a caller that sees it knows the store is exactly as it found
/// it. The reasons are the stable strings of [`JOB_NOT_VERIFY_REASON`] and its
/// siblings.
#[derive(Debug)]
pub enum VerificationError {
    /// The document does not match the `rg_verify_submit` contract, or it names
    /// neither of the two hypothesis fields.
    Payload(reviewgraph_core::Error),
    /// A class A refusal: nothing was written.
    Refused {
        /// The stable reason the submission was refused.
        reason: &'static str,
    },
    /// A store or committed-tree read failed, which is not a refusal.
    Store(Error),
}

impl fmt::Display for VerificationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Payload(error) => write!(formatter, "{error}"),
            Self::Refused { reason } => write!(formatter, "verification refused: {reason}"),
            Self::Store(error) => write!(formatter, "{error}"),
        }
    }
}

impl StdError for VerificationError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Payload(error) => Some(error),
            Self::Store(error) => Some(error),
            Self::Refused { .. } => None,
        }
    }
}

impl From<Error> for VerificationError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

impl From<rusqlite::Error> for VerificationError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(Error::Sqlite(error))
    }
}

impl From<reviewgraph_core::Error> for VerificationError {
    fn from(error: reviewgraph_core::Error) -> Self {
        Self::Store(Error::CommittedTree(error))
    }
}

/// One stored finding as the store persists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Stable identifier minted when the finding was first recorded.
    pub id: String,
    /// Candidate the finding belongs to.
    pub candidate_id: String,
    /// Key the finding's producer deduplicates it by.
    pub deduplication_key: String,
    /// Lifecycle state: `open`, `resolved`, `obsolete` or `needs_revalidation`.
    pub state: String,
    /// Verification state, separate from the lifecycle state above.
    ///
    /// A finding is published only when this is `static_verified` or
    /// `runtime_confirmed`; a finding the finding slice records is `proposed`, and a
    /// finding a reconciliation creates is `pending` for its verify job.
    pub verification_status: VerificationStatus,
    /// Commit the finding was first seen at.
    pub first_seen_commit: String,
    /// Fingerprint of the evidence the finding was last recorded with.
    ///
    /// This is the fingerprint a reconciliation operation echoes: a proposal that
    /// carries any other value describes state the finding has already moved past.
    /// It is recomputed from this finding's id, revision, state and evidence, so a
    /// value computed for another finding names nothing here.
    pub evidence_fingerprint: String,
    /// How many transitions have been applied to this finding.
    ///
    /// Every applied transition grows it, including one that changes only the
    /// state, so two proposals that echo the same fingerprint cannot both apply.
    pub revision: i64,
    /// Short human title of the finding.
    pub title: String,
    /// Full detail of the finding.
    pub detail: String,
    /// The symbol scopes the finding concerns, in recorded order.
    pub symbols: Vec<String>,
}

/// The `create` a reconciliation applied for one finding.
///
/// A finding row carries its lifecycle and verification state and the detail its
/// reviewer wrote; the dimensions of the claim it was proposed as — severity,
/// confidence, reachability, exploitability and the blast radius — travel in the
/// validated `rg_submit` payload the reconciliation kept. This is that payload and
/// the deduplication key that names the proposal inside it, so a reader can find
/// the claim without a second copy of it anywhere. Nothing here parses the payload:
/// the reader that needs a field extracts it from the canonical text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingProposal {
    /// Key the finding's producer deduplicated it by, which names the `create`.
    pub deduplication_key: String,
    /// The canonical `rg_submit` payload the claim was proposed in.
    pub payload: String,
}

/// What to record when creating one finding.
///
/// A symbol scope is an identifier of the form `{file}#{name}`, exactly what
/// [`reviewgraph_core::reconcile::symbol_id`] returns: the store intersects
/// those identifiers with the definitions and resolved calls it persisted for
/// the reviewed commit.
#[derive(Debug, Clone, Copy)]
pub struct NewFinding<'a> {
    /// Candidate the finding belongs to.
    pub candidate: &'a str,
    /// Key the finding's producer deduplicates it by.
    pub deduplication_key: &'a str,
    /// Lifecycle state, one of [`FINDING_STATES`].
    pub state: &'a str,
    /// Commit the finding was first seen at.
    pub first_seen_commit: &'a str,
    /// Fingerprint of the evidence the finding was recorded with.
    pub evidence_fingerprint: &'a str,
    /// Short human title of the finding.
    pub title: &'a str,
    /// Full detail of the finding.
    pub detail: &'a str,
    /// The symbol scopes the finding concerns, as `{file}#{name}` identifiers.
    ///
    /// Each row records `first_seen_commit` as the commit the scope was seen at and,
    /// when this store can read that commit's span for it, the source hash of what it
    /// read. The scope is the finding's own code (`primary`), so a state change is
    /// judged against it; a commit or span that cannot be read leaves the hash unset,
    /// which makes the scope `no_baseline` rather than any kind of claim.
    pub symbols: &'a [&'a str],
}

/// A related selection that returned history, so reconciliation runs.
pub const RECONCILIATION_APPLIED: &str = "applied";

/// A related selection that returned nothing, so reconciliation is skipped.
pub const RECONCILIATION_SKIPPED: &str = "skipped";

/// One proposal as the store validated it, applied or not.
///
/// Every proposal leaves one of these, so a refusal is data the caller reads
/// rather than an error, and a stale proposal stays in the history next to the
/// reconciliation it could not overwrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    /// Row identifier, which is also the order the proposals were submitted in.
    pub id: i64,
    /// The reviewer job whose claim recorded the proposal.
    pub job_id: String,
    /// The finding the proposal concerned; `None` for a refused `create`.
    pub finding_id: Option<String>,
    /// The operation exactly as the reviewer proposed it.
    pub operation: String,
    /// The claim attempt that proposed it.
    pub attempt: i64,
    /// State the finding held when the proposal was validated.
    pub from_state: Option<String>,
    /// State the finding holds after the proposal; the proposed one when refused.
    pub to_state: Option<String>,
    /// True when the proposal was applied to the finding.
    pub applied: bool,
    /// Why it was not applied: a stable reason, or `duplicate_of:<…>` naming what a
    /// refused `create` duplicated.
    pub rejection_reason: Option<String>,
    /// What a refused `create` duplicated, when there was one: the stored finding's
    /// id when this claim was shown that finding, and otherwise only the
    /// deduplication key the proposal wrote, which is all the reviewer ever held.
    pub duplicate_of: Option<String>,
    /// The stored finding a refused `create` duplicated, but only when the claim was
    /// shown it. A refusal against a local key leaves this unset, so a key that
    /// happens to look like a finding id is never mistaken for one.
    pub duplicate_finding_id: Option<String>,
    /// The evidence the proposal carried, as canonical JSON text.
    pub evidence: String,
    /// The reviewer's reason, when it gave one.
    pub reason: Option<String>,
    /// The pinned commit the proposal was validated against.
    pub commit: String,
    /// The fingerprint the reviewer echoed, when it echoed one.
    pub fingerprint_seen: Option<String>,
    /// The fingerprint the finding held when the proposal was validated.
    pub fingerprint_current: Option<String>,
    /// When the store recorded the transition, in the form the store dates rows.
    pub recorded_at: String,
}

/// One claim attempt's whole reconciliation: applied and refused proposals alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconciliation {
    /// The job whose claim reconciled.
    pub job_id: String,
    /// The pinned commit every proposal was validated against.
    pub commit: String,
    /// The claim attempt that reconciled.
    pub attempt: i64,
    /// The candidate generation the job was created for.
    pub generation: i64,
    /// When the store recorded it, in the form the store dates rows.
    pub recorded_at: String,
    /// True when the identical payload was already reconciled, so nothing was written.
    pub duplicate: bool,
    /// One transition per proposal, in submission order.
    pub transitions: Vec<Transition>,
    /// How many proposals were applied.
    pub applied: u64,
    /// How many were refused with a reason other than staleness.
    pub refused: u64,
    /// How many were refused because the finding or the candidate moved on.
    pub stale: u64,
}

/// The findings whose scope intersects one job's commit, as `rg_related` answers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedFindings {
    /// `applied` when at least one finding intersected, `skipped` when none did.
    pub reconciliation: &'static str,
    /// The intersecting findings, oldest first.
    pub findings: Vec<Finding>,
}

/// The finalization report one candidate's close carries.
///
/// The findings are partitioned by verification state, and publication is derived
/// from it instead of stored twice (D4): `pending` is the published findings — the
/// ones a verifier confirmed statically or at runtime — `unverified` the ones nobody
/// has challenged yet, `triage` the ones a challenge could not decide, and
/// `rejected_count` how many challenges refuted. A finding that is not published is
/// never counted in `pending`.
///
/// Every applied transition is written by a reviewer claim's reconciliation. A
/// finding whose latest applied closure has no reconciliation row behind it is
/// therefore omitted from both sections, and a seam added later must give it its own
/// section here. A resolved finding's own challenge is FR-27's, carried by W7b, so a
/// closure is reported as the reconciliation stated it and never re-judged by the
/// verification state beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateFinalization {
    /// One row per check in scope: a stored unit with the state it has now, or a
    /// routed check nobody judged, which is `unreviewed` and never a pass.
    pub coverage: Vec<FinalizationCoverage>,
    /// True when [`Self::outstanding_verifications`] is zero: S8's completeness,
    /// which a reader must not mistake for a clean report while it is false.
    pub verification_complete: bool,
    /// How many hypotheses still wait for a verifier decision, counted per
    /// hypothesis and never per job (S8, AC-33).
    ///
    /// A hypothesis counts while its `verification_status` is `pending` and either
    ///
    /// - its finding is `open` or `needs_revalidation`, whatever became of the job
    ///   that holds it: still queued, claimed under a live lease, claimed after its
    ///   lease ran out, finished, failed, or gone. A lease that expired with no
    ///   result therefore leaves the hypothesis outstanding, never clean; or
    /// - a live verify job still holds it as a target, which is the only way a
    ///   hypothesis whose finding was closed meanwhile keeps counting. Live means
    ///   the job's kind family is `verify` (`verify`, `verify:2`, …) and it is
    ///   `queued`, or `claimed` under a lease that has not run out.
    ///
    /// A decided hypothesis never counts, whatever a job still holds: it is no
    /// longer `pending` once a verifier confirmed it (`static_verified`,
    /// `runtime_confirmed`), refuted it (`rejected`, `runtime_refuted`) or answered
    /// `inconclusive`. A job's own state is never counted on its own, so a batch that
    /// is queued or claimed with every hypothesis it was handed already decided
    /// leaves nothing outstanding.
    pub outstanding_verifications: usize,
    /// Published findings in `open` or `needs_revalidation`, ordered by
    /// deduplication key. Published means `static_verified` or `runtime_confirmed`.
    pub pending: Vec<FinalizationEntry>,
    /// Findings in `open` or `needs_revalidation` that nobody has challenged yet, or
    /// whose challenge is queued or running, ordered by deduplication key.
    ///
    /// These are not findings yet: `proposed` was never handed to a verifier and
    /// `pending` is waiting for one, so a reader must not take them for confirmed.
    pub unverified: Vec<FinalizationEntry>,
    /// Findings in `open` or `needs_revalidation` whose challenge was `inconclusive`,
    /// ordered by deduplication key: the triage section FR-23 S6 asks for.
    pub triage: Vec<FinalizationEntry>,
    /// How many lifecycle-open findings a challenge refuted: `rejected`, and
    /// `runtime_refuted`, which is the runtime form of the same conclusion and is
    /// counted with it instead of being shown as a finding. Their rows stay in the
    /// store with the counterevidence that decided them; D4 forbids showing them as
    /// findings, so this count is all the report says about them.
    pub rejected_count: usize,
    /// Findings whose latest applied transition was an automatic `resolve` or
    /// `obsolete`, ordered by deduplication key.
    pub resolved: Vec<FinalizationEntry>,
    /// Creates refused because another candidate already records the finding, in
    /// deduplication-key order.
    pub duplicates: Vec<DuplicateElsewhere>,
}

/// One check's coverage in a candidate's finalization report.
///
/// The state and outcome are reported exactly as the coverage read derives them, so
/// `not_applicable` and `inconclusive` stay visible as themselves. A check the router
/// asked for and nobody judged is `unreviewed`: FR-28 S1 forbids reading that as a
/// pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizationCoverage {
    /// The check this row reports.
    pub check: String,
    /// The recorded outcome; `None` is an unreviewed check.
    pub outcome: Option<Outcome>,
    /// The state derived for the candidate's pinned head.
    pub state: CoverageState,
    /// The commit the judgement was made at, absent when nothing was judged.
    pub judged_commit: Option<String>,
    /// The check's own version the judgement was made under, absent when nothing
    /// was judged.
    pub check_version: Option<String>,
    /// Why a current judgement is stale, absent when it is not.
    pub staleness: Option<Staleness>,
    /// The evidence ids the judgement rests on.
    pub evidence: Vec<String>,
    /// Why a `not_applicable` check does not apply.
    pub reason: Option<String>,
    /// What an `inconclusive` check is missing.
    pub missing: Option<String>,
}

/// One finding of a finalization report, with the latest applied transition that
/// decided its section when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizationEntry {
    /// The finding exactly as the store holds it, including its symbols.
    pub finding: Finding,
    /// The finding's latest applied transition; `None` before anything was applied.
    pub transition: Option<Transition>,
}

/// A refused `create` that duplicates a finding of another candidate.
///
/// The refused transition names the other finding by id because the claim was
/// shown it. A refusal that names only a deduplication key is this candidate's own
/// finding, so it is not another candidate's record and is not reported here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateElsewhere {
    /// The refused `create` transition, with its evidence, reason and attempt.
    pub transition: Transition,
    /// The candidate that already records the finding.
    pub candidate_id: String,
    /// The other candidate's finding the proposal duplicated.
    pub finding_id: String,
    /// That finding's deduplication key.
    pub deduplication_key: String,
}

/// One recorded refusal of a reviewer protocol rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolViolation {
    /// The job the refused query named.
    pub job_id: String,
    /// The tool that was refused.
    pub tool: String,
    /// The stable reason it was refused.
    pub reason: String,
    /// When the store recorded the refusal, in the form the store dates rows.
    pub recorded_at: String,
}

/// The checks the router asked a reviewer to judge for one candidate.
///
/// A routing decision stores the checks of every review it selected; deduplicated
/// and sorted, that is the review scope the finalization report can call unreviewed
/// when no judgement exists for it.
fn routed_checks(
    connection: &Connection,
    repository_id: i64,
    candidate: &str,
) -> Result<Vec<String>, Error> {
    let mut statement = connection.prepare(
        "SELECT DISTINCT routing_checks.check_id
           FROM routing_checks
           JOIN routing_decisions ON routing_decisions.id = routing_checks.decision_id
          WHERE routing_decisions.repository_id = ?1
            AND routing_decisions.candidate_id = ?2
          ORDER BY routing_checks.check_id",
    )?;
    let rows = statement.query_map(params![repository_id, candidate], |row| {
        row.get::<_, String>(0)
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Whether the stored decision is exactly the plan submitted again.
///
/// A declaration that took no effect — an always-read fact, or one the engine
/// already read for this change — is not part of the effective plan, so a replay
/// that changes only one is still a duplicate of the decision it repeated.
fn decision_matches(
    connection: &Connection,
    repository_id: i64,
    job_id: &str,
    plan: &RoutingPlan,
    derived: &ChangeEvidence,
) -> Result<bool, Error> {
    let stored: Option<(i64, String)> = connection
        .query_row(
            "SELECT id, risk FROM routing_decisions
              WHERE repository_id = ?1 AND job_id = ?2",
            params![repository_id, job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((decision_id, risk)) = stored else {
        return Ok(false);
    };
    if risk != plan.risk {
        return Ok(false);
    }
    let mut reviews = connection.prepare(
        "SELECT position, lens, reason, job_id FROM routing_reviews
          WHERE decision_id = ?1 ORDER BY position",
    )?;
    let rows = reviews
        .query_map([decision_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.len() != plan.reviews.len() {
        return Ok(false);
    }
    if stored_declarations(connection, decision_id)? != submitted_declarations(plan, derived) {
        return Ok(false);
    }
    for ((position, lens, reason), review) in rows.iter().zip(&plan.reviews) {
        if lens != &review.lens || reason.as_deref() != review.reason.as_deref() {
            return Ok(false);
        }
        if texts_at(
            connection,
            "routing_checks",
            "check_id",
            decision_id,
            *position,
        )? != review.checks
        {
            return Ok(false);
        }
        if texts_at(
            connection,
            "routing_symbols",
            "symbol_id",
            decision_id,
            *position,
        )? != review.symbols
        {
            return Ok(false);
        }
    }
    let mut skipped = connection.prepare(
        "SELECT lens, reason FROM routing_skipped
          WHERE decision_id = ?1 ORDER BY position",
    )?;
    let rows = skipped
        .query_map([decision_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.len() != plan.skipped.len() {
        return Ok(false);
    }
    Ok(rows
        .iter()
        .zip(&plan.skipped)
        .all(|((lens, reason), skip)| {
            lens == &skip.lens && reason.as_deref() == Some(skip.reason.as_str())
        }))
}

/// The stored identifiers of one review part, in the order they were written.
fn texts_at(
    connection: &Connection,
    table: &str,
    column: &str,
    decision_id: i64,
    review_position: i64,
) -> Result<Vec<String>, Error> {
    let mut statement = connection.prepare(&format!(
        "SELECT {column} FROM {table}
          WHERE decision_id = ?1 AND review_position = ?2 ORDER BY position"
    ))?;
    let rows = statement
        .query_map(params![decision_id, review_position], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The store of one repository.
pub struct Database {
    connection: Connection,
    path: PathBuf,
    repository: Repository,
    /// How many findings one verify job may be handed (FR-23 S7).
    verification_batch_limit: usize,
}

impl Database {
    /// Open, creating if absent, the store for the repository containing `repo`.
    pub fn open(repo: &Path) -> Result<Self, Error> {
        let common_dir = git::common_dir(repo)?;
        let directory = common_dir.join(STORE_DIRECTORY);
        create_owner_only(&directory)?;
        let path = directory.join(DATABASE_FILE);

        let mut connection = retrying(|| connect(&path))?;
        migrate(&mut connection, &path)?;
        let repository = upsert_repository(&mut connection, &common_dir)?;
        ensure_modules(&connection, repository.id)?;
        Ok(Self {
            connection,
            path,
            repository,
            verification_batch_limit: DEFAULT_VERIFICATION_BATCH_LIMIT,
        })
    }

    /// Absolute path of this repository's database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The number of findings one verify job is handed, `one` at the least.
    ///
    /// FR-23 S7 makes the batch a configurable target, so a caller that needs a
    /// different one reads it in here instead of relying on the default. The value
    /// belongs to this handle only; a store reopened without it uses
    /// [`DEFAULT_VERIFICATION_BATCH_LIMIT`] again.
    pub fn set_verification_batch_limit(&mut self, limit: usize) {
        self.verification_batch_limit = limit.max(1);
    }

    /// The repository this store belongs to.
    pub fn repository(&self) -> &Repository {
        &self.repository
    }

    /// Check that `request` names a branch and a base that resolve to commits,
    /// without creating or writing the store.
    ///
    /// Callers run this before opening the database so a rejected request leaves
    /// no durable state behind.
    pub fn validate_open_request(
        worktree: &Path,
        request: &OpenCandidate<'_>,
    ) -> Result<(), Error> {
        let branch_ref = match request.branch {
            Some(name) => full_branch_ref(name),
            None => git::current_branch(worktree)?.ok_or(Error::DetachedHead)?,
        };
        git::rev_parse(worktree, &format!("{branch_ref}^{{commit}}"))?.ok_or_else(|| {
            Error::BranchNotCommit {
                branch: branch_ref.clone(),
            }
        })?;
        let base_commit = git::rev_parse(worktree, &format!("{}^{{commit}}", request.base))?
            .ok_or_else(|| Error::RevisionNotCommit {
                rev: request.base.to_owned(),
            })?;
        git::rev_parse(worktree, &format!("{base_commit}^{{tree}}"))?.ok_or_else(|| {
            Error::RevisionNotCommit {
                rev: request.base.to_owned(),
            }
        })?;
        Ok(())
    }

    /// Open an existing store for a read that must leave it exactly as it was found.
    ///
    /// [`Self::open`] is not a neutral read: it creates and migrates the store and sets
    /// `journal_mode = WAL`, which rewrites the file header of a store left in another mode. A
    /// report that only reads owes the store better than that, so this opens the same store
    /// through [`open_without_sidecars`] — a live write-ahead log untouched, a clean one read
    /// `immutable=1` — and reads the repository row ([`select_repository`]) instead of inserting
    /// it. A store found in DELETE mode is left in DELETE mode.
    ///
    /// `None` means the ordinary path owns the answer: there is no store yet, or this build would
    /// have to migrate one written by another version. Both are writes, and a read that must not
    /// write cannot be the one to perform them. The handle this returns reads and nothing else —
    /// SQLite itself refuses a write reached through it.
    pub fn open_projection(repo: &Path) -> Result<Option<Self>, Error> {
        let path = database_path(repo)?;
        if !path.exists() {
            return Ok(None);
        }
        let connection = open_without_sidecars(&path)?;
        let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != i64::from(SCHEMA_VERSION) {
            return Ok(None);
        }
        let common_dir = git::common_dir(repo)?;
        let Some(repository) = select_repository(&connection, &common_dir)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            connection,
            path,
            repository,
            verification_batch_limit: DEFAULT_VERIFICATION_BATCH_LIMIT,
        }))
    }

    /// Open the store for a Git hook: no creation retry loop, short write wait.
    ///
    /// A hook must never delay a commit measurably, so this gives up quickly and
    /// lets the caller log the failure for later reconciliation.
    pub fn open_for_hook(repo: &Path) -> Result<Self, Error> {
        let common_dir = git::common_dir(repo)?;
        let directory = common_dir.join(STORE_DIRECTORY);
        create_owner_only(&directory)?;
        let path = directory.join(DATABASE_FILE);
        let mut connection = connect_with(&path, HOOK_BUSY_TIMEOUT)?;
        migrate(&mut connection, &path)?;
        let repository = upsert_repository(&mut connection, &common_dir)?;
        ensure_modules(&connection, repository.id)?;
        Ok(Self {
            connection,
            path,
            repository,
            verification_batch_limit: DEFAULT_VERIFICATION_BATCH_LIMIT,
        })
    }

    /// Open a candidate for a branch, or return the active candidate already
    /// bound to it without changing its pinned base, head or intent.
    ///
    /// `worktree` is the execution context the branch and revisions are resolved
    /// in; the store itself is shared by every worktree of the repository.
    pub fn open_candidate(
        &mut self,
        worktree: &Path,
        request: &OpenCandidate<'_>,
    ) -> Result<Candidate, Error> {
        let branch_ref = match request.branch {
            Some(name) => full_branch_ref(name),
            None => git::current_branch(worktree)?.ok_or(Error::DetachedHead)?,
        };
        let head_commit = git::rev_parse(worktree, &format!("{branch_ref}^{{commit}}"))?
            .ok_or_else(|| Error::BranchNotCommit {
                branch: branch_ref.clone(),
            })?;
        let base_commit = git::rev_parse(worktree, &format!("{}^{{commit}}", request.base))?
            .ok_or_else(|| Error::RevisionNotCommit {
                rev: request.base.to_owned(),
            })?;
        let tree_sha =
            git::rev_parse(worktree, &format!("{base_commit}^{{tree}}"))?.ok_or_else(|| {
                Error::RevisionNotCommit {
                    rev: request.base.to_owned(),
                }
            })?;

        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO refs (repository_id, name, last_seen_commit) VALUES (?1, ?2, ?3)
             ON CONFLICT (repository_id, name)
             DO UPDATE SET last_seen_commit = excluded.last_seen_commit",
            params![repository_id, branch_ref, head_commit],
        )?;

        // One active candidate per branch: reopening returns the stored one, so
        // neither its identity nor its pinned base changes.
        if let Some(candidate) = active_candidate(&transaction, repository_id, &branch_ref)? {
            transaction.commit()?;
            return Ok(candidate);
        }

        let base_commit_id = revision_id(&transaction, repository_id, &base_commit, &tree_sha)?;

        let id = mint_uuid(&transaction)?;
        let generation = 1;
        let state = "open";
        transaction.execute(
            "INSERT INTO candidates
                (id, repository_id, branch_ref, base_revision, base_commit_id, head_commit, generation, state, intent)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                repository_id,
                branch_ref,
                request.base,
                base_commit_id,
                head_commit,
                generation,
                state,
                request.intent
            ],
        )?;
        transaction.commit()?;

        Ok(Candidate {
            id,
            branch_ref,
            base_revision: request.base.to_owned(),
            base_commit,
            head_commit,
            generation,
            state: state.to_owned(),
            closed_reason: None,
            intent: request.intent.map(str::to_owned),
        })
    }

    /// Every candidate stored for this repository, ordered by branch ref.
    pub fn candidates(&self) -> Result<Vec<Candidate>, Error> {
        select_candidates(&self.connection, self.repository.id)
    }

    /// The candidate with `id`, if this repository stores one.
    pub fn candidate(&self, id: &str) -> Result<Option<Candidate>, Error> {
        select_candidate(&self.connection, self.repository.id, id)
    }

    /// The active, not yet closed candidate bound to `branch`, if any.
    pub fn active_candidate(&self, branch: &str) -> Result<Option<Candidate>, Error> {
        active_candidate(
            &self.connection,
            self.repository.id,
            &full_branch_ref(branch),
        )
    }

    /// Close the active candidate of `branch`, or of the current branch in
    /// `worktree` when no branch is named.
    pub fn close_active_candidate(
        &mut self,
        worktree: &Path,
        branch: Option<&str>,
        reason: Option<&str>,
    ) -> Result<Candidate, Error> {
        let branch_ref = match branch {
            Some(branch) => full_branch_ref(branch),
            None => git::current_branch(worktree)?.ok_or(Error::DetachedHead)?,
        };
        let id = active_candidate(&self.connection, self.repository.id, &branch_ref)?
            .ok_or_else(|| Error::CandidateNotFound {
                id: branch_ref.clone(),
            })?
            .id;
        self.close_candidate(&id, reason)
    }

    /// The newest candidate bound to `branch`, closed or not.
    ///
    /// `branch` follows [`Self::close_active_candidate`]'s rules: a full ref name,
    /// a short branch name, or the current branch of `worktree` when `None`. A
    /// repeated close reads this record instead of failing on a candidate it already
    /// closed, so the same finalization report can be printed again without writing
    /// anything.
    pub fn newest_candidate_on_branch(
        &self,
        worktree: &Path,
        branch: Option<&str>,
    ) -> Result<Option<Candidate>, Error> {
        let branch_ref = match branch {
            Some(branch) => full_branch_ref(branch),
            None => match git::current_branch(worktree)? {
                Some(branch) => full_branch_ref(&branch),
                None => return Ok(None),
            },
        };
        let statement = format!(
            "{CANDIDATE_SELECT}
             WHERE c.repository_id = ?1 AND c.branch_ref = ?2
             ORDER BY c.rowid DESC LIMIT 1"
        );
        Ok(self
            .connection
            .query_row(
                &statement,
                params![self.repository.id, branch_ref],
                candidate_row,
            )
            .optional()?)
    }

    /// Close the candidate with `id`, recording why.
    ///
    /// Closing preserves the row and its binding: history stays queryable and a
    /// later open on the same branch mints a new candidate instead of reviving
    /// this one. Closing an already closed candidate is an error, so a repeated
    /// call never silently rewrites the recorded reason.
    pub fn close_candidate(&mut self, id: &str, reason: Option<&str>) -> Result<Candidate, Error> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: Option<String> = transaction
            .query_row(
                "SELECT state FROM candidates WHERE repository_id = ?1 AND id = ?2",
                params![self.repository.id, id],
                |row| row.get(0),
            )
            .optional()?;
        match state.as_deref() {
            None => return Err(Error::CandidateNotFound { id: id.to_owned() }),
            Some("closed") => {
                return Err(Error::CandidateAlreadyClosed { id: id.to_owned() });
            }
            Some(_) => {}
        }
        transaction.execute(
            "UPDATE candidates
                SET state = 'closed', closed_reason = ?1, closed_at = datetime('now')
              WHERE repository_id = ?2 AND id = ?3",
            params![reason, self.repository.id, id],
        )?;
        transaction.commit()?;
        select_candidate(&self.connection, self.repository.id, id)?
            .ok_or_else(|| Error::CandidateNotFound { id: id.to_owned() })
    }

    /// Advance a candidate's tracked base to the commit `to` resolves to now.
    ///
    /// FR-14's first supported promotion paths only: the advance has to be a
    /// fast-forward of the pinned base or a merge whose parents include it, decided from
    /// Git ancestry alone. Anything else is refused with
    /// [`Error::BaseAdvanceUnclassified`] and nothing is written — a patch identity or a
    /// cumulative diff is a discovery hint, never evidence of equivalence.
    ///
    /// The base row moves only when the candidate's own branch already contains the new
    /// base (FR-14). When it does not, the promotion writes nothing and reports
    /// [`PromotionOutcome::Pinned`] with the commit the branch is missing: reconciling a
    /// base a branch has not incorporated would change what its evidence describes
    /// without changing its code. A commit the candidate already pins makes the promotion
    /// [`PromotionOutcome::Unchanged`], which writes nothing either.
    ///
    /// What the promotion reports about evidence is the state this store already derives
    /// for the candidate after the base moves: a judged check whose symbols and file kinds
    /// did not move between its judged commit and the pinned head keeps its coverage, and
    /// one whose input moved is `stale` with the derived reason. Nothing is promoted by
    /// inference: a check no judgement describes stays `unreviewed`, and a finding is
    /// never rewritten — an open one is preserved, a confirmed closure stays confirmed and
    /// an unconfirmed fix is carried as unverified.
    ///
    /// The store keeps no base-move history of its own: the previous base is reported and
    /// its `graph_revisions` row stays until collection reclaims it, but no row pairs the
    /// two. A `base_promotions` table belongs to a later schema version.
    pub fn promote_candidate(
        &mut self,
        worktree: &Path,
        id: &str,
        to: &str,
    ) -> Result<PromotionReport, Error> {
        let candidate = self
            .candidate(id)?
            .ok_or_else(|| Error::CandidateNotFound { id: id.to_owned() })?;
        let to_base = git::rev_parse(worktree, &format!("{}^{{commit}}", to))?
            .ok_or_else(|| Error::RevisionNotCommit { rev: to.to_owned() })?;
        let head = pinned_head(self.repository.common_dir(), &candidate)?;
        let advance = self.classify_advance(worktree, &candidate.base_commit, &to_base)?;

        let outcome = if to_base == candidate.base_commit {
            PromotionOutcome::Unchanged
        } else if !is_ancestor(self.repository.common_dir(), &to_base, &head)
            .map_err(Error::CommittedTree)?
        {
            PromotionOutcome::Pinned
        } else {
            let tree_sha = git::rev_parse(worktree, &format!("{to_base}^{{tree}}"))?
                .ok_or_else(|| Error::RevisionNotCommit { rev: to.to_owned() })?;
            let repository_id = self.repository.id;
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let base_commit_id = revision_id(&transaction, repository_id, &to_base, &tree_sha)?;
            transaction.execute(
                "UPDATE candidates SET base_revision = ?1, base_commit_id = ?2
                  WHERE repository_id = ?3 AND id = ?4",
                params![to, base_commit_id, repository_id, id],
            )?;
            transaction.commit()?;
            PromotionOutcome::Applied
        };

        let stored = self
            .candidate(id)?
            .ok_or_else(|| Error::CandidateNotFound { id: id.to_owned() })?;
        // A pinned promotion moved nothing, so reporting a kept or stale check would
        // claim a validation of a tree the candidate's base still does not describe.
        let coverage = match outcome {
            PromotionOutcome::Pinned => Vec::new(),
            _ => self.coverage_state(id)?,
        };
        let findings = self.promotion_findings(&stored, &head)?;
        let reason = (outcome == PromotionOutcome::Pinned).then(|| {
            format!(
                "`{}` does not incorporate `{to_base}`, so the base stays pinned at `{}` \
                 and no evidence is promoted; the promotion is reconciled once the branch \
                 contains the new base",
                candidate.branch_ref, candidate.base_commit
            )
        });
        Ok(PromotionReport {
            candidate: stored,
            from_revision: candidate.base_revision,
            from_base: candidate.base_commit,
            to_revision: to.to_owned(),
            to_base: to_base.clone(),
            head,
            advance,
            outcome,
            duplicate: outcome == PromotionOutcome::Unchanged,
            reason,
            coverage,
            findings,
        })
    }

    /// How `to` relates to the pinned base, from Git ancestry alone.
    ///
    /// A merge is asked about first, because a merge whose parent is the pinned base is
    /// also a descendant of it: the merge shape is the more specific of the two answers
    /// FR-14 names, and the report distinguishes them. A commit is a fast-forward of
    /// itself, so a repeat promotion to the pinned base classifies as one; nothing about
    /// that answer is evidence, and the caller treats the repeat as the no-op it is.
    fn classify_advance(
        &self,
        worktree: &Path,
        from: &str,
        to: &str,
    ) -> Result<BaseAdvance, Error> {
        let parents = reviewgraph_core::parents(worktree, to).map_err(Error::CommittedTree)?;
        if parents.len() > 1 && parents.iter().any(|parent| parent == from) {
            return Ok(BaseAdvance::Merge);
        }
        if is_ancestor(worktree, from, to).map_err(Error::CommittedTree)? {
            return Ok(BaseAdvance::FastForward);
        }
        Err(Error::BaseAdvanceUnclassified {
            from: from.to_owned(),
            to: to.to_owned(),
            parents,
        })
    }

    /// The findings of one candidate, partitioned as a promotion has to carry them.
    ///
    /// Nothing is written: the sections are read from the rows and the only derived
    /// fact is whether an open finding's own scopes still hold the code they were seen
    /// with at `head`.
    fn promotion_findings(
        &self,
        candidate: &Candidate,
        head: &str,
    ) -> Result<PromotionFindings, Error> {
        let mut sources: Option<BTreeMap<String, String>> = None;
        let mut findings = PromotionFindings {
            preserved: Vec::new(),
            confirmed_resolutions: Vec::new(),
            unverified_fixes: Vec::new(),
        };
        for finding in candidate_findings(&self.connection, self.repository.id, &candidate.id)? {
            let open = matches!(finding.state.as_str(), "open" | "needs_revalidation");
            let evidence_current = if open {
                let scopes = symbol_scopes(&self.connection, &finding.id)?;
                scope_evidence_current(self.repository.common_dir(), &scopes, head, &mut sources)?
            } else {
                false
            };
            let row = PromotedFinding {
                id: finding.id,
                deduplication_key: finding.deduplication_key,
                state: finding.state,
                verification_status: finding.verification_status,
                evidence_current,
            };
            if open {
                findings.preserved.push(row);
            } else if matches!(
                row.verification_status,
                VerificationStatus::StaticVerified | VerificationStatus::RuntimeConfirmed
            ) {
                findings.confirmed_resolutions.push(row);
            } else {
                findings.unverified_fixes.push(row);
            }
        }
        Ok(findings)
    }

    /// Store the structural graph of one indexed revision, replacing whatever was
    /// stored for that revision before.
    ///
    /// The commit and its tree come from the committed sources the graph was built
    /// from, so the revision is bound to the exact Git tree it describes. The
    /// revision row, the replaced rows and every inserted row are one immediate
    /// transaction: a failure leaves the previously stored graph untouched, and
    /// storing the same revision twice leaves the same rows. No query rule is
    /// applied here — the rows are the graph's own views.
    pub fn store_graph(&mut self, worktree: &Path, graph: &StructuralGraph) -> Result<(), Error> {
        let commit = graph.source_commit();
        let tree_sha =
            git::rev_parse(worktree, &format!("{commit}^{{tree}}"))?.ok_or_else(|| {
                Error::RevisionNotCommit {
                    rev: commit.to_owned(),
                }
            })?;
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO graph_revisions (repository_id, commit_sha, tree_sha, created_at)
             VALUES (?1, ?2, ?3, datetime('now'))
             ON CONFLICT (repository_id, commit_sha) DO NOTHING",
            params![repository_id, commit, tree_sha],
        )?;
        let graph_revision_id: i64 = transaction.query_row(
            "SELECT id FROM graph_revisions WHERE repository_id = ?1 AND commit_sha = ?2",
            params![repository_id, commit],
            |row| row.get(0),
        )?;
        for table in ["definitions", "resolved_calls", "unresolved_call_sites"] {
            transaction.execute(
                &format!("DELETE FROM {table} WHERE graph_revision_id = ?1"),
                [graph_revision_id],
            )?;
        }

        {
            let mut statement = transaction.prepare(
                "INSERT INTO definitions
                    (graph_revision_id, file, name, kind, line, span_start, span_end)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for definition in graph.definitions() {
                statement.execute(params![
                    graph_revision_id,
                    definition.file,
                    definition.name,
                    definition.kind,
                    definition.line,
                    definition.span_start as i64,
                    definition.span_end as i64,
                ])?;
            }
        }
        {
            let mut statement = transaction.prepare(
                "INSERT INTO resolved_calls
                    (graph_revision_id, caller_file, caller_name, caller_line,
                     callee_file, callee_name, confidence)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for call in graph.resolved_calls() {
                statement.execute(params![
                    graph_revision_id,
                    call.caller_file,
                    call.caller_name,
                    call.caller_line,
                    call.callee_file,
                    call.callee_name,
                    call.confidence,
                ])?;
            }
        }
        {
            let mut statement = transaction.prepare(
                "INSERT INTO unresolved_call_sites (graph_revision_id, file, name, line)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for call in graph.unresolved_calls() {
                statement.execute(params![graph_revision_id, call.file, call.name, call.line,])?;
            }
        }

        transaction.commit()?;
        Ok(())
    }

    /// Resolved direct callers of `name` in `file` at the stored revision `commit`.
    ///
    /// The answer is the one [`reviewgraph_core::StructuralGraph::direct_callers`]
    /// gives for the same commit: the same confidence gate decides which edges are
    /// callers, and the same definition rule decides which definitions can answer.
    /// A symbol missing from `file`, or ambiguous there, is the same error that
    /// query returns, never an empty list; a commit with no stored revision is
    /// [`Error::GraphRevisionNotFound`].
    pub fn direct_callers(
        &self,
        commit: &str,
        file: &str,
        name: &str,
    ) -> Result<Vec<Caller>, Error> {
        let graph_revision_id = self.stored_graph_revision(commit)?;
        let matches = target_matches(&self.connection, graph_revision_id, file, name)?;
        if matches == 0 {
            return Err(Error::Graph(reviewgraph_core::Error::TargetNotFound {
                file: file.to_owned(),
                name: name.to_owned(),
            }));
        }
        if matches > 1 {
            return Err(Error::Graph(reviewgraph_core::Error::AmbiguousTarget {
                file: file.to_owned(),
                name: name.to_owned(),
                matches,
            }));
        }

        Ok(resolved_callers(
            &self.connection,
            graph_revision_id,
            file,
            name,
        )?)
    }

    /// How many graph rows are stored for `commit`, or `None` when this repository
    /// stores no revision for that commit.
    ///
    /// A revision row exists as soon as a candidate pins that commit, so zero
    /// counts report a revision that was pinned but never indexed: a caller reads
    /// the counts to see whether the graph itself was persisted.
    pub fn graph_counts(&self, commit: &str) -> Result<Option<GraphCounts>, Error> {
        let graph_revision_id: Option<i64> = self
            .connection
            .query_row(
                "SELECT id FROM graph_revisions WHERE repository_id = ?1 AND commit_sha = ?2",
                params![self.repository.id, commit],
                |row| row.get(0),
            )
            .optional()?;
        let Some(graph_revision_id) = graph_revision_id else {
            return Ok(None);
        };
        Ok(Some(GraphCounts {
            definitions: row_count(&self.connection, "definitions", graph_revision_id)?,
            resolved_calls: row_count(&self.connection, "resolved_calls", graph_revision_id)?,
            unresolved_call_sites: row_count(
                &self.connection,
                "unresolved_call_sites",
                graph_revision_id,
            )?,
        }))
    }

    /// Record one hook event, or report the identical event already stored.
    ///
    /// The insert and the read of the stored row are one immediate transaction,
    /// so two hooks observing the same event at the same moment leave exactly one
    /// row. Recording the same kind and reference again writes nothing and
    /// reports it as a duplicate instead of failing, which is how a caller tells
    /// an already-recorded event from a new one.
    pub fn record_event(&mut self, kind: &str, reference: &str) -> Result<RecordedEvent, Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let recorded = upsert_event(&transaction, repository_id, kind, reference)?;
        transaction.commit()?;
        Ok(recorded)
    }

    /// Reconcile stored `post-commit` events with the commits the repository's
    /// refs actually reach.
    ///
    /// Every reachable commit with no event is recorded, every reachable commit
    /// whose event is already stored is reported as already recorded, and every
    /// stored event whose commit no ref reaches is marked missing instead of
    /// deleted. Every write of one pass is one immediate transaction, so a
    /// complete second run changes nothing. Only local refs are read: this never
    /// fetches and never changes a commit or a ref.
    pub fn sync_events(&mut self, worktree: &Path) -> Result<EventSync, Error> {
        let repository_id = self.repository.id;
        let detached_head = git::detached_head(worktree)?;
        // Read the stored events before asking Git what it reaches. An event
        // recorded concurrently after this read is not in the snapshot, so this
        // pass can never mark a commit that was created while it ran as missing.
        let stored = {
            let mut statement = self.connection.prepare(
                "SELECT reference, present FROM events
                  WHERE repository_id = ?1 AND kind = ?2",
            )?;
            let rows = statement
                .query_map(params![repository_id, crate::hooks::POST_COMMIT], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
                })?;
            rows.collect::<rusqlite::Result<BTreeMap<String, bool>>>()?
        };
        let reachable = git::reachable_commits(worktree)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut sync = EventSync {
            detached_head,
            recorded: 0,
            already_recorded: 0,
            marked_missing: 0,
        };
        for commit in &reachable {
            match stored.get(commit) {
                Some(true) => sync.already_recorded += 1,
                Some(false) => {
                    transaction.execute(
                        "UPDATE events SET present = 1
                          WHERE repository_id = ?1 AND kind = ?2 AND reference = ?3
                            AND present = 0",
                        params![repository_id, crate::hooks::POST_COMMIT, commit],
                    )?;
                    sync.already_recorded += 1;
                }
                None => {
                    let recorded = upsert_event(
                        &transaction,
                        repository_id,
                        crate::hooks::POST_COMMIT,
                        commit,
                    )?;
                    if recorded.duplicate {
                        // A hook recorded this commit while this pass ran.
                        sync.already_recorded += 1;
                    } else {
                        sync.recorded += 1;
                    }
                }
            }
        }
        for (reference, present) in &stored {
            if *present && !reachable.contains(reference) {
                let marked = transaction.execute(
                    "UPDATE events SET present = 0
                      WHERE repository_id = ?1 AND kind = ?2 AND reference = ?3
                        AND present = 1",
                    params![repository_id, crate::hooks::POST_COMMIT, reference],
                )?;
                sync.marked_missing += marked as u64;
            }
        }
        transaction.commit()?;
        Ok(sync)
    }

    /// Record that this process has started as the repository's daemon.
    ///
    /// A start replaces the previous start and the stop it recorded, while the
    /// last reconciliation and its failure stay as history.
    pub fn record_daemon_start(&mut self) -> Result<(), Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO daemon (repository_id, state, started_at)
             VALUES (?1, 'running', datetime('now'))
             ON CONFLICT (repository_id) DO UPDATE
                SET state = 'running', started_at = excluded.started_at, stopped_at = NULL",
            [repository_id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Record that a reconciliation of this daemon completed successfully.
    pub fn record_daemon_reconciled(&mut self) -> Result<(), Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "UPDATE daemon SET last_reconciled_at = datetime('now')
              WHERE repository_id = ?1",
            [repository_id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Record that a reconciliation failed, keeping the reason it reported.
    ///
    /// The daemon keeps running: this row is how the failure survives the pass
    /// that met it, and the next interval tries again.
    pub fn record_daemon_failure(&mut self, reason: &str) -> Result<(), Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "UPDATE daemon SET last_failure_at = datetime('now'), last_failure_reason = ?2
              WHERE repository_id = ?1",
            params![repository_id, reason],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Record that this daemon has stopped and is not writing any more.
    pub fn record_daemon_stop(&mut self) -> Result<(), Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "UPDATE daemon SET state = 'stopped', stopped_at = datetime('now')
              WHERE repository_id = ?1",
            [repository_id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// The daemon record of this repository, when a daemon has run here.
    pub fn daemon_record(&self) -> Result<Option<DaemonRecord>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT state, started_at, stopped_at, last_reconciled_at, last_failure_at,
                        last_failure_reason
                   FROM daemon WHERE repository_id = ?1",
                [self.repository.id],
                |row| {
                    Ok(DaemonRecord {
                        state: row.get(0)?,
                        started_at: row.get(1)?,
                        stopped_at: row.get(2)?,
                        last_reconciled_at: row.get(3)?,
                        last_failure_at: row.get(4)?,
                        last_failure_reason: row.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Submit one job for a candidate's current generation.
    ///
    /// The job is keyed by its repository, candidate, commit, generation and kind,
    /// so submitting the same work twice returns the stored row and reports it as
    /// a duplicate instead of writing a second one. The commit is stored exactly
    /// as supplied: `job submit` resolves a revision to its full commit id before
    /// calling this, so the identity is an immutable commit and `HEAD` and its
    /// full id are one job. The candidate's generation at submission time is the
    /// generation the job is created for.
    ///
    /// A job promises a review of this candidate's work, so the commit has to be in the branch
    /// the candidate recorded: reachability from `branch_ref`, decided by
    /// [`reviewgraph_core::reconcile::branch_membership`] and refused here as well as in
    /// [`job_admission`], because a library caller does not pass through the command.
    pub fn submit_job(
        &mut self,
        candidate_id: &str,
        commit: &str,
        kind: &str,
    ) -> Result<SubmittedJob, Error> {
        let repository_id = self.repository.id;
        let repo = self.repository.common_dir().to_path_buf();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let scope = candidate_scope(&transaction, repository_id, candidate_id, commit)?;
        if let Some(error) = membership_refusal(&repo, candidate_id, commit, &scope)? {
            return Err(error);
        }
        let submitted = insert_job(
            &transaction,
            repository_id,
            candidate_id,
            commit,
            scope.generation,
            kind,
        )?;
        transaction.commit()?;
        Ok(submitted)
    }

    /// Every job stored for this repository, oldest first.
    pub fn jobs(&self) -> Result<Vec<Job>, Error> {
        select_jobs(&self.connection, self.repository.id)
    }

    /// The durable result row of `id`, when the store has one.
    ///
    /// This is a read: it neither claims the job nor changes its result. A
    /// caller uses it to tell a durable submission from a process that merely
    /// exited zero.
    /// The job a lease token claims, or the reason it cannot run.
    ///
    /// A launcher must not start a process for work the caller does not hold:
    /// the token, the claimed state and the absence of a result are checked
    /// before anything is spawned.
    pub fn leased_job(&self, id: &str, token: &str) -> Result<Job, Error> {
        let job = select_job(&self.connection, self.repository.id, id)?
            .ok_or_else(|| Error::JobNotFound { id: id.to_owned() })?;
        let holder: Option<Option<String>> = self
            .connection
            .query_row("SELECT lease_token FROM jobs WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        if holder.flatten().as_deref() != Some(token) {
            return Err(Error::JobLeaseExpired { id: id.to_owned() });
        }
        let live: Option<bool> = self
            .connection
            .query_row(
                "SELECT lease_expires_at IS NOT NULL AND lease_expires_at > datetime('now')
                   FROM jobs WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        if live != Some(true) {
            return Err(Error::JobLeaseExpired { id: id.to_owned() });
        }
        if job.state == "finished" || job.state == "failed" {
            return Err(Error::JobAlreadyFinished { id: id.to_owned() });
        }
        Ok(job)
    }

    pub fn job_result(&self, id: &str) -> Result<Option<JobResult>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT results.generation, results.accepted, results.reason, results.recorded_at
                   FROM job_results AS results
                   JOIN jobs ON jobs.id = results.job_id
                  WHERE jobs.repository_id = ?1 AND jobs.id = ?2",
                params![self.repository.id, id],
                |row| {
                    Ok(JobResult {
                        generation: row.get(0)?,
                        accepted: row.get(1)?,
                        reason: row.get(2)?,
                        recorded_at: row.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Record one reviewer's analysis as this claim's analysis, unlocking the
    /// related history of that claim, or report the identical payload already
    /// recorded for it.
    ///
    /// The analysis is the reviewer's own work, so it is accepted only from a
    /// live lease this token holds on a reviewer-class job: lens review work or
    /// hunt work. It is keyed by the job and by the attempt that claim took, so a
    /// replacement claimant records its own analysis before history opens for it
    /// and never inherits the unlock of the claimant it replaced; the analyses of
    /// earlier attempts stay as history.
    ///
    /// The payload is checked against the `rg_analysis` contract and persisted in
    /// canonical form, so an identical repeat within one attempt is recognized by
    /// comparing the stored text and writes nothing, while a different payload
    /// from a later attempt is that attempt's own work rather than a replay. A
    /// different payload for the same attempt is refused, exactly as a routing
    /// replay must repeat the stored plan; every refusal happens before the first
    /// write.
    ///
    /// Recording the analysis does not finish the job: `rg_analysis` is not the
    /// job's submission, so the job keeps its lease and its state.
    pub fn record_analysis(
        &mut self,
        id: &str,
        token: &str,
        payload: &Document<'_>,
    ) -> Result<RecordedAnalysis, Error> {
        // The payload is refused before the store is touched, so an invalid
        // document leaves no row and no transaction behind.
        let text = reviewgraph_core::reconcile::analysis_payload(payload)
            .map_err(Error::AnalysisPayload)?;
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job = reviewer_job(&transaction, repository_id, id, token)?;
        pinned_commit(&job)?;
        let attempt = job.attempts;
        let stored = stored_analysis_payload(&transaction, id, attempt)?;
        match stored {
            // One analysis per claim attempt. The same payload again is a replay
            // that writes nothing; a different one is work this claim never did.
            Some(stored) if stored == text => {
                let mut analysis = select_analysis(&transaction, repository_id, id, attempt)?;
                analysis.duplicate = true;
                transaction.commit()?;
                Ok(analysis)
            }
            Some(_) => Err(Error::AnalysisReplayMismatch { id: id.to_owned() }),
            None => {
                transaction.execute(
                    "INSERT INTO analyses
                        (job_id, attempt, repository_id, candidate_id, commit_sha,
                         generation, payload, recorded_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, datetime('now'))",
                    params![
                        id,
                        attempt,
                        repository_id,
                        job.candidate_id,
                        job.commit,
                        job.generation,
                        text
                    ],
                )?;
                let analysis = select_analysis(&transaction, repository_id, id, attempt)?;
                transaction.commit()?;
                Ok(analysis)
            }
        }
    }

    /// The findings whose scope intersects the commit of `id`, selected from the
    /// committed sources of that commit and its candidate base.
    ///
    /// History stays locked until this claim attempt recorded its own analysis: a
    /// query before that point is refused, and that refusal is recorded as a
    /// protocol violation in the same call, because a refused query is the breach
    /// FR-27 describes. A replacement claimant does not inherit the previous
    /// claim's unlock, and every other refusal writes nothing.
    ///
    /// The selection is symbol-granular and computed by the engine from the
    /// committed trees of the job's pinned commit and the candidate's pinned base,
    /// read from Git in `repo`: the changed symbols, the callers their impact
    /// reaches and the dependencies they call. It never depends on a persisted
    /// graph revision, so a repository whose revisions were never indexed still
    /// answers. Nothing the caller supplies takes part beyond the job, the lease
    /// that proves the caller holds it, and the repository the commits are read
    /// from. A selection that intersects nothing is not an error: it answers
    /// `skipped` with an empty list and leaves the job as it was, while a commit
    /// Git cannot read is an error rather than an empty history.
    pub fn related_findings(
        &mut self,
        repo: &Path,
        id: &str,
        token: &str,
    ) -> Result<RelatedFindings, Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job = reviewer_job(&transaction, repository_id, id, token)?;
        // A job the store cannot judge at one commit is not a reviewer breach, so
        // this is checked before the unlock: it writes no violation.
        pinned_commit(&job)?;
        if stored_analysis_payload(&transaction, id, job.attempts)?.is_none() {
            transaction.execute(
                "INSERT INTO protocol_violations
                    (repository_id, job_id, tool, reason, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, datetime('now'))",
                params![repository_id, id, RELATED_TOOL, ANALYSIS_MISSING_REASON],
            )?;
            transaction.commit()?;
            return Err(Error::AnalysisNotRecorded { id: id.to_owned() });
        }
        let related = select_related(&transaction, repository_id, &job, repo)?;
        // What this read returned is recorded with it, so reconciliation validates
        // a proposal against the history the reviewer was actually sent. The
        // snapshot is replaced by each read, so reading again records the latest
        // value per finding instead of accumulating a history of reads.
        transaction.execute(
            "DELETE FROM related_shown WHERE job_id = ?1 AND claim_attempt = ?2",
            params![id, job.attempts],
        )?;
        for (position, finding) in related.findings.iter().enumerate() {
            transaction.execute(
                "INSERT INTO related_shown
                    (job_id, claim_attempt, position, finding_id, fingerprint)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    id,
                    job.attempts,
                    position as i64,
                    finding.id,
                    finding.evidence_fingerprint
                ],
            )?;
        }
        // A successful read is what unlocks reconciliation for this attempt, and
        // it is recorded on the claim's own analysis row so a replacement claimant
        // does not inherit it. A repeated read keeps the first moment instead of
        // rewriting it, so reading twice says no more than reading once.
        transaction.execute(
            "UPDATE analyses SET related_at = COALESCE(related_at, datetime('now'))
              WHERE job_id = ?1 AND attempt = ?2",
            params![id, job.attempts],
        )?;
        transaction.commit()?;
        Ok(related)
    }

    /// The finalization report of one candidate: the published findings that remain
    /// open, the ones nobody has challenged or a challenge could not decide, how many
    /// a challenge refuted, and what a reconciliation closed automatically, each with
    /// the transition behind it.
    ///
    /// A finding is lifecycle-open when it is `open` or `needs_revalidation`;
    /// publication is derived from its verification state and never stored twice (D4).
    /// An open finding that is `static_verified` or `runtime_confirmed` is published
    /// and is `pending`; `proposed` and `pending` are `unverified`, because nobody has
    /// challenged them or the challenge is still queued or running; `inconclusive` is
    /// `triage` (FR-23 S6); and `rejected` and `runtime_refuted` are counted and shown
    /// in no section. Automatically resolved means its latest applied transition was
    /// `resolve` or `obsolete` and that transition belongs to a reviewer claim's
    /// recorded reconciliation. A refused `create` that names another candidate's
    /// finding is reported beside them, because that candidate owns no row here and
    /// the orchestrator still has to know the problem is tracked elsewhere.
    ///
    /// The lifecycle side is unchanged: a closed finding is reported by its closure
    /// whatever its verification state says, and the challenge a resolution itself
    /// deserves is FR-27's, carried by W7b. There is no human-action closure seam in
    /// this store, so a finding closed by anything other than a reconciliation is
    /// omitted from the report's finding sections; a later seam must give it its own
    /// section rather than counting it as automatic.
    ///
    /// The report says whether verification is complete and how many challenges are
    /// still outstanding (S8, AC-33), so a caller never reads a clean report while a
    /// verifier still owes a decision. Nothing is waited for: a job that is queued,
    /// claimed, or claimed past its lease is reported as outstanding work instead.
    pub fn finalization(&self, candidate: &str) -> Result<CandidateFinalization, Error> {
        let repository_id = self.repository.id;
        candidate_generation(&self.connection, repository_id, candidate)?;
        let coverage = self.finalization_coverage(repository_id, candidate)?;
        // Read before the sections are built, so the completeness a reader sees is
        // the one the rows state, not one derived from the report they landed in.
        let outstanding_verifications =
            outstanding_verifications(&self.connection, repository_id, candidate)?;
        let mut pending = Vec::new();
        let mut unverified = Vec::new();
        let mut triage = Vec::new();
        let mut rejected_count = 0;
        let mut resolved = Vec::new();
        for finding in candidate_findings(&self.connection, repository_id, candidate)? {
            let transition = latest_applied_transition(&self.connection, &finding.id)?;
            let automatic = match &transition {
                Some(transition) => reconciliation_recorded(
                    &self.connection,
                    &transition.job_id,
                    transition.attempt,
                )?,
                None => false,
            };
            let closed = transition.as_ref().is_some_and(|transition| {
                matches!(transition.operation.as_str(), "resolve" | "obsolete")
            });
            if closed && automatic {
                resolved.push(FinalizationEntry {
                    finding,
                    transition,
                });
            } else if matches!(finding.state.as_str(), "open" | "needs_revalidation") {
                let entry = FinalizationEntry {
                    finding,
                    transition,
                };
                match entry.finding.verification_status {
                    VerificationStatus::StaticVerified | VerificationStatus::RuntimeConfirmed => {
                        pending.push(entry);
                    }
                    VerificationStatus::Proposed | VerificationStatus::Pending => {
                        unverified.push(entry);
                    }
                    VerificationStatus::Inconclusive => triage.push(entry),
                    VerificationStatus::Rejected | VerificationStatus::RuntimeRefuted => {
                        rejected_count += 1;
                    }
                }
            }
        }
        pending.sort_by(|left, right| key_order(&left.finding, &right.finding));
        unverified.sort_by(|left, right| key_order(&left.finding, &right.finding));
        triage.sort_by(|left, right| key_order(&left.finding, &right.finding));
        resolved.sort_by(|left, right| key_order(&left.finding, &right.finding));
        Ok(CandidateFinalization {
            coverage,
            verification_complete: outstanding_verifications == 0,
            outstanding_verifications,
            pending,
            unverified,
            triage,
            rejected_count,
            resolved,
            duplicates: candidate_duplicates(&self.connection, repository_id, candidate)?,
        })
    }

    /// Every check the finalization report has to state something about, in check
    /// order.
    ///
    /// A check is in scope when this candidate has a stored unit for it or when the
    /// router asked a reviewer to judge it. The first supplies the judgement and the
    /// state it has now; the second is what makes an unjudged check visible as
    /// `unreviewed` instead of disappearing from the report. Nothing is written here:
    /// the state is the same derivation [`Self::coverage_state`] reports.
    fn finalization_coverage(
        &self,
        repository_id: i64,
        candidate: &str,
    ) -> Result<Vec<FinalizationCoverage>, Error> {
        let mut coverage: Vec<FinalizationCoverage> = self
            .coverage_state(candidate)?
            .into_iter()
            .map(|unit| FinalizationCoverage {
                check: unit.judgement.check,
                outcome: unit.judgement.outcome,
                state: unit.state,
                judged_commit: Some(unit.judgement.judged_commit),
                check_version: Some(unit.judgement.check_version),
                staleness: unit.staleness,
                evidence: unit.judgement.evidence,
                reason: unit.judgement.reason,
                missing: unit.judgement.missing,
            })
            .collect();
        for check in routed_checks(&self.connection, repository_id, candidate)? {
            if coverage.iter().any(|row| row.check == check) {
                continue;
            }
            coverage.push(FinalizationCoverage {
                check,
                outcome: None,
                state: CoverageState::Unreviewed,
                judged_commit: None,
                check_version: None,
                staleness: None,
                evidence: Vec::new(),
                reason: None,
                missing: None,
            });
        }
        coverage.sort_by(|left, right| left.check.cmp(&right.check));
        Ok(coverage)
    }

    /// Validate a reviewer's proposals and apply the ones that hold.
    ///
    /// A proposal is a request, not a mutation: the daemon validates each one
    /// against the job's pinned commit and the finding's evidence fingerprint,
    /// applies the ones that hold and records the rest with the reason they did
    /// not, all in one immediate transaction. One refused proposal never drops the
    /// others, and a proposal the finding has moved past is kept as stale history
    /// instead of overwriting a newer reconciliation. A finding no proposal names
    /// is not transitioned: absence from a submission is never a resolution.
    ///
    /// Reconciliation is gated on the claim that proposes it: the attempt must
    /// have recorded its own analysis and successfully read the related history,
    /// and may only operate on a finding that read returned. Naming any other
    /// finding — including one recorded after the read — is refused and recorded
    /// as a protocol violation. The snapshot recorded by the read is what decides
    /// this: history is never recomputed from live rows, so the claim cannot
    /// operate on a finding the reviewer never saw. A proposal echoes the
    /// fingerprint the read showed it; a value shown for another finding is a
    /// violation, and a value that no longer matches the stored state is stale.
    ///
    /// A top-level `job_id` or `commit` the payload repeats must equal the claim's
    /// own, and no submission may name one finding twice: both are refused before
    /// anything is written, because a submission that disagrees with its claim is
    /// not a reconciliation of it.
    ///
    /// Closing a candidate freezes its findings for reporting. A job of a closed
    /// candidate may still be claimed, but reconciliation refuses every proposal with
    /// [`CANDIDATE_CLOSED_REASON`] and records one refused transition per proposal;
    /// no finding, evidence, reconciliation or analysis row is written. The refusal
    /// happens here, at reconcile time, not at claim time, so a queued job never
    /// fails merely because its candidate closed while it waited.
    ///
    /// An applied `create` is staged, not published: the finding is written
    /// `pending`, a `verification_targets` row records the revision and the evidence
    /// fingerprint it holds at that moment, and a `verify` job for the same
    /// candidate, commit and generation is submitted in this same transaction. A
    /// finding joins the snapshot's open batch while that batch is queued and holds
    /// fewer than [`DEFAULT_VERIFICATION_BATCH_LIMIT`] findings (or the limit this
    /// handle was given); otherwise the next batch of the same commit and generation
    /// is submitted. A refused `create` writes no finding, no target and no job.
    ///
    /// Named limits of this slice, recorded rather than built here:
    ///
    /// - The `passed` check outcome a `resolve` should unlock belongs to the
    ///   coverage slice (W6); this store changes the finding's state and nothing
    ///   else.
    /// - Only the hand-over of a created finding is here. The verifier's decision
    ///   and the report that derives publication from it belong to the rest of W7.
    /// - The evidence grammar proves that evidence names the pinned commit and, for
    ///   `obsolete`, that a symbol is gone from it. A `create` additionally requires
    ///   its evidence to touch the reviewed change at the pinned revision, so a
    ///   finding cannot rest on an opaque label or an unrelated file. None of this
    ///   proves that a fix is correct or that the evidence is sufficient: that stays
    ///   the reviewer's judgement and the independent challenge of W7.
    /// - The `findings` array a submission also carries is left to the finding
    ///   slice; a `create` operation is the only new finding this store writes
    ///   from a reconciliation, and it is written `open` and `pending`.
    pub fn reconcile(
        &mut self,
        repo: &Path,
        id: &str,
        token: &str,
        payload: &Document<'_>,
    ) -> Result<Reconciliation, Error> {
        // The payload is refused before the store is touched, so an invalid
        // document leaves no row and no transaction behind.
        let (text, operations) = reviewgraph_core::reconcile::reconciliation_payload(payload)
            .map_err(Error::ReconcilePayload)?;
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job = reviewer_job(&transaction, repository_id, id, token)?;
        pinned_commit(&job)?;
        let attempt = job.attempts;
        if candidate_closed(&transaction, repository_id, &job.candidate_id)? {
            let reconciliation = refuse_closed_candidate(&transaction, &job, attempt, &operations)?;
            transaction.commit()?;
            return Ok(reconciliation);
        }
        if stored_analysis_payload(&transaction, id, attempt)?.is_none() {
            return Err(Error::AnalysisNotRecorded { id: id.to_owned() });
        }
        if !history_read(&transaction, id, attempt)? {
            return Err(Error::RelatedNotRead { id: id.to_owned() });
        }
        if let Some((field, value)) = submission_mismatch(payload, &job) {
            return Err(Error::ReconcileMismatch {
                field,
                payload: value,
                job: if field == "job_id" {
                    job.id.clone()
                } else {
                    job.commit.clone()
                },
            });
        }
        if let Some(identifier) =
            duplicate_operation(&transaction, repository_id, &job.candidate_id, &operations)?
        {
            return Err(Error::DuplicateReconcileOperation { identifier });
        }
        match stored_reconciliation_payload(&transaction, id, attempt)? {
            // One reconciliation per claim attempt. The same payload again is a
            // replay that writes nothing and reports the stored outcome; a
            // different one is work this claim never did.
            Some(stored) if stored == text => {
                let mut reconciliation =
                    select_reconciliation(&transaction, repository_id, id, attempt)?;
                reconciliation.duplicate = true;
                transaction.commit()?;
                return Ok(reconciliation);
            }
            Some(_) => return Err(Error::ReconcileReplayMismatch { id: id.to_owned() }),
            None => {}
        }

        // The snapshot recorded by this attempt's read is what every proposal is
        // validated against. Nothing is recomputed here: a finding the reviewer
        // was not sent is not a target, however recently it was recorded.
        let shown = shown_snapshot(&transaction, id, attempt)?;
        let current_generation =
            candidate_generation(&transaction, repository_id, &job.candidate_id)?;
        transaction.execute(
            "INSERT INTO reconciliations
                (job_id, attempt, repository_id, candidate_id, commit_sha,
                 generation, payload, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, datetime('now'))",
            params![
                id,
                attempt,
                repository_id,
                job.candidate_id,
                job.commit,
                job.generation,
                text
            ],
        )?;
        // Only a `create` reads the reviewed change, and reading it parses two
        // committed trees, so it is read once and only when a finding is proposed.
        let surface = if operations
            .iter()
            .any(|operation| operation.kind == OperationKind::Create)
        {
            let candidate = select_candidate(&transaction, repository_id, &job.candidate_id)?
                .ok_or_else(|| Error::CandidateNotFound {
                    id: job.candidate_id.clone(),
                })?;
            Some(change_surface(repo, &candidate.base_commit, &job.commit)?)
        } else {
            None
        };
        let context = ProposalContext {
            repo,
            repository_id,
            job: &job,
            attempt,
            current_generation,
            shown: &shown,
            surface: surface.as_ref(),
            verification_batch_limit: self.verification_batch_limit,
        };
        for operation in &operations {
            apply_operation(&transaction, &context, operation)?;
        }
        let reconciliation = select_reconciliation(&transaction, repository_id, id, attempt)?;
        transaction.commit()?;
        Ok(reconciliation)
    }

    /// Validate one verifier decision and record what it does.
    ///
    /// A decision is a request against a claimed `verify` job, not a mutation: the
    /// job must be held by this token and be verifier work, every named hypothesis
    /// must be a target this job was handed, and the decision must cite what it
    /// needs. Every gate below refuses the whole document and writes nothing, so a
    /// caller that sees a refusal knows the finding, its runs, its transitions and
    /// the coverage are exactly as they were found.
    ///
    /// The gates, in order, are the claim, the decision's own citations and the
    /// targets. A confirmation needs at least one citation; a rejection needs
    /// counterevidence, and at least one piece of it must be a code citation of the
    /// judged commit; an inconclusive decision needs a rationale stating what is
    /// missing. Every evidence id is held to D2: `<judged-commit>:<path>` naming a
    /// regular file in that commit's tree, or an identifier already attached to the
    /// finding. A bare commit, another revision, a missing path, a directory, a
    /// symlink and an unattached opaque identifier are refused. The judged commit is
    /// the job's pinned commit, and attachment is the only scope D2 applies: the
    /// cited code need not be code the change touched, which is the point of a
    /// counterexample such as a global middleware.
    ///
    /// A decision that passes those gates is applied only while the finding still
    /// holds the revision and fingerprint the target row recorded and is still
    /// `pending`. A finding that moved on is recorded with [`STALE_REASON`], a
    /// finding that already holds a decision is recorded with
    /// [`ALREADY_DECIDED_REASON`], and a closed candidate records one refused row per
    /// hypothesis with [`CANDIDATE_CLOSED_REASON`]. The history rows carry the
    /// revision and fingerprint the verifier saw beside the ones the finding held at
    /// that moment.
    ///
    /// An applied decision moves `verification_status` and nothing else: the
    /// lifecycle state, the finding's revision and fingerprint, its attached evidence,
    /// the transitions and the coverage are all untouched (D5). A batch applies the
    /// one decision to every hypothesis, so a stale or already-decided member never
    /// blocks the members that still hold.
    ///
    /// Idempotency is per job, attempt and finding. One claim may decide its
    /// hypotheses over several calls, because a document carries one decision, so a
    /// batch that names a finding this attempt already decided with the same payload
    /// reports [`VerificationOutcome::Replayed`]: it adds no run and changes
    /// nothing, while the members it newly names apply or are recorded as usual. A
    /// different decision or payload for a finding this attempt already recorded is
    /// refused as [`CONFLICTING_RESUBMISSION_REASON`] (class A), so the whole call
    /// writes nothing, including members it newly names. A new attempt of the same
    /// job repeats the same check, and an identical decision there is also a replay.
    ///
    /// Nothing here writes a `runtime_*` state: D6 keeps both unreachable until an
    /// executor with a tested isolation backend exists, and the payload layer
    /// refuses a document that names one. A runtime verification request is not a
    /// decision document and is recorded by [`Self::request_runtime_verification`].
    pub fn verify(
        &mut self,
        repo: &Path,
        id: &str,
        token: &str,
        payload: &Document<'_>,
    ) -> Result<Verification, VerificationError> {
        // The document is refused before the store is touched, so a bad shape
        // leaves no transaction and no row behind.
        let submission = verification_payload(payload).map_err(VerificationError::Payload)?;
        self.verify_submission(repo, id, token, &submission)
    }

    /// Record a runtime verification request and answer it unsupported.
    ///
    /// FR-23 makes runtime verification optional and states what its absence must
    /// report: an environment that cannot be safely provisioned yields
    /// unsupported/inconclusive, never a fallback to the live system. An executor
    /// with a tested isolation backend would also have to redact the artifacts it
    /// stores, because a runtime transcript carries the environment it ran in. Until
    /// one exists the request is recorded as it is asked (which hypothesis, under
    /// which claim, in which attempt) and answered with
    /// [`reviewgraph_core::verify::RUNTIME_UNSUPPORTED_REASON`], so a reader sees the
    /// request, its reason and its answer in one row.
    ///
    /// Nothing here executes anything. The request is judged and applied by the same
    /// path a verifier's decision is ([`Self::verify_submission`]): the same claim
    /// gates, the same target check, the same staleness and idempotency rules, the
    /// same single column changed. The one reader below that path which starts a
    /// process is the verifier-citation check ([`reviewgraph_core::objects`], a
    /// read-only `git rev-parse`), and a runtime submission never reaches it: it
    /// cites no evidence and no counterevidence and asks for neither a confirmation
    /// nor a rejection, so nothing it carries is resolved against the judged tree.
    /// AC-29 is why the answer is not inferred from anything the caller states: the
    /// decision is [`Decision::Inconclusive`] whether the hypothesis claims a passing
    /// test or nothing at all, and no state but an existing one is written.
    pub fn request_runtime_verification(
        &mut self,
        repo: &Path,
        id: &str,
        token: &str,
        hypotheses: &[String],
    ) -> Result<Verification, VerificationError> {
        let submission = runtime_submission(hypotheses.to_vec());
        self.verify_submission(repo, id, token, &submission)
    }

    /// Record one already-read verifier submission against a claimed verify job.
    ///
    /// Every rule [`Self::verify`] documents holds here unchanged; this is the body
    /// both callers share, so a runtime request is judged by the gates a decision is
    /// judged by instead of by a second copy of them.
    fn verify_submission(
        &mut self,
        repo: &Path,
        id: &str,
        token: &str,
        submission: &Submission,
    ) -> Result<Verification, VerificationError> {
        if submission.hypotheses.is_empty() {
            return Err(refusal(MISSING_HYPOTHESIS_REASON));
        }
        // A target named twice would be acknowledged twice for one write. The
        // payload layer refuses it too; this keeps a caller that reaches the store
        // with an already-parsed document from acknowledging the first copy.
        let mut named = BTreeSet::new();
        if !submission
            .hypotheses
            .iter()
            .all(|hypothesis| named.insert(hypothesis))
        {
            return Err(refusal(DUPLICATE_HYPOTHESIS_REASON));
        }
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The claim gates first: a caller that does not hold the job, or that holds
        // reviewer work, learns nothing and writes nothing.
        let job = leased(&transaction, repository_id, id, token)?;
        pinned_commit(&job)?;
        if job.kind.split(':').next() != Some(JOB_KIND) {
            return Err(refusal(JOB_NOT_VERIFY_REASON));
        }
        let attempt = job.attempts;
        // Every named hypothesis is resolved to this job's own target before any
        // decision is judged, so a batch naming one foreign id writes nothing for the
        // good members it also names.
        let mut targets = Vec::with_capacity(submission.hypotheses.len());
        for hypothesis in &submission.hypotheses {
            let target = verification_target(&transaction, &job.id, hypothesis)?
                .ok_or_else(|| refusal(HYPOTHESIS_NOT_TARGET_REASON))?;
            targets.push((hypothesis.clone(), target));
        }
        if targets.len() > self.verification_batch_limit {
            return Err(refusal(BATCH_TOO_LARGE_REASON));
        }
        // The decision's own rules are judged before the first write, for the same
        // reason: a refused batch leaves every member untouched.
        for (finding_id, _) in &targets {
            let finding = select_finding(&transaction, finding_id)?.ok_or_else(|| {
                Error::FindingNotFound {
                    id: finding_id.clone(),
                }
            })?;
            if let Some(reason) = decision_refusal(&transaction, repo, &job, &finding, submission)?
            {
                return Err(refusal(reason));
            }
        }
        let mut outcomes = Vec::with_capacity(targets.len());
        let mut replays = 0;
        for (finding_id, target) in &targets {
            let (outcome, status, replayed) = apply_verification(
                &transaction,
                repository_id,
                &job,
                attempt,
                finding_id,
                target,
                submission,
            )?;
            if replayed {
                replays += 1;
            }
            outcomes.push(HypothesisOutcome {
                finding_id: finding_id.clone(),
                outcome,
                verification_status: status,
            });
        }
        let verification = Verification {
            job_id: job.id.clone(),
            commit: job.commit.clone(),
            attempt,
            duplicate: replays == outcomes.len() && !outcomes.is_empty(),
            outcomes,
        };
        transaction.commit()?;
        Ok(verification)
    }

    /// The reconciliation history of one finding, oldest first.
    ///
    /// Every proposal that named the finding is listed, applied or not, with its
    /// evidence and reason, so a refusal and a stale result are as visible as the
    /// transition that took effect. `finding` is the finding's identifier or its
    /// deduplication key; an identifier that names no finding lists nothing.
    pub fn transitions(&self, finding: &str) -> Result<Vec<Transition>, Error> {
        let id = match finding_identifier(&self.connection, self.repository.id, None, finding)? {
            Some(id) => id,
            None => return Ok(Vec::new()),
        };
        select_finding_transitions(&self.connection, &id)
    }

    /// The reconciliation history of the finding one deduplication key names.
    pub fn key_transitions(&self, key: &str) -> Result<Vec<Transition>, Error> {
        let id = match finding_by_deduplication_key(&self.connection, self.repository.id, key)? {
            Some(finding) => finding.id,
            None => return Ok(Vec::new()),
        };
        select_finding_transitions(&self.connection, &id)
    }

    /// The `create` a reconciliation applied for one finding, when there is one.
    ///
    /// A finding the store recorded through its own seam was never proposed, so it
    /// answers with nothing and its dimensions stay unstated instead of being
    /// invented here.
    pub fn finding_proposal(&self, finding: &str) -> Result<Option<FindingProposal>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT f.deduplication_key, r.payload
                   FROM finding_transitions t
                   JOIN findings f ON f.id = t.finding_id
                   JOIN reconciliations r
                     ON r.job_id = t.job_id AND r.attempt = t.claim_attempt
                  WHERE t.finding_id = ?1 AND t.operation = 'create' AND t.applied = 1
                    AND f.repository_id = ?2
                  ORDER BY t.id
                  LIMIT 1",
                params![finding, self.repository.id],
                |row| {
                    Ok(FindingProposal {
                        deduplication_key: row.get(0)?,
                        payload: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    /// Every transition one job recorded, oldest first.
    ///
    /// A job's history is the only place a refused `create` appears: it names no
    /// finding, so no finding's own history can list it.
    pub fn job_transitions(&self, job: &str) -> Result<Vec<Transition>, Error> {
        let mut statement = self.connection.prepare(&format!(
            "{TRANSITION_SELECT} WHERE job_id = ?1 ORDER BY id"
        ))?;
        let rows = statement.query_map([job], transition_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Create one finding row with the symbols its scope covers.
    ///
    /// Findings are produced by the finding slice, not by this one: this entry
    /// point exists so tests and the next slice can create one against exactly
    /// the rules this store enforces. A finding belongs to one candidate of this
    /// repository, is deduplicated by its key within that candidate, and holds a
    /// state of its reconciliation lifecycle ([`FINDING_STATES`]). A symbol scope
    /// is the `{file}#{name}` identifier of
    /// [`reviewgraph_core::reconcile::symbol_id`], which is what a related query
    /// intersects with the committed change it computes.
    pub fn record_finding(&mut self, finding: &NewFinding<'_>) -> Result<Finding, Error> {
        if !FINDING_STATES.contains(&finding.state) {
            return Err(Error::InvalidFindingState {
                state: finding.state.to_owned(),
            });
        }
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        candidate_generation(&transaction, repository_id, finding.candidate)?;
        // The seam records the scopes it was given against the commit it states,
        // reading the committed spans it can and leaving the hash NULL otherwise:
        // no baseline is inferred from a commit the store cannot read.
        let symbols = seen_symbols(
            self.repository.common_dir(),
            finding.first_seen_commit,
            finding.symbols,
            SYMBOL_PRIMARY,
        );
        let recorded = insert_finding(
            &transaction,
            repository_id,
            finding,
            &symbols,
            VerificationStatus::Proposed,
        )?;
        transaction.commit()?;
        Ok(recorded)
    }

    /// Every protocol violation recorded for this repository's jobs, oldest first.
    ///
    /// `job` narrows the report to one job. A violation names the job, the tool
    /// and the reason; the lease token that could have been used is never stored
    /// and never reported.
    pub fn protocol_violations(&self, job: Option<&str>) -> Result<Vec<ProtocolViolation>, Error> {
        let mut statement = self.connection.prepare(
            "SELECT job_id, tool, reason, recorded_at FROM protocol_violations
              WHERE repository_id = ?1 AND (?2 IS NULL OR job_id = ?2)
              ORDER BY recorded_at, rowid",
        )?;
        let rows = statement.query_map(params![self.repository.id, job], |row| {
            Ok(ProtocolViolation {
                job_id: row.get(0)?,
                tool: row.get(1)?,
                reason: row.get(2)?,
                recorded_at: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Claim one due job under a lease of `lease`, growing its attempt count.
    ///
    /// A job is due when it has never been claimed or when its lease has ended.
    /// The whole choice and update is one immediate transaction, so two claimants
    /// never receive the same job. A due job that reached its attempt limit is
    /// reported as exhausted instead of being handed out again. A job whose candidate
    /// is already closed is still handed out: the closure is judged at reconcile
    /// time, not here, so a queued job never fails merely because its candidate
    /// closed while it waited.
    pub fn claim_job(&mut self, lease: Duration) -> Result<Claim, Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let due = due_jobs(&transaction, repository_id)?;
        // An exhausted router is recorded incomplete even while other work waits:
        // its silence must not depend on the queue happening to be empty.
        let mut recorded_incomplete = None;
        for job in &due {
            if job.attempts >= job.max_attempts
                && job.kind == reviewgraph_core::route::ROUTE_KIND
                && job.state == "claimed"
                && routing_decision(&transaction, repository_id, &job.id)?.is_none()
            {
                let incomplete = mark_routing_incomplete(&transaction, repository_id, job)?;
                recorded_incomplete.get_or_insert(incomplete);
            }
        }
        let due = due_jobs(&transaction, repository_id)?;
        let claimable = due
            .iter()
            .find(|job| job.attempts < job.max_attempts)
            .cloned();
        let Some(job) = claimable else {
            if let Some(incomplete) = recorded_incomplete {
                transaction.commit()?;
                return Ok(Claim::Exhausted(incomplete));
            }
            let Some(exhausted) = due.into_iter().next() else {
                transaction.commit()?;
                return Ok(Claim::Empty);
            };
            // A router that spent its whole attempt budget without a decision
            // never approved anything: it is recorded incomplete, with the
            // reason, instead of silently leaving the queue.
            if exhausted.kind == reviewgraph_core::route::ROUTE_KIND
                && routing_decision(&transaction, repository_id, &exhausted.id)?.is_none()
            {
                let incomplete = mark_routing_incomplete(&transaction, repository_id, &exhausted)?;
                transaction.commit()?;
                return Ok(Claim::Exhausted(incomplete));
            }
            transaction.commit()?;
            return Ok(Claim::Exhausted(exhausted));
        };
        let modifier = format!("+{} seconds", lease.as_secs().min(MAX_LEASE_SECONDS));
        // The token is what makes a claim the claimant's own: a live lease alone
        // would let any process that knows the job id speak for it.
        let token = mint_uuid(&transaction)?;
        transaction.execute(
            "UPDATE jobs
                SET state = 'claimed', attempts = attempts + 1,
                    lease_expires_at = datetime('now', ?1), lease_token = ?4,
                    failure_reason = NULL, updated_at = datetime('now')
              WHERE repository_id = ?2 AND id = ?3",
            params![modifier, repository_id, job.id, token],
        )?;
        let claimed = select_job(&transaction, repository_id, &job.id)?
            .ok_or_else(|| Error::JobNotFound { id: job.id.clone() })?;
        transaction.commit()?;
        Ok(Claim::Claimed {
            job: claimed,
            token,
        })
    }

    /// Accept one result for `id` only while the candidate generation still matches.
    ///
    /// A result for a superseded generation is stored as rejected history, never
    /// written over a current result, and a repeat is reported instead of applied
    /// again. Every job has at most one result row, so a repeated submission adds
    /// no second one.
    pub fn finish_job(&mut self, id: &str, token: &str) -> Result<FinishedJob, Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let finished = finish_job_row(&transaction, repository_id, id, token)?;
        transaction.commit()?;
        Ok(finished)
    }

    /// Record one router's plan as this repository's routing decision, and
    /// enqueue one review job per selected lens.
    ///
    /// The decision, every review job and the router job's accepted result are
    /// one immediate transaction: a failure records nothing and enqueues nothing,
    /// and a decision that is already stored is reported with its own jobs
    /// instead of being written twice. A plan that names another candidate or
    /// commit, a job that is not router work, and a router that decided for a
    /// superseded generation are refused before the first row is written.
    ///
    /// What the plan may route is read from `worktree`'s pinned commits — the
    /// candidate's base and the job's own commit — and merged with what the plan
    /// declared. A check the change does not make applicable is refused, and the
    /// refusal is recorded as history: the claim keeps its lease and can submit a
    /// corrected plan, and the refused plan never becomes a decision.
    pub fn submit_route(
        &mut self,
        worktree: &Path,
        id: &str,
        token: &str,
        plan: &RoutingPlan,
    ) -> Result<RoutedPlan, Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job = select_job(&transaction, repository_id, id)?
            .ok_or_else(|| Error::JobNotFound { id: id.to_owned() })?;
        let claimant: Option<Option<String>> = transaction
            .query_row("SELECT lease_token FROM jobs WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        if claimant.flatten().as_deref() != Some(token) {
            return Err(Error::JobLeaseExpired { id: id.to_owned() });
        }
        if job.kind != reviewgraph_core::route::ROUTE_KIND {
            return Err(Error::JobNotRoutable {
                id: id.to_owned(),
                kind: job.kind.clone(),
            });
        }
        // A replay must be the same plan for the same job, so the binding is
        // checked before a stored decision is reported: a changed plan must not
        // be acknowledged as if it had been routed.
        if plan.candidate_id != job.candidate_id {
            return Err(Error::RoutePlanMismatch {
                field: "candidate_id",
                plan: plan.candidate_id.clone(),
                job: job.candidate_id.clone(),
            });
        }
        if plan.commit != job.commit {
            return Err(Error::RoutePlanMismatch {
                field: "commit",
                plan: plan.commit.clone(),
                job: job.commit.clone(),
            });
        }
        // What the change makes applicable, read from the pinned commits and
        // merged with what the plan declared. It is settled before the replay is
        // answered, because which declarations took effect is part of the plan's
        // identity.
        let derived = route_evidence(worktree, &transaction, repository_id, &job)?;
        // One router job has one routing decision: a retry reports the stored
        // decision and its jobs, and enqueues nothing.
        if let Some(routed) = select_routed(&transaction, repository_id, &job)? {
            // A replay is the same plan, not merely the same binding: a plan that
            // selects different work must be refused rather than answered with a
            // decision it never made.
            if !decision_matches(&transaction, repository_id, &job.id, plan, &derived)? {
                return Err(Error::RouteReplayMismatch { id: id.to_owned() });
            }
            transaction.commit()?;
            return Ok(routed);
        }
        // Without a stored decision, only a claimed router job can decide: a
        // finished one would already have a decision, and a failed one is
        // recorded incomplete for good.
        match job.state.as_str() {
            "finished" => return Err(Error::JobAlreadyFinished { id: id.to_owned() }),
            "failed" => return Err(Error::JobAlreadyFailed { id: id.to_owned() }),
            _ => {}
        }
        // A claim that lost its lease can neither decide nor record anything, so
        // liveness is settled before the evidence is read or a row is written: an
        // expired or foreign claim leaves the store exactly as it found it.
        let live: bool = transaction.query_row(
            "SELECT lease_expires_at IS NOT NULL AND lease_expires_at > datetime('now')
               FROM jobs WHERE id = ?1",
            [id],
            |row| row.get(0),
        )?;
        if !live {
            return Err(Error::JobLeaseExpired { id: id.to_owned() });
        }
        let generation = candidate_generation(&transaction, repository_id, &job.candidate_id)?;
        // A decision for a superseded generation cannot be applied to the
        // current one: the work would review a commit the router never saw.
        if job.generation != generation {
            return Err(Error::RouteGenerationSuperseded {
                id: id.to_owned(),
                job_generation: job.generation,
                candidate_generation: generation,
            });
        }

        // A plan cannot assign a reviewer a check the change does not reach.
        if let Some(unapplicable) =
            route::find_unapplicable(plan, &route::evidence_for(plan, &derived))
        {
            record_route_refusal(
                &transaction,
                repository_id,
                &job,
                generation,
                unapplicable.check,
                &unapplicable.message(),
            )?;
            transaction.commit()?;
            return Err(Error::RouteNotApplicable(unapplicable));
        }

        // A judgement recorded before a dependency moved is not a current verdict,
        // so a plan that names its check would count it as one. A check with no
        // judgement is unreviewed and routable: only a stale judgement blocks.
        if let Some(stale) = stale_coverage(&transaction, worktree, repository_id, &job, plan)? {
            let reason = stale.message();
            record_route_refusal(
                &transaction,
                repository_id,
                &job,
                generation,
                &stale.check,
                &reason,
            )?;
            transaction.commit()?;
            return Err(Error::RouteCoverageStale {
                check: stale.check,
                reason,
            });
        }

        transaction.execute(
            "INSERT INTO routing_decisions
                (job_id, repository_id, candidate_id, commit_sha, generation, risk, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, datetime('now'))",
            params![
                id,
                repository_id,
                job.candidate_id,
                job.commit,
                generation,
                plan.risk
            ],
        )?;
        let decision_id = transaction.last_insert_rowid();
        let observations = record_observations(&transaction, decision_id, &derived, plan)?;
        let mut reviews = Vec::with_capacity(plan.reviews.len());
        for (position, review) in plan.reviews.iter().enumerate() {
            let position = position as i64;
            let kind = reviewgraph_core::route::review_kind(&review.lens);
            let submitted = insert_job(
                &transaction,
                repository_id,
                &job.candidate_id,
                &job.commit,
                generation,
                &kind,
            )?;
            if !submitted.duplicate {
                // A fresh job: nothing more to check.
            } else if !matches!(submitted.job.state.as_str(), "queued" | "claimed") {
                // Reusing a finished or failed review would report work as queued
                // that already happened, so the plan is refused instead.
                return Err(Error::ReviewAlreadyFinished {
                    lens: review.lens.clone(),
                    state: submitted.job.state.clone(),
                });
            }
            transaction.execute(
                "INSERT INTO routing_reviews (decision_id, position, lens, reason, job_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    decision_id,
                    position,
                    review.lens,
                    review.reason.as_deref(),
                    submitted.job.id
                ],
            )?;
            for (index, check) in review.checks.iter().enumerate() {
                transaction.execute(
                    "INSERT INTO routing_checks (decision_id, review_position, position, check_id)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![decision_id, position, index as i64, check],
                )?;
            }
            for (index, symbol) in review.symbols.iter().enumerate() {
                transaction.execute(
                    "INSERT INTO routing_symbols (decision_id, review_position, position, symbol_id)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![decision_id, position, index as i64, symbol],
                )?;
            }
            reviews.push(RoutedReview {
                lens: review.lens.clone(),
                job_id: submitted.job.id,
                checks: review.checks.clone(),
                symbols: review.symbols.clone(),
                reason: review.reason.clone(),
            });
        }
        let mut skipped = Vec::with_capacity(plan.skipped.len());
        for (position, entry) in plan.skipped.iter().enumerate() {
            transaction.execute(
                "INSERT INTO routing_skipped (decision_id, position, lens, reason)
                 VALUES (?1, ?2, ?3, ?4)",
                params![decision_id, position as i64, entry.lens, entry.reason],
            )?;
            skipped.push(entry.clone());
        }

        // The router job finishes only once its whole decision is written, so a
        // stored decision and an accepted router job are the same fact.
        let finished = finish_job_row(&transaction, repository_id, id, token)?;
        transaction.commit()?;
        Ok(RoutedPlan {
            job: finished.job,
            risk: plan.risk.clone(),
            reviews,
            skipped,
            observations,
            duplicate: false,
        })
    }

    /// The routing refusals this repository recorded, oldest first.
    ///
    /// A refusal is history, not a decision: the claim that submitted it can
    /// still submit a corrected plan, and the refused plan never becomes work.
    pub fn route_refusals(&self) -> Result<Vec<RouteRefusal>, Error> {
        let mut statement = self.connection.prepare(
            "SELECT job_id, candidate_id, commit_sha, generation, check_id, reason, recorded_at
               FROM routing_refusals WHERE repository_id = ?1 ORDER BY id",
        )?;
        let rows = statement.query_map([self.repository.id], |row| {
            Ok(RouteRefusal {
                job_id: row.get(0)?,
                candidate_id: row.get(1)?,
                commit: row.get(2)?,
                generation: row.get(3)?,
                check: row.get(4)?,
                reason: row.get(5)?,
                recorded_at: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Report every current coverage unit of `candidate` with the state its row has
    /// now.
    ///
    /// The state is derived on the read: a unit is `stale` when the check's catalog
    /// version moved, or when a symbol identity or file it depends on changed
    /// between the commit it was judged at and the candidate's pinned head. Nothing
    /// is updated by a read, so a superseded verdict stays in the history tables
    /// instead of being rewritten by whoever looked.
    ///
    /// A check with no current unit is `unreviewed` and is not returned here: that
    /// is exactly what routing asks a reviewer to judge.
    pub fn coverage_state(&self, candidate: &str) -> Result<Vec<CoverageUnit>, Error> {
        let stored = self
            .candidate(candidate)?
            .ok_or_else(|| Error::CandidateNotFound {
                id: candidate.to_owned(),
            })?;
        let head = self.pinned_head(&stored)?;
        let judgements =
            select_coverage_judgements(&self.connection, self.repository.id, candidate)?;
        let modules = recorded_modules(&self.connection, self.repository.id)?;
        let mut surfaces: BTreeMap<String, ChangeSurface> = BTreeMap::new();
        let mut units = Vec::with_capacity(judgements.len());
        for (_, judgement) in judgements {
            let staleness = coverage_staleness(
                self.repository.common_dir(),
                &judgement,
                &head,
                &modules,
                &mut surfaces,
            )?;
            let state = if judgement.outcome.is_none() {
                CoverageState::Unreviewed
            } else if staleness.is_some() {
                CoverageState::Stale
            } else {
                CoverageState::Current
            };
            units.push(CoverageUnit {
                judgement,
                state,
                staleness,
            });
        }
        Ok(units)
    }

    /// Every finding this candidate holds, in recorded order, with its symbol scopes.
    ///
    /// It is a read of the rows the store already keeps, so the attack surface map can say
    /// which findings attach to which discovered unit without a second index. Nothing is
    /// derived here: the lifecycle state, the verification state and the scopes are the
    /// stored ones.
    pub fn findings(&self, candidate: &str) -> Result<Vec<Finding>, Error> {
        let mut statement = self.connection.prepare(
            "SELECT id FROM findings
              WHERE repository_id = ?1 AND candidate_id = ?2
              ORDER BY id",
        )?;
        let ids = statement
            .query_map(params![self.repository.id, candidate], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        let mut findings = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(finding) = select_finding(&self.connection, &id)? {
                findings.push(finding);
            }
        }
        Ok(findings)
    }

    /// Record one reviewer submission's judgement of `check` for `candidate`, or
    /// supersede the previous one at the same unit.
    ///
    /// This is the outcome gate: the one place a reviewer's submission becomes
    /// coverage, and every refusal below writes nothing — no unit, no history row and
    /// no evidence row — so a refused submission leaves the store as it was found.
    ///
    /// - A `passed` outcome has to name at least one evidence id.
    /// - Every evidence id has to touch the reviewed change at `commit`: a name the
    ///   judged check's record declares, a `<commit>:<path>` citation of the judged
    ///   revision alone whose path is source code the change shows or a kind the check
    ///   declares, or an identifier recorded at the judged commit and bound to a symbol
    ///   the change shows (or to a changed file of a declared kind). A bare revision,
    ///   another revision including the base, an unrelated or undeclared path, an
    ///   unchanged neighbour of the change, an identifier only another check declares
    ///   or another candidate's finding carries, and an opaque label are refused with
    ///   the id they named.
    /// - A `passed` or `failed` outcome names every evidence entry its check's record
    ///   requires, because the row states the whole set the claim rests on; the refusal
    ///   lists each entry still missing. `not_applicable` and `inconclusive` claim no
    ///   result and state only what they read.
    /// - A `failed` outcome has to have a finding behind it: at least one finding of
    ///   this candidate first seen at the judged commit ([`FailedSupport::JudgedCommit`],
    ///   the only support a reviewer's submission has; [`Self::record_native_coverage`]
    ///   is the module path that also accepts a hit its own scan re-found).
    /// - `not_applicable` has to state why the check does not apply, and
    ///   `inconclusive` what it is missing. Both are stored and reported as
    ///   themselves; neither is ever a pass.
    ///
    /// Touching the change and naming the set are all this establishes: the engine
    /// does not and cannot check that the evidence proves the claim, and it does not
    /// judge whether the right file was cited for a check. Sufficiency stays the
    /// reviewer's judgement and the independent challenge is W7.
    ///
    /// The dependencies recorded are what the judgement rested on, at the scope the
    /// check's `invalidation` field declares: the symbols and files the change shows
    /// between the candidate's base and `commit`. A commit other than the candidate's
    /// pinned head is refused unless the submission states that the judgement is
    /// history; a historical record never becomes the current verdict.
    ///
    /// The same judgement recorded twice writes nothing. A different one at the same
    /// unit supersedes it, with the previous judgement, its dependencies and its
    /// evidence kept in the history tables.
    pub fn record_coverage(
        &mut self,
        candidate: &str,
        check: &str,
        commit: &str,
        submission: CoverageSubmission<'_>,
    ) -> Result<RecordedCoverage, Error> {
        self.record_coverage_with(
            candidate,
            check,
            commit,
            submission,
            FailedSupport::JudgedCommit,
        )
    }

    /// Record one native analysis module's judgement of `check` for `candidate`.
    ///
    /// This is [`Self::record_coverage`] with the one support a module has and a reviewer
    /// does not: a `failed` outcome may rest on a hit the module's own scan re-found at
    /// `commit`, whose finding this candidate already holds from the commit that first saw
    /// it. `scan_keys` is every deduplication key that scan produced, and
    /// [`FailedSupport::re_found_scan`] states the rest of the predicate.
    ///
    /// Everything else is the gate a reviewer's submission passes, unchanged: the head,
    /// the outcome, the evidence ids, the set the check's record requires, and the
    /// statements `not_applicable` and `inconclusive` cannot omit. A module calls this
    /// instead of [`Self::record_coverage`] for every judgement it makes, `passed`
    /// included, so one code path decides what a module's judgement rests on.
    pub fn record_native_coverage(
        &mut self,
        candidate: &str,
        check: &str,
        commit: &str,
        submission: CoverageSubmission<'_>,
        scan_keys: &[String],
    ) -> Result<RecordedCoverage, Error> {
        self.record_coverage_with(
            candidate,
            check,
            commit,
            submission,
            FailedSupport::re_found_scan(check, scan_keys),
        )
    }

    /// The outcome gate and the write, for whichever [`FailedSupport`] the caller states.
    fn record_coverage_with(
        &mut self,
        candidate: &str,
        check: &str,
        commit: &str,
        submission: CoverageSubmission<'_>,
        support: FailedSupport<'_>,
    ) -> Result<RecordedCoverage, Error> {
        let record = catalog::get(check).ok_or_else(|| Error::UnknownCheck {
            check: check.to_owned(),
        })?;
        let outcome =
            Outcome::from_name(submission.outcome).ok_or_else(|| Error::UnknownOutcome {
                check: check.to_owned(),
                outcome: submission.outcome.to_owned(),
            })?;
        let stored = self
            .candidate(candidate)?
            .ok_or_else(|| Error::CandidateNotFound {
                id: candidate.to_owned(),
            })?;
        let head = self.pinned_head(&stored)?;
        // A judgement is a statement about the pinned head; anything older is
        // history, and the caller has to say so instead of silently counting an
        // old verdict as current.
        if !submission.historical && commit != head {
            return Err(Error::CoverageCommitNotHead {
                candidate: candidate.to_owned(),
                commit: commit.to_owned(),
                head,
            });
        }
        // The reviewed change is what every evidence id has to touch, so it is read
        // before the gate. The gate itself writes nothing, so a refusal leaves no
        // transaction behind either.
        let surface = change_surface(self.repository.common_dir(), &stored.base_commit, commit)?;
        let (reason, missing) = self.coverage_gate(
            record,
            &stored,
            commit,
            outcome,
            &submission,
            &surface,
            support,
        )?;
        let (symbols, path_kinds) = declared_dependencies(record, &surface);
        let mut judgement = CoverageJudgement {
            candidate_id: candidate.to_owned(),
            check: check.to_owned(),
            check_version: record.version(),
            judged_commit: commit.to_owned(),
            outcome: Some(outcome),
            reason,
            missing,
            evidence: submission
                .evidence
                .iter()
                .map(|id| (*id).to_owned())
                .collect(),
            symbols,
            path_kinds,
            // The version a judgement was made under belongs to the judgement, so it is
            // part of what a repeat has to match: the same submission under another
            // module version is a re-judgement, and one that supersedes an invalidated
            // row is too.
            module_version: native::module_of_check(check).map(|definition| definition.version()),
            module_invalidated_reason: None,
            recorded_at: String::new(),
        };
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = select_coverage_judgement(&transaction, repository_id, candidate, check)?;
        let mut duplicate_of: Option<CoverageJudgement> = None;
        if let Some((_, stored_judgement)) = &existing {
            if same_judgement(stored_judgement, &judgement) {
                duplicate_of = Some(stored_judgement.clone());
            }
        }
        if duplicate_of.is_none() && submission.historical {
            // A repeated historical submission is the same judgement, so it does
            // not grow the history either, whichever judgement superseded it.
            duplicate_of = matching_coverage_history(
                &transaction,
                repository_id,
                candidate,
                check,
                &judgement,
            )?;
        }
        if let Some(stored) = duplicate_of {
            transaction.commit()?;
            return self.stored_coverage(candidate, check, stored, true, submission.historical);
        }
        judgement.recorded_at =
            transaction.query_row("SELECT datetime('now')", [], |row| row.get(0))?;
        if submission.historical {
            insert_coverage_history(&transaction, repository_id, None, &judgement)?;
        } else if let Some((unit_id, previous)) = existing {
            insert_coverage_history(&transaction, repository_id, Some(unit_id), &previous)?;
            transaction.execute(
                "UPDATE coverage_units
                    SET check_version = ?1, judged_commit = ?2, outcome = ?3,
                        reason = ?4, missing = ?5, recorded_at = ?6, module_version = ?7,
                        module_invalidated_reason = NULL
                  WHERE id = ?8",
                params![
                    judgement.check_version,
                    judgement.judged_commit,
                    judgement.outcome.map(Outcome::as_str),
                    judgement.reason,
                    judgement.missing,
                    judgement.recorded_at,
                    judgement.module_version,
                    unit_id
                ],
            )?;
            replace_coverage_children(&transaction, unit_id, &judgement)?;
        } else {
            transaction.execute(
                "INSERT INTO coverage_units
                    (repository_id, candidate_id, check_id, check_version, judged_commit,
                     outcome, reason, missing, recorded_at, module_version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    repository_id,
                    judgement.candidate_id,
                    judgement.check,
                    judgement.check_version,
                    judgement.judged_commit,
                    judgement.outcome.map(Outcome::as_str),
                    judgement.reason,
                    judgement.missing,
                    judgement.recorded_at,
                    judgement.module_version
                ],
            )?;
            let unit_id = transaction.last_insert_rowid();
            replace_coverage_children(&transaction, unit_id, &judgement)?;
        }
        transaction.commit()?;
        self.stored_coverage(candidate, check, judgement, false, submission.historical)
    }

    /// What the store now holds for one unit after [`Self::record_coverage`] wrote
    /// it: the current judgement with its derived state, or the historical one the
    /// caller just recorded when nothing current exists.
    fn stored_coverage(
        &self,
        candidate: &str,
        check: &str,
        submitted: CoverageJudgement,
        duplicate: bool,
        historical: bool,
    ) -> Result<RecordedCoverage, Error> {
        let current = self
            .coverage_state(candidate)?
            .into_iter()
            .find(|unit| unit.judgement.check == check);
        let (judgement, state, staleness) = match current {
            Some(unit) => (unit.judgement, unit.state, unit.staleness),
            None => (submitted, CoverageState::Unreviewed, None),
        };
        Ok(RecordedCoverage {
            judgement,
            state,
            staleness,
            duplicate,
            historical,
        })
    }

    /// Every native analysis module's result for this repository, in module order.
    ///
    /// The result is derived, never stored twice: enablement and the recorded module
    /// version live in the registry, and the status follows from them (D5, D7). A
    /// module that is disabled reports `skipped`, one whose recorded version moved
    /// reports `stale`, one that recorded a result reports that result, and one with no
    /// analyzer reports `unsupported` — never a completed run and never a pass.
    ///
    /// A completed run is reported as `stale` when the newest judgement of a check the
    /// module owns no longer describes its candidate's pinned head: the coverage unit
    /// is the record of the scan, and a scan whose input moved since is not a completed
    /// run any more (D7, S2). The reason is the staleness message, so it names what
    /// moved.
    pub fn analysis(&self) -> Result<Vec<ModuleResult>, Error> {
        let recorded = recorded_modules(&self.connection, self.repository.id)?;
        let mut surfaces = BTreeMap::new();
        let mut results = Vec::with_capacity(native::MODULES.len());
        for definition in native::MODULES {
            let state = recorded
                .get(definition.id().as_str())
                .cloned()
                .unwrap_or_else(|| ModuleState::unrecorded(definition));
            let mut result = native::result(definition, &state);
            if result.status.is_completed()
                && let Some((check, staleness)) =
                    self.module_judgement_staleness(definition, &recorded, &mut surfaces)?
            {
                result.status = ModuleStatus::Stale;
                result.reason = Some(format!(
                    "the last judgement of `{check}` is stale: {}",
                    staleness.message()
                ));
            }
            results.push(result);
        }
        Ok(results)
    }

    /// Every native analysis module's result as it stands for one candidate, in module
    /// order, with the repository's own result beside each one.
    ///
    /// [`Self::analysis`] answers for the repository and is the setting view; a report
    /// about one candidate must not claim another candidate's verdict. The registry says
    /// which result a module last recorded but not which candidate produced it, so the
    /// candidate's verdict is derived from that candidate's own judgements instead: the
    /// coverage units of the checks the module owns. [`Self::coverage_state`] already
    /// derives whether each of them still describes the candidate's pinned head, so that
    /// derivation is reused here rather than repeated (D7).
    ///
    /// Enablement, the recorded module version and whether this build ships an analyzer
    /// are repository facts and are the same for every candidate, so they keep the status
    /// [`native::result`] gives them: a disabled module is `skipped` whatever an earlier
    /// run concluded, and a recorded version that moved is `stale`. Everything else the
    /// registry holds is a result some candidate produced:
    ///
    /// - a candidate whose own judgement still stands is `completed`;
    /// - a candidate whose judgement does not is `stale`, with the reason its unit states;
    /// - a candidate no judgement names is `unsupported`, and says so. No column
    ///   attributes a `failed` or `unsupported` run to a candidate, and such a run records
    ///   no judgement, so the repository result carried beside it — which
    ///   [`Self::analysis`] reports — is what keeps such a run visible (D1, S2).
    ///
    /// A module that owns several checks is `stale` when any of the candidate's
    /// judgements of them is, and `completed` only when every one still stands: a module
    /// does not stand behind a set of judgements one of which has moved. The reason names
    /// the first of them in catalog order, so it is stable between reads.
    pub fn candidate_analysis(&self, candidate: &str) -> Result<Vec<CandidateAnalysis>, Error> {
        // Read the candidate's own coverage first: that is what validates the candidate
        // and derives each unit's state.
        let units = self.coverage_state(candidate)?;
        let recorded = recorded_modules(&self.connection, self.repository.id)?;
        let repository = self.analysis()?;
        let mut results = Vec::with_capacity(native::MODULES.len());
        for (definition, repository) in native::MODULES.iter().zip(repository) {
            let state = recorded
                .get(definition.id().as_str())
                .cloned()
                .unwrap_or_else(|| ModuleState::unrecorded(definition));
            results.push(CandidateAnalysis {
                candidate: candidate_module_result(definition, &state, &units),
                repository,
            });
        }
        Ok(results)
    }

    /// Why the newest judgement of a check `definition` owns no longer describes its
    /// candidate's pinned head, with the check it belongs to.
    ///
    /// The newest unit is the module's last recorded scan, and it belongs to the
    /// candidate it judged. Nothing is written: the read derives the state from the
    /// stored unit and the candidate's branch, exactly as [`Self::coverage_state`]
    /// does for the checks a reader asks about directly.
    fn module_judgement_staleness(
        &self,
        definition: &native::ModuleDefinition,
        modules: &BTreeMap<&'static str, ModuleState>,
        surfaces: &mut BTreeMap<String, ChangeSurface>,
    ) -> Result<Option<(String, Staleness)>, Error> {
        let mut statement = self.connection.prepare(
            "SELECT candidate_id, check_id FROM coverage_units
              WHERE repository_id = ?1 ORDER BY id DESC",
        )?;
        let rows = statement.query_map([self.repository.id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (candidate_id, check) = row?;
            if !definition.checks().contains(&check.as_str()) {
                continue;
            }
            let Some(candidate) =
                select_candidate(&self.connection, self.repository.id, &candidate_id)?
            else {
                continue;
            };
            let Some((_, judgement)) = select_coverage_judgement(
                &self.connection,
                self.repository.id,
                &candidate_id,
                &check,
            )?
            else {
                continue;
            };
            let head = pinned_head(self.repository.common_dir(), &candidate)?;
            let staleness = coverage_staleness(
                self.repository.common_dir(),
                &judgement,
                &head,
                modules,
                surfaces,
            )?;
            return Ok(staleness.map(|staleness| (check, staleness)));
        }
        Ok(None)
    }

    /// Enable or disable one native analysis module for this repository.
    ///
    /// The change is recorded per repository and survives every later open, so a
    /// module a person disabled stays disabled. Repeating a change writes nothing and
    /// reports the state the store already holds. A module nobody has run yet reports
    /// `skipped` once disabled (D1), so its checks keep the coverage they had instead
    /// of passing by silence.
    ///
    /// Disabling also invalidates the module's last result: a module that never runs
    /// again must not keep passing by inheritance (D1), so the result becomes `stale`
    /// with the reason naming the disablement and the coverage units it produced are
    /// stale for as long as that stands (D7). Re-enabling restores the module, not the
    /// judgement: the invalidated result stays `stale` until the next run records a
    /// completed one.
    ///
    /// Disabling clears the documentation module's network opt-in as well
    /// ([`Self::set_documentation_network`]): the opt-in is a decision about a module that
    /// runs, and a disabled module holds no standing decision. A call that clears one restates
    /// the invalidated result with [`DISABLED_NETWORK_CLEARED_RESULT_REASON`], because the
    /// reason it held stated the decision the store no longer holds; a module that carried no
    /// such decision keeps the reason it recorded, so only the module with a network path is
    /// affected.
    ///
    /// The invalidation of a unit is written on the unit itself, because it is a fact
    /// about one candidate's judgement: a run in another candidate of the same
    /// repository must not revive a judgement this candidate never made again.
    pub fn set_module_enabled(
        &mut self,
        module: &str,
        enabled: bool,
    ) -> Result<ModuleChange, Error> {
        let definition = module_definition(module)?;
        ensure_modules(&self.connection, self.repository.id)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A disabled module holds no standing decision, so the update that disables one
        // clears its network opt-in in the same statement. Enabling leaves the recorded
        // opt-in exactly as it is: `set_documentation_network` is the only writer of it.
        //
        // Whether this call clears a decision is read from the row before it is written,
        // because that is the fact the invalidated result has to state, and it needs no
        // module id: schema seventeen's CHECK lets only a module that runs hold a non-zero
        // value, and only the documentation module has a network path.
        let cleared_decision = !enabled
            && transaction.query_row(
                "SELECT network FROM analysis_modules
                  WHERE repository_id = ?1 AND module_id = ?2",
                params![self.repository.id, definition.id().as_str()],
                |row| row.get::<_, i64>(0),
            )? != 0;
        let changed = transaction.execute(
            "UPDATE analysis_modules
                SET enabled = ?1, network = CASE WHEN ?1 THEN network ELSE 0 END,
                    updated_at = datetime('now')
              WHERE repository_id = ?2 AND module_id = ?3
                AND (enabled <> ?1 OR (NOT ?1 AND network <> 0))",
            params![enabled, self.repository.id, definition.id().as_str()],
        )? > 0;
        if changed && !enabled {
            // The result a module recorded no longer stands once a person disabled it,
            // so it is invalidated in the same transaction: a module that never runs
            // again must not keep passing by inheritance (D1).
            //
            // A result that is already `stale` keeps the reason it went stale, because the
            // disablement is not that reason — except when this call cleared the network
            // decision the module held: then the stored reason would keep stating a
            // decision the store no longer holds, so it is restated with the one that says
            // the decision was cleared.
            let reason = if cleared_decision {
                DISABLED_NETWORK_CLEARED_RESULT_REASON
            } else {
                DISABLED_RESULT_REASON
            };
            transaction.execute(
                "UPDATE analysis_modules
                    SET last_status = ?1, last_reason = ?2, updated_at = datetime('now')
                  WHERE repository_id = ?3 AND module_id = ?4
                    AND last_status IS NOT NULL AND (last_status <> ?1 OR ?5)",
                params![
                    ModuleStatus::Stale.as_str(),
                    reason,
                    self.repository.id,
                    definition.id().as_str(),
                    cleared_decision
                ],
            )?;
            invalidate_module_units(&transaction, self.repository.id, definition, reason)?;
        }
        transaction.commit()?;
        Ok(ModuleChange {
            module: self.module_result(definition.id())?,
            changed,
        })
    }

    /// Record the documentation module's network opt-in for this repository.
    ///
    /// The documentation module is the one module with a network path (S8, D5), so this is
    /// the only writer of the column schema seventeen adds, and it names no other module:
    /// a caller cannot record an opt-in for an analyzer that has nowhere to send it. The
    /// opt-in is a decision about a module that runs, so it is written only while the
    /// module is enabled; a module that is disabled records none, which
    /// [`Self::set_module_enabled`] also enforces when a person disables it.
    ///
    /// Recording it does not make a retrieval happen: this build ships no network client,
    /// so a run with the opt-in on reports `failed` with
    /// [`native::documentation::NETWORK_ABSENT_REASON`] and reads nothing over the network.
    /// Repeating a decision writes nothing and reports the row the store already holds.
    ///
    /// The opt-in is part of the module's input state (D7), so a change to it invalidates
    /// the result the module last recorded and the coverage units that judgement produced,
    /// exactly as a version move does: a judgement made with the decision one way does not
    /// stand for a run made with it the other. The invalidated result states the decision
    /// that stands now ([`NETWORK_OPT_IN_ON_RESULT_REASON`],
    /// [`NETWORK_OPT_IN_OFF_RESULT_REASON`]) in the same call, so a reader is never shown a
    /// reason a later decision superseded. A result that is already `stale` is restated too,
    /// because its stale-ness is not a reason to keep the decision it no longer holds: two
    /// decisions with no run between them leave the second one in the store, and a decision
    /// made after a version move leaves the flip's wording beside the stale-ness it keeps.
    /// A module that never recorded a result holds no reason to restate, and a decision is
    /// no reason to claim its stale-ness, so that row stays as it is.
    pub fn set_documentation_network(&mut self, network: bool) -> Result<ModuleChange, Error> {
        let definition = module_definition(ModuleId::Documentation.as_str())?;
        ensure_modules(&self.connection, self.repository.id)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE analysis_modules
                SET network = ?1, updated_at = datetime('now')
              WHERE repository_id = ?2 AND module_id = ?3 AND network <> ?1
                AND (enabled = 1 OR ?1 = 0)",
            params![network, self.repository.id, definition.id().as_str()],
        )? > 0;
        if changed {
            let reason = if network {
                NETWORK_OPT_IN_ON_RESULT_REASON
            } else {
                NETWORK_OPT_IN_OFF_RESULT_REASON
            };
            // The decision moved, so the result it was made under no longer stands. The
            // invalidation is written on the unit as well, because that is where one
            // candidate's judgement lives (D1, D7). A result that is already `stale` is
            // restated rather than skipped: the status is the same either way, and the
            // reason has to state the decision that stands now instead of one it
            // superseded — two decisions with no run between them, or a decision made on
            // top of a version move. Only a module that recorded no result is left alone,
            // because it holds no reason to restate and a decision makes it no more stale.
            transaction.execute(
                "UPDATE analysis_modules
                    SET last_status = ?1, last_reason = ?2, updated_at = datetime('now')
                  WHERE repository_id = ?3 AND module_id = ?4 AND last_status IS NOT NULL",
                params![
                    ModuleStatus::Stale.as_str(),
                    reason,
                    self.repository.id,
                    definition.id().as_str()
                ],
            )?;
            invalidate_module_units(&transaction, self.repository.id, definition, reason)?;
        }
        transaction.commit()?;
        Ok(ModuleChange {
            module: self.module_result(definition.id())?,
            changed,
        })
    }

    /// Record the result one module's run produced, or why it could not complete.
    ///
    /// The status is one of the five the lifecycle defines, and every status except
    /// `completed` has to state why (D1). A result is a statement about this build's
    /// analyzer, so recording it also records the version it ran under, which is what
    /// makes a later version move `stale` (D7). Refusals write nothing: no row is
    /// created, no version and no status is replaced.
    pub fn record_analysis_result(
        &mut self,
        module: &str,
        status: &str,
        reason: Option<&str>,
    ) -> Result<ModuleResult, Error> {
        let definition = module_definition(module)?;
        let status = ModuleStatus::parse(status).ok_or_else(|| Error::UnknownAnalysisStatus {
            module: module.to_owned(),
            status: status.to_owned(),
        })?;
        let reason = reason
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned);
        if !status.is_completed() && reason.is_none() {
            return Err(Error::AnalysisReasonRequired {
                module: module.to_owned(),
                status: status.as_str(),
            });
        }
        ensure_modules(&self.connection, self.repository.id)?;
        self.connection.execute(
            "UPDATE analysis_modules
                SET version = ?1, last_status = ?2, last_reason = ?3,
                    updated_at = datetime('now')
              WHERE repository_id = ?4 AND module_id = ?5",
            params![
                definition.version(),
                status.as_str(),
                reason,
                self.repository.id,
                definition.id().as_str()
            ],
        )?;
        self.module_result(definition.id())
    }

    /// The result one module reports now, from the state the registry records.
    ///
    /// This is what a run or a lifecycle change just wrote, so it reads the registry
    /// alone: whether the module's last judgement still describes its candidate's head
    /// is what [`Self::analysis`] derives for a reader, not what the write reports.
    fn module_result(&self, module: ModuleId) -> Result<ModuleResult, Error> {
        let definition = native::module(module);
        let state = recorded_modules(&self.connection, self.repository.id)?
            .remove(module.as_str())
            .unwrap_or_else(|| ModuleState::unrecorded(definition));
        Ok(native::result(definition, &state))
    }

    /// Run every native analysis module this build ships against one candidate's
    /// pinned commit, and report what each one did.
    ///
    /// Each module reports for itself: a disabled module is `skipped` and reads
    /// nothing, and a module this build has no analyzer for is `unsupported` with the
    /// reason its result already states. The secrets module scans the change's
    /// committed content and records what it found:
    ///
    /// - each hit becomes a finding through [`Self::record_finding`], so it is
    ///   `proposed`, carries `origin: native` in its detail, and appears as unverified
    ///   in the close report instead of being published (D2, W7 D4);
    /// - the module records its judgement of `security/secret_exposure` through
    ///   [`Self::record_native_coverage`], so it passes the same gate a reviewer's does:
    ///   a hit is `failed` and a clean scan `passed`, each resting on the check's own
    ///   evidence label. A hit whose finding this candidate already carries from an
    ///   earlier commit is judged again only when this scan re-found it, the finding is
    ///   still open, and its key is this module's own (the per-module predicate
    ///   [`FailedSupport::re_found_scan`] states); the module never states a failure it
    ///   cannot rest on, and says so in its reason instead;
    /// - the result — including the counts it read — is recorded with the module's
    ///   version, so the coverage unit is current rather than stale (D7).
    ///
    /// The dependencies module reads the change's manifest and lockfile deltas and
    /// consults the engine's own advisory cache ([`Self::run_dependencies`]).
    ///
    /// The rules module matches its catalog against the change's committed source and
    /// reports only the occurrences the base commit's version of the same file did not
    /// already hold, judging the check each rule maps to ([`Self::run_rules`]).
    ///
    /// The tests module associates the change's changed tests with its changed production
    /// files statically and executes nothing ([`Self::run_tests`]).
    ///
    /// The order is findings, then the result, then the judgement. A store failure
    /// part-way therefore never leaves a `completed` module with no finding behind it:
    /// the run reports the error and the module keeps the result it had.
    ///
    /// A closed candidate is refused before anything is written: closing freezes a
    /// candidate's findings for reporting, and a run is not reconciliation.
    pub fn run_analysis(&mut self, candidate: &str) -> Result<Vec<NativeAnalysisRun>, Error> {
        let stored = self
            .candidate(candidate)?
            .ok_or_else(|| Error::CandidateNotFound {
                id: candidate.to_owned(),
            })?;
        if candidate_closed(&self.connection, self.repository.id, &stored.id)? {
            return Err(Error::CandidateAlreadyClosed { id: stored.id });
        }
        let head = self.pinned_head(&stored)?;
        let mut runs = Vec::new();
        for result in self.analysis()? {
            let run = if result.enabled && native::module(result.module).has_analyzer() {
                match result.module {
                    ModuleId::Secrets => self.run_secrets(&stored, &head)?,
                    ModuleId::Dependencies => self.run_dependencies(&stored, &head)?,
                    ModuleId::Rules => self.run_rules(&stored, &head)?,
                    ModuleId::Documentation => {
                        self.run_documentation(&stored, &head, result.network)?
                    }
                    ModuleId::Tests => self.run_tests(&stored, &head)?,
                }
            } else {
                NativeAnalysisRun {
                    module: result,
                    commit: head.clone(),
                    scan: None,
                    findings: Vec::new(),
                }
            };
            runs.push(run);
        }
        Ok(runs)
    }

    /// Scan one candidate's change at `head` with the secrets module and record what it
    /// found.
    fn run_secrets(
        &mut self,
        candidate: &Candidate,
        head: &str,
    ) -> Result<NativeAnalysisRun, Error> {
        let definition = native::module(ModuleId::Secrets);
        let scan = match native::secrets::scan_change(
            self.repository.common_dir(),
            &candidate.base_commit,
            head,
        ) {
            Ok(scan) => scan,
            Err(error) => {
                // A Git failure is the one real error this module can hit: the pinned
                // commit cannot be resolved, the diff cannot be attributed, or the
                // committed blobs cannot be read. Nothing about the change is claimed.
                let module = self.record_analysis_result(
                    ModuleId::Secrets.as_str(),
                    ModuleStatus::Failed.as_str(),
                    Some(&format!("the committed-tree reader failed: {error}")),
                )?;
                return Ok(NativeAnalysisRun {
                    module,
                    commit: head.to_owned(),
                    scan: None,
                    findings: Vec::new(),
                });
            }
        };
        if scan.files().is_empty() {
            // D4: nothing of a kind the module reads, or nothing it can read as text.
            // That is a statement, not a failure, and no judgement is recorded.
            let reason = scan.unsupported_reason();
            let module = self.record_analysis_result(
                ModuleId::Secrets.as_str(),
                ModuleStatus::Unsupported.as_str(),
                Some(&reason),
            )?;
            return Ok(NativeAnalysisRun {
                module,
                commit: scan.commit().to_owned(),
                scan: Some(NativeScan {
                    files_read: 0,
                    source_files: 0,
                    config_files: 0,
                    artifact_files: 0,
                    findings: 0,
                    new_findings: 0,
                }),
                findings: Vec::new(),
            });
        }
        let mut findings = Vec::with_capacity(scan.hits().len());
        let mut new_findings = 0;
        for hit in scan.hits() {
            let key = hit.deduplication_key();
            let existing =
                finding_by_key(&self.connection, self.repository.id, &candidate.id, &key)?;
            let created = existing.is_none();
            if created {
                let title = hit.title();
                let detail = hit.detail(definition.version());
                let recorded = self.record_finding(&NewFinding {
                    candidate: &candidate.id,
                    deduplication_key: &key,
                    state: "open",
                    first_seen_commit: scan.commit(),
                    evidence_fingerprint: "",
                    title: &title,
                    detail: &detail,
                    symbols: &[],
                })?;
                // The fingerprint is the store's own, bound to the identifier it
                // minted, so a reviewer can echo it but cannot compute it.
                let fingerprint = finding_fingerprint(&recorded.id, recorded.revision, "open", &[]);
                self.connection.execute(
                    "UPDATE findings SET evidence_fingerprint = ?1 WHERE id = ?2",
                    params![fingerprint, recorded.id],
                )?;
                new_findings += 1;
            }
            findings.push(NativeFinding {
                rule: hit.rule_id().to_owned(),
                path: hit.path.clone(),
                line_start: hit.line_start,
                line_end: hit.line_end,
                identifier: hit.masked.clone(),
                severity: hit.rule.severity.to_owned(),
                confidence: hit.rule.confidence.to_owned(),
                deduplication_key: key,
                new: created,
            });
        }
        let outcome = if scan.hits().is_empty() {
            Outcome::Passed
        } else {
            Outcome::Failed
        };
        // The judgement is the module's own: its check, its outcome and the evidence its
        // record declares, so it passes the same gate a reviewer's submission does. A
        // failure states that a defect exists, so it has to rest on a finding: one of this
        // module's own that this scan re-found at the commit being judged and this candidate
        // still holds open (FailedSupport::re_found_scan states that rule exactly). The keys
        // this scan produced are what it offers as contact, so the module can never rest on a
        // finding its own scan did not find, and never on a sibling module's.
        let scan_keys: Vec<String> = scan
            .hits()
            .iter()
            .map(native::secrets::SecretHit::deduplication_key)
            .collect();
        let support = FailedSupport::re_found_scan("security/secret_exposure", &scan_keys);
        let rests_on_finding = outcome != Outcome::Failed
            || self.failure_rests_on_finding(&candidate.id, scan.commit(), support)?;
        let judgement = ModuleJudgement {
            check: "security/secret_exposure".to_owned(),
            outcome,
            evidence: vec!["assets-and-config".to_owned()],
            reason: None,
            missing: None,
        };
        let mut reason = scan.summary(new_findings);
        if !rests_on_finding {
            reason.push_str(
                "; every hit is already recorded as a finding this candidate no longer holds open, so this run judges nothing",
            );
        }
        let mut module = self.record_analysis_result(
            ModuleId::Secrets.as_str(),
            ModuleStatus::Completed.as_str(),
            Some(&reason),
        )?;
        if rests_on_finding {
            let evidence: Vec<&str> = judgement.evidence.iter().map(String::as_str).collect();
            self.record_native_coverage(
                &candidate.id,
                &judgement.check,
                scan.commit(),
                CoverageSubmission {
                    outcome: outcome.as_str(),
                    evidence: &evidence,
                    reason: None,
                    missing: None,
                    historical: false,
                },
                &scan_keys,
            )?;
            module.judgements = vec![judgement];
        }
        Ok(NativeAnalysisRun {
            module,
            commit: scan.commit().to_owned(),
            scan: Some(NativeScan {
                files_read: scan.files().len(),
                source_files: scan.count(native::secrets::SecretFileKind::Source),
                config_files: scan.count(native::secrets::SecretFileKind::Config),
                artifact_files: scan.count(native::secrets::SecretFileKind::Artifact),
                findings: scan.hits().len(),
                new_findings,
            }),
            findings,
        })
    }

    /// Read one candidate's manifest and lockfile deltas at `head` against the engine's
    /// advisory cache, and record what the dependencies module found.
    ///
    /// The statuses are the module's own (S6):
    ///
    /// - `stale` when the cache is absent or older than
    ///   [`native::dependencies::MAX_AGE_DAYS`]. The engine will not call a package clean
    ///   against a snapshot nobody refreshed, and the reason names the path or the age,
    ///   so absent coverage is visible instead of passing;
    /// - `unsupported` when the delta holds no lockfile this module reads, because a
    ///   manifest names requirements and never a resolved version (D4);
    /// - `failed` only for a real read error — the committed tree, or a cache file this
    ///   build cannot read — quoted in the reason;
    /// - `completed` otherwise, with the counts it read. A hit becomes a `proposed`
    ///   finding through the same record path the secrets module uses and the check the
    ///   module owns is judged `failed`; a clean run judges it `passed`.
    ///
    /// A cache that is absent or too old records no judgement: the check stays
    /// unreviewed, which is the statement that nobody checked it (D1). A cache it cannot
    /// read at all is a real error, so nothing about the change is claimed either.
    fn run_dependencies(
        &mut self,
        candidate: &Candidate,
        head: &str,
    ) -> Result<NativeAnalysisRun, Error> {
        let definition = native::module(ModuleId::Dependencies);
        let scan = match native::dependencies::scan_change(
            self.repository.common_dir(),
            &candidate.base_commit,
            head,
        ) {
            Ok(scan) => scan,
            Err(error) => {
                let module = self.record_analysis_result(
                    ModuleId::Dependencies.as_str(),
                    ModuleStatus::Failed.as_str(),
                    Some(&format!("the committed-tree reader failed: {error}")),
                )?;
                return Ok(NativeAnalysisRun {
                    module,
                    commit: head.to_owned(),
                    scan: None,
                    findings: Vec::new(),
                });
            }
        };
        // The files read are all configuration paths, so the shared scan shape reports
        // the same number twice and a zero in the other two.
        let scan_report = |findings: usize, new_findings: usize| NativeScan {
            files_read: scan.files().len(),
            source_files: 0,
            config_files: scan
                .files()
                .iter()
                .filter(|file| file.file.read().matches(&file.path))
                .count(),
            artifact_files: 0,
            findings,
            new_findings,
        };
        if !scan.has_lockfile() {
            // D4: no resolved version in the change, so there is nothing to check. That
            // is a statement, not a failure, and no judgement is recorded.
            let reason = scan.unsupported_reason();
            let module = self.record_analysis_result(
                ModuleId::Dependencies.as_str(),
                ModuleStatus::Unsupported.as_str(),
                Some(&reason),
            )?;
            return Ok(NativeAnalysisRun {
                module,
                commit: scan.commit().to_owned(),
                scan: Some(scan_report(0, 0)),
                findings: Vec::new(),
            });
        }
        let cache_file =
            native::dependencies::cache_path(&store_directory(self.repository.common_dir())?);
        let today = native::dependencies::utc_day_number(SystemTime::now());
        let cache = match native::dependencies::consult(&cache_file, today) {
            Ok(native::dependencies::CacheState::Fresh(cache)) => cache,
            Ok(native::dependencies::CacheState::Absent { path }) => {
                let reason = format!(
                    "the advisory cache is absent: {} was not read, so no advisory was checked and no package is claimed clean; refreshing it is a manual step (D6)",
                    path.display()
                );
                return self.stale_dependencies(scan.commit(), &scan_report(0, 0), &reason);
            }
            Ok(native::dependencies::CacheState::Aged {
                path,
                fetched_at,
                age_days,
            }) => {
                let reason = format!(
                    "the advisory cache is older than the {}-day limit: it was fetched on {fetched_at}, {age_days} day(s) ago ({}), so no advisory was checked and no package is claimed clean",
                    native::dependencies::MAX_AGE_DAYS,
                    path.display()
                );
                return self.stale_dependencies(scan.commit(), &scan_report(0, 0), &reason);
            }
            Err(failure) => {
                let module = self.record_analysis_result(
                    ModuleId::Dependencies.as_str(),
                    ModuleStatus::Failed.as_str(),
                    Some(&failure.to_string()),
                )?;
                return Ok(NativeAnalysisRun {
                    module,
                    commit: scan.commit().to_owned(),
                    scan: Some(scan_report(0, 0)),
                    findings: Vec::new(),
                });
            }
        };
        let hits = cache.hits(scan.packages());
        let mut findings = Vec::with_capacity(hits.len());
        let mut new_findings = 0;
        for hit in &hits {
            let key = hit.deduplication_key();
            let existing =
                finding_by_key(&self.connection, self.repository.id, &candidate.id, &key)?;
            let created = existing.is_none();
            if created {
                let title = hit.title();
                let detail = hit.detail(definition.version());
                let recorded = self.record_finding(&NewFinding {
                    candidate: &candidate.id,
                    deduplication_key: &key,
                    state: "open",
                    first_seen_commit: scan.commit(),
                    evidence_fingerprint: "",
                    title: &title,
                    detail: &detail,
                    symbols: &[],
                })?;
                let fingerprint = finding_fingerprint(&recorded.id, recorded.revision, "open", &[]);
                self.connection.execute(
                    "UPDATE findings SET evidence_fingerprint = ?1 WHERE id = ?2",
                    params![fingerprint, recorded.id],
                )?;
                new_findings += 1;
            }
            findings.push(NativeFinding {
                rule: hit.advisory.clone(),
                path: hit.path.clone(),
                line_start: hit.line_start,
                line_end: hit.line_end,
                identifier: hit.identifier(),
                severity: hit.severity.clone(),
                confidence: "high".to_owned(),
                deduplication_key: key,
                new: created,
            });
        }
        let outcome = if hits.is_empty() {
            Outcome::Passed
        } else {
            Outcome::Failed
        };
        // The judgement is the module's own and passes the same gate a reviewer's does.
        // A failure states that a defect exists, so it has to rest on a finding: one of this
        // module's own that this scan re-found at the commit being judged and this candidate
        // still holds open (FailedSupport::re_found_scan states that rule exactly). The keys
        // this scan produced are what it offers as contact.
        let scan_keys: Vec<String> = hits
            .iter()
            .map(native::dependencies::AdvisoryHit::deduplication_key)
            .collect();
        let support = FailedSupport::re_found_scan("security/dependency_risk", &scan_keys);
        let rests_on_finding = outcome != Outcome::Failed
            || self.failure_rests_on_finding(&candidate.id, scan.commit(), support)?;
        let judgement = ModuleJudgement {
            check: "security/dependency_risk".to_owned(),
            outcome,
            evidence: vec!["assets-and-config".to_owned()],
            reason: None,
            missing: None,
        };
        let mut reason = scan.summary(&native::dependencies::AdvisoryReport {
            fetched_at: cache.fetched_at.clone(),
            cache_entries: cache.advisories.len(),
            uninterpreted_versions: cache.uninterpreted_versions(),
            hits: hits.len(),
            new_findings,
        });
        if !rests_on_finding {
            reason.push_str(
                "; every hit is already recorded as a finding this candidate no longer holds open, so this run judges nothing",
            );
        }
        let mut module = self.record_analysis_result(
            ModuleId::Dependencies.as_str(),
            ModuleStatus::Completed.as_str(),
            Some(&reason),
        )?;
        if rests_on_finding {
            let evidence: Vec<&str> = judgement.evidence.iter().map(String::as_str).collect();
            self.record_native_coverage(
                &candidate.id,
                &judgement.check,
                scan.commit(),
                CoverageSubmission {
                    outcome: outcome.as_str(),
                    evidence: &evidence,
                    reason: None,
                    missing: None,
                    historical: false,
                },
                &scan_keys,
            )?;
            module.judgements = vec![judgement];
        }
        Ok(NativeAnalysisRun {
            module,
            commit: scan.commit().to_owned(),
            scan: Some(scan_report(hits.len(), new_findings)),
            findings,
        })
    }

    /// Scan one candidate's change at `head` with the rules module and record what it
    /// found.
    ///
    /// The statuses are the module's own (S7):
    ///
    /// - `unsupported` when the change adds or changes no source in a language the rule
    ///   set covers, with the languages it did hold named in the reason (D4), and when the
    ///   covered source it holds cannot be read at the head commit or at the base commit —
    ///   with no readable base version no occurrence can be compared.
    ///   Nothing is judged, so the checks the module owns stay unreviewed;
    /// - `failed` only for a real read error — the committed tree — quoted in the reason;
    /// - `completed` otherwise, with the counts it read.
    ///
    /// A rule match the base commit's version of the same file did not already hold —
    /// compared by occurrence, the rule and its line's normalized text, never by the
    /// presence of the rule alone — becomes a `proposed` finding through the same record
    /// path the secrets module uses, stating its rule, the one check that rule maps to, its
    /// path and line range, the fragments it matched and the baseline that made it a
    /// finding. The check that rule maps to is then judged `failed`; a check whose rules
    /// this run evaluated and which introduced no match is judged `passed`, with the
    /// pre-existing matches stated in the module's reason; a check with no rule for the
    /// languages this change holds records no judgement at all, so its coverage stays
    /// `unreviewed` instead of passing by silence (D1).
    ///
    /// Precedence decides only how many findings are written. Each check is judged from
    /// what its own rules matched *before* that precedence
    /// ([`native::rules::RuleHit::matched_checks`]), so a line two rules match fails both
    /// of their checks from the one finding, and a check's failure may rest on the same
    /// finding another check also rests on. A `passed` check after one of its own rules
    /// matched a line the baseline does not account for is the false clean this rule
    /// exists to prevent.
    ///
    /// A `failed` judgement rests on a finding exactly as the other modules' do: on one of
    /// this module's own that this scan re-found at the commit being judged and this
    /// candidate still holds open ([`FailedSupport::re_found_scan`]), offered as the keys
    /// of that check's own matches. A check whose every match is already closed is not
    /// judged, and the reason says so.
    fn run_rules(&mut self, candidate: &Candidate, head: &str) -> Result<NativeAnalysisRun, Error> {
        let definition = native::module(ModuleId::Rules);
        let scan = match native::rules::scan_change(
            self.repository.common_dir(),
            &candidate.base_commit,
            head,
        ) {
            Ok(scan) => scan,
            Err(error) => {
                // A Git failure is the one real error this module can hit: the pinned
                // commit cannot be resolved, the delta cannot be attributed, or the
                // committed blobs cannot be read. Nothing about the change is claimed.
                let module = self.record_analysis_result(
                    ModuleId::Rules.as_str(),
                    ModuleStatus::Failed.as_str(),
                    Some(&format!("the committed-tree reader failed: {error}")),
                )?;
                return Ok(NativeAnalysisRun {
                    module,
                    commit: head.to_owned(),
                    scan: None,
                    findings: Vec::new(),
                });
            }
        };
        // Every file this module reads is source, so the shared scan shape reports the
        // same number twice and a zero in the other two.
        let scan_report = |findings: usize, new_findings: usize| NativeScan {
            files_read: scan.files().len(),
            source_files: scan.files().len(),
            config_files: 0,
            artifact_files: 0,
            findings,
            new_findings,
        };
        if scan.files().is_empty() {
            // D4: no source in a covered language, so no rule read anything. That is a
            // statement, not a failure, and no judgement is recorded.
            let reason = scan.unsupported_reason();
            let module = self.record_analysis_result(
                ModuleId::Rules.as_str(),
                ModuleStatus::Unsupported.as_str(),
                Some(&reason),
            )?;
            return Ok(NativeAnalysisRun {
                module,
                commit: scan.commit().to_owned(),
                scan: Some(scan_report(0, 0)),
                findings: Vec::new(),
            });
        }
        let mut findings = Vec::with_capacity(scan.hits().len());
        let mut new_findings = 0;
        // The keys each check's own rules matched, so a `failed` judgement can only rest
        // on the hits of the check it judges. A line two rules match is one finding but
        // two checks' evidence: the contention is over the store row, never over what a
        // check found, so a passed-over rule still fails its own check.
        let mut keys_by_check: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
        for hit in scan.hits() {
            let key = hit.deduplication_key();
            for check in hit.matched_checks() {
                keys_by_check.entry(check).or_default().push(key.clone());
            }
            let existing =
                finding_by_key(&self.connection, self.repository.id, &candidate.id, &key)?;
            let created = existing.is_none();
            if created {
                let title = hit.title();
                let detail = hit.detail(definition.version(), scan.base(), scan.commit());
                let recorded = self.record_finding(&NewFinding {
                    candidate: &candidate.id,
                    deduplication_key: &key,
                    state: "open",
                    first_seen_commit: scan.commit(),
                    evidence_fingerprint: "",
                    title: &title,
                    detail: &detail,
                    symbols: &[],
                })?;
                // The fingerprint is the store's own, bound to the identifier it
                // minted, so a reviewer can echo it but cannot compute it.
                let fingerprint = finding_fingerprint(&recorded.id, recorded.revision, "open", &[]);
                self.connection.execute(
                    "UPDATE findings SET evidence_fingerprint = ?1 WHERE id = ?2",
                    params![fingerprint, recorded.id],
                )?;
                new_findings += 1;
            }
            findings.push(NativeFinding {
                rule: hit.rule_id().to_owned(),
                path: hit.path.clone(),
                line_start: hit.line_start,
                line_end: hit.line_end,
                identifier: hit.check().to_owned(),
                severity: hit.rule.severity.to_owned(),
                confidence: hit.rule.confidence.to_owned(),
                deduplication_key: key,
                new: created,
            });
        }
        // The checks this run can judge are the ones whose rule read a language this
        // change holds. A check nothing had a rule for is not judged, so it stays
        // unreviewed instead of passing by silence.
        let evaluated = scan.evaluated_checks();
        let mut judgements = Vec::with_capacity(evaluated.len());
        let mut unjudged: Vec<&'static str> = Vec::new();
        for check in evaluated.iter().copied() {
            let keys = keys_by_check.get(check).cloned().unwrap_or_default();
            let outcome = if keys.is_empty() {
                Outcome::Passed
            } else {
                Outcome::Failed
            };
            let support = FailedSupport::re_found_scan(check, &keys);
            let rests_on_finding = outcome != Outcome::Failed
                || self.failure_rests_on_finding(&candidate.id, scan.commit(), support)?;
            if !rests_on_finding {
                unjudged.push(check);
                continue;
            }
            judgements.push(ModuleJudgement {
                check: check.to_owned(),
                outcome,
                evidence: vec!["source-to-sink".to_owned()],
                reason: None,
                missing: None,
            });
        }
        let mut reason = scan.summary(new_findings);
        reason.push_str(&format!(
            "; judged {} of {} check(s)",
            judgements.len(),
            definition.checks().len()
        ));
        let no_rule: Vec<&str> = definition
            .checks()
            .iter()
            .copied()
            .filter(|check| !evaluated.contains(check))
            .collect();
        if !no_rule.is_empty() {
            reason.push_str(&format!(
                "; {} check(s) unreviewed, with no rule for the languages this change holds: {}",
                no_rule.len(),
                no_rule.join(", ")
            ));
        }
        if !unjudged.is_empty() {
            reason.push_str(&format!(
                "; {} check(s) unreviewed, because every match this run found is already recorded as a finding the candidate no longer holds open: {}",
                unjudged.len(),
                unjudged.join(", ")
            ));
        }
        let mut module = self.record_analysis_result(
            ModuleId::Rules.as_str(),
            ModuleStatus::Completed.as_str(),
            Some(&reason),
        )?;
        for judgement in &judgements {
            let keys = keys_by_check
                .get(judgement.check.as_str())
                .cloned()
                .unwrap_or_default();
            let evidence: Vec<&str> = judgement.evidence.iter().map(String::as_str).collect();
            self.record_native_coverage(
                &candidate.id,
                &judgement.check,
                scan.commit(),
                CoverageSubmission {
                    outcome: judgement.outcome.as_str(),
                    evidence: &evidence,
                    reason: None,
                    missing: None,
                    historical: false,
                },
                &keys,
            )?;
        }
        module.judgements = judgements;
        Ok(NativeAnalysisRun {
            module,
            commit: scan.commit().to_owned(),
            scan: Some(scan_report(scan.hits().len(), new_findings)),
            findings,
        })
    }

    /// Read the change's external API against the repository's own documentation at
    /// `head` and record what the documentation module found (S8, D4, D6).
    ///
    /// The statuses are the module's own:
    ///
    /// - `unsupported` when the change declares no external item this module reads — no
    ///   source in a language it reads, or source whose declarations are not external —
    ///   with the classes it read named in the reason (D4), and nothing judged;
    /// - `failed` for a real read error — the committed tree — quoted in the reason, and
    ///   for a run whose network opt-in is on, which this build cannot serve: nothing is
    ///   read over the network and no retrieval is recorded, and the reason says so (S8);
    /// - `completed` otherwise, with the counts it read and, per association, the origin,
    ///   the run's UTC instant and the version the repository declares at that commit or
    ///   the statement that no version is verifiable.
    ///
    /// An external item no local source documents becomes one `proposed` finding through
    /// the same record path the other modules use (D2), stating the item, its
    /// declaration, what was searched, the version, the instant, and that a name nothing
    /// names is not proof that the change is wrong. The check the module owns is judged
    /// `failed` when such a finding is one this run's scan re-found and this candidate
    /// still holds open ([`FailedSupport::re_found_scan`]), and `passed` otherwise. A
    /// check whose every finding is already closed is not judged, and the reason says so;
    /// with no external item at all it stays unreviewed, never passing by silence (D1).
    ///
    /// A run the [`native::documentation::MAX_DOC_FILES`] budget left documents unread
    /// mints no undocumented-item finding and records no judgement at all
    /// ([`native::documentation::DocumentationScan::documentation_left_unread`]): an item
    /// may be documented in a document the run did not read.
    fn run_documentation(
        &mut self,
        candidate: &Candidate,
        head: &str,
        network: bool,
    ) -> Result<NativeAnalysisRun, Error> {
        let definition = native::module(ModuleId::Documentation);
        if network {
            // S8's network opt-in is honoured as a decision and answered honestly: this
            // build ships no client, so nothing is requested and nothing is claimed. The
            // run reads no committed tree, records no finding and judges no check, so no
            // association, instant or snippet of a retrieval exists anywhere in the store.
            let module = self.record_analysis_result(
                ModuleId::Documentation.as_str(),
                ModuleStatus::Failed.as_str(),
                Some(native::documentation::NETWORK_ABSENT_REASON),
            )?;
            return Ok(NativeAnalysisRun {
                module,
                commit: head.to_owned(),
                scan: None,
                findings: Vec::new(),
            });
        }
        let check = definition
            .checks()
            .first()
            .copied()
            .expect("the documentation module owns one check");
        // The retrieval time is the run's own UTC instant, read from the store's clock so
        // it is the same clock every row of this store is dated by.
        let retrieved_at: String = self.connection.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now')",
            [],
            |row| row.get(0),
        )?;
        let scan = match native::documentation::scan_change(
            self.repository.common_dir(),
            &candidate.base_commit,
            head,
            &retrieved_at,
        ) {
            Ok(scan) => scan,
            Err(error) => {
                // A Git failure is the one real error this module can hit: the pinned
                // commit cannot be resolved, the delta cannot be attributed, or the
                // committed blobs cannot be read. Nothing about the change is claimed.
                let module = self.record_analysis_result(
                    ModuleId::Documentation.as_str(),
                    ModuleStatus::Failed.as_str(),
                    Some(&format!("the committed-tree reader failed: {error}")),
                )?;
                return Ok(NativeAnalysisRun {
                    module,
                    commit: head.to_owned(),
                    scan: None,
                    findings: Vec::new(),
                });
            }
        };
        // Every file this module reads for an item is source, so the shared scan shape
        // reports that number twice and a zero in the other two; the documentation files
        // it read are named in the reason instead, because the change does not carry them.
        let scan_report = |findings: usize, new_findings: usize| NativeScan {
            files_read: scan.source_files(),
            source_files: scan.source_files(),
            config_files: 0,
            artifact_files: 0,
            findings,
            new_findings,
        };
        if scan.items().is_empty() {
            // D4: nothing this module reads declares an external item. That is a
            // statement, not a failure, and no judgement is recorded.
            let reason = scan.unsupported_reason();
            let module = self.record_analysis_result(
                ModuleId::Documentation.as_str(),
                ModuleStatus::Unsupported.as_str(),
                Some(&reason),
            )?;
            return Ok(NativeAnalysisRun {
                module,
                commit: scan.commit().to_owned(),
                scan: Some(scan_report(0, 0)),
                findings: Vec::new(),
            });
        }
        if scan.documentation_left_unread() {
            // The file budget left documentation the commit carries unread, so an item no
            // read document names may still be documented in one of them: the run
            // establishes nothing about missing documentation, mints no undocumented-item
            // finding, and records no judgement. The check stays unreviewed, and the
            // reason states the cap and what it left out.
            let reason = scan.summary(0);
            let module = self.record_analysis_result(
                ModuleId::Documentation.as_str(),
                ModuleStatus::Completed.as_str(),
                Some(&reason),
            )?;
            return Ok(NativeAnalysisRun {
                module,
                commit: scan.commit().to_owned(),
                scan: Some(scan_report(0, 0)),
                findings: Vec::new(),
            });
        }
        let undocumented = scan.undocumented();
        let mut findings = Vec::with_capacity(undocumented.len());
        let mut new_findings = 0;
        let mut keys: Vec<String> = Vec::with_capacity(undocumented.len());
        for item in undocumented {
            let key = item.deduplication_key();
            keys.push(key.clone());
            let existing =
                finding_by_key(&self.connection, self.repository.id, &candidate.id, &key)?;
            let created = existing.is_none();
            if created {
                let title = item.title();
                let detail = scan.detail(item, definition.version());
                let recorded = self.record_finding(&NewFinding {
                    candidate: &candidate.id,
                    deduplication_key: &key,
                    state: "open",
                    first_seen_commit: scan.commit(),
                    evidence_fingerprint: "",
                    title: &title,
                    detail: &detail,
                    symbols: &[],
                })?;
                // The fingerprint is the store's own, bound to the identifier it minted.
                let fingerprint = finding_fingerprint(&recorded.id, recorded.revision, "open", &[]);
                self.connection.execute(
                    "UPDATE findings SET evidence_fingerprint = ?1 WHERE id = ?2",
                    params![fingerprint, recorded.id],
                )?;
                new_findings += 1;
            }
            findings.push(NativeFinding {
                rule: native::documentation::UNDOCUMENTED_RULE.to_owned(),
                path: item.path.clone(),
                line_start: item.line_start,
                line_end: item.line_end,
                identifier: item.name.clone(),
                // A name the repository does not document is a maintenance signal, not a
                // proven defect: the detail says so and the finding stays proposed.
                severity: "medium".to_owned(),
                confidence: "low".to_owned(),
                deduplication_key: key,
                new: created,
            });
        }
        let outcome = if keys.is_empty() {
            Outcome::Passed
        } else {
            Outcome::Failed
        };
        let support = FailedSupport::re_found_scan(check, &keys);
        let rests_on_finding = outcome != Outcome::Failed
            || self.failure_rests_on_finding(&candidate.id, scan.commit(), support)?;
        let mut judgements = Vec::new();
        let mut reason = scan.summary(new_findings);
        if rests_on_finding {
            judgements.push(ModuleJudgement {
                check: check.to_owned(),
                outcome,
                // The evidence the check's own row names: the structure the change
                // states, which is what a documentation judgement reads.
                evidence: vec!["structure".to_owned()],
                reason: None,
                missing: None,
            });
        } else {
            reason.push_str(
                "; every external item this run found undocumented is already recorded as a \
                 finding the candidate no longer holds open, so this run judges nothing",
            );
        }
        let mut module = self.record_analysis_result(
            ModuleId::Documentation.as_str(),
            ModuleStatus::Completed.as_str(),
            Some(&reason),
        )?;
        for judgement in &judgements {
            let evidence: Vec<&str> = judgement.evidence.iter().map(String::as_str).collect();
            self.record_native_coverage(
                &candidate.id,
                &judgement.check,
                scan.commit(),
                CoverageSubmission {
                    outcome: judgement.outcome.as_str(),
                    evidence: &evidence,
                    reason: None,
                    missing: None,
                    historical: false,
                },
                &keys,
            )?;
        }
        module.judgements = judgements;
        Ok(NativeAnalysisRun {
            module,
            commit: scan.commit().to_owned(),
            scan: Some(scan_report(findings.len(), new_findings)),
            findings,
        })
    }

    /// Read one candidate's changed tests and changed production files at `head` and record
    /// the static associations between them (S9, D6).
    ///
    /// The statuses are the module's own:
    ///
    /// - `unsupported` when the change holds no test file and no production source file
    ///   this module can read, with the classes it read and the files it could not read
    ///   named in the reason (D4), and nothing judged;
    /// - `failed` only for a real read error -- the committed tree -- quoted in the reason;
    /// - `completed` otherwise, with the counts it read and each association it
    ///   established.
    ///
    /// Nothing is executed and no test result is read: a static association says nothing
    /// about whether a test ran or passed, and the module's reason and every finding state
    /// that in the module's own words (S9).
    ///
    /// A gap becomes one `proposed` finding through the same record path the other modules
    /// use (D2): a changed production file whose declarations no changed test names and
    /// which no changed test sits beside, and a changed test associated with a production
    /// file the change deletes. The check the module owns is judged `failed` when such a
    /// finding is one this run's scan re-found and this candidate still holds open
    /// ([`FailedSupport::re_found_scan`]), and `passed` only when the run read every
    /// changed production file it covers and found no gap. A run that could not read one of
    /// them, and a change with no production file at all, records no judgement and states
    /// why: a pass there would claim an association it did not establish (D1).
    fn run_tests(&mut self, candidate: &Candidate, head: &str) -> Result<NativeAnalysisRun, Error> {
        let definition = native::module(ModuleId::Tests);
        let check = definition
            .checks()
            .first()
            .copied()
            .expect("the tests module owns one check");
        let scan = match native::tests::scan_change(
            self.repository.common_dir(),
            &candidate.base_commit,
            head,
        ) {
            Ok(scan) => scan,
            Err(error) => {
                // A Git failure is the one real error this module can hit: the pinned
                // commit cannot be resolved, the delta cannot be attributed, or the
                // committed blobs cannot be read. Nothing about the change is claimed.
                let module = self.record_analysis_result(
                    ModuleId::Tests.as_str(),
                    ModuleStatus::Failed.as_str(),
                    Some(&format!("the committed-tree reader failed: {error}")),
                )?;
                return Ok(NativeAnalysisRun {
                    module,
                    commit: head.to_owned(),
                    scan: None,
                    findings: Vec::new(),
                });
            }
        };
        // Every file this module reads is source, so the shared scan shape reports the same
        // number twice and a zero in the other two. The number is distinct paths: a file that
        // carries its own test module is read in both roles and counted once.
        let files_read = scan.files_read();
        let scan_report = |findings: usize, new_findings: usize| NativeScan {
            files_read,
            source_files: files_read,
            config_files: 0,
            artifact_files: 0,
            findings,
            new_findings,
        };
        if scan.reads_nothing() {
            // D4: no test file and no production source file this build can read. That is
            // a statement, not a failure, and no judgement is recorded.
            let reason = scan.unsupported_reason();
            let module = self.record_analysis_result(
                ModuleId::Tests.as_str(),
                ModuleStatus::Unsupported.as_str(),
                Some(&reason),
            )?;
            return Ok(NativeAnalysisRun {
                module,
                commit: scan.commit().to_owned(),
                scan: Some(scan_report(0, 0)),
                findings: Vec::new(),
            });
        }
        let mut findings = Vec::new();
        let mut new_findings = 0;
        let mut keys: Vec<String> = Vec::with_capacity(scan.gaps().len() + scan.deleted().len());
        for gap in scan.gaps() {
            let key = gap.deduplication_key();
            keys.push(key.clone());
            let existing =
                finding_by_key(&self.connection, self.repository.id, &candidate.id, &key)?;
            let created = existing.is_none();
            if created {
                let title = gap.title();
                let detail = gap.detail(definition.version(), &scan.searched_statement(&gap.path));
                let recorded = self.record_finding(&NewFinding {
                    candidate: &candidate.id,
                    deduplication_key: &key,
                    state: "open",
                    first_seen_commit: scan.commit(),
                    evidence_fingerprint: "",
                    title: &title,
                    detail: &detail,
                    symbols: &[],
                })?;
                // The fingerprint is the store's own, bound to the identifier it minted.
                let fingerprint = finding_fingerprint(&recorded.id, recorded.revision, "open", &[]);
                self.connection.execute(
                    "UPDATE findings SET evidence_fingerprint = ?1 WHERE id = ?2",
                    params![fingerprint, recorded.id],
                )?;
                new_findings += 1;
            }
            let (line_start, line_end) = gap.line_range();
            findings.push(NativeFinding {
                rule: native::tests::GAP_RULE.to_owned(),
                path: gap.path.clone(),
                line_start,
                line_end,
                identifier: gap.identifier(),
                // A gap is a statement about what the change holds, not a proven defect:
                // the detail says so and the finding stays proposed.
                severity: "medium".to_owned(),
                confidence: "low".to_owned(),
                deduplication_key: key,
                new: created,
            });
        }
        for deleted in scan.deleted() {
            let key = deleted.deduplication_key();
            keys.push(key.clone());
            let existing =
                finding_by_key(&self.connection, self.repository.id, &candidate.id, &key)?;
            let created = existing.is_none();
            if created {
                let title = deleted.title();
                let detail = deleted.detail(definition.version());
                let recorded = self.record_finding(&NewFinding {
                    candidate: &candidate.id,
                    deduplication_key: &key,
                    state: "open",
                    first_seen_commit: scan.commit(),
                    evidence_fingerprint: "",
                    title: &title,
                    detail: &detail,
                    symbols: &[],
                })?;
                let fingerprint = finding_fingerprint(&recorded.id, recorded.revision, "open", &[]);
                self.connection.execute(
                    "UPDATE findings SET evidence_fingerprint = ?1 WHERE id = ?2",
                    params![fingerprint, recorded.id],
                )?;
                new_findings += 1;
            }
            findings.push(NativeFinding {
                rule: native::tests::DELETED_RULE.to_owned(),
                path: deleted.path.clone(),
                line_start: deleted.line_start,
                line_end: deleted.line_end,
                identifier: if deleted.names.is_empty() {
                    deleted.test.clone()
                } else {
                    deleted.names.join(", ")
                },
                severity: "medium".to_owned(),
                confidence: "low".to_owned(),
                deduplication_key: key,
                new: created,
            });
        }
        let outcome = if keys.is_empty() {
            Outcome::Passed
        } else {
            Outcome::Failed
        };
        let support = FailedSupport::re_found_scan(check, &keys);
        let rests_on_finding = outcome != Outcome::Failed
            || self.failure_rests_on_finding(&candidate.id, scan.commit(), support)?;
        let mut judgements = Vec::new();
        let mut reason = scan.summary(new_findings);
        if !rests_on_finding {
            reason.push_str(
                "; every association this run reported is already recorded as a finding the \
                 candidate no longer holds open, so this run judges nothing",
            );
        } else if outcome == Outcome::Passed && !scan.pass_establishable() {
            // A pass states that no gap exists, so it needs a complete read of the change's
            // production code. A run that could not read one of them judges nothing and
            // says what stopped it (D1).
            reason.push_str(&format!(
                "; this run judges nothing, because {}",
                scan.pass_blocker()
            ));
        } else {
            reason.push_str(&format!("; judged the `{check}` check"));
            judgements.push(ModuleJudgement {
                check: check.to_owned(),
                outcome,
                // The evidence the check's own row names: the intended versus observed
                // behaviour the association is read against.
                evidence: vec!["intended-vs-observed".to_owned()],
                reason: None,
                missing: None,
            });
        }
        let mut module = self.record_analysis_result(
            ModuleId::Tests.as_str(),
            ModuleStatus::Completed.as_str(),
            Some(&reason),
        )?;
        for judgement in &judgements {
            let evidence: Vec<&str> = judgement.evidence.iter().map(String::as_str).collect();
            self.record_native_coverage(
                &candidate.id,
                &judgement.check,
                scan.commit(),
                CoverageSubmission {
                    outcome: judgement.outcome.as_str(),
                    evidence: &evidence,
                    reason: None,
                    missing: None,
                    historical: false,
                },
                &keys,
            )?;
        }
        module.judgements = judgements;
        Ok(NativeAnalysisRun {
            module,
            commit: scan.commit().to_owned(),
            scan: Some(scan_report(findings.len(), new_findings)),
            findings,
        })
    }

    /// Record that the dependencies module is `stale` for the reason given, and claim
    /// nothing about the change.
    ///
    /// A stale module invalidates the judgements it made earlier, exactly as a catalog
    /// change does (D7): a rescanned candidate whose cache has gone absent or too old
    /// must not keep reporting the dependency check clean from a judgement this engine
    /// can no longer reproduce. A later run judges the check again, which is what clears
    /// the marker.
    fn stale_dependencies(
        &mut self,
        commit: &str,
        report: &NativeScan,
        reason: &str,
    ) -> Result<NativeAnalysisRun, Error> {
        let module = self.record_analysis_result(
            ModuleId::Dependencies.as_str(),
            ModuleStatus::Stale.as_str(),
            Some(reason),
        )?;
        invalidate_module_units(
            &self.connection,
            self.repository.id,
            native::module(ModuleId::Dependencies),
            reason,
        )?;
        Ok(NativeAnalysisRun {
            module,
            commit: commit.to_owned(),
            scan: Some(*report),
            findings: Vec::new(),
        })
    }

    /// The commit the candidate's branch is pinned at now, resolved to an immutable
    /// id.
    fn pinned_head(&self, candidate: &Candidate) -> Result<String, Error> {
        pinned_head(self.repository.common_dir(), candidate)
    }

    /// Refuse a submission that cannot become coverage, and report what it stated.
    ///
    /// This reads the store and the commits and writes nothing, so every refusal it
    /// reports leaves no unit, history row or evidence row behind. The checks run in
    /// submission order — the fields the outcome cannot omit first, then each
    /// evidence id — so the reason a reader sees is the first thing that made the
    /// submission unusable rather than an arbitrary one.
    #[allow(clippy::too_many_arguments)]
    fn coverage_gate(
        &self,
        record: &reviewgraph_core::catalog::CheckRecord,
        candidate: &Candidate,
        commit: &str,
        outcome: Outcome,
        submission: &CoverageSubmission<'_>,
        surface: &ChangeSurface,
        support: FailedSupport<'_>,
    ) -> Result<(Option<String>, Option<String>), Error> {
        let refuse = |reason: String| Error::CoverageRefused {
            check: record.id.to_owned(),
            reason,
        };
        let stated = |text: Option<&str>| {
            text.map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let reason = stated(submission.reason);
        let missing = stated(submission.missing);
        match outcome {
            Outcome::Passed if submission.evidence.is_empty() => {
                return Err(refuse(COVERAGE_MISSING_EVIDENCE_REASON.to_owned()));
            }
            Outcome::Failed
                if !self.failure_rests_on_finding(&candidate.id, commit, support)? =>
            {
                return Err(refuse(COVERAGE_MISSING_FINDING_REASON.to_owned()));
            }
            Outcome::NotApplicable if reason.is_none() => {
                return Err(refuse(COVERAGE_MISSING_REASON_REASON.to_owned()));
            }
            Outcome::Inconclusive if missing.is_none() => {
                return Err(refuse(COVERAGE_MISSING_GAP_REASON.to_owned()));
            }
            _ => {}
        }
        let evidence = EvidenceScope {
            connection: &self.connection,
            repository_id: self.repository.id,
            repo: self.repository.common_dir(),
            candidate: &candidate.id,
            commit,
            surface,
            record: Some(record),
        };
        for evidence_id in submission.evidence {
            if let Some(reason) = evidence.refusal(evidence_id)? {
                return Err(refuse(reason));
            }
        }
        // A pass or a failure is a claim the check's row governs, so it names every
        // requirement that row states. `not_applicable` and `inconclusive` claim no
        // result: they say the check does not apply or that something is missing, and
        // requiring the whole set there would demand evidence for a judgement they do
        // not make.
        if matches!(outcome, Outcome::Passed | Outcome::Failed) {
            if let Some(reason) = evidence.requirements_refusal(submission.evidence) {
                return Err(refuse(reason));
            }
        }
        Ok((reason, missing))
    }

    /// Whether this candidate has a finding first seen at `commit`.
    fn candidate_has_finding(&self, candidate: &str, commit: &str) -> Result<bool, Error> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM findings
                             WHERE repository_id = ?1 AND candidate_id = ?2
                               AND first_seen_commit = ?3)",
            params![self.repository.id, candidate, commit],
            |row| row.get::<_, bool>(0),
        )?)
    }

    /// Whether one candidate holds, open, a native finding keyed `deduplication_key` that
    /// this module's scan produced, whose first-seen commit is at or before `commit`.
    ///
    /// The key is unique within one candidate, and the candidate is named here as well as
    /// the repository, so another candidate's finding is never presence for this one.
    fn re_found_open_finding(
        &self,
        candidate: &str,
        commit: &str,
        module: ModuleId,
        deduplication_key: &str,
    ) -> Result<bool, Error> {
        // Attribution first, and mechanically: a native analyzer mints its key with its own
        // module in it, so the row itself says which module's scan produced it. Another
        // module's hit, and a finding no analyzer recorded, are never this module's
        // presence.
        if native::module_of_finding_key(deduplication_key) != Some(module) {
            return Ok(false);
        }
        let first_seen: Option<String> = self
            .connection
            .query_row(
                "SELECT first_seen_commit FROM findings
                  WHERE repository_id = ?1 AND candidate_id = ?2
                    AND deduplication_key = ?3 AND state = 'open'",
                params![self.repository.id, candidate, deduplication_key],
                |row| row.get(0),
            )
            .optional()?;
        let Some(first_seen) = first_seen else {
            return Ok(false);
        };
        if first_seen == commit {
            return Ok(true);
        }
        // At or before the judged commit: a finding first seen later is about another
        // revision, and a commit this repository cannot resolve is no contact, so neither
        // supports this judgement.
        Ok(matches!(
            is_ancestor(self.repository.common_dir(), &first_seen, commit),
            Ok(true)
        ))
    }

    /// Whether a `failed` outcome has a finding behind it, under the [`FailedSupport`] the
    /// caller states.
    ///
    /// This is the one place both the gate and a module's own pre-run check ask the
    /// question, so a module never records a judgement the gate would refuse, and the
    /// reviewer's rule never widens.
    ///
    /// A reviewer's failure is unchanged: any finding of this candidate first seen at the
    /// judged commit.
    ///
    /// A native module's failure holds only when one of the keys its own scan produced at
    /// the judged commit is an open finding of this candidate that the key attributes to
    /// that same module and that was first seen at or before the judged commit. The
    /// shortcut above is deliberately not taken on this path: a finding first seen at the
    /// judged commit is presence only if this module's scan produced it, which is what
    /// keeps one module from resting a judgement on — or clearing its own invalidated
    /// judgement with — a sibling module's hit.
    fn failure_rests_on_finding(
        &self,
        candidate: &str,
        commit: &str,
        support: FailedSupport<'_>,
    ) -> Result<bool, Error> {
        let FailedSupport::ReFoundScan { module, keys } = support else {
            return self.candidate_has_finding(candidate, commit);
        };
        let Some(module) = module else {
            return Ok(false);
        };
        for key in keys {
            if self.re_found_open_finding(candidate, commit, module, key)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Mark a job failed, releasing its lease and recording why.
    ///
    /// Repeating the failure reports the already recorded reason instead of
    /// rewriting it; a job whose result is already accepted cannot be failed.
    pub fn fail_job(
        &mut self,
        id: &str,
        token: &str,
        reason: Option<&str>,
    ) -> Result<FailedJob, Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let job = select_job(&transaction, repository_id, id)?
            .ok_or_else(|| Error::JobNotFound { id: id.to_owned() })?;
        if job.state == "finished" {
            return Err(Error::JobAlreadyFinished { id: id.to_owned() });
        }
        let claimant: Option<Option<String>> = transaction
            .query_row("SELECT lease_token FROM jobs WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        if claimant.flatten().as_deref() != Some(token) {
            return Err(Error::JobLeaseExpired { id: id.to_owned() });
        }
        if job.state == "failed" {
            transaction.commit()?;
            return Ok(FailedJob {
                job,
                duplicate: true,
            });
        }
        let failed = record_failure(&transaction, repository_id, id, reason)?;
        transaction.commit()?;
        Ok(FailedJob {
            job: failed,
            duplicate: false,
        })
    }

    /// Delete stored graph revisions written before `cutoff` that no candidate
    /// references, with the definitions, resolved calls and unresolved call sites
    /// they own, and report what was removed.
    ///
    /// A revision referenced by any candidate row, open or closed, is never
    /// removed: candidate history stays queryable. Selection and deletion are one
    /// immediate transaction, so a failure removes nothing and a second collection
    /// at the same cutoff removes nothing more.
    pub fn collect_graph_revisions(&mut self, cutoff: SystemTime) -> Result<Retention, Error> {
        let cutoff = cutoff_text(&self.connection, cutoff)?;
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let selected = collectable(&transaction, repository_id, &cutoff)?;
        for &(graph_revision_id, _, _, _) in &selected {
            for table in ["definitions", "resolved_calls", "unresolved_call_sites"] {
                transaction.execute(
                    &format!("DELETE FROM {table} WHERE graph_revision_id = ?1"),
                    [graph_revision_id],
                )?;
            }
            transaction.execute(
                "DELETE FROM graph_revisions WHERE id = ?1",
                [graph_revision_id],
            )?;
        }
        transaction.commit()?;
        Ok(retention(&cutoff, &selected))
    }

    /// What [`Database::collect_graph_revisions`] would remove at `cutoff`,
    /// without removing anything.
    pub fn collectable_graph_revisions(&self, cutoff: SystemTime) -> Result<Retention, Error> {
        let cutoff = cutoff_text(&self.connection, cutoff)?;
        let selected = collectable(&self.connection, self.repository.id, &cutoff)?;
        Ok(retention(&cutoff, &selected))
    }

    /// What collection would remove, without writing anything to the store.
    ///
    /// Reading a WAL database creates `-wal` and `-shm` sidecars next to it, so
    /// even a read-only handle makes a dry run change the store directory. The
    /// preview therefore reads a private copy: the store keeps its bytes and its
    /// files. A copy can miss frames still in a WAL, so a preview may report
    /// less than a real run would remove, never more.
    pub fn preview_retention(repo: &Path, cutoff: SystemTime) -> Result<RetentionPreview, Error> {
        let path = git::common_dir(repo)?
            .join(STORE_DIRECTORY)
            .join(DATABASE_FILE);
        if !path.exists() {
            return Ok(RetentionPreview::NoStore);
        }
        let common_dir = git::common_dir(repo)?;
        let key = common_dir.to_str().ok_or_else(|| Error::NonUtf8Path {
            path: common_dir.clone(),
        })?;

        let scratch = std::env::temp_dir().join(format!(
            "reviewgraph-preview-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        ));
        fs::create_dir_all(&scratch)?;
        let copy = scratch.join(DATABASE_FILE);
        fs::copy(&path, &copy)?;
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
            if sidecar.exists() {
                let _ = fs::copy(&sidecar, format!("{}{suffix}", copy.display()));
            }
        }

        let preview = (|| -> Result<RetentionPreview, Error> {
            let connection =
                Connection::open_with_flags(&copy, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let version: i64 =
                connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if version != i64::from(SCHEMA_VERSION) {
                return Ok(RetentionPreview::Outdated { version });
            }
            let repository_id: Option<i64> = connection
                .query_row(
                    "SELECT id FROM repositories WHERE common_dir = ?1",
                    [key],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(repository_id) = repository_id else {
                return Ok(RetentionPreview::NoStore);
            };
            let cutoff = cutoff_text(&connection, cutoff)?;
            let selected = collectable(&connection, repository_id, &cutoff)?;
            Ok(RetentionPreview::Store(retention(&cutoff, &selected)))
        })();
        let _ = fs::remove_dir_all(&scratch);
        preview
    }

    /// The stored graph revision id of `commit` for this repository.
    fn stored_graph_revision(&self, commit: &str) -> Result<i64, Error> {
        stored_revision(&self.connection, self.repository.id, commit)
    }
}

/// How many rows of `table` belong to one stored graph revision.
///
/// `table` is always a table name literal from this module.
fn row_count(connection: &Connection, table: &str, graph_revision_id: i64) -> Result<u64, Error> {
    let count: i64 = connection.query_row(
        &format!("SELECT count(*) FROM {table} WHERE graph_revision_id = ?1"),
        [graph_revision_id],
        |row| row.get(0),
    )?;
    Ok(count as u64)
}

/// The stored graph revision id of `commit` in this repository.
fn stored_revision(
    connection: &Connection,
    repository_id: i64,
    commit: &str,
) -> Result<i64, Error> {
    connection
        .query_row(
            "SELECT id FROM graph_revisions WHERE repository_id = ?1 AND commit_sha = ?2",
            params![repository_id, commit],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::GraphRevisionNotFound {
            commit: commit.to_owned(),
        })
}

/// How many definitions of `name` in `file` can answer a scope query.
///
/// This is the single definition of the target rule for the stored graph: the
/// module namespace symbol never counts, every other kind does, exactly as
/// [`reviewgraph_core::is_query_target_kind`] decides for the in-memory graph.
fn target_matches(
    connection: &Connection,
    graph_revision_id: i64,
    file: &str,
    name: &str,
) -> Result<usize, Error> {
    let mut statement = connection.prepare(
        "SELECT kind FROM definitions
          WHERE graph_revision_id = ?1 AND file = ?2 AND name = ?3",
    )?;
    let kinds = statement.query_map(params![graph_revision_id, file, name], |row| {
        row.get::<_, String>(0)
    })?;
    let mut matches = 0;
    for kind in kinds {
        if is_query_target_kind(&kind?) {
            matches += 1;
        }
    }
    Ok(matches)
}

/// The resolved direct callers of one persisted definition.
///
/// Only call edges that pass the shared resolved-confidence gate are callers, so
/// this query and [`reviewgraph_core::StructuralGraph::direct_callers`] agree on
/// what a caller is.
fn resolved_callers(
    connection: &Connection,
    graph_revision_id: i64,
    file: &str,
    name: &str,
) -> Result<Vec<Caller>, Error> {
    let mut statement = connection.prepare(
        "SELECT caller_file, caller_name, caller_line, confidence
           FROM resolved_calls
          WHERE graph_revision_id = ?1 AND callee_file = ?2 AND callee_name = ?3",
    )?;
    let rows = statement.query_map(params![graph_revision_id, file, name], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, u32>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut callers = BTreeSet::new();
    for row in rows {
        let (caller_file, caller_name, caller_line, confidence) = row?;
        if !is_resolved_tier(&confidence) {
            continue;
        }
        callers.insert(Caller {
            file: caller_file,
            symbol: caller_name,
            line: caller_line,
        });
    }
    Ok(callers.into_iter().collect())
}

/// The job `id`, refused unless its live lease is held by `token`.
///
/// This is the gate both reviewer tools pass first, so a caller that does not
/// hold the job learns nothing and writes nothing.
fn leased(
    connection: &Connection,
    repository_id: i64,
    id: &str,
    token: &str,
) -> Result<Job, Error> {
    let job = select_job(connection, repository_id, id)?
        .ok_or_else(|| Error::JobNotFound { id: id.to_owned() })?;
    let held: Option<bool> = connection
        .query_row(
            "SELECT lease_token = ?2
                    AND lease_expires_at IS NOT NULL
                    AND lease_expires_at > datetime('now')
               FROM jobs WHERE id = ?1",
            params![id, token],
            |row| row.get(0),
        )
        .optional()?;
    if held != Some(true) {
        return Err(Error::JobLeaseExpired { id: id.to_owned() });
    }
    if job.state == "finished" || job.state == "failed" {
        return Err(Error::JobAlreadyFinished { id: id.to_owned() });
    }
    Ok(job)
}

/// The job `id` when its role is reviewer-class and this token holds it.
fn reviewer_job(
    connection: &Connection,
    repository_id: i64,
    id: &str,
    token: &str,
) -> Result<Job, Error> {
    let job = leased(connection, repository_id, id, token)?;
    if reviewgraph_core::reconcile::reviewer_role(&job.kind).is_none() {
        return Err(Error::JobNotReviewer {
            id: job.id.clone(),
            kind: job.kind.clone(),
        });
    }
    Ok(job)
}

/// Refuse a job whose stored commit is not a full commit id.
///
/// A job is judged at the commit it was submitted for. A symbolic ref stored by
/// an older build would be resolved against whatever it points at now, so the
/// answer would drift between two queries; the tools refuse it instead of
/// resolving it. A SHA-1 repository writes 40 hex digits and a SHA-256 repository
/// 64, so both lengths are pinned ids and anything else is not.
fn pinned_commit(job: &Job) -> Result<(), Error> {
    let commit = job.commit.as_str();
    let pinned =
        matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit());
    if pinned {
        return Ok(());
    }
    Err(Error::JobCommitNotPinned {
        id: job.id.clone(),
        commit: job.commit.clone(),
    })
}

/// The canonical payload stored for one claim attempt, when it recorded one.
fn stored_analysis_payload(
    connection: &Connection,
    job_id: &str,
    attempt: i64,
) -> Result<Option<String>, Error> {
    Ok(connection
        .query_row(
            "SELECT payload FROM analyses WHERE job_id = ?1 AND attempt = ?2",
            params![job_id, attempt],
            |row| row.get(0),
        )
        .optional()?)
}

/// One claim attempt's recorded analysis, as the store persisted it.
fn select_analysis(
    connection: &Connection,
    repository_id: i64,
    job_id: &str,
    attempt: i64,
) -> Result<RecordedAnalysis, Error> {
    connection
        .query_row(
            "SELECT commit_sha, generation, recorded_at
               FROM analyses WHERE repository_id = ?1 AND job_id = ?2 AND attempt = ?3",
            params![repository_id, job_id, attempt],
            |row| {
                Ok(RecordedAnalysis {
                    job_id: job_id.to_owned(),
                    commit: row.get(0)?,
                    attempt,
                    generation: row.get(1)?,
                    recorded_at: row.get(2)?,
                    duplicate: false,
                })
            },
        )
        .optional()?
        .ok_or_else(|| Error::AnalysisNotRecorded {
            id: job_id.to_owned(),
        })
}

/// Insert one finding row and its symbol scopes, returning the stored row.
///
/// This is the one insert path for a finding: the finding slice's own entry point
/// and the `create` operation of a reconciliation both write it, so the row's
/// shape, its scope positions and its deduplication key cannot drift apart. The
/// verification status is a parameter because the two callers differ here: a
/// reconciliation stages what it proposes as `pending` for its verify job, while
/// the finding slice records a finding nobody has challenged yet as `proposed`.
fn insert_finding(
    connection: &Connection,
    repository_id: i64,
    finding: &NewFinding<'_>,
    symbols: &[SymbolRow],
    verification: VerificationStatus,
) -> Result<Finding, Error> {
    let id = mint_uuid(connection)?;
    connection.execute(
        "INSERT INTO findings
            (id, repository_id, candidate_id, deduplication_key, state,
             first_seen_commit, evidence_fingerprint, title, detail, verification_status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            id,
            repository_id,
            finding.candidate,
            finding.deduplication_key,
            finding.state,
            finding.first_seen_commit,
            finding.evidence_fingerprint,
            finding.title,
            finding.detail,
            verification.as_str(),
        ],
    )?;
    for (position, row) in symbols.iter().enumerate() {
        connection.execute(
            "INSERT INTO finding_symbols
                (finding_id, position, symbol_id, seen_commit, origin, seen_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                position as i64,
                row.symbol,
                row.seen_commit,
                row.origin,
                row.seen_hash
            ],
        )?;
    }
    select_finding(connection, &id)?.ok_or_else(|| Error::FindingNotFound { id })
}

/// Whether this claim attempt successfully read its related history.
///
/// The moment is recorded on the claim's own analysis row, so the gate belongs to
/// the attempt that read, not to the job: a replacement claimant must read for
/// itself before it may reconcile.
fn history_read(connection: &Connection, job_id: &str, attempt: i64) -> Result<bool, Error> {
    let related_at: Option<Option<String>> = connection
        .query_row(
            "SELECT related_at FROM analyses WHERE job_id = ?1 AND attempt = ?2",
            params![job_id, attempt],
            |row| row.get(0),
        )
        .optional()?;
    Ok(matches!(related_at, Some(Some(_))))
}

/// The canonical payload stored for one claim attempt's reconciliation.
fn stored_reconciliation_payload(
    connection: &Connection,
    job_id: &str,
    attempt: i64,
) -> Result<Option<String>, Error> {
    Ok(connection
        .query_row(
            "SELECT payload FROM reconciliations WHERE job_id = ?1 AND attempt = ?2",
            params![job_id, attempt],
            |row| row.get(0),
        )
        .optional()?)
}

/// One claim attempt's reconciliation, with every transition it recorded.
fn select_reconciliation(
    connection: &Connection,
    repository_id: i64,
    job_id: &str,
    attempt: i64,
) -> Result<Reconciliation, Error> {
    let (commit, generation, recorded_at) = connection.query_row(
        "SELECT commit_sha, generation, recorded_at FROM reconciliations
          WHERE repository_id = ?1 AND job_id = ?2 AND attempt = ?3",
        params![repository_id, job_id, attempt],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let transitions = select_attempt_transitions(connection, job_id, attempt)?;
    let applied = transitions
        .iter()
        .filter(|transition| transition.applied)
        .count() as u64;
    let stale = transitions
        .iter()
        .filter(|transition| {
            !transition.applied && transition.rejection_reason.as_deref() == Some(STALE_REASON)
        })
        .count() as u64;
    Ok(Reconciliation {
        job_id: job_id.to_owned(),
        commit,
        attempt,
        generation,
        recorded_at,
        duplicate: false,
        refused: transitions.len() as u64 - applied - stale,
        applied,
        stale,
        transitions,
    })
}

/// The finding `identifier` names, by its own id or by its deduplication key.
///
/// `candidate` narrows a deduplication key to one candidate, because that key is
/// per candidate: a key two candidates both use names the given candidate's own
/// finding. An explicit identifier always answers as itself, so a claim that names
/// another candidate's finding by id still finds it and can be refused for it.
fn finding_identifier(
    connection: &Connection,
    repository_id: i64,
    candidate: Option<&str>,
    identifier: &str,
) -> Result<Option<String>, Error> {
    Ok(connection
        .query_row(
            "SELECT id FROM findings
              WHERE repository_id = ?1 AND (id = ?2 OR deduplication_key = ?2)
                AND (?3 IS NULL OR candidate_id = ?3 OR id = ?2)
              ORDER BY id = ?2 DESC, rowid
              LIMIT 1",
            params![repository_id, identifier, candidate],
            |row| row.get(0),
        )
        .optional()?)
}

/// The operations of one claim attempt, in submission order.
fn select_attempt_transitions(
    connection: &Connection,
    job_id: &str,
    attempt: i64,
) -> Result<Vec<Transition>, Error> {
    let mut statement = connection.prepare(&format!(
        "{TRANSITION_SELECT} WHERE job_id = ?1 AND claim_attempt = ?2 ORDER BY id"
    ))?;
    let rows = statement.query_map(params![job_id, attempt], transition_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The reconciliation history of one finding, oldest first.
fn select_finding_transitions(
    connection: &Connection,
    finding_id: &str,
) -> Result<Vec<Transition>, Error> {
    let mut statement = connection.prepare(&format!(
        "{TRANSITION_SELECT} WHERE finding_id = ?1 ORDER BY id"
    ))?;
    let rows = statement.query_map([finding_id], transition_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The columns every transition read selects, in [`transition_row`]'s order.
const TRANSITION_SELECT: &str = "SELECT id, job_id, finding_id, operation, claim_attempt,
        from_state, to_state, applied, rejection_reason, duplicate_finding_id, evidence,
        reason, commit_sha, fingerprint_seen, fingerprint_current, recorded_at
   FROM finding_transitions";

/// One transition row as the store reports it.
fn transition_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Transition> {
    let rejection_reason: Option<String> = row.get(8)?;
    Ok(Transition {
        id: row.get(0)?,
        job_id: row.get(1)?,
        finding_id: row.get(2)?,
        operation: row.get(3)?,
        attempt: row.get(4)?,
        from_state: row.get(5)?,
        to_state: row.get(6)?,
        applied: row.get(7)?,
        duplicate_of: rejection_reason
            .as_deref()
            .and_then(duplicate_of)
            .map(str::to_owned),
        rejection_reason,
        duplicate_finding_id: row.get(9)?,
        evidence: row.get(10)?,
        reason: row.get(11)?,
        commit: row.get(12)?,
        fingerprint_seen: row.get(13)?,
        fingerprint_current: row.get(14)?,
        recorded_at: row.get(15)?,
    })
}

/// One transition about to be recorded, with every column it writes.
struct NewTransition {
    finding_id: Option<String>,
    job_id: String,
    attempt: i64,
    operation: String,
    from_state: Option<String>,
    to_state: Option<String>,
    applied: bool,
    rejection_reason: Option<String>,
    evidence: String,
    reason: Option<String>,
    commit: String,
    fingerprint_seen: Option<String>,
    fingerprint_current: Option<String>,
}

/// Record one transition, applied or not.
///
/// Every proposal takes this path, so a refusal and a stale result are as durable
/// as the change that took effect and no proposal is ever silently dropped.
fn record_transition(connection: &Connection, transition: &NewTransition) -> Result<(), Error> {
    connection.execute(
        "INSERT INTO finding_transitions
            (finding_id, job_id, claim_attempt, operation, from_state, to_state,
             applied, rejection_reason, evidence, reason, commit_sha,
             fingerprint_seen, fingerprint_current, recorded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, datetime('now'))",
        params![
            transition.finding_id,
            transition.job_id,
            transition.attempt,
            transition.operation,
            transition.from_state,
            transition.to_state,
            transition.applied,
            transition.rejection_reason,
            transition.evidence,
            transition.reason,
            transition.commit,
            transition.fingerprint_seen,
            transition.fingerprint_current,
        ],
    )?;
    Ok(())
}

/// Mark the transition just recorded as refusing a `create` against a finding the
/// claim was shown.
///
/// The id is the provenance finalization reads. A refusal against a key the claim
/// was not shown leaves the column NULL and never reaches this function, so the
/// key text can never be mistaken for a foreign finding id.
fn mark_duplicate_finding(connection: &Connection, finding_id: &str) -> Result<(), Error> {
    connection.execute(
        "UPDATE finding_transitions SET duplicate_finding_id = ?1 WHERE id = ?2",
        params![finding_id, connection.last_insert_rowid()],
    )?;
    Ok(())
}

/// The evidence attached to one finding, in attachment order.
fn attached_evidence(connection: &Connection, finding_id: &str) -> Result<Vec<String>, Error> {
    let mut statement = connection
        .prepare("SELECT evidence_id FROM finding_evidence WHERE finding_id = ?1 ORDER BY rowid")?;
    let rows = statement.query_map([finding_id], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Attach evidence to one finding, keeping the identifiers already there.
fn attach_evidence(
    connection: &Connection,
    finding_id: &str,
    evidence: &[String],
) -> Result<(), Error> {
    for evidence_id in evidence {
        connection.execute(
            "INSERT INTO finding_evidence (finding_id, evidence_id) VALUES (?1, ?2)
             ON CONFLICT (finding_id, evidence_id) DO NOTHING",
            params![finding_id, evidence_id],
        )?;
    }
    Ok(())
}

/// The evidence of one proposal as canonical JSON text, the form the transition
/// row keeps it in.
fn evidence_json(evidence: &[String]) -> String {
    Document::Array(evidence.iter().map(|id| Document::Text(id)).collect()).canonical_json()
}

/// One scope row a finding records: what it is, where it was seen, and how.
///
/// `origin` separates the finding's own code from what an enrichment added, because
/// only the finding's own code decides a state change. `seen_hash` is the git object
/// hash of the scope's committed span at `seen_commit`, so two readings of the same
/// symbol compare as code rather than as a commit.
struct SymbolRow {
    symbol: String,
    seen_commit: String,
    seen_hash: Option<String>,
    origin: &'static str,
}

/// The two origins a scope row can have.
const SYMBOL_PRIMARY: &str = "primary";
const SYMBOL_ENRICHED: &str = "enriched";

/// One scope row as the store read it back.
struct SymbolScope {
    symbol: String,
    seen_commit: String,
    seen_hash: Option<String>,
    origin: String,
}

/// The finding `identifier` names, preferring the given candidate's own.
///
/// A deduplication key belongs to one candidate, so this candidate's finding
/// answers first. Only when this candidate has no finding under that key does
/// another candidate's answer, which the caller refuses as another candidate's
/// instead of reporting the finding as unknown.
fn find_finding(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
    identifier: &str,
) -> Result<Option<Finding>, Error> {
    let found = match finding_identifier(connection, repository_id, Some(candidate_id), identifier)?
    {
        Some(id) => Some(id),
        None => finding_identifier(connection, repository_id, None, identifier)?,
    };
    match found {
        Some(id) => select_finding(connection, &id),
        None => Ok(None),
    }
}

/// The finding this claim was shown whose deduplication key is `key`.
///
/// The snapshot is what the reviewer read, so it is also what a `create` may
/// deduplicate against: a key in it names the finding the reviewer already saw.
fn shown_duplicate(
    connection: &Connection,
    shown: &BTreeMap<String, String>,
    key: &str,
) -> Result<Option<Finding>, Error> {
    for id in shown.keys() {
        let Some(finding) = select_finding(connection, id)? else {
            continue;
        };
        if finding.deduplication_key == key {
            return Ok(Some(finding));
        }
    }
    Ok(None)
}

/// The finding of one candidate that a deduplication key names.
fn finding_by_key(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
    deduplication_key: &str,
) -> Result<Option<Finding>, Error> {
    let id: Option<String> = connection
        .query_row(
            "SELECT id FROM findings
              WHERE repository_id = ?1 AND candidate_id = ?2 AND deduplication_key = ?3",
            params![repository_id, candidate_id, deduplication_key],
            |row| row.get(0),
        )
        .optional()?;
    match id {
        Some(id) => select_finding(connection, &id),
        None => Ok(None),
    }
}

/// Whether a reviewer stated no reason at all.
fn reason_missing(reason: Option<&str>) -> bool {
    reason.is_none_or(|text| text.trim().is_empty())
}

/// The snapshot one claim attempt was shown, as finding id to fingerprint.
///
/// The rows are written by the related read itself, so this is what the reviewer
/// was sent rather than what the store would select now.
fn shown_snapshot(
    connection: &Connection,
    job_id: &str,
    attempt: i64,
) -> Result<BTreeMap<String, String>, Error> {
    let mut statement = connection.prepare(
        "SELECT finding_id, fingerprint FROM related_shown
          WHERE job_id = ?1 AND claim_attempt = ?2 ORDER BY position",
    )?;
    let rows = statement.query_map(params![job_id, attempt], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<BTreeMap<_, _>>>()?)
}

/// Record one refused reviewer call as a protocol violation.
fn record_violation(
    connection: &Connection,
    repository_id: i64,
    job_id: &str,
    reason: &str,
) -> Result<(), Error> {
    connection.execute(
        "INSERT INTO protocol_violations
            (repository_id, job_id, tool, reason, recorded_at)
         VALUES (?1, ?2, ?3, ?4, datetime('now'))",
        params![repository_id, job_id, SUBMIT_TOOL, reason],
    )?;
    Ok(())
}

/// The top-level field of `payload` that disagrees with the claim, if one does.
///
/// FR-20 has the daemon derive the job and commit, so a caller that repeats them
/// must repeat them exactly; a disagreement means the submission is about some
/// other job, which is refused instead of being applied to this one.
fn submission_mismatch(payload: &Document<'_>, job: &Job) -> Option<(&'static str, String)> {
    let Document::Object(fields) = payload else {
        return None;
    };
    for (name, expected) in [("job_id", job.id.as_str()), ("commit", job.commit.as_str())] {
        let value = fields
            .iter()
            .find(|(field, _)| *field == name)
            .map(|(_, value)| value);
        if let Some(Document::Text(value)) = value
            && *value != expected
        {
            return Some((name, (*value).to_owned()));
        }
    }
    None
}

/// The identifier one submission names twice, if it names one twice.
///
/// The contract already refuses two operations that spell one identifier the same
/// way; this resolves the targets so a `finding` written once as the key and once
/// as the identifier is refused as the same finding. A target that names nothing is
/// left to its own per-operation refusal.
fn duplicate_operation(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
    operations: &[Operation],
) -> Result<Option<String>, Error> {
    let mut seen: Vec<String> = Vec::new();
    for operation in operations {
        let identifier = match operation.kind {
            // The contract already refuses two creates for one deduplication key,
            // which is the only way two create targets can be the same.
            OperationKind::Create => continue,
            _ => match find_finding(
                connection,
                repository_id,
                candidate_id,
                operation.finding.as_deref().unwrap_or_default(),
            )? {
                Some(finding) => finding.id,
                None => continue,
            },
        };
        if seen.contains(&identifier) {
            return Ok(Some(identifier));
        }
        seen.push(identifier);
    }
    Ok(None)
}

/// The refusal one proposal's evidence earns, if any.
///
/// FR-27's evidence grammar is stated once in
/// [`reviewgraph_core::reconcile::commit_reference`]: a commit reference is
/// resolved through Git and must be the job's pinned commit, `<pinned>:<path>`
/// names a path at that commit, and anything else is an opaque identifier that is
/// accepted only beside a non-empty reason. `resolve` and `reopen` additionally
/// need at least one identifier that binds to the pinned commit, because a
/// correction or a return has to be read at the commit it is claimed at.
/// Why one evidence list cannot stand as a citation of this claim, if it cannot.
///
/// Evidence never decides a state change: it is required, stored and reported, and
/// the finding's own code decides. What is still checked is that a citation points
/// somewhere real — at the pinned commit, and inside the finding it is cited for.
/// An opaque identifier is accepted only beside a reason, because nothing about it
/// can be checked at all, and it never counts as the citation a closure needs.
///
/// A `create` does not use this grammar: its caller holds every identifier to
/// [`EvidenceScope`] instead, which requires the evidence to touch the reviewed change
/// at the pinned revision. That rule checks touch, not sufficiency.
fn evidence_check(
    repo: &Path,
    evidence: &[String],
    reason: Option<&str>,
    commit: &str,
    scopes: &[SymbolScope],
    kind: OperationKind,
) -> Result<EvidenceCheck, Error> {
    let mut check = EvidenceCheck::default();
    for evidence_id in evidence {
        // The shape decides first and exhaustively: an id with a colon is a
        // commit-path citation, an id that is only hex digits is a commit citation,
        // and anything else is opaque engine text. None of the first two may fall
        // back to "an identifier beside a reason", which is how a citation that
        // names nothing used to be accepted.
        let (sha, path) = match commit_path_shape(evidence_id) {
            Some((sha, path)) => (sha, Some(path)),
            None if commit_reference(evidence_id) => (evidence_id.as_str(), None),
            None => {
                if reason_missing(reason) {
                    check.refusal.get_or_insert(MISSING_REASON_REASON);
                }
                continue;
            }
        };
        if !bound_to_pin(repo, sha, commit)? {
            check.refusal.get_or_insert(EVIDENCE_NOT_AT_COMMIT_REASON);
            continue;
        }
        let Some(path) = path else {
            continue;
        };
        // The form says "this code, at this commit", so the rest has to be a plain
        // repository-relative path naming a regular file the pin's tree carries.
        // An empty path, a directory, a gitlink and a symlink name no such file; a
        // symlink is a link target and is never followed to pretend it is one.
        if !plain_path(path) {
            check.refusal.get_or_insert(EVIDENCE_PATH_NOT_FOUND_REASON);
            continue;
        }
        let entry = commit_entry(repo, commit, path).map_err(Error::CommittedTree)?;
        let scope = scopes
            .iter()
            .find(|scope| scope_file(&scope.symbol) == Some(path));
        if entry.is_some_and(|entry| entry.path == path && entry.is_regular_file()) {
            // A citation is about the finding it is attached to, so the file it names
            // is one of the finding's own scopes — not merely a file the pin has.
            match scope {
                Some(_) => check.cited = true,
                None => {
                    check.refusal.get_or_insert(EVIDENCE_NOT_IN_SCOPE_REASON);
                }
            }
            continue;
        }
        // An absence at the pin is the claim an `obsolete` makes, so it may cite the
        // file that held its scope before it disappeared: the path has to be one of
        // the finding's own scopes and a regular file at the commit that scope was
        // seen at, and the pin has to carry nothing there at all.
        if let Some(scope) = scope.filter(|_| kind == OperationKind::Obsolete) {
            let seen =
                commit_entry(repo, &scope.seen_commit, path).map_err(Error::CommittedTree)?;
            if seen.is_some_and(|seen| seen.path == path && seen.is_regular_file()) {
                check.cited = true;
                continue;
            }
        }
        check.refusal.get_or_insert(EVIDENCE_PATH_NOT_FOUND_REASON);
    }
    Ok(check)
}

/// Whether one hex evidence id names exactly the pinned commit, unambiguously.
///
/// A full-length id is compared with the pin directly, in either case. An
/// abbreviation is resolved as an object prefix and must name exactly one object,
/// and that object must be the pin: a prefix that also matches a blob, a tree or
/// another commit is ambiguous in the repository and names no single object, however
/// many of its matches happen to be commits.
fn bound_to_pin(repo: &Path, sha: &str, commit: &str) -> Result<bool, Error> {
    if commit_reference(sha) && sha.len() >= commit.len() && sha.eq_ignore_ascii_case(commit) {
        return Ok(true);
    }
    let named = objects(repo, sha).map_err(Error::CommittedTree)?;
    Ok(named.len() == 1 && named[0] == commit)
}

/// What one evidence list says about a claim.
#[derive(Debug, Default)]
struct EvidenceCheck {
    /// The first refusal an evidence id earned, in submission order.
    refusal: Option<&'static str>,
    /// Whether one id is a commit-path citation of this finding at the pinned commit.
    cited: bool,
}

/// The separator an `enrich` puts between the detail a finding already has and
/// the detail it adds.
const DETAIL_SEPARATOR: &str = "\n\n";

/// Refuse every proposal of a closed candidate, recording each as a transition.
///
/// The finding set is deliberately untouched: a closed candidate's finalization
/// reads the same state on every close. Only the refusal rows are written, so the
/// job's own history still shows what the claim proposed and why it could not land.
fn refuse_closed_candidate(
    connection: &Connection,
    job: &Job,
    attempt: i64,
    operations: &[Operation],
) -> Result<Reconciliation, Error> {
    let mut transitions = Vec::new();
    for operation in operations {
        record_transition(
            connection,
            &NewTransition {
                finding_id: None,
                job_id: job.id.clone(),
                attempt,
                operation: operation.kind.name().to_owned(),
                from_state: None,
                to_state: None,
                applied: false,
                rejection_reason: Some(CANDIDATE_CLOSED_REASON.to_owned()),
                evidence: evidence_json(&operation.evidence_ids),
                reason: operation.reason.clone(),
                commit: job.commit.clone(),
                fingerprint_seen: operation.fingerprint.clone(),
                fingerprint_current: None,
            },
        )?;
        if let Some(transition) = select_transition(connection, connection.last_insert_rowid())? {
            transitions.push(transition);
        }
    }
    let recorded_at = match transitions.first() {
        Some(transition) => transition.recorded_at.clone(),
        None => connection.query_row("SELECT datetime('now')", [], |row| row.get(0))?,
    };
    Ok(Reconciliation {
        job_id: job.id.clone(),
        commit: job.commit.clone(),
        attempt,
        generation: job.generation,
        recorded_at,
        duplicate: false,
        refused: operations.len() as u64,
        applied: 0,
        stale: 0,
        transitions,
    })
}

/// The claim one proposal is validated for.
struct ProposalContext<'a> {
    /// Repository the pinned commit is read from.
    repo: &'a Path,
    /// Repository row the store writes under.
    repository_id: i64,
    /// The job the claim holds.
    job: &'a Job,
    /// The claim attempt that proposes.
    attempt: i64,
    /// The candidate generation that is current now.
    current_generation: i64,
    /// The snapshot this attempt was shown, finding id to fingerprint.
    shown: &'a BTreeMap<String, String>,
    /// The reviewed change between the candidate's base and the job's commit, read
    /// only when a `create` needs it: a finding's evidence has to touch it.
    surface: Option<&'a ChangeSurface>,
    /// How many findings one verify job may be handed (FR-23 S7).
    verification_batch_limit: usize,
}

/// Validate and apply one proposal, recording the transition either way.
///
/// Every refusal returns `Ok`: a proposal that does not hold is data the caller
/// reads, not a failure of the submission. Only a database failure is an error,
/// and that aborts the whole transaction so no partial reconciliation remains.
fn apply_operation(
    connection: &Connection,
    context: &ProposalContext<'_>,
    operation: &Operation,
) -> Result<(), Error> {
    let repo = context.repo;
    let repository_id = context.repository_id;
    let job = context.job;
    let attempt = context.attempt;
    let shown = context.shown;
    let evidence_text = evidence_json(&operation.evidence_ids);
    let stale = job.generation < context.current_generation;
    let record = |finding_id: Option<String>,
                  from_state: Option<String>,
                  to_state: Option<String>,
                  applied: bool,
                  rejection_reason: Option<String>,
                  fingerprint_current: Option<String>| {
        record_transition(
            connection,
            &NewTransition {
                finding_id,
                job_id: job.id.clone(),
                attempt,
                operation: operation.kind.name().to_owned(),
                from_state,
                to_state,
                applied,
                rejection_reason,
                evidence: evidence_text.clone(),
                reason: operation.reason.clone(),
                commit: job.commit.clone(),
                fingerprint_seen: operation.fingerprint.clone(),
                fingerprint_current,
            },
        )
    };
    // One refusal of an existing finding: it keeps its state, keeps its
    // fingerprint, and records the state it was proposed for beside the reason.
    let refuse = |finding: &Finding, rejection: &str| {
        record(
            Some(finding.id.clone()),
            Some(finding.state.clone()),
            Some(
                operation_state(operation.kind)
                    .unwrap_or(finding.state.as_str())
                    .to_owned(),
            ),
            false,
            Some(rejection.to_owned()),
            Some(finding.evidence_fingerprint.clone()),
        )
    };

    if operation.kind == OperationKind::Create {
        // The contract refuses a `create` that does not state the finding it
        // proposes, so a validated operation always carries it.
        let proposed = operation
            .create
            .clone()
            .expect("a validated `create` states the finding it proposes");
        if stale {
            return record(
                None,
                None,
                Some("open".to_owned()),
                false,
                Some(STALE_REASON.to_owned()),
                None,
            );
        }
        // A key this claim was shown names a finding it already knows, of this
        // candidate or another, so creating it again is the same finding said twice.
        // Because the reviewer was shown it, the refusal may name its id: that id is
        // what the reviewer already holds, and the finalization needs it to cite a
        // finding recorded in another candidate.
        if let Some(existing) = shown_duplicate(connection, shown, &proposed.deduplication_key)? {
            record(
                None,
                None,
                Some("open".to_owned()),
                false,
                Some(format!("{DUPLICATE_OF_PREFIX}{}", existing.id)),
                None,
            )?;
            // The refusal names the finding this claim was shown, so the store also
            // records that finding as the duplicate's provenance. A refusal against a
            // key below never sets it, even when the key text looks like an id.
            mark_duplicate_finding(connection, &existing.id)?;
            return Ok(());
        }
        // This candidate's own finding is the same finding said twice even when its
        // scope kept it out of this claim's read, and the key is unique per
        // candidate, so the store reports it instead of writing a second. The reviewer
        // was not shown it, so the refusal names only the key the proposal wrote: an
        // id, a state, a fingerprint or a symbol it never read would be a leak.
        if finding_by_key(
            connection,
            repository_id,
            &job.candidate_id,
            &proposed.deduplication_key,
        )?
        .is_some()
        {
            return record(
                None,
                None,
                Some("open".to_owned()),
                false,
                Some(format!(
                    "{DUPLICATE_OF_PREFIX}{}",
                    proposed.deduplication_key
                )),
                None,
            );
        }
        if operation.evidence_ids.is_empty() {
            return record(
                None,
                None,
                Some("open".to_owned()),
                false,
                Some(MISSING_EVIDENCE_REASON.to_owned()),
                None,
            );
        }
        let scope = proposed.scope.clone();
        // A create proposes a finding rather than closing one, so it needs no citation
        // of the pin. Its evidence is held to the same one rule the coverage gate
        // applies: it has to touch the reviewed change at the pinned revision. A
        // finding resting on an opaque label or an unrelated file is a style
        // preference with a citation on it, and FR-28 S3 forbids that. The finding's
        // own check is what may declare a label.
        let candidate = select_candidate(connection, repository_id, &job.candidate_id)?
            .ok_or_else(|| Error::CandidateNotFound {
                id: job.candidate_id.clone(),
            })?;
        // The submission reads the reviewed change once for all its creates; a caller
        // that reached a create without it still gets the same rule, not a skip.
        let computed;
        let surface = match context.surface {
            Some(surface) => surface,
            None => {
                computed = change_surface(repo, &candidate.base_commit, &job.commit)?;
                &computed
            }
        };
        let evidence_scope = EvidenceScope {
            connection,
            repository_id,
            repo,
            candidate: &candidate.id,
            commit: &job.commit,
            surface,
            record: catalog::get(&proposed.check_id),
        };
        for evidence_id in &operation.evidence_ids {
            if let Some(rejection) = evidence_scope.refusal(evidence_id)? {
                return record(
                    None,
                    None,
                    Some("open".to_owned()),
                    false,
                    Some(rejection),
                    None,
                );
            }
        }
        // A new finding is a claim about the check's own defect, so it rests on every
        // piece of evidence the check's row asks for: a finding that admits callers and
        // dynamic dispatch were never checked is not the check's finding.
        let cited: Vec<&str> = operation.evidence_ids.iter().map(String::as_str).collect();
        if let Some(rejection) = evidence_scope.requirements_refusal(&cited) {
            return record(
                None,
                None,
                Some("open".to_owned()),
                false,
                Some(rejection),
                None,
            );
        }
        // A create names the symbol its finding lives in, so the pinned commit has
        // to define it: a finding scoped to a symbol that never existed describes
        // code nobody could have read.
        if !missing_symbols(repo, &job.commit, std::slice::from_ref(&scope))
            .map_err(Error::CommittedTree)?
            .is_empty()
        {
            return record(
                None,
                None,
                Some("open".to_owned()),
                false,
                Some(SYMBOL_NOT_FOUND_REASON.to_owned()),
                None,
            );
        }
        let symbols = seen_symbols(repo, &job.commit, &[scope.as_str()], SYMBOL_PRIMARY);
        let created = insert_finding(
            connection,
            repository_id,
            &NewFinding {
                candidate: &job.candidate_id,
                deduplication_key: &proposed.deduplication_key,
                state: "open",
                first_seen_commit: &job.commit,
                evidence_fingerprint: &evidence_fingerprint_placeholder(),
                title: &proposed.title,
                detail: &proposed.detail,
                symbols: &[scope.as_str()],
            },
            &symbols,
            // A proposed finding is staged for the independent challenge: nobody
            // has judged it yet, so it is `pending`, not `proposed`.
            VerificationStatus::Pending,
        )?;
        attach_evidence(connection, &created.id, &operation.evidence_ids)?;
        // The value is the store's own state, never a formula a reviewer could
        // evaluate: it hashes the identifier the store minted.
        let chain = attached_evidence(connection, &created.id)?;
        let fingerprint = finding_fingerprint(&created.id, created.revision, "open", &chain);
        connection.execute(
            "UPDATE findings SET evidence_fingerprint = ?1 WHERE id = ?2",
            params![fingerprint, created.id],
        )?;
        // The hand-over is written beside the finding, in this same transaction,
        // so a verify job never exists without what it was handed and a finding is
        // never published before a verifier judged it.
        let handed =
            select_finding(connection, &created.id)?.ok_or_else(|| Error::FindingNotFound {
                id: created.id.clone(),
            })?;
        hand_over_verification(
            connection,
            repository_id,
            job,
            &handed,
            context.verification_batch_limit,
        )?;
        return record(
            Some(created.id),
            None,
            Some("open".to_owned()),
            true,
            None,
            Some(fingerprint),
        );
    }

    // Every other operation names a finding of this repository, and only one the
    // related read of this claim sent: history the engine did not send is not a
    // target, and naming it is the protocol breach FR-27 records.
    let identifier = operation.finding.as_deref().unwrap_or_default();
    // A refusal for history the claim was not shown names only what the proposal
    // itself said: the identifier the reviewer wrote. The store's own state about
    // that finding — its identifier, its state, its fingerprint — is what the claim
    // was never given, so handing it back in the refusal would be the leak the
    // refusal exists to avoid.
    let unshown_refusal = |reason: &str| {
        record(
            None,
            None,
            None,
            false,
            Some(format!("{reason}:{identifier}")),
            None,
        )
    };
    let Some(finding) = find_finding(connection, repository_id, &job.candidate_id, identifier)?
    else {
        // An identifier that names no finding is answered exactly as one this claim
        // was not shown: the two refusals are one string, so a reviewer cannot use
        // a proposal to learn whether a finding exists.
        record_violation(connection, repository_id, &job.id, FINDING_NOT_SHOWN_REASON)?;
        return unshown_refusal(FINDING_NOT_SHOWN_REASON);
    };
    let Some(shown_fingerprint) = shown.get(&finding.id) else {
        record_violation(connection, repository_id, &job.id, FINDING_NOT_SHOWN_REASON)?;
        return unshown_refusal(FINDING_NOT_SHOWN_REASON);
    };
    // The proposal describes the finding the claim was shown. A value shown for
    // another finding, or invented, is a breach; a value that no longer matches it
    // is a delayed result kept as history. Both come before any judgement of which
    // candidate the finding belongs to, so a refusal never reports newer state than
    // the claim was given.
    let seen = operation.fingerprint.as_deref().unwrap_or_default();
    if seen != shown_fingerprint {
        record_violation(
            connection,
            repository_id,
            &job.id,
            FINGERPRINT_NOT_SHOWN_REASON,
        )?;
        return unshown_refusal(FINGERPRINT_NOT_SHOWN_REASON);
    }
    if stale || finding.evidence_fingerprint != *shown_fingerprint {
        return record(
            Some(finding.id.clone()),
            Some(finding.state.clone()),
            Some(
                operation_state(operation.kind)
                    .unwrap_or(finding.state.as_str())
                    .to_owned(),
            ),
            false,
            Some(STALE_REASON.to_owned()),
            // The fingerprint the finding holds now, beside the one the proposal
            // echoed: their difference is what the history reports as staleness.
            Some(finding.evidence_fingerprint.clone()),
        );
    }
    // Only now, with the finding proven to be the one this claim was shown and the
    // fingerprint still the one it proposed, does another candidate's ownership
    // decide the outcome. The finding is read-only context: bringing one candidate's
    // finding into this one is W10's promotion, not this claim's reconciliation.
    if finding.candidate_id != job.candidate_id {
        return refuse(&finding, FINDING_OTHER_CANDIDATE_REASON);
    }

    let attached = attached_evidence(connection, &finding.id)?;
    let new_evidence: Vec<String> = operation
        .evidence_ids
        .iter()
        .filter(|id| !attached.contains(id))
        .cloned()
        .collect();
    let rejection = match operation.kind {
        // `retain` states that the condition is still present in the current code.
        // That is the reviewer's reading of the change, which this store cannot
        // re-derive from the row it holds, so it is applied as stated.
        OperationKind::Retain => None,
        OperationKind::Enrich if operation.evidence_ids.is_empty() => Some(MISSING_EVIDENCE_REASON),
        OperationKind::Enrich if new_evidence.len() != operation.evidence_ids.len() => {
            Some(EVIDENCE_ALREADY_ATTACHED_REASON)
        }
        OperationKind::Enrich => None,
        OperationKind::Resolve | OperationKind::Obsolete if operation.evidence_ids.is_empty() => {
            Some(MISSING_EVIDENCE_REASON)
        }
        OperationKind::Resolve | OperationKind::Obsolete
            if reason_missing(operation.reason.as_deref()) =>
        {
            Some(MISSING_REASON_REASON)
        }
        OperationKind::Resolve | OperationKind::Obsolete => None,
        OperationKind::Reopen if !matches!(finding.state.as_str(), "resolved" | "obsolete") => {
            Some(INVALID_STATE_REASON)
        }
        OperationKind::Reopen if operation.evidence_ids.is_empty() => Some(MISSING_EVIDENCE_REASON),
        OperationKind::Reopen => None,
        OperationKind::Inconclusive if reason_missing(operation.reason.as_deref()) => {
            Some(MISSING_REASON_REASON)
        }
        OperationKind::Inconclusive => None,
        OperationKind::Create => None,
    };
    if let Some(rejection) = rejection {
        return refuse(&finding, rejection);
    }
    let evidence = evidence_check(
        repo,
        &operation.evidence_ids,
        operation.reason.as_deref(),
        &job.commit,
        &symbol_scopes(connection, &finding.id)?,
        operation.kind,
    )?;
    if let Some(rejection) = evidence.refusal {
        return refuse(&finding, rejection);
    }
    // Closing a finding needs evidence the engine can check: `resolve` and `obsolete`
    // are closures, so an opaque identifier — however well reasoned — may accompany a
    // citation but never stand as the only one.
    if matches!(
        operation.kind,
        OperationKind::Resolve | OperationKind::Obsolete
    ) && !evidence.cited
    {
        return refuse(&finding, EVIDENCE_NOT_VERIFIABLE_REASON);
    }
    // What an enrichment adds is a scope the pinned commit defines. Otherwise the
    // finding would carry a symbol that never existed, and a later claim could
    // report it as disappeared.
    if operation.kind == OperationKind::Enrich && !operation.enrichment.symbols.is_empty() {
        let absent = missing_symbols(repo, &job.commit, &operation.enrichment.symbols)
            .map_err(Error::CommittedTree)?;
        if !absent.is_empty() {
            return refuse(&finding, SYMBOL_NOT_FOUND_REASON);
        }
    }
    // A state change is decided by the finding's own committed code, never by the
    // evidence a reviewer attaches. What this shows is a necessary condition;
    // whether the change is the right one is FR-23's independent challenge (W7).
    if let Some(rejection) = code_refusal(connection, repo, &job.commit, &finding, operation.kind)?
    {
        return refuse(&finding, rejection);
    }

    attach_evidence(connection, &finding.id, &new_evidence)?;
    let to_state = operation_state(operation.kind)
        .unwrap_or(finding.state.as_str())
        .to_owned();
    let mut detail = finding.detail.clone();
    if operation.kind == OperationKind::Enrich {
        for addition in [
            operation.enrichment.detail.as_deref(),
            operation.enrichment.impact.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            detail = format!("{detail}{DETAIL_SEPARATOR}{addition}");
        }
        let rows = seen_symbols(
            repo,
            &job.commit,
            &operation
                .enrichment
                .symbols
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            SYMBOL_ENRICHED,
        );
        append_symbols(connection, &finding.id, &rows)?;
    }
    // Every applied transition grows the revision, so the recomputed fingerprint
    // moves even when the state and the evidence did not: two proposals echoing
    // one value cannot both land.
    let revision = finding.revision + 1;
    let chain = attached_evidence(connection, &finding.id)?;
    let fingerprint = finding_fingerprint(&finding.id, revision, &to_state, &chain);
    connection.execute(
        "UPDATE findings
            SET state = ?1, evidence_fingerprint = ?2, revision = ?3, detail = ?4
          WHERE id = ?5",
        params![to_state, fingerprint, revision, detail, finding.id],
    )?;
    // New evidence is the one thing that re-opens a decided hypothesis, and D9 allows
    // it once per hypothesis: an enrichment that cites evidence the finding did not
    // hold returns a `pending`, `inconclusive` or `rejected` finding to `pending` and
    // hands it to a verify job again. The hand-over `create` wrote is the first
    // challenge, so one further target is the whole bound.
    let mut exhausted = false;
    if operation.kind == OperationKind::Enrich
        && !new_evidence.is_empty()
        && matches!(
            finding.verification_status,
            VerificationStatus::Pending
                | VerificationStatus::Inconclusive
                | VerificationStatus::Rejected
        )
    {
        if verification_target_count(connection, &finding.id)? >= RECHALLENGE_TARGET_LIMIT {
            exhausted = true;
        } else {
            let current =
                select_finding(connection, &finding.id)?.ok_or_else(|| Error::FindingNotFound {
                    id: finding.id.clone(),
                })?;
            rechallenge_verification(
                connection,
                repository_id,
                job,
                &current,
                context.verification_batch_limit,
            )?;
        }
    }
    if exhausted {
        // The enrichment applies — its evidence is kept and its revision moves — and
        // the transition's reason carries the store's answer that no third challenge
        // was opened. Refusing the proposal instead would drop evidence a reviewer
        // really did gather, which is not what the bound is about; the proposal's own
        // reason stays in the stored reconciliation payload.
        return record_transition(
            connection,
            &NewTransition {
                finding_id: Some(finding.id.clone()),
                job_id: job.id.clone(),
                attempt,
                operation: operation.kind.name().to_owned(),
                from_state: Some(finding.state.clone()),
                to_state: Some(to_state),
                applied: true,
                rejection_reason: None,
                evidence: evidence_text.clone(),
                reason: Some(RECHALLENGE_EXHAUSTED_REASON.to_owned()),
                commit: job.commit.clone(),
                fingerprint_seen: operation.fingerprint.clone(),
                fingerprint_current: Some(finding.evidence_fingerprint.clone()),
            },
        );
    }
    record(
        Some(finding.id.clone()),
        Some(finding.state.clone()),
        Some(to_state),
        true,
        None,
        Some(finding.evidence_fingerprint),
    )
}

/// Why the finding's own committed code refuses a state change, if it does.
///
/// A `resolve`, `obsolete` or `reopen` is decided here and nowhere else. The
/// finding's PRIMARY scopes carry the git hash of the committed span they were seen
/// with, and the pinned commit's spans are what those hashes are compared with, so
/// the question is always "is the code this finding is about different at this
/// pin?", never "does the citation look plausible?". An enriched scope takes no
/// part, in either direction: what a reviewer noted as context is not the code the
/// finding is about.
///
/// Every answer below is a refusal unless the finding's own code says otherwise, and
/// none of them claims the change is right. Sufficiency — that the changed code is
/// the correct fix — is FR-23's independent challenge (W7); this is a necessary
/// condition only.
fn code_refusal(
    connection: &Connection,
    repo: &Path,
    pin: &str,
    finding: &Finding,
    kind: OperationKind,
) -> Result<Option<&'static str>, Error> {
    if !matches!(
        kind,
        OperationKind::Resolve | OperationKind::Obsolete | OperationKind::Reopen
    ) {
        return Ok(None);
    }
    let scopes = symbol_scopes(connection, &finding.id)?;
    let primaries: Vec<&SymbolScope> = scopes
        .iter()
        .filter(|scope| scope.origin == SYMBOL_PRIMARY)
        .collect();
    match kind {
        OperationKind::Resolve => {
            // A scope whose committed span was never read carries no baseline, and
            // nothing can be said about its code either way.
            if !primaries.iter().any(|scope| scope.seen_hash.is_some()) {
                return Ok(Some(NO_BASELINE_REASON));
            }
            let pinned = symbol_sources(repo, pin).map_err(Error::CommittedTree)?;
            let mut changed = false;
            let mut present = false;
            let mut unbaselined = false;
            for scope in &primaries {
                let Some(text) = pinned.get(&scope.symbol) else {
                    continue;
                };
                present = true;
                match &scope.seen_hash {
                    Some(seen) => {
                        if source_hash(repo, text).map_err(Error::CommittedTree)? != *seen {
                            changed = true;
                        }
                    }
                    None => unbaselined = true,
                }
            }
            Ok(if changed {
                None
            } else if !present {
                Some(RESOLVE_TARGET_GONE_REASON)
            } else if unbaselined {
                Some(NO_BASELINE_REASON)
            } else {
                Some(CODE_UNCHANGED_REASON)
            })
        }
        OperationKind::Obsolete => {
            // Every primary symbol has to be gone from the pin, and its code has to
            // be gone with it: a span that merely moved is a rename.
            if primaries.is_empty() {
                return Ok(Some(OBSOLESCENCE_NOT_EVIDENT_REASON));
            }
            if primaries.iter().any(|scope| scope.seen_hash.is_none()) {
                return Ok(Some(NO_BASELINE_REASON));
            }
            let pinned = symbol_sources(repo, pin).map_err(Error::CommittedTree)?;
            if primaries
                .iter()
                .any(|scope| pinned.contains_key(&scope.symbol))
            {
                return Ok(Some(OBSOLESCENCE_NOT_EVIDENT_REASON));
            }
            // One read per distinct seeing commit, and one hash per scope: the
            // symbol's own committed text is compared with what the pin defines, so a
            // span that reappears under another name is not a disappearance.
            let mut seen_sources: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
            for scope in &primaries {
                let seen = scope.seen_hash.clone().unwrap_or_default();
                if !seen_sources.contains_key(&scope.seen_commit) {
                    let Ok(sources) = symbol_sources(repo, &scope.seen_commit) else {
                        // A seeing commit Git cannot read proves no disappearance.
                        return Ok(Some(OBSOLESCENCE_NOT_EVIDENT_REASON));
                    };
                    seen_sources.insert(scope.seen_commit.clone(), sources);
                }
                let Some(text) = seen_sources
                    .get(&scope.seen_commit)
                    .and_then(|sources| sources.get(&scope.symbol))
                else {
                    return Ok(Some(OBSOLESCENCE_NOT_EVIDENT_REASON));
                };
                if source_hash(repo, text).map_err(Error::CommittedTree)? != seen {
                    // The stored hash is not the hash of that commit's span, so the
                    // row records no baseline this store can stand behind.
                    return Ok(Some(NO_BASELINE_REASON));
                }
                if !matches!(is_ancestor(repo, &scope.seen_commit, pin), Ok(true)) {
                    return Ok(Some(OBSOLESCENCE_NOT_EVIDENT_REASON));
                }
                if pinned.values().any(|other| other == text) {
                    return Ok(Some(OBSOLESCENCE_NOT_EVIDENT_REASON));
                }
            }
            Ok(None)
        }
        OperationKind::Reopen => {
            // The original condition is back only when a primary span hashes to the
            // value it was seen with, so a finding with no baseline at all is
            // unknown rather than unchanged.
            if !primaries.iter().any(|scope| scope.seen_hash.is_some()) {
                return Ok(Some(NO_BASELINE_REASON));
            }
            let pinned = symbol_sources(repo, pin).map_err(Error::CommittedTree)?;
            for scope in &primaries {
                let (Some(seen), Some(text)) =
                    (scope.seen_hash.as_ref(), pinned.get(&scope.symbol))
                else {
                    continue;
                };
                if source_hash(repo, text).map_err(Error::CommittedTree)? == *seen {
                    return Ok(None);
                }
            }
            Ok(Some(CONDITION_NOT_RETURNED_REASON))
        }
        _ => Ok(None),
    }
}

/// Add symbol scopes to a finding, keeping the ones it already carries.
///
/// A scope the finding already records is not written twice. The one exception is a
/// row with no hash: an enrichment naming that scope verified it at the pinned
/// commit, so the row gains its baseline there, which is how a migrated or
/// unreadable row stops being `no_baseline`. A row that already has a baseline is
/// never rewritten, so a reviewer cannot move the goalposts it is judged against.
fn append_symbols(
    connection: &Connection,
    finding_id: &str,
    rows: &[SymbolRow],
) -> Result<(), Error> {
    let mut position: i64 = connection.query_row(
        "SELECT COALESCE(MAX(position), -1) + 1 FROM finding_symbols WHERE finding_id = ?1",
        [finding_id],
        |row| row.get(0),
    )?;
    for row in rows {
        let present: Option<Option<String>> = connection
            .query_row(
                "SELECT seen_hash FROM finding_symbols WHERE finding_id = ?1 AND symbol_id = ?2",
                params![finding_id, row.symbol],
                |row| row.get(0),
            )
            .optional()?;
        match present {
            Some(None) if row.seen_hash.is_some() => {
                connection.execute(
                    "UPDATE finding_symbols SET seen_commit = ?3, seen_hash = ?4
                      WHERE finding_id = ?1 AND symbol_id = ?2",
                    params![finding_id, row.symbol, row.seen_commit, row.seen_hash],
                )?;
            }
            Some(_) => continue,
            None => {
                connection.execute(
                    "INSERT INTO finding_symbols
                        (finding_id, position, symbol_id, seen_commit, origin, seen_hash)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        finding_id,
                        position,
                        row.symbol,
                        row.seen_commit,
                        row.origin,
                        row.seen_hash
                    ],
                )?;
                position += 1;
            }
        }
    }
    Ok(())
}

/// What this store verified about each scope at one commit.
///
/// The commit's committed sources are read once and each scope's own span is hashed
/// with the repository's hash, so the row records code rather than a commit id. A
/// commit or span that cannot be read leaves the hash NULL: the store never infers
/// that a symbol existed somewhere it could not look.
fn seen_symbols(
    repo: &Path,
    commit: &str,
    symbols: &[&str],
    origin: &'static str,
) -> Vec<SymbolRow> {
    let sources = reviewgraph_core::reconcile::symbol_sources(repo, commit).ok();
    symbols
        .iter()
        .map(|symbol| {
            let seen_hash = sources
                .as_ref()
                .and_then(|sources| sources.get(*symbol))
                .and_then(|text| source_hash(repo, text).ok())
                .filter(|hash| !hash.is_empty());
            SymbolRow {
                symbol: (*symbol).to_owned(),
                seen_commit: commit.to_owned(),
                seen_hash,
                origin,
            }
        })
        .collect()
}

/// The state one operation moves a finding to, or `None` when it keeps the state.
fn operation_state(kind: OperationKind) -> Option<&'static str> {
    match kind {
        OperationKind::Create => Some("open"),
        OperationKind::Retain | OperationKind::Enrich => None,
        OperationKind::Resolve => Some("resolved"),
        OperationKind::Obsolete => Some("obsolete"),
        OperationKind::Reopen => Some("open"),
        OperationKind::Inconclusive => Some("needs_revalidation"),
    }
}

/// The finding one deduplication key names within this repository.
fn finding_by_deduplication_key(
    connection: &Connection,
    repository_id: i64,
    deduplication_key: &str,
) -> Result<Option<Finding>, Error> {
    let id: Option<String> = connection
        .query_row(
            "SELECT id FROM findings
              WHERE repository_id = ?1 AND deduplication_key = ?2
              ORDER BY rowid LIMIT 1",
            params![repository_id, deduplication_key],
            |row| row.get(0),
        )
        .optional()?;
    match id {
        Some(id) => select_finding(connection, &id),
        None => Ok(None),
    }
}

/// The fingerprint a finding is inserted with, before its own id exists.
///
/// The column is `NOT NULL`, so a create writes a placeholder and immediately
/// replaces it with [`finding_fingerprint`] over the id the store minted. No caller
/// ever observes the placeholder: it is written and replaced in one transaction.
fn evidence_fingerprint_placeholder() -> String {
    "unassigned".to_owned()
}

/// The stored finding `id`, with the symbol scopes it was recorded with.
fn select_finding(connection: &Connection, id: &str) -> Result<Option<Finding>, Error> {
    let finding = connection
        .query_row(
            "SELECT id, candidate_id, deduplication_key, state, first_seen_commit,
                    evidence_fingerprint, title, detail, revision, verification_status
               FROM findings WHERE id = ?1",
            [id],
            |row| {
                let status: String = row.get(9)?;
                Ok(Finding {
                    id: row.get(0)?,
                    candidate_id: row.get(1)?,
                    deduplication_key: row.get(2)?,
                    state: row.get(3)?,
                    verification_status: stored_verification_status(&status),
                    first_seen_commit: row.get(4)?,
                    evidence_fingerprint: row.get(5)?,
                    title: row.get(6)?,
                    detail: row.get(7)?,
                    revision: row.get(8)?,
                    symbols: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut finding) = finding else {
        return Ok(None);
    };
    finding.symbols = finding_symbols(connection, &finding.id)?;
    Ok(Some(finding))
}

/// The scopes of one finding with the commit each was verified to exist at.
///
/// A scope cites a commit when this store verified it: the pinned commit a
/// `create` or an `enrich` read it from, or the `record_finding` seam's
/// `first_seen_commit`. `obsolete` rests on such a scope, so it changes a finding
/// only when a symbol it recorded as existing has since disappeared.
fn symbol_scopes(connection: &Connection, finding_id: &str) -> Result<Vec<SymbolScope>, Error> {
    let mut statement = connection.prepare(
        "SELECT symbol_id, seen_commit, seen_hash, origin FROM finding_symbols
          WHERE finding_id = ?1 ORDER BY position",
    )?;
    let rows = statement.query_map([finding_id], |row| {
        Ok(SymbolScope {
            symbol: row.get(0)?,
            seen_commit: row.get(1)?,
            seen_hash: row.get(2)?,
            origin: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The symbol scopes of one finding, in recorded order.
fn finding_symbols(connection: &Connection, finding_id: &str) -> Result<Vec<String>, Error> {
    let mut statement = connection
        .prepare("SELECT symbol_id FROM finding_symbols WHERE finding_id = ?1 ORDER BY position")?;
    let rows = statement.query_map([finding_id], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every finding of one candidate, ordered by deduplication key.
fn candidate_findings(
    connection: &Connection,
    repository_id: i64,
    candidate: &str,
) -> Result<Vec<Finding>, Error> {
    let mut statement = connection.prepare(
        "SELECT id FROM findings
          WHERE repository_id = ?1 AND candidate_id = ?2
          ORDER BY deduplication_key, id",
    )?;
    let ids = statement.query_map(params![repository_id, candidate], |row| {
        row.get::<_, String>(0)
    })?;
    let mut findings = Vec::new();
    for id in ids {
        let id = id?;
        if let Some(finding) = select_finding(connection, &id)? {
            findings.push(finding);
        }
    }
    Ok(findings)
}

/// The latest applied transition of one finding, if anything was ever applied.
fn latest_applied_transition(
    connection: &Connection,
    finding_id: &str,
) -> Result<Option<Transition>, Error> {
    let id: Option<i64> = connection
        .query_row(
            "SELECT id FROM finding_transitions
              WHERE finding_id = ?1 AND applied = 1
              ORDER BY id DESC LIMIT 1",
            [finding_id],
            |row| row.get(0),
        )
        .optional()?;
    match id {
        Some(id) => select_transition(connection, id),
        None => Ok(None),
    }
}

/// One transition row by its identifier.
fn select_transition(connection: &Connection, id: i64) -> Result<Option<Transition>, Error> {
    let statement = format!("{TRANSITION_SELECT} WHERE id = ?1");
    Ok(connection
        .query_row(&statement, [id], transition_row)
        .optional()?)
}

/// Whether a recorded reconciliation produced the transition's claim attempt.
///
/// Every transition this store writes today is written here, so the answer is yes
/// for every row. The check is what would keep a finding closed by another path out
/// of the automatically-resolved summary if such a path is added.
fn reconciliation_recorded(
    connection: &Connection,
    job_id: &str,
    attempt: i64,
) -> Result<bool, Error> {
    let recorded: Option<i64> = connection
        .query_row(
            "SELECT 1 FROM reconciliations WHERE job_id = ?1 AND attempt = ?2",
            params![job_id, attempt],
            |row| row.get(0),
        )
        .optional()?;
    Ok(recorded.is_some())
}

/// The order findings are reported in: deduplication key, then identifier.
fn key_order(left: &Finding, right: &Finding) -> std::cmp::Ordering {
    left.deduplication_key
        .cmp(&right.deduplication_key)
        .then_with(|| left.id.cmp(&right.id))
}

/// How many hypotheses of one candidate still wait for a verifier decision.
///
/// This is [`CandidateFinalization::outstanding_verifications`], whose doc comment
/// states what counts. It is read from the findings and their hand-overs, never
/// from a job's own state alone, because a job that holds nothing undecided has no
/// work left however it is queued or claimed.
///
/// The verify-family predicate is the one the store already resolves jobs with:
/// the part of the kind before the first colon, spelled as the two kinds the
/// hand-over writes.
fn outstanding_verifications(
    connection: &Connection,
    repository_id: i64,
    candidate: &str,
) -> Result<usize, Error> {
    let outstanding = connection.query_row(
        "SELECT count(*) FROM findings
          WHERE repository_id = ?1 AND candidate_id = ?2
            AND verification_status = 'pending'
            AND (state IN ('open', 'needs_revalidation')
                 OR EXISTS (
                      SELECT 1 FROM verification_targets AS targets
                        JOIN jobs ON jobs.id = targets.job_id
                       WHERE targets.finding_id = findings.id
                         AND (jobs.kind = 'verify' OR jobs.kind LIKE 'verify:%')
                         AND (jobs.state = 'queued'
                              OR (jobs.state = 'claimed'
                                  AND jobs.lease_expires_at IS NOT NULL
                                  AND jobs.lease_expires_at > datetime('now')))))",
        params![repository_id, candidate],
        |row| row.get::<_, i64>(0),
    )?;
    Ok(usize::try_from(outstanding).unwrap_or(usize::MAX))
}

/// Creates one candidate's claims refused because another candidate records the
/// finding they proposed.
///
/// Only a refusal recorded against a shown finding has `duplicate_finding_id`, and
/// only that provenance is read here. The refusal's reason text is never parsed as
/// an id: a local key the claim was not shown may happen to read like a foreign
/// finding's id, and it must not disclose that candidate, id or key.
fn candidate_duplicates(
    connection: &Connection,
    repository_id: i64,
    candidate: &str,
) -> Result<Vec<DuplicateElsewhere>, Error> {
    let mut statement = connection.prepare(
        "SELECT t.id FROM finding_transitions t
           JOIN jobs j ON j.id = t.job_id
           JOIN findings f ON f.id = t.duplicate_finding_id
          WHERE j.repository_id = ?1 AND j.candidate_id = ?2
            AND t.operation = 'create' AND t.applied = 0
            AND f.candidate_id <> ?2
          ORDER BY t.id",
    )?;
    let ids = statement.query_map(params![repository_id, candidate], |row| {
        row.get::<_, i64>(0)
    })?;
    let mut duplicates = Vec::new();
    for id in ids {
        let Some(transition) = select_transition(connection, id?)? else {
            continue;
        };
        let Some(duplicate_finding_id) = transition.duplicate_finding_id.as_deref() else {
            continue;
        };
        let Some(target) = select_finding(connection, duplicate_finding_id)? else {
            continue;
        };
        if target.candidate_id == candidate {
            continue;
        }
        duplicates.push(DuplicateElsewhere {
            transition,
            candidate_id: target.candidate_id,
            finding_id: target.id,
            deduplication_key: target.deduplication_key,
        });
    }
    duplicates.sort_by(|left, right| {
        left.deduplication_key
            .cmp(&right.deduplication_key)
            .then_with(|| left.transition.id.cmp(&right.transition.id))
    });
    Ok(duplicates)
}

/// The selection `rg_related` answers for one reviewer job.
///
/// It needs the candidate's pinned base commit and the job's pinned commit, and
/// nothing else: the engine computes the affected scope from the committed
/// sources of those two revisions.
fn select_related(
    connection: &Connection,
    repository_id: i64,
    job: &Job,
    repo: &Path,
) -> Result<RelatedFindings, Error> {
    let base_commit = candidate_base_commit(connection, repository_id, &job.candidate_id)?;
    let affected = reviewgraph_core::reconcile::affected_symbols(repo, &base_commit, &job.commit)
        .map_err(Error::CommittedTree)?;
    let findings = intersecting_findings(connection, repository_id, &affected)?;
    let reconciliation = if findings.is_empty() {
        RECONCILIATION_SKIPPED
    } else {
        RECONCILIATION_APPLIED
    };
    Ok(RelatedFindings {
        reconciliation,
        findings,
    })
}

/// The pinned base commit of one candidate.
fn candidate_base_commit(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
) -> Result<String, Error> {
    connection
        .query_row(
            "SELECT revisions.commit_sha
               FROM candidates
               JOIN graph_revisions AS revisions ON revisions.id = candidates.base_commit_id
              WHERE candidates.repository_id = ?1 AND candidates.id = ?2",
            params![repository_id, candidate_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::CandidateNotFound {
            id: candidate_id.to_owned(),
        })
}

/// The findings of this repository whose recorded scope intersects `affected`.
///
/// A finding of another repository is never a candidate: the repository row is
/// the boundary, and a finding of another candidate of the same repository is
/// still history this commit's scope reaches. A finding whose state is
/// `resolved` or `obsolete` is still returned when it intersects, because it is
/// history a reviewer must see.
fn intersecting_findings(
    connection: &Connection,
    repository_id: i64,
    affected: &BTreeSet<String>,
) -> Result<Vec<Finding>, Error> {
    if affected.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; affected.len()].join(", ");
    let statement = format!(
        "SELECT findings.id, findings.candidate_id, findings.deduplication_key,
                findings.state, findings.first_seen_commit, findings.evidence_fingerprint,
                findings.title, findings.detail, findings.revision,
                findings.verification_status
           FROM findings
          WHERE findings.repository_id = ?1
            AND EXISTS (
                SELECT 1 FROM finding_symbols
                 WHERE finding_symbols.finding_id = findings.id
                   AND finding_symbols.symbol_id IN ({placeholders})
            )
          ORDER BY findings.first_seen_commit, findings.id"
    );
    let mut query = connection.prepare(&statement)?;
    let mut values: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(affected.len() + 1);
    values.push(&repository_id);
    for symbol in affected {
        values.push(symbol);
    }
    let rows = query.query_map(values.as_slice(), |row| {
        let status: String = row.get(9)?;
        Ok(Finding {
            id: row.get(0)?,
            candidate_id: row.get(1)?,
            deduplication_key: row.get(2)?,
            state: row.get(3)?,
            verification_status: stored_verification_status(&status),
            first_seen_commit: row.get(4)?,
            evidence_fingerprint: row.get(5)?,
            title: row.get(6)?,
            detail: row.get(7)?,
            revision: row.get(8)?,
            symbols: Vec::new(),
        })
    })?;
    let mut findings = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    for finding in &mut findings {
        finding.symbols = finding_symbols(connection, &finding.id)?;
    }
    Ok(findings)
}

/// Store one event if it is new, or report the identical stored row.
///
/// This is the one insert path for both a hook observation and reconciliation,
/// so the unique event identity and the duplicate outcome cannot drift apart.
fn upsert_event(
    transaction: &rusqlite::Transaction<'_>,
    repository_id: i64,
    kind: &str,
    reference: &str,
) -> Result<RecordedEvent, Error> {
    let inserted = transaction.execute(
        "INSERT INTO events (repository_id, kind, reference, recorded_at)
         VALUES (?1, ?2, ?3, datetime('now'))
         ON CONFLICT (repository_id, kind, reference) DO NOTHING",
        params![repository_id, kind, reference],
    )?;
    let event = transaction.query_row(
        "SELECT id, kind, reference, recorded_at FROM events
          WHERE repository_id = ?1 AND kind = ?2 AND reference = ?3",
        params![repository_id, kind, reference],
        |row| {
            Ok(Event {
                id: row.get(0)?,
                kind: row.get(1)?,
                reference: row.get(2)?,
                recorded_at: row.get(3)?,
            })
        },
    )?;
    Ok(RecordedEvent {
        event,
        duplicate: inserted == 0,
    })
}

/// A revision the retention rule selects, with the rows it owns.
type CollectableRevision = (i64, u64, u64, u64);

/// The retention rule: a revision of this repository written before the cutoff
/// that no candidate row references, open or closed.
const COLLECTABLE_SELECT: &str = "
SELECT r.id,
       (SELECT count(*) FROM definitions d WHERE d.graph_revision_id = r.id),
       (SELECT count(*) FROM resolved_calls c WHERE c.graph_revision_id = r.id),
       (SELECT count(*) FROM unresolved_call_sites u WHERE u.graph_revision_id = r.id)
  FROM graph_revisions r
 WHERE r.repository_id = ?1
   AND r.created_at < ?2
   AND NOT EXISTS (
       SELECT 1 FROM candidates candidate
        WHERE candidate.base_commit_id = r.id
           OR (candidate.repository_id = r.repository_id
               AND candidate.head_commit = r.commit_sha)
   )
 ORDER BY r.id";

fn collectable(
    connection: &Connection,
    repository_id: i64,
    cutoff: &str,
) -> Result<Vec<CollectableRevision>, Error> {
    let mut statement = connection.prepare(COLLECTABLE_SELECT)?;
    let rows = statement.query_map(params![repository_id, cutoff], |row| {
        Ok((
            row.get(0)?,
            row.get::<_, i64>(1)? as u64,
            row.get::<_, i64>(2)? as u64,
            row.get::<_, i64>(3)? as u64,
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// A cutoff instant in the form the store records timestamps.
fn cutoff_text(connection: &Connection, cutoff: SystemTime) -> Result<String, Error> {
    let seconds: i64 = match cutoff.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX),
    };
    Ok(
        connection.query_row("SELECT datetime(?1, 'unixepoch')", [seconds], |row| {
            row.get(0)
        })?,
    )
}

fn retention(cutoff: &str, selected: &[CollectableRevision]) -> Retention {
    Retention {
        cutoff: cutoff.to_owned(),
        graph_revisions: selected.len() as u64,
        definitions: selected.iter().map(|row| row.1).sum(),
        resolved_calls: selected.iter().map(|row| row.2).sum(),
        unresolved_call_sites: selected.iter().map(|row| row.3).sum(),
    }
}

/// Run `operation` again while the database reports itself busy.
///
/// Several processes may open the same store at the same moment. SQLite makes
/// the winner wait on its peers rather than fail outright, but the journal-mode
/// switch and the first migration are not covered by that wait, so a bounded
/// retry turns a transient lock into a wait instead of a failure.
fn retrying<T>(mut operation: impl FnMut() -> Result<T, Error>) -> Result<T, Error> {
    let mut attempt = 0;
    loop {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) if is_busy(&error) && attempt < BUSY_RETRIES => {
                attempt += 1;
                std::thread::sleep(BUSY_RETRY_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
}

fn is_busy(error: &Error) -> bool {
    match error {
        Error::Sqlite(error) => matches!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        ),
        _ => false,
    }
}

/// Connect with secure permissions, write-ahead journaling and foreign keys.
fn connect(path: &Path) -> Result<Connection, Error> {
    connect_with(path, BUSY_TIMEOUT)
}

fn connect_with(path: &Path, busy_timeout: Duration) -> Result<Connection, Error> {
    let connection = Connection::open(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    connection.busy_timeout(busy_timeout)?;
    let journal_mode: String = retrying(|| {
        connection
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(Error::from)
    })?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(Error::JournalMode { mode: journal_mode });
    }
    connection.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(connection)
}

/// Apply every forward migration this build knows, recording the version so a
/// second open of the same database is a no-op, and check that the store has the
/// shape this build reads at that version.
fn migrate(connection: &mut Connection, path: &Path) -> Result<(), Error> {
    // The version read, every pending migration and the version bump happen in
    // one immediate transaction. Splitting the read from the apply lets a
    // concurrent opener read the same version and apply the same step twice,
    // which is exactly how `table repositories already exists` was observed.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if found > i64::from(SCHEMA_VERSION) {
        return Err(Error::UnsupportedSchema {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    for (index, migration) in MIGRATIONS.iter().enumerate().skip(found as usize) {
        transaction.execute_batch(migration)?;
        transaction.pragma_update(None, "user_version", index as i64 + 1)?;
    }
    // The recorded version says which migrations ran, not what the store holds: a version
    // written in place while it was unmerged records this build's version and can lack
    // what that version added. Refusing it here is what makes every command that opens the
    // store state the remedy, instead of the first query that reads the missing part
    // failing as a SQL error — and the check runs inside the migration's own transaction,
    // so a store that fails it is rolled back to exactly what a person's tooling left
    // behind instead of being left half-upgraded. The version it reports is the one the
    // store recorded before this open, because that is the version whose shape is missing.
    check_shape(&transaction, path, found)?;
    transaction.commit()?;
    Ok(())
}

/// Check that the store has the shape this build reads, naming `version` as the version
/// the store recorded before this open.
///
/// The check reads one list ([`REQUIRED_COLUMNS`]) instead of every command guarding
/// its own query, so a further addition — in place while its version was unmerged, or by a
/// released migration like seventeen's — is declared there once. It writes nothing itself
/// and runs inside the migration's transaction: a store that fails it is reported as
/// [`Error::SchemaShape`], naming the missing column, the version the store claims and the
/// file to recreate, and the transaction it ran in is dropped, so the store is left as it
/// was found.
fn check_shape(connection: &Connection, path: &Path, version: i64) -> Result<(), Error> {
    for (table, column) in REQUIRED_COLUMNS {
        let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
        let names = statement
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !names.iter().any(|name| name == column) {
            return Err(Error::SchemaShape {
                missing: format!("{table}.{column}"),
                version,
                path: path.to_path_buf(),
            });
        }
    }
    Ok(())
}

/// Find or create the repository row keyed by the canonical common directory.
fn upsert_repository(connection: &mut Connection, common_dir: &Path) -> Result<Repository, Error> {
    let common_dir_key = common_dir.to_str().ok_or_else(|| Error::NonUtf8Path {
        path: common_dir.to_path_buf(),
    })?;

    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute(
        "INSERT INTO repositories (common_dir) VALUES (?1)
         ON CONFLICT (common_dir) DO NOTHING",
        [common_dir_key],
    )?;
    let id: i64 = transaction.query_row(
        "SELECT id FROM repositories WHERE common_dir = ?1",
        [common_dir_key],
        |row| row.get(0),
    )?;
    transaction.commit()?;

    Ok(Repository {
        id,
        common_dir: common_dir.to_path_buf(),
    })
}

/// Find the repository row this store already holds for `common_dir`, without creating one.
///
/// [`upsert_repository`] is the write path: it records the row on every write open. A read that
/// must not write asks the same key and answers `None` when the store holds no row for it — a store
/// this build cannot reason about, rather than one a read may create.
fn select_repository(
    connection: &Connection,
    common_dir: &Path,
) -> Result<Option<Repository>, Error> {
    let key = common_dir.to_str().ok_or_else(|| Error::NonUtf8Path {
        path: common_dir.to_path_buf(),
    })?;
    let id: Option<i64> = connection
        .query_row(
            "SELECT id FROM repositories WHERE common_dir = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(id.map(|id| Repository {
        id,
        common_dir: common_dir.to_path_buf(),
    }))
}

/// Register every native analysis module this build knows for one repository.
///
/// A store upgraded from an earlier schema is registered by the migration that created
/// the table; this is what registers a repository the store gains afterwards. A row
/// that already exists is left exactly as it is, so a module a person disabled is never
/// reset to its default by a later open.
fn ensure_modules(connection: &Connection, repository_id: i64) -> Result<(), Error> {
    let mut statement = connection.prepare_cached(
        "INSERT OR IGNORE INTO analysis_modules
            (repository_id, module_id, enabled, network, version, updated_at)
         VALUES (?1, ?2, ?3, 0, ?4, datetime('now'))",
    )?;
    for definition in native::MODULES {
        statement.execute(params![
            repository_id,
            definition.id().as_str(),
            definition.enabled_by_default(),
            definition.version()
        ])?;
    }
    Ok(())
}

/// The definition of the module `name` spells, refusing a name no module carries.
fn module_definition(module: &str) -> Result<&'static native::ModuleDefinition, Error> {
    ModuleId::parse(module)
        .map(native::module)
        .ok_or_else(|| Error::UnknownAnalysisModule {
            module: module.to_owned(),
        })
}

/// Mark every judged coverage unit of `definition`'s checks as invalidated, stating
/// `reason` on each one.
///
/// The marker is written on the unit, which belongs to one candidate's judgement, so a
/// later run in another candidate of the same repository cannot clear it: only a new
/// judgement of that unit does (D1, D7). An unreviewed unit is left alone, because it
/// holds no judgement to invalidate. The reason is the statement the stale unit reports,
/// so it is the one the caller reached — a disable, or a module run that went stale —
/// rather than one wording covering every cause.
fn invalidate_module_units(
    connection: &Connection,
    repository_id: i64,
    definition: &native::ModuleDefinition,
    reason: &str,
) -> Result<(), Error> {
    let placeholders = vec!["?"; definition.checks().len()].join(", ");
    let statement = format!(
        "UPDATE coverage_units SET module_invalidated_reason = ?1
          WHERE repository_id = ?2 AND check_id IN ({placeholders})
            AND outcome IS NOT NULL"
    );
    let mut values: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(definition.checks().len() + 2);
    values.push(&reason);
    values.push(&repository_id);
    for check in definition.checks() {
        values.push(check);
    }
    connection.execute(&statement, values.as_slice())?;
    Ok(())
}

/// What one module reports for one candidate, from the state its repository recorded and
/// the judgements that candidate itself holds.
///
/// The repository facts keep the status [`native::result`] gives them, because they are
/// the same for every candidate (D5, D7). What is left is the result some candidate
/// produced, and the registry does not say which one, so it is replaced by the verdict
/// this candidate's own units hold — [`Database::candidate_analysis`] states why.
fn candidate_module_result(
    definition: &native::ModuleDefinition,
    state: &ModuleState,
    units: &[CoverageUnit],
) -> ModuleResult {
    let mut result = native::result(definition, state);
    if !state.enabled || state.version != definition.version() || !definition.has_analyzer() {
        return result;
    }
    let mut judged: Vec<&CoverageUnit> = units
        .iter()
        .filter(|unit| definition.checks().contains(&unit.judgement.check.as_str()))
        .filter(|unit| unit.judgement.outcome.is_some())
        .collect();
    judged.sort_by(|left, right| left.judgement.check.cmp(&right.judgement.check));
    let Some(first) = judged.first() else {
        // This candidate holds no judgement, and an absent judgement is never a completed
        // run (D1).
        result.status = ModuleStatus::Unsupported;
        result.reason = Some(format!(
            "module `{}` holds no judgement for this candidate yet",
            definition.id().as_str()
        ));
        return result;
    };
    if let Some(stale) = judged
        .iter()
        .find(|unit| unit.state == CoverageState::Stale)
    {
        let staleness = stale.staleness.as_ref().expect("a stale unit states why");
        result.status = ModuleStatus::Stale;
        result.reason = Some(format!(
            "the judgement of `{}` in this candidate is stale: {}",
            stale.judgement.check,
            staleness.message()
        ));
        return result;
    }
    result.status = ModuleStatus::Completed;
    result.reason = Some(format!(
        "the judgement of `{}` in this candidate is current (outcome `{}`)",
        first.judgement.check,
        first
            .judgement
            .outcome
            .map(Outcome::as_str)
            .unwrap_or("unreviewed")
    ));
    result
}

/// The module states this repository recorded, keyed by module identifier.
///
/// A module the store has no row for is absent here, and the caller answers it as an
/// unrecorded module, so this read never writes. A status the schema cannot hold is
/// read as no recorded result instead of as a completed run.
fn recorded_modules(
    connection: &Connection,
    repository_id: i64,
) -> Result<BTreeMap<&'static str, ModuleState>, Error> {
    let mut statement = connection.prepare(
        "SELECT module_id, enabled, network, version, last_status, last_reason
           FROM analysis_modules WHERE repository_id = ?1",
    )?;
    let rows = statement.query_map([repository_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, bool>(1)?,
            row.get::<_, bool>(2)?,
            row.get::<_, u32>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut modules = BTreeMap::new();
    for row in rows {
        let (name, enabled, network, version, status, reason) = row?;
        let Some(id) = ModuleId::parse(&name) else {
            continue;
        };
        modules.insert(
            id.as_str(),
            ModuleState {
                enabled,
                network,
                version,
                last_status: status.as_deref().and_then(ModuleStatus::parse),
                last_reason: reason.filter(|_| status.is_some()),
            },
        );
    }
    Ok(modules)
}

/// The candidate rows, joined to the pinned base commit they reference.
const CANDIDATE_SELECT: &str = "
SELECT c.id, c.branch_ref, c.base_revision, r.commit_sha, c.head_commit,
       c.generation, c.state, c.intent, c.closed_reason
FROM candidates c
JOIN graph_revisions r ON r.id = c.base_commit_id";

fn select_candidate(
    connection: &Connection,
    repository_id: i64,
    id: &str,
) -> Result<Option<Candidate>, Error> {
    let statement = format!("{CANDIDATE_SELECT} WHERE c.repository_id = ?1 AND c.id = ?2");
    Ok(connection
        .query_row(&statement, params![repository_id, id], candidate_row)
        .optional()?)
}

fn active_candidate(
    connection: &Connection,
    repository_id: i64,
    branch_ref: &str,
) -> Result<Option<Candidate>, Error> {
    let statement = format!(
        "{CANDIDATE_SELECT}
         WHERE c.repository_id = ?1 AND c.branch_ref = ?2 AND c.state <> 'closed'"
    );
    Ok(connection
        .query_row(
            &statement,
            params![repository_id, branch_ref],
            candidate_row,
        )
        .optional()?)
}

fn select_candidates(connection: &Connection, repository_id: i64) -> Result<Vec<Candidate>, Error> {
    let statement =
        format!("{CANDIDATE_SELECT} WHERE c.repository_id = ?1 ORDER BY c.branch_ref, c.id");
    let mut prepared = connection.prepare(&statement)?;
    let rows = prepared.query_map([repository_id], candidate_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn candidate_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Candidate> {
    Ok(Candidate {
        id: row.get(0)?,
        branch_ref: row.get(1)?,
        base_revision: row.get(2)?,
        base_commit: row.get(3)?,
        head_commit: row.get(4)?,
        generation: row.get(5)?,
        state: row.get(6)?,
        intent: row.get(7)?,
        closed_reason: row.get(8)?,
    })
}

/// The job columns every read selects, in [`Job`] order.
const JOB_SELECT: &str = "
SELECT id, candidate_id, commit_sha, generation, kind, state, attempts,
       max_attempts, lease_expires_at, failure_reason, created_at
FROM jobs";

fn job_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    Ok(Job {
        id: row.get(0)?,
        candidate_id: row.get(1)?,
        commit: row.get(2)?,
        generation: row.get(3)?,
        kind: row.get(4)?,
        state: row.get(5)?,
        attempts: row.get(6)?,
        max_attempts: row.get(7)?,
        lease_expires_at: row.get(8)?,
        failure_reason: row.get(9)?,
        created_at: row.get(10)?,
    })
}

fn select_job(connection: &Connection, repository_id: i64, id: &str) -> Result<Option<Job>, Error> {
    let statement = format!("{JOB_SELECT} WHERE repository_id = ?1 AND id = ?2");
    Ok(connection
        .query_row(&statement, params![repository_id, id], job_row)
        .optional()?)
}

fn select_job_by_identity(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
    commit: &str,
    generation: i64,
    kind: &str,
) -> Result<Job, Error> {
    let statement = format!(
        "{JOB_SELECT}
         WHERE repository_id = ?1 AND candidate_id = ?2 AND commit_sha = ?3
           AND generation = ?4 AND kind = ?5"
    );
    connection
        .query_row(
            &statement,
            params![repository_id, candidate_id, commit, generation, kind],
            job_row,
        )
        .optional()?
        .ok_or_else(|| Error::JobNotFound {
            id: format!("{candidate_id}/{commit}/{generation}/{kind}"),
        })
}

fn select_jobs(connection: &Connection, repository_id: i64) -> Result<Vec<Job>, Error> {
    let statement = format!("{JOB_SELECT} WHERE repository_id = ?1 ORDER BY created_at, rowid");
    let mut prepared = connection.prepare(&statement)?;
    let rows = prepared.query_map([repository_id], job_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The recorded reason a router job carries when it never decided anything.
const ROUTING_INCOMPLETE: &str = "routing_incomplete";

/// The candidate's current generation, or the stored absence of that candidate.
fn candidate_generation(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
) -> Result<i64, Error> {
    connection
        .query_row(
            "SELECT generation FROM candidates WHERE repository_id = ?1 AND id = ?2",
            params![repository_id, candidate_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::CandidateNotFound {
            id: candidate_id.to_owned(),
        })
}

/// What a candidate recorded about the branch whose work a job reviews.
///
/// The generation is what a job is created for; the branch ref and head are what its commit has to
/// belong to. Read together because they are one row of one candidate: a second read could see the
/// generation from one state and the branch from another.
struct CandidateScope {
    generation: i64,
    branch_ref: String,
    head_commit: String,
}

fn candidate_scope(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
    commit: &str,
) -> Result<CandidateScope, Error> {
    connection
        .query_row(
            "SELECT generation, branch_ref, head_commit
               FROM candidates WHERE repository_id = ?1 AND id = ?2",
            params![repository_id, candidate_id],
            |row| {
                Ok(CandidateScope {
                    generation: row.get(0)?,
                    branch_ref: row.get(1)?,
                    head_commit: row.get(2)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| Error::JobCandidateNotFound {
            candidate: candidate_id.to_owned(),
            commit: commit.to_owned(),
        })
}

/// The refusal a commit earns when it is not in the candidate branch's history.
///
/// `Ok(None)` is the accepted case. The rule itself is
/// [`reviewgraph_core::reconcile::branch_membership`], shared with [`job_admission`], so the
/// pre-check and the writer cannot answer this question two ways.
fn membership_refusal(
    repo: &Path,
    candidate: &str,
    commit: &str,
    scope: &CandidateScope,
) -> Result<Option<Error>, Error> {
    let membership = branch_membership(repo, commit, &scope.branch_ref, &scope.head_commit)
        .map_err(|error| Error::JobHistory {
            candidate: candidate.to_owned(),
            commit: commit.to_owned(),
            branch: scope.branch_ref.clone(),
            error: Box::new(error),
        })?;
    Ok(match membership {
        BranchMembership::In => None,
        BranchMembership::Out => Some(Error::JobCommitNotOnBranch {
            candidate: candidate.to_owned(),
            commit: commit.to_owned(),
            branch: scope.branch_ref.clone(),
        }),
        BranchMembership::Unestablished => Some(Error::JobBranchUnestablished {
            candidate: candidate.to_owned(),
            commit: commit.to_owned(),
            branch: scope.branch_ref.clone(),
            head: scope.head_commit.clone(),
        }),
    })
}

/// Whether one candidate's review is closed.
fn candidate_closed(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
) -> Result<bool, Error> {
    let state: String = connection.query_row(
        "SELECT state FROM candidates WHERE repository_id = ?1 AND id = ?2",
        params![repository_id, candidate_id],
        |row| row.get(0),
    )?;
    Ok(state == "closed")
}

/// Insert one queued job for `generation`, or report the job that identity has.
///
/// This is the one insert path for a submission and for the review work a
/// routing decision enqueues, so the queue's identity and duplicate outcome
/// cannot drift between them.
fn insert_job(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
    commit: &str,
    generation: i64,
    kind: &str,
) -> Result<SubmittedJob, Error> {
    let id = mint_uuid(connection)?;
    let inserted = connection.execute(
        "INSERT INTO jobs
            (id, repository_id, candidate_id, commit_sha, generation, kind,
             state, attempts, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', 0, datetime('now'), datetime('now'))
         ON CONFLICT (repository_id, candidate_id, commit_sha, generation, kind)
         DO NOTHING",
        params![id, repository_id, candidate_id, commit, generation, kind],
    )?;
    let job = select_job_by_identity(
        connection,
        repository_id,
        candidate_id,
        commit,
        generation,
        kind,
    )?;
    Ok(SubmittedJob {
        job,
        duplicate: inserted == 0,
    })
}

/// The kind the `batch`-th verify job of one snapshot carries.
///
/// The job identity is unique per candidate, commit, generation and kind, so a
/// second batch at one commit cannot reuse `verify`. The batch number follows the
/// kind's own name instead, and [`reviewgraph_core::worker::job_role`] resolves the
/// role from the part before the colon.
fn verify_job_kind(batch: usize) -> String {
    if batch <= 1 {
        "verify".to_owned()
    } else {
        format!("verify:{batch}")
    }
}

/// The queued verify job of this snapshot that has room for `finding`.
///
/// A batch never crosses a commit or a generation, and a job that was claimed,
/// finished, failed or filled cannot take another finding: the caller starts the
/// next batch instead. A job that already holds `finding` is passed over as well,
/// because its target row is the record of the hand-over it was given: a second
/// challenge writes a row of its own rather than rewriting the revision that job
/// would judge against.
fn open_verify_job(
    connection: &Connection,
    repository_id: i64,
    job: &Job,
    finding: &str,
    limit: usize,
) -> Result<Option<String>, Error> {
    Ok(connection
        .query_row(
            "SELECT jobs.id FROM jobs
              WHERE jobs.repository_id = ?1 AND jobs.candidate_id = ?2
                AND jobs.commit_sha = ?3 AND jobs.generation = ?4
                AND jobs.state = 'queued'
                AND (jobs.kind = 'verify' OR jobs.kind LIKE 'verify:%')
                AND (SELECT count(*) FROM verification_targets
                      WHERE verification_targets.job_id = jobs.id) < ?5
                AND NOT EXISTS (SELECT 1 FROM verification_targets
                      WHERE verification_targets.job_id = jobs.id
                        AND verification_targets.finding_id = ?6)
              ORDER BY jobs.created_at, jobs.rowid
              LIMIT 1",
            params![
                repository_id,
                job.candidate_id,
                job.commit,
                job.generation,
                limit as i64,
                finding
            ],
            |row| row.get(0),
        )
        .optional()?)
}

/// The kind the next verify batch of this commit carries.
///
/// The first unused batch number is chosen, so a batch opened after the earlier
/// one was claimed never collides with the identity the queue already holds.
fn next_verify_job_kind(
    connection: &Connection,
    repository_id: i64,
    job: &Job,
) -> Result<String, Error> {
    let mut batch = 1;
    loop {
        let kind = verify_job_kind(batch);
        let taken: bool = connection.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM jobs
                  WHERE repository_id = ?1 AND candidate_id = ?2 AND commit_sha = ?3
                    AND generation = ?4 AND kind = ?5)",
            params![
                repository_id,
                job.candidate_id,
                job.commit,
                job.generation,
                kind
            ],
            |row| row.get(0),
        )?;
        if !taken {
            return Ok(kind);
        }
        batch += 1;
    }
}

/// Hand one finding to a verify job, in the transaction that created it.
///
/// The target row records the revision and the fingerprint the finding holds now,
/// so a decision is judged against what the verifier was given rather than against
/// rows that may have moved since. The finding joins the open batch of its own
/// commit and generation while that batch is queued, has room and does not already
/// hold it; otherwise the next batch is submitted for the same candidate, commit and
/// generation as the reviewer job that proposed the finding.
fn hand_over_verification(
    connection: &Connection,
    repository_id: i64,
    job: &Job,
    finding: &Finding,
    limit: usize,
) -> Result<(), Error> {
    let verify_job = match open_verify_job(connection, repository_id, job, &finding.id, limit)? {
        Some(id) => id,
        None => {
            let kind = next_verify_job_kind(connection, repository_id, job)?;
            insert_job(
                connection,
                repository_id,
                &job.candidate_id,
                &job.commit,
                job.generation,
                &kind,
            )?
            .job
            .id
        }
    };
    connection.execute(
        "INSERT INTO verification_targets (job_id, finding_id, revision, evidence_fingerprint)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (job_id, finding_id) DO NOTHING",
        params![
            verify_job,
            finding.id,
            finding.revision,
            finding.evidence_fingerprint
        ],
    )?;
    Ok(())
}

/// One target row a verify job was handed: the revision and fingerprint the
/// finding held when it was handed over.
type VerificationTarget = (i64, String);

/// The most hand-overs one hypothesis may be given in this delivery: the one
/// `create` wrote and the one further challenge new evidence earns (D9).
const RECHALLENGE_TARGET_LIMIT: usize = 2;

/// How many hand-overs one finding has been given.
fn verification_target_count(connection: &Connection, finding_id: &str) -> Result<usize, Error> {
    let count: i64 = connection.query_row(
        "SELECT count(*) FROM verification_targets WHERE finding_id = ?1",
        [finding_id],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}

/// Return a finding to `pending` and hand it to a verify job again.
///
/// This is D9's one further challenge: `verification_status` is the only column it
/// changes, because the lifecycle state, the revision and the fingerprint are what
/// the reconciliation that added the evidence already set. The new target records
/// the revision and fingerprint the finding has now, so the verifier — and the
/// staleness check that judges its decision — see the evidence the challenge rests
/// on. Every earlier `verification_runs` row is left as it was: the decision it
/// records is history, not a superseded truth.
fn rechallenge_verification(
    connection: &Connection,
    repository_id: i64,
    job: &Job,
    finding: &Finding,
    limit: usize,
) -> Result<(), Error> {
    connection.execute(
        "UPDATE findings SET verification_status = ?1 WHERE id = ?2",
        params![VerificationStatus::Pending.as_str(), finding.id],
    )?;
    hand_over_verification(connection, repository_id, job, finding, limit)
}

/// The target row this job holds for `finding_id`, when it holds one.
fn verification_target(
    connection: &Connection,
    job_id: &str,
    finding_id: &str,
) -> Result<Option<VerificationTarget>, Error> {
    Ok(connection
        .query_row(
            "SELECT revision, evidence_fingerprint FROM verification_targets
              WHERE job_id = ?1 AND finding_id = ?2",
            params![job_id, finding_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// A class A refusal: nothing is written.
fn refusal(reason: &'static str) -> VerificationError {
    VerificationError::Refused { reason }
}

/// Why one decision is refused before anything is written, if it is.
///
/// The engine checks presence and contact, never sufficiency (D1): it asks that a
/// confirmation cite something, that a rejection cite code as counterevidence, and
/// that an inconclusive decision say what is missing. Whether the cited code is the
/// right code is the verifier's judgement, and a second verifier is the only check
/// on it.
fn decision_refusal(
    connection: &Connection,
    repo: &Path,
    job: &Job,
    finding: &Finding,
    submission: &Submission,
) -> Result<Option<&'static str>, Error> {
    if reason_missing(Some(submission.rationale.as_str())) {
        return Ok(Some(MISSING_REASON_REASON));
    }
    let attached = attached_evidence(connection, &finding.id)?;
    for evidence_id in &submission.evidence_ids {
        if let Some(reason) = verifier_evidence_refusal(repo, &job.commit, evidence_id, &attached)?
        {
            return Ok(Some(reason));
        }
    }
    for evidence_id in &submission.counterevidence {
        if let Some(reason) = verifier_evidence_refusal(repo, &job.commit, evidence_id, &attached)?
        {
            return Ok(Some(reason));
        }
    }
    match submission.decision {
        Decision::Confirmed if submission.evidence_ids.is_empty() => {
            Ok(Some(MISSING_EVIDENCE_REASON))
        }
        Decision::Rejected if submission.counterevidence.is_empty() => {
            Ok(Some(MISSING_COUNTEREVIDENCE_REASON))
        }
        Decision::Rejected => {
            // Prose alone is not decisive: at least one piece of the counterevidence
            // must be code the judged commit really carries.
            for evidence_id in &submission.counterevidence {
                if verifier_code_citation(repo, &job.commit, evidence_id)? {
                    return Ok(None);
                }
            }
            Ok(Some(COUNTEREVIDENCE_NOT_CODE_REASON))
        }
        Decision::Inconclusive | Decision::Confirmed => Ok(None),
    }
}

/// Why one verifier evidence id is not a citation of `commit`, if it is not.
///
/// D2: `<judged-commit>:<path>` naming a regular file in that commit's tree, or an
/// identifier already attached to the finding. The shape decides first and
/// exhaustively, so a bare commit never falls through to "an identifier attached to
/// the finding" and an attached identifier is never read as a path.
fn verifier_evidence_refusal(
    repo: &Path,
    commit: &str,
    evidence_id: &str,
    attached: &[String],
) -> Result<Option<&'static str>, Error> {
    if let Some((sha, path)) = commit_path_shape(evidence_id) {
        if !commit_reference(sha) || !bound_to_pin(repo, sha, commit)? {
            return Ok(Some(EVIDENCE_NOT_AT_COMMIT_REASON));
        }
        if !plain_path(path) {
            return Ok(Some(EVIDENCE_PATH_NOT_FOUND_REASON));
        }
        let entry = commit_entry(repo, commit, path).map_err(Error::CommittedTree)?;
        if entry.is_some_and(|entry| entry.path == path && entry.is_regular_file()) {
            return Ok(None);
        }
        return Ok(Some(EVIDENCE_PATH_NOT_FOUND_REASON));
    }
    if commit_reference(evidence_id) {
        return Ok(Some(EVIDENCE_BARE_COMMIT_REASON));
    }
    if attached.iter().any(|attached| attached == evidence_id) {
        Ok(None)
    } else {
        Ok(Some(EVIDENCE_NOT_ATTACHED_REASON))
    }
}

/// Whether one evidence id is a code citation of `commit`.
///
/// This is the half a rejection needs: an attached identifier can accompany a
/// rejection, but prose and opaque labels cannot be the decisive counterevidence.
fn verifier_code_citation(repo: &Path, commit: &str, evidence_id: &str) -> Result<bool, Error> {
    let Some((sha, path)) = commit_path_shape(evidence_id) else {
        return Ok(false);
    };
    if !commit_reference(sha) || !bound_to_pin(repo, sha, commit)? || !plain_path(path) {
        return Ok(false);
    }
    let entry = commit_entry(repo, commit, path).map_err(Error::CommittedTree)?;
    Ok(entry.is_some_and(|entry| entry.path == path && entry.is_regular_file()))
}

/// One recorded decision, as the replay check reads it back.
struct RecordedVerificationRun {
    decision: String,
    evidence: String,
    preconditions: String,
    counterevidence: String,
    rationale: Option<String>,
    commit: String,
    revision_seen: Option<i64>,
    fingerprint_seen: Option<String>,
    applied: bool,
    rejection_reason: Option<String>,
}

impl RecordedVerificationRun {
    /// Whether this run is the same decision and payload as `submission`.
    fn matches(&self, submission: &Submission, job: &Job, target: &VerificationTarget) -> bool {
        self.decision == submission.decision.name()
            && self.evidence == evidence_json(&submission.evidence_ids)
            && self.preconditions == evidence_json(&submission.preconditions)
            && self.counterevidence == evidence_json(&submission.counterevidence)
            && self.rationale.as_deref() == Some(submission.rationale.as_str())
            && self.commit == job.commit
            && self.revision_seen == Some(target.0)
            && self.fingerprint_seen.as_deref() == Some(target.1.as_str())
    }

    /// What this run reported, for the acknowledgement of a replay.
    fn outcome(&self) -> VerificationOutcome {
        if self.applied {
            return VerificationOutcome::Applied;
        }
        match self.rejection_reason.as_deref() {
            Some(STALE_REASON) => VerificationOutcome::Stale,
            Some(ALREADY_DECIDED_REASON) => VerificationOutcome::AlreadyDecided,
            Some(CANDIDATE_CLOSED_REASON) => VerificationOutcome::Closed,
            _ => VerificationOutcome::AlreadyDecided,
        }
    }
}

/// The columns every verification run read selects, in [`verification_run_row`]'s order.
const VERIFICATION_RUN_SELECT: &str = "SELECT decision, evidence, preconditions, counterevidence,
        rationale, commit_sha, revision_seen, fingerprint_seen, applied, rejection_reason
   FROM verification_runs";

/// One verification run row as the store reports it.
fn verification_run_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RecordedVerificationRun> {
    Ok(RecordedVerificationRun {
        decision: row.get(0)?,
        evidence: row.get(1)?,
        preconditions: row.get(2)?,
        counterevidence: row.get(3)?,
        rationale: row.get(4)?,
        commit: row.get(5)?,
        revision_seen: row.get(6)?,
        fingerprint_seen: row.get(7)?,
        applied: row.get(8)?,
        rejection_reason: row.get(9)?,
    })
}

/// This attempt's run for one finding, which is the replay/conflict key.
fn attempt_verification_run(
    connection: &Connection,
    job_id: &str,
    attempt: i64,
    finding_id: &str,
) -> Result<Option<RecordedVerificationRun>, Error> {
    Ok(connection
        .query_row(
            &format!(
                "{VERIFICATION_RUN_SELECT} WHERE job_id = ?1 AND claim_attempt = ?2
                  AND finding_id = ?3 ORDER BY id DESC LIMIT 1"
            ),
            params![job_id, attempt, finding_id],
            verification_run_row,
        )
        .optional()?)
}

/// The latest run this job recorded for one finding, whatever the attempt.
fn job_verification_run(
    connection: &Connection,
    job_id: &str,
    finding_id: &str,
) -> Result<Option<RecordedVerificationRun>, Error> {
    Ok(connection
        .query_row(
            &format!(
                "{VERIFICATION_RUN_SELECT} WHERE job_id = ?1 AND finding_id = ?2
                  ORDER BY id DESC LIMIT 1"
            ),
            params![job_id, finding_id],
            verification_run_row,
        )
        .optional()?)
}

/// The verification state one decision writes onto a `pending` finding.
fn verification_decision_status(decision: Decision) -> VerificationStatus {
    match decision {
        Decision::Confirmed => VerificationStatus::StaticVerified,
        Decision::Rejected => VerificationStatus::Rejected,
        Decision::Inconclusive => VerificationStatus::Inconclusive,
    }
}

/// Record one decision and, when it still holds, apply it to the finding.
///
/// This returns the outcome and the state the finding holds afterwards, plus
/// whether it was a replay. A conflict is a class A refusal, so the caller's
/// transaction is rolled back and nothing in the batch is written.
fn apply_verification(
    connection: &Connection,
    repository_id: i64,
    job: &Job,
    attempt: i64,
    finding_id: &str,
    target: &VerificationTarget,
    submission: &Submission,
) -> Result<(VerificationOutcome, VerificationStatus, bool), VerificationError> {
    // One decision per finding per attempt. The same decision and payload again is
    // a replay, which wrote nothing: reporting it as applied would acknowledge a
    // write that never happened. A different one would make the attempt mean two
    // things, so it is refused whole.
    if let Some(run) = attempt_verification_run(connection, &job.id, attempt, finding_id)? {
        if run.matches(submission, job, target) {
            let finding =
                select_finding(connection, finding_id)?.ok_or_else(|| Error::FindingNotFound {
                    id: finding_id.to_owned(),
                })?;
            return Ok((
                VerificationOutcome::Replayed,
                finding.verification_status,
                true,
            ));
        }
        return Err(refusal(CONFLICTING_RESUBMISSION_REASON));
    }
    // A reclaimed job is a new attempt, so an identical repeat there is also a
    // replay instead of a second applied row for the same decision.
    if let Some(run) = job_verification_run(connection, &job.id, finding_id)?
        && run.matches(submission, job, target)
    {
        let finding =
            select_finding(connection, finding_id)?.ok_or_else(|| Error::FindingNotFound {
                id: finding_id.to_owned(),
            })?;
        return Ok((run.outcome(), finding.verification_status, true));
    }
    let finding =
        select_finding(connection, finding_id)?.ok_or_else(|| Error::FindingNotFound {
            id: finding_id.to_owned(),
        })?;
    let (outcome, applied, reason) =
        if candidate_closed(connection, repository_id, &job.candidate_id)? {
            (
                VerificationOutcome::Closed,
                false,
                Some(CANDIDATE_CLOSED_REASON),
            )
        } else if finding.revision != target.0 || finding.evidence_fingerprint != target.1 {
            (VerificationOutcome::Stale, false, Some(STALE_REASON))
        } else if finding.verification_status != VerificationStatus::Pending {
            (
                VerificationOutcome::AlreadyDecided,
                false,
                Some(ALREADY_DECIDED_REASON),
            )
        } else {
            let status = verification_decision_status(submission.decision);
            // D5 and D3: the verification state moves and nothing else. The lifecycle
            // state, the evidence, the revision and the fingerprint stay as they were.
            connection.execute(
                "UPDATE findings SET verification_status = ?1 WHERE id = ?2",
                params![status.as_str(), finding.id],
            )?;
            (VerificationOutcome::Applied, true, None)
        };
    insert_verification_run(
        connection, job, attempt, finding_id, target, &finding, submission, applied, reason,
    )?;
    let status = if applied {
        verification_decision_status(submission.decision)
    } else {
        finding.verification_status
    };
    Ok((outcome, status, false))
}

/// Insert one verification run, applied or recorded as history.
#[allow(clippy::too_many_arguments)]
fn insert_verification_run(
    connection: &Connection,
    job: &Job,
    attempt: i64,
    finding_id: &str,
    target: &VerificationTarget,
    finding: &Finding,
    submission: &Submission,
    applied: bool,
    rejection_reason: Option<&'static str>,
) -> Result<(), Error> {
    connection.execute(
        "INSERT INTO verification_runs
            (job_id, claim_attempt, finding_id, decision, evidence, preconditions,
             counterevidence, rationale, commit_sha, revision_seen, fingerprint_seen,
             revision_current, fingerprint_current, applied, rejection_reason, recorded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                 datetime('now'))",
        params![
            job.id,
            attempt,
            finding_id,
            submission.decision.name(),
            evidence_json(&submission.evidence_ids),
            evidence_json(&submission.preconditions),
            evidence_json(&submission.counterevidence),
            submission.rationale,
            job.commit,
            target.0,
            target.1,
            finding.revision,
            finding.evidence_fingerprint,
            applied,
            rejection_reason,
        ],
    )?;
    Ok(())
}

/// Accept or reject one job's result, exactly as [`Database::finish_job`] reports it.
fn finish_job_row(
    connection: &Connection,
    repository_id: i64,
    id: &str,
    token: &str,
) -> Result<FinishedJob, Error> {
    let job = select_job(connection, repository_id, id)?
        .ok_or_else(|| Error::JobNotFound { id: id.to_owned() })?;
    let candidate_generation: i64 = connection
        .query_row(
            "SELECT generation FROM candidates WHERE repository_id = ?1 AND id = ?2",
            params![repository_id, job.candidate_id.as_str()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::CandidateNotFound {
            id: job.candidate_id.clone(),
        })?;
    let existing: Option<(i64, bool)> = connection
        .query_row(
            "SELECT generation, accepted FROM job_results WHERE job_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let claimant: Option<Option<String>> = connection
        .query_row("SELECT lease_token FROM jobs WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    if claimant.flatten().as_deref() != Some(token) {
        return Err(Error::JobLeaseExpired { id: id.to_owned() });
    }
    if let Some((generation, accepted)) = existing {
        let outcome = if accepted {
            ResultOutcome::Duplicate
        } else {
            ResultOutcome::Rejected {
                job_generation: generation,
                candidate_generation,
            }
        };
        return Ok(FinishedJob {
            job,
            outcome,
            candidate_generation,
        });
    }
    // A claimant that lost its lease may not speak for the job any more, even
    // when nobody has reclaimed it yet.
    let held: Option<bool> = connection
        .query_row(
            "SELECT lease_expires_at IS NOT NULL AND lease_expires_at > datetime('now')
                    AND lease_token = ?2
               FROM jobs WHERE id = ?1",
            params![id, token],
            |row| row.get(0),
        )
        .optional()?;
    if held != Some(true) {
        return Err(Error::JobLeaseExpired { id: id.to_owned() });
    }
    if job.generation != candidate_generation {
        record_rejected_result(connection, id, job.generation, "superseded_generation")?;
        let failed = record_failure(connection, repository_id, id, Some("superseded_generation"))?;
        return Ok(FinishedJob {
            job: failed,
            outcome: ResultOutcome::Rejected {
                job_generation: job.generation,
                candidate_generation,
            },
            candidate_generation,
        });
    }
    connection.execute(
        "INSERT INTO job_results (job_id, generation, accepted, reason, recorded_at)
         VALUES (?1, ?2, 1, NULL, datetime('now'))",
        params![id, job.generation],
    )?;
    connection.execute(
        "UPDATE jobs
            SET state = 'finished', lease_expires_at = NULL,
                failure_reason = NULL, updated_at = datetime('now')
          WHERE repository_id = ?1 AND id = ?2",
        params![repository_id, id],
    )?;
    let finished = select_job(connection, repository_id, id)?
        .ok_or_else(|| Error::JobNotFound { id: id.to_owned() })?;
    Ok(FinishedJob {
        job: finished,
        outcome: ResultOutcome::Accepted,
        candidate_generation,
    })
}

/// Store the rejected result of `id` as history, once per job.
fn record_rejected_result(
    connection: &Connection,
    id: &str,
    generation: i64,
    reason: &str,
) -> Result<(), Error> {
    connection.execute(
        "INSERT INTO job_results (job_id, generation, accepted, reason, recorded_at)
         VALUES (?1, ?2, 0, ?3, datetime('now'))",
        params![id, generation, reason],
    )?;
    Ok(())
}

/// Mark one job failed with `reason`, releasing its lease, and return it.
fn record_failure(
    connection: &Connection,
    repository_id: i64,
    id: &str,
    reason: Option<&str>,
) -> Result<Job, Error> {
    connection.execute(
        "UPDATE jobs
            SET state = 'failed', failure_reason = ?1,
                lease_expires_at = NULL, updated_at = datetime('now')
          WHERE repository_id = ?2 AND id = ?3",
        params![reason, repository_id, id],
    )?;
    select_job(connection, repository_id, id)?
        .ok_or_else(|| Error::JobNotFound { id: id.to_owned() })
}

/// What the engine observes about the change one router job decides on.
///
/// The reads come from the pinned commits — the candidate's base commit and the
/// job's own commit — so a moved `HEAD` changes nothing about an existing job.
/// Nothing here reads the worktree or a reviewer's input.
fn route_evidence(
    worktree: &Path,
    connection: &Connection,
    repository_id: i64,
    job: &Job,
) -> Result<ChangeEvidence, Error> {
    let candidate =
        select_candidate(connection, repository_id, &job.candidate_id)?.ok_or_else(|| {
            Error::CandidateNotFound {
                id: job.candidate_id.clone(),
            }
        })?;
    let base = candidate.base_commit;
    let delta = reviewgraph_core::read_commit_delta(worktree, &base, &job.commit)
        .map_err(Error::CommittedTree)?;
    let base_sources = reviewgraph_core::read_committed_sources(
        worktree,
        &base,
        reviewgraph_core::SOURCE_EXTENSIONS,
    )
    .map_err(Error::CommittedTree)?;
    let head_sources = reviewgraph_core::read_committed_sources(
        worktree,
        &job.commit,
        reviewgraph_core::SOURCE_EXTENSIONS,
    )
    .map_err(Error::CommittedTree)?;
    route::derive(&delta, &base_sources, &head_sources, route::EVIDENCE_DEPTH)
        .map_err(Error::CommittedTree)
}

/// The stored revision row for `commit`, written if this repository has none yet.
///
/// One row per commit is the store's identity for a revision, so every writer that
/// pins a commit goes through here: a candidate's base and a stored graph then share
/// one row instead of two that disagree about the tree.
fn revision_id(
    connection: &Connection,
    repository_id: i64,
    commit: &str,
    tree_sha: &str,
) -> Result<i64, Error> {
    connection.execute(
        "INSERT INTO graph_revisions (repository_id, commit_sha, tree_sha, created_at)
         VALUES (?1, ?2, ?3, datetime('now'))
         ON CONFLICT (repository_id, commit_sha) DO NOTHING",
        params![repository_id, commit, tree_sha],
    )?;
    Ok(connection.query_row(
        "SELECT id FROM graph_revisions WHERE repository_id = ?1 AND commit_sha = ?2",
        params![repository_id, commit],
        |row| row.get(0),
    )?)
}

/// Whether every primary scope of a finding still holds the code it was seen with.
///
/// This is the fact a promotion needs about an open finding's evidence, and it is read
/// the same way a `resolve` reads it: a scope whose committed span hashes to the value
/// it was recorded with still describes the head, and a scope whose code moved — or
/// which this store cannot hash, because it recorded no baseline or the span is gone —
/// does not. An unestablished answer is never "current": FR-14 invalidates what it
/// cannot validate.
fn scope_evidence_current(
    repo: &Path,
    scopes: &[SymbolScope],
    head: &str,
    sources: &mut Option<BTreeMap<String, String>>,
) -> Result<bool, Error> {
    let primaries: Vec<&SymbolScope> = scopes
        .iter()
        .filter(|scope| scope.origin == SYMBOL_PRIMARY)
        .collect();
    if primaries.is_empty() {
        return Ok(false);
    }
    if sources.is_none() {
        *sources = Some(symbol_sources(repo, head).map_err(Error::CommittedTree)?);
    }
    let Some(sources) = sources.as_ref() else {
        return Ok(false);
    };
    for scope in primaries {
        let (Some(seen), Some(text)) = (scope.seen_hash.as_deref(), sources.get(&scope.symbol))
        else {
            return Ok(false);
        };
        if source_hash(repo, text).map_err(Error::CommittedTree)? != seen {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The commit the candidate's branch resolves to now, as an immutable id.
///
/// The candidate's pinned base is fixed, so a judgement or a routing refusal reads
/// the head the branch carries now: a judgement made before a commit is history,
/// not a verdict about the new head.
fn pinned_head(repo: &Path, candidate: &Candidate) -> Result<String, Error> {
    git::rev_parse(repo, &format!("{}^{{commit}}", candidate.branch_ref))?.ok_or_else(|| {
        Error::BranchNotCommit {
            branch: candidate.branch_ref.clone(),
        }
    })
}

/// The depth the coverage surface reads.
///
/// A dependency is the definition identity that changed, not the callers it
/// reaches: the caller graph is what the impact report answers, and no coverage
/// dependency names it.
const COVERAGE_DEPTH: u32 = 1;

/// The concrete change between two commits: the symbol identities and the files.
struct ChangeSurface {
    /// `{file}#{name}` identities, sorted.
    symbols: Vec<String>,
    /// Repository-relative paths, sorted.
    files: Vec<String>,
}

/// Read what changed between two committed trees.
///
/// Both sides are read from Git, so staged, unstaged and untracked worktree state
/// never takes part, and a commit Git cannot read is an error instead of an empty
/// surface.
fn change_surface(repo: &Path, from: &str, to: &str) -> Result<ChangeSurface, Error> {
    let delta =
        reviewgraph_core::read_commit_delta(repo, from, to).map_err(Error::CommittedTree)?;
    let mut files: BTreeSet<String> = BTreeSet::new();
    for file in delta.files() {
        files.insert(file.path().to_owned());
        if let Some(previous) = file.previous_path() {
            files.insert(previous.to_owned());
        }
    }
    let from_sources =
        reviewgraph_core::read_committed_sources(repo, from, reviewgraph_core::SOURCE_EXTENSIONS)
            .map_err(Error::CommittedTree)?;
    let to_sources =
        reviewgraph_core::read_committed_sources(repo, to, reviewgraph_core::SOURCE_EXTENSIONS)
            .map_err(Error::CommittedTree)?;
    let impact = ChangeImpact::between(&from_sources, &to_sources, COVERAGE_DEPTH)
        .map_err(Error::CommittedTree)?;
    let mut symbols: BTreeSet<String> = BTreeSet::new();
    for changed in &impact.changed {
        symbols.insert(symbol_id(&changed.file, &changed.name));
    }
    for moved in &impact.moved {
        symbols.insert(symbol_id(&moved.from_file, &moved.from_name));
        symbols.insert(symbol_id(&moved.to_file, &moved.to_name));
    }
    Ok(ChangeSurface {
        symbols: symbols.into_iter().collect(),
        files: files.into_iter().collect(),
    })
}

/// The dependencies a judgement records: the reviewed change at the scope the
/// check's `invalidation` field declares, plus the file classes the native module that
/// owns the check declares it reads.
///
/// A symbol dependency selects from the reviewed change and nothing else, so
/// `Symbols` means the changed definitions a reader would judge, not every definition
/// in the repository. A file dependency is a path kind and is kind-wide: the unit
/// depends on every file of that kind, so any such file that changes between the
/// judged commit and the pinned head invalidates it. That is why nothing here reads a
/// file's text: what a program reads cannot be known without program analysis, and a
/// scanner that guessed kept leaving stale verdicts current. A kind-wide dependency
/// costs one re-review, and [`Staleness::PathKind`] reports the kind and the files
/// that moved so that cost is visible.
///
/// A check a native module owns reads more than its catalog record declares: the
/// module's own `reads` field names the file classes its analyzer scans (see
/// [`native::ModuleRead`]), and each one becomes a dependency of the judgement, so a
/// scanned source, configuration or artifact file that moves stales the unit instead of
/// leaving the scan current (D7). A module that declares none adds nothing here.
fn declared_dependencies(
    record: &catalog::CheckRecord,
    surface: &ChangeSurface,
) -> (Vec<String>, Vec<String>) {
    let kinds = declared_kinds(record);
    let symbols: Vec<String> = surface
        .symbols
        .iter()
        .filter(|id| symbol_selected(&kinds, id))
        .cloned()
        .collect();
    let mut path_kinds: BTreeSet<&'static str> = kinds
        .iter()
        .flat_map(|kind| kind.path_kinds())
        .map(|kind| kind.name())
        .collect();
    if let Some(definition) = native::module_of_check(record.id) {
        path_kinds.extend(definition.reads().iter().map(|read| read.name()));
    }
    (symbols, path_kinds.into_iter().map(str::to_owned).collect())
}

/// The dependency kinds one check's `invalidation` declarations resolve to.
fn declared_kinds(record: &catalog::CheckRecord) -> BTreeSet<DependencyKind> {
    record
        .invalidation
        .iter()
        .filter_map(|dependency| catalog::dependency_kinds(dependency))
        .flatten()
        .copied()
        .collect()
}

/// Whether one changed definition identity is a dependency of `kinds`.
fn symbol_selected(kinds: &BTreeSet<DependencyKind>, id: &str) -> bool {
    let file = id.rsplit_once('#').map(|(file, _)| file).unwrap_or(id);
    let kinds_of_file = path_kinds(file);
    kinds.iter().any(|kind| match kind {
        DependencyKind::Symbols => true,
        DependencyKind::TestSymbols => kinds_of_file.contains(&PathKind::Test),
        DependencyKind::SourceSymbols => {
            !kinds_of_file.contains(&PathKind::Test)
                && !kinds_of_file.contains(&PathKind::Migration)
                && !kinds_of_file.contains(&PathKind::Format)
        }
        DependencyKind::FormatSymbols => {
            kinds_of_file.contains(&PathKind::Migration)
                || kinds_of_file.contains(&PathKind::Format)
        }
        _ => false,
    })
}

/// Whether two judgements record the same thing, so a repeat writes nothing.
///
/// The module facts are part of what a judgement records: a unit a disable invalidated,
/// or one judged under an earlier module version, is judged again by the same
/// submission instead of staying invalidated because nothing else about it moved.
fn same_judgement(stored: &CoverageJudgement, submitted: &CoverageJudgement) -> bool {
    stored.check_version == submitted.check_version
        && stored.judged_commit == submitted.judged_commit
        && stored.outcome == submitted.outcome
        && stored.reason == submitted.reason
        && stored.missing == submitted.missing
        && stored.evidence == submitted.evidence
        && stored.symbols == submitted.symbols
        && stored.path_kinds == submitted.path_kinds
        && stored.module_version == submitted.module_version
        && stored.module_invalidated_reason == submitted.module_invalidated_reason
}

/// Every current judgement of one candidate, in check order, with its row id.
fn select_coverage_judgements(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
) -> Result<Vec<(i64, CoverageJudgement)>, Error> {
    let mut statement = connection.prepare(
        "SELECT id, check_id, check_version, judged_commit, outcome, reason, missing,
                recorded_at, module_version, module_invalidated_reason
           FROM coverage_units
          WHERE repository_id = ?1 AND candidate_id = ?2
          ORDER BY check_id",
    )?;
    let rows = statement
        .query_map(params![repository_id, candidate_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<u32>>(8)?,
                row.get::<_, Option<String>>(9)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut judgements = Vec::with_capacity(rows.len());
    for (
        unit_id,
        check,
        check_version,
        judged_commit,
        outcome,
        reason,
        missing,
        recorded_at,
        module_version,
        module_invalidated_reason,
    ) in rows
    {
        let symbols = stored_coverage_dependencies(connection, unit_id)?;
        let path_kinds = stored_coverage_path_kinds(connection, unit_id)?;
        let evidence = stored_coverage_evidence(connection, "coverage_evidence", unit_id)?;
        judgements.push((
            unit_id,
            CoverageJudgement {
                candidate_id: candidate_id.to_owned(),
                check,
                check_version,
                judged_commit,
                outcome: stored_outcome(outcome),
                reason,
                missing,
                evidence,
                symbols,
                path_kinds,
                module_version,
                module_invalidated_reason,
                recorded_at,
            },
        ));
    }
    Ok(judgements)
}

/// One current judgement of one check for one candidate, with its row id.
fn select_coverage_judgement(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
    check: &str,
) -> Result<Option<(i64, CoverageJudgement)>, Error> {
    Ok(
        select_coverage_judgements(connection, repository_id, candidate_id)?
            .into_iter()
            .find(|(_, judgement)| judgement.check == check),
    )
}

/// The verification state a stored row spells.
///
/// The column's check constraint keeps the value closed, exactly as it keeps a
/// coverage outcome closed, so a row this build wrote always parses.
fn stored_verification_status(name: &str) -> VerificationStatus {
    VerificationStatus::parse(name)
        .expect("the store's check constraint keeps the verification status closed")
}

/// The outcome a stored row spells, or `None` for an unreviewed unit.
fn stored_outcome(outcome: Option<String>) -> Option<Outcome> {
    outcome.as_deref().map(|name| {
        Outcome::from_name(name).expect("the store's check constraint keeps the outcome closed")
    })
}

/// Any judgement kept in the history tables for one unit that records `submitted`.
///
/// Every history row is compared, not merely the newest one: a judgement the unit
/// already holds is idempotent however many other judgements superseded it since, so
/// a retry cannot grow the history with a copy of what is already there.
fn matching_coverage_history(
    connection: &Connection,
    repository_id: i64,
    candidate_id: &str,
    check: &str,
    submitted: &CoverageJudgement,
) -> Result<Option<CoverageJudgement>, Error> {
    let mut statement = connection.prepare(
        "SELECT id, check_version, judged_commit, outcome, reason, missing, recorded_at
           FROM coverage_history
          WHERE repository_id = ?1 AND candidate_id = ?2 AND check_id = ?3
          ORDER BY id",
    )?;
    let rows = statement
        .query_map(params![repository_id, candidate_id, check], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (history_id, check_version, judged_commit, outcome, reason, missing, recorded_at) in rows {
        let outcome = stored_outcome(outcome);
        if check_version != submitted.check_version
            || judged_commit != submitted.judged_commit
            || outcome != submitted.outcome
            || reason != submitted.reason
            || missing != submitted.missing
        {
            continue;
        }
        let symbols = stored_coverage_history_symbols(connection, history_id)?;
        let path_kinds = stored_coverage_history_path_kinds(connection, history_id)?;
        let evidence =
            stored_coverage_evidence(connection, "coverage_history_evidence", history_id)?;
        if symbols != submitted.symbols
            || path_kinds != submitted.path_kinds
            || evidence != submitted.evidence
        {
            continue;
        }
        return Ok(Some(CoverageJudgement {
            candidate_id: candidate_id.to_owned(),
            check: check.to_owned(),
            check_version,
            judged_commit,
            outcome,
            reason,
            missing,
            evidence,
            symbols,
            path_kinds,
            // A history row keeps what the judgement said, not the module state it was
            // made under, so these are not part of what repeats or reports.
            module_version: None,
            module_invalidated_reason: None,
            recorded_at,
        }));
    }
    Ok(None)
}

/// The symbol dependencies recorded for one coverage row.
fn stored_coverage_dependencies(connection: &Connection, owner: i64) -> Result<Vec<String>, Error> {
    stored_coverage_kind(
        connection,
        "coverage_dependencies",
        "unit_id",
        owner,
        "symbol",
    )
}

/// The path kinds recorded for one coverage row.
fn stored_coverage_path_kinds(connection: &Connection, owner: i64) -> Result<Vec<String>, Error> {
    stored_coverage_kind(
        connection,
        "coverage_dependencies",
        "unit_id",
        owner,
        "path_kind",
    )
}

/// The symbol dependencies recorded for one history row.
///
/// A history row's dependencies are its own: reading the current unit's rows would
/// borrow another judgement's symbols, and a unit with no current row has none to
/// borrow, which made every historical-only duplicate look new.
fn stored_coverage_history_symbols(
    connection: &Connection,
    owner: i64,
) -> Result<Vec<String>, Error> {
    stored_coverage_kind(
        connection,
        "coverage_history_dependencies",
        "history_id",
        owner,
        "symbol",
    )
}

/// The path kinds recorded for one history row.
fn stored_coverage_history_path_kinds(
    connection: &Connection,
    owner: i64,
) -> Result<Vec<String>, Error> {
    stored_coverage_kind(
        connection,
        "coverage_history_dependencies",
        "history_id",
        owner,
        "path_kind",
    )
}

/// One kind of recorded dependency for a coverage or history row.
fn stored_coverage_kind(
    connection: &Connection,
    table: &str,
    owner: &str,
    id: i64,
    kind: &str,
) -> Result<Vec<String>, Error> {
    let mut statement = connection.prepare(&format!(
        "SELECT value FROM {table} WHERE {owner} = ?1 AND kind = ?2 ORDER BY position"
    ))?;
    let rows = statement.query_map(params![id, kind], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The evidence ids recorded for one coverage or history row.
fn stored_coverage_evidence(
    connection: &Connection,
    table: &str,
    id: i64,
) -> Result<Vec<String>, Error> {
    let owner = if table == "coverage_evidence" {
        "unit_id"
    } else {
        "history_id"
    };
    let mut statement = connection.prepare(&format!(
        "SELECT evidence_id FROM {table} WHERE {owner} = ?1 ORDER BY position"
    ))?;
    let rows = statement.query_map([id], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Insert one judgement into the history tables.
fn insert_coverage_history(
    connection: &Connection,
    repository_id: i64,
    superseded_by: Option<i64>,
    judgement: &CoverageJudgement,
) -> Result<i64, Error> {
    connection.execute(
        "INSERT INTO coverage_history
            (repository_id, candidate_id, check_id, check_version, judged_commit, outcome,
             reason, missing, recorded_at, superseded_by, superseded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                 CASE WHEN ?10 IS NULL THEN NULL ELSE datetime('now') END)",
        params![
            repository_id,
            judgement.candidate_id,
            judgement.check,
            judgement.check_version,
            judgement.judged_commit,
            judgement.outcome.map(Outcome::as_str),
            judgement.reason,
            judgement.missing,
            judgement.recorded_at,
            superseded_by
        ],
    )?;
    let history_id = connection.last_insert_rowid();
    insert_coverage_children(
        connection,
        "coverage_history_dependencies",
        "coverage_history_evidence",
        history_id,
        judgement,
    )?;
    Ok(history_id)
}

/// Replace the dependencies and evidence of one current coverage row.
fn replace_coverage_children(
    connection: &Connection,
    unit_id: i64,
    judgement: &CoverageJudgement,
) -> Result<(), Error> {
    // The previous judgement is already in the history tables, so its children are
    // replaced together with the row they describe.
    connection.execute(
        "DELETE FROM coverage_dependencies WHERE unit_id = ?1",
        [unit_id],
    )?;
    connection.execute(
        "DELETE FROM coverage_evidence WHERE unit_id = ?1",
        [unit_id],
    )?;
    insert_coverage_children(
        connection,
        "coverage_dependencies",
        "coverage_evidence",
        unit_id,
        judgement,
    )
}

/// The reviewed change one piece of evidence has to touch.
///
/// This is the one rule every path that reads evidence applies, so a `passed`
/// judgement or a new finding rests on something the change actually shows:
///
/// - a `<commit>:<path>` citation names the judged revision and no other, and a path
///   that is source code the change shows or a kind the check declares; a bare
///   `<commit>` names no path and is refused;
/// - a stored identifier was recorded at the judged commit and is bound to a symbol
///   the change shows, or to a changed file of a kind the check declares;
/// - a catalog label is accepted only when the check's own record declares it,
///   because the catalog names it.
///
/// A path of a declared kind is evidence even when this change does not show it, since
/// the check's own record says it reads that kind. Anything else has to be source code
/// the change shows: a touched note is not what a behavior judgement reads.
///
/// The set the record requires is checked beside each item: a claim that names only
/// some of what its check asks for is refused and told which entries are missing.
///
/// The engine checks that the required evidence is *present* and touches the change,
/// not that it proves the claim, and it does not judge whether the right file was
/// cited for a check. Sufficiency stays the reviewer's judgement, and the independent
/// challenge of a finding is W7.
struct EvidenceScope<'a> {
    /// Store the findings' own evidence is read from.
    connection: &'a Connection,
    /// Repository row the findings belong to.
    repository_id: i64,
    /// Repository the commits are read from.
    repo: &'a Path,
    /// Candidate the judgement or finding belongs to.
    candidate: &'a str,
    /// The revision the change is reviewed at.
    commit: &'a str,
    /// What the candidate's range changes.
    surface: &'a ChangeSurface,
    /// The check the evidence is judged for, when the submission names one.
    record: Option<&'a catalog::CheckRecord>,
}

impl EvidenceScope<'_> {
    /// Why this evidence id does not touch the reviewed change, if it does not.
    fn refusal(&self, evidence_id: &str) -> Result<Option<String>, Error> {
        // The shape decides first: an id with a colon claims a citation of a revision
        // and a path, an id that is only hex claims a citation of a revision, and
        // anything else is a name the rows below decide. A colon-bearing id whose
        // first half is not a commit is a citation that names no revision, so it is
        // refused as one instead of being read as an opaque label.
        if let Some((sha, path)) = commit_path_shape(evidence_id) {
            let Some(cited) = self.cited_commit(sha)? else {
                return Ok(Some(format!(
                    "{COVERAGE_EVIDENCE_NOT_AT_COMMIT_PREFIX}{evidence_id}"
                )));
            };
            let entry = commit_entry(self.repo, &cited, path).map_err(Error::CommittedTree)?;
            if !plain_path(path)
                || !entry.is_some_and(|entry| entry.path == path && entry.is_regular_file())
            {
                return Ok(Some(format!(
                    "{COVERAGE_UNKNOWN_EVIDENCE_PREFIX}{evidence_id}"
                )));
            }
            return Ok(self.cited_path_refusal(evidence_id, path));
        }
        if commit_reference(evidence_id) {
            // A revision with no path names where to look and nothing to read.
            return Ok(Some(format!(
                "{COVERAGE_EVIDENCE_NO_PATH_PREFIX}{evidence_id}: a citation names a revision and a path, and this one names no path"
            )));
        }
        let declared = |check: &catalog::CheckRecord| {
            check
                .evidence_required
                .iter()
                .any(|evidence| evidence.id == evidence_id)
        };
        if self.record.is_some_and(declared) {
            return Ok(None);
        }
        let carriers = stored_evidence_rows(self.connection, self.repository_id, evidence_id)?;
        let mine: Vec<&StoredEvidence> = carriers
            .iter()
            .filter(|row| row.candidate == self.candidate)
            .collect();
        if !mine.is_empty() {
            let touching = mine.iter().any(|row| {
                row.first_seen_commit == self.commit
                    && row
                        .symbol
                        .as_deref()
                        .is_some_and(|symbol| self.binds_symbol(symbol))
            });
            if touching {
                return Ok(None);
            }
            return Ok(Some(format!(
                "{COVERAGE_EVIDENCE_NOT_IN_CHANGE_PREFIX}{evidence_id}: {}",
                self.stored_why(&mine)
            )));
        }
        if !carriers.is_empty() {
            return Ok(Some(format!(
                "{COVERAGE_EVIDENCE_OTHER_CANDIDATE_PREFIX}{evidence_id}"
            )));
        }
        let own = self.record.map(|record| record.id);
        if catalog::CHECKS
            .iter()
            .any(|other| Some(other.id) != own && declared(other))
        {
            return Ok(Some(format!(
                "{COVERAGE_EVIDENCE_OTHER_CHECK_PREFIX}{evidence_id}"
            )));
        }
        Ok(Some(format!(
            "{COVERAGE_UNKNOWN_EVIDENCE_PREFIX}{evidence_id}"
        )))
    }

    /// The judged revision, when `sha` names it and nothing else.
    ///
    /// A full-length id is compared with the judged revision directly. An abbreviation
    /// is resolved as an object prefix and must name exactly one object, which has to
    /// be the judged revision. Any other commit — the candidate's base included — is a
    /// different revision: it can give context, but it cannot be the sole evidence of
    /// how the judged head behaves.
    fn cited_commit(&self, sha: &str) -> Result<Option<String>, Error> {
        if !commit_reference(sha) {
            return Ok(None);
        }
        if sha.len() >= self.commit.len() && sha.eq_ignore_ascii_case(self.commit) {
            return Ok(Some(self.commit.to_owned()));
        }
        let named = objects(self.repo, sha).map_err(Error::CommittedTree)?;
        Ok((named.len() == 1 && named[0] == self.commit).then_some(self.commit.to_owned()))
    }

    /// Why one cited path is not evidence for the judged check, if it is not.
    ///
    /// A path of a kind the check declares is evidence wherever it sits, because the
    /// catalog names that kind as what the check reads. Otherwise only source code the
    /// reviewed change shows is evidence: a touched note, data file or configuration
    /// the check does not declare says nothing about what the check judges.
    fn cited_path_refusal(&self, evidence_id: &str, path: &str) -> Option<String> {
        if self.declared_path_kind(path) {
            return None;
        }
        if reviewgraph_core::paths::is_source_code(path) {
            if self.surface.files.iter().any(|changed| changed == path) {
                return None;
            }
            return Some(format!(
                "{COVERAGE_EVIDENCE_NOT_IN_CHANGE_PREFIX}{evidence_id}: `{path}` is not part of the reviewed change"
            ));
        }
        Some(format!(
            "{COVERAGE_EVIDENCE_KIND_PREFIX}{evidence_id}: `{path}` is not source code and the check declares no such kind"
        ))
    }

    /// Why the submission does not name every piece of evidence its check requires.
    ///
    /// Each `evidence_required` entry is one requirement, satisfied by naming its
    /// label. A citation of a file the change shows is a valid item, but it is not the
    /// evidence a check's row states, so it does not stand in for that entry. The limit
    /// is the one the whole rule carries: the engine checks that the required evidence
    /// is present, not that it proves the claim, and it does not judge whether the right
    /// file was cited for a check. That stays the reviewer's judgement, and challenging
    /// it independently is W7.
    fn requirements_refusal(&self, evidence: &[&str]) -> Option<String> {
        let record = self.record?;
        let missing: Vec<&str> = reviewgraph_core::catalog::required_evidence(record)
            .into_iter()
            .filter(|label| !evidence.contains(label))
            .collect();
        (!missing.is_empty()).then(|| {
            format!(
                "{COVERAGE_EVIDENCE_REQUIRED_PREFIX}{}: missing {}",
                record.id,
                missing.join(", ")
            )
        })
    }

    /// Whether `path` is a kind the judged check's record declares.
    fn declared_path_kind(&self, path: &str) -> bool {
        let Some(record) = self.record else {
            return false;
        };
        let declared: BTreeSet<&'static str> = declared_kinds(record)
            .iter()
            .flat_map(|kind| kind.path_kinds())
            .map(|kind| kind.name())
            .collect();
        reviewgraph_core::paths::path_kinds(path)
            .iter()
            .any(|kind| declared.contains(kind.name()))
    }

    /// Whether a stored finding's scope is shown by the reviewed change.
    ///
    /// A symbol the change shows is the change. A symbol of an unchanged definition is
    /// not, even when its file changed: accepting it made an untouched neighbour of
    /// the reviewed code count as the reviewed code. A changed file of a kind the check
    /// declares is the one exception, because the check's own record says it reads that
    /// kind.
    fn binds_symbol(&self, symbol: &str) -> bool {
        if self.surface.symbols.iter().any(|changed| changed == symbol) {
            return true;
        }
        scope_file(symbol).is_some_and(|file| {
            self.declared_path_kind(file)
                && self.surface.files.iter().any(|changed| changed == file)
        })
    }

    /// Why a stored identifier of this candidate does not touch the change.
    fn stored_why(&self, mine: &[&StoredEvidence]) -> String {
        match mine.iter().find(|row| row.first_seen_commit != self.commit) {
            Some(row) => format!(
                "recorded at `{}`, not the judged commit `{}`",
                row.first_seen_commit, self.commit
            ),
            None => {
                "bound to no symbol the reviewed change shows, and no file of a kind the check declares"
                    .to_owned()
            }
        }
    }
}

/// One stored evidence identifier with the finding that carries it.
struct StoredEvidence {
    /// The candidate whose finding carries the identifier.
    candidate: String,
    /// The commit the finding was first seen at.
    first_seen_commit: String,
    /// One `{file}#{name}` scope of the finding, when it records any.
    symbol: Option<String>,
}

/// Every stored row that carries one evidence identifier, with its finding's scope.
fn stored_evidence_rows(
    connection: &Connection,
    repository_id: i64,
    evidence_id: &str,
) -> Result<Vec<StoredEvidence>, Error> {
    let mut statement = connection.prepare(
        "SELECT findings.candidate_id, findings.first_seen_commit, finding_symbols.symbol_id
           FROM finding_evidence
           JOIN findings ON findings.id = finding_evidence.finding_id
           LEFT JOIN finding_symbols ON finding_symbols.finding_id = findings.id
          WHERE findings.repository_id = ?1 AND finding_evidence.evidence_id = ?2
          ORDER BY findings.id, finding_symbols.position",
    )?;
    let rows = statement.query_map(params![repository_id, evidence_id], |row| {
        Ok(StoredEvidence {
            candidate: row.get(0)?,
            first_seen_commit: row.get(1)?,
            symbol: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Insert the dependency and evidence rows of one coverage or history row.
fn insert_coverage_children(
    connection: &Connection,
    dependency_table: &str,
    evidence_table: &str,
    owner: i64,
    judgement: &CoverageJudgement,
) -> Result<(), Error> {
    let owner_column = if dependency_table == "coverage_dependencies" {
        "unit_id"
    } else {
        "history_id"
    };
    let dependency_sql = format!(
        "INSERT INTO {dependency_table} ({owner_column}, position, kind, value)
         VALUES (?1, ?2, ?3, ?4)"
    );
    let mut position = 0i64;
    for (kind, values) in [
        ("symbol", &judgement.symbols),
        ("path_kind", &judgement.path_kinds),
    ] {
        for value in values {
            connection.execute(&dependency_sql, params![owner, position, kind, value])?;
            position += 1;
        }
    }
    let evidence_sql = format!(
        "INSERT INTO {evidence_table} ({owner_column}, position, evidence_id)
         VALUES (?1, ?2, ?3)"
    );
    for (position, evidence) in judgement.evidence.iter().enumerate() {
        connection.execute(&evidence_sql, params![owner, position as i64, evidence])?;
    }
    Ok(())
}

/// Why a recorded judgement no longer describes `head`, if it no longer does.
///
/// An unreviewed unit has nothing to invalidate. A judged one is stale when the
/// check's own definition version moved (the digest of what it asks, so editing one
/// check moves only its units), when the module that owns the check no longer stands
/// behind that judgement, or when a recorded dependency changed between the commit it
/// was judged at and `head`.
///
/// The module facts come from where each of them lives: the module's enablement is a
/// repository fact, and the version the unit was judged under and a disable that
/// invalidated it are facts the unit's own row holds for its candidate. A judgement in
/// one candidate is therefore never revived by a run in another.
///
/// A symbol dependency is the exact identity that changed. A file dependency is a path
/// kind or, for a native module that reads source code, the source class itself, so it
/// is stale as soon as any changed file shows what the unit records, whether or not the
/// judged change contained it and whether or not any code reads it. The first recorded
/// dependency that moved is reported — dependencies are recorded in name order, so the
/// answer is stable between reads — together with every changed file of it, so a reader
/// sees the whole cost of the dependency.
fn coverage_staleness(
    repo: &Path,
    judgement: &CoverageJudgement,
    head: &str,
    modules: &BTreeMap<&'static str, ModuleState>,
    surfaces: &mut BTreeMap<String, ChangeSurface>,
) -> Result<Option<Staleness>, Error> {
    if judgement.outcome.is_none() {
        return Ok(None);
    }
    let Some(record) = catalog::get(&judgement.check) else {
        // A check this build no longer installs cannot judge anything current.
        return Ok(Some(Staleness::Retired {
            judged: judgement.check_version.clone(),
        }));
    };
    if record.version() != judgement.check_version {
        return Ok(Some(Staleness::CheckVersion {
            judged: judgement.check_version.clone(),
            installed: record.version(),
        }));
    }
    // The module's own state is the second definition a judgement of its checks rests
    // on, and it splits into two kinds of fact. Whether the module may run here is a
    // repository fact (D5): a disabled module stands behind no judgement, so every unit
    // of the checks it owns is stale whatever candidate made it. The version the unit
    // was judged under and a disable that invalidated it are facts about that unit and
    // that candidate alone, so they are read from the unit's own row (D7): a run, or a
    // lifecycle change, in another candidate cannot move them.
    if let Some(definition) = native::module_of_check(&judgement.check)
        && let Some(state) = modules.get(definition.id().as_str())
    {
        let module = definition.id().as_str().to_owned();
        if !state.enabled {
            let computed = native::result(definition, state);
            return Ok(Some(Staleness::ModuleInvalidated {
                module,
                status: computed.status,
                reason: computed.reason.unwrap_or_default(),
            }));
        }
        if let Some(reason) = judgement.module_invalidated_reason.clone() {
            return Ok(Some(Staleness::ModuleInvalidated {
                module,
                status: ModuleStatus::Stale,
                reason,
            }));
        }
        // A unit records the module version it was judged under, and a unit written
        // before the store kept that fact has none. An unknown version is not a current
        // one: nothing says which analyzer judged it, so it is judged again rather than
        // read as current through the version the registry happens to hold now.
        let Some(judged) = judgement.module_version else {
            return Ok(Some(Staleness::ModuleUntracked { module }));
        };
        if judged != definition.version() {
            return Ok(Some(Staleness::ModuleVersion {
                module,
                recorded: judged,
                declared: definition.version(),
            }));
        }
    }
    if judgement.judged_commit == head {
        return Ok(None);
    }
    if !surfaces.contains_key(&judgement.judged_commit) {
        let surface = change_surface(repo, &judgement.judged_commit, head)?;
        surfaces.insert(judgement.judged_commit.clone(), surface);
    }
    let surface = &surfaces[&judgement.judged_commit];
    let mut moved: Vec<(ModuleRead, Vec<String>)> = Vec::new();
    for recorded in &judgement.path_kinds {
        let Some(read) = ModuleRead::from_name(recorded) else {
            // A name this build no longer knows cannot match a changed file; a stored
            // row from an older build is stale through its check version instead.
            continue;
        };
        let files: Vec<String> = surface
            .files
            .iter()
            .filter(|path| read.matches(path))
            .cloned()
            .collect();
        if !files.is_empty() {
            moved.push((read, files));
        }
    }
    // A file carries several dependencies, so `config/slo.yaml` moves `slo` and
    // `configuration` at once and a source file that is also a fixture moves `source`
    // and `fixture`. Report the most specific one, because naming the broad dependency
    // alone hides which scope the judgement actually lost.
    if let Some((read, files)) = moved.into_iter().max_by_key(|(read, _)| specificity(*read)) {
        return Ok(Some(match read {
            ModuleRead::Source => Staleness::SourceFiles { files },
            ModuleRead::Kind(kind) => Staleness::PathKind { kind, files },
        }));
    }
    if let Some(id) = surface
        .symbols
        .iter()
        .find(|id| judgement.symbols.iter().any(|recorded| recorded == *id))
    {
        return Ok(Some(Staleness::Symbol { id: id.clone() }));
    }
    Ok(None)
}

/// The first check a plan names whose recorded coverage is stale at the head.
struct StaleCoverage {
    check: String,
    staleness: Staleness,
}

impl StaleCoverage {
    /// The stable refusal, naming the check and what moved.
    fn message(&self) -> String {
        format!(
            "check `{}` has stale coverage: {}",
            self.check,
            self.staleness.message()
        )
    }
}

/// The first check `plan` names whose coverage for its candidate is stale.
///
/// A check with no current judgement is unreviewed and routable: that is what
/// routing is for. Only a judgement that no longer describes the head blocks it.
fn stale_coverage(
    connection: &Connection,
    repo: &Path,
    repository_id: i64,
    job: &Job,
    plan: &RoutingPlan,
) -> Result<Option<StaleCoverage>, Error> {
    let candidate =
        select_candidate(connection, repository_id, &job.candidate_id)?.ok_or_else(|| {
            Error::CandidateNotFound {
                id: job.candidate_id.clone(),
            }
        })?;
    let head = pinned_head(repo, &candidate)?;
    let modules = recorded_modules(connection, repository_id)?;
    let mut surfaces = BTreeMap::new();
    for review in &plan.reviews {
        for check in &review.checks {
            let Some((_, judgement)) =
                select_coverage_judgement(connection, repository_id, &job.candidate_id, check)?
            else {
                continue;
            };
            if let Some(staleness) =
                coverage_staleness(repo, &judgement, &head, &modules, &mut surfaces)?
            {
                return Ok(Some(StaleCoverage {
                    check: check.clone(),
                    staleness,
                }));
            }
        }
    }
    Ok(None)
}

/// Record one refused plan, so the refusal stays in history without becoming a
/// decision.
fn record_route_refusal(
    connection: &Connection,
    repository_id: i64,
    job: &Job,
    generation: i64,
    check: &str,
    reason: &str,
) -> Result<(), Error> {
    // A refusal that repeats the previous one for this claim and plan writes
    // nothing: the answer is the same one, and repeating it must not grow the
    // history a router could otherwise inflate by resubmitting.
    let previous: Option<(String, String)> = connection
        .query_row(
            "SELECT check_id, reason FROM routing_refusals
              WHERE repository_id = ?1 AND job_id = ?2 ORDER BY id DESC LIMIT 1",
            params![repository_id, job.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if previous == Some((check.to_owned(), reason.to_owned())) {
        return Ok(());
    }
    connection.execute(
        "INSERT INTO routing_refusals
            (repository_id, job_id, candidate_id, commit_sha, generation, check_id, reason, recorded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, datetime('now'))",
        params![
            repository_id,
            job.id,
            job.candidate_id,
            job.commit,
            generation,
            check,
            reason
        ],
    )?;
    Ok(())
}

/// Record what the decision rests on: the engine's reads first, then the
/// declarations that survived them.
fn record_observations(
    connection: &Connection,
    decision_id: i64,
    derived: &ChangeEvidence,
    plan: &RoutingPlan,
) -> Result<Vec<RouteObservation>, Error> {
    let mut observations = Vec::new();
    for observation in derived.observations() {
        let position = observations.len() as i64;
        connection.execute(
            "INSERT INTO routing_observations
                (decision_id, position, observation, source, reason)
             VALUES (?1, ?2, ?3, ?4, NULL)",
            params![
                decision_id,
                position,
                observation.name(),
                ObservationSource::Derived.name()
            ],
        )?;
        observations.push(RouteObservation {
            observation: observation.name().to_owned(),
            source: ObservationSource::Derived,
            reason: None,
        });
    }
    for entry in route::effective_declarations(plan, derived) {
        let position = observations.len() as i64;
        connection.execute(
            "INSERT INTO routing_observations
                (decision_id, position, observation, source, reason)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                decision_id,
                position,
                entry.observation.name(),
                ObservationSource::Declared.name(),
                entry.reason
            ],
        )?;
        observations.push(RouteObservation {
            observation: entry.observation.name().to_owned(),
            source: ObservationSource::Declared,
            reason: Some(entry.reason.clone()),
        });
    }
    Ok(observations)
}

/// The observations one stored decision rests on, in decision order.
fn stored_observations(
    connection: &Connection,
    decision_id: i64,
) -> Result<Vec<RouteObservation>, Error> {
    let mut observations = Vec::new();
    let mut statement = connection.prepare(
        "SELECT observation, source, reason FROM routing_observations
          WHERE decision_id = ?1 ORDER BY position",
    )?;
    let mut rows = statement.query([decision_id])?;
    while let Some(row) = rows.next()? {
        let observation: String = row.get(0)?;
        let source: String = row.get(1)?;
        let reason: Option<String> = row.get(2)?;
        observations.push(RouteObservation {
            observation,
            source: ObservationSource::parse(&source)
                .expect("the store's check constraint keeps the source closed"),
            reason,
        });
    }
    Ok(observations)
}

/// The declarations a plan records: the ones the engine did not read for it.
fn submitted_declarations(plan: &RoutingPlan, derived: &ChangeEvidence) -> Vec<(String, String)> {
    route::effective_declarations(plan, derived)
        .map(|entry| (entry.observation.name().to_owned(), entry.reason.clone()))
        .collect()
}

/// The declarations one stored decision recorded, in decision order.
fn stored_declarations(
    connection: &Connection,
    decision_id: i64,
) -> Result<Vec<(String, String)>, Error> {
    let mut statement = connection.prepare(
        "SELECT observation, reason FROM routing_observations
          WHERE decision_id = ?1 AND source = 'declared' ORDER BY position",
    )?;
    let rows = statement.query_map([decision_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Record that a router job spent its attempts without choosing any lens.
fn mark_routing_incomplete(
    connection: &Connection,
    repository_id: i64,
    job: &Job,
) -> Result<Job, Error> {
    record_rejected_result(connection, &job.id, job.generation, ROUTING_INCOMPLETE)?;
    record_failure(connection, repository_id, &job.id, Some(ROUTING_INCOMPLETE))
}

/// The routing decision stored for `job`, with every review job it owns.
fn select_routed(
    connection: &Connection,
    repository_id: i64,
    job: &Job,
) -> Result<Option<RoutedPlan>, Error> {
    let Some((decision_id, risk)) = routing_decision(connection, repository_id, &job.id)? else {
        return Ok(None);
    };
    let rows: Vec<(i64, String, Option<String>, String)> = connection
        .prepare(
            "SELECT position, lens, reason, job_id FROM routing_reviews
              WHERE decision_id = ?1 ORDER BY position",
        )?
        .query_map([decision_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut reviews = Vec::with_capacity(rows.len());
    for (position, lens, reason, job_id) in rows {
        reviews.push(RoutedReview {
            lens,
            job_id,
            checks: routed_values(
                connection,
                "routing_checks",
                "check_id",
                decision_id,
                position,
            )?,
            symbols: routed_values(
                connection,
                "routing_symbols",
                "symbol_id",
                decision_id,
                position,
            )?,
            reason,
        });
    }
    let skipped = connection
        .prepare(
            "SELECT lens, reason FROM routing_skipped WHERE decision_id = ?1 ORDER BY position",
        )?
        .query_map([decision_id], |row| {
            Ok(SkippedLens {
                lens: row.get(0)?,
                reason: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some(RoutedPlan {
        job: job.clone(),
        risk,
        reviews,
        skipped,
        observations: stored_observations(connection, decision_id)?,
        duplicate: true,
    }))
}

/// The decision stored for one router job: its row and the risk it recorded.
fn routing_decision(
    connection: &Connection,
    repository_id: i64,
    job_id: &str,
) -> Result<Option<(i64, String)>, Error> {
    Ok(connection
        .query_row(
            "SELECT id, risk FROM routing_decisions WHERE repository_id = ?1 AND job_id = ?2",
            params![repository_id, job_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?)
}

/// The ordered values one recorded review carries in `table`.
///
/// `table` and `column` are always literals from this module.
fn routed_values(
    connection: &Connection,
    table: &str,
    column: &str,
    decision_id: i64,
    review_position: i64,
) -> Result<Vec<String>, Error> {
    let mut statement = connection.prepare(&format!(
        "SELECT {column} FROM {table}
          WHERE decision_id = ?1 AND review_position = ?2 ORDER BY position"
    ))?;
    let values = statement.query_map(params![decision_id, review_position], |row| row.get(0))?;
    Ok(values.collect::<rusqlite::Result<_>>()?)
}

/// Jobs that are due now: never claimed, or claimed under a lease that ended.
fn due_jobs(connection: &Connection, repository_id: i64) -> Result<Vec<Job>, Error> {
    let statement = format!(
        "{JOB_SELECT}
         WHERE repository_id = ?1
           AND (state = 'queued'
                OR (state = 'claimed' AND lease_expires_at IS NOT NULL
                    AND lease_expires_at <= datetime('now')))
         ORDER BY created_at, rowid"
    );
    let mut prepared = connection.prepare(&statement)?;
    let rows = prepared.query_map([repository_id], job_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// A branch name as supplied, expanded to its full symbolic ref name.
fn full_branch_ref(name: &str) -> String {
    if name.starts_with("refs/") {
        name.to_owned()
    } else {
        format!("refs/heads/{name}")
    }
}

/// Mint a version 4 UUID from SQLite's random bytes: no dependency, no process.
fn mint_uuid(connection: &Connection) -> Result<String, Error> {
    let random: Vec<u8> = connection.query_row("SELECT randomblob(16)", [], |row| row.get(0))?;
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&random[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    let mut id = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        id.push_str(&format!("{byte:02x}"));
    }
    Ok(id)
}

/// Common Git directory of the repository containing `repo`.
pub fn common_directory(repo: &Path) -> Result<PathBuf, Error> {
    git::common_dir(repo)
}

/// Absolute path of the store directory this crate uses for `repo`, existing or not.
pub fn store_directory(repo: &Path) -> Result<PathBuf, Error> {
    Ok(git::common_dir(repo)?.join(STORE_DIRECTORY))
}

/// Absolute path of the store this crate would use for `repo`, existing or not.
pub fn database_path(repo: &Path) -> Result<PathBuf, Error> {
    Ok(git::common_dir(repo)?
        .join(STORE_DIRECTORY)
        .join(DATABASE_FILE))
}

/// The most rows this build reads from one table of a persisted structural graph.
///
/// The bound exists so a surface report of a very large graph finishes: the caller states the
/// bound and names the tables it cut, so reaching it costs a stated gap and never a silent
/// truncation of the edge set.
pub const MAX_GRAPH_ROWS: usize = 20_000;

/// One stored definition of a persisted structural graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDefinition {
    /// Repository-relative path of the file holding the definition.
    pub path: String,
    /// Name of the definition.
    pub name: String,
    /// Element kind, `module` for a file namespace symbol.
    pub kind: String,
    /// 1-based line the definition starts on.
    pub line: usize,
    /// Byte offset where the definition starts in its committed file.
    pub span_start: usize,
    /// Byte offset where the definition ends in its committed file.
    pub span_end: usize,
}

/// One stored resolved call edge of a persisted structural graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCall {
    /// Path of the file holding the calling definition.
    pub caller_path: String,
    /// Name of the calling definition.
    pub caller_name: String,
    /// 1-based line of the calling definition.
    pub caller_line: usize,
    /// Path of the file holding the called definition.
    pub callee_path: String,
    /// Name of the called definition.
    pub callee_name: String,
    /// The confidence tier the resolver recorded.
    pub confidence: String,
}

/// One stored call site that produced no resolved call edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCallSite {
    /// Path of the file holding the call site.
    pub path: String,
    /// The callee name exactly as written at the call site.
    pub name: String,
    /// 1-based line of the call site.
    pub line: usize,
}

/// The persisted structural graph of one commit, as its three tables hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredGraph {
    /// The commit the graph revision is stored for.
    pub commit: String,
    /// The stored definitions, in path, name and line order.
    pub definitions: Vec<StoredDefinition>,
    /// The stored resolved calls, in caller and callee order.
    pub calls: Vec<StoredCall>,
    /// The stored unresolved call sites, in path, name and line order.
    pub unresolved: Vec<StoredCallSite>,
    /// The tables the read cut at [`MAX_GRAPH_ROWS`], empty when it read every row.
    pub truncated: Vec<&'static str>,
}

/// The persisted structural graph of `commit`, read without opening the store for writing.
///
/// The surface command reads the graph the index stored and never builds one: `definitions`,
/// `resolved_calls` and `unresolved_call_sites` are the tables an indexed repository already
/// has, and the graph revision they hang from is keyed by the commit. `Ok(None)` is the three
/// absences a reader can act on — no store, no repository row, no graph revision for this
/// commit — and a store this build does not read at its schema is an error instead, because
/// "another build wrote this" and "nothing is stored" send a caller to different places.
///
/// The connection is read-only for the same reason [`candidate_exists`] is, and it owes the store
/// the same thing: a report must not change the store it reads, and opening read-write would set
/// the journal mode and migrate the schema. It is [`open_without_sidecars`], so a clean
/// write-ahead-log store stays the single file it was instead of gaining a `-wal` and a `-shm`
/// beside it, and a live `-wal` keeps its frames. A store in another journal mode gains nothing
/// from a read.
pub fn stored_graph(repo: &Path, commit: &str) -> Result<Option<StoredGraph>, Error> {
    let path = database_path(repo)?;
    if !path.exists() {
        return Ok(None);
    }
    let connection = open_without_sidecars(&path)?;
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != i64::from(SCHEMA_VERSION) {
        return Err(Error::UnsupportedSchema {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    let common_dir = git::common_dir(repo)?;
    let Some(key) = common_dir.to_str() else {
        return Ok(None);
    };
    let repository_id: Option<i64> = connection
        .query_row(
            "SELECT id FROM repositories WHERE common_dir = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()?;
    let Some(repository_id) = repository_id else {
        return Ok(None);
    };
    let graph_revision_id: Option<i64> = connection
        .query_row(
            "SELECT id FROM graph_revisions WHERE repository_id = ?1 AND commit_sha = ?2",
            params![repository_id, commit],
            |row| row.get(0),
        )
        .optional()?;
    let Some(graph_revision_id) = graph_revision_id else {
        return Ok(None);
    };
    let mut truncated = Vec::new();
    let mut definitions = Vec::new();
    let mut statement = connection.prepare(
        "SELECT file, name, kind, line, span_start, span_end FROM definitions
          WHERE graph_revision_id = ?1
          ORDER BY file, name, line, span_start
          LIMIT ?2",
    )?;
    let rows = statement.query_map(
        params![graph_revision_id, (MAX_GRAPH_ROWS + 1) as i64],
        |row| {
            Ok(StoredDefinition {
                path: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                line: row.get::<_, i64>(3)? as usize,
                span_start: row.get::<_, i64>(4)? as usize,
                span_end: row.get::<_, i64>(5)? as usize,
            })
        },
    )?;
    for row in rows {
        definitions.push(row?);
    }
    if definitions.len() > MAX_GRAPH_ROWS {
        definitions.truncate(MAX_GRAPH_ROWS);
        truncated.push("definitions");
    }
    let mut calls = Vec::new();
    let mut statement = connection.prepare(
        "SELECT caller_file, caller_name, caller_line, callee_file, callee_name, confidence
           FROM resolved_calls
          WHERE graph_revision_id = ?1
          ORDER BY caller_file, caller_name, caller_line, callee_file, callee_name
          LIMIT ?2",
    )?;
    let rows = statement.query_map(
        params![graph_revision_id, (MAX_GRAPH_ROWS + 1) as i64],
        |row| {
            Ok(StoredCall {
                caller_path: row.get(0)?,
                caller_name: row.get(1)?,
                caller_line: row.get::<_, i64>(2)? as usize,
                callee_path: row.get(3)?,
                callee_name: row.get(4)?,
                confidence: row.get(5)?,
            })
        },
    )?;
    for row in rows {
        calls.push(row?);
    }
    if calls.len() > MAX_GRAPH_ROWS {
        calls.truncate(MAX_GRAPH_ROWS);
        truncated.push("resolved_calls");
    }
    let mut unresolved = Vec::new();
    let mut statement = connection.prepare(
        "SELECT file, name, line FROM unresolved_call_sites
          WHERE graph_revision_id = ?1
          ORDER BY file, name, line
          LIMIT ?2",
    )?;
    let rows = statement.query_map(
        params![graph_revision_id, (MAX_GRAPH_ROWS + 1) as i64],
        |row| {
            Ok(StoredCallSite {
                path: row.get(0)?,
                name: row.get(1)?,
                line: row.get::<_, i64>(2)? as usize,
            })
        },
    )?;
    for row in rows {
        unresolved.push(row?);
    }
    if unresolved.len() > MAX_GRAPH_ROWS {
        unresolved.truncate(MAX_GRAPH_ROWS);
        truncated.push("unresolved_call_sites");
    }
    Ok(Some(StoredGraph {
        commit: commit.to_owned(),
        definitions,
        calls,
        unresolved,
        truncated,
    }))
}

/// A connection that cannot write the database file it reads.
///
/// The flag is the read-only one SQLite offers, so no statement this build sends through it can
/// change a row, the journal mode or the schema. A write-ahead-log store is read through its
/// `-shm` index, which SQLite creates beside a writable directory even for a read-only handle;
/// the database file itself is never written. A caller that owes the store its **file set** too
/// reads through [`open_without_sidecars`], which takes this connection only when the store needs
/// no sidecar.
fn open_read_only(path: &Path) -> Result<Connection, Error> {
    Ok(Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

/// Whether this repository's store holds `candidate`, read without opening it for writing.
///
/// A command that is going to refuse must not change the store it refuses against, and
/// [`Database::open`] is not a neutral read: it sets `journal_mode = WAL`, which rewrites the
/// file header of a store that was left in another journal mode, and it migrates the schema.
/// So this check reads the existing file through a connection opened read-only, which cannot
/// change the journal mode and cannot write the file at all, and it never creates a store: a
/// repository with no database answers `Some(false)` before any file is touched.
///
/// The answers are three, because a read-only open can be refused in ways the read-write path
/// is not — a store another build made, a busy write-ahead log with no shared-memory file, an
/// unreadable file. `Some(true)` and `Some(false)` are definite; `None` means this check could
/// not establish either, and the caller keeps its ordinary path and refuses there, because
/// failing to answer must never refuse a candidate the store really holds.
///
/// The guarantee is about the **store**, not only its main file: its bytes, its journal mode and
/// its file set are never changed, which is what a command that asks and refuses owes the store it
/// asks about. Reading therefore goes through [`open_without_sidecars`]: a write-ahead-log store
/// whose log holds no frames is read `immutable=1`, so SQLite materialises neither the `-wal` nor
/// the `-shm` it would otherwise create beside a writable directory, and a store in another
/// journal mode needs neither. A store nothing holds open has no pending write-ahead log to read,
/// so the database file is the whole answer.
pub fn candidate_exists(repo: &Path, candidate: &str) -> Result<Option<bool>, Error> {
    let path = database_path(repo)?;
    if !path.exists() {
        return Ok(Some(false));
    }
    let read = (|| -> Result<Option<bool>, Error> {
        let connection = open_without_sidecars(&path)?;
        // A store this build does not read at its version is one the ordinary path has to
        // refuse or migrate, so nothing is established here.
        let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != i64::from(SCHEMA_VERSION) {
            return Ok(None);
        }
        let common_dir = git::common_dir(repo)?;
        let Some(key) = common_dir.to_str() else {
            return Ok(None);
        };
        let repository_id: Option<i64> = connection
            .query_row(
                "SELECT id FROM repositories WHERE common_dir = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()?;
        let Some(repository_id) = repository_id else {
            // The file exists but knows no repository row: it holds no candidate of this one.
            return Ok(Some(false));
        };
        let exists: bool = connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM candidates WHERE repository_id = ?1 AND id = ?2)",
            params![repository_id, candidate],
            |row| row.get(0),
        )?;
        Ok(Some(exists))
    })();
    match read {
        Ok(answer) => Ok(answer),
        Err(_) => Ok(None),
    }
}

/// What the store and Git already say about one job submission, asked without changing the store.
#[derive(Debug)]
pub enum JobAdmission {
    /// The read could not answer, so the caller takes its ordinary path.
    Unknown,
    /// A definite refusal, carrying the store's own error and therefore its own message.
    Refused(Error),
    /// Nothing refuses it: the ordinary path writes the job, at this commit.
    Ready {
        /// The commit the supplied revision names, resolved here so the caller resolves it once.
        commit: String,
    },
}

/// Ask whether a job for `revision` belongs to `candidate`, through a store read that changes nothing.
///
/// This is the shape `candidate_exists` uses for `surface --candidate` and [`annotation_admission`]
/// for `rg_map_submit`, applied to the job queue: a command that is going to **refuse** must decide
/// that before [`Database::open`], which sets `journal_mode = WAL` and rewrites a store left in
/// another journal mode. A refusal therefore leaves the store byte-identical, in the journal mode
/// it was found in, and creates none.
///
/// Every question the command asks is asked here, in one place, so a refusal never has to be
/// re-decided by a path that has already opened the store: the candidate and the branch it recorded,
/// the commit the revision names (Git, not the store), and whether that commit is in the branch's
/// history (Git, not the store). The answers are the same three kinds as `candidate_exists`: a
/// definite refusal, [`Ready`] with the resolved commit, and [`Unknown`] when the store read cannot
/// establish anything — another build's schema, an unreadable file — in which case the caller keeps
/// its ordinary path and the writer asks the same questions again.
pub fn job_admission(repo: &Path, candidate: &str, revision: &str) -> Result<JobAdmission, Error> {
    // Git's answer to "which commit is this", asked before anything opens the store: a revision
    // that names no commit is a refusal like the others, and the caller still needs the candidate's
    // branch to be told which three facts were being checked.
    let resolution = resolve_commit(repo, revision);
    let named = match &resolution {
        Ok(commit) => commit.clone(),
        Err(_) => revision.to_owned(),
    };
    let path = database_path(repo)?;
    if !path.exists() {
        // A store that does not exist holds no candidate, so nothing has to be created to say so.
        return Ok(JobAdmission::Refused(Error::JobCandidateNotFound {
            candidate: candidate.to_owned(),
            commit: named,
        }));
    }
    let read = (|| -> Result<JobAdmission, Error> {
        let connection = open_without_sidecars(&path)?;
        // A store this build does not read at its version is one the ordinary path has to
        // refuse or migrate, so nothing is established here.
        let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != i64::from(SCHEMA_VERSION) {
            return Ok(JobAdmission::Unknown);
        }
        let common_dir = git::common_dir(repo)?;
        let Some(key) = common_dir.to_str() else {
            return Ok(JobAdmission::Unknown);
        };
        let repository_id: Option<i64> = connection
            .query_row(
                "SELECT id FROM repositories WHERE common_dir = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()?;
        let Some(repository_id) = repository_id else {
            // The file exists but knows no repository row: it holds no candidate of this one.
            return Ok(JobAdmission::Refused(Error::JobCandidateNotFound {
                candidate: candidate.to_owned(),
                commit: named,
            }));
        };
        // The same read the writer makes, so the two agree on what a candidate's scope is.
        let scope = match candidate_scope(&connection, repository_id, candidate, &named) {
            Ok(scope) => scope,
            Err(error @ Error::JobCandidateNotFound { .. }) => {
                return Ok(JobAdmission::Refused(error));
            }
            Err(error) => return Err(error),
        };
        let commit = match resolution {
            Ok(commit) => commit,
            Err(_) => {
                return Ok(JobAdmission::Refused(Error::JobRevisionNotCommit {
                    candidate: candidate.to_owned(),
                    revision: revision.to_owned(),
                    branch: scope.branch_ref,
                }));
            }
        };
        match membership_refusal(repo, candidate, &commit, &scope) {
            Ok(None) => Ok(JobAdmission::Ready { commit }),
            Ok(Some(error)) => Ok(JobAdmission::Refused(error)),
            // The history read is Git's, so its failure is decided here too: handing it to the
            // writer would answer the same question after opening the store for writing.
            Err(error) => Ok(JobAdmission::Refused(error)),
        }
    })();
    match read {
        Ok(answer) => Ok(answer),
        Err(_) => Ok(JobAdmission::Unknown),
    }
}

/// Open the store for a read that must leave it exactly as it was found.
///
/// [`Database::open`] rewrites the journal mode, so a refusal is decided through a read-only
/// connection — but that alone is not enough. SQLite materialises a WAL store's `-wal` and `-shm`
/// sidecars when they are absent, so a store found as one file would be left as three. A WAL is
/// truncated only after its frames are checkpointed into the main file, so a store whose `-wal` is
/// absent or empty has all of its committed pages in that file: it is opened `immutable=1`, which
/// takes no lock and creates no sidecar. Every other store is opened read-only as before, and
/// creates nothing because either it is not in WAL mode or its `-wal` is already there beside it.
///
/// The one state this cannot promise is a `-wal` with uncheckpointed frames whose `-shm` is
/// missing: reading that store means rebuilding the index, which creates `-shm`, and no clean close
/// produces that state.
fn open_without_sidecars(path: &Path) -> Result<Connection, Error> {
    if wal_holds_nothing(path) {
        return Ok(Connection::open_with_flags(
            sqlite_immutable_uri(path),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_URI
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?);
    }
    open_read_only(path)
}

/// Whether the store is its own main file: WAL mode, and no write-ahead log holding frames.
fn wal_holds_nothing(path: &Path) -> bool {
    /// A WAL file's own header. Frames follow it, so a log this size or smaller carries none.
    const WAL_HEADER: u64 = 32;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 20];
    if std::io::Read::read_exact(&mut file, &mut header).is_err() {
        return false;
    }
    if header[18] != 2 && header[19] != 2 {
        return false;
    }
    let mut log = path.as_os_str().to_os_string();
    log.push("-wal");
    match std::fs::metadata(std::path::PathBuf::from(log)) {
        Ok(metadata) => metadata.len() <= WAL_HEADER,
        // No write-ahead log at all: every committed page is already in the main file.
        Err(_) => true,
    }
}

/// A SQLite URI that opens `path` as an immutable file.
///
/// `immutable=1` is only meaningful through a URI, so the path is percent-encoded here: a store
/// under a directory with a space, `?` or `#` in its name would otherwise be read as URI syntax.
fn sqlite_immutable_uri(path: &Path) -> String {
    let mut uri = String::from("file:");
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                uri.push(byte as char);
            }
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// What the store already says about one submission, asked without changing the store.
#[derive(Debug)]
pub enum AnnotationAdmission {
    /// The read could not answer, so the caller takes its ordinary path.
    Unknown,
    /// A definite refusal, carrying the store's own error and therefore its own message.
    Refused(Error),
    /// This exact submission is already stored, so nothing has to be written.
    Duplicate(RecordedAnnotation),
    /// Nothing decides it yet: the ordinary path writes the annotation.
    Ready,
}

/// Ask the store what it already says about `submission`, through a read-only connection.
///
/// This is the shape `candidate_exists` uses for `surface --candidate` (D9), applied to the same
/// problem one command over: `Database::open` sets `journal_mode = WAL`, which rewrites a store
/// left in another mode, so a command that **refuses** a submission or answers one that is
/// **already stored** must decide that before opening the store. The answers are three kinds for
/// the same reason as there: a definite refusal, a definite duplicate, and [`Unknown`] when the
/// read cannot establish anything — no store, a store from another build, an unreadable file — in
/// which case the caller keeps its ordinary path and refuses or writes there, rather than
/// refusing something real because this read could not answer.
///
/// The questions are the ones the writer asks, in the writer's order, so the same refusal wins
/// either way: is the revision indexed, does the candidate exist, does every evidence id resolve,
/// and is this document already stored. A refusal that reaches the writer instead is still
/// correct; it simply costs one journal-mode conversion.
///
/// The read is [`open_without_sidecars`], so it owes the store its file set as well as its bytes:
/// a clean write-ahead-log store is read `immutable=1` and stays one file, and a live `-wal` keeps
/// its frames and its `-shm` index exactly as they were found.
pub fn annotation_admission(
    repo: &Path,
    commit: &str,
    candidate: Option<&str>,
    submission: &reviewgraph_core::mapper::Submission,
    document: &str,
) -> Result<AnnotationAdmission, Error> {
    let path = database_path(repo)?;
    if !path.exists() {
        return Ok(AnnotationAdmission::Unknown);
    }
    let read = (|| -> Result<AnnotationAdmission, Error> {
        let connection = open_without_sidecars(&path)?;
        // A store this build does not read at its version is one the ordinary path has to
        // refuse or migrate, so nothing is established here.
        let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != i64::from(SCHEMA_VERSION) {
            return Ok(AnnotationAdmission::Unknown);
        }
        let common_dir = git::common_dir(repo)?;
        let Some(key) = common_dir.to_str() else {
            return Ok(AnnotationAdmission::Unknown);
        };
        let repository_id: Option<i64> = connection
            .query_row(
                "SELECT id FROM repositories WHERE common_dir = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()?;
        let Some(repository_id) = repository_id else {
            // A store that knows no row for this repository is not one this read can reason
            // about: the ordinary path answers, and it answers with a refusal rather than a
            // wrong admission.
            return Ok(AnnotationAdmission::Unknown);
        };
        let indexed: bool = connection.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM graph_revisions WHERE repository_id = ?1 AND commit_sha = ?2
             )",
            params![repository_id, commit],
            |row| row.get(0),
        )?;
        if !indexed {
            return Ok(AnnotationAdmission::Refused(
                Error::AnnotationRevisionNotIndexed {
                    commit: commit.to_owned(),
                },
            ));
        }
        if let Some(candidate) = candidate {
            let exists: bool = connection.query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM candidates WHERE repository_id = ?1 AND id = ?2
                 )",
                params![repository_id, candidate],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(AnnotationAdmission::Refused(Error::CandidateNotFound {
                    id: candidate.to_owned(),
                }));
            }
        }
        match resolve_evidence(&connection, repo, repository_id, candidate, submission) {
            Ok(_) => {}
            Err(error @ Error::AnnotationEvidenceUnresolved { .. }) => {
                return Ok(AnnotationAdmission::Refused(error));
            }
            Err(error) => return Err(error),
        }
        match select_annotation_by_document(
            &connection,
            repository_id,
            commit,
            candidate,
            document,
        )? {
            Some(recorded) => Ok(AnnotationAdmission::Duplicate(RecordedAnnotation {
                duplicate: true,
                ..recorded
            })),
            None => Ok(AnnotationAdmission::Ready),
        }
    })();
    match read {
        // A read that cannot answer is not a refusal: the caller keeps its ordinary path.
        Err(_) => Ok(AnnotationAdmission::Unknown),
        Ok(admission) => Ok(admission),
    }
}

/// The base a scan falls back to when no `--ref` is given: `reviewgraph.scan.base`.
///
/// The key is read through the same `git config` path the build already uses for its hooks. It is
/// deliberately the only default: a scan that fell back to `HEAD` would make "scan this
/// repository" mean "scan whatever is checked out", which is the confusion the pin exists to
/// prevent.
pub fn scan_base(repo: &Path) -> Result<Option<String>, Error> {
    git::config_value(repo, "reviewgraph.scan.base")
}

/// The canonical common Git directory of `repo`, which is the key the store is filed under.
///
/// A command that decided not to open the store still names the repository and the store it did
/// not open, so the report reads the same whether it was written or answered as a duplicate.
pub fn common_dir(repo: &Path) -> Result<PathBuf, Error> {
    git::common_dir(repo)
}

/// A cutoff rendered the way the store records timestamps.
pub fn cutoff_text_for(cutoff: SystemTime) -> String {
    let seconds: i64 = match cutoff.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX),
    };
    // Matches `datetime(?1, 'unixepoch')` without needing a connection.
    let days = seconds.div_euclid(86_400);
    let remainder = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        remainder / 3600,
        (remainder % 3600) / 60,
        remainder % 60
    )
}

/// Days since the Unix epoch to a civil date, without a date library.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_position = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_position + 2) / 5 + 1) as u32;
    let month = if month_position < 10 {
        month_position + 3
    } else {
        month_position - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Create the store directory readable and writable by its owner only.
pub(crate) fn create_owner_only(directory: &Path) -> Result<(), Error> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    // A directory that already existed keeps whatever mode it had, so the
    // owner-only guarantee is enforced on every open, not only on creation.
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// One Deep Scan run: a pinned tree, a lens, a scope and a budget, independent of any candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scan {
    /// Stable identifier, minted once.
    pub id: String,
    /// The ref as it was named.
    pub reference: String,
    /// The exact committed tree the scan is about.
    pub commit: String,
    /// That commit's tree id.
    pub tree: String,
    /// The lens the scan reads under.
    pub lens: String,
    /// The lens manifest version that was current when the scan was created.
    pub lens_version: String,
    /// The lens's rules version at creation.
    pub rules_version: String,
    /// The catalog version at creation.
    pub catalog_version: i64,
    /// The repository-relative scope, absent for the whole tree.
    pub scope: Option<String>,
    /// `full` or `delta`.
    pub mode: String,
    /// The baseline a delta scan measures against.
    pub baseline_scan_id: Option<String>,
    /// The declared token budget.
    pub budget_tokens: i64,
    /// The declared wall-clock budget, when one was stated.
    pub budget_seconds: Option<i64>,
    /// How many workers the run may use.
    pub concurrency: i64,
    /// `running`, `stopped`, `cancelled` or `exhausted`; never `complete`.
    pub state: String,
    /// Why the run is not running, when it is not.
    pub stop_reason: Option<String>,
    /// How much of the repository the inventory read when the plan was made, in FR-24's words.
    pub inventory_provenance: String,
    /// How many paths the inventory could not establish when the plan was made.
    pub inventory_unknowns: i64,
    /// Why the inventory's provenance is what it is, in the inventory's own words: it names the
    /// bound or the scope that decided it, and it is carried rather than recomputed.
    pub inventory_reason: String,
    /// Whether the bounded read stopped before the tree was exhausted.
    pub inventory_truncated: bool,
    /// The bound it stopped at, present exactly when it stopped.
    pub inventory_limit: Option<i64>,
    /// When the scan was created.
    pub created_at: String,
    /// When it last changed.
    pub updated_at: String,
    /// Whole seconds between creation and the last change, as the store's own clock reports them.
    pub elapsed_seconds: i64,
}

/// One scan to create.
#[derive(Debug, Clone, Default)]
pub struct NewScan {
    /// The ref as it was named.
    pub reference: String,
    /// The pinned commit.
    pub commit: String,
    /// The pinned tree.
    pub tree: String,
    /// The lens.
    pub lens: String,
    /// The lens manifest version.
    pub lens_version: String,
    /// The lens's rules version.
    pub rules_version: String,
    /// The catalog version.
    pub catalog_version: i64,
    /// The scope, absent for the whole tree.
    pub scope: Option<String>,
    /// `full` or `delta`.
    pub mode: String,
    /// The baseline a delta scan measures against.
    pub baseline_scan_id: Option<String>,
    /// The declared token budget.
    pub budget_tokens: i64,
    /// The declared wall-clock budget, when one was stated.
    pub budget_seconds: Option<i64>,
    /// How many workers the run may use.
    pub concurrency: i64,
    /// Why the run is recorded as stopped rather than running, when it is.
    pub stop_reason: Option<String>,
    /// How much of the repository the inventory read, in FR-24's words.
    pub inventory_provenance: String,
    /// How many paths the inventory could not establish.
    pub inventory_unknowns: i64,
    /// Why the inventory's provenance is what it is.
    pub inventory_reason: String,
    /// Whether the bounded read stopped before the tree was exhausted.
    pub inventory_truncated: bool,
    /// The bound it stopped at, present exactly when it stopped.
    pub inventory_limit: Option<i64>,
    /// The plan's tasks: one `(partition, kind)` per task, in plan order.
    pub tasks: Vec<(String, String)>,
    /// The plan's units, unjudged: one per `(surface unit, check, evidence fingerprint)`.
    pub units: Vec<NewScanUnit>,
}

/// One task of a scan's plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanTask {
    /// Stable task identifier.
    pub id: String,
    /// The partition the task covers.
    pub partition: String,
    /// `map`, `hunt` or `verify`.
    pub kind: String,
    /// `planned`, `claimed`, `finished`, `failed` or `stopped`.
    pub state: String,
    /// How many times it was claimed.
    pub attempts: i64,
    /// Why it failed, when it did.
    pub failure_reason: Option<String>,
    /// The tokens the worker reported using; absent until it reports.
    pub tokens_used: Option<i64>,
    /// When it was first claimed.
    pub started_at: Option<String>,
    /// When it reached a terminal state.
    pub finished_at: Option<String>,
}

/// One scan unit: one `(surface unit, check, evidence fingerprint, lens version)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanUnit {
    /// The store's row id.
    pub id: i64,
    /// The file the unit sits in.
    pub path: String,
    /// The symbol's name, when the unit declares one.
    pub name: Option<String>,
    /// The catalog check.
    pub check: String,
    /// The check's version when the judgement was recorded.
    pub check_version: String,
    /// The inventory's evidence fingerprint for the surface unit.
    pub evidence: String,
    /// The lens version the judgement was recorded under.
    pub lens_version: String,
    /// The outcome, absent when the unit is planned but not judged.
    pub outcome: Option<String>,
    /// Why, for `not_applicable` and `inconclusive`.
    pub reason: Option<String>,
    /// What an `inconclusive` judgement is missing.
    pub missing: Option<String>,
    /// The commit the judgement belongs to, which is the scan's own commit.
    pub judged_commit: String,
    /// The evidence ids the judgement cites.
    pub evidence_ids: Vec<String>,
}

/// One unit judgement to record, as the fleet reports it.
#[derive(Debug, Clone, Default)]
pub struct NewScanUnit {
    /// The file the unit sits in.
    pub path: String,
    /// The symbol's name, when the unit declares one.
    pub name: Option<String>,
    /// The catalog check.
    pub check: String,
    /// The inventory's evidence fingerprint.
    pub evidence: String,
    /// The outcome; absent when the unit is only planned.
    pub outcome: Option<String>,
    /// Why, for `not_applicable` and `inconclusive`.
    pub reason: Option<String>,
    /// What an `inconclusive` judgement is missing.
    pub missing: Option<String>,
    /// The evidence ids the judgement cites.
    pub evidence_ids: Vec<String>,
}

/// One promotion decision, promoted or refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanPromotion {
    /// The scan whose units were offered.
    pub scan_id: String,
    /// The candidate they were offered to.
    pub candidate_id: String,
    /// The candidate generation the decision was made at.
    pub generation: i64,
    /// The candidate's pinned head when the decision was made.
    pub validated_commit: String,
    /// `promoted` or `refused`.
    pub outcome: String,
    /// Why it was refused, when it was.
    pub reason: Option<String>,
    /// When it was recorded.
    pub recorded_at: String,
    /// How many units the promotion admitted.
    pub units: usize,
}

/// One scan unit a candidate overlay may project, with the scan it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotedScanUnit {
    /// The scan the unit belongs to.
    pub scan: String,
    /// The file the unit sits in.
    pub path: String,
    /// The symbol's name, when the unit declares one.
    pub name: Option<String>,
    /// The catalog check.
    pub check: String,
    /// The check's version when the judgement was recorded.
    pub check_version: String,
    /// The inventory's evidence fingerprint.
    pub evidence: String,
    /// The outcome the scan judged.
    pub outcome: String,
    /// Why, for `not_applicable` and `inconclusive`.
    pub reason: Option<String>,
    /// What an `inconclusive` judgement lacked, when it said.
    pub missing: Option<String>,
    /// The evidence ids the judgement rested on.
    pub evidence_ids: Vec<String>,
    /// The commit the judgement was made at.
    pub judged_commit: String,
}

/// Everything one scan's report needs: the scan, its tasks and its units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanView {
    /// The scan itself.
    pub scan: Scan,
    /// Its plan's tasks, in plan order.
    pub tasks: Vec<ScanTask>,
    /// Its units, in path then check order.
    pub units: Vec<ScanUnit>,
}

/// The Deep Scan ledger: the run, its plan, the units it judged, and the promotions that admit
/// them into a candidate overlay.
///
/// A scan is not a candidate and never becomes one. Its units stay per-unit and bound to its own
/// commit; a candidate overlay projects the units a promotion admitted, so the native coverage
/// numbers and the scan's evidence stay apart instead of being merged into one number. The two
/// guarantees SQL cannot express are enforced here, not by the schema: a unit's `judged_commit`
/// is taken from the scan (`record_scan_unit` has no commit parameter, and a unit can only be
/// updated in the plan row its scan created), and a promotion is written as `promoted` only after
/// the candidate's pinned head was read and found equal to the scan's commit.
impl Database {
    /// Create one scan and its plan, or return the scan an identical request already created.
    ///
    /// The identity is `(repository, commit, lens, scope, mode, baseline)`; a second `scan start`
    /// for the same tuple returns the stored scan rather than a second truth about one tree. The
    /// plan's tasks and units are written in the transaction that creates the scan, so a scan
    /// without a plan cannot exist.
    pub fn create_scan(&mut self, new: &NewScan) -> Result<(Scan, bool), Error> {
        if new.budget_tokens <= 0 {
            return Err(Error::ScanBudget {
                budget: new.budget_tokens,
            });
        }
        // A declared wall-clock budget of zero or less is not a bound either: it would be read as
        // "no time", which is a limit no run can honour rather than a limit it respects.
        if new.budget_seconds.is_some_and(|seconds| seconds <= 0) {
            return Err(Error::ScanSeconds {
                seconds: new.budget_seconds.unwrap_or_default(),
            });
        }
        if !(1..=8).contains(&new.concurrency) {
            return Err(Error::ScanConcurrency {
                concurrency: new.concurrency,
            });
        }
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<String> = transaction
            .query_row(
                "SELECT id FROM scans
                  WHERE repository_id = ?1 AND commit_sha = ?2 AND lens = ?3
                    AND ifnull(scope, '') = ifnull(?4, '') AND mode = ?5
                    AND ifnull(baseline_scan_id, '') = ifnull(?6, '')",
                params![
                    repository_id,
                    new.commit,
                    new.lens,
                    new.scope,
                    new.mode,
                    new.baseline_scan_id
                ],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            let scan = select_scan(&transaction, repository_id, &id)?
                .ok_or(Error::ScanNotFound { id: id.clone() })?;
            // The identity does not include the budget, so the same tree can be requested twice
            // with different limits. Reporting the recorded scan while the caller asked for other
            // limits would describe a run nobody started, so the difference is refused by name.
            if scan.budget_tokens != new.budget_tokens
                || scan.budget_seconds != new.budget_seconds
                || scan.concurrency != new.concurrency
            {
                return Err(Error::ScanLimitsDiffer {
                    scan: scan.id,
                    recorded: scan_limits(
                        scan.budget_tokens,
                        scan.budget_seconds,
                        scan.concurrency,
                    ),
                    offered: scan_limits(new.budget_tokens, new.budget_seconds, new.concurrency),
                });
            }
            transaction.commit()?;
            return Ok((scan, true));
        }
        let id = mint_uuid(&transaction)?;
        transaction.execute(
            "INSERT INTO scans
                (id, repository_id, reference, commit_sha, tree_sha, lens, lens_version,
                 rules_version, catalog_version, scope, mode, baseline_scan_id, budget_tokens,
                 budget_seconds, concurrency, state, stop_reason, inventory_provenance,
                 inventory_unknowns, inventory_reason, inventory_truncated, inventory_limit,
                 created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     ?17, ?18, ?19, ?20, ?21, ?22, datetime('now'), datetime('now'))",
            params![
                id,
                repository_id,
                new.reference,
                new.commit,
                new.tree,
                new.lens,
                new.lens_version,
                new.rules_version,
                new.catalog_version,
                new.scope,
                new.mode,
                new.baseline_scan_id,
                new.budget_tokens,
                new.budget_seconds,
                new.concurrency,
                if new.stop_reason.is_some() {
                    "stopped"
                } else {
                    "running"
                },
                new.stop_reason,
                new.inventory_provenance,
                new.inventory_unknowns,
                new.inventory_reason,
                new.inventory_truncated,
                new.inventory_limit
            ],
        )?;
        for (partition, kind) in &new.tasks {
            transaction.execute(
                "INSERT INTO scan_tasks (id, scan_id, partition, kind, state)
                 VALUES (?1, ?2, ?3, ?4, 'planned')",
                params![mint_uuid(&transaction)?, id, partition, kind],
            )?;
        }
        for unit in &new.units {
            let Some(record) = catalog::get(&unit.check) else {
                return Err(Error::ScanUnknownCheck {
                    check: unit.check.clone(),
                });
            };
            // A planned unit carries the scan's own commit from the start, so every unit row of
            // one scan is about one tree whether or not it has been judged yet.
            transaction.execute(
                "INSERT INTO scan_units
                    (scan_id, path, name, check_id, check_version, evidence_fingerprint,
                     lens_version, outcome, reason, missing, judged_commit, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, NULL, ?8, datetime('now'))",
                params![
                    id,
                    unit.path,
                    unit.name,
                    unit.check,
                    record.version(),
                    unit.evidence,
                    new.lens_version,
                    new.commit
                ],
            )?;
        }
        let scan = select_scan(&transaction, repository_id, &id)?
            .ok_or(Error::ScanNotFound { id: id.clone() })?;
        transaction.commit()?;
        Ok((scan, false))
    }

    /// One scan, when this repository holds it.
    pub fn scan(&self, id: &str) -> Result<Option<Scan>, Error> {
        select_scan(&self.connection, self.repository.id, id)
    }

    /// One scan with its tasks and units, when this repository holds it.
    pub fn scan_view(&self, id: &str) -> Result<Option<ScanView>, Error> {
        let Some(scan) = self.scan(id)? else {
            return Ok(None);
        };
        Ok(Some(ScanView {
            tasks: select_scan_tasks(&self.connection, id)?,
            units: select_scan_units(&self.connection, id)?,
            scan,
        }))
    }

    /// Record the outcome of one planned unit, which is the fleet's persist step.
    ///
    /// The unit must be one the plan created: `scan_unit` is an update of that row, never an
    /// insert, so a worker cannot invent a `(path, check)` the plan did not select. The judged
    /// commit is the scan's own commit and is not a parameter — the writer-enforced half of the
    /// revision binding the schema cannot express.
    pub fn record_scan_unit(
        &mut self,
        scan_id: &str,
        unit: &NewScanUnit,
    ) -> Result<ScanUnit, Error> {
        let Some(scan) = self.scan(scan_id)? else {
            return Err(Error::ScanNotFound {
                id: scan_id.to_owned(),
            });
        };
        let Some(record) = catalog::get(&unit.check) else {
            return Err(Error::ScanUnknownCheck {
                check: unit.check.clone(),
            });
        };
        if unit.outcome.as_deref() == Some("not_applicable")
            && unit
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|reason| !reason.is_empty())
                .is_none()
        {
            return Err(Error::ScanReasonRequired {
                check: unit.check.clone(),
                outcome: "not_applicable".to_owned(),
            });
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let planned: Option<i64> = transaction
            .query_row(
                "SELECT id FROM scan_units
                  WHERE scan_id = ?1 AND path = ?2 AND ifnull(name, '') = ifnull(?3, '')
                    AND check_id = ?4 AND evidence_fingerprint = ?5",
                params![scan_id, unit.path, unit.name, unit.check, unit.evidence],
                |row| row.get(0),
            )
            .optional()?;
        let Some(unit_id) = planned else {
            return Err(Error::ScanUnitNotPlanned {
                path: unit.path.clone(),
                check: unit.check.clone(),
            });
        };
        transaction.execute(
            "UPDATE scan_units
                SET outcome = ?1, reason = ?2, missing = ?3, check_version = ?4,
                    judged_commit = ?5, recorded_at = datetime('now')
              WHERE id = ?6",
            params![
                unit.outcome,
                unit.reason,
                unit.missing,
                record.version(),
                scan.commit,
                unit_id
            ],
        )?;
        transaction.execute(
            "DELETE FROM scan_evidence WHERE scan_unit_id = ?1",
            [unit_id],
        )?;
        for (position, evidence) in unit.evidence_ids.iter().enumerate() {
            transaction.execute(
                "INSERT INTO scan_evidence (scan_unit_id, position, evidence_id)
                 VALUES (?1, ?2, ?3)",
                params![unit_id, position as i64, evidence],
            )?;
        }
        let stored = select_scan_units(&transaction, scan_id)?
            .into_iter()
            .find(|unit_row| unit_row.id == unit_id)
            .ok_or(Error::ScanNotFound {
                id: scan_id.to_owned(),
            })?;
        transaction.commit()?;
        Ok(stored)
    }

    /// Advance one plan task, as the fleet reports it, and record its reported token use.
    ///
    /// A task reaching `finished` says a worker submitted something; it says nothing about
    /// whether a unit was judged, which is why completion is derived from units and never from
    /// tasks. Reported usage is the worker's own claim: it is stored as given and the budget is
    /// compared with it, so exhaustion is `reported usage >= declared budget` with planned work
    /// remaining — never a measurement this store took.
    pub fn scan_task(
        &mut self,
        scan_id: &str,
        task_id: &str,
        state: &str,
        reason: Option<&str>,
        tokens: Option<i64>,
    ) -> Result<ScanView, Error> {
        if !["claimed", "finished", "failed", "stopped"].contains(&state) {
            return Err(Error::ScanTaskState {
                task: task_id.to_owned(),
                state: state.to_owned(),
            });
        }
        let Some(scan) = self.scan(scan_id)? else {
            return Err(Error::ScanNotFound {
                id: scan_id.to_owned(),
            });
        };
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored: Option<(String, String)> = transaction
            .query_row(
                "SELECT id, state FROM scan_tasks WHERE scan_id = ?1 AND id = ?2",
                params![scan_id, task_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((_, current)) = stored else {
            return Err(Error::ScanTaskNotFound {
                task: task_id.to_owned(),
            });
        };
        if ["finished", "failed", "stopped"].contains(&current.as_str()) {
            return Err(Error::ScanTaskState {
                task: task_id.to_owned(),
                state: format!("{current} (terminal)"),
            });
        }
        transaction.execute(
            "UPDATE scan_tasks
                SET state = ?1, failure_reason = ?2,
                    tokens_used = coalesce(?3, tokens_used),
                    attempts = attempts + CASE WHEN ?1 = 'claimed' THEN 1 ELSE 0 END,
                    started_at = coalesce(started_at, CASE WHEN ?1 = 'claimed'
                        THEN datetime('now') ELSE NULL END),
                    finished_at = CASE WHEN ?1 IN ('finished', 'failed', 'stopped')
                        THEN datetime('now') ELSE finished_at END
              WHERE id = ?4",
            params![state, reason, tokens, task_id],
        )?;
        // Exhaustion is declared usage against the declared budget, with work still owed. Work is
        // both tasks left to run and units left unjudged: a run whose tasks all finished having
        // spent the budget cannot judge the units it planned, so it is exhausted rather than
        // merely incomplete by default.
        let used: i64 = transaction.query_row(
            "SELECT coalesce(sum(tokens_used), 0) FROM scan_tasks WHERE scan_id = ?1",
            [scan_id],
            |row| row.get(0),
        )?;
        let remaining_tasks: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM scan_tasks WHERE scan_id = ?1 AND state IN ('planned', 'claimed')",
            [scan_id],
            |row| row.get(0),
        )?;
        let unjudged: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM scan_units WHERE scan_id = ?1 AND outcome IS NULL",
            [scan_id],
            |row| row.get(0),
        )?;
        // A cancelled scan is a decision a task result may not reverse: the only path out of it
        // is a resume, which moves a budget and nothing else. A `stopped` scan is different — this
        // build records one because no worker runs — so exhaustion can still be established for
        // it, which is what a spent budget with work left is.
        let (next_state, stop_reason): (String, Option<String>) = if scan.state == "cancelled" {
            (scan.state.clone(), scan.stop_reason.clone())
        } else if used >= scan.budget_tokens && remaining_tasks + unjudged > 0 {
            (
                "exhausted".to_owned(),
                Some(format!(
                    "reported usage of {used} tokens reached the declared budget of {} with \
                         {remaining_tasks} planned task(s) and {unjudged} unjudged unit(s) \
                         remaining",
                    scan.budget_tokens
                )),
            )
        } else if scan.state == "exhausted" || scan.state == "stopped" {
            (scan.state.clone(), scan.stop_reason.clone())
        } else {
            ("running".to_owned(), None)
        };
        transaction.execute(
            "UPDATE scans SET state = ?1, stop_reason = ?2, updated_at = datetime('now')
              WHERE repository_id = ?3 AND id = ?4",
            params![next_state, stop_reason, self.repository.id, scan_id],
        )?;
        transaction.commit()?;
        self.scan_view(scan_id)?.ok_or_else(|| Error::ScanNotFound {
            id: scan_id.to_owned(),
        })
    }

    /// Stop a scan from scheduling more work, keeping what it already recorded.
    pub fn cancel_scan(&mut self, id: &str, reason: &str) -> Result<Scan, Error> {
        let Some(scan) = self.scan(id)? else {
            return Err(Error::ScanNotFound { id: id.to_owned() });
        };
        if ["cancelled", "exhausted"].contains(&scan.state.as_str()) {
            return Ok(scan);
        }
        self.connection.execute(
            "UPDATE scans SET state = 'cancelled', stop_reason = ?1, updated_at = datetime('now')
              WHERE repository_id = ?2 AND id = ?3",
            params![reason, self.repository.id, id],
        )?;
        self.scan(id)?
            .ok_or(Error::ScanNotFound { id: id.to_owned() })
    }

    /// Widen a scan's budget, never shrink it and never change its pin.
    ///
    /// Resuming keeps the pinned tree, which is what makes a partial scan resumable on it: a new
    /// tree is a new scan (S17), so a budget is the only thing a resume may move.
    pub fn widen_scan_budget(
        &mut self,
        id: &str,
        tokens: Option<i64>,
        seconds: Option<i64>,
    ) -> Result<Scan, Error> {
        let Some(scan) = self.scan(id)? else {
            return Err(Error::ScanNotFound { id: id.to_owned() });
        };
        if let Some(tokens) = tokens
            && tokens <= scan.budget_tokens
        {
            return Err(Error::ScanBudgetNotWidened {
                declared: scan.budget_tokens,
                offered: tokens,
            });
        }
        if let Some(seconds) = seconds {
            // No recorded cap is an unbounded budget, so writing one narrows it; and a cap that is
            // not above zero is not a bound at all. Either way only the token budget can move.
            let Some(current) = scan.budget_seconds else {
                return Err(Error::ScanSecondsUnbounded { seconds });
            };
            if seconds <= current {
                return Err(Error::ScanBudgetNotWidened {
                    declared: current,
                    offered: seconds,
                });
            }
        }
        self.connection.execute(
            "UPDATE scans
                SET budget_tokens = coalesce(?1, budget_tokens),
                    budget_seconds = coalesce(?2, budget_seconds),
                    state = CASE WHEN state = 'exhausted' THEN 'running' ELSE state END,
                    stop_reason = CASE WHEN state = 'exhausted' THEN NULL ELSE stop_reason END,
                    updated_at = datetime('now')
              WHERE repository_id = ?3 AND id = ?4",
            params![tokens, seconds, self.repository.id, id],
        )?;
        self.scan(id)?
            .ok_or(Error::ScanNotFound { id: id.to_owned() })
    }

    /// Offer one scan's units to a candidate, recording the decision either way.
    ///
    /// The only way scan evidence enters a candidate overlay: the candidate's pinned head must be
    /// the scan's commit, so a scan of another tree cannot be presented as evidence about this
    /// candidate. A refusal is recorded with both commits named and admits nothing; it writes no
    /// coverage row, because nothing in the native coverage was validated by this attempt.
    pub fn promote_scan(
        &mut self,
        scan_id: &str,
        candidate_id: &str,
    ) -> Result<ScanPromotion, Error> {
        let Some(scan) = self.scan(scan_id)? else {
            return Err(Error::ScanNotFound {
                id: scan_id.to_owned(),
            });
        };
        let candidate = self
            .candidate(candidate_id)?
            .ok_or_else(|| Error::CandidateNotFound {
                id: candidate_id.to_owned(),
            })?;
        let head = self.pinned_head(&candidate)?;
        let judged = self
            .scan_view(scan_id)?
            .map(|view| {
                view.units
                    .iter()
                    .filter(|unit| unit.outcome.is_some())
                    .count()
            })
            .unwrap_or(0);
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (outcome, reason) = if head != scan.commit {
            (
                "refused",
                Some(format!(
                    "the candidate's pinned head is {head}, not the scan's commit {}: evidence \
                     about another tree is not evidence about this candidate, and nothing was \
                     admitted",
                    scan.commit
                )),
            )
        } else if judged == 0 {
            (
                "refused",
                Some("the scan judged no unit, so there is no scan evidence to admit".to_owned()),
            )
        } else {
            ("promoted", None)
        };
        transaction.execute(
            "INSERT INTO scan_promotions
                (scan_id, candidate_id, generation, validated_commit, outcome, reason, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, datetime('now'))
             ON CONFLICT (scan_id, candidate_id, generation) DO UPDATE
                SET validated_commit = excluded.validated_commit,
                    outcome = excluded.outcome, reason = excluded.reason,
                    recorded_at = excluded.recorded_at",
            params![
                scan_id,
                candidate_id,
                candidate.generation,
                head,
                outcome,
                reason
            ],
        )?;
        let record: (String, Option<String>, String) = transaction.query_row(
            "SELECT validated_commit, reason, recorded_at FROM scan_promotions
              WHERE scan_id = ?1 AND candidate_id = ?2 AND generation = ?3",
            params![scan_id, candidate_id, candidate.generation],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        transaction.commit()?;
        Ok(ScanPromotion {
            scan_id: scan_id.to_owned(),
            candidate_id: candidate_id.to_owned(),
            generation: candidate.generation,
            validated_commit: record.0,
            outcome: outcome.to_owned(),
            reason: record.1,
            recorded_at: record.2,
            units: if outcome == "promoted" { judged } else { 0 },
        })
    }

    /// The scan units a candidate overlay may project: those a promotion admitted.
    pub fn promoted_scan_units(&self, candidate_id: &str) -> Result<Vec<PromotedScanUnit>, Error> {
        let mut statement = self.connection.prepare(
            "SELECT promotions.scan_id, units.path, units.name, units.check_id,
                    units.check_version, units.evidence_fingerprint, units.outcome, units.reason,
                    units.missing, units.judged_commit, units.id
               FROM scan_promotions AS promotions
               JOIN scan_units AS units ON units.scan_id = promotions.scan_id
              WHERE promotions.candidate_id = ?1 AND promotions.outcome = 'promoted'
                AND units.outcome IS NOT NULL
              ORDER BY units.path, units.check_id, ifnull(units.name, '')",
        )?;
        let mut units = statement
            .query_map([candidate_id], |row| {
                Ok((
                    PromotedScanUnit {
                        scan: row.get(0)?,
                        path: row.get(1)?,
                        name: row.get(2)?,
                        check: row.get(3)?,
                        check_version: row.get(4)?,
                        evidence: row.get(5)?,
                        outcome: row.get(6)?,
                        reason: row.get(7)?,
                        missing: row.get(8)?,
                        evidence_ids: Vec::new(),
                        judged_commit: row.get(9)?,
                    },
                    row.get::<_, i64>(10)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // The ids a judgement rested on travel with it, so a row in the overlay is the whole of
        // what the scan said about this unit rather than a summary with the basis dropped.
        let mut evidence = self.connection.prepare(
            "SELECT evidence_id FROM scan_evidence WHERE scan_unit_id = ?1 ORDER BY position",
        )?;
        for (unit, id) in &mut units {
            unit.evidence_ids = evidence
                .query_map([*id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
        }
        Ok(units.into_iter().map(|(unit, _)| unit).collect())
    }

    /// The paths a delta scan of `scan_id` must re-read: units it left unjudged, and units whose
    /// check version has moved since.
    pub fn scan_paths_to_rejudge(&self, scan_id: &str) -> Result<Vec<String>, Error> {
        let mut paths = Vec::new();
        for unit in select_scan_units(&self.connection, scan_id)? {
            let installed = catalog::get(&unit.check).map(|record| record.version().to_string());
            let stale = installed.as_deref() != Some(unit.check_version.as_str());
            if unit.outcome.is_none() || stale {
                paths.push(unit.path);
            }
        }
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// The explicit limits a scan declared, as one sentence a refusal can compare with another.
fn scan_limits(tokens: i64, seconds: Option<i64>, concurrency: i64) -> String {
    let seconds = match seconds {
        Some(seconds) => format!("a wall-clock cap of {seconds} seconds"),
        None => "no wall-clock cap".to_owned(),
    };
    format!("a token budget of {tokens}, {seconds} and concurrency {concurrency}")
}

/// One scan selected by its identifier, when this repository holds it.
fn select_scan(
    connection: &Connection,
    repository_id: i64,
    id: &str,
) -> Result<Option<Scan>, Error> {
    let row = connection
        .query_row(
            "SELECT id, reference, commit_sha, tree_sha, lens, lens_version, rules_version,
                    catalog_version, scope, mode, baseline_scan_id, budget_tokens,
                    budget_seconds, concurrency, state, stop_reason, inventory_provenance,
                    inventory_unknowns, inventory_reason, inventory_truncated, inventory_limit,
                    created_at, updated_at,
                    CAST(strftime('%s', updated_at) - strftime('%s', created_at) AS INTEGER)
               FROM scans WHERE repository_id = ?1 AND id = ?2",
            params![repository_id, id],
            |row| {
                Ok(Scan {
                    id: row.get(0)?,
                    reference: row.get(1)?,
                    commit: row.get(2)?,
                    tree: row.get(3)?,
                    lens: row.get(4)?,
                    lens_version: row.get(5)?,
                    rules_version: row.get(6)?,
                    catalog_version: row.get(7)?,
                    scope: row.get(8)?,
                    mode: row.get(9)?,
                    baseline_scan_id: row.get(10)?,
                    budget_tokens: row.get(11)?,
                    budget_seconds: row.get(12)?,
                    concurrency: row.get(13)?,
                    state: row.get(14)?,
                    stop_reason: row.get(15)?,
                    inventory_provenance: row.get(16)?,
                    inventory_unknowns: row.get(17)?,
                    inventory_reason: row.get(18)?,
                    inventory_truncated: row.get(19)?,
                    inventory_limit: row.get(20)?,
                    created_at: row.get(21)?,
                    updated_at: row.get(22)?,
                    elapsed_seconds: row.get(23)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

fn select_scan_tasks(connection: &Connection, scan_id: &str) -> Result<Vec<ScanTask>, Error> {
    let mut statement = connection.prepare(
        "SELECT id, partition, kind, state, attempts, failure_reason, tokens_used, started_at,
                finished_at
           FROM scan_tasks WHERE scan_id = ?1 ORDER BY partition, kind",
    )?;
    let rows = statement.query_map([scan_id], |row| {
        Ok(ScanTask {
            id: row.get(0)?,
            partition: row.get(1)?,
            kind: row.get(2)?,
            state: row.get(3)?,
            attempts: row.get(4)?,
            failure_reason: row.get(5)?,
            tokens_used: row.get(6)?,
            started_at: row.get(7)?,
            finished_at: row.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn select_scan_units(connection: &Connection, scan_id: &str) -> Result<Vec<ScanUnit>, Error> {
    let mut statement = connection.prepare(
        "SELECT id, path, name, check_id, check_version, evidence_fingerprint, lens_version,
                outcome, reason, missing, judged_commit
           FROM scan_units WHERE scan_id = ?1
          ORDER BY path, check_id, ifnull(name, '')",
    )?;
    let rows = statement.query_map([scan_id], |row| {
        Ok(ScanUnit {
            id: row.get(0)?,
            path: row.get(1)?,
            name: row.get(2)?,
            check: row.get(3)?,
            check_version: row.get(4)?,
            evidence: row.get(5)?,
            lens_version: row.get(6)?,
            outcome: row.get(7)?,
            reason: row.get(8)?,
            missing: row.get(9)?,
            judged_commit: row.get(10)?,
            evidence_ids: Vec::new(),
        })
    })?;
    let mut units = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    for unit in &mut units {
        let mut statement = connection.prepare(
            "SELECT evidence_id FROM scan_evidence WHERE scan_unit_id = ?1 ORDER BY position",
        )?;
        let rows = statement.query_map([unit.id], |row| row.get::<_, String>(0))?;
        unit.evidence_ids = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    }
    Ok(units)
}

/// The annotation store's read and write side: one validated `rg_map_submit` submission in,
/// stored annotations out.
///
/// The engine decides everything the mapper cannot: the provenance is this module's constant and
/// never a document value, an edge is stored inferred because the column admits nothing else, and
/// an evidence id is stored only after the store resolved it. A refusal writes nothing, because
/// every rule runs before the first insert.
impl Database {
    /// Record one validated mapper submission about `submission.commit`.
    ///
    /// Returns [`Error::AnnotationRevisionNotIndexed`] when the store holds no structural graph
    /// for that commit: the commit may be perfectly real, and the refusal says the revision is
    /// not indexed rather than implying it does not exist. Returns
    /// [`Error::CandidateNotFound`] for a candidate this repository does not hold, and
    /// [`Error::AnnotationEvidenceUnresolved`] naming every evidence id that resolves from no
    /// source. The same document submitted twice is one annotation: the second call reports
    /// `duplicate` and writes nothing.
    ///
    /// `document` is the canonical submission text, stored so an identical resubmission is
    /// recognizable and a later reader can see exactly what was proposed.
    pub fn record_annotation(
        &mut self,
        repo: &Path,
        candidate: Option<&str>,
        submission: &reviewgraph_core::mapper::Submission,
        document: &str,
    ) -> Result<RecordedAnnotation, Error> {
        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The revision has to be indexed: an annotation about a tree the store cannot show
        // would hang off nothing a reader could reach.
        let indexed: bool = transaction.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM graph_revisions WHERE repository_id = ?1 AND commit_sha = ?2
             )",
            params![repository_id, submission.commit],
            |row| row.get(0),
        )?;
        if !indexed {
            return Err(Error::AnnotationRevisionNotIndexed {
                commit: submission.commit.clone(),
            });
        }
        if let Some(candidate) = candidate {
            let exists: bool = transaction.query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM candidates WHERE repository_id = ?1 AND id = ?2
                 )",
                params![repository_id, candidate],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(Error::CandidateNotFound {
                    id: candidate.to_owned(),
                });
            }
        }
        let sources = resolve_evidence(&transaction, repo, repository_id, candidate, submission)?;

        if let Some(stored) = select_annotation_by_document(
            &transaction,
            repository_id,
            submission.commit.as_str(),
            candidate,
            document,
        )? {
            let mut stored = stored;
            stored.duplicate = true;
            transaction.commit()?;
            return Ok(stored);
        }

        transaction.execute(
            "INSERT INTO annotations
                (repository_id, commit_sha, tree_sha, candidate_id, provenance, confidence, tool,
                 scope, document, submitted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, datetime('now'))",
            params![
                repository_id,
                submission.commit,
                submission.tree,
                candidate,
                // The provenance is this module's constant, never a value from the document: a
                // caller cannot ask to be stored as anything else, whatever its contract said.
                reviewgraph_core::mapper::PROVENANCE[0],
                submission.confidence,
                reviewgraph_core::mapper::TOOL,
                submission.scope,
                document
            ],
        )?;
        let id = transaction.last_insert_rowid();
        for (position, node) in submission.nodes.iter().enumerate() {
            transaction.execute(
                "INSERT INTO annotation_nodes
                    (annotation_id, position, node_key, path, name, line_start, line_end, kind,
                     note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    id,
                    position as i64,
                    node.key,
                    node.path,
                    node.name,
                    node.line_start.map(|line| line as i64),
                    node.line_end.map(|line| line as i64),
                    node.kind,
                    node.note
                ],
            )?;
        }
        for (position, edge) in submission.edges.iter().enumerate() {
            transaction.execute(
                "INSERT INTO annotation_edges
                    (annotation_id, position, from_key, to_key, kind, inferred, confidence, basis)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7)",
                params![
                    id,
                    position as i64,
                    edge.from,
                    edge.to,
                    edge.kind,
                    edge.confidence,
                    edge.basis
                ],
            )?;
        }
        for (position, check) in submission.checks.iter().enumerate() {
            transaction.execute(
                "INSERT INTO annotation_checks
                    (annotation_id, position, node_key, check_id, reason)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, position as i64, check.node, check.check, check.reason],
            )?;
        }
        for (position, (evidence_id, source)) in submission
            .evidence_ids()
            .into_iter()
            .zip(sources.iter())
            .enumerate()
        {
            transaction.execute(
                "INSERT INTO annotation_evidence (annotation_id, position, evidence_id, resolved)
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, position as i64, evidence_id, source],
            )?;
        }
        for (position, gap) in submission.gaps.iter().enumerate() {
            transaction.execute(
                "INSERT INTO annotation_gaps (annotation_id, position, kind, path, line, note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    position as i64,
                    gap.kind,
                    gap.path,
                    gap.line.map(|line| line as i64),
                    gap.note
                ],
            )?;
        }
        let stored = select_annotation_by_document(
            &transaction,
            repository_id,
            submission.commit.as_str(),
            candidate,
            document,
        )?
        .ok_or(Error::AnnotationNotFound {
            commit: submission.commit.clone(),
        })?;
        transaction.commit()?;
        Ok(stored)
    }

    /// The annotations a revision carries, oldest first.
    ///
    /// With `candidate`, only that candidate's; without one, every annotation about the commit,
    /// because a bare-ref scan is a scope of its own. An unindexed revision answers with an empty
    /// list: reading the map is a question, and no annotations is a real answer to it.
    pub fn annotations(
        &self,
        commit: &str,
        candidate: Option<&str>,
    ) -> Result<Vec<Annotation>, Error> {
        let repository_id = self.repository.id;
        let mut statement = self.connection.prepare(
            "SELECT id, commit_sha, tree_sha, candidate_id, provenance, confidence, tool, scope,
                    submitted_at
               FROM annotations
              WHERE repository_id = ?1 AND commit_sha = ?2
                AND (?3 IS NULL OR candidate_id = ?3)
              ORDER BY id",
        )?;
        let rows = statement.query_map(params![repository_id, commit, candidate], |row| {
            Ok(Annotation {
                id: row.get(0)?,
                commit: row.get(1)?,
                tree: row.get(2)?,
                candidate: row.get(3)?,
                provenance: row.get(4)?,
                confidence: row.get(5)?,
                tool: row.get(6)?,
                scope: row.get(7)?,
                submitted_at: row.get(8)?,
                nodes: Vec::new(),
                edges: Vec::new(),
                checks: Vec::new(),
                evidence: Vec::new(),
                gaps: Vec::new(),
            })
        })?;
        let mut annotations = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        for annotation in &mut annotations {
            annotation.nodes = select_annotation_nodes(&self.connection, annotation.id)?;
            annotation.edges = select_annotation_edges(&self.connection, annotation.id)?;
            annotation.checks = select_annotation_checks(&self.connection, annotation.id)?;
            annotation.evidence = select_annotation_evidence(&self.connection, annotation.id)?;
            annotation.gaps = select_annotation_gaps(&self.connection, annotation.id)?;
        }
        Ok(annotations)
    }
}

/// What each cited evidence id resolved to, or every id that resolved from nowhere.
///
/// The four sources are consulted in the order [`reviewgraph_core::mapper::EVIDENCE_SOURCES`]
/// states. A recorded coverage id belongs to a candidate and must have been judged at this same
/// commit: evidence about another tree is not evidence about this one. A finding's evidence
/// belongs to the candidate. A declared name is one the catalog defines. A path citation names
/// `<commit>:<path>`, and the pinned commit's tree must really carry that regular file.
fn resolve_evidence(
    connection: &Connection,
    repo: &Path,
    repository_id: i64,
    candidate: Option<&str>,
    submission: &reviewgraph_core::mapper::Submission,
) -> Result<Vec<&'static str>, Error> {
    let mut resolved = Vec::new();
    // An id the document cannot support as written is refused beside the store's own unresolved
    // ids, so one refusal names every offending id rather than the first one found.
    let mut unresolved: Vec<String> = submission
        .unusable_evidence
        .iter()
        .map(|(id, reason)| format!("`{id}`, {reason}"))
        .collect();
    for id in submission.evidence_ids() {
        let source = match evidence_source(
            connection,
            repo,
            repository_id,
            candidate,
            &submission.commit,
            id,
        )? {
            Some(source) => source,
            None => {
                unresolved.push(format!(
                    "`{id}`, which no recorded judgement of this commit, declared catalog name \
                     or committed path of this revision answers"
                ));
                continue;
            }
        };
        resolved.push(source);
    }
    if !unresolved.is_empty() {
        return Err(Error::AnnotationEvidenceUnresolved { ids: unresolved });
    }
    Ok(resolved)
}

/// Which of the four sources one evidence id resolves from, if any.
fn evidence_source(
    connection: &Connection,
    repo: &Path,
    repository_id: i64,
    candidate: Option<&str>,
    commit: &str,
    id: &str,
) -> Result<Option<&'static str>, Error> {
    if let Some(candidate) = candidate {
        let recorded: bool = connection.query_row(
            "SELECT EXISTS (
                 SELECT 1
                   FROM coverage_evidence AS evidence
                   JOIN coverage_units AS unit ON unit.id = evidence.unit_id
                  WHERE unit.repository_id = ?1 AND unit.candidate_id = ?2
                    AND unit.judged_commit = ?3 AND evidence.evidence_id = ?4
             )",
            params![repository_id, candidate, commit, id],
            |row| row.get(0),
        )?;
        if recorded {
            return Ok(Some(reviewgraph_core::mapper::EVIDENCE_SOURCES[0]));
        }
        let held: bool = connection.query_row(
            "SELECT EXISTS (
                 SELECT 1
                   FROM finding_evidence AS evidence
                   JOIN findings AS finding ON finding.id = evidence.finding_id
                  WHERE finding.repository_id = ?1 AND finding.candidate_id = ?2
                    AND evidence.evidence_id = ?3
             )",
            params![repository_id, candidate, id],
            |row| row.get(0),
        )?;
        if held {
            return Ok(Some(reviewgraph_core::mapper::EVIDENCE_SOURCES[1]));
        }
    }
    if reviewgraph_core::catalog::declares_evidence(id) {
        return Ok(Some(reviewgraph_core::mapper::EVIDENCE_SOURCES[2]));
    }
    if let Some(path) = reviewgraph_core::reconcile::commit_path(id, commit)
        && reviewgraph_core::reconcile::commit_has_path(repo, commit, path)
            .map_err(Error::CommittedTree)?
    {
        return Ok(Some(reviewgraph_core::mapper::EVIDENCE_SOURCES[3]));
    }
    Ok(None)
}

/// The columns one accepted annotation is selected by, before its children are read.
type StoredAnnotationRow = (
    i64,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<String>,
    String,
);

/// One stored annotation selected by the identity a duplicate submission repeats.
fn select_annotation_by_document(
    connection: &Connection,
    repository_id: i64,
    commit: &str,
    candidate: Option<&str>,
    document: &str,
) -> Result<Option<RecordedAnnotation>, Error> {
    let row: Option<StoredAnnotationRow> = connection
        .query_row(
            "SELECT id, commit_sha, tree_sha, candidate_id, provenance, confidence, scope,
                        submitted_at
                   FROM annotations
                  WHERE repository_id = ?1 AND commit_sha = ?2 AND ifnull(candidate_id, '') = ?3
                    AND tool = ?4 AND document = ?5",
            params![
                repository_id,
                commit,
                candidate.unwrap_or(""),
                reviewgraph_core::mapper::TOOL,
                document
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .optional()?;
    let Some((id, commit, tree, candidate, provenance, confidence, scope, submitted_at)) = row
    else {
        return Ok(None);
    };
    let (nodes, edges, checks, evidence, gaps) = annotation_counts(connection, id)?;
    Ok(Some(RecordedAnnotation {
        id,
        commit,
        tree,
        candidate,
        provenance,
        confidence,
        scope,
        nodes,
        edges,
        checks,
        evidence,
        gaps,
        duplicate: false,
        submitted_at,
    }))
}

/// How many child rows one annotation holds, per kind.
fn annotation_counts(
    connection: &Connection,
    id: i64,
) -> Result<(usize, usize, usize, usize, usize), Error> {
    let count = |table: &str| -> Result<usize, Error> {
        let count: i64 = connection.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE annotation_id = ?1"),
            [id],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    };
    Ok((
        count("annotation_nodes")?,
        count("annotation_edges")?,
        count("annotation_checks")?,
        count("annotation_evidence")?,
        count("annotation_gaps")?,
    ))
}

fn select_annotation_nodes(
    connection: &Connection,
    annotation_id: i64,
) -> Result<Vec<AnnotationNode>, Error> {
    let mut statement = connection.prepare(
        "SELECT node_key, path, name, line_start, line_end, kind, note
           FROM annotation_nodes WHERE annotation_id = ?1 ORDER BY position",
    )?;
    let rows = statement.query_map([annotation_id], |row| {
        Ok(AnnotationNode {
            key: row.get(0)?,
            path: row.get(1)?,
            name: row.get(2)?,
            line_start: row.get::<_, Option<i64>>(3)?.map(|line| line as usize),
            line_end: row.get::<_, Option<i64>>(4)?.map(|line| line as usize),
            kind: row.get(5)?,
            note: row.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn select_annotation_edges(
    connection: &Connection,
    annotation_id: i64,
) -> Result<Vec<AnnotationEdge>, Error> {
    let mut statement = connection.prepare(
        "SELECT from_key, to_key, kind, confidence, basis
           FROM annotation_edges WHERE annotation_id = ?1 ORDER BY position",
    )?;
    let rows = statement.query_map([annotation_id], |row| {
        Ok(AnnotationEdge {
            from: row.get(0)?,
            to: row.get(1)?,
            kind: row.get(2)?,
            confidence: row.get(3)?,
            basis: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn select_annotation_checks(
    connection: &Connection,
    annotation_id: i64,
) -> Result<Vec<AnnotationCheck>, Error> {
    let mut statement = connection.prepare(
        "SELECT node_key, check_id, reason
           FROM annotation_checks WHERE annotation_id = ?1 ORDER BY position",
    )?;
    let rows = statement.query_map([annotation_id], |row| {
        Ok(AnnotationCheck {
            node: row.get(0)?,
            check: row.get(1)?,
            reason: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn select_annotation_evidence(
    connection: &Connection,
    annotation_id: i64,
) -> Result<Vec<AnnotationEvidence>, Error> {
    let mut statement = connection.prepare(
        "SELECT evidence_id, resolved
           FROM annotation_evidence WHERE annotation_id = ?1 ORDER BY position",
    )?;
    let rows = statement.query_map([annotation_id], |row| {
        Ok(AnnotationEvidence {
            id: row.get(0)?,
            source: row.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn select_annotation_gaps(
    connection: &Connection,
    annotation_id: i64,
) -> Result<Vec<AnnotationGap>, Error> {
    let mut statement = connection.prepare(
        "SELECT kind, path, line, note
           FROM annotation_gaps WHERE annotation_id = ?1 ORDER BY position",
    )?;
    let rows = statement.query_map([annotation_id], |row| {
        Ok(AnnotationGap {
            kind: row.get(0)?,
            path: row.get(1)?,
            line: row.get::<_, Option<i64>>(2)?.map(|line| line as usize),
            note: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enables_write_ahead_journaling_and_foreign_keys() {
        let directory = tempfile::tempdir().expect("create scratch directory");
        let path = directory.path().join(DATABASE_FILE);
        let connection = connect(&path).expect("connect");

        let journal_mode: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("read journal mode");
        assert_eq!(journal_mode, "wal");
        let foreign_keys: i64 = connection
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("read foreign keys");
        assert_eq!(foreign_keys, 1);
    }

    #[test]
    fn mints_distinct_version_four_identifiers() {
        let directory = tempfile::tempdir().expect("create scratch directory");
        let path = directory.path().join(DATABASE_FILE);
        let connection = connect(&path).expect("connect");

        let first = mint_uuid(&connection).expect("mint");
        let second = mint_uuid(&connection).expect("mint");
        assert_ne!(first, second);
        assert_eq!(first.len(), 36);
        assert_eq!(first.as_bytes()[14], b'4', "version nibble: {first}");
        assert!(
            matches!(first.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "variant nibble: {first}"
        );
    }
}
