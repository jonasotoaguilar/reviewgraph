//! Headless Pi worker launch and outcome classification (W4 T3).
//!
//! A worker is one fresh `pi --mode rpc` child. Its command is composed from the
//! resolved role: one `-t` per tool the role owns, no session, no skills, no
//! context files, no prompt templates and no MCP. The allowlist is never read
//! from a prompt or a caller-supplied list, and a role that names a tool this
//! build does not know is refused before a process starts.
//!
//! What comes back is RPC JSONL. A prompt response is only an acknowledgement:
//! it says the prompt was accepted, not that the job finished. Success requires
//! one submission tool execution whose result was accepted, which the worker
//! tool returns only after the daemon persisted it. A zero exit without such a
//! submission stays incomplete, and a timeout or cancellation is never reported
//! as success. The child is started in its own process group so a timeout or a
//! cancellation request can stop the worker and every child it started.
//!
//! The lease token is carried in the child's environment for the worker
//! extension to use over its capability channel. It is never placed on the
//! command line or in the prompt, and it never appears in the report.

use std::fs::{self, DirBuilder};
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reviewgraph_core::worker;
use reviewgraph_storage::Database;
use serde::Serialize;
use serde_json::{Value, json};

/// How often the launcher checks the child, its deadline and the cancel request.
const POLL: Duration = Duration::from_millis(25);

/// How long the pipes may stay open after the child itself exited.
const DRAIN: Duration = Duration::from_secs(5);

/// Largest stderr text kept as evidence, so a noisy worker cannot grow the report.
const MAX_STDERR: usize = 64 * 1024;

/// The prompt sent once the RPC child is up. The role's instructions are the
/// system prompt; the lease token is never part of this text.
const WORKER_PROMPT: &str =
    "Complete the assigned job and submit its result with an allowed worker tool.";

/// One launcher request, exactly as the command line supplied it.
pub struct Request<'a> {
    pub repo: &'a Path,
    pub role: &'a str,
    pub job: &'a str,
    pub lease_token: &'a str,
    pub prompt: &'a Path,
    pub model: &'a str,
    pub timeout_seconds: u64,
    pub binary: &'a str,
    pub extension: Option<&'a Path>,
    pub cancel_file: Option<&'a Path>,
}

/// A validated launch: the resolved role, its composed command and its runtime
/// directory. Nothing here can be widened after validation.
pub struct Launch {
    pub role: &'static str,
    pub job: String,
    pub lease_token: String,
    pub model: String,
    pub binary: String,
    pub prompt: PathBuf,
    pub extension: PathBuf,
    pub agent_dir: PathBuf,
    pub working_dir: PathBuf,
    pub arguments: Vec<String>,
    pub timeout: Duration,
    pub cancel_file: Option<PathBuf>,
    pub tools: Vec<&'static str>,
    pub submission_tools: Vec<&'static str>,
}

/// Why a launch was refused before a process could be started.
#[derive(Debug)]
pub enum PrepareError {
    /// The request itself is invalid; nothing was read beyond its shape.
    Usage(String),
    /// The request is valid but the repository or store could not be prepared.
    Runtime(String),
}

impl PrepareError {
    pub fn is_usage(&self) -> bool {
        matches!(self, Self::Usage(_))
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Usage(message) | Self::Runtime(message) => message,
        }
    }
}

/// One classified worker run and the evidence that produced the outcome.
#[derive(Debug, Serialize)]
pub struct RunReport {
    pub role: &'static str,
    pub job: String,
    pub model: String,
    pub binary: String,
    pub prompt: String,
    pub extension: String,
    pub agent_dir: String,
    pub tools: Vec<&'static str>,
    pub timeout_seconds: u64,
    pub outcome: &'static str,
    pub acknowledged: bool,
    pub submitted: bool,
    /// True when the store already holds an accepted result for this job.
    pub durable_submission: bool,
    /// `tool_result` when an accepted submission tool produced the result,
    /// `job_result` when the durable store did.
    pub submission_source: Option<&'static str>,
    pub submission_tool: Option<String>,
    pub job_result: Option<&'static str>,
    pub job_generation: Option<i64>,
    pub job_recorded_at: Option<String>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub malformed: usize,
    pub malformed_detail: Option<String>,
    pub tool_executions: Vec<String>,
    pub duration_ms: u64,
    pub stderr: String,
}

impl RunReport {
    /// Only a durable submission is a successful run.
    pub fn succeeded(&self) -> bool {
        self.outcome == "submitted"
    }
}

/// Validate a request and compose its exact launch without starting anything.
pub fn prepare(request: &Request<'_>) -> Result<Launch, PrepareError> {
    let role =
        worker::role(request.role).map_err(|error| PrepareError::Usage(error.to_string()))?;
    role.validate_inventory()
        .map_err(|error| PrepareError::Usage(error.to_string()))?;
    let tools = role.tools().to_vec();
    let submission_tools = role.submission_tools().collect::<Vec<_>>();
    if tools.is_empty() {
        return Err(PrepareError::Usage(format!(
            "worker role `{}` names no tools",
            role.name()
        )));
    }

    let job = validate_job(request.job)?;
    let lease_token = validate_lease_token(request.lease_token)?;
    // The role must be the one the job binds, and the caller must actually hold
    // the job: otherwise this is a process started for work nobody owns.
    verify_claim(request.repo, &job, &lease_token, role.name())?;
    let model = validate_model(request.model)?;
    let binary = validate_binary(request.binary)?;
    if request.timeout_seconds == 0 {
        return Err(PrepareError::Usage(
            "the worker timeout must be at least 1 second, got 0".to_owned(),
        ));
    }
    let prompt = validate_prompt(request.prompt)?;
    let extension = match request.extension {
        Some(path) => validate_extension(path)?,
        None => default_extension(role.name()),
    };
    let working_dir = fs::canonicalize(request.repo).map_err(|error| {
        PrepareError::Runtime(format!(
            "cannot resolve repository `{}`: {error}",
            request.repo.display()
        ))
    })?;
    let store = reviewgraph_storage::store_directory(&working_dir)
        .map_err(|error| PrepareError::Runtime(error.to_string()))?;
    let workers = store.join("workers");
    let agent_dir = workers.join(agent_name(&job));
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(&workers).map_err(|error| {
        PrepareError::Runtime(format!(
            "cannot create the worker store `{}`: {error}",
            workers.display()
        ))
    })?;
    builder.create(&agent_dir).map_err(|error| {
        PrepareError::Runtime(format!(
            "cannot create the worker agent directory `{}`: {error}",
            agent_dir.display()
        ))
    })?;

    let mut arguments = vec![
        "--mode".to_owned(),
        "rpc".to_owned(),
        "--no-session".to_owned(),
        "--agent-dir".to_owned(),
        agent_dir.display().to_string(),
        "-ne".to_owned(),
        "-e".to_owned(),
        extension.display().to_string(),
        "-ns".to_owned(),
        "-nc".to_owned(),
        "-np".to_owned(),
        "--no-mcp".to_owned(),
    ];
    for tool in &tools {
        arguments.push("-t".to_owned());
        arguments.push((*tool).to_owned());
    }
    arguments.push("--model".to_owned());
    arguments.push(model.clone());
    arguments.push("--system-prompt".to_owned());
    arguments.push(prompt.display().to_string());

    Ok(Launch {
        role: role.name(),
        job,
        lease_token,
        model,
        binary,
        prompt,
        extension,
        agent_dir,
        working_dir,
        arguments,
        timeout: Duration::from_secs(request.timeout_seconds),
        cancel_file: request.cancel_file.map(Path::to_path_buf),
        tools,
        submission_tools,
    })
}

/// Refuse a repository whose store does not exist, so a refusal never creates it.
///
/// Every command that needs a stored job to exist checks this before opening the
/// store: opening creates the database, and a command that cannot name a stored
/// job must leave the repository exactly as it found it.
pub(crate) fn require_store(repo: &Path) -> Result<(), String> {
    let path = reviewgraph_storage::database_path(repo).map_err(|error| error.to_string())?;
    if path.exists() {
        return Ok(());
    }
    Err(format!(
        "no store for `{}`, so the job cannot be held",
        repo.display()
    ))
}

/// Refuse to run a job whose lease is not held, or whose role is not its own.
fn verify_claim(repo: &Path, job: &str, lease_token: &str, role: &str) -> Result<(), PrepareError> {
    require_store(repo).map_err(PrepareError::Runtime)?;
    let database =
        Database::open(repo).map_err(|error| PrepareError::Runtime(error.to_string()))?;
    let leased = database
        .leased_job(job, lease_token)
        .map_err(|error| PrepareError::Runtime(error.to_string()))?;
    let expected = reviewgraph_core::worker::job_role(&leased.kind)
        .map_err(|error| PrepareError::Usage(error.to_string()))?;
    if expected.name() != role {
        return Err(PrepareError::Usage(format!(
            "job `{job}` is `{}` work for role `{}`, not for `{role}`",
            leased.kind,
            expected.name()
        )));
    }
    Ok(())
}

/// Start the worker, stop it at its deadline or on a cancellation request, and
/// classify what came back. A spawn failure is a classified `failed` run, never
/// a launch error: the command was valid but the process did not run.
pub fn execute(launch: &Launch) -> RunReport {
    let started = Instant::now();
    let mut command = Command::new(&launch.binary);
    command
        .args(&launch.arguments)
        .current_dir(&launch.working_dir)
        .env("REVIEWGRAPH_WORKER_JOB", &launch.job)
        .env("REVIEWGRAPH_WORKER_LEASE_TOKEN", &launch.lease_token)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return report(
                launch,
                Observed::default(),
                None,
                started,
                Some(error.to_string()),
                read_durable_submission(launch),
            );
        }
    };

    let stdout = child
        .stdout
        .take()
        .expect("the child stdout is piped by this launcher");
    let stderr = child
        .stderr
        .take()
        .expect("the child stderr is piped by this launcher");
    let (sender, receiver) = mpsc::channel();
    let stdout_thread = {
        let sender = sender.clone();
        thread::spawn(move || pump(stdout, true, sender))
    };
    let stderr_thread = thread::spawn(move || pump(stderr, false, sender));
    let mut stdin = child.stdin.take();
    send_prompt(&mut stdin);

    let mut observed = Observed::default();
    let mut stdout_done = false;
    let mut stderr_done = false;
    let mut exit: Option<ExitStatus> = None;
    let mut drain_deadline: Option<Instant> = None;
    let mut killed = false;
    let deadline = started + launch.timeout;

    loop {
        let now = Instant::now();
        if exit.is_none() && cancel_requested(launch) {
            observed.cancelled_request = true;
            terminate_tree(child.id());
            killed = true;
            exit = child.wait().ok();
            stdin.take();
            drain_deadline = Some(now + DRAIN);
        }
        if exit.is_none() && now >= deadline {
            observed.timed_out = true;
            terminate_tree(child.id());
            killed = true;
            exit = child.wait().ok();
            stdin.take();
            drain_deadline = Some(Instant::now() + DRAIN);
        }

        match receiver.recv_timeout(POLL) {
            Ok(StreamItem::Stdout(text)) => {
                if !text.trim().is_empty() {
                    observe_stdout(&text, &launch.submission_tools, &mut observed);
                }
            }
            Ok(StreamItem::Stderr(text)) => push_stderr(&mut observed.stderr, &text),
            Ok(StreamItem::StdoutEnd) => stdout_done = true,
            Ok(StreamItem::StderrEnd) => stderr_done = true,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                stdout_done = true;
                stderr_done = true;
            }
        }
        // Pi exits after its run settles; closing stdin then lets it shut down
        // in order instead of waiting for another command.
        if observed.settled {
            stdin.take();
        }
        if exit.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit = Some(status);
                    stdin.take();
                    drain_deadline = Some(Instant::now() + DRAIN);
                }
                Ok(None) => {}
                Err(error) => {
                    observed.spawn_error = Some(error.to_string());
                    terminate_tree(child.id());
                    exit = child.wait().ok();
                    break;
                }
            }
        }
        if stdout_done && stderr_done && exit.is_some() {
            break;
        }
        if let Some(drain_deadline) = drain_deadline {
            if Instant::now() >= drain_deadline {
                // The child is gone but something it started still holds the
                // pipes. It belongs to the same process group, so stop it too.
                if !killed {
                    terminate_tree(child.id());
                }
                break;
            }
        }
    }
    if exit.is_none() {
        terminate_tree(child.id());
        exit = child.wait().ok();
        stdin.take();
    }
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();

    report(
        launch,
        observed,
        exit,
        started,
        None,
        read_durable_submission(launch),
    )
}

/// One durable result row read back from the store for this job.
struct DurableSubmission {
    accepted: bool,
    generation: i64,
    recorded_at: String,
}

/// Read the durable result of this job without creating a store or changing it.
/// A repository with no store, or a job with no result yet, simply has none.
fn read_durable_submission(launch: &Launch) -> Option<DurableSubmission> {
    let path = reviewgraph_storage::database_path(&launch.working_dir).ok()?;
    if !path.exists() {
        return None;
    }
    let database = Database::open(&launch.working_dir).ok()?;
    database
        .job_result(&launch.job)
        .ok()
        .flatten()
        .map(|result| DurableSubmission {
            accepted: result.accepted,
            generation: result.generation,
            recorded_at: result.recorded_at,
        })
}

/// What the RPC stream and the process status produced, before classification.
struct Observed {
    acknowledged: bool,
    settled: bool,
    aborted: bool,
    cancelled_request: bool,
    timed_out: bool,
    submitted: bool,
    submission_tool: Option<String>,
    tool_executions: Vec<String>,
    malformed: usize,
    malformed_detail: Option<String>,
    spawn_error: Option<String>,
    stderr: String,
}

impl Default for Observed {
    fn default() -> Self {
        Self {
            acknowledged: false,
            settled: false,
            aborted: false,
            cancelled_request: false,
            timed_out: false,
            submitted: false,
            submission_tool: None,
            tool_executions: Vec::new(),
            malformed: 0,
            malformed_detail: None,
            spawn_error: None,
            stderr: String::new(),
        }
    }
}

/// Build the report and classify the run from what was actually observed.
fn report(
    launch: &Launch,
    mut observed: Observed,
    exit: Option<ExitStatus>,
    started: Instant,
    spawn_error: Option<String>,
    durable: Option<DurableSubmission>,
) -> RunReport {
    if let Some(error) = spawn_error {
        observed.spawn_error = Some(error);
    }
    let exit_code = exit.as_ref().and_then(ExitStatus::code);
    let signal = exit
        .as_ref()
        .and_then(std::os::unix::process::ExitStatusExt::signal);
    let durable_accepted = durable.as_ref().is_some_and(|result| result.accepted);
    // Only the store decides that a submission happened. A tool result saying
    // `accepted` is the transport answering, not the engine recording, and
    // treating it as success would approve work that was never submitted.
    // A row this run did not reach is not this run's result: a cancelled or
    // timed out launch reports what happened to it, not what the store holds.
    let interrupted = observed.timed_out || observed.cancelled_request || observed.aborted;
    let submitted = durable_accepted && !interrupted;
    let failed = observed.spawn_error.is_some()
        || observed.malformed > 0
        || exit_code != Some(0)
        || durable.as_ref().is_some_and(|result| !result.accepted);
    // Cancellation and timeout describe this run, so they win over anything the
    // store already held for the job from an earlier attempt.
    let outcome = if observed.timed_out {
        "timed_out"
    } else if observed.cancelled_request || observed.aborted {
        "cancelled"
    } else if submitted {
        "submitted"
    } else if failed {
        "failed"
    } else {
        "completed_without_submission"
    };
    let submission_source = if submitted { Some("job_result") } else { None };
    let job_result = durable.as_ref().map(|result| {
        if result.accepted {
            "accepted"
        } else {
            "rejected"
        }
    });
    let mut stderr = observed.stderr.trim_end_matches('\n').to_owned();
    if let Some(error) = &observed.spawn_error {
        if stderr.is_empty() {
            stderr = error.clone();
        } else {
            stderr.push('\n');
            stderr.push_str(error);
        }
    }
    RunReport {
        role: launch.role,
        job: launch.job.clone(),
        model: launch.model.clone(),
        binary: launch.binary.clone(),
        prompt: launch.prompt.display().to_string(),
        extension: launch.extension.display().to_string(),
        agent_dir: launch.agent_dir.display().to_string(),
        tools: launch.tools.clone(),
        timeout_seconds: launch.timeout.as_secs(),
        outcome,
        acknowledged: observed.acknowledged,
        submitted,
        durable_submission: durable_accepted,
        submission_source,
        submission_tool: observed.submission_tool,
        job_result,
        job_generation: durable.as_ref().map(|result| result.generation),
        job_recorded_at: durable.map(|result| result.recorded_at),
        exit_code,
        signal,
        timed_out: observed.timed_out,
        cancelled: outcome == "cancelled",
        malformed: observed.malformed,
        malformed_detail: observed.malformed_detail,
        tool_executions: observed.tool_executions,
        duration_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
        stderr,
    }
}

/// One chunk of a child stream, framed at LF for stdout and kept as text for
/// stderr. Framing on the byte LF is what RPC requires: U+2028 and U+2029 stay
/// inside a JSON record instead of ending it.
enum StreamItem {
    Stdout(String),
    Stderr(String),
    StdoutEnd,
    StderrEnd,
}

fn pump<R: Read>(mut reader: R, stdout: bool, sender: Sender<StreamItem>) {
    let mut pending = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                pending.extend_from_slice(&chunk[..read]);
                if stdout {
                    while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
                        let mut line: Vec<u8> = pending.drain(..=position).collect();
                        line.pop();
                        if line.last() == Some(&b'\r') {
                            line.pop();
                        }
                        let text = String::from_utf8_lossy(&line).into_owned();
                        if sender.send(StreamItem::Stdout(text)).is_err() {
                            return;
                        }
                    }
                } else {
                    let text = String::from_utf8_lossy(&pending).into_owned();
                    pending.clear();
                    if sender.send(StreamItem::Stderr(text)).is_err() {
                        return;
                    }
                }
            }
            Err(_) => break,
        }
    }
    if !pending.is_empty() {
        let text = String::from_utf8_lossy(&pending).into_owned();
        let item = if stdout {
            StreamItem::Stdout(text)
        } else {
            StreamItem::Stderr(text)
        };
        let _ = sender.send(item);
    }
    let _ = sender.send(if stdout {
        StreamItem::StdoutEnd
    } else {
        StreamItem::StderrEnd
    });
}

/// Read one RPC record and keep the evidence that classifies a run. A
/// transport acknowledgement only marks `acknowledged`; it never marks a
/// submission.
fn observe_stdout(text: &str, submission_tools: &[&str], observed: &mut Observed) {
    let record: Value = match serde_json::from_str(text) {
        Ok(record) => record,
        Err(error) => {
            observed.malformed += 1;
            if observed.malformed_detail.is_none() {
                observed.malformed_detail = Some(format!("{error}: {}", shorten(text)));
            }
            return;
        }
    };
    match record.get("type").and_then(Value::as_str) {
        Some("response") => {
            if record.get("command").and_then(Value::as_str) == Some("prompt")
                && record.get("success").and_then(Value::as_bool) == Some(true)
            {
                observed.acknowledged = true;
            }
        }
        Some("tool_execution_start") => {
            if let Some(tool) = record.get("toolName").and_then(Value::as_str) {
                observed.tool_executions.push(tool.to_owned());
            }
        }
        Some("tool_execution_end") => {
            let tool = record
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let error = record
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let accepted = record
                .pointer("/result/details/accepted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !error
                && accepted
                && submission_tools.contains(&tool)
                && observed.submission_tool.is_none()
            {
                observed.submitted = true;
                observed.submission_tool = Some(tool.to_owned());
            }
        }
        Some("agent_settled") => {
            observed.settled = true;
            if record.get("aborted").and_then(Value::as_bool) == Some(true) {
                observed.aborted = true;
            }
        }
        Some("message_end") => {
            if record
                .pointer("/message/stopReason")
                .and_then(Value::as_str)
                == Some("aborted")
            {
                observed.aborted = true;
            }
        }
        _ => {}
    }
}

fn send_prompt(stdin: &mut Option<ChildStdin>) {
    if let Some(pipe) = stdin.as_mut() {
        let command = json!({
            "id": "prompt-1",
            "type": "prompt",
            "message": WORKER_PROMPT,
        });
        let _ = writeln!(pipe, "{command}");
        let _ = pipe.flush();
    }
}

fn cancel_requested(launch: &Launch) -> bool {
    launch
        .cancel_file
        .as_ref()
        .is_some_and(|path| path.exists())
}

/// Stop the worker and every process it started. The child is its own process
/// group leader, so the signal reaches the shell/extension children too.
fn terminate_tree(pid: u32) {
    #[cfg(unix)]
    {
        // A child that calls setsid leaves the group, so the group signal alone
        // would leave it running. Every descendant is killed first, then the
        // group, so nothing survives the timeout.
        for child in descendants(pid) {
            // SAFETY: kill takes a plain process id and has no memory-safety
            // preconditions; a vanished process reports ESRCH, which is fine.
            unsafe {
                libc::kill(child as libc::pid_t, libc::SIGKILL);
            }
        }
        let group = pid as libc::pid_t;
        // SAFETY: killpg and kill take plain process identifiers and have no
        // memory-safety preconditions. Both are best-effort: an already exited
        // process reports ESRCH, which is not an error here.
        unsafe {
            if libc::killpg(group, libc::SIGKILL) != 0 {
                libc::kill(group, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

/// Every process that descends from `root`, deepest last, from `/proc`.
fn descendants(root: u32) -> Vec<u32> {
    let mut children: Vec<(u32, u32)> = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // The parent follows the command name, which may hold spaces and
        // brackets, so the last `)` is what separates the numeric fields.
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let _state = fields.next();
        if let Some(ppid) = fields.next().and_then(|text| text.parse::<u32>().ok()) {
            children.push((pid, ppid));
        }
    }
    let mut found = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for (pid, ppid) in &children {
            if *ppid == parent && !found.contains(pid) {
                found.push(*pid);
                frontier.push(*pid);
            }
        }
    }
    found
}

fn push_stderr(buffer: &mut String, text: &str) {
    if buffer.len() >= MAX_STDERR {
        return;
    }
    buffer.push_str(text);
    if buffer.len() > MAX_STDERR {
        let mut end = MAX_STDERR;
        while !buffer.is_char_boundary(end) {
            end -= 1;
        }
        buffer.truncate(end);
        buffer.push_str("\n[stderr truncated]\n");
    }
}

fn shorten(text: &str) -> String {
    const LIMIT: usize = 200;
    if text.len() <= LIMIT {
        return text.to_owned();
    }
    let mut end = LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

fn validate_job(job: &str) -> Result<String, PrepareError> {
    if job.is_empty() || job.len() > 128 {
        return Err(PrepareError::Usage(
            "the worker job must be a non-empty identifier of at most 128 characters".to_owned(),
        ));
    }
    if !job
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
    {
        return Err(PrepareError::Usage(format!(
            "the worker job `{job}` may only contain letters, digits, `-`, `_` and `.`"
        )));
    }
    Ok(job.to_owned())
}

fn validate_lease_token(token: &str) -> Result<String, PrepareError> {
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return Err(PrepareError::Usage(
            "the lease token must be a non-empty value without whitespace".to_owned(),
        ));
    }
    Ok(token.to_owned())
}

fn validate_model(model: &str) -> Result<String, PrepareError> {
    if model.is_empty() || model.chars().any(|character| character.is_whitespace()) {
        return Err(PrepareError::Usage(
            "the worker model must be a non-empty provider/model value without whitespace"
                .to_owned(),
        ));
    }
    Ok(model.to_owned())
}

fn validate_binary(binary: &str) -> Result<String, PrepareError> {
    if binary.is_empty() {
        return Err(PrepareError::Usage(
            "the worker binary must not be empty".to_owned(),
        ));
    }
    Ok(binary.to_owned())
}

fn validate_prompt(prompt: &Path) -> Result<PathBuf, PrepareError> {
    let metadata = fs::metadata(prompt).map_err(|error| {
        PrepareError::Usage(format!(
            "cannot read the worker prompt file `{}`: {error}",
            prompt.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(PrepareError::Usage(format!(
            "the worker prompt `{}` is not a file",
            prompt.display()
        )));
    }
    fs::canonicalize(prompt).map_err(|error| {
        PrepareError::Usage(format!(
            "cannot resolve the worker prompt file `{}`: {error}",
            prompt.display()
        ))
    })
}

fn validate_extension(extension: &Path) -> Result<PathBuf, PrepareError> {
    if extension.as_os_str().is_empty() {
        return Err(PrepareError::Usage(
            "the worker extension path must not be empty".to_owned(),
        ));
    }
    Ok(extension.to_path_buf())
}

/// The owned package's worker module for a role, used when the caller does not
/// name an extension explicitly.
fn default_extension(role: &str) -> PathBuf {
    let module = match role {
        "rg-router" => "router",
        "lens-reviewer" => "reviewer",
        "rg-map" | "rg-hunt" => "scanner",
        "rg-verify" => "verifier",
        _ => "worker",
    };
    PathBuf::from("integrations/pi/workers").join(format!("{module}.ts"))
}

/// An agent directory name unique to this run, kept inside the worker store.
fn agent_name(job: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!("{job}-{}-{nanos:x}", std::process::id())
}
