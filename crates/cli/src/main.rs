//! `reviewgraph` command line: committed-tree impact reports for one candidate.
//!
//! Human-readable output is the default. `--json` emits one stable envelope on
//! stdout; every failure message also goes to stderr. Request ids are generated
//! from the invocation clock and process id, so no UUID dependency is needed.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Parser, Subcommand};
use reviewgraph_core::{ChangeImpact, ReachGapReason, SymbolChange, read_committed_sources};
use serde::Serialize;

/// The envelope schema version emitted by `--json`.
const SCHEMA_VERSION: u32 = 1;

/// Committed file extensions the structural index reads.
const EXTENSIONS: &[&str] = &["ts", "tsx"];

const EXIT_INVALID_USAGE: u8 = 2;
const EXIT_RUNTIME_FAILURE: u8 = 5;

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
    let Command::Impact(args) = cli.command;
    match report(&args) {
        Ok(report) => {
            if args.json {
                print_json(&report);
            } else {
                print_human(&report.data);
            }
            ExitCode::SUCCESS
        }
        Err(failure) => {
            if args.json {
                print_json_failure(failure.kind, &failure.message);
            }
            eprintln!("{}", failure.message);
            ExitCode::from(failure.code)
        }
    }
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
        read_committed_sources(&args.repo, &args.base, EXTENSIONS).map_err(Failure::runtime)?;
    let head_sources =
        read_committed_sources(&args.repo, &args.head, EXTENSIONS).map_err(Failure::runtime)?;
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

fn print_json(report: &Report) {
    let envelope = Envelope {
        schema_version: SCHEMA_VERSION,
        ok: true,
        data: Some(&report.data),
        warnings: &report.warnings,
        error: None,
        request_id: request_id(),
    };
    println!(
        "{}",
        serde_json::to_string(&envelope).expect("the impact envelope is serializable")
    );
}

fn print_json_failure(kind: &'static str, message: &str) {
    let envelope = Envelope::<&ImpactData> {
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
}

impl Failure {
    fn invalid_usage(message: String) -> Self {
        Self {
            kind: "invalid_usage",
            message,
            code: EXIT_INVALID_USAGE,
        }
    }

    fn runtime(error: reviewgraph_core::Error) -> Self {
        Self {
            kind: "runtime_failure",
            message: error.to_string(),
            code: EXIT_RUNTIME_FAILURE,
        }
    }
}

#[derive(Serialize)]
struct Envelope<'a, T> {
    schema_version: u32,
    ok: bool,
    data: Option<T>,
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
struct Warning {
    kind: &'static str,
    reason: &'static str,
    count: usize,
}
