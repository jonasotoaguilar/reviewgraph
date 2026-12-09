//! `reviewgraph` command line: committed-tree impact and size reports, review
//! candidates, evidence retention, hooks and the daemon that reconciles recorded
//! events for one repository.
//!
//! Human-readable output is the default. `--json` emits one stable envelope on
//! stdout; every failure message also goes to stderr. Request ids are generated
//! from the invocation clock and process id, so no UUID dependency is needed.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::{Args, Parser, Subcommand};
use reviewgraph_core::contract;
use reviewgraph_core::manifest::{LensManifest, ManifestError, ReviewPrompt, lens_manifest};
use reviewgraph_core::native::edges as surface_edges;
use reviewgraph_core::native::{ModuleId, ModuleResult, ModuleStatus, surface};
use reviewgraph_core::reconcile;
use reviewgraph_core::route;
use reviewgraph_core::verify;
use reviewgraph_core::verify::VerifierPrompt;
use reviewgraph_core::worker;
use reviewgraph_core::{
    ChangeImpact, CommitSize, FileSize, ReachGapReason, SymbolChange, read_commit_delta,
    read_committed_sources, validate_max_changed_lines,
};
use reviewgraph_storage::daemon;
use reviewgraph_storage::hooks::{self, HookLayout, HookState, POST_COMMIT};
use reviewgraph_storage::{
    Candidate, CandidateFinalization, Claim, CoverageSubmission, Database, DuplicateElsewhere,
    Error as StorageError, FinalizationCoverage, FinalizationEntry, Finding, HypothesisOutcome,
    Job, JobAdmission, NewScan, NewScanUnit, OpenCandidate, PromotionReport, RecordedAnnotation,
    RecordedEvent, ResultOutcome, RetentionPreview, RouteObservation, RouteRefusal, Scan, ScanTask,
    ScanView, Staleness, SurfaceProjection, SurfaceRow, Transition, VerificationError,
    VerificationStatus,
};
use serde::Serialize;

mod worker_run;

/// The envelope schema version emitted by `--json`.
const SCHEMA_VERSION: u32 = 1;

const EXIT_INVALID_USAGE: u8 = 2;
/// The command could not run yet though nothing the caller supplied was wrong: a revision the
/// store has not indexed cannot carry annotations (PRD.md's recommended `3`).
const EXIT_NOT_READY: u8 = 3;
const EXIT_RUNTIME_FAILURE: u8 = 5;

/// The exit status of a command whose report is printed but whose work is not
/// complete: `candidate close` leaves a hypothesis awaiting its verifier.
///
/// `2` would claim the caller used the command wrongly and `5` that the command
/// failed, and neither is true: the report was produced and is on stdout. The
/// project's own contract reserves `4` for "incomplete/policy unmet" (PRD.md, the
/// recommended exit codes), which is exactly this case and no other today.
const EXIT_INCOMPLETE: u8 = 4;

/// The stable failure kind of a stored job whose commit is not a pinned id.
const COMMIT_NOT_PINNED_KIND: &str = "job_commit_not_pinned";

/// The stable failure kind of a reconciliation attempted before the claim read
/// its related history.
const RELATED_NOT_READ_KIND: &str = "related_not_recorded";

/// Whole seconds in one day, the unit retention is supplied in.
const SECONDS_PER_DAY: u64 = 86_400;

/// Default seconds between two reconciliations of the daemon.
const DEFAULT_DAEMON_INTERVAL: u64 = 60;

/// Default lease granted to one claimed review job.
const DEFAULT_JOB_LEASE_SECONDS: u64 = 60;

/// Default seconds one headless worker may run before it is killed.
const DEFAULT_WORKER_TIMEOUT_SECONDS: u64 = 180;

/// How often the daemon looks for a stop request while it waits for its interval.
const STOP_POLL: Duration = Duration::from_millis(50);

/// How long `daemon stop` waits for the daemon to finish its pass and exit.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Parser)]
#[command(
    name = "reviewgraph",
    version,
    about = "Structural review intelligence for committed Git changes.",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Report the symbols a candidate changes and the callers those symbols reach.
    Impact(ImpactArgs),
    /// Classify the committed change of a base..head delta by review size.
    Size(SizeArgs),
    /// Open, inspect, promote and close the review candidates of this repository.
    Candidate(CandidateArgs),
    /// Remove stored revision graphs no candidate references once they age out.
    Gc(GcArgs),
    /// Install, inspect and remove the hooks that capture repository events.
    Hooks(HooksArgs),
    /// Reconcile recorded events with the commits this repository's refs reach.
    Sync(SyncArgs),
    /// Start, stop and inspect the daemon that reconciles this repository.
    Daemon(DaemonArgs),
    /// Submit, list, claim, finish and fail durable review jobs.
    Job(JobArgs),
    /// Record a router's `rg_start` plan as this repository's routing decision.
    Router(RouterArgs),
    /// Report the private worker roles, their tools and their prohibitions.
    Worker(WorkerArgs),
    /// Print the lens manifest and reviewer prompt the check catalog derives.
    Catalog(CatalogArgs),
    /// Report and record the check coverage one candidate carries.
    Coverage(CoverageArgs),
    /// Report and change the native analysis modules this repository runs.
    Analysis(AnalysisArgs),
    /// Print the security attack surface inventory of one committed tree.
    ///
    /// Five lanes, in FR-24's order: entry points, trust boundaries, access controls, sinks
    /// and security configuration, grouped by the entry's own directory. Every entry states
    /// one of the four provenance words — this cut produces `repository_mapping` for a whole
    /// tree it read and `partial_scan` when a scope or an unread path limited the pass, and
    /// never `full_scan`, which means every selected in-scope check was attempted inside a
    /// budget.
    ///
    /// Coverage is projected per `(surface unit, check, evidence fingerprint, lens version)`
    /// from the store's existing coverage and finding rows when `--candidate` names one: a
    /// unit reads `verified` only when every applicable check is current and passed with no
    /// unresolved finding, and `finding`, `stale` and `unverified` are shown together by the
    /// documented precedence `finding > stale > unverified > verified`. `not_applicable` is
    /// excluded scope, never a pass, and evaluated and clean-current coverage are reported
    /// separately. Nothing here is stored: the map is a projection, not a second database, and it
    /// is read through a connection that cannot write — a store found in DELETE journal mode is
    /// left in DELETE mode.
    Surface(SurfaceArgs),
    /// Start, inspect and promote a Deep Scan of one committed tree.
    ///
    /// A scan is an explicit run, never automatic: nothing installs, hooks or daemon work starts
    /// one (S15). It pins one committed tree, the lens and its versions, the scope and an explicit
    /// budget, and it is independent of every development candidate. Completion is **derived**
    /// from the units it planned and judged — a scan whose tasks all finished but left units
    /// unjudged is incomplete, because finishing a task is not judging a unit (S17).
    ///
    /// This build launches no worker, so a run records its plan and reports the semantic tasks as
    /// not attempted (S14); `scan task` and `scan unit` are where a fleet reports its progress and
    /// its judgements. Scan evidence enters a candidate's overlay only through `scan promote`,
    /// which refuses a scan whose commit is not the candidate's pinned head.
    Scan(ScanArgs),
    /// Submit and report the security annotations a mapper proposes about one revision.
    ///
    /// `map submit` reads an `rg_map_submit` document, checks it against the contract, and stores
    /// it with `mapper` provenance. It is a proposal: the document cannot claim `native`, cannot
    /// declare an exact edge, and cannot cite evidence the store does not hold — each refusal
    /// names the field or the ids. `map show` reports what the revision carries, native facts
    /// never among them, because a native annotation is the projection `surface` draws from the
    /// store's own rows and is not a stored annotation at all. `map show` is a read that leaves
    /// the store as it found it: it writes no row, adds no sidecar and keeps the journal mode it
    /// read.
    Map(MapArgs),
}

#[derive(Debug, Args)]
struct ImpactArgs {
    /// Git repository to read; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Base revision to compare against.
    #[arg(long, value_name = "REV")]
    base: String,

    /// Candidate head revision.
    #[arg(long, value_name = "REV", default_value = "HEAD")]
    head: String,

    /// Maximum resolved call-edge distance to follow from each changed symbol.
    #[arg(long, value_name = "N", default_value_t = 3)]
    depth: u32,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct SizeArgs {
    /// Git repository to read; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Base revision to compare against.
    #[arg(long, value_name = "REV")]
    base: String,

    /// Candidate head revision.
    #[arg(long, value_name = "REV", default_value = "HEAD")]
    head: String,

    /// Largest changed-line count still reviewed automatically.
    #[arg(
        long,
        value_name = "N",
        default_value_t = reviewgraph_core::DEFAULT_MAX_CHANGED_LINES
    )]
    auto_max: u64,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct CandidateArgs {
    #[command(subcommand)]
    action: CandidateAction,
}

#[derive(Debug, Subcommand)]
enum CandidateAction {
    /// Bind a candidate to a branch with a pinned base, or return the active one.
    Open(CandidateOpenArgs),
    /// Report the candidates this repository stores.
    Status(CandidateStatusArgs),
    /// Advance a candidate's tracked base along a fast-forward or a merge.
    ///
    /// The advance is decided from Git ancestry alone: the new base has to be a
    /// descendant of the pinned base, or a merge whose parents include it. Anything
    /// else is refused as invalid usage and nothing is written — a patch identity or a
    /// cumulative diff is a discovery hint, never evidence of equivalence.
    ///
    /// The report names every judged check whose coverage still applies and every one
    /// whose input moved, which is then stale and has to be judged again. Open findings
    /// are preserved, a confirmed resolution stays confirmed, and an unconfirmed fix is
    /// carried as unverified. A branch that does not yet contain the new base keeps its
    /// base pinned, and the command reports that and exits with status 4 (incomplete).
    Promote(CandidatePromoteArgs),
    /// Close a candidate, keeping its record and binding as history.
    ///
    /// The report says whether verification is complete: `verification incomplete`
    /// means a hypothesis the candidate proposed still waits for its verifier. The
    /// command never waits for one; it prints the report and exits with status 4
    /// (incomplete) while any challenge is outstanding, and 0 once none is.
    Close(CandidateCloseArgs),
}

#[derive(Debug, Args)]
struct CandidateOpenArgs {
    /// Git repository to bind; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Base revision to pin to the commit it resolves to now.
    #[arg(long, value_name = "REV")]
    base: String,

    /// Branch to bind; defaults to the branch checked out in the repository.
    #[arg(long, value_name = "BRANCH")]
    branch: Option<String>,

    /// Statement of intent recorded with the candidate.
    #[arg(long, value_name = "TEXT")]
    intent: Option<String>,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct CandidatePromoteArgs {
    /// Git repository holding the candidate; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Candidate whose tracked base advances.
    #[arg(long, value_name = "ID")]
    candidate: String,

    /// Reference the base advances to, resolved when the command runs.
    ///
    /// It has to be a fast-forward of the pinned base or a merge whose parents
    /// include it; anything else is refused rather than guessed at.
    #[arg(long, value_name = "REF")]
    to: String,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct CandidateCloseArgs {
    /// Git repository holding the candidate; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Candidate identifier to close; mutually exclusive with --branch.
    #[arg(long, value_name = "ID", conflicts_with = "branch")]
    candidate: Option<String>,

    /// Branch whose active candidate to close; defaults to the current branch.
    #[arg(long, value_name = "NAME")]
    branch: Option<String>,

    /// Why the candidate is closed; preserved with the record.
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct CandidateStatusArgs {
    /// Git repository to read; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Candidate identifier; defaults to every candidate of the repository.
    #[arg(long, value_name = "ID")]
    candidate: Option<String>,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct GcArgs {
    /// Git repository to collect from; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Retention in whole days; only revisions older than this are collectable.
    #[arg(
        long,
        value_name = "DAYS",
        default_value_t = 14,
        allow_negative_numbers = true
    )]
    older_than_days: i64,

    /// Report what would be removed without deleting anything.
    #[arg(long)]
    dry_run: bool,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct HooksArgs {
    #[command(subcommand)]
    action: HooksAction,
}

#[derive(Debug, Subcommand)]
enum HooksAction {
    /// Install the dispatcher, chaining a hook that already exists.
    Install(HookTargetArgs),
    /// Report what is installed, what is chained and what conflicts.
    Status(HookTargetArgs),
    /// Remove the dispatcher and restore every hook it replaced.
    Uninstall(HookTargetArgs),
    /// Record one hook event; called by the installed hooks themselves.
    Record(HookRecordArgs),
}

/// The repository one hook command works on.
#[derive(Debug, Args)]
struct HookTargetArgs {
    /// Git repository to manage hooks in; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct HookRecordArgs {
    #[command(flatten)]
    target: HookTargetArgs,

    /// Hook kind that observed the event; this build records `post-commit`.
    #[arg(long, value_name = "KIND")]
    kind: String,
}

#[derive(Debug, Args)]
struct SyncArgs {
    /// Git repository to reconcile; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct DaemonArgs {
    #[command(subcommand)]
    action: DaemonAction,
}

#[derive(Debug, Subcommand)]
enum DaemonAction {
    /// Reconcile at startup, then on the interval, until asked to stop.
    Start(DaemonStartArgs),
    /// Ask the running daemon to finish its pass and exit.
    Stop(DaemonTargetArgs),
    /// Report whether a daemon runs here and when it last reconciled.
    Status(DaemonTargetArgs),
}

#[derive(Debug, Args)]
struct DaemonStartArgs {
    #[command(flatten)]
    target: DaemonTargetArgs,

    /// Seconds between reconciliations, after the one at startup.
    #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_DAEMON_INTERVAL)]
    interval: u64,
}

#[derive(Debug, Args)]
struct DaemonTargetArgs {
    /// Git repository to serve; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct JobArgs {
    #[command(subcommand)]
    action: JobAction,
}

#[derive(Debug, Subcommand)]
enum JobAction {
    /// Store a job for a candidate's current generation, or return the stored one.
    Submit(JobSubmitArgs),
    /// Report the jobs this repository stores, oldest first.
    List(JobListArgs),
    /// Claim one due job under a lease, growing its attempt count.
    Claim(JobClaimArgs),
    /// Accept the result of a job whose generation is still current.
    Finish(JobFinishArgs),
    /// Mark a job failed, releasing its lease.
    Fail(JobFailArgs),
    /// Record a reviewer's `rg_analysis` payload, unlocking related history.
    Analysis(JobAnalysisArgs),
    /// Report the findings whose scope intersects a job's commit.
    Related(JobRelatedArgs),
    /// Validate a reviewer's `rg_submit` proposals and apply the ones that hold.
    Reconcile(JobReconcileArgs),
    /// Validate an independent verifier's `rg_verify_submit` decision, or record a
    /// runtime verification request.
    Verify(JobVerifyArgs),
    /// Report one finding's reconciliation history, oldest first.
    Transitions(JobTransitionsArgs),
    /// Report the protocol violations recorded for this repository's jobs.
    Violations(JobViolationsArgs),
}

#[derive(Debug, Args)]
struct JobTargetArgs {
    /// Git repository holding the queue; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct JobSubmitArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Candidate the job is created for.
    #[arg(long, value_name = "ID")]
    candidate: String,

    /// Commit the job reviews: it must be in the candidate's branch.
    #[arg(long, value_name = "SHA")]
    commit: String,

    /// Kind of work, e.g. `review` or `native`.
    #[arg(long, value_name = "KIND")]
    kind: String,
}

#[derive(Debug, Args)]
struct JobListArgs {
    #[command(flatten)]
    target: JobTargetArgs,
}

#[derive(Debug, Args)]
struct JobClaimArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// How long the claim holds the job, in whole seconds.
    #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_JOB_LEASE_SECONDS)]
    lease_seconds: u64,
}

#[derive(Debug, Args)]
struct JobFinishArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Job whose result is being submitted.
    #[arg(long, value_name = "ID")]
    job: String,

    /// Lease token printed by `job claim`; it proves this caller holds the job.
    #[arg(long, value_name = "TOKEN")]
    lease_token: String,
}

#[derive(Debug, Args)]
struct JobFailArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Job to mark failed.
    #[arg(long, value_name = "ID")]
    job: String,

    /// Lease token printed by `job claim`; it proves this caller holds the job.
    #[arg(long, value_name = "TOKEN")]
    lease_token: String,

    /// Why the job failed; preserved with the record.
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,
}

#[derive(Debug, Args)]
struct JobAnalysisArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Job whose analysis is being recorded.
    #[arg(long, value_name = "ID")]
    job: String,

    /// Lease token printed by `job claim`; it proves this caller holds the job.
    #[arg(long, value_name = "TOKEN")]
    lease_token: String,

    /// `rg_analysis` payload document, or `-` to read it from standard input.
    #[arg(long, value_name = "PATH", default_value = "-")]
    file: String,
}

#[derive(Debug, Args)]
struct JobRelatedArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Reviewer job whose commit is being related to stored history.
    #[arg(long, value_name = "ID")]
    job: String,

    /// Lease token printed by `job claim`; it proves this caller holds the job.
    #[arg(long, value_name = "TOKEN")]
    lease_token: String,
}

#[derive(Debug, Args)]
struct JobReconcileArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Reviewer job whose proposals are being reconciled.
    #[arg(long, value_name = "ID")]
    job: String,

    /// Lease token printed by `job claim`; it proves this caller holds the job.
    #[arg(long, value_name = "TOKEN")]
    lease_token: String,

    /// `rg_submit` payload document, or `-` to read it from standard input.
    #[arg(long, value_name = "PATH", default_value = "-")]
    file: String,
}

#[derive(Debug, Args)]
struct JobVerifyArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Verify job whose decision is being submitted.
    #[arg(long, value_name = "ID")]
    job: String,

    /// Lease token printed by `job claim`; it proves this caller holds the job.
    #[arg(long, value_name = "TOKEN")]
    lease_token: String,

    /// `rg_verify_submit` payload document, or `-` to read it from standard input.
    #[arg(long, value_name = "PATH")]
    file: Option<String>,

    /// Ask for runtime validation instead of submitting a decision.
    ///
    /// The request is recorded and answered `inconclusive`: this build has no
    /// tested isolation backend, so nothing is executed and no result is inferred.
    #[arg(long)]
    runtime: bool,

    /// Hypothesis the `--runtime` request names; repeat for a batch.
    #[arg(long = "hypothesis", value_name = "ID")]
    hypothesis: Vec<String>,
}

#[derive(Debug, Args)]
#[command(group(
    clap::ArgGroup::new("selector")
        .required(true)
        .args(["finding", "job", "key"])
))]
struct JobTransitionsArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Finding whose history is listed, by identifier or deduplication key.
    #[arg(long, value_name = "ID|KEY")]
    finding: Option<String>,

    /// Every transition one job recorded, including the creates no finding owns.
    #[arg(long, value_name = "ID")]
    job: Option<String>,

    /// History of the finding one deduplication key names.
    #[arg(long, value_name = "KEY")]
    key: Option<String>,
}

#[derive(Debug, Args)]
struct JobViolationsArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Job whose violations to report; defaults to every job of the repository.
    #[arg(long, value_name = "ID")]
    job: Option<String>,
}

#[derive(Debug, Args)]
struct RouterArgs {
    #[command(subcommand)]
    action: RouterAction,
}

#[derive(Debug, Subcommand)]
enum RouterAction {
    /// Accept a router's plan and enqueue one review job per selected lens.
    Submit(RouterSubmitArgs),
    /// Report the plans this repository's engine refused to route, oldest first.
    Refusals(RouterRefusalsArgs),
}

#[derive(Debug, Args)]
struct RouterRefusalsArgs {
    #[command(flatten)]
    target: JobTargetArgs,
}

#[derive(Debug, Args)]
struct RouterSubmitArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Router job whose lease the plan is submitted under.
    #[arg(long, value_name = "ID")]
    job: String,

    /// Lease token printed by `job claim`; it proves this caller holds the job.
    #[arg(long, value_name = "TOKEN")]
    lease_token: String,

    /// `rg_start` plan document, or `-` to read it from standard input.
    #[arg(long, value_name = "PATH", default_value = "-")]
    document: String,
}

#[derive(Debug, Args)]
struct WorkerArgs {
    #[command(subcommand)]
    action: WorkerAction,
}

#[derive(Debug, Subcommand)]
enum WorkerAction {
    /// Report every worker role with the tools it may call and what it may never do.
    Roles(WorkerRolesArgs),
    /// Accept or refuse a worker tool document for the role that must hold it.
    Check(WorkerCheckArgs),
    /// Start one headless worker and classify what came back.
    Run(WorkerRunArgs),
}

#[derive(Debug, Args)]
struct WorkerCheckArgs {
    /// Worker tool whose contract checks the document.
    #[arg(long, value_name = "NAME")]
    tool: String,

    /// Worker role that must hold the tool.
    #[arg(long, value_name = "ROLE", required_unless_present = "job")]
    role: Option<String>,

    /// Job kind whose role must hold the tool.
    #[arg(long, value_name = "KIND", conflicts_with = "role")]
    job: Option<String>,

    /// JSON document to check, or `-` to read it from standard input.
    #[arg(long, value_name = "PATH", default_value = "-")]
    document: String,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct WorkerRolesArgs {
    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct CatalogArgs {
    #[command(subcommand)]
    action: CatalogAction,
}

#[derive(Debug, Subcommand)]
enum CatalogAction {
    /// Render the checks one lens owns and what each of them requires.
    Manifest(CatalogRenderArgs),
    /// Render the reviewer prompt one lens's manifest produces.
    Prompt(CatalogRenderArgs),
    /// Render the independent verifier prompt the catalog and the contract derive.
    ///
    /// It is versioned with the catalog exactly as the lens prompts are, and it is
    /// the whole of what a verifier is told: the hypothesis and its evidence, what
    /// to look for, what each decision means and what it may not touch.
    Verifier(CatalogVerifierArgs),
}

#[derive(Debug, Args)]
struct CatalogVerifierArgs {
    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct CatalogRenderArgs {
    /// Lens to render; one of the five registered lenses.
    #[arg(long, value_name = "LENS")]
    lens: String,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct CoverageArgs {
    #[command(subcommand)]
    action: Option<CoverageAction>,

    #[command(flatten)]
    target: JobTargetArgs,

    /// Candidate whose coverage is reported; required unless a subcommand is used.
    #[arg(long, value_name = "ID")]
    candidate: Option<String>,
}

#[derive(Debug, Subcommand)]
enum CoverageAction {
    /// Record one check's judgement of a candidate at a pinned commit.
    Record(CoverageRecordArgs),
}

#[derive(Debug, Args)]
struct CoverageRecordArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Candidate the judgement belongs to.
    #[arg(long, value_name = "ID")]
    candidate: String,

    /// Check being judged, e.g. `correctness/behavior_contract`.
    #[arg(long, value_name = "CHECK")]
    check: String,

    /// Outcome the check reached: passed, failed, not_applicable or inconclusive.
    #[arg(long, value_name = "OUTCOME")]
    outcome: String,

    /// Commit the judgement was made at.
    #[arg(long, value_name = "SHA")]
    commit: String,

    /// Evidence id the judgement rests on; repeat for each one.
    ///
    /// It has to touch the reviewed change: a name the judged check's record declares,
    /// a `<commit>:<path>` citation of the judged revision for source code the change
    /// shows or a kind the check declares, or an identifier recorded at the judged
    /// commit on a symbol the change shows. A bare commit names no path and is refused,
    /// and a pass or failure names every evidence the check's record requires.
    #[arg(long = "evidence", value_name = "ID")]
    evidence: Vec<String>,

    /// Record a judgement at a commit that is not the candidate's pinned head.
    ///
    /// A historical judgement never becomes the current verdict; it is kept so a
    /// late result stays visible instead of replacing newer coverage.
    #[arg(long)]
    historical: bool,

    /// Why a `not_applicable` check does not apply; required for that outcome.
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,

    /// What an `inconclusive` check is missing; required for that outcome.
    #[arg(long, value_name = "TEXT")]
    missing: Option<String>,
}

#[derive(Debug, Args)]
struct SurfaceArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Reference whose committed tree is inventoried; defaults to HEAD.
    ///
    /// The tree is read from the commit's own objects, so staged, unstaged and untracked
    /// worktree state never participates. An explicit branch or commit is supported and a
    /// reference that does not resolve to a commit is refused as invalid usage.
    #[arg(long = "ref", value_name = "REV", default_value = "HEAD")]
    reference: String,

    /// Candidate whose stored coverage and findings are projected onto the inventory.
    ///
    /// Without it the inventory is printed with every row `unverified` and the report says
    /// so: an inventory of a bare tree has no judgements behind it. With it, each applicable
    /// `(surface unit, check, evidence fingerprint, lens version)` row states what the
    /// store's own coverage says, and the four labels are projections of that state.
    #[arg(long, value_name = "ID")]
    candidate: Option<String>,

    /// Repository-relative path the pass is limited to.
    ///
    /// A limited pass reads part of the tree, so its provenance is `partial_scan` and never
    /// `repository_mapping`: the map says what it read and nothing more.
    #[arg(long, value_name = "PATH")]
    scope: Option<String>,

    /// The most call edges one traversal follows from one start node.
    ///
    /// The bound is stated in the report, and reaching it makes a trace partial with the
    /// truncation named: a pair beyond the bound is not established, which is not the same
    /// statement as "no path exists". A depth of zero is refused.
    #[arg(
        long,
        value_name = "DEPTH",
        default_value_t = reviewgraph_core::native::edges::MAX_TRACE_DEPTH
    )]
    depth: usize,
}

#[derive(Debug, Args)]
struct AnalysisArgs {
    #[command(subcommand)]
    action: AnalysisAction,
}

#[derive(Debug, Subcommand)]
enum AnalysisAction {
    /// Report every module, its documented default, its version and its result.
    ///
    /// A module this build has no analyzer for reports `unsupported`, a disabled one
    /// `skipped`, and a module whose recorded version is not the one this build declares
    /// `stale`. None of those is a clean run, and the reason each one states says which
    /// it is.
    Status(JobTargetArgs),
    /// Run every module this build ships against one candidate's pinned commit.
    ///
    /// The change's added and modified files are read from the pinned commit, never the
    /// worktree. A module that reports a finding publishes it `proposed`, so it appears
    /// as unverified instead of being taken as a finding. A module that finds nothing is
    /// still `completed`, and says what it read. The dependencies module checks the
    /// change's `Cargo.toml`/`Cargo.lock` and `package.json`/`package-lock.json` deltas
    /// against the advisory cache the engine owns at
    /// `<git-common-dir>/reviewgraph/advisories.json`; a cache that is absent or older
    /// than thirty days reports `stale` with the path or the age, and a change that
    /// names no resolved version reports `unsupported`, so neither is a clean run. The
    /// rules module matches its catalog against the change's committed TypeScript,
    /// JavaScript and Rust source: a match becomes one `proposed` finding only while the
    /// change holds more occurrences of it — the rule and the line's text — than the base
    /// commit's version of the same file did, so a second match is never hidden behind an
    /// older one of the same shape, and a change whose source is in another
    /// language reports `unsupported` naming that language. Its other checks stay
    /// unreviewed rather than passing, and a match is a shape, not a proven defect.
    /// The documentation module reads the change's external API — the module-level
    /// `export` and `pub` declarations it adds or changes — against the repository's own
    /// documentation at the pinned commit: each association states its origin, the run's
    /// UTC instant and the version the repository declares or `unverifiable`, an exported
    /// item nothing documents becomes one `proposed` finding that is not proof the change
    /// is wrong, and the module is `skipped` until `analysis enable documentation` because
    /// it is opted out by default. The tests module associates the change's changed tests
    /// with its changed production files statically — a changed test that names a
    /// declaration a changed production file declares, or one that sits beside it by the
    /// naming convention — and reports two gaps only: a changed production file no changed
    /// test names, and a changed test whose production file the change deletes. It executes
    /// no project code and reads no test result, so an association says nothing about
    /// whether a test ran or passed, and the module is `skipped` until `analysis enable
    /// tests` because it is opted out by default. No module reads the network or starts a
    /// process.
    Run(AnalysisRunArgs),
    /// Enable one module, recording the change for this repository.
    Enable(AnalysisModuleArgs),
    /// Disable one module; its next result is `skipped` and its checks stay unreviewed.
    Disable(AnalysisModuleArgs),
}

#[derive(Debug, Args)]
struct AnalysisRunArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Candidate whose pinned commit the modules read.
    #[arg(long, value_name = "ID")]
    candidate: String,
}

#[derive(Debug, Args)]
struct AnalysisModuleArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Module to change: secrets, dependencies, rules, documentation or tests.
    #[arg(value_name = "MODULE")]
    module: String,

    /// Record the documentation module's network opt-in, so a retrieval is permitted.
    ///
    /// Only the documentation module has a network opt-in, and asking for one elsewhere is
    /// refused instead of recorded. This build ships no network client, so a run with the
    /// opt-in on reports `failed` saying no request was made and reads the network not at
    /// all; `--no-network` is how a person takes the decision back.
    #[arg(long, conflicts_with = "no_network")]
    network: bool,

    /// Clear the documentation module's network opt-in, leaving the module enabled.
    #[arg(long)]
    no_network: bool,
}

#[derive(Debug, Args)]
struct WorkerRunArgs {
    /// Git repository whose store holds the isolated agent directory; defaults to the current directory.
    #[arg(long, value_name = "PATH", default_value = ".")]
    repo: PathBuf,

    /// Worker role whose allowlist the process receives.
    #[arg(long, value_name = "ROLE")]
    role: String,

    /// Durable job the worker executes.
    #[arg(long, value_name = "ID")]
    job: String,

    /// Lease token proving this caller holds the job; never placed in the prompt.
    #[arg(long, value_name = "TOKEN")]
    lease_token: String,

    /// Immutable prompt file passed as the worker's system prompt.
    #[arg(long, value_name = "PATH")]
    prompt: PathBuf,

    /// Provider/model the worker must use.
    #[arg(long, value_name = "PROVIDER/MODEL")]
    model: String,

    /// Seconds the worker may run before it and its children are killed.
    #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_WORKER_TIMEOUT_SECONDS)]
    timeout: u64,

    /// Pi binary to run; defaults to `pi`.
    #[arg(long, value_name = "PATH", default_value = "pi")]
    binary: String,

    /// Explicit worker extension; defaults to the package module for the role.
    #[arg(long, value_name = "PATH")]
    extension: Option<PathBuf>,

    /// File whose appearance requests cancellation of the run.
    #[arg(long, value_name = "PATH")]
    cancel_file: Option<PathBuf>,

    /// Emit one stable JSON envelope on stdout instead of the human report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct MapArgs {
    #[command(subcommand)]
    action: MapAction,
}

#[derive(Debug, Subcommand)]
enum MapAction {
    /// Validate one mapper's `rg_map_submit` document and store it as a `mapper` annotation.
    Submit(MapSubmitArgs),
    /// Report the annotations one revision carries, and what its evidence could resolve from.
    Show(MapShowArgs),
}

#[derive(Debug, Args)]
struct MapSubmitArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Reference the annotation is about; the document must name the same commit and tree.
    ///
    /// The store must already hold this revision's structural graph. A commit that does not
    /// exist is refused as invalid usage; a commit the store has not indexed is refused as not
    /// ready, because nothing is wrong with it and the revision is simply not stored yet.
    #[arg(long = "ref", value_name = "REV", default_value = "HEAD")]
    reference: String,

    /// Candidate whose scan proposed the annotation.
    ///
    /// Without it the annotation is bound to the revision alone. With it, recorded coverage and
    /// finding evidence can resolve too, and the report states which sources were available.
    #[arg(long, value_name = "ID")]
    candidate: Option<String>,

    /// `rg_map_submit` payload document, or `-` to read it from standard input.
    #[arg(long, value_name = "PATH", default_value = "-")]
    file: String,
}

#[derive(Debug, Args)]
struct MapShowArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Reference whose annotations are reported; defaults to HEAD.
    #[arg(long = "ref", value_name = "REV", default_value = "HEAD")]
    reference: String,

    /// Candidate whose annotations are reported; without it, every annotation of the revision.
    #[arg(long, value_name = "ID")]
    candidate: Option<String>,
}

/// One accepted submission, as `map submit` reports it.
#[derive(Debug, Serialize)]
struct MapSubmitReport {
    repository: String,
    database: String,
    annotation_id: i64,
    commit: String,
    tree: String,
    candidate: Option<String>,
    provenance: String,
    confidence: String,
    scope: Option<String>,
    nodes: usize,
    edges: usize,
    checks: usize,
    evidence: usize,
    gaps: usize,
    /// True when this exact submission was already stored, in which case nothing was written.
    duplicate: bool,
    submitted_at: String,
}

/// The annotations one revision carries, and the evidence sources a submission could consult.
#[derive(Debug, Serialize)]
struct MapShowReport {
    repository: String,
    database: String,
    commit: String,
    candidate: Option<String>,
    annotations: Vec<MapAnnotationReport>,
}

#[derive(Debug, Serialize)]
struct MapEvidenceSourceReport {
    available: bool,
    ids: usize,
}

#[derive(Debug, Serialize)]
struct MapAnnotationReport {
    id: i64,
    provenance: String,
    confidence: String,
    tool: String,
    scope: Option<String>,
    submitted_at: String,
    nodes: Vec<MapNodeReport>,
    edges: Vec<MapEdgeReport>,
    checks: Vec<MapCheckReport>,
    evidence: Vec<MapEvidenceReport>,
    gaps: Vec<MapGapReport>,
    /// Per source, for this submission: whether it could resolve an id from there, and how many
    /// of its ids did. The two come from one pass, so a block never contradicts itself.
    sources: BTreeMap<String, MapEvidenceSourceReport>,
}

#[derive(Debug, Serialize)]
struct MapNodeReport {
    key: String,
    path: String,
    name: Option<String>,
    line_start: Option<usize>,
    line_end: Option<usize>,
    kind: String,
    note: String,
}

/// One annotation edge, always inferred.
///
/// `derivation` and `exact` are stated rather than derived from a stored column, because the
/// column admits one value: there is no stored form in which this edge is exact.
#[derive(Debug, Serialize)]
struct MapEdgeReport {
    from: String,
    to: String,
    kind: String,
    inferred: bool,
    derivation: &'static str,
    exact: bool,
    confidence: String,
    basis: String,
}

#[derive(Debug, Serialize)]
struct MapCheckReport {
    node: String,
    check: String,
    reason: String,
}

#[derive(Debug, Serialize)]
struct MapEvidenceReport {
    id: String,
    source: String,
}

#[derive(Debug, Serialize)]
struct MapGapReport {
    kind: String,
    path: Option<String>,
    line: Option<usize>,
    note: String,
}

#[derive(Debug, Args)]
struct ScanArgs {
    #[command(subcommand)]
    action: ScanAction,
}

#[derive(Debug, Subcommand)]
enum ScanAction {
    /// Pin one committed tree, plan its units and record the run.
    Start(ScanStartArgs),
    /// Report one scan's pin, plan, progress, budget and completion.
    Status(ScanStatusArgs),
    /// Report one scan in full, as S18 spells it out.
    ///
    /// The same stored rows the other commands write, read once: planned, completed and incomplete
    /// tasks with the reason each incomplete one is incomplete; current evaluated and clean
    /// coverage at the pin; the inventory's uncertainty as the plan recorded it; findings by
    /// severity and verification — `not_attempted`, with the reason, because no hunter runs and a
    /// finding requires a candidate; the exclusions and their rationales; the unknowns the run
    /// could not settle; cost, which is `unmeasured` and never `0`; the elapsed time from the
    /// stored timestamps; and the checkpoint a resume would continue from.
    Report(ScanStatusArgs),
    /// Advance one plan task, as a fleet reports it.
    Task(ScanTaskArgs),
    /// Record one unit judgement, as a fleet reports it.
    Unit(ScanUnitArgs),
    /// Widen one scan's budget; the pin never changes and a budget never narrows.
    Resume(ScanResumeArgs),
    /// Stop a scan from scheduling more work, keeping what it recorded.
    Cancel(ScanCancelArgs),
    /// Offer a scan's evidence to a candidate's overlay.
    Promote(ScanPromoteArgs),
}

#[derive(Debug, Args)]
struct ScanStartArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Reference the scan pins; defaults to `reviewgraph.scan.base`.
    ///
    /// There is deliberately no `HEAD` fallback: "scan this repository" must never silently mean
    /// "scan whatever is checked out". When the key is unset and no ref is given, the command is
    /// refused and names both.
    #[arg(long = "ref", value_name = "REV")]
    reference: Option<String>,

    /// Lens the scan reads under; security is the default.
    #[arg(long, value_name = "ID", default_value = reviewgraph_core::scan::DEFAULT_LENS)]
    lens: String,

    /// Repository-relative path the scan is limited to.
    #[arg(long, value_name = "PATH")]
    scope: Option<String>,

    /// `full` plans every in-scope unit; `delta` plans what changed since a baseline.
    #[arg(long, value_name = "MODE", default_value = "full")]
    mode: String,

    /// The baseline a delta scan measures against; required for `--mode delta`.
    #[arg(long, value_name = "ID")]
    baseline: Option<String>,

    /// The explicit token budget the scan declares.
    ///
    /// Nothing in this build measures tokens, so the budget is a declared limit and a worker's
    /// reported usage is compared with it; the cost itself is reported as unmeasured, never zero.
    #[arg(long = "max-tokens", value_name = "N")]
    max_tokens: i64,

    /// The wall-clock budget the scan declares.
    #[arg(long = "max-seconds", value_name = "N")]
    max_seconds: Option<i64>,

    /// How many workers the run may use.
    #[arg(
        long,
        value_name = "N",
        default_value_t = reviewgraph_core::scan::DEFAULT_CONCURRENCY
    )]
    concurrency: usize,
}

#[derive(Debug, Args)]
struct ScanStatusArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Scan to report.
    #[arg(value_name = "ID")]
    scan: String,
}

#[derive(Debug, Args)]
struct ScanTaskArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Scan whose task is being advanced.
    #[arg(long, value_name = "ID")]
    scan: String,

    /// The task identifier from the scan's plan.
    #[arg(long, value_name = "ID")]
    task: String,

    /// The state the task reached.
    #[arg(long, value_name = "STATE")]
    state: String,

    /// Why the task failed or stopped.
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,

    /// The tokens the worker reports using for this task.
    #[arg(long, value_name = "N")]
    tokens: Option<i64>,
}

#[derive(Debug, Args)]
struct ScanUnitArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Scan whose unit is being judged.
    #[arg(long, value_name = "ID")]
    scan: String,

    /// The unit's repository-relative path.
    #[arg(long, value_name = "PATH")]
    path: String,

    /// The unit's symbol name, when its line declares one.
    #[arg(long, value_name = "NAME")]
    name: Option<String>,

    /// The catalog check the unit is judged against.
    #[arg(long, value_name = "CHECK")]
    check: String,

    /// The planned row's evidence fingerprint.
    ///
    /// A surface unit is one shape at one place, so two shapes of one path can carry the same
    /// check. The fingerprint is what tells those planned rows apart, and it is the plan's, never
    /// the worker's: omitting it is only possible when the plan holds one row for the triple.
    #[arg(long = "fingerprint", value_name = "FINGERPRINT")]
    fingerprint: Option<String>,

    /// `passed`, `failed`, `not_applicable` or `inconclusive`.
    #[arg(long, value_name = "OUTCOME")]
    outcome: String,

    /// Why, required for `not_applicable`.
    #[arg(long, value_name = "TEXT")]
    reason: Option<String>,

    /// What an `inconclusive` judgement is missing.
    #[arg(long, value_name = "TEXT")]
    missing: Option<String>,

    /// An evidence id the judgement rests on; repeatable.
    #[arg(long = "evidence", value_name = "ID")]
    evidence: Vec<String>,
}

#[derive(Debug, Args)]
struct ScanResumeArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Scan to resume.
    #[arg(value_name = "ID")]
    scan: String,

    /// The widened token budget; it may not be smaller than the declared one.
    #[arg(long = "max-tokens", value_name = "N")]
    max_tokens: Option<i64>,

    /// The widened wall-clock budget.
    #[arg(long = "max-seconds", value_name = "N")]
    max_seconds: Option<i64>,
}

#[derive(Debug, Args)]
struct ScanCancelArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Scan to cancel.
    #[arg(value_name = "ID")]
    scan: String,

    /// Why the scan was cancelled.
    #[arg(long, value_name = "TEXT")]
    reason: String,
}

#[derive(Debug, Args)]
struct ScanPromoteArgs {
    #[command(flatten)]
    target: JobTargetArgs,

    /// Scan whose evidence is offered.
    #[arg(long, value_name = "ID")]
    scan: String,

    /// Candidate whose overlay would receive it.
    #[arg(long, value_name = "ID")]
    candidate: String,
}

/// What a scan reports: its pin, its plan, its progress, its budget and whether it is complete.
#[derive(Debug, Serialize)]
struct ScanReport {
    repository: String,
    database: String,
    scan: String,
    /// True when an identical request already created this scan, so nothing was written.
    duplicate: bool,
    reference: String,
    commit: String,
    tree: String,
    lens: String,
    lens_version: String,
    rules_version: String,
    catalog_version: i64,
    scope: Option<String>,
    /// What this scan's plan covers, in one sentence: a delta's counts are the delta's, and a
    /// scoped pass's are the scope's, so neither is ever read as the whole tree.
    scope_statement: String,
    /// `full` or `delta`: what this scan's own work is.
    mode: String,
    /// The scan this one measures against, absent for a full scan. This field is the only place
    /// the word "baseline" names an object, so a reader never has to decide which of two meanings
    /// a sentence has.
    baseline: Option<ScanBaselineReport>,
    budget: ScanBudgetReport,
    state: String,
    stop_reason: Option<String>,
    /// Always `not_attempted` in this build, with the reason stated: no worker is launched.
    semantic_tasks: &'static str,
    semantic_reason: String,
    plan: ScanPlanReport,
    tasks: ScanTasksReport,
    units: ScanUnitsReport,
    /// Coverage and cleanliness at the pin, as one partition of the planned units.
    coverage: ScanCoverageReport,
    /// Every `not_applicable` unit with the rationale that excluded it.
    exclusions: Vec<ScanExclusionItem>,
    /// What the run could not establish, stated rather than omitted.
    unknowns: ScanUnknownsReport,
    /// Findings are not attempted by a scan in this build, and severity and verification say so.
    findings: ScanFindingsReport,
    /// The inventory's own uncertainty, carried from the plan.
    uncertainty: ScanUncertaintyReport,
    /// Derived from the units and the plan, never from the tasks alone.
    complete: bool,
    /// Why the scan is not complete, in the words of the rule it breaks; absent when it is.
    incomplete_reason: Option<String>,
    /// `unmeasured`: nothing in this build measures tokens or money. A value, never a zero.
    cost: &'static str,
    elapsed_seconds: i64,
    checkpoint: ScanCheckpointReport,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Serialize)]
struct ScanBudgetReport {
    tokens: i64,
    seconds: Option<i64>,
    concurrency: i64,
    /// The tokens workers reported using; absent until one reports.
    reported_tokens: Option<i64>,
}

#[derive(Debug, Serialize)]
struct ScanPlanReport {
    units: usize,
    tasks: usize,
    subsystems: Vec<String>,
    paths: Vec<String>,
    /// How much of the repository the inventory read, in FR-24's words.
    inventory_provenance: String,
}

#[derive(Debug, Serialize)]
struct ScanTasksReport {
    /// Every task of the plan.
    total: usize,
    /// Tasks a worker finished.
    completed: usize,
    /// Tasks that are not completed, whatever their state.
    incomplete: usize,
    planned: usize,
    claimed: usize,
    finished: usize,
    failed: usize,
    stopped: usize,
    /// Every task of the plan, so a caller can name the one it advances.
    items: Vec<ScanTaskItem>,
}

#[derive(Debug, Serialize)]
struct ScanTaskItem {
    id: String,
    partition: String,
    kind: String,
    state: String,
    reason: Option<String>,
    tokens: Option<i64>,
    attempts: i64,
    /// Why this task is not completed; absent only when it is.
    incomplete_reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct ScanBaselineReport {
    /// The scan this one measures against.
    scan: String,
    /// That scan's commit.
    commit: String,
    /// Whether that scan is complete, derived by the same rule as this one.
    complete: bool,
    /// Why it is not, when it is not.
    incomplete_reason: Option<String>,
}

/// Coverage at the pin as one partition of the planned units.
///
/// The counts are additive on purpose: `planned = unjudged + stale + excluded + evaluated` and
/// `evaluated = clean + failed + inconclusive`, so a reader can check the report against itself
/// instead of trusting a number that may have drifted from the rows.
#[derive(Debug, Serialize)]
struct ScanCoverageReport {
    planned: usize,
    /// Planned units that are not excluded: the denominator coverage is read against.
    denominator: usize,
    unjudged: usize,
    /// Judged under a check definition that has since moved: historical, never current.
    stale: usize,
    /// `not_applicable` with its rationale: excluded from the denominator, never a pass.
    excluded: usize,
    /// Judged, current and not excluded.
    evaluated: usize,
    /// Evaluated with no failed and no inconclusive check: what "clean" means at a pin.
    clean: usize,
    failed: usize,
    inconclusive: usize,
}

#[derive(Debug, Serialize)]
struct ScanExclusionItem {
    path: String,
    name: Option<String>,
    check: String,
    evidence: String,
    /// The rationale that excluded the unit; `not_applicable` is refused without one.
    reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct ScanUnknownsReport {
    /// Judgements that could not establish their question, with what they lacked.
    inconclusive: Vec<ScanInconclusiveItem>,
    /// Tasks that failed or stopped, with the reason their worker gave.
    failed_tasks: Vec<ScanUnknownTaskItem>,
    /// `not_carried`: the map's standing unknowns are the inventory's, not a scan's.
    map: &'static str,
    map_reason: String,
}

#[derive(Debug, Serialize)]
struct ScanInconclusiveItem {
    path: String,
    name: Option<String>,
    check: String,
    evidence: String,
    missing: Option<String>,
    reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct ScanUnknownTaskItem {
    id: String,
    partition: String,
    kind: String,
    state: String,
    reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct ScanFindingsReport {
    /// False in this build: no hunter runs, and a finding requires a candidate.
    attempted: bool,
    reason: String,
    /// The severity and verification of the findings the scan would have produced.
    by_severity: &'static str,
    by_verification: &'static str,
}

#[derive(Debug, Serialize)]
struct ScanUncertaintyReport {
    /// How much of the repository the inventory read, in FR-24's words.
    inventory_provenance: String,
    /// Why the provenance is what it is, carried from the plan.
    reason: String,
    /// Whether the bounded read stopped before the tree was exhausted.
    truncated: bool,
    /// The bound it stopped at, present exactly when it stopped.
    limit: Option<i64>,
    /// The committed paths the inventory could not establish.
    unknown_count: i64,
}

/// The plan's units and the judgements recorded against them.
///
/// The outcome tallies here are the **recorded** judgements, whatever check version they were made
/// under: a stale row keeps its outcome and is counted here. `coverage` is the standing at the pin
/// and counts only current rows, so the two are different questions and are never summed together.
#[derive(Debug, Serialize)]
struct ScanUnitsReport {
    planned: usize,
    judged: usize,
    /// Planned units with no judgement: what "incomplete" counts, whatever the tasks say.
    incomplete: usize,
    passed: usize,
    failed: usize,
    not_applicable: usize,
    inconclusive: usize,
    /// Every planned unit, so a fleet can name the row it judged and a reader can see which rows
    /// are still unjudged.
    items: Vec<ScanUnitItem>,
}

#[derive(Debug, Serialize)]
struct ScanUnitItem {
    path: String,
    name: Option<String>,
    check: String,
    /// The inventory's evidence fingerprint: the plan's own identity for the row.
    evidence: String,
    /// Whether the judgement was made under a check definition that has since moved. A stale row
    /// is historical: it is in `coverage.stale` and in neither of the current lists.
    stale: bool,
    outcome: Option<String>,
    reason: Option<String>,
    missing: Option<String>,
    evidence_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ScanCheckpointReport {
    /// Tasks a resume would start, by partition.
    not_started: Vec<String>,
    /// Tasks a worker holds now, by partition.
    in_flight: Vec<String>,
    /// Unjudged units, by path.
    unjudged_paths: Vec<String>,
}

fn main() -> ExitCode {
    let wants_json = std::env::args_os().any(|arg| arg.to_str() == Some("--json"));
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) if error.use_stderr() => {
            let message = error.to_string();
            let message = message.trim_end();
            if wants_json {
                print_json_failure("invalid_usage", message);
            }
            eprintln!("{message}");
            return ExitCode::from(EXIT_INVALID_USAGE);
        }
        Err(error) => {
            // Help and version are not failures: clap prints them to stdout.
            if error.print().is_err() {
                return ExitCode::from(EXIT_RUNTIME_FAILURE);
            }
            return ExitCode::SUCCESS;
        }
    };
    match dispatch(&cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            if !failure.reported {
                if wants_json {
                    print_json_failure(failure.kind, &failure.message);
                }
                eprintln!("{}", failure.message);
            }
            ExitCode::from(failure.code)
        }
    }
}

/// Run one command, printing its human report or its JSON envelope.
fn dispatch(command: &Command) -> Result<(), Failure> {
    match command {
        Command::Impact(args) => {
            let report = report(args)?;
            if args.json {
                print_json(&report.data, &report.warnings);
            } else {
                print_human(&report.data);
            }
            Ok(())
        }
        Command::Size(args) => {
            let size = size_report(args)?;
            if args.json {
                print_json(&size, &[]);
            } else {
                print_size_human(&size);
            }
            Ok(())
        }
        Command::Candidate(args) => match &args.action {
            CandidateAction::Open(args) => {
                let opened = open_candidate(args)?;
                if args.json {
                    print_json(&opened, &[]);
                } else {
                    print_open_human(&opened);
                }
                Ok(())
            }
            CandidateAction::Status(args) => {
                let status = candidate_status(args)?;
                if args.json {
                    print_json(&status, &[]);
                } else {
                    print_status_human(&status);
                }
                Ok(())
            }
            CandidateAction::Promote(args) => {
                let promoted = promote_candidate(args)?;
                if args.json {
                    print_json(&promoted, &[]);
                } else {
                    print_promote_human(&promoted);
                }
                // A pinned base and a check that has to be judged again are work owed,
                // not a failure: the report is on stdout and only the exit code says so.
                if promoted.incomplete {
                    Err(Failure::reported(EXIT_INCOMPLETE))
                } else {
                    Ok(())
                }
            }
            CandidateAction::Close(args) => {
                let closed = close_candidate(args)?;
                if args.json {
                    print_json(&closed, &[]);
                } else {
                    print_close_human(&closed);
                }
                // An unfinished challenge is not a command failure: the report is
                // on stdout and only the exit code says a verifier still owes a
                // decision. Nothing is waited for.
                if closed.findings.verification_complete {
                    Ok(())
                } else {
                    Err(Failure::reported(EXIT_INCOMPLETE))
                }
            }
        },
        Command::Gc(args) => {
            let (retention, warnings) = collect(args)?;
            if args.json {
                print_json(&retention, &warnings);
            } else {
                print_retention_human(&retention);
                for warning in &warnings {
                    eprintln!("note: {}", warning.reason);
                }
            }
            Ok(())
        }
        Command::Hooks(args) => match &args.action {
            HooksAction::Install(target) => {
                let report = hooks_report(hooks::install(&target.repo))?;
                print_hook_report(&report, target.json);
                Ok(())
            }
            HooksAction::Status(target) => {
                let report = hooks_report(hooks::status(&target.repo))?;
                print_hook_report(&report, target.json);
                Ok(())
            }
            HooksAction::Uninstall(target) => {
                let report = hooks_report(hooks::uninstall(&target.repo))?;
                print_hook_report(&report, target.json);
                Ok(())
            }
            HooksAction::Record(args) => {
                let recorded = record_event(args)?;
                if args.target.json {
                    print_json(&recorded, &[]);
                } else {
                    print_event_human(&recorded);
                }
                Ok(())
            }
        },
        Command::Sync(args) => {
            let report = synchronize(args)?;
            let warnings = if report.detached_head {
                vec![Warning {
                    kind: "detached_head",
                    reason: "commits on HEAD are not on a branch and are not recorded",
                    count: 1,
                }]
            } else {
                Vec::new()
            };
            if args.json {
                print_json(&report, &warnings);
            } else {
                print_sync_human(&report);
            }
            Ok(())
        }
        Command::Daemon(args) => match &args.action {
            DaemonAction::Start(args) => {
                let report = start_daemon(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_daemon_human(&report);
                }
                Ok(())
            }
            DaemonAction::Stop(target) => {
                let report = stop_daemon(target)?;
                if target.json {
                    print_json(&report, &[]);
                } else {
                    print_daemon_stop_human(&report);
                }
                Ok(())
            }
            DaemonAction::Status(target) => {
                let report = daemon_status(target)?;
                if target.json {
                    print_json(&report, &[]);
                } else {
                    print_daemon_status_human(&report);
                }
                Ok(())
            }
        },
        Command::Job(args) => match &args.action {
            JobAction::Submit(args) => {
                let report = submit_job(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_submit_human(&report);
                }
                Ok(())
            }
            JobAction::List(args) => {
                let report = list_jobs(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_list_human(&report);
                }
                Ok(())
            }
            JobAction::Claim(args) => {
                let report = claim_job(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_claim_human(&report);
                }
                Ok(())
            }
            JobAction::Finish(args) => {
                let report = finish_job(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_result_human(&report);
                }
                Ok(())
            }
            JobAction::Fail(args) => {
                let report = fail_job(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_fail_human(&report);
                }
                Ok(())
            }
            JobAction::Analysis(args) => {
                let report = record_analysis(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_analysis_human(&report);
                }
                Ok(())
            }
            JobAction::Related(args) => {
                let report = related_findings(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_related_human(&report);
                }
                Ok(())
            }
            JobAction::Reconcile(args) => {
                let report = reconcile_job(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_reconcile_human(&report);
                }
                Ok(())
            }
            JobAction::Verify(args) => {
                let report = verify_job(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_verify_human(&report);
                }
                Ok(())
            }
            JobAction::Transitions(args) => {
                let report = job_transitions(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_transitions_human(&report);
                }
                Ok(())
            }
            JobAction::Violations(args) => {
                let report = job_violations(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_job_violations_human(&report);
                }
                Ok(())
            }
        },
        Command::Router(args) => match &args.action {
            RouterAction::Submit(args) => {
                let report = submit_route(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_router_submit_human(&report);
                }
                Ok(())
            }
            RouterAction::Refusals(args) => {
                let report = route_refusals(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_router_refusals_human(&report);
                }
                Ok(())
            }
        },
        Command::Worker(args) => match &args.action {
            WorkerAction::Roles(args) => {
                let report = worker_roles();
                if args.json {
                    print_json(&report, &[]);
                } else {
                    print_worker_roles_human(&report);
                }
                Ok(())
            }
            WorkerAction::Check(args) => {
                let report = check_worker_document(args)?;
                if args.json {
                    print_json(&report, &[]);
                } else {
                    print_worker_check_human(&report);
                }
                Ok(())
            }
            WorkerAction::Run(args) => {
                let report = run_worker(args)?;
                if args.json {
                    print_worker_run_json(&report);
                } else {
                    print_worker_run_human(&report);
                }
                // A classified run that did not submit is incomplete, not a
                // command failure: its report is already on stdout and only the
                // exit code says the run produced no result.
                if report.succeeded() {
                    Ok(())
                } else {
                    Err(Failure::reported(EXIT_RUNTIME_FAILURE))
                }
            }
        },
        Command::Catalog(args) => match &args.action {
            CatalogAction::Manifest(args) => {
                let manifest = lens_manifest(&args.lens).map_err(manifest_failure)?;
                if args.json {
                    print_json(&ManifestReport::from(&manifest), &[]);
                } else {
                    print!("{}", manifest.text());
                }
                Ok(())
            }
            CatalogAction::Prompt(args) => {
                let prompt = lens_manifest(&args.lens)
                    .map_err(manifest_failure)?
                    .prompt();
                if args.json {
                    print_json(&PromptReport::from(&prompt), &[]);
                } else {
                    print!("{}", prompt.text);
                }
                Ok(())
            }
            CatalogAction::Verifier(args) => {
                let prompt = verify::verifier_prompt()
                    .map_err(|error| Failure::runtime(error.to_string()))?;
                if args.json {
                    print_json(&VerifierPromptReport::from(&prompt), &[]);
                } else {
                    print!("{}", prompt.text);
                }
                Ok(())
            }
        },
        Command::Coverage(args) => match &args.action {
            Some(CoverageAction::Record(args)) => {
                let report = record_coverage(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_coverage_record_human(&report);
                }
                Ok(())
            }
            None => {
                let candidate = args.candidate.as_deref().ok_or_else(|| {
                    Failure::invalid_usage(
                        "`coverage` needs `--candidate`, or use `coverage record`".to_owned(),
                    )
                })?;
                let report = coverage_report(&args.target, candidate)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_coverage_human(&report);
                }
                Ok(())
            }
        },
        Command::Analysis(args) => match &args.action {
            AnalysisAction::Status(target) => {
                let report = analysis_status(target)?;
                if target.json {
                    print_json(&report, &[]);
                } else {
                    print_analysis_human(&report);
                }
                Ok(())
            }
            AnalysisAction::Run(args) => analysis_run(args),
            AnalysisAction::Enable(args) => analysis_change(args, true),
            AnalysisAction::Disable(args) => analysis_change(args, false),
        },
        Command::Surface(args) => {
            let report = surface_report(args)?;
            if args.target.json {
                print_json(&report, &[]);
            } else {
                print_surface_human(&report);
            }
            Ok(())
        }
        Command::Scan(args) => match &args.action {
            ScanAction::Start(args) => {
                let report = scan_start(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_scan_human(&report);
                }
                Ok(())
            }
            ScanAction::Status(args) => {
                let report = scan_status(&args.target, &args.scan)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_scan_human(&report);
                }
                Ok(())
            }
            ScanAction::Report(args) => {
                let report = scan_status(&args.target, &args.scan)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_scan_report_human(&report);
                }
                Ok(())
            }
            ScanAction::Task(args) => {
                let report = scan_task(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_scan_human(&report);
                }
                Ok(())
            }
            ScanAction::Unit(args) => {
                let report = scan_unit(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_scan_human(&report);
                }
                Ok(())
            }
            ScanAction::Resume(args) => {
                let report = scan_resume(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_scan_human(&report);
                }
                Ok(())
            }
            ScanAction::Cancel(args) => {
                let report = scan_cancel(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_scan_human(&report);
                }
                Ok(())
            }
            ScanAction::Promote(args) => {
                let report = scan_promote(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_scan_promote_human(&report);
                }
                Ok(())
            }
        },
        Command::Map(args) => match &args.action {
            MapAction::Submit(args) => {
                let report = map_submit(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_map_submit_human(&report);
                }
                Ok(())
            }
            MapAction::Show(args) => {
                let report = map_show(args)?;
                if args.target.json {
                    print_json(&report, &[]);
                } else {
                    print_map_show_human(&report);
                }
                Ok(())
            }
        },
    }
}

/// Report every native analysis module of this repository.
fn analysis_status(target: &JobTargetArgs) -> Result<NativeAnalysisReport, Failure> {
    let database = Database::open(&target.repo).map_err(Failure::runtime)?;
    Ok(NativeAnalysisReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        modules: database
            .analysis()
            .map_err(native_analysis_failure)?
            .iter()
            .map(NativeModuleReport::from)
            .collect(),
    })
}

/// Run every native analysis module this build ships at one candidate's pinned commit.
///
/// The report states each module's own result, what it read and what it reported, so a
/// module that found nothing is still visible as a completed run with its counts. A
/// module that reports `failed` is a real error — the committed tree could not be read —
/// so the report is printed and the command exits as a runtime failure instead of
/// looking like a clean run.
fn analysis_run(args: &AnalysisRunArgs) -> Result<(), Failure> {
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let runs = database
        .run_analysis(&args.candidate)
        .map_err(native_analysis_failure)?;
    let failed = runs
        .iter()
        .any(|run| run.module.status == ModuleStatus::Failed);
    let report = NativeAnalysisRunReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        candidate_id: args.candidate.clone(),
        commit: runs
            .first()
            .map(|run| run.commit.clone())
            .unwrap_or_default(),
        modules: runs.iter().map(NativeModuleRunReport::from).collect(),
    };
    if args.target.json {
        print_json(&report, &[]);
    } else {
        print_analysis_run_human(&report);
    }
    if failed {
        return Err(Failure::reported(EXIT_RUNTIME_FAILURE));
    }
    Ok(())
}

/// Enable or disable one native analysis module, reporting its state afterwards.
///
/// The store refuses a module this build does not know before it writes anything, so a
/// refused change leaves every module exactly as it was.
///
/// The network opt-in is a second decision (S8, D5) and belongs to the documentation
/// module alone: `--network` and `--no-network` are refused for any other module instead
/// of being recorded somewhere they mean nothing, and `--network` is refused with
/// `analysis disable` because a disabled module holds no standing decision. Neither flag
/// makes a retrieval happen — this build ships no network client, which the module's
/// `failed` reason states — and `--no-network` is how a person takes the decision back.
fn analysis_change(args: &AnalysisModuleArgs, enabled: bool) -> Result<(), Failure> {
    let network = match (args.network, args.no_network) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    };
    if let Some(network) = network {
        if args.module != ModuleId::Documentation.as_str() {
            return Err(Failure::invalid_usage(format!(
                "module `{}` has no network opt-in: the documentation module is the one \
                 module with a network path, and this build answers it for that module only",
                args.module
            )));
        }
        if network && !enabled {
            return Err(Failure::invalid_usage(
                "`--network` records an opt-in for a module that runs, so it belongs with \
                 `analysis enable`; `analysis disable` clears the opt-in a module was given"
                    .to_owned(),
            ));
        }
    }
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let change = database
        .set_module_enabled(&args.module, enabled)
        .map_err(native_analysis_failure)?;
    let mut changed = change.changed;
    let module = match network {
        Some(network) => {
            let opt_in = database
                .set_documentation_network(network)
                .map_err(native_analysis_failure)?;
            changed |= opt_in.changed;
            opt_in.module
        }
        None => change.module,
    };
    let report = NativeAnalysisChangeReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        changed,
        module: NativeModuleReport::from(&module),
    };
    if args.target.json {
        print_json(&report, &[]);
    } else {
        print_analysis_change_human(&report);
    }
    Ok(())
}

/// Classify a native analysis refusal: an unknown module or status is the caller's
/// mistake, while a store or Git failure is this build's.
fn native_analysis_failure(error: StorageError) -> Failure {
    match error {
        StorageError::UnknownAnalysisModule { .. }
        | StorageError::UnknownAnalysisStatus { .. }
        | StorageError::AnalysisReasonRequired { .. } => Failure::invalid_usage(error.to_string()),
        other => Failure::runtime(other),
    }
}

/// Classify a derivation failure: an unknown lens is the caller's mistake,
/// while a catalog record the manifest needs and does not have is this build's.
fn manifest_failure(error: ManifestError) -> Failure {
    match error {
        ManifestError::UnknownLens { .. } => Failure::invalid_usage(error.to_string()),
        _ => Failure::runtime(error),
    }
}

/// Install, inspect or remove hooks, reporting the store failure it hit.
fn hooks_report(outcome: Result<hooks::HookStatus, StorageError>) -> Result<HooksReport, Failure> {
    Ok(HooksReport::from(outcome.map_err(Failure::runtime)?))
}

fn print_hook_report(report: &HooksReport, json: bool) {
    if json {
        print_json(report, &[]);
    } else {
        print_hooks_human(report);
    }
}

/// Record one observed hook event, logging instead of failing the Git command.
fn record_event(args: &HookRecordArgs) -> Result<EventData, Failure> {
    if args.kind != POST_COMMIT {
        return Err(Failure::invalid_usage(format!(
            "this build records the `{POST_COMMIT}` hook, not `{}`",
            args.kind
        )));
    }
    match hooks::record_post_commit(&args.target.repo) {
        Ok(recorded) => {
            // A pass reconciles more than this one commit, which is how a commit
            // made while the hooks were bypassed is noticed right away rather
            // than at the next interval. The daemon may not be running; the mark
            // costs a file write and is read by whoever is listening.
            daemon::DaemonPaths::request_pass(&args.target.repo);
            Ok(EventData::from(recorded))
        }
        Err(error) => {
            // A hook must never fail the Git command that ran it, so the failure
            // is appended beside the store and reconciliation can recover it.
            let _ = hooks::log_failure(&args.target.repo, &format!("{}: {error}", args.kind));
            Err(Failure::runtime(error))
        }
    }
}

/// Reconcile recorded events with the commits the repository's refs reach.
fn synchronize(args: &SyncArgs) -> Result<SyncReport, Failure> {
    let mut database = Database::open(&args.repo).map_err(Failure::runtime)?;
    let sync = database.sync_events(&args.repo).map_err(Failure::runtime)?;
    Ok(SyncReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        detached_head: sync.detached_head,
        recorded: sync.recorded,
        already_recorded: sync.already_recorded,
        marked_missing: sync.marked_missing,
    })
}

/// Reconcile at startup, then on the interval, until asked to stop.
///
/// The daemon is the repository's only reconciliation writer, so it takes the
/// store directory's lease before it touches anything and keeps it until it has
/// recorded its stop. A pass that fails is recorded with its reason and retried
/// on the next interval: it never ends the daemon.
fn start_daemon(args: &DaemonStartArgs) -> Result<DaemonRunReport, Failure> {
    if args.interval == 0 {
        return Err(Failure::invalid_usage(
            "the daemon interval must be at least 1 second, got 0".to_owned(),
        ));
    }
    let interval = Duration::from_secs(args.interval);
    let paths = daemon::DaemonPaths::resolve(&args.target.repo).map_err(Failure::runtime)?;
    let lease = paths.acquire().map_err(|error| match error {
        StorageError::DaemonRunning { .. } => Failure::invalid_usage(error.to_string()),
        other => Failure::runtime(other),
    })?;
    // The wake mark is read before anything that can take time, so a wake that
    // arrives while a pass is running is still newer than what this loop has
    // seen and earns its own pass instead of being swallowed.
    let mut seen = paths.wake_stamp();
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    database.record_daemon_start().map_err(Failure::runtime)?;
    eprintln!(
        "daemon pid {} reconciling `{}` every {}s",
        lease.pid(),
        path_text(database.repository().common_dir()),
        args.interval
    );

    let mut passes = 0u64;
    let mut failures = 0u64;
    loop {
        passes += 1;
        match database.sync_events(&args.target.repo) {
            Ok(_) => database
                .record_daemon_reconciled()
                .map_err(Failure::runtime)?,
            Err(error) => {
                let reason = error.to_string();
                eprintln!("reconciliation failed: {reason}");
                database
                    .record_daemon_failure(&reason)
                    .map_err(Failure::runtime)?;
                failures += 1;
            }
        }
        if wait_for_wake_or_stop(&paths, lease.pid(), interval, &mut seen) {
            break;
        }
    }
    paths.clear_stop().map_err(Failure::runtime)?;
    database.record_daemon_stop().map_err(Failure::runtime)?;
    drop(lease);

    Ok(DaemonRunReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        pid: std::process::id(),
        interval: args.interval,
        passes,
        failures,
    })
}

/// Wait out one interval, returning early when asked to stop or woken by a hook.
///
/// A hook cannot know whether a daemon is listening and must not wait to find
/// out, so it leaves a mark and this loop turns the mark into a pass. Returning
/// `true` means stop; a wake returns `false` early so the next pass runs now.
fn wait_for_wake_or_stop(
    paths: &daemon::DaemonPaths,
    pid: u32,
    interval: Duration,
    seen: &mut Option<std::time::SystemTime>,
) -> bool {
    let deadline = Instant::now() + interval;
    loop {
        if paths.stop_requested(pid) {
            return true;
        }
        let stamp = paths.wake_stamp();
        if stamp != *seen {
            *seen = stamp;
            return false;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(STOP_POLL.min(remaining));
    }
}

/// Ask the running daemon to finish its pass and exit, and report what happened.
fn stop_daemon(target: &DaemonTargetArgs) -> Result<DaemonStopReport, Failure> {
    let paths = daemon::DaemonPaths::resolve(&target.repo).map_err(Failure::runtime)?;
    let state = paths.state().map_err(Failure::runtime)?;
    let report = |stopped: bool, pid: Option<u32>| DaemonStopReport {
        repository: path_text(paths.common_dir()),
        stopped,
        pid,
    };
    if !state.running {
        return Ok(report(false, None));
    }
    // A stop is addressed to one process, so a request an earlier daemon left
    // behind can never end this one.
    let Some(pid) = state.pid else {
        return Err(Failure::runtime(
            "the running daemon has not recorded its process id yet; retry the stop",
        ));
    };
    paths.request_stop(pid).map_err(Failure::runtime)?;

    let deadline = Instant::now() + STOP_TIMEOUT;
    loop {
        if !paths.state().map_err(Failure::runtime)?.running {
            return Ok(report(true, Some(pid)));
        }
        if Instant::now() >= deadline {
            return Err(Failure::runtime(format!(
                "daemon pid {pid} did not stop within {}s",
                STOP_TIMEOUT.as_secs()
            )));
        }
        std::thread::sleep(STOP_POLL);
    }
}

/// Report whether a daemon runs here, and what the store remembers of it.
fn daemon_status(target: &DaemonTargetArgs) -> Result<DaemonStatusReport, Failure> {
    // Which daemon is running is the lease; when it started, last reconciled and
    // last failed is the store, so both answers survive a restart of the machine.
    let paths = daemon::DaemonPaths::resolve(&target.repo).map_err(Failure::runtime)?;
    let lease = paths.state().map_err(Failure::runtime)?;
    let database = Database::open(&target.repo).map_err(Failure::runtime)?;
    let record = database.daemon_record().map_err(Failure::runtime)?;

    Ok(DaemonStatusReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        running: lease.running,
        pid: lease.running.then_some(lease.pid).flatten(),
        started_at: if lease.running {
            record.as_ref().and_then(|record| record.started_at.clone())
        } else {
            None
        },
        last_reconciled_at: record
            .as_ref()
            .and_then(|record| record.last_reconciled_at.clone()),
        last_failure_at: record
            .as_ref()
            .and_then(|record| record.last_failure_at.clone()),
        last_failure_reason: record
            .as_ref()
            .and_then(|record| record.last_failure_reason.clone()),
    })
}

/// Open a candidate for a branch, or return the active one it already has.
fn open_candidate(args: &CandidateOpenArgs) -> Result<OpenReport, Failure> {
    let request = OpenCandidate {
        base: &args.base,
        branch: args.branch.as_deref(),
        intent: args.intent.as_deref(),
    };
    // A rejected request must leave no store behind, so the revisions are
    // resolved before the database is created.
    Database::validate_open_request(&args.repo, &request).map_err(candidate_failure)?;
    let mut database = Database::open(&args.repo).map_err(candidate_failure)?;
    let candidate = database
        .open_candidate(&args.repo, &request)
        .map_err(candidate_failure)?;

    Ok(OpenReport {
        repository: path_text(database.repository().common_dir()),
        candidate: CandidateReport::from(candidate),
    })
}

/// Close a candidate by identifier, or the active one of a branch.
///
/// A candidate that is already closed reports the same finalization instead of
/// failing: the record it closed is still what the orchestrator needs, and a repeat
/// must neither duplicate the report nor rewrite the recorded reason. A repeat with
/// no reason, or with exactly the recorded one, is idempotent. A different reason is
/// refused before anything is written, because silently keeping the old reason would
/// report a closure the caller did not ask for.
fn close_candidate(args: &CandidateCloseArgs) -> Result<CloseReport, Failure> {
    let mut database = Database::open(&args.repo).map_err(candidate_failure)?;
    let candidate = match &args.candidate {
        Some(id) => match database.close_candidate(id, args.reason.as_deref()) {
            Ok(candidate) => candidate,
            Err(StorageError::CandidateAlreadyClosed { .. }) => {
                let candidate = database
                    .candidate(id)
                    .map_err(candidate_failure)?
                    .ok_or_else(|| {
                        candidate_failure(StorageError::CandidateNotFound { id: id.clone() })
                    })?;
                repeat_close(candidate, args.reason.as_deref())?
            }
            Err(error) => return Err(candidate_failure(error)),
        },
        None => match database.close_active_candidate(
            &args.repo,
            args.branch.as_deref(),
            args.reason.as_deref(),
        ) {
            Ok(candidate) => candidate,
            Err(error @ StorageError::CandidateNotFound { .. }) => {
                match database
                    .newest_candidate_on_branch(&args.repo, args.branch.as_deref())
                    .map_err(candidate_failure)?
                {
                    Some(candidate) if candidate.state == "closed" => {
                        repeat_close(candidate, args.reason.as_deref())?
                    }
                    _ => return Err(candidate_failure(error)),
                }
            }
            Err(error) => return Err(candidate_failure(error)),
        },
    };
    let findings = database
        .finalization(&candidate.id)
        .map_err(candidate_failure)?;
    let analysis = database
        .candidate_analysis(&candidate.id)
        .map_err(candidate_failure)?;

    Ok(CloseReport {
        repository: path_text(database.repository().common_dir()),
        candidate: CandidateReport::from(candidate),
        coverage: findings
            .coverage
            .iter()
            .map(FinalizationCoverageReport::from)
            .collect(),
        findings: FindingsReport::new(&database, findings),
        analysis: analysis.iter().map(CloseModuleReport::from).collect(),
    })
}

/// Accept a repeat close only when it asks for the reason already recorded.
///
/// No reason on the repeat is idempotent whatever the stored reason. A requested
/// reason must equal the stored one; anything else is a conflict that names both
/// sides and writes nothing.
fn repeat_close(candidate: Candidate, requested: Option<&str>) -> Result<Candidate, Failure> {
    let Some(requested) = requested else {
        return Ok(candidate);
    };
    if candidate.closed_reason.as_deref() == Some(requested) {
        return Ok(candidate);
    }
    let recorded = match candidate.closed_reason.as_deref() {
        Some(reason) => format!("reason `{reason}`"),
        None => "no reason".to_owned(),
    };
    Err(Failure::runtime(format!(
        "candidate `{}` is already closed with {recorded}; refusing to replace it with reason `{requested}`",
        candidate.id
    )))
}

/// Report every stored candidate, or exactly the one asked for.
fn candidate_status(args: &CandidateStatusArgs) -> Result<StatusReport, Failure> {
    let database = Database::open(&args.repo).map_err(candidate_failure)?;
    let candidates = match &args.candidate {
        Some(id) => {
            let candidate = database.candidate(id).map_err(candidate_failure)?;
            vec![candidate.ok_or_else(|| {
                candidate_failure(StorageError::CandidateNotFound { id: id.clone() })
            })?]
        }
        None => database.candidates().map_err(candidate_failure)?,
    };

    Ok(StatusReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        candidates: candidates.into_iter().map(CandidateReport::from).collect(),
    })
}

/// Classify a store failure: a detached HEAD is usage, everything else runtime.
fn candidate_failure(error: StorageError) -> Failure {
    match error {
        StorageError::DetachedHead => Failure::invalid_usage(error.to_string()),
        other => Failure::runtime(other),
    }
}

/// Advance one candidate's tracked base, refusing an advance it cannot classify.
///
/// A revision that does not resolve and an advance that is neither a fast-forward nor a
/// merge of the pinned base are caller mistakes, so both are invalid usage; a Git or
/// store failure stays the runtime class.
fn promote_candidate(args: &CandidatePromoteArgs) -> Result<PromoteReport, Failure> {
    let mut database = Database::open(&args.repo).map_err(Failure::runtime)?;
    let promoted = database
        .promote_candidate(&args.repo, &args.candidate, &args.to)
        .map_err(promotion_failure)?;
    Ok(PromoteReport::new(&database, promoted))
}

/// Classify a promotion refusal: an advance outside the supported paths is usage.
fn promotion_failure(error: StorageError) -> Failure {
    match error {
        StorageError::RevisionNotCommit { .. } | StorageError::BaseAdvanceUnclassified { .. } => {
            Failure::invalid_usage(error.to_string())
        }
        other => Failure::runtime(other),
    }
}

/// Submit one job for the candidate's current generation.
fn submit_job(args: &JobSubmitArgs) -> Result<JobSubmitReport, Failure> {
    // A job is a promise that this commit will be reviewed. Accepting a commit
    // that does not exist, or an empty kind, would store that promise with
    // nothing behind it, so both are refused before the store is opened.
    let kind = args.kind.trim();
    if kind.is_empty() || kind.len() != args.kind.len() {
        return Err(Failure::invalid_usage(
            "the job kind must be a non-empty name without surrounding space".to_owned(),
        ));
    }
    // Every question this command asks is asked before the store is opened — which candidate this
    // is, the branch it recorded, the commit the revision names, and whether that commit is in that
    // branch's history — because `Database::open` rewrites a store left in another journal mode,
    // and a refusal must not change the store it refuses against. The job is judged at one
    // immutable commit for the same reason: `HEAD` and its full id are then the same job, and a
    // query days later cannot drift to whatever the ref points at then.
    let commit = match reviewgraph_storage::job_admission(
        &args.target.repo,
        &args.candidate,
        &args.commit,
    )
    .map_err(Failure::runtime)?
    {
        JobAdmission::Ready { commit } => commit,
        JobAdmission::Refused(error) => return Err(job_storage_failure(error)),
        // The store could not be read, so nothing is established here: the revision is resolved for
        // the job's identity and the writer asks the same questions again. A revision that names no
        // commit is still refused without opening anything.
        JobAdmission::Unknown => reviewgraph_core::resolve_commit(&args.target.repo, &args.commit)
            .map_err(|error| {
                Failure::invalid_usage(format!(
                    "revision `{}` does not resolve to a commit; candidate `{}` was named and the branch it records could not be read from this store, so nothing was submitted: {error}",
                    args.commit, args.candidate
                ))
            })?,
    };
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let submitted = database
        .submit_job(&args.candidate, &commit, kind)
        .map_err(job_storage_failure)?;
    Ok(JobSubmitReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        job: JobReport::from(submitted.job),
        duplicate: submitted.duplicate,
    })
}

/// Report the stored queue, oldest first.
fn list_jobs(args: &JobListArgs) -> Result<JobListReport, Failure> {
    let database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let jobs = database.jobs().map_err(Failure::runtime)?;
    Ok(JobListReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        jobs: jobs.into_iter().map(JobReport::from).collect(),
    })
}

/// Claim one due job, or report clearly that none is available.
fn claim_job(args: &JobClaimArgs) -> Result<JobClaimReport, Failure> {
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let claim = database
        .claim_job(Duration::from_secs(args.lease_seconds))
        .map_err(Failure::runtime)?;
    let (outcome, job, token) = match claim {
        Claim::Claimed { job, token } => ("claimed", Some(job), Some(token)),
        Claim::Empty => ("empty", None, None),
        Claim::Exhausted(job) => ("exhausted", Some(job), None),
    };
    Ok(JobClaimReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        outcome,
        lease_token: token,
        job: job.map(JobReport::from),
    })
}

/// Accept a job's result, or report why it was rejected or already applied.
fn finish_job(args: &JobFinishArgs) -> Result<JobResultReport, Failure> {
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let finished = database
        .finish_job(&args.job, &args.lease_token)
        .map_err(Failure::runtime)?;
    let outcome = match finished.outcome {
        ResultOutcome::Accepted => "accepted",
        ResultOutcome::Duplicate => "duplicate",
        ResultOutcome::Rejected { .. } => "rejected",
    };
    Ok(JobResultReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        job: JobReport::from(finished.job),
        outcome,
        current_generation: finished.candidate_generation,
    })
}

/// Mark a job failed, keeping a recorded failure on a repeat.
fn fail_job(args: &JobFailArgs) -> Result<JobFailReport, Failure> {
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let failed = database
        .fail_job(&args.job, &args.lease_token, args.reason.as_deref())
        .map_err(Failure::runtime)?;
    Ok(JobFailReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        job: JobReport::from(failed.job),
        duplicate: failed.duplicate,
    })
}

/// Record a reviewer's own analysis, which is what unlocks its related history.
///
/// The payload is checked against the `rg_analysis` contract before the store is
/// opened, so a refused document creates and writes nothing; the store checks it
/// again at its own boundary. Nothing here reads history or finishes the job.
fn record_analysis(args: &JobAnalysisArgs) -> Result<AnalysisReport, Failure> {
    let parsed = read_tool_document(reconcile::ANALYSIS_TOOL, &args.file)?;
    let document = document_of(&parsed);
    reconcile::analysis_payload(&document)
        .map_err(|error| Failure::invalid_usage(error.to_string()))?;
    // A store is only opened when it already exists: recording an analysis for a
    // job nobody stored must not create one.
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let analysis = database
        .record_analysis(&args.job, &args.lease_token, &document)
        .map_err(analysis_failure)?;
    Ok(AnalysisReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        job_id: analysis.job_id,
        commit: analysis.commit,
        attempt: analysis.attempt,
        generation: analysis.generation,
        recorded_at: analysis.recorded_at,
        duplicate: analysis.duplicate,
    })
}

/// Report the findings the store selects for a job's commit.
///
/// A query before the job's analysis is recorded is refused with a stable error
/// kind and the refusal is already recorded as a protocol violation by the store.
fn related_findings(args: &JobRelatedArgs) -> Result<RelatedReport, Failure> {
    // The same existence check `worker run` uses: a refused query on a repository
    // with no store must leave no store behind.
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let related = database
        .related_findings(&args.target.repo, &args.job, &args.lease_token)
        .map_err(related_failure)?;
    Ok(RelatedReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        job: args.job.clone(),
        reconciliation: related.reconciliation,
        findings: related
            .findings
            .into_iter()
            .map(FindingReport::from)
            .collect(),
    })
}

/// Validate a reviewer's proposals and apply the ones that hold.
///
/// The payload is checked against the `rg_submit` contract before the store is
/// opened, so a malformed submission creates and writes nothing. A refusal inside
/// the submission is not a failure of the command: the operation is reported with
/// its reason and the command exits zero, because the refusals are the answer.
fn reconcile_job(args: &JobReconcileArgs) -> Result<ReconcileReport, Failure> {
    let parsed = read_tool_document(reconcile::SUBMIT_TOOL, &args.file)?;
    let document = document_of(&parsed);
    reconcile::reconciliation_payload(&document)
        .map_err(|error| Failure::invalid_usage(error.to_string()))?;
    // A store is only opened when it already exists: reconciling a job nobody
    // stored must not create one.
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let reconciled = database
        .reconcile(&args.target.repo, &args.job, &args.lease_token, &document)
        .map_err(reconcile_failure)?;
    Ok(ReconcileReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        job: reconciled.job_id,
        attempt: reconciled.attempt,
        commit: reconciled.commit,
        generation: reconciled.generation,
        recorded_at: reconciled.recorded_at,
        duplicate: reconciled.duplicate,
        counts: TransitionCounts {
            applied: reconciled.applied,
            refused: reconciled.refused,
            stale: reconciled.stale,
        },
        operations: reconciled
            .transitions
            .into_iter()
            .map(TransitionReport::from)
            .collect(),
    })
}

/// Validate an independent verifier's decision and record what it does, or record a
/// runtime verification request and answer it unsupported.
///
/// A decision's payload is checked against the `rg_verify_submit` contract before the
/// store is opened, so a malformed document creates and writes nothing. A refusal
/// inside the store is the answer, not a failure of the submission: nothing was
/// written, so the finding, its runs, its transitions and the coverage are exactly as
/// they were found.
fn verify_job(args: &JobVerifyArgs) -> Result<VerifyReport, Failure> {
    if args.runtime {
        return runtime_request(args);
    }
    if !args.hypothesis.is_empty() {
        return Err(Failure::invalid_usage(
            "`--hypothesis` names what a `--runtime` request is about: a decision document names its own hypotheses"
                .to_owned(),
        ));
    }
    let file = args.file.as_deref().unwrap_or("-");
    let parsed = read_tool_document(verify::SUBMIT_TOOL, file)?;
    let document = document_of(&parsed);
    verify::verification_payload(&document)
        .map_err(|error| Failure::invalid_usage(error.to_string()))?;
    // A store is only opened when it already exists: verifying a job nobody stored
    // must not create one.
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let verified = database
        .verify(&args.target.repo, &args.job, &args.lease_token, &document)
        .map_err(verify_failure)?;
    Ok(VerifyReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        job: verified.job_id,
        attempt: verified.attempt,
        commit: verified.commit,
        duplicate: verified.duplicate,
        reason: None,
        hypotheses: verified
            .outcomes
            .into_iter()
            .map(|outcome| HypothesisReport::new(&database, outcome))
            .collect(),
    })
}

/// Record one runtime verification request and report the answer.
///
/// FR-23 makes runtime verification optional and commits the engine to
/// unsupported/inconclusive when the environment cannot be safely provisioned,
/// never to a fallback against the live system; when an executor with a tested
/// isolation backend exists its artifacts must be redacted as well. This build has
/// no such backend, so the request is recorded as asked and answered with
/// [`verify::RUNTIME_UNSUPPORTED_REASON`].
///
/// Nothing on this path executes anything: it reads the flags, and the store it
/// hands them to records a row (see `Database::request_runtime_verification` for
/// the one process below a decision's path that a request never reaches). That is
/// the whole point of the answer: a claim that a test passed, an exit code in a
/// hypothesis' prose or a rationale naming a command can never become a
/// verification (AC-29), because nothing here ran to produce one.
fn runtime_request(args: &JobVerifyArgs) -> Result<VerifyReport, Failure> {
    if args.file.is_some() {
        return Err(Failure::invalid_usage(
            "`--runtime` and `--file` are two different submissions: a runtime request carries no decision document, and reading one to answer a request it must never become is the exit-code-only success AC-29 forbids"
                .to_owned(),
        ));
    }
    if args.hypothesis.is_empty() {
        return Err(Failure::invalid_usage(
            "`--runtime` needs at least one `--hypothesis`: a request names the hypothesis or batch it asks to have run"
                .to_owned(),
        ));
    }
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let verified = database
        .request_runtime_verification(
            &args.target.repo,
            &args.job,
            &args.lease_token,
            &args.hypothesis,
        )
        .map_err(verify_failure)?;
    Ok(VerifyReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        job: verified.job_id,
        attempt: verified.attempt,
        commit: verified.commit,
        duplicate: verified.duplicate,
        reason: Some(verify::RUNTIME_UNSUPPORTED_REASON),
        hypotheses: verified
            .outcomes
            .into_iter()
            .map(|outcome| HypothesisReport::new(&database, outcome))
            .collect(),
    })
}

/// Report one finding's or one job's reconciliation history.
///
/// Every proposal that named the selection is listed, applied or not, so a refused
/// or delayed one is as visible as the transition that took effect. `--job` is the
/// only selection that lists a refused `create`: it names no finding, so no
/// finding's own history can hold it.
fn job_transitions(args: &JobTransitionsArgs) -> Result<TransitionsReport, Failure> {
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let (selector, target, transitions) = match (&args.finding, &args.job, &args.key) {
        (Some(finding), _, _) => (
            "finding",
            finding,
            database.transitions(finding).map_err(Failure::runtime)?,
        ),
        (_, Some(job), _) => (
            "job",
            job,
            database.job_transitions(job).map_err(Failure::runtime)?,
        ),
        (_, _, Some(key)) => (
            "key",
            key,
            database.key_transitions(key).map_err(Failure::runtime)?,
        ),
        (None, None, None) => unreachable!("clap requires one selector"),
    };
    Ok(TransitionsReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        selector,
        target: target.clone(),
        transitions: transitions
            .into_iter()
            .map(TransitionReport::from)
            .collect(),
    })
}

/// Classify a reconciliation refusal: a payload, a replay or a role is usage.
fn reconcile_failure(error: StorageError) -> Failure {
    match &error {
        StorageError::ReconcilePayload(_)
        | StorageError::ReconcileReplayMismatch { .. }
        | StorageError::ReconcileMismatch { .. }
        | StorageError::DuplicateReconcileOperation { .. }
        | StorageError::JobNotReviewer { .. } => Failure::invalid_usage(error.to_string()),
        StorageError::AnalysisNotRecorded { .. } => {
            Failure::runtime_kind(reconcile::ANALYSIS_MISSING_REASON, error.to_string())
        }
        StorageError::RelatedNotRead { .. } => {
            Failure::runtime_kind(RELATED_NOT_READ_KIND, error.to_string())
        }
        StorageError::JobCommitNotPinned { .. } => {
            Failure::runtime_kind(COMMIT_NOT_PINNED_KIND, error.to_string())
        }
        _ => Failure::runtime(error),
    }
}

/// Classify a verifier decision: a payload or a class A refusal is usage, a lease
/// or a store failure is runtime.
///
/// Every `Refused` arm is a whole-document refusal that wrote nothing, which is
/// what makes it the caller's own fault: a document naming a shape the contract
/// refuses, a job that is not verifier work, a hypothesis this job was not handed,
/// a confirmation or a rejection whose evidence the judged commit does not hold, a
/// rejection citing no counterevidence or no code as counterevidence, a runtime
/// decision, and a different payload for a claim already decided. A lease this
/// caller does not hold or that has expired, and a store read that failed, are
/// runtime, exactly as `job finish` and `job reconcile` report them; a stored job
/// whose commit is not a pinned id keeps its own stable kind.
fn verify_failure(error: VerificationError) -> Failure {
    match &error {
        VerificationError::Payload(_) | VerificationError::Refused { .. } => {
            Failure::invalid_usage(error.to_string())
        }
        VerificationError::Store(StorageError::JobCommitNotPinned { .. }) => {
            Failure::runtime_kind(COMMIT_NOT_PINNED_KIND, error.to_string())
        }
        VerificationError::Store(_) => Failure::runtime(error),
    }
}

/// Report the protocol violations recorded for this repository's jobs.
fn job_violations(args: &JobViolationsArgs) -> Result<ViolationsReport, Failure> {
    let database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let violations = database
        .protocol_violations(args.job.as_deref())
        .map_err(Failure::runtime)?;
    Ok(ViolationsReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        violations: violations
            .into_iter()
            .map(|violation| ViolationReport {
                job_id: violation.job_id,
                tool: violation.tool,
                reason: violation.reason,
                recorded_at: violation.recorded_at,
            })
            .collect(),
    })
}

/// Classify an analysis refusal: a payload, a replay or a role is usage.
fn analysis_failure(error: StorageError) -> Failure {
    if matches!(
        &error,
        StorageError::AnalysisPayload(_)
            | StorageError::AnalysisReplayMismatch { .. }
            | StorageError::JobNotReviewer { .. }
    ) {
        return Failure::invalid_usage(error.to_string());
    }
    if matches!(&error, StorageError::JobCommitNotPinned { .. }) {
        return Failure::runtime_kind(COMMIT_NOT_PINNED_KIND, error.to_string());
    }
    Failure::runtime(error)
}

/// Classify a related refusal: a locked history is a runtime failure with its
/// own stable kind, because the refusal is the protocol breach itself.
fn related_failure(error: StorageError) -> Failure {
    match &error {
        StorageError::AnalysisNotRecorded { .. } => {
            Failure::runtime_kind(reconcile::ANALYSIS_MISSING_REASON, error.to_string())
        }
        StorageError::JobNotReviewer { .. } => Failure::invalid_usage(error.to_string()),
        StorageError::JobCommitNotPinned { .. } => {
            Failure::runtime_kind(COMMIT_NOT_PINNED_KIND, error.to_string())
        }
        _ => Failure::runtime(error),
    }
}

/// Accept one router's plan: record the decision and enqueue its review work.
///
/// The plan is validated before the store is opened, so a refused plan writes
/// nothing; a plan for another candidate or commit is refused by the store
/// before its first row. Nothing here starts a review or calls a model.
fn submit_route(args: &RouterSubmitArgs) -> Result<RouterSubmitReport, Failure> {
    let parsed = read_tool_document(route::START_TOOL, &args.document)?;
    let plan = route::plan(&document_of(&parsed))
        .map_err(|error| Failure::invalid_usage(error.to_string()))?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    // The engine reads what the pinned commits show, so the plan is held to the
    // checks the change makes applicable before any work is enqueued.
    let routed = database
        .submit_route(&args.target.repo, &args.job, &args.lease_token, &plan)
        .map_err(route_failure)?;

    Ok(RouterSubmitReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        accepted: true,
        status: "queued",
        job: JobReport::from(routed.job),
        risk: routed.risk,
        duplicate: routed.duplicate,
        job_ids: routed
            .reviews
            .iter()
            .map(|review| review.job_id.clone())
            .collect(),
        reviews: routed
            .reviews
            .into_iter()
            .map(|review| RoutedReviewReport {
                lens: review.lens,
                job_id: review.job_id,
            })
            .collect(),
        skipped: routed
            .skipped
            .into_iter()
            .map(|entry| RoutingSkipReport {
                lens: entry.lens,
                reason: entry.reason,
            })
            .collect(),
        observations: routed
            .observations
            .into_iter()
            .map(RouteObservationReport::from)
            .collect(),
    })
}

/// Report the routing refusals this repository recorded, oldest first.
fn route_refusals(args: &RouterRefusalsArgs) -> Result<RouteRefusalsReport, Failure> {
    let database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let refusals = database
        .route_refusals()
        .map_err(Failure::runtime)?
        .into_iter()
        .map(RouteRefusalReport::from)
        .collect();
    Ok(RouteRefusalsReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        refusals,
    })
}

/// Classify a store refusal of a plan: a plan that cannot route this job is
/// usage, an unknown or already terminal job is runtime.
fn route_failure(error: StorageError) -> Failure {
    match error {
        StorageError::JobNotRoutable { .. }
        | StorageError::RoutePlanMismatch { .. }
        | StorageError::RouteGenerationSuperseded { .. }
        | StorageError::RouteNotApplicable(_)
        | StorageError::RouteCoverageStale { .. } => Failure::invalid_usage(error.to_string()),
        other => Failure::runtime(other),
    }
}

/// Report one candidate's coverage units with the state derived for each.
fn coverage_report(target: &JobTargetArgs, candidate: &str) -> Result<CoverageReport, Failure> {
    let database = Database::open(&target.repo).map_err(Failure::runtime)?;
    let units = database
        .coverage_state(candidate)
        .map_err(Failure::runtime)?
        .into_iter()
        .map(CoverageUnitReport::from)
        .collect();
    Ok(CoverageReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        candidate_id: candidate.to_owned(),
        units,
    })
}

/// Record one check's judgement of a candidate.
///
/// The store gates the submission before it writes anything: a pass without
/// evidence, evidence that does not touch the reviewed change at the judged revision,
/// a failure with no finding behind it and a non-pass outcome that states no reason or
/// gap are all refused with a stable reason and an invalid-usage exit.
fn record_coverage(args: &CoverageRecordArgs) -> Result<CoverageRecordReport, Failure> {
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let evidence: Vec<&str> = args.evidence.iter().map(String::as_str).collect();
    let submission = CoverageSubmission {
        outcome: &args.outcome,
        evidence: &evidence,
        reason: args.reason.as_deref(),
        missing: args.missing.as_deref(),
        historical: args.historical,
    };
    let recorded = database
        .record_coverage(&args.candidate, &args.check, &args.commit, submission)
        .map_err(coverage_failure)?;
    Ok(CoverageRecordReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        candidate_id: recorded.judgement.candidate_id,
        check: recorded.judgement.check,
        outcome: recorded
            .judgement
            .outcome
            .map(reviewgraph_core::catalog::Outcome::as_str),
        check_version: recorded.judgement.check_version,
        judged_commit: recorded.judgement.judged_commit,
        evidence: recorded.judgement.evidence,
        reason: recorded.judgement.reason,
        missing: recorded.judgement.missing,
        symbols: recorded.judgement.symbols,
        path_kinds: recorded.judgement.path_kinds,
        recorded_at: recorded.judgement.recorded_at,
        state: recorded.state.name(),
        stale_reason: recorded.staleness.as_ref().map(Staleness::message),
        duplicate: recorded.duplicate,
        historical: recorded.historical,
    })
}

/// Classify a coverage refusal: a caller mistake is invalid usage, while a store
/// or Git failure is this build's runtime failure.
fn coverage_failure(error: StorageError) -> Failure {
    match error {
        StorageError::UnknownCheck { .. }
        | StorageError::UnknownOutcome { .. }
        | StorageError::CoverageCommitNotHead { .. }
        | StorageError::CoverageRefused { .. } => Failure::invalid_usage(error.to_string()),
        other => Failure::runtime(other),
    }
}

/// Report the private worker roles, their tools and their prohibitions.
///
/// The roles are the same in every repository, so this answers from the model
/// alone: it resolves nothing, reads no store and runs no process.
fn worker_roles() -> WorkerRolesReport {
    WorkerRolesReport {
        roles: worker::WORKER_ROLES.iter().map(RoleReport::from).collect(),
    }
}

/// Accept or refuse one worker tool document for the role that holds it.
///
/// The role is checked before the document is read, so a caller without the
/// tool learns nothing about a document. A refused document is invalid usage,
/// never a runtime failure: nothing here opens a store or runs a process.
fn check_worker_document(args: &WorkerCheckArgs) -> Result<WorkerCheckReport, Failure> {
    let role = match (&args.role, &args.job) {
        (Some(name), _) => worker::role(name),
        (None, Some(kind)) => worker::job_role(kind),
        (None, None) => unreachable!("clap requires a role or a job kind"),
    }
    .map_err(|error| Failure::invalid_usage(error.to_string()))?;
    // The role and the tool are settled before the document is read: a caller
    // without the tool is refused without its document being looked at.
    let contract = contract::authorized_contract(role.name(), &args.tool)
        .map_err(|error| Failure::invalid_usage(error.to_string()))?;

    let parsed = read_tool_document(args.tool.as_str(), &args.document)?;
    contract
        .validate(&document_of(&parsed))
        .map_err(|error| Failure::invalid_usage(error.to_string()))?;

    Ok(WorkerCheckReport {
        tool: contract.tool(),
        role: role.name(),
        result: contract.result(),
    })
}

/// Start one headless worker from its role and job, then classify the run.
///
/// Everything that can be refused from the request alone is checked by
/// [`worker_run::prepare`] before a process exists; only the run itself can
/// produce a non-zero outcome afterwards.
fn run_worker(args: &WorkerRunArgs) -> Result<worker_run::RunReport, Failure> {
    let request = worker_run::Request {
        repo: &args.repo,
        role: &args.role,
        job: &args.job,
        lease_token: &args.lease_token,
        prompt: &args.prompt,
        model: &args.model,
        timeout_seconds: args.timeout,
        binary: &args.binary,
        extension: args.extension.as_deref(),
        cancel_file: args.cancel_file.as_deref(),
    };
    let launch = worker_run::prepare(&request).map_err(|error| {
        if error.is_usage() {
            Failure::invalid_usage(error.message().to_owned())
        } else {
            Failure::runtime(error.message())
        }
    })?;
    Ok(worker_run::execute(&launch))
}

/// The document text, from the named file or from standard input for `-`.
/// A JSON value that refuses a repeated key in one object.
///
/// `serde_json` keeps the last value of a repeated key, so two readers of the
/// same document can disagree about what a worker sent. A document that says
/// `"risk": "invalid", "risk": "low"` is ambiguous rather than lenient.
struct StrictJson(serde_json::Value);

impl<'de> serde::Deserialize<'de> for StrictJson {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StrictVisitor)
    }
}

struct StrictVisitor;

impl<'de> serde::de::Visitor<'de> for StrictVisitor {
    type Value = StrictJson;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a JSON value without repeated keys")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::from(value)))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::from(value)))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::from(value)))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::String(value.to_owned())))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::String(value)))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::Null))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(StrictJson(serde_json::Value::Null))
    }

    fn visit_some<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(StrictJson(item)) = seq.next_element()? {
            items.push(item);
        }
        Ok(StrictJson(serde_json::Value::Array(items)))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error as _;
        let mut object = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(A::Error::custom(format!(
                    "the document repeats the key `{key}`"
                )));
            }
            let StrictJson(value) = map.next_value()?;
            object.insert(key, value);
        }
        Ok(StrictJson(serde_json::Value::Object(object)))
    }
}

/// The document a worker tool call carries, read and parsed with repeated keys
/// refused: two readers must never disagree about what the caller sent.
fn read_tool_document(tool: &str, path: &str) -> Result<serde_json::Value, Failure> {
    let text = read_document(path).map_err(|error| {
        Failure::invalid_usage(format!(
            "cannot read the `{tool}` document from `{path}`: {error}"
        ))
    })?;
    serde_json::from_str::<StrictJson>(&text)
        .map(|strict| strict.0)
        .map_err(|error| {
            Failure::invalid_usage(format!("{tool}: the document is not valid JSON: {error}"))
        })
}

/// The document text, from the named file or from standard input for `-`.
fn read_document(path: &str) -> std::io::Result<String> {
    if path == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        return Ok(text);
    }
    std::fs::read_to_string(path)
}

/// The parsed JSON as the contract checks it.
fn document_of(value: &serde_json::Value) -> contract::Document<'_> {
    match value {
        serde_json::Value::Null => contract::Document::Null,
        serde_json::Value::Bool(flag) => contract::Document::Bool(*flag),
        serde_json::Value::Number(number) => {
            contract::Document::Number(number.as_f64().unwrap_or(f64::NAN))
        }
        serde_json::Value::String(text) => contract::Document::Text(text),
        serde_json::Value::Array(items) => {
            contract::Document::Array(items.iter().map(document_of).collect())
        }
        serde_json::Value::Object(fields) => contract::Document::Object(
            fields
                .iter()
                .map(|(name, value)| (name.as_str(), document_of(value)))
                .collect(),
        ),
    }
}

/// Apply the retention rule, or report what it would remove on a dry run.
fn collect(args: &GcArgs) -> Result<(RetentionReport, Vec<Warning>), Failure> {
    if args.older_than_days < 0 {
        return Err(Failure::invalid_usage(format!(
            "retention must not be negative, got {} days",
            args.older_than_days
        )));
    }
    let cutoff = retention_cutoff(args.older_than_days);
    // A dry run must not create a store or upgrade its schema, so it reads an
    // existing database read-only. Only a real run opens the store for writing.
    if args.dry_run {
        let (retention, warnings) =
            match Database::preview_retention(&args.repo, cutoff).map_err(Failure::runtime)? {
                RetentionPreview::Store(retention) => (retention, Vec::new()),
                RetentionPreview::NoStore => (
                    empty_retention(cutoff),
                    vec![Warning {
                        kind: "no_store",
                        reason: "nothing_to_collect",
                        count: 1,
                    }],
                ),
                RetentionPreview::Outdated { version } => (
                    empty_retention(cutoff),
                    vec![Warning {
                        kind: "outdated_store",
                        reason: "upgrade_required",
                        count: version as usize,
                    }],
                ),
            };
        return Ok((
            RetentionReport {
                repository: path_text(
                    &reviewgraph_storage::common_directory(&args.repo).map_err(Failure::runtime)?,
                ),
                database: path_text(
                    &reviewgraph_storage::database_path(&args.repo).map_err(Failure::runtime)?,
                ),
                older_than_days: args.older_than_days,
                dry_run: true,
                cutoff: retention.cutoff.clone(),
                removed: removed_rows(&retention),
            },
            warnings,
        ));
    }

    let mut database = Database::open(&args.repo).map_err(Failure::runtime)?;
    let retention = database
        .collect_graph_revisions(cutoff)
        .map_err(Failure::runtime)?;
    Ok((
        RetentionReport {
            repository: path_text(database.repository().common_dir()),
            database: path_text(database.path()),
            older_than_days: args.older_than_days,
            dry_run: false,
            cutoff: retention.cutoff.clone(),
            removed: removed_rows(&retention),
        },
        Vec::new(),
    ))
}

/// The instant a retention of `days` whole days reaches back to.
///
/// A retention longer than the age of the clock clamps at the Unix epoch: no
/// stored revision can be older than that, so nothing is collectable.
fn retention_cutoff(days: i64) -> SystemTime {
    let seconds = u64::try_from(days)
        .unwrap_or_default()
        .saturating_mul(SECONDS_PER_DAY);
    SystemTime::now()
        .checked_sub(Duration::from_secs(seconds))
        .unwrap_or(UNIX_EPOCH)
}

/// The promotion report in readable form: what kept, what went stale, what was carried
/// as unverified, and what the promotion cost.
fn print_promote_human(report: &PromoteReport) {
    println!(
        "candidate {} branch {}",
        report.candidate.id, report.candidate.branch_ref
    );
    println!(
        "base {} (was {})",
        report.candidate.base_commit, report.from_base
    );
    println!("advance {} outcome {}", report.advance, report.outcome);
    if let Some(reason) = &report.reason {
        println!("reason {reason}");
    }
    println!("kept {}", report.kept.len());
    for unit in &report.kept {
        println!(
            "  {} {} {}",
            unit.check,
            unit.outcome.unwrap_or("unreviewed"),
            unit.state
        );
    }
    println!("stale {}", report.stale.len());
    for unit in &report.stale {
        println!(
            "  {} {} {}",
            unit.check,
            unit.outcome.unwrap_or("unreviewed"),
            unit.state
        );
        if let Some(reason) = &unit.stale_reason {
            println!("    stale {reason}");
        }
    }
    println!("unreviewed {}", report.unreviewed);
    println!("findings preserved {}", report.findings.preserved.len());
    for finding in &report.findings.preserved {
        println!(
            "  {} {} {}",
            finding.deduplication_key, finding.state, finding.verification_status
        );
        if !finding.evidence_current {
            println!(
                "    evidence not established for `{}`: its scope no longer holds the code it was seen with",
                finding.finding_id
            );
        }
    }
    println!(
        "resolutions confirmed {}",
        report.findings.confirmed_resolutions.len()
    );
    for finding in &report.findings.confirmed_resolutions {
        println!(
            "  {} {} {}",
            finding.deduplication_key, finding.state, finding.verification_status
        );
    }
    println!(
        "fixes carried as unverified {}",
        report.findings.unverified_fixes.len()
    );
    for finding in &report.findings.unverified_fixes {
        println!(
            "  {} {} {} (not resolved)",
            finding.deduplication_key, finding.state, finding.verification_status
        );
    }
    println!(
        "reconciliation {} check(s) to judge again ({} kept, {} never judged)",
        report.cost.needs_rejudgment, report.cost.kept_checks, report.cost.unreviewed_checks
    );
}

fn print_close_human(report: &CloseReport) {
    print_candidate_human(&report.candidate);
    if let Some(reason) = &report.candidate.closed_reason {
        println!("reason {reason}");
    }
    print_finalization_coverage_human(&report.coverage);
    print_findings_human(&report.findings);
    print_close_analysis_human(&report.analysis);
}

/// The coverage section in readable form: one line per check and, beneath it, what
/// the judgement stated beyond its outcome.
fn print_finalization_coverage_human(coverage: &[FinalizationCoverageReport]) {
    println!("coverage {}", coverage.len());
    for unit in coverage {
        println!(
            "  {} {} {}",
            unit.check,
            unit.outcome.unwrap_or("unreviewed"),
            unit.state
        );
        if let Some(reason) = &unit.stale_reason {
            println!("    stale {reason}");
        }
        if let Some(reason) = &unit.reason {
            println!("    reason {reason}");
        }
        if let Some(missing) = &unit.missing {
            println!("    missing {missing}");
        }
    }
}

fn print_open_human(report: &OpenReport) {
    print_candidate_human(&report.candidate);
}

fn print_candidate_human(candidate: &CandidateReport) {
    println!("candidate {}", candidate.id);
    println!("branch {}", candidate.branch_ref);
    println!("base {}", candidate.base_commit);
    println!("head {}", candidate.head_commit);
    println!("generation {}", candidate.generation);
    println!("state {}", candidate.state);
}

/// The finalization report in readable form: how many findings each section holds,
/// with the deduplication keys that identify them.
///
/// The two sections that are not findings say so in their own label, so a reader
/// cannot take an unchallenged or inconclusive hypothesis for a confirmed finding. A
/// rejected one is only counted: D4 forbids showing it as a finding.
fn print_findings_human(report: &FindingsReport) {
    let completeness = if report.verification_complete {
        "complete"
    } else {
        "incomplete"
    };
    println!(
        "verification {completeness} ({} outstanding)",
        report.outstanding_verifications
    );
    println!("published {}", report.pending.len());
    for entry in &report.pending {
        println!("  {}", entry.deduplication_key);
    }
    println!(
        "unverified {} (not yet challenged: not findings)",
        report.unverified.len()
    );
    for entry in &report.unverified {
        println!("  {}", entry.deduplication_key);
    }
    println!("triage {} (challenge inconclusive)", report.triage.len());
    for entry in &report.triage {
        println!("  {}", entry.deduplication_key);
    }
    println!("rejected {}", report.rejected_count);
    println!(
        "resolved automatically {}",
        report.resolved_automatically.len()
    );
    for entry in &report.resolved_automatically {
        println!("  {}", entry.deduplication_key);
    }
    println!(
        "already recorded elsewhere {}",
        report.already_recorded_elsewhere.len()
    );
    for duplicate in &report.already_recorded_elsewhere {
        println!(
            "  {} candidate {} finding {}",
            duplicate.deduplication_key, duplicate.candidate_id, duplicate.finding_id
        );
    }
}

fn print_status_human(report: &StatusReport) {
    println!("repository {}", report.repository);
    for candidate in &report.candidates {
        println!(
            "{} {} base {} head {} generation {} state {}",
            candidate.id,
            candidate.branch_ref,
            candidate.base_commit,
            candidate.head_commit,
            candidate.generation,
            candidate.state
        );
    }
}

fn print_job_submit_human(report: &JobSubmitReport) {
    let outcome = if report.duplicate {
        "already submitted"
    } else {
        "submitted"
    };
    println!(
        "job {} {outcome} candidate {} commit {} generation {} kind {}",
        report.job.id,
        report.job.candidate_id,
        report.job.commit,
        report.job.generation,
        report.job.kind
    );
}

fn print_job_list_human(report: &JobListReport) {
    println!("repository {}", report.repository);
    for job in &report.jobs {
        print_job_line(job);
    }
}

fn print_job_line(job: &JobReport) {
    let mut line = format!(
        "job {} {} {} candidate {} commit {} generation {} attempts {}/{}",
        job.id,
        job.state,
        job.kind,
        job.candidate_id,
        job.commit,
        job.generation,
        job.attempts,
        job.max_attempts
    );
    if let Some(lease) = &job.lease_expires_at {
        line.push_str(&format!(" lease {lease}"));
    }
    if let Some(reason) = &job.failure_reason {
        line.push_str(&format!(" failure {reason}"));
    }
    println!("{line}");
}

fn print_job_claim_human(report: &JobClaimReport) {
    match (report.outcome, &report.job) {
        ("claimed", Some(job)) => {
            print_job_line(job);
            // The token is the only proof this claimant holds the job; without
            // printing it, a human could not report the result at all.
            if let Some(token) = &report.lease_token {
                println!("lease token {token}");
            }
        }
        ("exhausted", Some(job)) => println!(
            "job {} exhausted after {} of {} attempts",
            job.id, job.attempts, job.max_attempts
        ),
        _ => println!("no claimable job"),
    }
}

fn print_job_result_human(report: &JobResultReport) {
    match report.outcome {
        "accepted" => println!("job {} result accepted", report.job.id),
        "duplicate" => println!("job {} result already accepted", report.job.id),
        _ => println!(
            "job {} result rejected: generation {} superseded by {}",
            report.job.id, report.job.generation, report.current_generation
        ),
    }
}

fn print_job_fail_human(report: &JobFailReport) {
    if report.duplicate {
        println!("job {} already failed", report.job.id);
        return;
    }
    match &report.job.failure_reason {
        Some(reason) => println!("job {} failed: {reason}", report.job.id),
        None => println!("job {} failed", report.job.id),
    }
}

fn print_job_analysis_human(report: &AnalysisReport) {
    let outcome = if report.duplicate {
        "already recorded"
    } else {
        "recorded"
    };
    println!(
        "job {} analysis {outcome} commit {} attempt {} generation {}",
        report.job_id, report.commit, report.attempt, report.generation
    );
}

fn print_job_related_human(report: &RelatedReport) {
    println!("reconciliation {}", report.reconciliation);
    for finding in &report.findings {
        println!(
            "finding {} {} {} symbols {}",
            finding.id,
            finding.state,
            finding.title,
            finding.symbols.join(" ")
        );
    }
    println!("related findings {}", report.findings.len());
}

fn print_job_reconcile_human(report: &ReconcileReport) {
    println!(
        "job {} attempt {} at {}: {} applied, {} refused, {} stale{}",
        report.job,
        report.attempt,
        report.commit,
        report.counts.applied,
        report.counts.refused,
        report.counts.stale,
        if report.duplicate {
            " (already reconciled)"
        } else {
            ""
        }
    );
    for operation in &report.operations {
        print_transition_human(operation);
    }
}

fn print_job_verify_human(report: &VerifyReport) {
    println!(
        "job {} attempt {} at {}{}",
        report.job,
        report.attempt,
        report.commit,
        if report.duplicate {
            " (already submitted)"
        } else {
            ""
        }
    );
    for hypothesis in &report.hypotheses {
        println!(
            "{} {} {}",
            hypothesis.outcome, hypothesis.finding_id, hypothesis.verification_status
        );
    }
    if let Some(reason) = report.reason {
        println!("reason {reason}");
    }
    println!("hypotheses {}", report.hypotheses.len());
}

fn print_job_transitions_human(report: &TransitionsReport) {
    println!("{} {}", report.selector, report.target);
    for transition in &report.transitions {
        print_transition_human(transition);
    }
    println!("transitions {}", report.transitions.len());
}

fn print_transition_human(transition: &TransitionReport) {
    let states = format!(
        "{} -> {}",
        transition.from_state.as_deref().unwrap_or("none"),
        transition.to_state.as_deref().unwrap_or("none")
    );
    let detail = transition
        .rejection_reason
        .as_deref()
        .map(|reason| format!(" ({reason})"))
        .unwrap_or_default();
    println!(
        "{} {} {} {states}{detail}",
        transition.outcome,
        transition.operation,
        transition.finding_id.as_deref().unwrap_or("none")
    );
    if !transition.evidence_ids.is_empty() {
        println!("evidence {}", transition.evidence_ids.join(" "));
    }
    if let Some(reason) = &transition.reason {
        println!("reason {reason}");
    }
}

fn print_job_violations_human(report: &ViolationsReport) {
    println!("repository {}", report.repository);
    for violation in &report.violations {
        println!(
            "violation {} {} job {} at {}",
            violation.tool, violation.reason, violation.job_id, violation.recorded_at
        );
    }
    println!("violations {}", report.violations.len());
}

fn print_router_refusals_human(report: &RouteRefusalsReport) {
    println!("repository {}", report.repository);
    for refusal in &report.refusals {
        println!(
            "refused {} {} at {} recorded {}",
            refusal.job_id, refusal.check, refusal.commit, refusal.recorded_at
        );
    }
    println!("refusals {}", report.refusals.len());
}

/// The native analysis section of `analysis status` in readable form.
fn print_analysis_human(report: &NativeAnalysisReport) {
    println!("repository {}", report.repository);
    println!("database {}", report.database);
    println!("modules {}", report.modules.len());
    for module in &report.modules {
        print_module_human(module);
    }
}

/// One module after an enable or a disable in readable form.
fn print_analysis_change_human(report: &NativeAnalysisChangeReport) {
    println!("repository {}", report.repository);
    println!("database {}", report.database);
    if report.changed {
        println!("changed");
    } else {
        println!("unchanged (the store already held this)");
    }
    print_module_human(&report.module);
}

/// One run of every module, in readable form.
///
/// Each module prints its own result line and, beneath it, what it read and the redacted
/// findings it reported. Nothing here prints a value: a finding is named by its rule, its
/// path, its line range and its mask (D3).
fn print_analysis_run_human(report: &NativeAnalysisRunReport) {
    println!("repository {}", report.repository);
    println!("database {}", report.database);
    println!("candidate {}", report.candidate_id);
    println!("commit {}", report.commit);
    for row in &report.modules {
        print_module_human(&row.module);
        if let Some(scan) = &row.scan {
            println!(
                "    scan {} file(s) read: {} source, {} config, {} artifact; {} finding(s), {} new",
                scan.files_read,
                scan.source_files,
                scan.config_files,
                scan.artifact_files,
                scan.findings,
                scan.new_findings,
            );
        }
        for finding in &row.findings {
            println!(
                "    finding {} {}:{}-{} {} {}/{}",
                finding.rule,
                finding.path,
                finding.line_start,
                finding.line_end,
                finding.identifier,
                finding.severity,
                finding.confidence,
            );
        }
    }
}

/// One module line and, beneath it, the reason it is not `completed`.
///
/// The enablement is printed with the documented default beside it, so a module
/// nobody configured cannot be mistaken for one a person changed (D5).
fn print_module_human(module: &NativeModuleReport) {
    let enabled = if module.enabled {
        "enabled"
    } else {
        "disabled"
    };
    let default = if module.enabled == module.enabled_by_default {
        "(default)"
    } else {
        "(not the default)"
    };
    println!(
        "  {} {enabled} {default} version {} status {}",
        module.module, module.version, module.status
    );
    if module.network {
        // S8's opt-in is stated in words beside the row it belongs to, and the words say
        // what this build does with it: the decision is recorded, and no request is made.
        println!(
            "    network opt-in on (this build ships no network client, so no request is made)"
        );
    }
    if let Some(reason) = &module.reason {
        println!("    reason {reason}");
    }
}

/// The native analysis section a closed candidate's report carries.
///
/// Every module is listed, whatever its status: a module that did not run is visible
/// here instead of being implied clean by its absence (S2, D1). Each line states this
/// candidate's verdict, and the repository's result is printed beneath it only when the
/// two differ, so a reader can tell the two apart instead of reading one as the other.
fn print_close_analysis_human(modules: &[CloseModuleReport]) {
    println!("analysis {} modules", modules.len());
    for module in modules {
        print_module_human(&module.module);
        if module.repository.status != module.module.status {
            println!("    repository {}", module.repository.status);
            if let Some(reason) = &module.repository.reason {
                println!("      reason {reason}");
            }
        }
    }
}

fn print_coverage_human(report: &CoverageReport) {
    println!("repository {}", report.repository);
    println!("candidate {}", report.candidate_id);
    for unit in &report.units {
        println!(
            "unit {} {} judged {} version {} state {}",
            unit.check,
            unit.outcome.unwrap_or("unreviewed"),
            unit.judged_commit,
            unit.check_version,
            unit.state
        );
        if let Some(reason) = &unit.stale_reason {
            println!("  stale {reason}");
        }
        if let Some(reason) = &unit.reason {
            println!("  reason {reason}");
        }
        if let Some(missing) = &unit.missing {
            println!("  missing {missing}");
        }
    }
    println!("units {}", report.units.len());
}

fn print_coverage_record_human(report: &CoverageRecordReport) {
    let outcome = if report.duplicate {
        "already recorded"
    } else if report.historical {
        "recorded as history"
    } else {
        "recorded"
    };
    println!(
        "coverage {} {} {outcome} state {}",
        report.check,
        report.outcome.unwrap_or("unreviewed"),
        report.state
    );
    println!("judged {}", report.judged_commit);
    if let Some(reason) = &report.stale_reason {
        println!("stale {reason}");
    }
    if let Some(reason) = &report.reason {
        println!("reason {reason}");
    }
    if let Some(missing) = &report.missing {
        println!("missing {missing}");
    }
}

fn print_router_submit_human(report: &RouterSubmitReport) {
    let outcome = if report.duplicate {
        "already accepted"
    } else {
        "accepted"
    };
    println!(
        "router job {} {outcome} risk {}",
        report.job.id, report.risk
    );
    for review in &report.reviews {
        println!("review {} job {}", review.lens, review.job_id);
    }
    for skip in &report.skipped {
        println!("skipped {} {}", skip.lens, skip.reason);
    }
    println!("review jobs {}", report.job_ids.len());
}

fn print_worker_roles_human(report: &WorkerRolesReport) {
    for role in &report.roles {
        println!(
            "role {} tools {} prohibits {}",
            role.role,
            role.tools.join(" "),
            role.prohibitions.join(" ")
        );
    }
}

fn print_worker_check_human(report: &WorkerCheckReport) {
    println!("worker {} valid for role {}", report.tool, report.role);
    println!("result {}", report.result);
}

/// Print the classified run on the stable envelope. The data always carries the
/// outcome and its evidence; `ok` is true only when a durable submission was
/// seen, so a failed or incomplete run cannot be read as a successful command.
fn print_worker_run_json(report: &worker_run::RunReport) {
    let error = (!report.succeeded()).then(|| ErrorPayload {
        kind: match report.outcome {
            "timed_out" => "worker_timed_out",
            "cancelled" => "worker_cancelled",
            "failed" => "runtime_failure",
            _ => "worker_incomplete",
        },
        message: match report.outcome {
            "timed_out" => format!(
                "worker job {} timed out after {}s",
                report.job, report.timeout_seconds
            ),
            "cancelled" => format!("worker job {} was cancelled", report.job),
            "failed" => format!("worker job {} failed: {}", report.job, report.stderr),
            _ => format!("worker job {} completed without a submission", report.job),
        },
    });
    let envelope = Envelope {
        schema_version: SCHEMA_VERSION,
        ok: report.succeeded(),
        data: Some(report),
        warnings: &[],
        error,
        request_id: request_id(),
    };
    println!(
        "{}",
        serde_json::to_string(&envelope).expect("the envelope is serializable")
    );
}

fn print_worker_run_human(report: &worker_run::RunReport) {
    println!(
        "worker {} role {} outcome {}",
        report.job, report.role, report.outcome
    );
    println!("model {}", report.model);
    println!("tools {}", report.tools.join(" "));
    println!("agent dir {}", report.agent_dir);
    println!(
        "acknowledged {} submitted {} exit {}",
        report.acknowledged,
        report.submitted,
        report
            .exit_code
            .map_or_else(|| "none".to_owned(), |code| code.to_string())
    );
    if let Some(tool) = &report.submission_tool {
        println!("submission tool {tool}");
    }
    if report.timed_out {
        println!("timed out after {}s", report.timeout_seconds);
    }
    if report.cancelled {
        println!("cancelled");
    }
    if let Some(signal) = report.signal {
        println!("signal {signal}");
    }
    if report.malformed > 0 {
        println!("malformed records {}", report.malformed);
    }
    if !report.stderr.is_empty() {
        println!("stderr {}", report.stderr);
    }
}

fn print_hooks_human(report: &HooksReport) {
    println!("repository {}", report.repository);
    println!("hooks dir {}", report.hooks_dir);
    match &report.layout_detail {
        Some(reason) => println!("layout {}: {reason}", report.layout),
        None => println!("layout {}", report.layout),
    }
    for hook in &report.hooks {
        match (&hook.chained, &hook.detail) {
            (Some(chained), _) => {
                println!("{} {} {} -> {chained}", hook.hook, hook.state, hook.path)
            }
            (None, Some(detail)) => {
                println!("{} {} {} ({detail})", hook.hook, hook.state, hook.path)
            }
            (None, None) => println!("{} {} {}", hook.hook, hook.state, hook.path),
        }
    }
}

fn print_event_human(event: &EventData) {
    let outcome = if event.event.duplicate {
        "already recorded"
    } else {
        "recorded"
    };
    println!(
        "event {} {} {outcome} at {}",
        event.event.kind, event.event.reference, event.event.recorded_at
    );
}

fn print_sync_human(report: &SyncReport) {
    println!("repository {}", report.repository);
    if report.detached_head {
        println!("head detached: commits on it are not on a branch and are not recorded");
    }
    println!("recorded {}", count(report.recorded, "event", "events"));
    println!(
        "already recorded {}",
        count(report.already_recorded, "event", "events")
    );
    println!(
        "marked {} as no longer present",
        count(report.marked_missing, "event", "events")
    );
}

fn print_daemon_human(report: &DaemonRunReport) {
    println!("repository {}", report.repository);
    println!("daemon pid {}", report.pid);
    println!(
        "ran {} every {}s, {}",
        count(report.passes, "pass", "passes"),
        report.interval,
        count(report.failures, "failure", "failures")
    );
}

fn print_daemon_stop_human(report: &DaemonStopReport) {
    match (report.stopped, report.pid) {
        (true, Some(pid)) => println!("stopped pid {pid}"),
        (true, None) => println!("stopped"),
        (false, _) => println!("no daemon running"),
    }
}

fn print_daemon_status_human(report: &DaemonStatusReport) {
    println!("repository {}", report.repository);
    match (report.running, report.pid, &report.started_at) {
        (true, Some(pid), Some(started_at)) => println!("running pid {pid} started {started_at}"),
        (true, Some(pid), None) => println!("running pid {pid}"),
        (true, None, _) => println!("running"),
        (false, _, _) => println!("stopped"),
    }
    if let Some(reconciled_at) = &report.last_reconciled_at {
        println!("last reconciled {reconciled_at}");
    }
    if let Some(failed_at) = &report.last_failure_at {
        match &report.last_failure_reason {
            Some(reason) => println!("last failed {failed_at}: {reason}"),
            None => println!("last failed {failed_at}"),
        }
    }
}

fn print_retention_human(report: &RetentionReport) {
    println!("repository {}", report.repository);
    println!(
        "cutoff {} (older than {} days)",
        report.cutoff, report.older_than_days
    );
    let outcome = if report.dry_run {
        "would remove"
    } else {
        "removed"
    };
    println!(
        "{outcome} {}, {}, {}, {}",
        count(
            report.removed.graph_revisions,
            "graph revision",
            "graph revisions"
        ),
        count(report.removed.definitions, "definition", "definitions"),
        count(
            report.removed.resolved_calls,
            "resolved call",
            "resolved calls"
        ),
        count(
            report.removed.unresolved_call_sites,
            "unresolved call site",
            "unresolved call sites"
        )
    );
}

/// One count of the human report, named in the number it reports.
fn count(value: u64, singular: &str, plural: &str) -> String {
    if value == 1 {
        format!("{value} {singular}")
    } else {
        format!("{value} {plural}")
    }
}

fn path_text(path: &Path) -> String {
    path.display().to_string()
}

/// Build the impact report for one candidate, or return a classified failure.
fn report(args: &ImpactArgs) -> Result<Report, Failure> {
    if args.depth < 1 {
        return Err(Failure::invalid_usage(format!(
            "reach depth must be at least 1, got {}",
            args.depth
        )));
    }

    let base_sources =
        read_committed_sources(&args.repo, &args.base, reviewgraph_core::SOURCE_EXTENSIONS)
            .map_err(Failure::runtime)?;
    let head_sources =
        read_committed_sources(&args.repo, &args.head, reviewgraph_core::SOURCE_EXTENSIONS)
            .map_err(Failure::runtime)?;
    let impact = ChangeImpact::between(&base_sources, &head_sources, args.depth)
        .map_err(Failure::runtime)?;

    let mut changed_symbols = Vec::with_capacity(impact.changed.len());
    let mut gap_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for changed in impact.changed {
        let reach = changed.reach;

        let reach_rows = reach
            .callers
            .into_iter()
            .map(|reachable| ReachRow {
                distance: reachable.distance,
                file: reachable.caller.file,
                symbol: reachable.caller.symbol,
                line: reachable.caller.line,
            })
            .collect();
        let gap_rows = reach
            .gaps
            .into_iter()
            .map(|gap| {
                let (reason, matches) = gap_reason(gap.reason);
                *gap_counts.entry(reason).or_default() += 1;
                GapRow {
                    distance: gap.distance,
                    file: gap.caller.file,
                    symbol: gap.caller.symbol,
                    line: gap.caller.line,
                    reason,
                    matches,
                }
            })
            .collect();

        let lost_callers = changed
            .lost_callers
            .into_iter()
            .map(|caller| LostRow {
                file: caller.file,
                symbol: caller.symbol,
                line: caller.line,
            })
            .collect();

        changed_symbols.push(ChangedSymbolReport {
            change: change_name(changed.change),
            file: changed.file,
            name: changed.name,
            reach: reach_rows,
            gaps: gap_rows,
            lost_callers,
        });
    }

    let unresolved = impact
        .unresolved
        .into_iter()
        .map(|call| UnresolvedRow {
            file: call.file,
            name: call.name,
            line: call.line,
        })
        .collect::<Vec<_>>();

    let mut warnings = gap_counts
        .into_iter()
        .map(|(reason, count)| Warning {
            kind: "reach_gap",
            reason,
            count,
        })
        .collect::<Vec<_>>();
    if !unresolved.is_empty() {
        warnings.push(Warning {
            kind: "unresolved_call",
            reason: "unattributed",
            count: unresolved.len(),
        });
    }

    Ok(Report {
        data: ImpactData {
            base: base_sources.commit().to_owned(),
            head: head_sources.commit().to_owned(),
            depth: args.depth,
            changed_symbols,
            unresolved,
        },
        warnings,
    })
}

/// Apply the size policy to the committed delta, never to worktree files.
fn size_report(args: &SizeArgs) -> Result<SizeData, Failure> {
    validate_max_changed_lines(args.auto_max)
        .map_err(|error| Failure::invalid_usage(error.to_string()))?;
    let delta = read_commit_delta(&args.repo, &args.base, &args.head).map_err(Failure::runtime)?;
    let size = CommitSize::classify(&delta, args.auto_max).map_err(Failure::runtime)?;
    Ok(SizeData::from(size))
}

fn change_name(change: SymbolChange) -> &'static str {
    match change {
        SymbolChange::Added => "added",
        SymbolChange::Removed => "removed",
        SymbolChange::Modified => "modified",
    }
}

fn gap_reason(reason: ReachGapReason) -> (&'static str, Option<usize>) {
    match reason {
        ReachGapReason::Missing => ("missing", None),
        ReachGapReason::Ambiguous { matches } => ("ambiguous", Some(matches)),
    }
}

fn print_human(data: &ImpactData) {
    println!("base {} head {}", data.base, data.head);
    for symbol in &data.changed_symbols {
        println!("{} {} {}", symbol.change, symbol.file, symbol.name);
        for row in &symbol.reach {
            println!(
                "  reach {} {} {}:{}",
                row.distance, row.file, row.symbol, row.line
            );
        }
        for lost in &symbol.lost_callers {
            println!("  lost {} {}:{}", lost.file, lost.symbol, lost.line);
        }
        for gap in &symbol.gaps {
            match gap.matches {
                Some(matches) => println!(
                    "  gap {} {} {}:{} {} ({matches})",
                    gap.distance, gap.file, gap.symbol, gap.line, gap.reason
                ),
                None => println!(
                    "  gap {} {} {}:{} {}",
                    gap.distance, gap.file, gap.symbol, gap.line, gap.reason
                ),
            }
        }
    }
    for call in &data.unresolved {
        println!("unresolved {} {}:{}", call.file, call.name, call.line);
    }
}

fn print_size_human(data: &SizeData) {
    println!("base {} head {}", data.base, data.head);
    println!(
        "max {} changed {} class {} automatically reviewable {}",
        data.max_changed_lines, data.changed_lines, data.class, data.automatically_reviewable
    );
    for file in &data.files {
        let path = match &file.previous_path {
            Some(previous) => format!("{previous} -> {}", file.path),
            None => file.path.clone(),
        };
        match (file.added, file.deleted) {
            (Some(added), Some(deleted)) => {
                println!("{} {path} +{added} -{deleted}", file.change)
            }
            _ => println!("{} {path} binary", file.change),
        }
    }
}

fn print_json<T: Serialize>(data: &T, warnings: &[Warning]) {
    let envelope = Envelope {
        schema_version: SCHEMA_VERSION,
        ok: true,
        data: Some(data),
        warnings,
        error: None,
        request_id: request_id(),
    };
    println!(
        "{}",
        serde_json::to_string(&envelope).expect("the envelope is serializable")
    );
}

fn print_json_failure(kind: &'static str, message: &str) {
    let envelope = Envelope::<()> {
        schema_version: SCHEMA_VERSION,
        ok: false,
        data: None,
        warnings: &[],
        error: Some(ErrorPayload {
            kind,
            message: message.to_owned(),
        }),
        request_id: request_id(),
    };
    println!(
        "{}",
        serde_json::to_string(&envelope).expect("the failure envelope is serializable")
    );
}

/// A unique id for this invocation, without a UUID dependency.
fn request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!("{nanos:x}-{:x}", std::process::id())
}

/// One complete impact report plus its counted reach gaps.
struct Report {
    data: ImpactData,
    warnings: Vec<Warning>,
}

/// A classified failure and the process exit code it maps to.
struct Failure {
    kind: &'static str,
    message: String,
    code: u8,
    /// True when the command already printed the outcome it is exiting for.
    reported: bool,
}

impl Failure {
    fn invalid_usage(message: String) -> Self {
        Self {
            kind: "invalid_usage",
            message,
            code: EXIT_INVALID_USAGE,
            reported: false,
        }
    }

    fn runtime(error: impl std::fmt::Display) -> Self {
        Self {
            kind: "runtime_failure",
            message: error.to_string(),
            code: EXIT_RUNTIME_FAILURE,
            reported: false,
        }
    }

    /// A store that is not ready for a request whose own wording was fine.
    ///
    /// PRD.md's recommended exit codes reserve `3` for "not ready/pending": the revision a mapper
    /// named is real and the store has not indexed it, so retrying after the index is the remedy
    /// and correcting the document is not.
    fn not_ready(message: String) -> Self {
        Self {
            kind: "not_ready",
            message,
            code: EXIT_NOT_READY,
            reported: false,
        }
    }

    /// A runtime failure with its own stable kind, so a caller can tell this
    /// refusal from every other failure the command can report.
    fn runtime_kind(kind: &'static str, message: String) -> Self {
        Self {
            kind,
            message,
            code: EXIT_RUNTIME_FAILURE,
            reported: false,
        }
    }

    fn reported(code: u8) -> Self {
        Self {
            kind: "worker_not_submitted",
            message: String::new(),
            code,
            reported: true,
        }
    }
}

#[derive(Serialize)]
struct Envelope<'a, T> {
    schema_version: u32,
    ok: bool,
    data: Option<&'a T>,
    warnings: &'a [Warning],
    error: Option<ErrorPayload>,
    request_id: String,
}

#[derive(Serialize)]
struct ErrorPayload {
    kind: &'static str,
    message: String,
}

#[derive(Serialize)]
struct SizeData {
    base: String,
    head: String,
    max_changed_lines: u64,
    changed_lines: u64,
    class: &'static str,
    automatically_reviewable: bool,
    files: Vec<FileSizeReport>,
}

#[derive(Serialize)]
struct FileSizeReport {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_path: Option<String>,
    change: &'static str,
    added: Option<u64>,
    deleted: Option<u64>,
    binary: bool,
}

impl From<CommitSize> for SizeData {
    fn from(size: CommitSize) -> Self {
        Self {
            base: size.base().to_owned(),
            head: size.head().to_owned(),
            max_changed_lines: size.max_changed_lines(),
            changed_lines: size.changed_lines(),
            class: size.class().name(),
            automatically_reviewable: size.class().automatically_reviewable(),
            files: size.files().iter().map(FileSizeReport::from).collect(),
        }
    }
}

impl From<&FileSize> for FileSizeReport {
    fn from(file: &FileSize) -> Self {
        Self {
            path: file.path().to_owned(),
            previous_path: file.previous_path().map(str::to_owned),
            change: file.change().name(),
            added: file.added(),
            deleted: file.deleted(),
            binary: file.is_binary(),
        }
    }
}

#[derive(Serialize)]
struct ImpactData {
    base: String,
    head: String,
    depth: u32,
    changed_symbols: Vec<ChangedSymbolReport>,
    unresolved: Vec<UnresolvedRow>,
}

#[derive(Serialize)]
struct ChangedSymbolReport {
    change: &'static str,
    file: String,
    name: String,
    reach: Vec<ReachRow>,
    gaps: Vec<GapRow>,
    lost_callers: Vec<LostRow>,
}

#[derive(Serialize)]
struct LostRow {
    file: String,
    symbol: String,
    line: u32,
}

#[derive(Serialize)]
struct UnresolvedRow {
    file: String,
    name: String,
    line: u32,
}

#[derive(Serialize)]
struct ReachRow {
    distance: u32,
    file: String,
    symbol: String,
    line: u32,
}

#[derive(Serialize)]
struct GapRow {
    distance: u32,
    file: String,
    symbol: String,
    line: u32,
    reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    matches: Option<usize>,
}

#[derive(Serialize)]
struct OpenReport {
    repository: String,
    candidate: CandidateReport,
}

/// One closed candidate and the findings its finalization reports.
#[derive(Serialize)]
struct CloseReport {
    repository: String,
    candidate: CandidateReport,
    /// One row per check in scope: its coverage now, never a pass by inheritance.
    coverage: Vec<FinalizationCoverageReport>,
    findings: FindingsReport,
    /// One row per native analysis module. Every module is listed, so a module that
    /// did not run is visible instead of implied clean (S2, D1). Each row states this
    /// candidate's verdict, never another candidate's.
    analysis: Vec<CloseModuleReport>,
}

/// One module in a close report: this candidate's verdict and, beside it, the
/// repository's own result.
///
/// The flattened part is the module as this candidate's report has to state it, and it
/// never carries another candidate's verdict. `repository` is the result `analysis status`
/// shows for the repository, stated beside it rather than instead of it, so a module that
/// failed or went stale elsewhere stays visible without being read as this candidate's
/// (S2, D1).
#[derive(Serialize)]
struct CloseModuleReport {
    #[serde(flatten)]
    module: NativeModuleReport,
    repository: ModuleOutcomeReport,
}

/// What a module reports for the repository as a whole, beside one candidate's verdict.
#[derive(Serialize)]
struct ModuleOutcomeReport {
    status: &'static str,
    reason: Option<String>,
}

impl From<&reviewgraph_storage::CandidateAnalysis> for CloseModuleReport {
    fn from(analysis: &reviewgraph_storage::CandidateAnalysis) -> Self {
        Self {
            module: NativeModuleReport::from(&analysis.candidate),
            repository: ModuleOutcomeReport {
                status: analysis.repository.status.as_str(),
                reason: analysis.repository.reason.clone(),
            },
        }
    }
}

/// One check's coverage in a finalization report.
///
/// `outcome` is null for an unreviewed check, which is never a pass; `reason` and
/// `missing` report the statement a `not_applicable` or `inconclusive` outcome had
/// to make.
#[derive(Serialize)]
struct FinalizationCoverageReport {
    check: String,
    outcome: Option<&'static str>,
    state: &'static str,
    judged_commit: Option<String>,
    check_version: Option<String>,
    stale_reason: Option<String>,
    evidence: Vec<String>,
    reason: Option<String>,
    missing: Option<String>,
}

impl From<&FinalizationCoverage> for FinalizationCoverageReport {
    fn from(coverage: &FinalizationCoverage) -> Self {
        Self {
            check: coverage.check.clone(),
            outcome: coverage
                .outcome
                .map(reviewgraph_core::catalog::Outcome::as_str),
            state: coverage.state.name(),
            judged_commit: coverage.judged_commit.clone(),
            check_version: coverage.check_version.clone(),
            stale_reason: coverage.staleness.as_ref().map(Staleness::message),
            evidence: coverage.evidence.clone(),
            reason: coverage.reason.clone(),
            missing: coverage.missing.clone(),
        }
    }
}

/// One promotion: the binding it moved, and what it did to the candidate's evidence.
///
/// `advance` and `outcome` are the stable names of the store's own enums, never inferred
/// here. `kept` and `stale` are every judged check the promoted tree was read against: a
/// kept check's coverage still applies, and a stale one has to be judged again. A pinned
/// or unchanged promotion carries neither, because nothing was read against a new tree.
#[derive(Serialize)]
struct PromoteReport {
    repository: String,
    database: String,
    candidate: CandidateReport,
    from_revision: String,
    from_base: String,
    to_revision: String,
    to_base: String,
    head: String,
    advance: &'static str,
    outcome: &'static str,
    duplicate: bool,
    reason: Option<String>,
    kept: Vec<PromotedUnitReport>,
    stale: Vec<PromotedUnitReport>,
    /// How many checks in scope nobody judged; a count, because a unit with no
    /// judgement is neither a pass nor a loss.
    unreviewed: usize,
    findings: PromoteFindingsReport,
    cost: PromotionCostReport,
    /// True when the promotion printed a report but left work owed: the base stayed
    /// pinned, or a check has to be judged again. The command then exits 4.
    incomplete: bool,
}

impl PromoteReport {
    fn new(database: &Database, promoted: PromotionReport) -> Self {
        let kept: Vec<PromotedUnitReport> = promoted.kept().map(PromotedUnitReport::from).collect();
        let stale: Vec<PromotedUnitReport> =
            promoted.stale().map(PromotedUnitReport::from).collect();
        let unreviewed = promoted.unreviewed().count();
        let findings = PromoteFindingsReport::from(&promoted.findings);
        let incomplete = promoted.incomplete();
        let cost = PromotionCostReport {
            kept_checks: kept.len(),
            needs_rejudgment: stale.len(),
            unreviewed_checks: unreviewed,
            stale_checks: stale.iter().map(|unit| unit.check.clone()).collect(),
            preserved_findings: findings.preserved.len(),
            confirmed_resolutions: findings.confirmed_resolutions.len(),
            unverified_fixes: findings.unverified_fixes.len(),
        };
        Self {
            repository: path_text(database.repository().common_dir()),
            database: path_text(database.path()),
            candidate: CandidateReport::from(promoted.candidate),
            from_revision: promoted.from_revision,
            from_base: promoted.from_base,
            to_revision: promoted.to_revision,
            to_base: promoted.to_base,
            head: promoted.head,
            advance: promoted.advance.name(),
            outcome: promoted.outcome.name(),
            duplicate: promoted.duplicate,
            reason: promoted.reason,
            kept,
            stale,
            unreviewed,
            findings,
            cost,
            incomplete,
        }
    }
}

/// One judged check the promotion read against the integrated tree.
#[derive(Serialize)]
struct PromotedUnitReport {
    check: String,
    /// The recorded outcome; `None` is never a pass.
    outcome: Option<&'static str>,
    state: &'static str,
    /// Why the judgement no longer describes the tree; absent when it does.
    stale_reason: Option<String>,
}

impl From<&reviewgraph_storage::CoverageUnit> for PromotedUnitReport {
    fn from(unit: &reviewgraph_storage::CoverageUnit) -> Self {
        Self {
            check: unit.judgement.check.clone(),
            outcome: unit
                .judgement
                .outcome
                .map(reviewgraph_core::catalog::Outcome::as_str),
            state: unit.state.name(),
            stale_reason: unit.staleness.as_ref().map(Staleness::message),
        }
    }
}

/// The findings a promotion carries, in the three sections their rows decide.
#[derive(Serialize)]
struct PromoteFindingsReport {
    /// Lifecycle-open findings, preserved wherever their evidence stands.
    preserved: Vec<PromotedFindingReport>,
    /// Closures a challenge confirmed; they stay confirmed.
    confirmed_resolutions: Vec<PromotedFindingReport>,
    /// Recorded fixes nobody confirmed; carried as unverified, never as resolved.
    unverified_fixes: Vec<PromotedFindingReport>,
}

impl From<&reviewgraph_storage::PromotionFindings> for PromoteFindingsReport {
    fn from(findings: &reviewgraph_storage::PromotionFindings) -> Self {
        Self {
            preserved: findings.preserved.iter().map(Into::into).collect(),
            confirmed_resolutions: findings
                .confirmed_resolutions
                .iter()
                .map(Into::into)
                .collect(),
            unverified_fixes: findings.unverified_fixes.iter().map(Into::into).collect(),
        }
    }
}

/// One finding a promotion carries, with the evidence statement its row supports.
#[derive(Serialize)]
struct PromotedFindingReport {
    finding_id: String,
    deduplication_key: String,
    state: String,
    verification_status: &'static str,
    /// True only when every primary scope still holds the code it was seen with; a
    /// scope with no baseline counts as not established.
    evidence_current: bool,
}

impl From<&reviewgraph_storage::PromotedFinding> for PromotedFindingReport {
    fn from(finding: &reviewgraph_storage::PromotedFinding) -> Self {
        Self {
            finding_id: finding.id.clone(),
            deduplication_key: finding.deduplication_key.clone(),
            state: finding.state.clone(),
            verification_status: finding.verification_status.as_str(),
            evidence_current: finding.evidence_current,
        }
    }
}

/// What the promotion cost: the checks and findings it could not carry.
#[derive(Serialize)]
struct PromotionCostReport {
    kept_checks: usize,
    /// Checks whose input moved, so they must be judged again before the candidate's
    /// coverage describes its tree.
    needs_rejudgment: usize,
    unreviewed_checks: usize,
    /// The checks behind `needs_rejudgment`, named in report order.
    stale_checks: Vec<String>,
    preserved_findings: usize,
    confirmed_resolutions: usize,
    unverified_fixes: usize,
}

/// The findings a closed candidate's finalization reports, partitioned by whether a
/// challenge published them.
///
/// `pending` holds only published findings; `unverified` holds the ones nobody has
/// challenged yet, which are not findings yet; `triage` holds the ones a challenge
/// could not decide; and `rejected_count` says how many a challenge refuted without
/// showing any of them as a finding (D4).
#[derive(Serialize)]
struct FindingsReport {
    /// True when no hypothesis of the closed candidate still waits for a verifier.
    verification_complete: bool,
    /// How many hypotheses still wait for a verifier decision: S8's count.
    outstanding_verifications: usize,
    pending: Vec<FinalizationEntryReport>,
    unverified: Vec<FinalizationEntryReport>,
    triage: Vec<FinalizationEntryReport>,
    rejected_count: usize,
    resolved_automatically: Vec<FinalizationEntryReport>,
    already_recorded_elsewhere: Vec<DuplicateElsewhereReport>,
}

impl FindingsReport {
    fn new(database: &Database, finalization: CandidateFinalization) -> Self {
        Self {
            verification_complete: finalization.verification_complete,
            outstanding_verifications: finalization.outstanding_verifications,
            pending: finalization
                .pending
                .into_iter()
                .map(|entry| FinalizationEntryReport::new(database, entry))
                .collect(),
            unverified: finalization
                .unverified
                .into_iter()
                .map(|entry| FinalizationEntryReport::new(database, entry))
                .collect(),
            triage: finalization
                .triage
                .into_iter()
                .map(|entry| FinalizationEntryReport::new(database, entry))
                .collect(),
            rejected_count: finalization.rejected_count,
            resolved_automatically: finalization
                .resolved
                .into_iter()
                .map(|entry| FinalizationEntryReport::new(database, entry))
                .collect(),
            already_recorded_elsewhere: finalization
                .duplicates
                .into_iter()
                .map(DuplicateElsewhereReport::from)
                .collect(),
        }
    }
}

/// One finding of the finalization report.
///
/// `verification_status` is the state the report's section is derived from, so a
/// reader of `pending`, `unverified` or `triage` sees why the entry is there. The
/// transition fields are null for a finding nothing was applied to. A finding that
/// has one reports the operation, evidence, reason, commit and claim attempt of its
/// latest applied transition; for a resolved or obsolete finding that transition is
/// the one that closed it.
///
/// `severity`, `confidence`, `reachability`, `exploitability` and `blast_radius` are
/// the dimensions of the claim as its proposal stored them, each in its own field.
/// They are four independent dimensions, never one label: severity says how bad,
/// confidence how well supported, reachability whether a path gets there and
/// exploitability whether it can be done, so `unknown` stays unknown instead of
/// being read as the level beside it.
#[derive(Serialize)]
struct FinalizationEntryReport {
    finding_id: String,
    deduplication_key: String,
    state: String,
    verification_status: &'static str,
    severity: Option<String>,
    confidence: Option<String>,
    reachability: Option<String>,
    exploitability: Option<String>,
    blast_radius: Option<String>,
    title: String,
    symbols: Vec<String>,
    operation: Option<String>,
    evidence_ids: Vec<String>,
    reason: Option<String>,
    commit: Option<String>,
    attempt: Option<i64>,
}

impl FinalizationEntryReport {
    fn new(database: &Database, entry: FinalizationEntry) -> Self {
        let dimensions = StoredDimensions::of(database, &entry.finding.id);
        let (operation, evidence_ids, reason, commit, attempt) = match entry.transition {
            Some(transition) => (
                Some(transition.operation),
                evidence_ids(&transition.evidence),
                transition.reason,
                Some(transition.commit),
                Some(transition.attempt),
            ),
            None => (None, Vec::new(), None, None, None),
        };
        Self {
            finding_id: entry.finding.id,
            deduplication_key: entry.finding.deduplication_key,
            state: entry.finding.state,
            verification_status: entry.finding.verification_status.as_str(),
            severity: dimensions.severity,
            confidence: dimensions.confidence,
            reachability: dimensions.reachability,
            exploitability: dimensions.exploitability,
            blast_radius: dimensions.blast_radius,
            title: entry.finding.title,
            symbols: entry.finding.symbols,
            operation,
            evidence_ids,
            reason,
            commit,
            attempt,
        }
    }
}

/// A refused `create` naming a finding another candidate already records.
#[derive(Serialize)]
struct DuplicateElsewhereReport {
    candidate_id: String,
    finding_id: String,
    deduplication_key: String,
    operation: String,
    evidence_ids: Vec<String>,
    reason: Option<String>,
    commit: String,
    attempt: i64,
}

impl From<DuplicateElsewhere> for DuplicateElsewhereReport {
    fn from(duplicate: DuplicateElsewhere) -> Self {
        Self {
            candidate_id: duplicate.candidate_id,
            finding_id: duplicate.finding_id,
            deduplication_key: duplicate.deduplication_key,
            operation: duplicate.transition.operation,
            evidence_ids: evidence_ids(&duplicate.transition.evidence),
            reason: duplicate.transition.reason,
            commit: duplicate.transition.commit,
            attempt: duplicate.transition.attempt,
        }
    }
}

/// The evidence identifiers a transition stored as canonical JSON text.
fn evidence_ids(evidence: &str) -> Vec<String> {
    serde_json::from_str(evidence).unwrap_or_default()
}

#[derive(Serialize)]
struct StatusReport {
    repository: String,
    database: String,
    candidates: Vec<CandidateReport>,
}

/// One application of the retention rule: the cutoff it applied and the rows it
/// removed, or would remove on a dry run.
#[derive(Serialize)]
struct RetentionReport {
    repository: String,
    database: String,
    older_than_days: i64,
    dry_run: bool,
    cutoff: String,
    removed: RemovedRows,
}

fn removed_rows(retention: &reviewgraph_storage::Retention) -> RemovedRows {
    RemovedRows {
        graph_revisions: retention.graph_revisions,
        definitions: retention.definitions,
        resolved_calls: retention.resolved_calls,
        unresolved_call_sites: retention.unresolved_call_sites,
    }
}

fn empty_retention(cutoff: SystemTime) -> reviewgraph_storage::Retention {
    reviewgraph_storage::Retention {
        cutoff: reviewgraph_storage::cutoff_text_for(cutoff),
        graph_revisions: 0,
        definitions: 0,
        resolved_calls: 0,
        unresolved_call_sites: 0,
    }
}

#[derive(Serialize)]
struct RemovedRows {
    graph_revisions: u64,
    definitions: u64,
    resolved_calls: u64,
    unresolved_call_sites: u64,
}

/// The hooks of one repository: the layout, the record and every managed name.
#[derive(Serialize)]
struct HooksReport {
    repository: String,
    hooks_dir: String,
    record: String,
    layout: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    layout_detail: Option<String>,
    hooks: Vec<HookEntryReport>,
}

/// One reconciliation of stored events with the commits refs actually reach.
#[derive(Serialize)]
struct SyncReport {
    repository: String,
    database: String,
    detached_head: bool,
    recorded: u64,
    already_recorded: u64,
    marked_missing: u64,
}

/// One foreground run of the daemon, reported as it ends.
#[derive(Serialize)]
struct DaemonRunReport {
    repository: String,
    database: String,
    pid: u32,
    interval: u64,
    passes: u64,
    failures: u64,
}

/// What a stop request found and did.
#[derive(Serialize)]
struct DaemonStopReport {
    repository: String,
    stopped: bool,
    pid: Option<u32>,
}

/// Whether a daemon runs here now, and what the store remembers of it.
#[derive(Serialize)]
struct DaemonStatusReport {
    repository: String,
    database: String,
    running: bool,
    pid: Option<u32>,
    started_at: Option<String>,
    last_reconciled_at: Option<String>,
    last_failure_at: Option<String>,
    last_failure_reason: Option<String>,
}

/// One managed hook name and what its path holds.
#[derive(Serialize)]
struct HookEntryReport {
    hook: String,
    state: &'static str,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    chained: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

impl From<hooks::HookStatus> for HooksReport {
    fn from(status: hooks::HookStatus) -> Self {
        let (layout, layout_detail) = match status.layout {
            HookLayout::Managed => ("managed", None),
            HookLayout::Unsupported { reason } => ("unsupported", Some(reason)),
        };
        Self {
            repository: path_text(&status.repository),
            hooks_dir: path_text(&status.hooks_dir),
            record: path_text(&status.record),
            layout,
            layout_detail,
            hooks: status
                .hooks
                .into_iter()
                .map(HookEntryReport::from)
                .collect(),
        }
    }
}

impl From<hooks::ManagedHook> for HookEntryReport {
    fn from(hook: hooks::ManagedHook) -> Self {
        let (state, detail) = match hook.state {
            HookState::Absent => ("absent", None),
            HookState::Foreign => ("foreign", None),
            HookState::Installed => ("installed", None),
            HookState::Chained => ("chained", None),
            HookState::Conflict { reason } => ("conflict", Some(reason)),
        };
        Self {
            hook: hook.name.to_owned(),
            state,
            path: path_text(&hook.path),
            chained: hook.chained.as_deref().map(path_text),
            detail,
        }
    }
}

/// One recorded hook event, and whether the store already had it.
#[derive(Serialize)]
struct EventData {
    event: EventRow,
}

#[derive(Serialize)]
struct EventRow {
    kind: String,
    reference: String,
    recorded_at: String,
    duplicate: bool,
}

impl From<RecordedEvent> for EventData {
    fn from(recorded: RecordedEvent) -> Self {
        Self {
            event: EventRow {
                kind: recorded.event.kind,
                reference: recorded.event.reference,
                recorded_at: recorded.event.recorded_at,
                duplicate: recorded.duplicate,
            },
        }
    }
}

/// One candidate as the CLI reports it: identity, binding and lifecycle.
#[derive(Serialize)]
struct CandidateReport {
    id: String,
    branch_ref: String,
    base_revision: String,
    base_commit: String,
    head_commit: String,
    generation: i64,
    state: String,
    intent: Option<String>,
    closed_reason: Option<String>,
}

impl From<Candidate> for CandidateReport {
    fn from(candidate: Candidate) -> Self {
        Self {
            id: candidate.id,
            branch_ref: candidate.branch_ref,
            base_revision: candidate.base_revision,
            base_commit: candidate.base_commit,
            head_commit: candidate.head_commit,
            generation: candidate.generation,
            state: candidate.state,
            intent: candidate.intent,
            closed_reason: candidate.closed_reason,
        }
    }
}

/// One submission: the stored job, and whether it already existed.
#[derive(Serialize)]
struct JobSubmitReport {
    repository: String,
    database: String,
    job: JobReport,
    duplicate: bool,
}

/// Every job stored for one repository.
#[derive(Serialize)]
struct JobListReport {
    repository: String,
    database: String,
    jobs: Vec<JobReport>,
}

/// What one claim produced: a job, exhaustion or nothing.
#[derive(Serialize)]
struct JobClaimReport {
    repository: String,
    database: String,
    outcome: &'static str,
    lease_token: Option<String>,
    job: Option<JobReport>,
}

/// What became of one submitted result.
#[derive(Serialize)]
struct JobResultReport {
    repository: String,
    database: String,
    job: JobReport,
    outcome: &'static str,
    current_generation: i64,
}

/// One recorded job failure, and whether it was already recorded.
#[derive(Serialize)]
struct JobFailReport {
    repository: String,
    database: String,
    job: JobReport,
    duplicate: bool,
}

/// One recorded reviewer analysis: what it covered and whether it was a replay.
#[derive(Serialize)]
struct AnalysisReport {
    repository: String,
    database: String,
    job_id: String,
    commit: String,
    attempt: i64,
    generation: i64,
    recorded_at: String,
    duplicate: bool,
}

/// The related selection of one reviewer job.
#[derive(Serialize)]
struct RelatedReport {
    repository: String,
    database: String,
    job: String,
    reconciliation: &'static str,
    findings: Vec<FindingReport>,
}

/// One finding as the related query reports it.
///
/// `fingerprint` is the only field this report gained for FR-27: it is the value a
/// reconciliation operation echoes, and it repeats `evidence_fingerprint`, which is
/// the same stored value. Every other field is exactly what the report always
/// carried.
#[derive(Serialize)]
struct FindingReport {
    id: String,
    candidate_id: String,
    deduplication_key: String,
    state: String,
    first_seen_commit: String,
    /// The fingerprint a reconciliation operation echoes back as `fingerprint`.
    fingerprint: String,
    evidence_fingerprint: String,
    title: String,
    detail: String,
    symbols: Vec<String>,
}

impl From<Finding> for FindingReport {
    fn from(finding: Finding) -> Self {
        Self {
            id: finding.id,
            candidate_id: finding.candidate_id,
            deduplication_key: finding.deduplication_key,
            state: finding.state,
            first_seen_commit: finding.first_seen_commit,
            fingerprint: finding.evidence_fingerprint.clone(),
            evidence_fingerprint: finding.evidence_fingerprint,
            title: finding.title,
            detail: finding.detail,
            symbols: finding.symbols,
        }
    }
}

/// One claim attempt's reconciliation: what was applied, refused and stale.
#[derive(Serialize)]
struct ReconcileReport {
    repository: String,
    database: String,
    job: String,
    attempt: i64,
    commit: String,
    generation: i64,
    recorded_at: String,
    duplicate: bool,
    counts: TransitionCounts,
    operations: Vec<TransitionReport>,
}

/// One accepted verifier decision and what it did to every hypothesis it named, or
/// the answer one runtime verification request was recorded with.
#[derive(Serialize)]
struct VerifyReport {
    repository: String,
    database: String,
    job: String,
    attempt: i64,
    commit: String,
    duplicate: bool,
    /// The stable reason a `--runtime` request was answered with, absent for a
    /// verdict: a decision states its own rationale per hypothesis, and a request
    /// has one answer for the whole call.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    hypotheses: Vec<HypothesisReport>,
}

/// One hypothesis as the store judged it: whether the decision was applied or only
/// recorded, the verification state the finding holds afterwards, and the four
/// dimensions of the claim it was proposed as.
///
/// The dimensions are read from the finding's own proposal and reported as stored,
/// never folded into one label and never derived from the decision: a `high`
/// severity with `low` confidence says both things, and `unknown` says unknown.
#[derive(Serialize)]
struct HypothesisReport {
    finding_id: String,
    outcome: &'static str,
    verification_status: &'static str,
    severity: Option<String>,
    confidence: Option<String>,
    reachability: Option<String>,
    exploitability: Option<String>,
    blast_radius: Option<String>,
}

impl HypothesisReport {
    fn new(database: &Database, outcome: HypothesisOutcome) -> Self {
        let dimensions = StoredDimensions::of(database, &outcome.finding_id);
        Self {
            finding_id: outcome.finding_id,
            outcome: outcome.outcome.name(),
            verification_status: outcome.verification_status.as_str(),
            severity: dimensions.severity,
            confidence: dimensions.confidence,
            reachability: dimensions.reachability,
            exploitability: dimensions.exploitability,
            blast_radius: dimensions.blast_radius,
        }
    }
}

/// The dimensions of one finding's claim, exactly as its proposal stored them.
///
/// Severity and confidence are fields of the finding; reachability, exploitability
/// and the blast radius level are fields of its security payload, which a finding of
/// another lens does not carry — so those three stay unstated instead of being
/// filled in from something else. Each value is the stored string or nothing.
#[derive(Default)]
struct StoredDimensions {
    severity: Option<String>,
    confidence: Option<String>,
    reachability: Option<String>,
    exploitability: Option<String>,
    blast_radius: Option<String>,
}

impl StoredDimensions {
    /// The dimensions of the `create` the store applied for one finding.
    ///
    /// A finding no reconciliation proposed has no stored claim, so it has no
    /// dimensions rather than invented ones.
    fn of(database: &Database, finding: &str) -> Self {
        let Some(proposal) = database.finding_proposal(finding).ok().flatten() else {
            return Self::default();
        };
        let Ok(document) = serde_json::from_str::<serde_json::Value>(&proposal.payload) else {
            return Self::default();
        };
        let Some(operation) = document
            .get("operations")
            .and_then(serde_json::Value::as_array)
            .and_then(|operations| {
                operations.iter().find(|operation| {
                    operation
                        .get("operation")
                        .and_then(serde_json::Value::as_str)
                        == Some("create")
                        && operation
                            .get("deduplication_key")
                            .and_then(serde_json::Value::as_str)
                            == Some(proposal.deduplication_key.as_str())
                })
            })
        else {
            return Self::default();
        };
        let text = |value: Option<&serde_json::Value>| {
            value.and_then(serde_json::Value::as_str).map(str::to_owned)
        };
        let security = operation.get("security");
        let security_text = |name: &str| text(security.and_then(|security| security.get(name)));
        Self {
            severity: text(operation.get("severity")),
            confidence: text(operation.get("confidence")),
            reachability: security_text("reachability"),
            exploitability: security_text("exploitability"),
            blast_radius: text(
                security
                    .and_then(|security| security.get("blast_radius"))
                    .and_then(|blast| blast.get("level")),
            ),
        }
    }
}

/// How many proposals each outcome accounted for.
#[derive(Serialize)]
struct TransitionCounts {
    applied: u64,
    refused: u64,
    stale: u64,
}

/// One finding's or one job's reconciliation history.
#[derive(Serialize)]
struct TransitionsReport {
    repository: String,
    database: String,
    /// Which selection produced it: `finding`, `key` or `job`.
    selector: &'static str,
    /// The identifier exactly as the caller supplied it.
    target: String,
    transitions: Vec<TransitionReport>,
}

/// One proposal as the store kept it, applied or not.
#[derive(Serialize)]
struct TransitionReport {
    operation: String,
    /// `applied`, `stale` or `refused`.
    outcome: &'static str,
    /// The claim attempt that proposed it.
    claim_attempt: i64,
    finding_id: Option<String>,
    from_state: Option<String>,
    to_state: Option<String>,
    evidence_ids: Vec<String>,
    reason: Option<String>,
    rejection_reason: Option<String>,
    /// What a refused `create` duplicated: a shown finding's stored id, or, for a
    /// finding this claim was never shown, only the key the proposal wrote.
    duplicate_of: Option<String>,
    fingerprint_seen: Option<String>,
    fingerprint_current: Option<String>,
    commit: String,
    recorded_at: String,
}

impl From<Transition> for TransitionReport {
    fn from(transition: Transition) -> Self {
        let outcome = if transition.applied {
            "applied"
        } else if transition.rejection_reason.as_deref() == Some(reconcile::STALE_REASON) {
            "stale"
        } else {
            "refused"
        };
        // The evidence is stored as the canonical JSON array the store wrote.
        let evidence_ids = serde_json::from_str(&transition.evidence).unwrap_or_default();
        Self {
            operation: transition.operation,
            outcome,
            claim_attempt: transition.attempt,
            finding_id: transition.finding_id,
            from_state: transition.from_state,
            to_state: transition.to_state,
            evidence_ids,
            reason: transition.reason,
            rejection_reason: transition.rejection_reason,
            duplicate_of: transition.duplicate_of,
            fingerprint_seen: transition.fingerprint_seen,
            fingerprint_current: transition.fingerprint_current,
            commit: transition.commit,
            recorded_at: transition.recorded_at,
        }
    }
}

/// The protocol violations recorded for this repository's jobs.
#[derive(Serialize)]
struct ViolationsReport {
    repository: String,
    database: String,
    violations: Vec<ViolationReport>,
}

/// Every native analysis module of this repository, with the state each one reports.
///
/// Each row states the documented default beside the recorded flag, so a reader can
/// tell a module nobody configured from one a person turned on or off (D5).
#[derive(Serialize)]
struct NativeAnalysisReport {
    repository: String,
    database: String,
    modules: Vec<NativeModuleReport>,
}

/// One module after an enable or a disable.
#[derive(Serialize)]
struct NativeAnalysisChangeReport {
    repository: String,
    database: String,
    /// False when the store already held the requested state, so nothing was written.
    changed: bool,
    module: NativeModuleReport,
}

/// One native analysis module: its identity, its enablement, its version and its
/// result.
///
/// `status` is one of the five statuses FR-15 names and `reason` states why it is not
/// `completed`, so an absent module result is visible here instead of implied clean. A
/// completed run may state the counts it read.
#[derive(Serialize)]
struct NativeModuleReport {
    module: &'static str,
    enabled: bool,
    /// Whether the module's network opt-in is recorded for this repository. Only the
    /// documentation module can have one, and a reader never has to assume either way.
    network: bool,
    enabled_by_default: bool,
    version: u32,
    status: &'static str,
    reason: Option<String>,
}

impl From<&ModuleResult> for NativeModuleReport {
    fn from(result: &ModuleResult) -> Self {
        Self {
            module: result.module.as_str(),
            enabled: result.enabled,
            network: result.network,
            enabled_by_default: result.enabled_by_default,
            version: result.version,
            status: result.status.as_str(),
            reason: result.reason.clone(),
        }
    }
}

/// What every native analysis module did at one candidate's pinned commit.
#[derive(Serialize)]
struct NativeAnalysisRunReport {
    repository: String,
    database: String,
    candidate_id: String,
    /// The pinned commit the modules read, never the worktree.
    commit: String,
    modules: Vec<NativeModuleRunReport>,
}

/// One module after a run: its result beside what it read and what it reported.
///
/// `scan` is absent when the module did not scan — it is disabled or this build has no
/// analyzer for it — so a zero count never stands for a scan that did not happen.
#[derive(Serialize)]
struct NativeModuleRunReport {
    #[serde(flatten)]
    module: NativeModuleReport,
    scan: Option<NativeScanReport>,
    /// The redacted findings the run reported, in path and line order.
    findings: Vec<NativeFindingReport>,
}

impl From<&reviewgraph_storage::NativeAnalysisRun> for NativeModuleRunReport {
    fn from(run: &reviewgraph_storage::NativeAnalysisRun) -> Self {
        Self {
            module: NativeModuleReport::from(&run.module),
            scan: run.scan.map(NativeScanReport::from),
            findings: run.findings.iter().map(NativeFindingReport::from).collect(),
        }
    }
}

/// How much one module read, and how much of it the store did not already hold.
#[derive(Serialize)]
struct NativeScanReport {
    files_read: usize,
    source_files: usize,
    config_files: usize,
    artifact_files: usize,
    findings: usize,
    new_findings: usize,
}

impl From<reviewgraph_storage::NativeScan> for NativeScanReport {
    fn from(scan: reviewgraph_storage::NativeScan) -> Self {
        Self {
            files_read: scan.files_read,
            source_files: scan.source_files,
            config_files: scan.config_files,
            artifact_files: scan.artifact_files,
            findings: scan.findings,
            new_findings: scan.new_findings,
        }
    }
}

/// One redacted finding a native module reported.
///
/// It carries the rule (or the advisory's own identifier), the place, the module's
/// identifier for the hit and the two dimensions, which is everything the stored finding
/// carries and nothing of a value (D3).
#[derive(Serialize)]
struct NativeFindingReport {
    rule: String,
    path: String,
    line_start: usize,
    line_end: usize,
    identifier: String,
    severity: String,
    confidence: String,
    deduplication_key: String,
    /// True when this run wrote the finding, false when the store already held it.
    new: bool,
}

impl From<&reviewgraph_storage::NativeFinding> for NativeFindingReport {
    fn from(finding: &reviewgraph_storage::NativeFinding) -> Self {
        Self {
            rule: finding.rule.clone(),
            path: finding.path.clone(),
            line_start: finding.line_start,
            line_end: finding.line_end,
            identifier: finding.identifier.clone(),
            severity: finding.severity.clone(),
            confidence: finding.confidence.clone(),
            deduplication_key: finding.deduplication_key.clone(),
            new: finding.new,
        }
    }
}

/// The coverage units one candidate carries, with the state derived for each.
#[derive(Serialize)]
struct CoverageReport {
    repository: String,
    database: String,
    candidate_id: String,
    units: Vec<CoverageUnitReport>,
}

/// One current coverage unit: its judgement, dependencies and derived state.
#[derive(Serialize)]
struct CoverageUnitReport {
    check: String,
    /// The recorded outcome; `None` is an unreviewed unit, never a pass.
    outcome: Option<&'static str>,
    judged_commit: String,
    check_version: String,
    state: &'static str,
    stale_reason: Option<String>,
    evidence: Vec<String>,
    /// Why a `not_applicable` check does not apply.
    reason: Option<String>,
    /// What an `inconclusive` check is missing.
    missing: Option<String>,
    symbols: Vec<String>,
    path_kinds: Vec<String>,
    recorded_at: String,
}

impl From<reviewgraph_storage::CoverageUnit> for CoverageUnitReport {
    fn from(unit: reviewgraph_storage::CoverageUnit) -> Self {
        Self {
            check: unit.judgement.check,
            outcome: unit
                .judgement
                .outcome
                .map(reviewgraph_core::catalog::Outcome::as_str),
            judged_commit: unit.judgement.judged_commit,
            check_version: unit.judgement.check_version,
            state: unit.state.name(),
            stale_reason: unit.staleness.as_ref().map(Staleness::message),
            evidence: unit.judgement.evidence,
            reason: unit.judgement.reason,
            missing: unit.judgement.missing,
            symbols: unit.judgement.symbols,
            path_kinds: unit.judgement.path_kinds,
            recorded_at: unit.judgement.recorded_at,
        }
    }
}

/// One recorded judgement, as the store now holds it.
#[derive(Serialize)]
struct CoverageRecordReport {
    repository: String,
    database: String,
    candidate_id: String,
    check: String,
    outcome: Option<&'static str>,
    check_version: String,
    judged_commit: String,
    evidence: Vec<String>,
    /// Why a `not_applicable` check does not apply.
    reason: Option<String>,
    /// What an `inconclusive` check is missing.
    missing: Option<String>,
    symbols: Vec<String>,
    path_kinds: Vec<String>,
    recorded_at: String,
    state: &'static str,
    stale_reason: Option<String>,
    duplicate: bool,
    historical: bool,
}

/// One recorded protocol violation: the job, the refused tool and why.
#[derive(Serialize)]
struct ViolationReport {
    job_id: String,
    tool: String,
    reason: String,
    recorded_at: String,
}

/// One accepted plan: the router job, its decision and the work it enqueued.
#[derive(Serialize)]
struct RouterSubmitReport {
    /// FR-19's acknowledgement, so a caller need not infer it from counts.
    accepted: bool,
    /// Always `queued` on acceptance.
    status: &'static str,
    repository: String,
    database: String,
    job: JobReport,
    risk: String,
    duplicate: bool,
    job_ids: Vec<String>,
    reviews: Vec<RoutedReviewReport>,
    skipped: Vec<RoutingSkipReport>,
    observations: Vec<RouteObservationReport>,
}

/// One property of the change the decision rests on, and where it came from.
#[derive(Serialize)]
struct RouteObservationReport {
    observation: String,
    source: &'static str,
    reason: Option<String>,
}

impl From<RouteObservation> for RouteObservationReport {
    fn from(observation: RouteObservation) -> Self {
        Self {
            observation: observation.observation,
            source: observation.source.name(),
            reason: observation.reason,
        }
    }
}

/// The routing refusals this repository recorded, oldest first.
#[derive(Serialize)]
struct RouteRefusalsReport {
    repository: String,
    database: String,
    refusals: Vec<RouteRefusalReport>,
}

/// One refused plan: the job, what it named and why it was not routed.
#[derive(Serialize)]
struct RouteRefusalReport {
    job_id: String,
    candidate_id: String,
    commit: String,
    generation: i64,
    /// The check the plan named that the change does not make applicable.
    check: String,
    reason: String,
    recorded_at: String,
}

impl From<RouteRefusal> for RouteRefusalReport {
    fn from(refusal: RouteRefusal) -> Self {
        Self {
            check: refusal.check,
            job_id: refusal.job_id,
            candidate_id: refusal.candidate_id,
            commit: refusal.commit,
            generation: refusal.generation,
            reason: refusal.reason,
            recorded_at: refusal.recorded_at,
        }
    }
}

/// One lens the plan selected and the review job that carries it.
#[derive(Serialize)]
struct RoutedReviewReport {
    lens: String,
    job_id: String,
}

/// One lens the plan set aside, with the justification it recorded.
#[derive(Serialize)]
struct RoutingSkipReport {
    lens: String,
    reason: String,
}

/// One job as the CLI reports it: identity, binding, lease and attempts.
#[derive(Serialize)]
struct JobReport {
    id: String,
    candidate_id: String,
    commit: String,
    generation: i64,
    kind: String,
    state: String,
    attempts: i64,
    max_attempts: i64,
    lease_expires_at: Option<String>,
    failure_reason: Option<String>,
    created_at: String,
}

impl From<Job> for JobReport {
    fn from(job: Job) -> Self {
        Self {
            id: job.id,
            candidate_id: job.candidate_id,
            commit: job.commit,
            generation: job.generation,
            kind: job.kind,
            state: job.state,
            attempts: job.attempts,
            max_attempts: job.max_attempts,
            lease_expires_at: job.lease_expires_at,
            failure_reason: job.failure_reason,
            created_at: job.created_at,
        }
    }
}

/// The structured lens manifest: the catalog version and every record the lens
/// owns, each with what it asks, when it applies, the evidence it requires, when
/// a finding is allowed and the rule for each outcome.
#[derive(Serialize)]
struct ManifestReport {
    lens: &'static str,
    catalog_version: u32,
    checks: Vec<ManifestCheckReport>,
}

#[derive(Serialize)]
struct ManifestCheckReport {
    id: &'static str,
    purpose: &'static str,
    applies_when: &'static str,
    evidence_required: Vec<EvidenceReport>,
    finding_requires: Vec<FindingConditionReport>,
    outcomes: OutcomesReport,
}

#[derive(Serialize)]
struct EvidenceReport {
    id: &'static str,
    description: &'static str,
}

#[derive(Serialize)]
struct FindingConditionReport {
    condition: &'static str,
    requires: Vec<&'static str>,
}

/// The four outcome rules, spelled as the contract spells the outcomes.
#[derive(Serialize)]
struct OutcomesReport {
    passed: &'static str,
    failed: &'static str,
    not_applicable: &'static str,
    inconclusive: &'static str,
}

/// The rendered reviewer prompt plus the catalog version that produced it.
#[derive(Serialize)]
struct PromptReport {
    lens: &'static str,
    catalog_version: u32,
    text: String,
}

impl From<&LensManifest<'_>> for ManifestReport {
    fn from(manifest: &LensManifest<'_>) -> Self {
        Self {
            lens: manifest.lens,
            catalog_version: manifest.catalog_version,
            checks: manifest
                .checks
                .iter()
                .map(|check| ManifestCheckReport {
                    id: check.id,
                    purpose: check.purpose,
                    applies_when: check.applies_when.text(),
                    evidence_required: check
                        .evidence_required
                        .iter()
                        .map(|evidence| EvidenceReport {
                            id: evidence.id,
                            description: evidence.description,
                        })
                        .collect(),
                    finding_requires: check
                        .finding_requires
                        .iter()
                        .map(|condition| FindingConditionReport {
                            condition: condition.condition,
                            requires: condition.requires.to_vec(),
                        })
                        .collect(),
                    outcomes: OutcomesReport {
                        passed: check.outcomes.passed,
                        failed: check.outcomes.failed,
                        not_applicable: check.outcomes.not_applicable,
                        inconclusive: check.outcomes.inconclusive,
                    },
                })
                .collect(),
        }
    }
}

impl From<&ReviewPrompt> for PromptReport {
    fn from(prompt: &ReviewPrompt) -> Self {
        Self {
            lens: prompt.lens,
            catalog_version: prompt.catalog_version,
            text: prompt.text.clone(),
        }
    }
}

/// The rendered verifier prompt, its role and the catalog version that produced it.
#[derive(Serialize)]
struct VerifierPromptReport {
    role: &'static str,
    tool: &'static str,
    catalog_version: u32,
    text: String,
}

impl From<&VerifierPrompt> for VerifierPromptReport {
    fn from(prompt: &VerifierPrompt) -> Self {
        Self {
            role: prompt.role,
            tool: prompt.tool,
            catalog_version: prompt.catalog_version,
            text: prompt.text.clone(),
        }
    }
}

/// Every private worker role, in the order the PRD's role table lists them.
#[derive(Serialize)]
struct WorkerRolesReport {
    roles: Vec<RoleReport>,
}

/// One accepted worker document: the contract it matched and what it returns.
#[derive(Serialize)]
struct WorkerCheckReport {
    tool: &'static str,
    role: &'static str,
    result: &'static str,
}

/// One worker role: its allowlist and what it may never be given.
#[derive(Serialize)]
struct RoleReport {
    role: &'static str,
    tools: Vec<&'static str>,
    prohibitions: Vec<&'static str>,
}

impl From<&worker::Role> for RoleReport {
    fn from(role: &worker::Role) -> Self {
        Self {
            role: role.name(),
            tools: role.tools().to_vec(),
            prohibitions: role
                .prohibitions()
                .iter()
                .map(|prohibition| prohibition.name())
                .collect(),
        }
    }
}

#[derive(Serialize)]
struct Warning {
    kind: &'static str,
    reason: &'static str,
    count: usize,
}

/// One inventory's report: the lanes, what the pass could not establish, and the coverage
/// projection.
/// The unknown kind of a review unit whose check the store holds no covering judgement of.
///
/// The applicability derivation names the checks a unit is a review unit for; the store decides
/// whether one of them was ever judged. When none was, no edge is drawn and this states why.
const CHECKED_BY_UNRECORDED: &str = "checked_by_unrecorded";

/// The unknown kind of a review unit whose check was judged, but of another commit.
///
/// A judgement is about the tree it was made of: reporting one as this tree's would be the same
/// claim a stale row refuses. The note names the commits so a reader sees "there is a judgement,
/// of another tree" rather than silence.
const CHECKED_BY_OTHER_TREE: &str = "checked_by_other_tree";

/// The unknown kind of a review unit whose check was judged of this commit for other units.
const CHECKED_BY_UNSCOPED: &str = "checked_by_unscoped";

#[derive(Serialize)]
struct SurfaceReport {
    repository: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    database: Option<String>,
    reference: String,
    commit: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
    provenance: &'static str,
    provenance_reason: String,
    limits: &'static [&'static str],
    lanes: Vec<SurfaceLaneReport>,
    unknowns: Vec<SurfaceUnknownReport>,
    graph: SurfaceGraphReport,
    coverage: SurfaceCoverageReport,
}

/// FR-24's edge set over the persisted structural graph, its inferred edges, its unknowns and
/// its bounded traversal.
#[derive(Serialize)]
struct SurfaceGraphReport {
    commit: String,
    /// Whether the store holds a revision row for the commit, which is its identity and not a
    /// graph.
    revision: bool,
    /// Whether the store holds the commit's structural graph with rows in it.
    stored: bool,
    /// The tables the read cut at its row bound, empty when it read every row.
    truncated: Vec<&'static str>,
    nodes: usize,
    /// Every edge name with its source, so a reader can tell a stored fact from an inference
    /// without reading the prose.
    sources: Vec<SurfaceEdgeSourceReport>,
    /// The exact edges, sorted by kind, then endpoints.
    edges: Vec<SurfaceEdgeReport>,
    /// The inferred edges. Never merged into `edges`.
    inferred: Vec<SurfaceEdgeReport>,
    /// The edges this build does not draw, with the reason.
    not_drawn: Vec<SurfaceNotDrawnReport>,
    /// The call graph's cycles, summarised rather than enumerated.
    components: Vec<SurfaceComponentReport>,
    unknowns: Vec<SurfaceGraphUnknownReport>,
    /// The kinds no stored row records, stated for every report.
    standing_unknowns: Vec<SurfaceGraphUnknownReport>,
    bound: SurfaceBoundReport,
    /// Traces the trace budget left out.
    starts_truncated: usize,
    traversal: SurfaceTraversalReport,
    /// What the `checked_by` decision came to, by category. One count per reason, so a reader
    /// can tell a judged tree from an unjudged one without reading the notes.
    checked_by: SurfaceCheckedByReport,
}

#[derive(Serialize, Default)]
struct SurfaceCheckedByReport {
    /// Every considered `(unit, check)` pair, by what the store held for it. The five fields
    /// partition the pairs: sum them and you have the number of pairs the report considered.
    pairs: SurfaceCheckedByPairs,
    /// The distinct graph edges the drawn pairs produced. Two pairs can share one edge — one node,
    /// one check, two units — so this is at most `pairs.drawn` and never the pair count.
    edges: usize,
}

#[derive(Serialize, Default)]
struct SurfaceCheckedByPairs {
    /// Pairs drawn: a judgement of this commit that covers the unit, on a node to start from.
    drawn: usize,
    /// Pairs with no judgement of that check at all.
    unrecorded: usize,
    /// Pairs whose check was judged, of another commit.
    other_tree: usize,
    /// Pairs whose check was judged of this commit for other units.
    unscoped: usize,
    /// Pairs that sit on no stored definition, so no node starts an edge at them.
    unplaced: usize,
}

#[derive(Serialize)]
struct SurfaceEdgeSourceReport {
    edge: &'static str,
    source: Option<&'static str>,
    derivation: &'static str,
}

#[derive(Serialize)]
struct SurfaceEdgeReport {
    kind: &'static str,
    from: String,
    to: String,
    derivation: &'static str,
    /// Whether the edge is read from a stored row. An inferred edge is never exact.
    exact: bool,
    source: Option<&'static str>,
    basis: Option<String>,
    evidence: String,
}

#[derive(Serialize)]
struct SurfaceNotDrawnReport {
    edge: &'static str,
    reason: &'static str,
}

#[derive(Serialize)]
struct SurfaceComponentReport {
    size: usize,
    nodes: Vec<String>,
    summary: String,
}

#[derive(Serialize)]
struct SurfaceGraphUnknownReport {
    kind: &'static str,
    node: Option<String>,
    path: Option<String>,
    line: Option<usize>,
    name: Option<String>,
    note: String,
}

#[derive(Serialize)]
struct SurfaceBoundReport {
    depth: usize,
    nodes: usize,
    traces: usize,
    /// What the traversal does and does not claim, stated once.
    claim: &'static str,
}

#[derive(Serialize)]
struct SurfaceTraversalReport {
    /// Forward and reverse traces together, forward first.
    traces: Vec<SurfaceTraceReport>,
}

#[derive(Serialize)]
struct SurfaceTraceReport {
    direction: &'static str,
    start: String,
    steps: Vec<SurfaceStepReport>,
    partial: bool,
    stopped_at: Option<String>,
    dropped: usize,
    component: Option<String>,
}

#[derive(Serialize)]
struct SurfaceStepReport {
    node: String,
    distance: usize,
    parent: Option<String>,
}

#[derive(Serialize)]
struct SurfaceLaneReport {
    lane: &'static str,
    units: Vec<SurfaceUnitReport>,
    /// Why the lane is empty, or `None` when it is not: an empty lane is a statement.
    reason: Option<String>,
}

#[derive(Serialize)]
struct SurfaceUnitReport {
    lane: &'static str,
    kind: &'static str,
    family: Option<&'static str>,
    subsystem: String,
    path: String,
    line_start: Option<usize>,
    line_end: Option<usize>,
    shape: String,
    symbol: Option<String>,
    rule: Option<&'static str>,
    check: Option<&'static str>,
    checks: Vec<&'static str>,
    path_kinds: Vec<&'static str>,
    provenance: &'static str,
    evidence: String,
    coverage: SurfaceUnitCoverageReport,
}

#[derive(Serialize)]
struct SurfaceUnitCoverageReport {
    /// The one-color label, by `finding > stale > unverified > verified`.
    label: &'static str,
    /// Every count is reported beside the label: a node can carry a finding and stale checks
    /// at once, and neither hides the other.
    open_findings: usize,
    unresolved_findings: usize,
    failed_checks: usize,
    stale_checks: usize,
    unverified_checks: usize,
    inconclusive_checks: usize,
    verified_checks: usize,
    excluded_checks: usize,
    rows: Vec<SurfaceRowReport>,
    findings: Vec<SurfaceFindingReport>,
}

#[derive(Serialize)]
struct SurfaceRowReport {
    check: String,
    /// The version of the check definition the row is keyed under.
    lens_version: String,
    /// The evidence fingerprint of the surface unit the row is about.
    evidence: String,
    outcome: Option<&'static str>,
    state: &'static str,
    label: &'static str,
    stale_reason: Option<String>,
    reason: Option<String>,
    missing: Option<String>,
    judged_commit: Option<String>,
    /// The commit a stored judgement of this check was recorded at, whether or not it covers
    /// this unit; absent when the store holds no judgement of the check at all.
    recorded_commit: Option<String>,
    /// Why the stored judgement does not cover this unit, absent when it does.
    note: Option<String>,
    /// `native` for a row the candidate's coverage supplies, `scan` for one a promotion admitted.
    provenance: &'static str,
    /// The scan whose promotion admitted the row, absent for a native row.
    scan: Option<String>,
}

#[derive(Serialize)]
struct SurfaceFindingReport {
    key: String,
    title: String,
    state: String,
    verification_status: &'static str,
    revision: i64,
}

#[derive(Serialize)]
struct SurfaceUnknownReport {
    kind: &'static str,
    path: String,
    language: Option<String>,
    reason: String,
}

#[derive(Serialize)]
struct SurfaceCoverageReport {
    candidate_id: Option<String>,
    candidate_head: Option<String>,
    candidate_base: Option<String>,
    /// Whether the candidate's pinned head is the commit the inventory was read at.
    at_ref: bool,
    discovered_units: usize,
    denominator_units: usize,
    excluded_units: usize,
    evaluated_units: usize,
    clean_current_units: usize,
    applicable_rows: usize,
    excluded_rows: usize,
    verified_rows: usize,
    failed_rows: usize,
    stale_rows: usize,
    unverified_rows: usize,
    inconclusive_rows: usize,
    attached_findings: usize,
    unattached_findings: usize,
    unattached: Vec<SurfaceFindingReport>,
}

/// Build the attack surface inventory of one ref, with the candidate overlay when named.
fn surface_report(args: &SurfaceArgs) -> Result<SurfaceReport, Failure> {
    let inventory = surface::inventory(&args.target.repo, &args.reference, args.scope.as_deref())
        .map_err(surface_failure)?;
    let projection = match &args.candidate {
        Some(id) => {
            // A refusal must not touch the store, and `Database::open` is not a neutral read: it
            // creates and migrates the store and sets `journal_mode = WAL`, which rewrites the
            // header of a store left in another mode. So the candidate is looked up through a
            // read-only connection first (D9), which cannot write the file and cannot create a
            // store at all. `Some(false)` is a definite absence and refuses here; `None` means
            // that read could not answer — a busy write-ahead log, an unreadable file, a store
            // from another build — so the ordinary path below opens the store and refuses there
            // rather than risk refusing a candidate the store really holds.
            if reviewgraph_storage::candidate_exists(&args.target.repo, id)
                .map_err(Failure::runtime)?
                == Some(false)
            {
                return Err(Failure::invalid_usage(format!(
                    "no candidate `{id}` in this repository"
                )));
            }
            // The projection is the store's own coverage and finding rows read onto an inventory,
            // so it needs a connection that can read, not one that can write: `Database::open`
            // sets `journal_mode = WAL`, which rewrote a store left in another mode by a command
            // that only reads. A store this build would have to create or migrate stays the
            // ordinary path's, because that is a write either way.
            let database = match Database::open_projection(&args.target.repo) {
                Ok(Some(database)) => database,
                _ => Database::open(&args.target.repo).map_err(Failure::runtime)?,
            };
            if database.candidate(id).map_err(Failure::runtime)?.is_none() {
                return Err(Failure::invalid_usage(format!(
                    "no candidate `{id}` in this repository"
                )));
            }
            let path = path_text(database.path());
            let projection = SurfaceProjection::load(&database, id).map_err(Failure::runtime)?;
            Some((path, projection))
        }
        None => None,
    };
    // The edge set is the projection of the persisted graph of the inventory's commit, read
    // through a read-only connection: a report never builds a graph of its own and never
    // changes the store it reads (D9's rule, applied to the graph read too).
    let rows = reviewgraph_storage::stored_graph(&args.target.repo, &inventory.commit)
        .map_err(Failure::runtime)?
        .map(|stored| surface_edges::Rows {
            commit: stored.commit,
            definitions: stored
                .definitions
                .into_iter()
                .map(|definition| surface_edges::Definition {
                    path: definition.path,
                    name: definition.name,
                    kind: definition.kind,
                    line: definition.line,
                    span_start: definition.span_start,
                    span_end: definition.span_end,
                })
                .collect(),
            calls: stored
                .calls
                .into_iter()
                .map(|call| surface_edges::Call {
                    caller_path: call.caller_path,
                    caller_name: call.caller_name,
                    caller_line: call.caller_line,
                    callee_path: call.callee_path,
                    callee_name: call.callee_name,
                    confidence: call.confidence,
                })
                .collect(),
            unresolved: stored
                .unresolved
                .into_iter()
                .map(|site| surface_edges::CallSite {
                    path: site.path,
                    name: site.name,
                    line: site.line,
                })
                .collect(),
            truncated: stored.truncated,
        });
    let mut graph = surface_edges::project(&args.target.repo, &inventory, rows, args.depth)
        .map_err(surface_failure)?;
    let mut totals = surface::Totals::default();
    let mut attached: BTreeSet<String> = BTreeSet::new();
    let mut lanes = Vec::with_capacity(inventory.lanes.len());
    for lane in &inventory.lanes {
        let mut units = Vec::with_capacity(lane.units.len());
        for unit in &lane.units {
            let mut counts = surface::UnitCounts::default();
            let mut rows = Vec::with_capacity(unit.checks.len());
            for check in &unit.checks {
                let row = match &projection {
                    Some((_, projection)) => projection.row(
                        &inventory.commit,
                        check,
                        &unit.path,
                        unit.symbol.as_deref(),
                        &unit.evidence,
                        &unit.path_kinds,
                    ),
                    None => SurfaceRow {
                        check: (*check).to_owned(),
                        lens_version: reviewgraph_core::catalog::get(check)
                            .map(reviewgraph_core::catalog::CheckRecord::version)
                            .unwrap_or_default(),
                        outcome: None,
                        state: reviewgraph_storage::CoverageState::Unreviewed,
                        staleness: None,
                        reason: None,
                        missing: None,
                        judged_commit: None,
                        recorded_commit: None,
                        covers: false,
                        note: Some(
                            "no candidate was named, so nothing is projected onto this \
                             inventory and nothing was assessed"
                                .to_owned(),
                        ),
                        provenance: reviewgraph_storage::PROVENANCE_NATIVE,
                        scan: None,
                    },
                };
                let label = row.label();
                match label {
                    surface::RowLabel::Verified => counts.verified_checks += 1,
                    surface::RowLabel::Failed => counts.failed_checks += 1,
                    surface::RowLabel::Stale => counts.stale_checks += 1,
                    surface::RowLabel::Unverified => {
                        counts.unverified_checks += 1;
                        // A current inconclusive judgement is a gap in the label and an
                        // evaluation all the same: it counts as evaluated, never as clean.
                        if row.is_inconclusive_current() {
                            counts.inconclusive_checks += 1;
                        }
                    }
                    surface::RowLabel::NotApplicable => counts.excluded_checks += 1,
                }
                rows.push(SurfaceRowReport {
                    provenance: row.provenance,
                    scan: row.scan,
                    check: row.check,
                    lens_version: row.lens_version,
                    evidence: unit.evidence.clone(),
                    outcome: row.outcome.map(|outcome| outcome.as_str()),
                    state: row.state.name(),
                    label: label.name(),
                    stale_reason: row.staleness.as_ref().map(Staleness::message),
                    reason: row.reason,
                    missing: row.missing,
                    judged_commit: row.judged_commit,
                    recorded_commit: row.recorded_commit,
                    note: row.note,
                });
            }
            let mut findings = Vec::new();
            if let Some((_, projection)) = &projection {
                for finding in projection.attached(
                    &inventory.commit,
                    &unit.path,
                    unit.line_start.unwrap_or(0),
                    unit.line_end.unwrap_or(0),
                    unit.symbol.as_deref(),
                ) {
                    attached.insert(finding.id.clone());
                    if finding.state == "open" {
                        counts.findings += 1;
                    }
                    if finding.state != "resolved" && finding.state != "obsolete" {
                        counts.unresolved_findings += 1;
                    }
                    if matches!(
                        finding.verification_status,
                        VerificationStatus::StaticVerified | VerificationStatus::RuntimeConfirmed
                    ) {
                        counts.published_findings += 1;
                    }
                    findings.push(SurfaceFindingReport::from(finding));
                }
            }
            totals.add(&counts);
            units.push(SurfaceUnitReport {
                lane: unit.lane.name(),
                kind: unit.kind.name(),
                family: unit.family,
                subsystem: unit.subsystem.clone(),
                path: unit.path.clone(),
                line_start: unit.line_start,
                line_end: unit.line_end,
                shape: unit.shape.clone(),
                symbol: unit.symbol.clone(),
                rule: unit.rule,
                check: unit.check,
                checks: unit.checks.clone(),
                path_kinds: unit.path_kinds.clone(),
                provenance: unit.provenance.name(),
                evidence: unit.evidence.clone(),
                coverage: SurfaceUnitCoverageReport {
                    label: counts.label().name(),
                    open_findings: counts.findings,
                    unresolved_findings: counts.unresolved_findings,
                    failed_checks: counts.failed_checks,
                    stale_checks: counts.stale_checks,
                    unverified_checks: counts.unverified_checks,
                    inconclusive_checks: counts.inconclusive_checks,
                    verified_checks: counts.verified_checks,
                    excluded_checks: counts.excluded_checks,
                    rows,
                    findings,
                },
            });
        }
        lanes.push(SurfaceLaneReport {
            lane: lane.lane.name(),
            units,
            reason: lane.reason.clone(),
        });
    }
    // The attached count and the unattached list are the two halves of one population — the
    // candidate's findings — so both count findings of any state. `attached_open` stays separate
    // because a unit's own count is of its open findings.
    totals.attached_findings = attached.len();
    // The two edge kinds the report adds from the rows the inventory already projects: a unit
    // is a review unit for a check the store judged of **this** tree, and a finding that attached
    // to it is an edge from the node it sits on. Without a stored graph there are no nodes, so no
    // edge is added; without a candidate there are no rows, so nothing is counted either.
    let mut seen: BTreeSet<(surface_edges::EdgeKind, String, String)> = graph
        .edges
        .iter()
        .map(|edge| (edge.kind, edge.from.clone(), edge.to.clone()))
        .collect();
    // Every `checked_by` decision lands in exactly one of these fields, and the unknowns below are
    // minted from the same numbers: a count and the reason it states cannot drift apart.
    let mut checked = SurfaceCheckedByReport::default();
    let mut recorded_at: BTreeSet<String> = BTreeSet::new();
    for lane in &lanes {
        for unit in &lane.units {
            let place = match unit.line_start {
                Some(line) => format!("{}:{line}", unit.path),
                None => unit.path.clone(),
            };
            for row in &unit.coverage.rows {
                // A `not_applicable` row is excluded scope, not a gap: the row carries its
                // rationale and no edge is due.
                if row.label == "not_applicable" {
                    continue;
                }
                // No judgement of this check exists at all for the candidate: this is the only
                // category whose row says "nothing was assessed", and it is counted as such.
                let Some(recorded) = row.recorded_commit.as_deref() else {
                    checked.pairs.unrecorded += 1;
                    continue;
                };
                // A judgement of another tree says nothing about this one, so it draws no edge:
                // its row is the store's account of a judgement made of a different commit.
                if !same_commit(recorded, &inventory.commit) {
                    checked.pairs.other_tree += 1;
                    recorded_at.insert(recorded.to_owned());
                    continue;
                }
                // A judgement of this commit whose recorded scope does not include this unit.
                if row.judged_commit.is_none() {
                    checked.pairs.unscoped += 1;
                    continue;
                }
                let Some(node) = graph.node_of(&unit.evidence).map(str::to_owned) else {
                    // The unit sits on no stored definition, so there is no node to start an
                    // edge at; the graph already reports that as `no_stored_definition`.
                    checked.pairs.unplaced += 1;
                    continue;
                };
                let target = format!("check:{}", row.check);
                // The pair is drawn whether or not it needs a new edge: two units of one node
                // reviewed by one check share an edge, and counting only the edges would drop the
                // second pair from the accounting.
                checked.pairs.drawn += 1;
                if !seen.insert((
                    surface_edges::EdgeKind::CheckedBy,
                    node.clone(),
                    target.clone(),
                )) {
                    continue;
                }
                checked.edges += 1;
                graph.edges.push(surface_edges::Edge {
                    kind: surface_edges::EdgeKind::CheckedBy,
                    from: node.clone(),
                    to: target,
                    derivation: surface_edges::Derivation::Exact,
                    basis: None,
                    // The state is the store's: `current` is a judgement of this tree that still
                    // holds, `stale` one of this tree that was invalidated. Both are judgements
                    // of this commit; neither is a pass.
                    evidence: format!(
                        "the unit at {place} is a review unit for `{}`, and the store holds a judgement of this commit, which it reports as {}",
                        row.check, row.state
                    ),
                });
            }
            let Some(node) = graph.node_of(&unit.evidence).map(str::to_owned) else {
                continue;
            };
            for finding in &unit.coverage.findings {
                let target = format!("finding:{}", finding.key);
                if !seen.insert((
                    surface_edges::EdgeKind::HasFinding,
                    node.clone(),
                    target.clone(),
                )) {
                    continue;
                }
                graph.edges.push(surface_edges::Edge {
                    kind: surface_edges::EdgeKind::HasFinding,
                    from: node.clone(),
                    to: target,
                    derivation: surface_edges::Derivation::Exact,
                    basis: None,
                    evidence: format!("{} ({})", finding.title, finding.state),
                });
            }
        }
    }
    graph.edges.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then(left.from.cmp(&right.from))
            .then(left.to.cmp(&right.to))
    });
    if checked.pairs.unrecorded > 0 {
        graph.unknowns.push(surface_edges::GraphUnknown {
            kind: CHECKED_BY_UNRECORDED,
            node: None,
            path: None,
            line: None,
            name: None,
            note: format!(
                "{} (unit, check) pair(s) are review units the applicability derivation names \
                 and the store holds no judgement of those checks for this candidate: nothing \
                 was recorded for them, so no `checked_by` edge is drawn and nothing here says \
                 the checks passed",
                checked.pairs.unrecorded
            ),
        });
    }
    if checked.pairs.other_tree > 0 {
        graph.unknowns.push(surface_edges::GraphUnknown {
            kind: CHECKED_BY_OTHER_TREE,
            node: None,
            path: None,
            line: None,
            name: None,
            note: format!(
                "{} (unit, check) pair(s) hold a judgement recorded at {}, not at this \
                 inventory's commit {}: no `checked_by` edge is drawn, because a judgement of \
                 another tree says nothing about this one",
                checked.pairs.other_tree,
                recorded_at.iter().cloned().collect::<Vec<_>>().join(", "),
                inventory.commit
            ),
        });
    }
    if checked.pairs.unscoped > 0 {
        graph.unknowns.push(surface_edges::GraphUnknown {
            kind: CHECKED_BY_UNSCOPED,
            node: None,
            path: None,
            line: None,
            name: None,
            note: format!(
                "{} (unit, check) pair(s) hold a judgement of this commit whose recorded scope \
                 does not include the unit: no `checked_by` edge is drawn, and each row names \
                 the scopes the judgement did record",
                checked.pairs.unscoped
            ),
        });
    }
    graph.unknowns.sort();
    graph.unknowns.dedup();
    let mut unattached = Vec::new();
    if let Some((_, projection)) = &projection {
        for finding in projection.findings() {
            if !attached.contains(&finding.id) {
                unattached.push(SurfaceFindingReport::from(finding));
            }
        }
    }
    let (database, coverage) = match &projection {
        Some((path, projection)) => (
            Some(path.clone()),
            SurfaceCoverageReport {
                candidate_id: Some(projection.candidate_id().to_owned()),
                candidate_head: Some(projection.head().to_owned()),
                candidate_base: Some(projection.base().to_owned()),
                at_ref: projection.head() == inventory.commit,
                discovered_units: totals.discovered_units,
                denominator_units: totals.denominator_units,
                excluded_units: totals.excluded_units,
                evaluated_units: totals.evaluated_units,
                clean_current_units: totals.clean_units,
                applicable_rows: totals.applicable_rows,
                excluded_rows: totals.excluded_rows,
                verified_rows: totals.verified_rows,
                failed_rows: totals.failed_rows,
                stale_rows: totals.stale_rows,
                unverified_rows: totals.unverified_rows,
                inconclusive_rows: totals.inconclusive_rows,
                attached_findings: totals.attached_findings,
                unattached_findings: unattached.len(),
                unattached,
            },
        ),
        None => (
            None,
            SurfaceCoverageReport {
                candidate_id: None,
                candidate_head: None,
                candidate_base: None,
                at_ref: false,
                discovered_units: totals.discovered_units,
                denominator_units: totals.denominator_units,
                excluded_units: totals.excluded_units,
                evaluated_units: 0,
                clean_current_units: 0,
                applicable_rows: totals.applicable_rows,
                excluded_rows: totals.excluded_rows,
                verified_rows: 0,
                failed_rows: 0,
                stale_rows: 0,
                unverified_rows: totals.unverified_rows,
                inconclusive_rows: 0,
                attached_findings: 0,
                unattached_findings: 0,
                unattached,
            },
        ),
    };
    let graph = SurfaceGraphReport {
        commit: graph.commit.clone(),
        revision: graph.revision,
        stored: graph.stored,
        truncated: graph.truncated.clone(),
        nodes: graph.nodes.len(),
        sources: surface_edges::EdgeKind::ALL
            .iter()
            .map(|kind| SurfaceEdgeSourceReport {
                edge: kind.name(),
                source: kind.source(),
                derivation: if kind.inferred() {
                    surface_edges::Derivation::Inferred.name()
                } else {
                    surface_edges::Derivation::Exact.name()
                },
            })
            .collect(),
        edges: graph
            .edges
            .iter()
            .map(|edge| SurfaceEdgeReport {
                kind: edge.kind.name(),
                from: edge.from.clone(),
                to: edge.to.clone(),
                derivation: edge.derivation.name(),
                exact: edge.derivation == surface_edges::Derivation::Exact,
                source: edge.kind.source(),
                basis: edge.basis.clone(),
                evidence: edge.evidence.clone(),
            })
            .collect(),
        inferred: graph
            .inferred
            .iter()
            .map(|edge| SurfaceEdgeReport {
                kind: edge.kind.name(),
                from: edge.from.clone(),
                to: edge.to.clone(),
                derivation: edge.derivation.name(),
                exact: edge.derivation == surface_edges::Derivation::Exact,
                source: edge.kind.source(),
                basis: edge.basis.clone(),
                evidence: edge.evidence.clone(),
            })
            .collect(),
        not_drawn: graph
            .not_drawn
            .iter()
            .map(|(kind, reason)| SurfaceNotDrawnReport {
                edge: kind.name(),
                reason,
            })
            .collect(),
        components: graph
            .components
            .iter()
            .map(|component| SurfaceComponentReport {
                size: component.size,
                nodes: component.nodes.clone(),
                summary: component.summary.clone(),
            })
            .collect(),
        unknowns: graph
            .unknowns
            .iter()
            .map(SurfaceGraphUnknownReport::from)
            .collect(),
        standing_unknowns: graph
            .standing
            .iter()
            .map(SurfaceGraphUnknownReport::from)
            .collect(),
        bound: SurfaceBoundReport {
            depth: graph.depth,
            nodes: graph.max_nodes,
            traces: graph.max_traces,
            claim: "bounded traversal with cycle detection and summarised strongly connected components: a trace states its bound and its truncation, and the report makes no path enumeration claim",
        },
        starts_truncated: graph.starts_truncated,
        checked_by: checked,
        traversal: SurfaceTraversalReport {
            traces: graph
                .traces
                .iter()
                .map(|trace| SurfaceTraceReport {
                    direction: trace.direction.name(),
                    start: trace.start.clone(),
                    steps: trace
                        .steps
                        .iter()
                        .map(|step| SurfaceStepReport {
                            node: step.node.clone(),
                            distance: step.distance,
                            parent: step.parent.clone(),
                        })
                        .collect(),
                    partial: trace.partial,
                    stopped_at: trace.stopped_at.clone(),
                    dropped: trace.dropped,
                    component: trace.component.clone(),
                })
                .collect(),
        },
    };
    Ok(SurfaceReport {
        repository: path_text(&args.target.repo),
        database,
        reference: inventory.reference,
        commit: inventory.commit,
        scope: inventory.scope,
        provenance: inventory.provenance.name(),
        provenance_reason: inventory.provenance_reason,
        limits: inventory.limits,
        lanes,
        unknowns: inventory
            .unknowns
            .into_iter()
            .map(|unknown| SurfaceUnknownReport {
                kind: unknown.kind,
                path: unknown.path,
                language: unknown.language,
                reason: unknown.reason,
            })
            .collect(),
        graph,
        coverage,
    })
}

impl From<&surface_edges::GraphUnknown> for SurfaceGraphUnknownReport {
    fn from(unknown: &surface_edges::GraphUnknown) -> Self {
        Self {
            kind: unknown.kind,
            node: unknown.node.clone(),
            path: unknown.path.clone(),
            line: unknown.line,
            name: unknown.name.clone(),
            note: unknown.note.clone(),
        }
    }
}

impl From<&Finding> for SurfaceFindingReport {
    fn from(finding: &Finding) -> Self {
        Self {
            key: finding.deduplication_key.clone(),
            title: finding.title.clone(),
            state: finding.state.clone(),
            verification_status: finding.verification_status.as_str(),
            revision: finding.revision,
        }
    }
}

/// Classify an inventory refusal: a reference that does not resolve is a caller mistake, and
/// a Git failure is this build's runtime failure.
/// The statement every scan report carries about its semantic half.
const SCAN_SEMANTIC_NOT_ATTEMPTED: &str = "no worker is launched by this build, so no semantic \
task has run: the plan is recorded, `scan task` and `scan unit` are where a fleet reports progress \
and judgements, and nothing here claims the scan attempted them (S14, S15)";

/// Pin one committed tree, plan it, and record the run.
///
/// The ref falls back to `reviewgraph.scan.base` and to nothing else: a scan that defaulted to
/// `HEAD` would make "scan this repository" mean "scan whatever is checked out", which is exactly
/// what the pin exists to prevent. A delta scan names the baseline it measures against, and its
/// plan is built from what changed since that baseline plus what the baseline left unjudged or
/// whose check definition moved.
fn scan_start(args: &ScanStartArgs) -> Result<ScanReport, Failure> {
    let lens = reviewgraph_core::scan::validate_lens(&args.lens).map_err(scan_core_failure)?;
    let concurrency = reviewgraph_core::scan::validate_concurrency(args.concurrency)
        .map_err(scan_core_failure)?;
    let mode = args.mode.as_str();
    if !["full", "delta"].contains(&mode) {
        return Err(Failure::invalid_usage(format!(
            "`--mode {mode}` is not a scan mode: a scan is `full` or `delta`"
        )));
    }
    if args.max_tokens <= 0 {
        return Err(Failure::invalid_usage(
            "a scan declares an explicit token budget above zero with `--max-tokens <N>`"
                .to_owned(),
        ));
    }
    if let Some(scope) = &args.scope
        && !reviewgraph_core::reconcile::plain_path(scope)
    {
        return Err(Failure::invalid_usage(format!(
            "`--scope {scope}` is not a plain repository-relative path"
        )));
    }
    let reference = match &args.reference {
        Some(reference) => reference.clone(),
        None => reviewgraph_storage::scan_base(&args.target.repo)
            .map_err(Failure::runtime)?
            .ok_or_else(|| {
                Failure::invalid_usage(
                    "no scan base is configured: set `git config reviewgraph.scan.base <rev>` or \
                     pass `--ref <REV>`; a scan never falls back to HEAD, because that would make \
                     it mean whatever is checked out"
                        .to_owned(),
                )
            })?,
    };
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let baseline =
        match (mode, &args.baseline) {
            ("delta", None) => {
                return Err(Failure::invalid_usage(
                "a delta scan names the baseline it measures against with `--baseline <SCAN>`; \
                 a full scan is where a baseline starts"
                    .to_owned(),
            ));
            }
            ("delta", Some(id)) => Some(database.scan(id).map_err(Failure::runtime)?.ok_or_else(
                || Failure::invalid_usage(format!("no scan `{id}` in this repository")),
            )?),
            (_, Some(_)) => {
                return Err(Failure::invalid_usage(
                    "`--baseline` belongs to `--mode delta`: a full scan is its own baseline"
                        .to_owned(),
                ));
            }
            _ => None,
        };
    let commit = reviewgraph_core::resolve_commit(&args.target.repo, &reference)
        .map_err(scan_core_failure)?;
    let tree =
        reviewgraph_core::commit_tree(&args.target.repo, &commit).map_err(scan_core_failure)?;
    let include = match &baseline {
        Some(baseline) => Some(delta_paths(
            &args.target.repo,
            &database,
            baseline,
            &commit,
        )?),
        None => None,
    };
    let plan = reviewgraph_core::scan::plan(
        &args.target.repo,
        &commit,
        lens,
        args.scope.as_deref(),
        include.as_ref(),
    )
    .map_err(scan_core_failure)?;
    let new = NewScan {
        reference,
        commit: plan.commit.clone(),
        tree,
        lens: lens.to_owned(),
        lens_version: plan.lens_version.clone(),
        rules_version: plan.rules_version.clone(),
        catalog_version: i64::from(plan.catalog_version),
        scope: args.scope.clone(),
        mode: mode.to_owned(),
        baseline_scan_id: baseline.as_ref().map(|baseline| baseline.id.clone()),
        budget_tokens: args.max_tokens,
        budget_seconds: args.max_seconds,
        concurrency: concurrency as i64,
        // This build launches no worker, so a new run is recorded and unstarted rather than
        // claiming to be running.
        stop_reason: Some(SCAN_SEMANTIC_NOT_ATTEMPTED.to_owned()),
        inventory_provenance: plan.inventory_provenance.to_owned(),
        inventory_unknowns: plan.unknowns as i64,
        inventory_reason: plan.inventory_reason.clone(),
        inventory_truncated: plan.inventory_truncated,
        inventory_limit: plan.inventory_limit.map(|limit| limit as i64),
        tasks: plan
            .tasks
            .iter()
            .map(|task| (task.partition.clone(), task.kind.to_owned()))
            .collect(),
        units: plan
            .units
            .iter()
            .map(|unit| NewScanUnit {
                path: unit.path.clone(),
                name: unit.name.clone(),
                check: unit.check.to_owned(),
                evidence: unit.evidence.clone(),
                ..NewScanUnit::default()
            })
            .collect(),
    };
    let (scan, duplicate) = database.create_scan(&new).map_err(scan_storage_failure)?;
    let view = database
        .scan_view(&scan.id)
        .map_err(Failure::runtime)?
        .ok_or_else(|| Failure::runtime(format!("no scan `{}` in this repository", scan.id)))?;
    scan_report(&database, &view, duplicate)
}

/// Every path a delta scan of `baseline`'s commit up to `commit` must plan.
///
/// Three sources, and each is a reason a unit is not settled: a path the change touched (both its
/// head and its previous spelling, because a move changes both), a path an affected symbol sits
/// on, and a path the baseline itself left unjudged or judged under a check version that has
/// moved. Paths the pin does not carry are dropped: a deleted file holds no unit to plan.
fn delta_paths(
    repo: &Path,
    database: &Database,
    baseline: &reviewgraph_storage::Scan,
    commit: &str,
) -> Result<BTreeSet<String>, Failure> {
    let mut paths: BTreeSet<String> = BTreeSet::new();
    let delta = reviewgraph_core::read_commit_delta(repo, &baseline.commit, commit)
        .map_err(scan_core_failure)?;
    for file in delta.files() {
        paths.insert(file.path().to_owned());
        if let Some(previous) = file.previous_path() {
            paths.insert(previous.to_owned());
        }
    }
    for symbol in reviewgraph_core::reconcile::affected_symbols(repo, &baseline.commit, commit)
        .map_err(scan_core_failure)?
    {
        if let Some((path, _)) = symbol.split_once('#') {
            paths.insert(path.to_owned());
        }
    }
    for path in database
        .scan_paths_to_rejudge(&baseline.id)
        .map_err(Failure::runtime)?
    {
        paths.insert(path);
    }
    let mut carried = BTreeSet::new();
    for path in paths {
        let present = reviewgraph_core::reconcile::commit_has_path(repo, commit, &path)
            .map_err(scan_core_failure)?;
        if present {
            carried.insert(path);
        }
    }
    Ok(carried)
}

fn scan_status(target: &JobTargetArgs, id: &str) -> Result<ScanReport, Failure> {
    worker_run::require_store(&target.repo).map_err(Failure::runtime)?;
    let database = Database::open(&target.repo).map_err(Failure::runtime)?;
    let view = database
        .scan_view(id)
        .map_err(Failure::runtime)?
        .ok_or_else(|| Failure::invalid_usage(format!("no scan `{id}` in this repository")))?;
    scan_report(&database, &view, false)
}

fn scan_task(args: &ScanTaskArgs) -> Result<ScanReport, Failure> {
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let view = database
        .scan_task(
            &args.scan,
            &args.task,
            &args.state,
            args.reason.as_deref(),
            args.tokens,
        )
        .map_err(scan_storage_failure)?;
    scan_report(&database, &view, false)
}

fn scan_unit(args: &ScanUnitArgs) -> Result<ScanReport, Failure> {
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    if !reviewgraph_core::catalog::Outcome::names().any(|name| name == args.outcome) {
        return Err(Failure::invalid_usage(format!(
            "`--outcome {}` is not one of: {}",
            args.outcome,
            reviewgraph_core::catalog::Outcome::names()
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    // The plan owns the evidence fingerprint, so the fleet names a unit and the engine resolves
    // which planned row it is: a worker cannot invent a unit the plan did not select.
    let view = database
        .scan_view(&args.scan)
        .map_err(Failure::runtime)?
        .ok_or_else(|| {
            Failure::invalid_usage(format!("no scan `{}` in this repository", args.scan))
        })?;
    let mut matches: Vec<&reviewgraph_storage::ScanUnit> = view
        .units
        .iter()
        .filter(|unit| {
            unit.path == args.path
                && unit.name.as_deref() == args.name.as_deref()
                && unit.check == args.check
                && args
                    .fingerprint
                    .as_deref()
                    .is_none_or(|fingerprint| unit.evidence == fingerprint)
        })
        .collect();
    matches.sort_by(|left, right| left.evidence.cmp(&right.evidence));
    let planned = match matches.as_slice() {
        [unit] => *unit,
        [] => {
            return Err(Failure::invalid_usage(match &args.fingerprint {
                Some(fingerprint) => format!(
                    "the scan's plan selected no unit for `{}` with check `{}` and evidence \
                     `{fingerprint}`",
                    args.path, args.check
                ),
                None => format!(
                    "the scan's plan selected no unit for `{}` with check `{}`",
                    args.path, args.check
                ),
            }));
        }
        several => {
            return Err(Failure::invalid_usage(format!(
                "the plan holds {} units for `{}` with check `{}`; pass `--fingerprint` with one \
                 of them: {}",
                several.len(),
                args.path,
                args.check,
                several
                    .iter()
                    .map(|unit| unit.evidence.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    };
    let unit = NewScanUnit {
        path: args.path.clone(),
        name: args.name.clone(),
        check: args.check.clone(),
        evidence: planned.evidence.clone(),
        outcome: Some(args.outcome.clone()),
        reason: args.reason.clone(),
        missing: args.missing.clone(),
        evidence_ids: args.evidence.clone(),
    };
    database
        .record_scan_unit(&args.scan, &unit)
        .map_err(scan_storage_failure)?;
    let view = database
        .scan_view(&args.scan)
        .map_err(Failure::runtime)?
        .ok_or_else(|| {
            Failure::invalid_usage(format!("no scan `{}` in this repository", args.scan))
        })?;
    scan_report(&database, &view, false)
}

fn scan_resume(args: &ScanResumeArgs) -> Result<ScanReport, Failure> {
    if args.max_tokens.is_none() && args.max_seconds.is_none() {
        return Err(Failure::invalid_usage(
            "a resume states the budget it widens: pass `--max-tokens <N>` or `--max-seconds <N>`"
                .to_owned(),
        ));
    }
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    database
        .widen_scan_budget(&args.scan, args.max_tokens, args.max_seconds)
        .map_err(scan_storage_failure)?;
    let view = database
        .scan_view(&args.scan)
        .map_err(Failure::runtime)?
        .ok_or_else(|| {
            Failure::invalid_usage(format!("no scan `{}` in this repository", args.scan))
        })?;
    scan_report(&database, &view, false)
}

fn scan_cancel(args: &ScanCancelArgs) -> Result<ScanReport, Failure> {
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    database
        .cancel_scan(&args.scan, &args.reason)
        .map_err(scan_storage_failure)?;
    let view = database
        .scan_view(&args.scan)
        .map_err(Failure::runtime)?
        .ok_or_else(|| {
            Failure::invalid_usage(format!("no scan `{}` in this repository", args.scan))
        })?;
    scan_report(&database, &view, false)
}

/// The promotion report: one decision, recorded either way.
#[derive(Debug, Serialize)]
struct ScanPromoteReport {
    repository: String,
    database: String,
    scan: String,
    candidate: String,
    generation: i64,
    validated_commit: String,
    outcome: String,
    reason: Option<String>,
    units: usize,
}

fn scan_promote(args: &ScanPromoteArgs) -> Result<ScanPromoteReport, Failure> {
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let promotion = database
        .promote_scan(&args.scan, &args.candidate)
        .map_err(scan_storage_failure)?;
    Ok(ScanPromoteReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        scan: promotion.scan_id,
        candidate: promotion.candidate_id,
        generation: promotion.generation,
        validated_commit: promotion.validated_commit,
        outcome: promotion.outcome,
        reason: promotion.reason,
        units: promotion.units,
    })
}

/// The distinct paths a scan's plan reads, in path order.
fn plan_paths(view: &ScanView) -> Vec<String> {
    let mut paths: Vec<String> = view.units.iter().map(|unit| unit.path.clone()).collect();
    paths.sort();
    paths.dedup();
    paths
}

/// Why one task is not completed; absent only when it is.
fn task_incomplete_reason(task: &ScanTask) -> Option<String> {
    match task.state.as_str() {
        "finished" => None,
        "failed" => Some(
            task.failure_reason
                .clone()
                .unwrap_or_else(|| "the task failed without a reason".to_owned()),
        ),
        "stopped" => Some(
            task.failure_reason
                .clone()
                .unwrap_or_else(|| "the task was stopped".to_owned()),
        ),
        "claimed" => Some("the task is still claimed by a worker".to_owned()),
        _ => Some("the task never started".to_owned()),
    }
}

/// Why the report says findings are not attempted, in the report's own words.
const SCAN_FINDINGS_NOT_ATTEMPTED: &str = "no hunter is launched by this build, and a finding \
requires a candidate: a scan has none, so this report states not_attempted rather than an empty \
list, which would read as none found";

/// Why the map's standing unknowns are not part of a scan's report.
const SCAN_MAP_UNKNOWNS_NOT_CARRIED: &str = "the map's standing unknowns belong to the inventory \
at a commit and are read by `surface --ref`, which re-reads the tree; a scan does not carry them, \
so this report names none rather than zero";

/// Whether one scan is complete, and why not when it is not: the one derivation.
///
/// Completion never reads a task's terminal state as a judgement: a `finished` task says a worker
/// submitted something (S17's sentence), so a scan is complete only when every planned unit has a
/// judgement, no task failed, nothing is still planned or claimed, and neither the budget nor a
/// cancellation stopped it.
fn scan_completeness(scan: &Scan, view: &ScanView) -> (bool, Option<String>) {
    let planned_tasks = view
        .tasks
        .iter()
        .filter(|task| task.state == "planned")
        .count();
    let claimed = view
        .tasks
        .iter()
        .filter(|task| task.state == "claimed")
        .count();
    let failed = view
        .tasks
        .iter()
        .filter(|task| task.state == "failed")
        .count();
    let units = &view.units;
    let judged = units.iter().filter(|unit| unit.outcome.is_some()).count();
    let incomplete = units.len().saturating_sub(judged);
    let mut causes: Vec<String> = Vec::new();
    if units.is_empty() {
        causes.push("the plan selected no unit, so this scan had nothing to judge".to_owned());
    }
    if failed > 0 {
        causes.push(format!(
            "{failed} task(s) failed, and a failed task is not a judged unit"
        ));
    }
    if incomplete > 0 {
        causes.push(format!(
            "{incomplete} of {} planned unit(s) were never judged, so finishing every started \
             task did not complete this scan's own plan",
            units.len()
        ));
    }
    if planned_tasks > 0 {
        causes.push(format!("{planned_tasks} planned task(s) were not started"));
    }
    if claimed > 0 {
        causes.push(format!("{claimed} task(s) are still claimed"));
    }
    if scan.state == "exhausted" {
        // Stated once, from the report's own numbers: the budget, and both kinds of remaining work.
        causes.push(format!(
            "reported usage reached the declared budget of {} tokens with work remaining: \
             {planned_tasks} planned task(s) and {incomplete} unjudged unit(s)",
            scan.budget_tokens
        ));
    }
    if scan.state == "cancelled" {
        causes.push("the scan was cancelled".to_owned());
    }
    let complete = causes.is_empty() && !units.is_empty();
    (complete, (!complete).then(|| causes.join("; ")))
}

/// Coverage at the pin: one partition of the planned units, and of the evaluated ones.
///
/// A unit judged under a check definition that has since moved is `stale` whatever its outcome, so
/// the four fields partition the plan exactly; the evaluated three then partition `evaluated`.
/// Whether a judged unit is **current**: it was judged under the check definition installed now.
///
/// One predicate for every place a judgement's currency is reported: coverage counts a unit under
/// this rule, the exclusion and inconclusive lists are filtered by it, and the unit row's own
/// `stale` statement is its negation. A stale judgement is neither an exclusion nor an inconclusive
/// current judgement — it is stale, and the row that holds it says so.
fn unit_current(unit: &reviewgraph_storage::ScanUnit) -> bool {
    reviewgraph_core::catalog::get(&unit.check)
        .map(reviewgraph_core::catalog::CheckRecord::version)
        .as_deref()
        == Some(unit.check_version.as_str())
}

fn scan_coverage(view: &ScanView) -> ScanCoverageReport {
    let mut coverage = ScanCoverageReport {
        planned: view.units.len(),
        denominator: 0,
        unjudged: 0,
        stale: 0,
        excluded: 0,
        evaluated: 0,
        clean: 0,
        failed: 0,
        inconclusive: 0,
    };
    for unit in &view.units {
        let Some(outcome) = unit.outcome.as_deref() else {
            coverage.unjudged += 1;
            continue;
        };
        if !unit_current(unit) {
            coverage.stale += 1;
            continue;
        }
        match outcome {
            "not_applicable" => coverage.excluded += 1,
            "failed" => {
                coverage.evaluated += 1;
                coverage.failed += 1;
            }
            "inconclusive" => {
                coverage.evaluated += 1;
                coverage.inconclusive += 1;
            }
            _ => {
                coverage.evaluated += 1;
                coverage.clean += 1;
            }
        }
    }
    coverage.denominator = coverage.planned - coverage.excluded;
    coverage
}

/// What a scan's plan covers, as the one value its sentence is written from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoverKind {
    /// A delta: the paths that changed or were left unsettled since its baseline.
    Delta,
    /// A full pass limited to one scope.
    Scope,
    /// A full pass over the repository.
    WholeTree,
}

/// What the read itself established, when it stopped before the tree was exhausted.
///
/// `unknowns` is the number of committed paths the read could not establish — the same rows the
/// command below lists, of every kind: unread at the bound, in a language this build does not read,
/// or unreadable.
#[derive(Debug, Clone, Copy)]
struct Truncation {
    limit: Option<i64>,
    unknowns: i64,
}

/// The one predicate the report's coverage claim is made from.
///
/// A scan's plan is the whole tree's only when the pass was full, unscoped **and** the read it
/// planned from was not bounded. A truncated scan's plan is what that read reached, so the same
/// value that withholds "the whole tree" also supplies the bound it stopped at, the number of
/// committed paths the read could not establish and the scope the command that lists them reads:
/// one decision, whose number and whose pointer are about one set, instead of two tests that can
/// disagree inside one report.
struct Covering<'a> {
    kind: CoverKind,
    /// The scope the plan was limited to, which the sentence and the pointer both read.
    scope: Option<&'a str>,
    truncation: Option<Truncation>,
}

impl Covering<'_> {
    /// Whether this scan's plan may be called the whole tree's.
    fn is_whole_tree(&self) -> bool {
        matches!(self.kind, CoverKind::WholeTree) && self.truncation.is_none()
    }

    /// The command that lists exactly the paths [`Self::truncation_clause`] counts.
    ///
    /// It reads the scope this scan planned under, so the list it prints is the set the number
    /// describes: an unscoped pointer beside a scoped count would show a reader other paths than
    /// the ones the sentence just counted.
    fn unestablished_command(&self, commit: &str) -> String {
        match self.scope {
            Some(scope) => format!("surface --ref {commit} --scope {scope}"),
            None => format!("surface --ref {commit}"),
        }
    }

    /// The clause that states the bound the read stopped at, when it stopped.
    fn truncation_clause(&self, commit: &str) -> String {
        match self.truncation {
            Some(Truncation { limit, unknowns }) => {
                let command = self.unestablished_command(commit);
                format!(
                    ", and the read itself stopped at the inventory's bound of {} committed \
                     source files, leaving {unknowns} committed path(s) it could not establish — \
                     unread at that bound, in a language this build does not read, or unreadable; \
                     those paths are named by `{command}`",
                    limit
                        .map(|limit| limit.to_string())
                        .unwrap_or_else(|| "an unrecorded".to_owned())
                )
            }
            None => String::new(),
        }
    }
}

/// What this scan's plan covers, decided once from the stored row.
fn covering(scan: &Scan) -> Covering<'_> {
    let kind = match (scan.mode.as_str(), scan.scope.as_deref()) {
        ("delta", _) => CoverKind::Delta,
        (_, Some(_)) => CoverKind::Scope,
        _ => CoverKind::WholeTree,
    };
    Covering {
        kind,
        scope: scan.scope.as_deref(),
        truncation: scan.inventory_truncated.then_some(Truncation {
            limit: scan.inventory_limit,
            unknowns: scan.inventory_unknowns,
        }),
    }
}

/// The sentence that says what this scan's counts describe.
fn scan_scope_statement(scan: &Scan, paths: usize, baseline: Option<&Scan>) -> String {
    let covering = covering(scan);
    let clause = covering.truncation_clause(&scan.commit);
    match covering.kind {
        CoverKind::Delta => format!(
            "this scan is a delta against the scan `{}` at {}: its {paths} planned path(s) are the \
             ones that changed or were left unsettled since that baseline, so its counts describe \
             the delta, not the whole tree{clause}",
            scan.baseline_scan_id.as_deref().unwrap_or("unknown"),
            baseline
                .map(|scan| scan.commit.as_str())
                .unwrap_or("an unknown commit"),
        ),
        CoverKind::Scope => format!(
            "this scan is a full pass limited to `{}` at {}: its {paths} planned path(s) are that \
             scope's, so its counts describe the scope, not the whole tree{clause}",
            covering.scope.unwrap_or_default(),
            scan.commit
        ),
        CoverKind::WholeTree if covering.is_whole_tree() => format!(
            "this scan is a full pass over every in-scope unit of the repository at {}: its {paths} \
             planned path(s) are the whole tree's",
            scan.commit
        ),
        CoverKind::WholeTree => format!(
            "this scan is a full pass whose plan is what the inventory read, not the whole tree: \
             its {paths} planned path(s) are bounded by that read{clause}"
        ),
    }
}

/// One scan's report: the pin, the plan, S18's counts, and nothing a stored row does not say.
///
/// Every number here comes from a stored row or is derived from one in this function or
/// [`scan_completeness`], [`scan_coverage`] and [`scan_scope_statement`]; nobody else recomputes
/// one, so a report cannot drift from the ledger it reports.
fn scan_report(
    database: &Database,
    view: &ScanView,
    duplicate: bool,
) -> Result<ScanReport, Failure> {
    let scan = &view.scan;
    let count = |state: &str| view.tasks.iter().filter(|task| task.state == state).count();
    let units = &view.units;
    let judged = units.iter().filter(|unit| unit.outcome.is_some()).count();
    let outcome_count = |outcome: &str| {
        units
            .iter()
            .filter(|unit| unit.outcome.as_deref() == Some(outcome))
            .count()
    };
    let reported_tokens = view
        .tasks
        .iter()
        .filter_map(|task| task.tokens_used)
        .reduce(|left, right| left + right);
    let planned_tasks = count("planned");
    let claimed = count("claimed");
    let failed = count("failed");
    let (complete, incomplete_reason) = scan_completeness(scan, view);
    let baseline_scan = match &scan.baseline_scan_id {
        Some(id) => database.scan(id).map_err(Failure::runtime)?,
        None => None,
    };
    let baseline = match (&scan.baseline_scan_id, baseline_scan.clone()) {
        (Some(id), Some(baseline)) => {
            let base_view = database
                .scan_view(id)
                .map_err(Failure::runtime)?
                .ok_or_else(|| Failure::runtime(format!("no scan `{id}` in this repository")))?;
            let (base_complete, base_reason) = scan_completeness(&baseline, &base_view);
            Some(ScanBaselineReport {
                scan: baseline.id.clone(),
                commit: baseline.commit.clone(),
                complete: base_complete,
                incomplete_reason: base_reason,
            })
        }
        _ => None,
    };
    let incomplete = units.len().saturating_sub(judged);
    let checkpoint = ScanCheckpointReport {
        not_started: view
            .tasks
            .iter()
            .filter(|task| task.state == "planned")
            .map(|task| task.partition.clone())
            .collect(),
        in_flight: view
            .tasks
            .iter()
            .filter(|task| task.state == "claimed")
            .map(|task| task.partition.clone())
            .collect(),
        unjudged_paths: {
            let mut paths: Vec<String> = units
                .iter()
                .filter(|unit| unit.outcome.is_none())
                .map(|unit| unit.path.clone())
                .collect();
            paths.sort();
            paths.dedup();
            paths
        },
    };
    Ok(ScanReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        scan: scan.id.clone(),
        duplicate,
        reference: scan.reference.clone(),
        commit: scan.commit.clone(),
        tree: scan.tree.clone(),
        lens: scan.lens.clone(),
        lens_version: scan.lens_version.clone(),
        rules_version: scan.rules_version.clone(),
        catalog_version: scan.catalog_version,
        scope: scan.scope.clone(),
        scope_statement: scan_scope_statement(scan, plan_paths(view).len(), baseline_scan.as_ref()),
        mode: scan.mode.clone(),
        baseline,
        budget: ScanBudgetReport {
            tokens: scan.budget_tokens,
            seconds: scan.budget_seconds,
            concurrency: scan.concurrency,
            reported_tokens,
        },
        state: scan.state.clone(),
        stop_reason: scan.stop_reason.clone(),
        semantic_tasks: "not_attempted",
        semantic_reason: SCAN_SEMANTIC_NOT_ATTEMPTED.to_owned(),
        plan: ScanPlanReport {
            units: units.len(),
            tasks: view.tasks.len(),
            subsystems: view
                .tasks
                .iter()
                .map(|task| task.partition.clone())
                .collect(),
            paths: {
                let mut paths: Vec<String> = units.iter().map(|unit| unit.path.clone()).collect();
                paths.sort();
                paths.dedup();
                paths
            },
            inventory_provenance: scan.inventory_provenance.clone(),
        },
        tasks: ScanTasksReport {
            total: view.tasks.len(),
            completed: count("finished"),
            incomplete: view.tasks.len() - count("finished"),
            planned: planned_tasks,
            claimed,
            finished: count("finished"),
            failed,
            stopped: count("stopped"),
            items: view
                .tasks
                .iter()
                .map(|task| ScanTaskItem {
                    id: task.id.clone(),
                    partition: task.partition.clone(),
                    kind: task.kind.clone(),
                    state: task.state.clone(),
                    reason: task.failure_reason.clone(),
                    tokens: task.tokens_used,
                    attempts: task.attempts,
                    incomplete_reason: task_incomplete_reason(task),
                })
                .collect(),
        },
        units: ScanUnitsReport {
            planned: units.len(),
            judged,
            incomplete,
            passed: outcome_count("passed"),
            failed: outcome_count("failed"),
            not_applicable: outcome_count("not_applicable"),
            inconclusive: outcome_count("inconclusive"),
            items: units
                .iter()
                .map(|unit| ScanUnitItem {
                    path: unit.path.clone(),
                    name: unit.name.clone(),
                    check: unit.check.clone(),
                    evidence: unit.evidence.clone(),
                    stale: unit.outcome.is_some() && !unit_current(unit),
                    outcome: unit.outcome.clone(),
                    reason: unit.reason.clone(),
                    missing: unit.missing.clone(),
                    evidence_ids: unit.evidence_ids.clone(),
                })
                .collect(),
        },
        coverage: scan_coverage(view),
        exclusions: units
            .iter()
            .filter(|unit| unit.outcome.as_deref() == Some("not_applicable") && unit_current(unit))
            .map(|unit| ScanExclusionItem {
                path: unit.path.clone(),
                name: unit.name.clone(),
                check: unit.check.clone(),
                evidence: unit.evidence.clone(),
                reason: unit.reason.clone(),
            })
            .collect(),
        unknowns: ScanUnknownsReport {
            inconclusive: units
                .iter()
                .filter(|unit| {
                    unit.outcome.as_deref() == Some("inconclusive") && unit_current(unit)
                })
                .map(|unit| ScanInconclusiveItem {
                    path: unit.path.clone(),
                    name: unit.name.clone(),
                    check: unit.check.clone(),
                    evidence: unit.evidence.clone(),
                    missing: unit.missing.clone(),
                    reason: unit.reason.clone(),
                })
                .collect(),
            failed_tasks: view
                .tasks
                .iter()
                .filter(|task| matches!(task.state.as_str(), "failed" | "stopped"))
                .map(|task| ScanUnknownTaskItem {
                    id: task.id.clone(),
                    partition: task.partition.clone(),
                    kind: task.kind.clone(),
                    state: task.state.clone(),
                    reason: task.failure_reason.clone(),
                })
                .collect(),
            map: "not_carried",
            map_reason: SCAN_MAP_UNKNOWNS_NOT_CARRIED.to_owned(),
        },
        findings: ScanFindingsReport {
            attempted: false,
            reason: SCAN_FINDINGS_NOT_ATTEMPTED.to_owned(),
            by_severity: "not_attempted",
            by_verification: "not_attempted",
        },
        uncertainty: ScanUncertaintyReport {
            inventory_provenance: scan.inventory_provenance.clone(),
            reason: if scan.inventory_reason.is_empty() {
                "this scan predates the record of the inventory's reason: its plan recorded the \
                 provenance but not the bound or scope that decided it"
                    .to_owned()
            } else {
                scan.inventory_reason.clone()
            },
            truncated: scan.inventory_truncated,
            limit: scan.inventory_limit,
            unknown_count: scan.inventory_unknowns,
        },
        complete,
        incomplete_reason,
        cost: "unmeasured",
        elapsed_seconds: scan.elapsed_seconds,
        checkpoint,
        created_at: scan.created_at.clone(),
        updated_at: scan.updated_at.clone(),
    })
}

/// The human form of one scan: its pin, plan, progress and completion.
fn print_scan_human(report: &ScanReport) {
    println!("repository {}", report.repository);
    println!("scan {} ({})", report.scan, report.mode);
    println!("commit {}", report.commit);
    println!("tree {}", report.tree);
    println!("reference {}", report.reference);
    if let Some(scope) = &report.scope {
        println!("scope {scope}");
    }
    println!(
        "lens {} (lens version {}, rules version {}, catalog {})",
        report.lens, report.lens_version, report.rules_version, report.catalog_version
    );
    println!(
        "budget {} tokens, {} seconds, concurrency {}{}",
        report.budget.tokens,
        report
            .budget
            .seconds
            .map(|seconds| seconds.to_string())
            .unwrap_or_else(|| "none".to_owned()),
        report.budget.concurrency,
        match report.budget.reported_tokens {
            Some(tokens) => format!(" ({tokens} reported used)"),
            None => String::new(),
        }
    );
    println!("state {}", report.state);
    if let Some(reason) = &report.stop_reason {
        println!("stop reason {reason}");
    }
    println!(
        "plan {} unit(s) in {} task(s) over {} subsystem(s), inventory {}",
        report.plan.units,
        report.plan.tasks,
        report.plan.subsystems.len(),
        report.plan.inventory_provenance
    );
    println!(
        "tasks {} planned, {} claimed, {} finished, {} failed, {} stopped",
        report.tasks.planned,
        report.tasks.claimed,
        report.tasks.finished,
        report.tasks.failed,
        report.tasks.stopped
    );
    println!(
        "units {} planned, {} judged, {} incomplete ({} passed, {} failed, {} not applicable, \
         {} inconclusive)",
        report.units.planned,
        report.units.judged,
        report.units.incomplete,
        report.units.passed,
        report.units.failed,
        report.units.not_applicable,
        report.units.inconclusive
    );
    if report.complete {
        println!("complete true: every planned unit is judged");
    } else {
        println!(
            "complete false: {}",
            report
                .incomplete_reason
                .as_deref()
                .unwrap_or("not established")
        );
    }
    println!(
        "semantic tasks {}: {}",
        report.semantic_tasks, report.semantic_reason
    );
    println!(
        "findings {} (severity {}, verification {})",
        if report.findings.attempted {
            "attempted"
        } else {
            "not_attempted"
        },
        report.findings.by_severity,
        report.findings.by_verification
    );
    println!("cost {} (elapsed {}s)", report.cost, report.elapsed_seconds);
    if !report.checkpoint.not_started.is_empty() {
        println!(
            "checkpoint: not started {}",
            report.checkpoint.not_started.join(", ")
        );
    }
    if !report.checkpoint.in_flight.is_empty() {
        println!(
            "checkpoint: in flight {}",
            report.checkpoint.in_flight.join(", ")
        );
    }
}

/// The full human form of one scan: S18's list, section by section.
fn print_scan_report_human(report: &ScanReport) {
    println!("repository {}", report.repository);
    println!("scan {} ({})", report.scan, report.mode);
    println!("commit {}", report.commit);
    println!("tree {}", report.tree);
    println!("reference {}", report.reference);
    if let Some(scope) = &report.scope {
        println!("scope {scope}");
    }
    if let Some(baseline) = &report.baseline {
        println!(
            "baseline {} at {} (complete {}{})",
            baseline.scan,
            baseline.commit,
            baseline.complete,
            baseline
                .incomplete_reason
                .as_deref()
                .map(|reason| format!(": {reason}"))
                .unwrap_or_default()
        );
    }
    println!("{}", report.scope_statement);
    println!(
        "lens {} (lens version {}, rules version {}, catalog {})",
        report.lens, report.lens_version, report.rules_version, report.catalog_version
    );
    println!(
        "budget {} tokens, {} seconds, concurrency {}{}",
        report.budget.tokens,
        report
            .budget
            .seconds
            .map(|seconds| seconds.to_string())
            .unwrap_or_else(|| "none".to_owned()),
        report.budget.concurrency,
        match report.budget.reported_tokens {
            Some(tokens) => format!(" ({tokens} reported used)"),
            None => String::new(),
        }
    );
    println!("state {}", report.state);
    if let Some(reason) = &report.stop_reason {
        println!("stop reason {reason}");
    }
    println!(
        "tasks {} planned, {} completed, {} incomplete",
        report.tasks.total, report.tasks.completed, report.tasks.incomplete
    );
    for task in &report.tasks.items {
        match &task.incomplete_reason {
            Some(reason) => println!(
                "  task {} {} {}: {}",
                task.id, task.partition, task.kind, reason
            ),
            None => println!(
                "  task {} {} {}: completed",
                task.id, task.partition, task.kind
            ),
        }
    }
    let coverage = &report.coverage;
    println!(
        "units {} planned, {} unjudged, {} stale, {} excluded, {} evaluated ({} clean, {} failed, {} inconclusive)",
        coverage.planned,
        coverage.unjudged,
        coverage.stale,
        coverage.excluded,
        coverage.evaluated,
        coverage.clean,
        coverage.failed,
        coverage.inconclusive
    );
    println!(
        "coverage {} of {} planned unit(s) evaluated, {} clean, {} excluded from the denominator",
        coverage.evaluated, coverage.denominator, coverage.clean, coverage.excluded
    );
    if report.complete {
        println!("complete true: every planned unit is judged");
    } else {
        println!(
            "complete false: {}",
            report
                .incomplete_reason
                .as_deref()
                .unwrap_or("not established")
        );
    }
    let uncertainty = &report.uncertainty;
    println!(
        "inventory {} (truncated {}, bound {}, {} unknown path(s)): {}",
        uncertainty.inventory_provenance,
        uncertainty.truncated,
        uncertainty
            .limit
            .map(|limit| limit.to_string())
            .unwrap_or_else(|| "none".to_owned()),
        uncertainty.unknown_count,
        uncertainty.reason
    );
    println!(
        "findings attempted {}, severity {}, verification {}: {}",
        report.findings.attempted,
        report.findings.by_severity,
        report.findings.by_verification,
        report.findings.reason
    );
    println!("exclusions {}", report.exclusions.len());
    for exclusion in &report.exclusions {
        println!(
            "  excluded {} {}: {}",
            exclusion.path,
            exclusion.check,
            exclusion
                .reason
                .as_deref()
                .unwrap_or("no rationale recorded")
        );
    }
    println!(
        "unknowns {} inconclusive judgement(s), {} failed or stopped task(s); map {}: {}",
        report.unknowns.inconclusive.len(),
        report.unknowns.failed_tasks.len(),
        report.unknowns.map,
        report.unknowns.map_reason
    );
    for unknown in &report.unknowns.inconclusive {
        println!(
            "  inconclusive {} {}: {}",
            unknown.path,
            unknown.check,
            unknown
                .missing
                .as_deref()
                .or(unknown.reason.as_deref())
                .unwrap_or("no reason recorded")
        );
    }
    println!(
        "semantic tasks {}: {}",
        report.semantic_tasks, report.semantic_reason
    );
    println!("cost {} (elapsed {}s)", report.cost, report.elapsed_seconds);
    if !report.checkpoint.not_started.is_empty() {
        println!(
            "checkpoint: not started {}",
            report.checkpoint.not_started.join(", ")
        );
    }
    if !report.checkpoint.in_flight.is_empty() {
        println!(
            "checkpoint: in flight {}",
            report.checkpoint.in_flight.join(", ")
        );
    }
    if !report.checkpoint.unjudged_paths.is_empty() {
        println!(
            "checkpoint: {} unjudged path(s) {}",
            report.checkpoint.unjudged_paths.len(),
            report.checkpoint.unjudged_paths.join(", ")
        );
    }
    println!(
        "created {} updated {} ({}s)",
        report.created_at, report.updated_at, report.elapsed_seconds
    );
}

fn print_scan_promote_human(report: &ScanPromoteReport) {
    println!("scan {} candidate {}", report.scan, report.candidate);
    println!("generation {}", report.generation);
    println!("validated commit {}", report.validated_commit);
    println!(
        "outcome {} ({} unit(s) admitted)",
        report.outcome, report.units
    );
    if let Some(reason) = &report.reason {
        println!("reason {reason}");
    }
}

/// A refusal on the scan's own terms: what the caller named, before the store is touched.
fn scan_core_failure(error: reviewgraph_core::Error) -> Failure {
    match &error {
        reviewgraph_core::Error::UnknownScanLens { .. }
        | reviewgraph_core::Error::InvalidScanConcurrency { .. }
        | reviewgraph_core::Error::RevisionNotCommit { .. }
        | reviewgraph_core::Error::InvalidSurfaceScope { .. }
        | reviewgraph_core::Error::EmptySurfaceScope { .. } => {
            Failure::invalid_usage(error.to_string())
        }
        _ => Failure::runtime(error),
    }
}

/// A refusal from the scan ledger, in the exit code its cause deserves.
fn scan_storage_failure(error: reviewgraph_storage::Error) -> Failure {
    match &error {
        reviewgraph_storage::Error::ScanNotFound { .. }
        | reviewgraph_storage::Error::ScanTaskNotFound { .. }
        | reviewgraph_storage::Error::ScanTaskState { .. }
        | reviewgraph_storage::Error::ScanBudget { .. }
        | reviewgraph_storage::Error::ScanSeconds { .. }
        | reviewgraph_storage::Error::ScanLimitsDiffer { .. }
        | reviewgraph_storage::Error::ScanSecondsUnbounded { .. }
        | reviewgraph_storage::Error::ScanConcurrency { .. }
        | reviewgraph_storage::Error::ScanBudgetNotWidened { .. }
        | reviewgraph_storage::Error::ScanUnknownCheck { .. }
        | reviewgraph_storage::Error::ScanReasonRequired { .. }
        | reviewgraph_storage::Error::ScanUnitNotPlanned { .. }
        | reviewgraph_storage::Error::CandidateNotFound { .. } => {
            Failure::invalid_usage(error.to_string())
        }
        _ => Failure::runtime(error),
    }
}

/// A refusal from the job queue, in the exit code its cause deserves.
///
/// A caller who names a candidate this repository does not hold, or a commit that is not in that
/// candidate's branch, named an input this command cannot use: nothing can be retried at runtime to
/// fix either, and nothing was written. Both are invalid usage — the same code `job submit` already
/// answers an unresolvable revision with — while a store or Git failure stays a runtime failure.
fn job_storage_failure(error: reviewgraph_storage::Error) -> Failure {
    match &error {
        reviewgraph_storage::Error::JobCandidateNotFound { .. }
        | reviewgraph_storage::Error::JobRevisionNotCommit { .. }
        | reviewgraph_storage::Error::JobCommitNotOnBranch { .. }
        | reviewgraph_storage::Error::JobBranchUnestablished { .. } => {
            Failure::invalid_usage(error.to_string())
        }
        _ => Failure::runtime(error),
    }
}

/// Validate one `rg_map_submit` document and store it as a `mapper` annotation.
///
/// The document is checked against the contract before the store is opened, so a refused document
/// creates and writes nothing, and the store checks it again at its own boundary. The ref is
/// resolved before the store is opened for the same reason: an unknown reference must not leave a
/// store behind. The document states the commit and tree it is about, and the engine compares both
/// with what the ref really is, because a submission about another tree is a submission about
/// another revision.
fn map_submit(args: &MapSubmitArgs) -> Result<MapSubmitReport, Failure> {
    let parsed = read_tool_document(reviewgraph_core::mapper::TOOL, &args.file)?;
    let document = document_of(&parsed);
    let submission = reviewgraph_core::mapper::submission(&document)
        .map_err(|error| Failure::invalid_usage(error.to_string()))?;
    let commit = reviewgraph_core::resolve_commit(&args.target.repo, &args.reference)
        .map_err(surface_failure)?;
    if !reviewgraph_core::reconcile::same_commit(&submission.commit, &commit) {
        return Err(Failure::invalid_usage(format!(
            "field `ref.commit` names `{}`, but `{}` resolves to {commit}; a submission is about \
             the revision it was produced for",
            submission.commit, args.reference
        )));
    }
    let tree =
        reviewgraph_core::commit_tree(&args.target.repo, &commit).map_err(surface_failure)?;
    if !reviewgraph_core::reconcile::same_commit(&submission.tree, &tree) {
        return Err(Failure::invalid_usage(format!(
            "field `ref.tree` names `{}`, but commit {commit} carries {tree}",
            submission.tree
        )));
    }
    // From here on the engine's own identity is what gets stored, looked up and resolved: the
    // document's spelling was only a claim, compared above. Substituting it also makes one rule
    // enough — an abbreviated commit in `ref` names the same revision the store holds, and an
    // evidence citation of it resolves against that same id.
    let mut submission = submission;
    submission.commit.clone_from(&commit);
    submission.tree.clone_from(&tree);
    // Both halves of the commit rule now compare against the identity the engine resolved: the
    // ref was compared above, and every citation is classified here against that same id, by the
    // same `reconcile::same_commit`. A citation may spell it with more or fewer digits than
    // `ref` did and still name it.
    let pinned = submission.commit.clone();
    reviewgraph_core::mapper::classify_evidence(&mut submission, &pinned);
    let canonical = document.canonical_json();

    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    // A refusal and a duplicate must both leave the store exactly as it was found. `Database::open`
    // sets `journal_mode = WAL`, which rewrites a store left in another mode, so both are decided
    // first through a read-only connection — the shape `surface --candidate` uses (D9), with an
    // `Unknown` answer falling back to the ordinary path rather than refusing something real.
    match reviewgraph_storage::annotation_admission(
        &args.target.repo,
        &submission.commit,
        args.candidate.as_deref(),
        &submission,
        &canonical,
    )
    .map_err(Failure::runtime)?
    {
        reviewgraph_storage::AnnotationAdmission::Refused(error) => {
            return Err(annotation_failure(error));
        }
        reviewgraph_storage::AnnotationAdmission::Duplicate(recorded) => {
            return Ok(map_submit_report(&args.target.repo, recorded));
        }
        reviewgraph_storage::AnnotationAdmission::Ready
        | reviewgraph_storage::AnnotationAdmission::Unknown => {}
    }

    let mut database = Database::open(&args.target.repo).map_err(Failure::runtime)?;
    let recorded = database
        .record_annotation(
            &args.target.repo,
            args.candidate.as_deref(),
            &submission,
            &canonical,
        )
        .map_err(annotation_failure)?;
    Ok(map_submit_report(&args.target.repo, recorded))
}

/// One accepted submission's report, whether it was written or already stored.
///
/// The repository and the store are named without the store being open, so a duplicate's report
/// reads the same as a written one without opening anything.
fn map_submit_report(repo: &Path, recorded: RecordedAnnotation) -> MapSubmitReport {
    MapSubmitReport {
        repository: reviewgraph_storage::common_dir(repo)
            .map(|dir| path_text(&dir))
            .unwrap_or_default(),
        database: reviewgraph_storage::database_path(repo)
            .map(|path| path_text(&path))
            .unwrap_or_default(),
        annotation_id: recorded.id,
        commit: recorded.commit,
        tree: recorded.tree,
        candidate: recorded.candidate,
        provenance: recorded.provenance,
        confidence: recorded.confidence,
        scope: recorded.scope,
        nodes: recorded.nodes,
        edges: recorded.edges,
        checks: recorded.checks,
        evidence: recorded.evidence,
        gaps: recorded.gaps,
        duplicate: recorded.duplicate,
        submitted_at: recorded.submitted_at,
    }
}

/// Report the annotations one revision carries, with the evidence sources that could resolve.
fn map_show(args: &MapShowArgs) -> Result<MapShowReport, Failure> {
    let commit = reviewgraph_core::resolve_commit(&args.target.repo, &args.reference)
        .map_err(surface_failure)?;
    if let Some(id) = &args.candidate
        && reviewgraph_storage::candidate_exists(&args.target.repo, id).map_err(Failure::runtime)?
            == Some(false)
    {
        return Err(Failure::invalid_usage(format!(
            "no candidate `{id}` in this repository"
        )));
    }
    worker_run::require_store(&args.target.repo).map_err(Failure::runtime)?;
    // `map show` is a read: the annotations and their evidence resolution come from rows, and
    // `Database::open` set `journal_mode = WAL`, which converted a store left in another mode.
    // The ordinary path keeps the answers a read cannot give — creating a store, or migrating one
    // written by another version.
    let database = match Database::open_projection(&args.target.repo) {
        Ok(Some(database)) => database,
        _ => Database::open(&args.target.repo).map_err(Failure::runtime)?,
    };
    let annotations = database
        .annotations(&commit, args.candidate.as_deref())
        .map_err(Failure::runtime)?;
    let annotations = annotations
        .iter()
        .map(|annotation| MapAnnotationReport {
            id: annotation.id,
            provenance: annotation.provenance.clone(),
            confidence: annotation.confidence.clone(),
            tool: annotation.tool.clone(),
            scope: annotation.scope.clone(),
            submitted_at: annotation.submitted_at.clone(),
            nodes: annotation
                .nodes
                .iter()
                .map(|node| MapNodeReport {
                    key: node.key.clone(),
                    path: node.path.clone(),
                    name: node.name.clone(),
                    line_start: node.line_start,
                    line_end: node.line_end,
                    kind: node.kind.clone(),
                    note: node.note.clone(),
                })
                .collect(),
            edges: annotation
                .edges
                .iter()
                .map(|edge| MapEdgeReport {
                    from: edge.from.clone(),
                    to: edge.to.clone(),
                    kind: edge.kind.clone(),
                    // The stored column admits one value, so these two statements rest on the
                    // schema rather than on this line's care.
                    inferred: true,
                    derivation: "inferred",
                    exact: false,
                    confidence: edge.confidence.clone(),
                    basis: edge.basis.clone(),
                })
                .collect(),
            checks: annotation
                .checks
                .iter()
                .map(|check| MapCheckReport {
                    node: check.node.clone(),
                    check: check.check.clone(),
                    reason: check.reason.clone(),
                })
                .collect(),
            evidence: annotation
                .evidence
                .iter()
                .map(|evidence| MapEvidenceReport {
                    id: evidence.id.clone(),
                    source: evidence.source.clone(),
                })
                .collect(),
            gaps: annotation
                .gaps
                .iter()
                .map(|gap| MapGapReport {
                    kind: gap.kind.clone(),
                    path: gap.path.clone(),
                    line: gap.line,
                    note: gap.note.clone(),
                })
                .collect(),
            sources: annotation
                .sources()
                .iter()
                .map(|source| {
                    (
                        source.source.to_owned(),
                        MapEvidenceSourceReport {
                            available: source.available,
                            ids: source.ids,
                        },
                    )
                })
                .collect(),
        })
        .collect();
    Ok(MapShowReport {
        repository: path_text(database.repository().common_dir()),
        database: path_text(database.path()),
        commit,
        candidate: args.candidate.clone(),
        annotations,
    })
}

/// A refusal of the annotation store, in the exit code its cause deserves.
///
/// A document that claimed something the store cannot hold, a candidate this repository does not
/// have and an evidence id that resolves from nowhere are all caller mistakes. A revision the
/// store has not indexed is not: the commit is real, so the answer is that the store is not ready
/// for it yet.
fn annotation_failure(error: reviewgraph_storage::Error) -> Failure {
    match &error {
        reviewgraph_storage::Error::AnnotationEvidenceUnresolved { .. }
        | reviewgraph_storage::Error::CandidateNotFound { .. } => {
            Failure::invalid_usage(error.to_string())
        }
        reviewgraph_storage::Error::AnnotationRevisionNotIndexed { .. } => {
            Failure::not_ready(error.to_string())
        }
        // A commit Git cannot read inside a repository this build opened, and every store
        // failure, are runtime failures: there is nothing in the document to correct.
        _ => Failure::runtime(error),
    }
}

/// The human form of one accepted submission.
fn print_map_submit_human(report: &MapSubmitReport) {
    println!("repository {}", report.repository);
    println!("database {}", report.database);
    println!("commit {}", report.commit);
    println!("tree {}", report.tree);
    if let Some(candidate) = &report.candidate {
        println!("candidate {candidate}");
    }
    println!(
        "annotation {} {} confidence {}",
        report.annotation_id, report.provenance, report.confidence
    );
    if let Some(scope) = &report.scope {
        println!("scope {scope}");
    }
    println!(
        "nodes {} edges {} checks {} evidence {} gaps {}",
        report.nodes, report.edges, report.checks, report.evidence, report.gaps
    );
    if report.duplicate {
        println!(
            "duplicate true: this exact submission was already stored, so nothing was written"
        );
    }
}

/// The human form of one revision's annotations.
///
/// Every edge is printed as inferred, and no edge is ever printed as an exact data-flow fact:
/// the map holds proposals, and the exact edges are what `surface` derives from the store's graph.
fn print_map_show_human(report: &MapShowReport) {
    println!("repository {}", report.repository);
    println!("commit {}", report.commit);
    if let Some(candidate) = &report.candidate {
        println!("candidate {candidate}");
    }
    println!("annotations {}", report.annotations.len());
    for annotation in &report.annotations {
        println!(
            "annotation {} {} confidence {} submitted {}",
            annotation.id, annotation.provenance, annotation.confidence, annotation.submitted_at
        );
        if let Some(scope) = &annotation.scope {
            println!("  scope {scope}");
        }
        println!("  nodes {}", annotation.nodes.len());
        for node in &annotation.nodes {
            let line = match node.line_start {
                Some(line) => format!(":{line}"),
                None => String::new(),
            };
            let name = node
                .name
                .as_ref()
                .map(|name| format!(" {name}"))
                .unwrap_or_default();
            println!(
                "    {} {}{}{} — {}",
                node.kind, node.path, line, name, node.note
            );
        }
        println!("  edges {} (inferred)", annotation.edges.len());
        for edge in &annotation.edges {
            println!(
                "    {} {} -> {} confidence {} — {}",
                edge.kind, edge.from, edge.to, edge.confidence, edge.basis
            );
        }
        println!("  checks {}", annotation.checks.len());
        for check in &annotation.checks {
            println!("    {} at {} — {}", check.check, check.node, check.reason);
        }
        println!("  evidence {}", annotation.evidence.len());
        for evidence in &annotation.evidence {
            println!("    {} ({})", evidence.id, evidence.source);
        }
        println!("  gaps {}", annotation.gaps.len());
        for gap in &annotation.gaps {
            let place = gap
                .path
                .as_ref()
                .map(|path| match gap.line {
                    Some(line) => format!("{path}:{line} "),
                    None => format!("{path} "),
                })
                .unwrap_or_default();
            println!("    {} — {}{}", gap.kind, place, gap.note);
        }
        // The submission's own sources, with the ids each one supplied: one statement, so a
        // source is never printed as unavailable beside a count of what came from it. They are
        // printed in the order the store consults them, which is the order a reader follows.
        let sources: Vec<String> = reviewgraph_core::mapper::EVIDENCE_SOURCES
            .iter()
            .filter_map(|name| annotation.sources.get(*name).map(|source| (*name, source)))
            .map(|(name, source)| {
                format!(
                    "{name} {} ({})",
                    if source.available {
                        "available"
                    } else {
                        "unavailable"
                    },
                    source.ids
                )
            })
            .collect();
        println!("  evidence sources: {}", sources.join(", "));
    }
}

fn surface_failure(error: reviewgraph_core::Error) -> Failure {
    match &error {
        // A caller mistake: a reference that names no commit inside a repository this build
        // could open, and a scope that is not a usable scope or selects nothing. Every other
        // failure is this build's runtime failure — a directory that is not a repository
        // included, because there is nothing for a caller to correct there but `--repo`.
        reviewgraph_core::Error::RevisionNotCommit { .. }
        | reviewgraph_core::Error::InvalidSurfaceScope { .. }
        | reviewgraph_core::Error::InvalidTraceDepth { .. }
        | reviewgraph_core::Error::EmptySurfaceScope { .. } => {
            Failure::invalid_usage(error.to_string())
        }
        _ => Failure::runtime(error),
    }
}

/// The human form of the inventory: the lanes, then what the pass could not establish, then
/// the coverage projection.
fn print_surface_human(report: &SurfaceReport) {
    println!("repository {}", report.repository);
    println!("reference {}", report.reference);
    println!("commit {}", report.commit);
    match &report.scope {
        Some(scope) => println!("scope {scope}"),
        None => println!("scope (whole repository)"),
    }
    println!("provenance {}", report.provenance);
    println!("provenance reason {}", report.provenance_reason);
    for lane in &report.lanes {
        match lane.reason.as_deref() {
            Some(reason) => println!("lane {} empty: {reason}", lane.lane),
            None => println!("lane {}", lane.lane),
        }
        let mut subsystem = String::new();
        for unit in &lane.units {
            if *unit.subsystem != subsystem {
                println!("  subsystem {}", unit.subsystem);
                subsystem = unit.subsystem.clone();
            }
            let place = match unit.line_start {
                Some(line) => format!("{}:{line}", unit.path),
                None => unit.path.clone(),
            };
            println!(
                "    {} {} {} shape: {} checks {} [verified {} stale {} unverified {} failed {} excluded {}] findings {}",
                unit.kind,
                place,
                unit.coverage.label,
                unit.shape,
                unit.coverage.rows.len(),
                unit.coverage.verified_checks,
                unit.coverage.stale_checks,
                unit.coverage.unverified_checks,
                unit.coverage.failed_checks,
                unit.coverage.excluded_checks,
                unit.coverage.open_findings
            );
            if let Some(symbol) = &unit.symbol {
                println!("      symbol {symbol}");
            }
            for row in &unit.coverage.rows {
                println!(
                    "      check {} {} (row {}) version {} evidence {}",
                    row.check, row.label, row.state, row.lens_version, row.evidence
                );
                if let Some(reason) = &row.stale_reason {
                    println!("        stale {reason}");
                }
                if let Some(reason) = &row.reason {
                    println!("        reason {reason}");
                }
                if let Some(missing) = &row.missing {
                    println!("        missing {missing}");
                }
                if let Some(note) = &row.note {
                    println!("        not covered {note}");
                }
            }
            for finding in &unit.coverage.findings {
                println!(
                    "      finding {} {} {} revision {}",
                    finding.key, finding.state, finding.verification_status, finding.revision
                );
            }
        }
    }
    let graph = &report.graph;
    if graph.stored {
        println!(
            "graph {} stored: {} nodes; {} exact edge(s); {} inferred edge(s); {} summarised cycle(s)",
            graph.commit,
            graph.nodes,
            graph.edges.len(),
            graph.inferred.len(),
            graph.components.len()
        );
    } else if graph.revision {
        println!(
            "graph {} revision only, no definitions or calls stored: no edge is drawn, and the \
             empty edge set says nothing about the code",
            graph.commit
        );
    } else {
        println!(
            "graph {} not stored: no edge is drawn, and nothing here says a call does not exist",
            graph.commit
        );
    }
    if !graph.truncated.is_empty() {
        println!(
            "graph truncated at its row bound in {}",
            graph.truncated.join(", ")
        );
    }
    for edge in &graph.edges {
        let source = edge.source.unwrap_or("no stored source");
        println!(
            "  edge {} {} -> {} ({source}) {}",
            edge.kind, edge.from, edge.to, edge.evidence
        );
    }
    for edge in &graph.inferred {
        println!(
            "  inferred {} {} -> {}: {}",
            edge.kind,
            edge.from,
            edge.to,
            edge.basis.as_deref().unwrap_or("")
        );
    }
    for entry in &graph.not_drawn {
        println!("  not drawn {}: {}", entry.edge, entry.reason);
    }
    for component in &graph.components {
        println!(
            "  cycle {} ({})",
            component.nodes.join(", "),
            component.summary
        );
    }
    for unknown in &graph.unknowns {
        let place = match (&unknown.path, unknown.line) {
            (Some(path), Some(line)) => format!(" {path}:{line}"),
            (Some(path), None) => format!(" {path}"),
            (None, _) => String::new(),
        };
        let name = match &unknown.name {
            Some(name) => format!(" `{name}`"),
            None => String::new(),
        };
        let node = match &unknown.node {
            Some(node) => format!(" at {node}"),
            None => String::new(),
        };
        println!(
            "  unknown {}{place}{name}{node}: {}",
            unknown.kind, unknown.note
        );
    }
    for unknown in &graph.standing_unknowns {
        println!("  standing unknown {}: {}", unknown.kind, unknown.note);
    }
    println!(
        "graph bound depth {}, at most {} nodes per trace and {} traces; {}",
        graph.bound.depth, graph.bound.nodes, graph.bound.traces, graph.bound.claim
    );
    if graph.starts_truncated > 0 {
        println!(
            "  {} start node(s) beyond the trace bound were not traced",
            graph.starts_truncated
        );
    }
    for trace in &graph.traversal.traces {
        let mut line = format!(
            "  traversal {} {}: {} node(s)",
            trace.direction,
            trace.start,
            trace.steps.len()
        );
        if trace.partial {
            line.push_str(&format!(
                ", partial: stopped at {}, {} edge(s) not expanded",
                trace.stopped_at.as_deref().unwrap_or("the bound"),
                trace.dropped
            ));
        }
        if let Some(component) = &trace.component {
            line.push_str(&format!(", in {component}"));
        }
        println!("{line}");
        for step in &trace.steps {
            match &step.parent {
                Some(parent) => println!("    {} {} from {}", step.distance, step.node, parent),
                None => println!("    {} {}", step.distance, step.node),
            }
        }
    }
    println!("unknowns {}", report.unknowns.len());
    for unknown in &report.unknowns {
        println!("  {} {}: {}", unknown.kind, unknown.path, unknown.reason);
    }
    println!("limits {}", report.limits.len());
    for limit in report.limits {
        println!("  - {limit}");
    }
    let coverage = &report.coverage;
    match (&coverage.candidate_id, &coverage.candidate_head) {
        (Some(candidate), Some(head)) => {
            println!("coverage candidate {candidate} at {head}");
            if !coverage.at_ref {
                println!(
                    "  not at this inventory's commit {}: the judgements describe another tree and cover nothing here",
                    report.commit
                );
            }
        }
        _ => println!("coverage no candidate named: nothing is projected and nothing was assessed"),
    }
    println!(
        "  discovered {} units; denominator {}; excluded {}",
        coverage.discovered_units, coverage.denominator_units, coverage.excluded_units
    );
    println!(
        "  evaluated {} ({}) of {}; clean-current {} ({}) of {}",
        coverage.evaluated_units,
        percent(coverage.evaluated_units, coverage.denominator_units),
        coverage.denominator_units,
        coverage.clean_current_units,
        percent(coverage.clean_current_units, coverage.denominator_units),
        coverage.denominator_units
    );
    println!(
        "  rows applicable {}; verified {}; failed {}; stale {}; unverified {}; excluded {}",
        coverage.applicable_rows,
        coverage.verified_rows,
        coverage.failed_rows,
        coverage.stale_rows,
        coverage.unverified_rows,
        coverage.excluded_rows
    );
    println!(
        "  findings attached {}; unattached {}",
        coverage.attached_findings, coverage.unattached_findings
    );
    for finding in &coverage.unattached {
        println!(
            "  unattached {} {} {}",
            finding.key, finding.state, finding.verification_status
        );
    }
}

/// Whether `recorded` names the same commit as `commit`, by full id or its abbreviation.
///
/// The store records the reference a judgement was made at, exactly as the caller wrote it, so a
/// full id and an abbreviation of it are two spellings of one tree. The rule is the store's own
/// binding for a cited path: hex digits only, never longer than the commit, and a prefix of it.
fn same_commit(recorded: &str, commit: &str) -> bool {
    // One rule, in the core: a mapper submission and a coverage judgement compare a reference
    // with a pinned commit the same way, so an abbreviation is accepted or refused alike.
    reviewgraph_core::reconcile::same_commit(recorded, commit)
}

/// A share as whole percent, or `n/a` when the denominator is zero.
fn percent(part: usize, whole: usize) -> String {
    match part
        .checked_mul(100)
        .and_then(|scaled| scaled.checked_div(whole))
    {
        Some(share) => format!("{share}%"),
        None => "n/a".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::same_commit;

    /// The rule `checked_by` applies to a judgement's commit, and the one rule for every
    /// spelling of a commit in the build: the same tree, by full id or an abbreviation of it, in
    /// either direction of length.
    #[test]
    fn a_judgement_is_of_this_commit_by_full_id_or_abbreviation() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        assert!(same_commit(commit, commit), "the full id is this commit");
        assert!(
            same_commit("0123456", commit),
            "a hex abbreviation names the commit the id starts with"
        );
        assert!(
            same_commit("0123456789ABCDEF", commit),
            "hex is compared without case"
        );
        assert!(
            !same_commit("89abcdef", commit),
            "a prefix of the commit only counts from its start"
        );
        assert!(
            !same_commit("fedcba9876543210fedcba9876543210fedcba98", commit),
            "another commit is another tree"
        );
        assert!(
            !same_commit("not-a-commit", commit),
            "only hex digits name a commit"
        );
        assert!(
            same_commit(commit, "0123456"),
            "neither side has to be the longer spelling"
        );
        assert!(
            same_commit(&format!("{commit}0"), commit),
            "one is a prefix of the other, so a longer spelling is one spelling of one commit"
        );
        assert!(
            !same_commit(&"0".repeat(65), commit),
            "past the reference length a string is not a reference at all"
        );
    }
}
