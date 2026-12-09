//! Failures of repository discovery, schema migration, candidate state, the
//! stored structural graph, hook installation and the durable job queue.

use std::error::Error as StdError;
use std::fmt;
use std::path::PathBuf;

/// A failure of the store or of the Git identity it is keyed by.
#[non_exhaustive]
#[derive(Debug)]
pub enum Error {
    /// A `git` invocation needed for repository identity exited unsuccessfully.
    Git {
        /// The invocation, without the repository argument.
        command: String,
        /// Trimmed standard error reported by Git.
        stderr: String,
    },
    /// Spawning `git`, reading its output, or touching the store failed.
    Io(std::io::Error),
    /// A SQLite statement or transaction failed.
    Sqlite(rusqlite::Error),
    /// SQLite did not accept write-ahead journaling for this database.
    JournalMode {
        /// The journal mode SQLite reported instead.
        mode: String,
    },
    /// The canonical common directory is not valid UTF-8 and cannot key a row.
    NonUtf8Path {
        /// The path as displayed, lossily decoded.
        path: PathBuf,
    },
    /// A stored database was written by a newer schema than this build knows.
    UnsupportedSchema {
        /// The version recorded in the database.
        found: i64,
        /// The version this build writes.
        supported: u32,
    },
    /// A stored database claims this build's schema version without the shape it
    /// requires, so it cannot be used and cannot be upgraded.
    ///
    /// A version that is still unmerged is written in place, so a store an earlier
    /// build of that same version created never runs the migration that added what
    /// this build reads. Reporting it as a missing shape, while the store opens,
    /// states the remedy a person can act on instead of leaving the first query that
    /// reads the shape to fail as a SQL error.
    SchemaShape {
        /// The required column the store does not have, as `table.column`.
        missing: String,
        /// The schema version the store records in `user_version`.
        version: i64,
        /// The store file that has to be recreated.
        path: PathBuf,
    },
    /// `HEAD` is detached, so no branch exists to bind.
    DetachedHead,
    /// The bound branch does not resolve to a commit in the repository.
    BranchNotCommit {
        /// The full symbolic ref name that was bound.
        branch: String,
    },
    /// The supplied base revision does not resolve to a commit.
    RevisionNotCommit {
        /// The revision exactly as supplied by the caller.
        rev: String,
    },
    /// No candidate with that identifier is stored for this repository.
    CandidateNotFound {
        /// The identifier exactly as supplied by the caller.
        id: String,
    },
    /// The candidate is already closed and cannot be closed again.
    CandidateAlreadyClosed {
        /// The identifier exactly as supplied by the caller.
        id: String,
    },
    /// The base advance is neither a fast-forward nor a merge of the pinned base.
    ///
    /// FR-14 admits fast-forward and merge advances as its first promotion paths and
    /// makes a patch identity or a cumulative diff a discovery hint rather than
    /// evidence of equivalence, so an advance with no ancestry relationship to the
    /// pinned base is refused instead of guessed at. The parents Git reported are
    /// carried so the refusal names the shape it saw.
    BaseAdvanceUnclassified {
        /// The base commit the candidate pins.
        from: String,
        /// The commit the requested reference resolved to.
        to: String,
        /// The parents of `to`, in Git's order; empty for a root commit.
        parents: Vec<String>,
    },
    /// No job with that identifier is stored for this repository.
    /// The plan is not the one this job already routed.
    RouteReplayMismatch {
        /// The job whose stored decision differs.
        id: String,
    },
    /// The lens named by a plan already has a finished review job.
    ReviewAlreadyFinished {
        /// Lens the plan assigned work to.
        lens: String,
        /// State the stored job already reached.
        state: String,
    },
    /// The caller no longer holds an active lease on the job.
    JobLeaseExpired {
        /// The identifier exactly as supplied by the caller.
        id: String,
    },
    JobNotFound {
        /// The identifier exactly as supplied by the caller.
        id: String,
    },
    /// Reading the Git history a job's commit has to belong to failed.
    ///
    /// The cause is the same [`reviewgraph_core::Error`] the branch read returns — a Git failure,
    /// or a revision this repository cannot read — so a caller reports a runtime failure instead of
    /// admitting or refusing the commit on a read that never happened. The refusal still names the
    /// commit, the branch and the candidate, because which of the three was wrong is the caller's
    /// first question and Git's message answers none of it.
    JobHistory {
        /// The identifier exactly as supplied by the caller.
        candidate: String,
        /// The commit exactly as supplied by the caller.
        commit: String,
        /// The full branch ref the candidate recorded.
        branch: String,
        /// What the history read reported, boxed so this variant does not enlarge every
        /// `Result` the store returns.
        error: Box<reviewgraph_core::Error>,
    },
    /// The candidate this job is for is not in this repository.
    ///
    /// Named for the queue rather than reusing [`Error::CandidateNotFound`]: a job refusal also
    /// states the commit it was about, and that the branch it would review is unknown *because*
    /// there is no candidate to record one.
    JobCandidateNotFound {
        /// The identifier exactly as supplied by the caller.
        candidate: String,
        /// The commit or revision exactly as supplied by the caller.
        commit: String,
    },
    /// The revision a job was submitted for names no commit.
    JobRevisionNotCommit {
        /// The identifier exactly as supplied by the caller.
        candidate: String,
        /// The revision exactly as supplied by the caller.
        revision: String,
        /// The full branch ref the candidate recorded, which the revision could not be checked
        /// against.
        branch: String,
    },
    /// The commit is not in the history of the branch the candidate was opened on.
    ///
    /// A job promises a review of one candidate's work, so the commit has to be in that
    /// candidate's branch — reachable from `branch_ref`, which is what the store recorded. Lineage
    /// itself is not stored in this schema, so reachability is the question the store can answer.
    JobCommitNotOnBranch {
        /// The identifier exactly as supplied by the caller.
        candidate: String,
        /// The commit exactly as supplied by the caller.
        commit: String,
        /// The full branch ref the candidate recorded.
        branch: String,
    },
    /// Neither the candidate's branch nor its recorded head resolves, so nothing admits the commit.
    JobBranchUnestablished {
        /// The identifier exactly as supplied by the caller.
        candidate: String,
        /// The commit exactly as supplied by the caller.
        commit: String,
        /// The full branch ref the candidate recorded.
        branch: String,
        /// The head the candidate was opened at.
        head: String,
    },
    /// The job already accepted a result and cannot be failed.
    JobAlreadyFinished {
        /// The identifier exactly as supplied by the caller.
        id: String,
    },
    /// The job a plan claims to route is not a router job.
    JobNotRoutable {
        /// The identifier exactly as supplied by the caller.
        id: String,
        /// The kind the stored job actually has.
        kind: String,
    },
    /// The router job was already recorded failed or incomplete.
    JobAlreadyFailed {
        /// The identifier exactly as supplied by the caller.
        id: String,
    },
    /// A routing plan named a candidate or commit other than the job's own.
    RoutePlanMismatch {
        /// The plan field that disagreed: `candidate_id` or `commit`.
        field: &'static str,
        /// The value the plan carried.
        plan: String,
        /// The value the job is bound to.
        job: String,
    },
    /// A plan named a check the change does not make applicable.
    ///
    /// The cause is the router's own refusal: it names the field, the check and
    /// the applicability the record states, so a caller reports why the plan
    /// could not be routed exactly as the engine decided it.
    RouteNotApplicable(reviewgraph_core::route::Unapplicable),
    /// The router job belongs to a generation the candidate has superseded.
    RouteGenerationSuperseded {
        /// The identifier exactly as supplied by the caller.
        id: String,
        /// Generation the router job was created for.
        job_generation: i64,
        /// Generation the candidate holds now.
        candidate_generation: i64,
    },
    /// No graph revision is stored for that commit in this repository.
    GraphRevisionNotFound {
        /// The commit exactly as supplied by the caller.
        commit: String,
    },
    /// The repository's hook layout cannot be managed reversibly.
    HooksUnsupported {
        /// Why this build refuses to touch the layout.
        reason: String,
    },
    /// A hook path this build must own holds something it did not install.
    HooksConflict {
        /// The hook name whose path is in the way.
        hook: String,
        /// What was found and why it cannot be managed.
        reason: String,
    },
    /// The hook install record could not be read or understood.
    HooksRecord {
        /// The record file as displayed, lossily decoded.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// A live daemon already holds this repository's single-writer lease.
    DaemonRunning {
        /// Process id the lease records, when it recorded one.
        pid: Option<u32>,
    },
    /// A query over a stored graph failed.
    ///
    /// The cause is the same [`reviewgraph_core::Error`] the in-memory query
    /// returns — a symbol missing from its file, or ambiguous there — so a caller
    /// recognizes and reports both identically.
    Graph(reviewgraph_core::Error),
    /// A reviewer's analysis payload does not match the `rg_analysis` contract.
    ///
    /// The cause is the contract refusal itself, so the caller reports the tool
    /// and the offending field exactly as the contract named them.
    AnalysisPayload(reviewgraph_core::Error),
    /// A reconciliation payload does not match the `rg_submit` contract.
    ///
    /// The cause is the contract refusal itself, so an operation outside the
    /// table or a missing operation field is reported exactly as named.
    ReconcilePayload(reviewgraph_core::Error),
    /// The job already reconciled a different payload for this claim attempt.
    ReconcileReplayMismatch {
        /// The job whose stored reconciliation differs.
        id: String,
    },
    /// The submission repeats a top-level field that disagrees with the claim.
    ReconcileMismatch {
        /// The payload field that disagreed: `job_id` or `commit`.
        field: &'static str,
        /// The value the payload carried.
        payload: String,
        /// The value the claim is bound to.
        job: String,
    },
    /// One submission proposes two operations for the same finding or key.
    DuplicateReconcileOperation {
        /// The finding identifier or deduplication key named twice.
        identifier: String,
    },
    /// The claim has not read its related history, so reconciliation stays closed.
    RelatedNotRead {
        /// The job the refused reconciliation named.
        id: String,
    },
    /// Reading the committed tree of a job's pinned commits failed.
    ///
    /// The cause is the same [`reviewgraph_core::Error`] a committed read
    /// returns — a revision that does not resolve to a commit, or a Git failure —
    /// so a caller reports it as a runtime failure instead of an empty history.
    CommittedTree(reviewgraph_core::Error),
    /// The job already recorded a different analysis; a replay must repeat it.
    AnalysisReplayMismatch {
        /// The job whose stored analysis differs.
        id: String,
    },
    /// The job has no recorded analysis, so its related history stays locked.
    AnalysisNotRecorded {
        /// The job the refused query named.
        id: String,
    },
    /// The job's kind binds a role that is not reviewer-class.
    JobNotReviewer {
        /// The identifier exactly as supplied by the caller.
        id: String,
        /// The kind the stored job actually has.
        kind: String,
    },
    /// A stored job names a commit that is not a full object id.
    ///
    /// The job is judged at the commit it was submitted for, so a symbolic ref
    /// that would resolve to whatever it points at now is refused instead of
    /// being resolved: the answer would silently drift between two queries.
    JobCommitNotPinned {
        /// The identifier exactly as supplied by the caller.
        id: String,
        /// The commit exactly as the stored job carries it.
        commit: String,
    },
    /// A finding state is not one of the reconciliation lifecycle states.
    InvalidFindingState {
        /// The state exactly as supplied by the caller.
        state: String,
    },
    /// No finding with that identifier is stored for this repository.
    FindingNotFound {
        /// The identifier exactly as supplied by the caller.
        id: String,
    },
    /// The check named by a coverage judgement is not a built-in check.
    UnknownCheck {
        /// The check identifier exactly as supplied by the caller.
        check: String,
    },
    /// A coverage outcome is not one the check's record defines.
    UnknownOutcome {
        /// The check whose record was read.
        check: String,
        /// The outcome exactly as supplied by the caller.
        outcome: String,
    },
    /// A judgement was submitted for a commit that is not the candidate's head.
    CoverageCommitNotHead {
        /// The candidate the judgement names.
        candidate: String,
        /// The commit the judgement was submitted for.
        commit: String,
        /// The commit the candidate's branch is pinned at now.
        head: String,
    },
    /// A reviewer submission was refused before it could become coverage.
    ///
    /// The cause carries the stable reason, naming the offending evidence or the
    /// field the submission left out. A refusal writes nothing: no unit, no
    /// history row and no evidence row, so the store is left as it was found.
    CoverageRefused {
        /// The check whose judgement was refused.
        check: String,
        /// Stable reason, naming what the submission left out or named wrongly.
        reason: String,
    },
    /// A routing plan named a check whose coverage is stale.
    ///
    /// The cause carries the stable reason: the check and why its recorded
    /// judgement no longer describes the pinned head. The refusal is history, so
    /// the claim can still submit a plan whose checks are current.
    RouteCoverageStale {
        /// The check whose coverage is stale.
        check: String,
        /// Why it is stale, naming the check and what moved.
        reason: String,
    },
    /// The module named is not one this build's native analysis knows.
    ///
    /// The refusal writes nothing: no registry row is created and no result is
    /// recorded for a module the engine cannot run.
    UnknownAnalysisModule {
        /// The module identifier exactly as supplied by the caller.
        module: String,
    },
    /// A native module result names a status the lifecycle does not define.
    ///
    /// A check's outcome is not a module's status, so `passed` is refused here.
    UnknownAnalysisStatus {
        /// The module the result was recorded for.
        module: String,
        /// The status exactly as supplied by the caller.
        status: String,
    },
    /// A scan identifier this repository does not hold.
    ScanNotFound {
        /// The identifier exactly as supplied.
        id: String,
    },
    /// A task a scan's plan does not hold.
    ScanTaskNotFound {
        /// The task identifier exactly as supplied.
        task: String,
    },
    /// A task state transition the ledger does not allow.
    ScanTaskState {
        /// The task the transition was for.
        task: String,
        /// The state that was refused.
        state: String,
    },
    /// A scan budget that is not a usable bound.
    ScanBudget {
        /// The budget exactly as supplied.
        budget: i64,
    },
    /// A scan for this tree already exists and was recorded with other explicit limits.
    ScanLimitsDiffer {
        /// The scan already recorded for this request's identity.
        scan: String,
        /// The limits the recorded scan declared.
        recorded: String,
        /// The limits this request asked for.
        offered: String,
    },
    /// A wall-clock cap was offered for a scan that declares none.
    ScanSecondsUnbounded {
        /// The cap exactly as supplied.
        seconds: i64,
    },
    /// A wall-clock budget that is not a usable bound.
    ScanSeconds {
        /// The budget exactly as supplied.
        seconds: i64,
    },
    /// A concurrency bound outside the range the ledger allows.
    ScanConcurrency {
        /// The concurrency exactly as supplied.
        concurrency: i64,
    },
    /// A resume that would narrow a budget instead of widening it.
    ScanBudgetNotWidened {
        /// The budget the scan already declares.
        declared: i64,
        /// The budget the resume offered.
        offered: i64,
    },
    /// A unit judgement naming a check the catalog does not define.
    ScanUnknownCheck {
        /// The check exactly as supplied.
        check: String,
    },
    /// A `not_applicable` judgement without the rationale S10 requires.
    ScanReasonRequired {
        /// The check the judgement was for.
        check: String,
        /// The outcome that requires a reason.
        outcome: String,
    },
    /// A unit judgement for a `(path, check)` the plan never selected.
    ///
    /// The judgement is refused rather than inserted: a worker cannot widen a scan's plan by
    /// reporting a unit the plan did not contain.
    ScanUnitNotPlanned {
        /// The unit's path.
        path: String,
        /// The check the judgement was for.
        check: String,
    },
    /// A mapper annotation names a revision this store has not indexed.
    ///
    /// The commit itself is real: the store simply holds no structural graph for it, so an
    /// annotation about it would hang off nothing. A commit that does not exist is invalid usage,
    /// and this is a store that is not ready, which is why the words say "not indexed" rather
    /// than "does not exist".
    AnnotationRevisionNotIndexed {
        /// The full commit id the submission named.
        commit: String,
    },
    /// A mapper annotation cites evidence ids this store cannot resolve.
    ///
    /// Every unresolved id is named with the reason it could not resolve, in submission order, so
    /// the refusal is actionable in one round rather than one id per attempt. Ids the document
    /// could not support as written travel here beside the store's own, because one refusal is
    /// what stops an author learning by probing.
    AnnotationEvidenceUnresolved {
        /// Every offending id with its reason.
        ids: Vec<String>,
    },
    /// A stored annotation vanished between its insert and its selection.
    ///
    /// This cannot come from ordinary use: the row is written and selected back in one
    /// transaction, so a reader that sees this has a store problem, not a submission problem.
    AnnotationNotFound {
        /// The commit the annotation was about.
        commit: String,
    },
    /// A native module result states no reason for a status other than `completed`.
    ///
    /// D1: a module that did not complete states why, so a reader never takes silence
    /// for a clean run.
    AnalysisReasonRequired {
        /// The module the result was recorded for.
        module: String,
        /// The status that requires a reason.
        status: &'static str,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git { command, stderr } => write!(formatter, "{command}: {stderr}"),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Sqlite(error) => write!(formatter, "database error: {error}"),
            Self::JournalMode { mode } => write!(
                formatter,
                "could not enable write-ahead journaling; SQLite reported `{mode}`"
            ),
            Self::NonUtf8Path { path } => write!(
                formatter,
                "repository path `{}` is not valid UTF-8",
                path.display()
            ),
            Self::UnsupportedSchema { found, supported } => write!(
                formatter,
                "database schema version {found} is newer than the supported version {supported}"
            ),
            Self::SchemaShape {
                missing,
                version,
                path,
            } => write!(
                formatter,
                "the store at `{}` records schema version {version} but is missing `{missing}`; \
                 a store created by an earlier build of schema {version} is not upgraded and \
                 must be recreated: it is a file under this repository's Git directory, and the \
                 data it holds is derived, so recreating it means deleting that file and letting \
                 the next command create it again",
                path.display()
            ),
            Self::DetachedHead => write!(
                formatter,
                "HEAD is detached; pass a branch to bind a candidate"
            ),
            Self::BranchNotCommit { branch } => {
                write!(formatter, "branch `{branch}` does not resolve to a commit")
            }
            Self::RevisionNotCommit { rev } => {
                write!(formatter, "revision `{rev}` does not resolve to a commit")
            }
            Self::CandidateNotFound { id } => {
                write!(formatter, "no candidate `{id}` in this repository")
            }
            Self::CandidateAlreadyClosed { id } => {
                write!(formatter, "candidate `{id}` is already closed")
            }
            Self::BaseAdvanceUnclassified { from, to, parents } => {
                let shape = if parents.is_empty() {
                    "a root commit".to_owned()
                } else {
                    format!("parents {}", parents.join(", "))
                };
                write!(
                    formatter,
                    "commit `{to}` is neither a fast-forward of base `{from}` nor a merge \
                     whose parent is that base ({shape}); a patch identity or a cumulative \
                     diff is a discovery hint, not evidence of equivalence, so the base \
                     stays pinned and nothing is promoted"
                )
            }
            Self::RouteReplayMismatch { id } => {
                write!(
                    formatter,
                    "job `{id}` already routed a different plan; a replay must repeat it exactly"
                )
            }
            Self::ReviewAlreadyFinished { lens, state } => {
                write!(
                    formatter,
                    "the `{lens}` lens already has a {state} review for this commit, so the plan cannot queue it again"
                )
            }
            Self::JobLeaseExpired { id } => {
                write!(
                    formatter,
                    "job `{id}` is not held by an active lease; claim it again before reporting a result"
                )
            }
            Self::JobNotFound { id } => {
                write!(formatter, "no job `{id}` in this repository")
            }
            Self::JobHistory {
                candidate,
                commit,
                branch,
                error,
            } => {
                write!(
                    formatter,
                    "commit `{commit}` cannot be checked against candidate `{candidate}` on branch `{branch}`, so nothing was submitted: {error}"
                )
            }
            Self::JobCandidateNotFound { candidate, commit } => {
                write!(
                    formatter,
                    "no candidate `{candidate}` in this repository, so the branch a job for `{commit}` would review is unknown; nothing was submitted"
                )
            }
            Self::JobRevisionNotCommit {
                candidate,
                revision,
                branch,
            } => {
                write!(
                    formatter,
                    "revision `{revision}` does not resolve to a commit, so candidate `{candidate}` on branch `{branch}` cannot be checked against it; nothing was submitted"
                )
            }
            Self::JobCommitNotOnBranch {
                candidate,
                commit,
                branch,
            } => {
                write!(
                    formatter,
                    "commit `{commit}` is not in the history of branch `{branch}`, the branch of candidate `{candidate}`; a job reviews that candidate's own branch, so submit a commit it contains"
                )
            }
            Self::JobBranchUnestablished {
                candidate,
                commit,
                branch,
                head,
            } => {
                write!(
                    formatter,
                    "commit `{commit}` cannot be checked against candidate `{candidate}`: neither its branch `{branch}` nor the head `{head}` recorded for it resolves in this repository"
                )
            }
            Self::JobAlreadyFinished { id } => {
                write!(
                    formatter,
                    "job `{id}` already accepted a result and cannot be failed"
                )
            }
            Self::JobNotRoutable { id, kind } => write!(
                formatter,
                "job `{id}` is a `{kind}` job, not router work that a plan can route"
            ),
            Self::JobAlreadyFailed { id } => write!(
                formatter,
                "job `{id}` already failed and cannot accept a routing decision"
            ),
            Self::RoutePlanMismatch { field, plan, job } => write!(
                formatter,
                "routing plan field `{field}` is `{plan}`, but the job is bound to `{job}`"
            ),
            Self::RouteNotApplicable(unapplicable) => {
                write!(formatter, "{}", unapplicable.message())
            }
            Self::RouteGenerationSuperseded {
                id,
                job_generation,
                candidate_generation,
            } => write!(
                formatter,
                "job `{id}` decided for generation {job_generation}, superseded by {candidate_generation}"
            ),
            Self::GraphRevisionNotFound { commit } => {
                write!(formatter, "no stored graph revision for commit `{commit}`")
            }
            Self::HooksUnsupported { reason } => {
                write!(formatter, "unsupported hook layout: {reason}")
            }
            Self::HooksConflict { hook, reason } => {
                write!(formatter, "hook `{hook}` conflict: {reason}")
            }
            Self::HooksRecord { path, reason } => write!(
                formatter,
                "hook install record `{}` is unusable: {reason}",
                path.display()
            ),
            Self::DaemonRunning { pid: Some(pid) } => write!(
                formatter,
                "a reviewgraph daemon is already running for this repository (pid {pid}); \
                 stop it with `reviewgraph daemon stop`"
            ),
            Self::DaemonRunning { pid: None } => write!(
                formatter,
                "a reviewgraph daemon is already running for this repository; \
                 stop it with `reviewgraph daemon stop`"
            ),
            Self::Graph(error) => write!(formatter, "{error}"),
            Self::AnalysisPayload(error) => write!(formatter, "{error}"),
            Self::ReconcilePayload(error) => write!(formatter, "{error}"),
            Self::ReconcileReplayMismatch { id } => write!(
                formatter,
                "job `{id}` already reconciled a different payload for this claim attempt; a replay must repeat the stored payload exactly"
            ),
            Self::ReconcileMismatch {
                field,
                payload,
                job,
            } => write!(
                formatter,
                "submission field `{field}` is `{payload}`, but the claim is bound to `{job}`"
            ),
            Self::DuplicateReconcileOperation { identifier } => write!(
                formatter,
                "the submission proposes two operations for `{identifier}`; one submission proposes at most one operation per finding"
            ),
            Self::RelatedNotRead { id } => write!(
                formatter,
                "job `{id}` has not read its related history for this claim; read it with `rg_related` before proposing operations"
            ),
            Self::CommittedTree(error) => write!(formatter, "{error}"),
            Self::AnalysisReplayMismatch { id } => write!(
                formatter,
                "job `{id}` already recorded a different analysis; a replay must repeat the stored payload exactly"
            ),
            Self::AnalysisNotRecorded { id } => write!(
                formatter,
                "job `{id}` has no recorded analysis; related history stays locked until one is recorded"
            ),
            Self::JobNotReviewer { id, kind } => write!(
                formatter,
                "job `{id}` is a `{kind}` job, whose role is not reviewer-class"
            ),
            Self::JobCommitNotPinned { id, commit } => write!(
                formatter,
                "job `{id}` stores commit `{commit}`, which is not a pinned commit id; a job is judged at the immutable commit it was submitted for"
            ),
            Self::InvalidFindingState { state } => write!(
                formatter,
                "finding state `{state}` is not one of: {}",
                crate::FINDING_STATES.join(", ")
            ),
            Self::FindingNotFound { id } => {
                write!(formatter, "no finding `{id}` in this repository")
            }
            Self::UnknownCheck { check } => {
                write!(formatter, "check `{check}` is not a built-in check")
            }
            Self::UnknownOutcome { check, outcome } => write!(
                formatter,
                "outcome `{outcome}` is not one the record for `{check}` defines: {}",
                reviewgraph_core::catalog::Outcome::names()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::CoverageCommitNotHead {
                candidate,
                commit,
                head,
            } => write!(
                formatter,
                "candidate `{candidate}` is pinned at `{head}`, so a judgement at `{commit}` is not current; record it as historical if that is what it is"
            ),
            Self::CoverageRefused { check, reason } => {
                write!(formatter, "coverage for `{check}` is refused: {reason}")
            }
            Self::RouteCoverageStale { reason, .. } => write!(formatter, "{reason}"),
            Self::UnknownAnalysisModule { module } => write!(
                formatter,
                "module `{module}` is not a native analysis module: {}",
                reviewgraph_core::native::module_names().join(", ")
            ),
            Self::UnknownAnalysisStatus { module, status } => write!(
                formatter,
                "status `{status}` is not a native analysis status for module `{module}`: {}",
                reviewgraph_core::native::status_names().join(", ")
            ),
            Self::ScanNotFound { id } => write!(formatter, "no scan `{id}` in this repository"),
            Self::ScanTaskNotFound { task } => {
                write!(formatter, "no task `{task}` in this scan's plan")
            }
            Self::ScanTaskState { task, state } => write!(
                formatter,
                "task `{task}` cannot move to `{state}`: a terminal task stays terminal"
            ),
            Self::ScanBudget { budget } => write!(
                formatter,
                "a token budget of {budget} is not a usable bound: an explicit budget above \
                 zero is required, because a scan without one has no stated limit"
            ),
            Self::ScanLimitsDiffer {
                scan,
                recorded,
                offered,
            } => write!(
                formatter,
                "scan `{scan}` already exists for this tree with {recorded}, and this request asks \
                 for {offered}: the recorded limits are not silently replaced, so pass `scan \
                 resume {scan}` to widen its budget or start the scan under another identity"
            ),
            Self::ScanSecondsUnbounded { seconds } => write!(
                formatter,
                "this scan declares no wall-clock cap, so a cap of {seconds} seconds would narrow \
                 its budget rather than widen it: a resume only widens, so this scan can widen its \
                 token budget only"
            ),
            Self::ScanSeconds { seconds } => write!(
                formatter,
                "a wall-clock budget of {seconds} seconds is not a usable bound: a declared \
                 budget must be above zero"
            ),
            Self::ScanConcurrency { concurrency } => write!(
                formatter,
                "a concurrency of {concurrency} is outside the range a scan allows (1 to 8)"
            ),
            Self::ScanBudgetNotWidened { declared, offered } => write!(
                formatter,
                "a resume may widen a budget and never narrow it: the scan declares {declared} \
                 and the resume offered {offered}"
            ),
            Self::ScanUnknownCheck { check } => write!(
                formatter,
                "`{check}` is not a catalog check, so a scan unit cannot be judged against it"
            ),
            Self::ScanReasonRequired { check, outcome } => write!(
                formatter,
                "an `{outcome}` judgement of `{check}` requires a reason: excluded scope without \
                 a rationale is not a judgement"
            ),
            Self::ScanUnitNotPlanned { path, check } => write!(
                formatter,
                "the plan selected no unit for `{path}` with check `{check}`, so this judgement \
                 names a unit the scan did not plan"
            ),
            Self::AnnotationRevisionNotIndexed { commit } => write!(
                formatter,
                "revision `{commit}` is not indexed in this store, so it cannot carry \
                 annotations yet: the commit exists, and this store holds no structural graph \
                 for it; index the revision first"
            ),
            Self::AnnotationEvidenceUnresolved { ids } => write!(
                formatter,
                "the submission cites evidence it cannot be used as it stands: {}; each id must \
                 be a coverage or finding evidence id recorded for the candidate at this commit, \
                 a declared evidence name from the check catalog, or `<pinned commit>:<path>` \
                 naming a committed path of the revision",
                ids.join("; ")
            ),
            Self::AnnotationNotFound { commit } => write!(
                formatter,
                "the annotation about `{commit}` was stored but could not be read back; the \
                 store is inconsistent, and the submission itself was valid"
            ),
            Self::AnalysisReasonRequired { module, status } => write!(
                formatter,
                "module `{module}` reports `{status}`, which requires a reason stating why it is not `completed`"
            ),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::Graph(error) => Some(error),
            Self::AnalysisPayload(error) => Some(error),
            Self::ReconcilePayload(error) => Some(error),
            Self::CommittedTree(error) => Some(error),
            Self::JobHistory { error, .. } => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
