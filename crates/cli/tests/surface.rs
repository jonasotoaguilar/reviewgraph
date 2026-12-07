//! End-to-end behaviour of `reviewgraph surface`: the attack surface inventory of one
//! committed tree, its five lanes, its provenance, and the coverage labels projected from the
//! store's own coverage and finding rows.
//!
//! Every fixture is a real Git repository. Nothing below starts a Pi session or calls a model;
//! every expectation reads the envelope the command printed, or the human report.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git is available");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("git stdout is UTF-8")
}

fn commit(repo: &Path, message: &str) -> String {
    git(repo, &["add", "-A"]);
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            message,
        ],
    );
    git(repo, &["rev-parse", "HEAD"]).trim().to_owned()
}

fn write(repo: &Path, path: &str, contents: &str) {
    write_bytes(repo, path, contents.as_bytes());
}

fn write_bytes(repo: &Path, path: &str, contents: &[u8]) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    fs::write(path, contents).expect("write fixture file");
}

fn run(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .current_dir(repo)
        .args(args)
        .output()
        .expect("reviewgraph binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

fn envelope(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("stdout is one JSON object")
}

/// A repository with one route, one sink, one configuration file and one document, and a
/// worktree that differs from its commit.
fn inventory_repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/api/routes.ts",
        "import { handler } from \"./handler\";\nexport const app = express();\nrouter.get(\"/orders\", handler);\n",
    );
    write(
        repo,
        "src/db/query.ts",
        "export function load(id: string) {\n  return client.query(`select * from orders where id = ${id}`);\n}\n",
    );
    write(repo, "config/app.json", "{\"debug\": true}\n");
    write(repo, "README.md", "# fixture\n");
    commit(repo, "base");
    // The worktree gains a route the commit does not carry: an inventory that reads the
    // worktree would show it.
    write(
        repo,
        "src/api/routes.ts",
        "import { handler } from \"./handler\";\nexport const app = express();\nrouter.get(\"/orders\", handler);\nrouter.post(\"/uncommitted\", handler);\n",
    );
    dir
}

/// The data of one `surface` run.
fn surface(repo: &Path, args: &[&str]) -> Value {
    let mut arguments = vec!["surface", "--json"];
    arguments.extend_from_slice(args);
    let output = run(repo, &arguments);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], true, "{body}");
    body["data"].clone()
}

fn lane<'a>(data: &'a Value, name: &str) -> &'a Value {
    data["lanes"]
        .as_array()
        .expect("lanes are an array")
        .iter()
        .find(|lane| lane["lane"] == name)
        .unwrap_or_else(|| panic!("lane `{name}` is present: {data}"))
}

fn units<'a>(data: &'a Value, name: &str) -> &'a Vec<Value> {
    lane(data, name)["units"]
        .as_array()
        .expect("a lane carries its units")
}

/// The unit of one lane sitting at `path`.
fn unit_at<'a>(data: &'a Value, lane_name: &str, path: &str) -> &'a Value {
    units(data, lane_name)
        .iter()
        .find(|unit| unit["path"] == path)
        .unwrap_or_else(|| panic!("lane `{lane_name}` holds a unit at `{path}`: {data}"))
}

/// The label of one coverage row of a unit.
fn row_label<'a>(unit: &'a Value, check: &str) -> &'a str {
    unit["coverage"]["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|row| row["check"] == check)
        .unwrap_or_else(|| panic!("the unit holds a row for `{check}`: {unit}"))["label"]
        .as_str()
        .expect("a row label")
}

fn only_unit<'a>(data: &'a Value, name: &str) -> &'a Value {
    let units = units(data, name);
    assert_eq!(units.len(), 1, "the lane holds one unit: {units:?}");
    &units[0]
}

/// A repository whose candidate changes one file so that it holds a sink, with the analysis
/// modules run at the pinned head.
struct SinkFixture {
    dir: tempfile::TempDir,
    candidate: String,
    /// The commit that introduced the sink, which is the candidate's head when the fixture is
    /// built and stops being it once the branch moves.
    head: String,
}

fn sink_fixture() -> SinkFixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/db/query.ts",
        "export function load(id: string) {\n  return run(id);\n}\n",
    );
    let base = commit(repo, "base");
    write(
        repo,
        "src/db/query.ts",
        "export function load(id: string) {\n  return client.query(`select * from orders where id = ${id}`);\n}\n",
    );
    let head = commit(repo, "add the query");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let analyzed = run(
        repo,
        &["analysis", "run", "--candidate", &candidate, "--json"],
    );
    assert_eq!(analyzed.status.code(), Some(0), "{}", stderr(&analyzed));
    SinkFixture {
        dir,
        candidate,
        head,
    }
}

/// A repository whose candidate adds one exported request handler.
struct HandlerFixture {
    dir: tempfile::TempDir,
    candidate: String,
    head: String,
}

fn handler_fixture() -> HandlerFixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/base.ts", "export const base = 1;\n");
    let base = commit(repo, "base");
    write(
        repo,
        "src/api/route.ts",
        "export function GET(request: Request) {\n  return new Response(\"ok\");\n}\n",
    );
    let head = commit(repo, "add the handler");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    HandlerFixture {
        dir,
        candidate,
        head,
    }
}

/// The four security checks that declare the `entrypoints` scope the identity lane is about,
/// in catalog order.
const IDENTITY_CHECKS: [&str; 4] = [
    "security/authentication",
    "security/session_security",
    "security/authorization",
    "security/tenant_isolation",
];

/// Record one judgement of the fixture candidate through the public coverage command.
fn record(fixture: &HandlerFixture, check: &str, outcome: &str, extra: &[&str]) -> Output {
    let mut arguments = vec![
        "coverage",
        "record",
        "--candidate",
        &fixture.candidate,
        "--check",
        check,
        "--outcome",
        outcome,
        "--commit",
        &fixture.head,
        "--evidence",
        "identity-paths",
    ];
    arguments.extend_from_slice(extra);
    arguments.push("--json");
    run(fixture.dir.path(), &arguments)
}

/// Rule (a): entry points and sinks, with provenance, grouped by subsystem, from the commit.
#[test]
fn the_inventory_lists_entry_points_and_sinks_with_provenance_from_committed_content() {
    let dir = inventory_repository();
    let data = surface(dir.path(), &["--ref", "HEAD"]);

    assert_eq!(data["provenance"], "repository_mapping");
    assert_eq!(
        data["lanes"]
            .as_array()
            .expect("lanes")
            .iter()
            .map(|lane| lane["lane"].as_str().expect("lane name"))
            .collect::<Vec<_>>(),
        [
            "entry_points",
            "trust_boundaries",
            "access_controls",
            "sinks",
            "security_configuration"
        ],
        "the five lanes are present, in FR-24's order"
    );

    let route = only_unit(&data, "entry_points");
    assert_eq!(route["kind"], "route");
    assert_eq!(route["path"], "src/api/routes.ts");
    assert_eq!(
        route["line_start"],
        json!(3),
        "the committed route line, not the worktree's fourth line"
    );
    assert_eq!(route["subsystem"], "src/api");
    assert_eq!(route["provenance"], "repository_mapping");
    assert!(
        route["shape"]
            .as_str()
            .expect("shape")
            .contains("router.get("),
        "{route}"
    );
    assert_eq!(
        route["checks"].as_array().expect("checks").len(),
        4,
        "the identity checks whose records declare the entrypoints scope"
    );

    let sink = only_unit(&data, "sinks");
    assert_eq!(sink["kind"], "sink");
    assert_eq!(sink["path"], "src/db/query.ts");
    assert_eq!(sink["line_start"], json!(2));
    assert_eq!(sink["subsystem"], "src/db");
    assert_eq!(sink["rule"], "rules/js/sql_injection/interpolated_query");
    assert_eq!(sink["check"], "security/sql_injection");
    assert_eq!(sink["checks"], json!(["security/sql_injection"]));
    assert!(
        !stdout(&run(dir.path(), &["surface", "--ref", "HEAD"])).contains("uncommitted"),
        "no line text is reported, and the worktree never participates"
    );

    let configuration = only_unit(&data, "security_configuration");
    assert_eq!(configuration["kind"], "configuration_file");
    assert_eq!(configuration["path"], "config/app.json");
    assert_eq!(configuration["provenance"], "repository_mapping");

    for unit in data["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .flat_map(|lane| lane["units"].as_array().expect("units"))
    {
        assert_eq!(
            unit["provenance"], "repository_mapping",
            "every entry states the read that produced it: {unit}"
        );
    }

    // Grouped by subsystem, the route and the sink sit in different groups.
    assert_ne!(route["subsystem"], sink["subsystem"]);

    // The human report says the same thing, provenance included.
    let human = run(dir.path(), &["surface", "--ref", "HEAD"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(text.contains("provenance repository_mapping"), "{text}");
    assert!(text.contains("lane sinks"), "{text}");
    assert!(text.contains("subsystem src/api"), "{text}");
    assert!(text.contains("src/db/query.ts:2"), "{text}");
}

/// Rule (b): an empty lane keeps its place with a reason, and is never silently dropped.
#[test]
fn an_empty_lane_is_shown_with_its_reason() {
    let dir = inventory_repository();
    let data = surface(dir.path(), &["--ref", "HEAD"]);

    let boundaries = lane(&data, "trust_boundaries");
    assert!(
        boundaries["units"].as_array().expect("units").is_empty(),
        "the fixture declares no middleware: {boundaries}"
    );
    let reason = boundaries["reason"]
        .as_str()
        .expect("an empty lane states why it is empty");
    assert!(
        reason.contains("trust-boundary declaration"),
        "the reason names what the pass looked for: {reason}"
    );
    assert!(
        reason.contains("empty, not unreported"),
        "the reason says the lane is empty rather than missing: {reason}"
    );

    let controls = lane(&data, "access_controls");
    assert!(controls["units"].as_array().expect("units").is_empty());
    assert!(
        controls["reason"]
            .as_str()
            .expect("an empty lane states why it is empty")
            .contains("access-control declaration")
    );

    // A lane with entries states no reason, so the field distinguishes the two cases.
    assert_eq!(lane(&data, "sinks")["reason"], Value::Null);

    // Both lanes are in the human report, with their reasons.
    let text = stdout(&run(dir.path(), &["surface", "--ref", "HEAD"]));
    assert!(
        text.contains("lane trust_boundaries empty: no trust-boundary declaration"),
        "{text}"
    );
    assert!(
        text.contains("lane access_controls empty: no access-control declaration"),
        "{text}"
    );
}

/// Rule (c): the label is a projection. A unit with an open finding reads `finding` even when
/// its own check has gone stale, and the stale count is still shown beside it.
#[test]
fn a_unit_with_an_open_finding_reads_finding_even_with_stale_checks() {
    let fixture = sink_fixture();
    let current = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    let sink = only_unit(&current, "sinks");
    assert_eq!(sink["coverage"]["label"], "finding");
    assert_eq!(sink["coverage"]["open_findings"], json!(1));
    assert_eq!(sink["coverage"]["failed_checks"], json!(1));
    assert_eq!(sink["coverage"]["stale_checks"], json!(0));
    let rows = sink["coverage"]["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["check"], "security/sql_injection");
    assert_eq!(rows[0]["label"], "failed");
    assert_eq!(rows[0]["state"], "current");

    // Moving the branch head invalidates the judgement the finding rests on, and leaves the
    // finding itself open.
    write(
        fixture.dir.path(),
        "src/other.ts",
        "export const other = 1;\n",
    );
    commit(fixture.dir.path(), "move the head");
    let moved = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    let sink = only_unit(&moved, "sinks");
    assert_eq!(
        sink["coverage"]["label"], "finding",
        "finding outranks stale in the one-color precedence: {sink}"
    );
    assert_eq!(
        sink["coverage"]["stale_checks"],
        json!(1),
        "the stale check is still counted, not hidden behind the finding: {sink}"
    );
    assert_eq!(sink["coverage"]["open_findings"], json!(1));
    assert_eq!(sink["coverage"]["failed_checks"], json!(0));
    let rows = sink["coverage"]["rows"].as_array().expect("rows");
    assert_eq!(rows[0]["label"], "stale");
    assert_eq!(rows[0]["state"], "stale");
    assert!(
        rows[0]["stale_reason"]
            .as_str()
            .expect("a stale row names what moved")
            .contains("source code changed"),
        "{}",
        rows[0]
    );
    // Precedence is documented, and `stale` outranks `unverified` on a unit with both.
    assert_eq!(
        moved["coverage"]["stale_rows"],
        json!(1),
        "the report counts the row it displayed"
    );
}

/// Rule (d): `verified` needs every required scoped check complete and no unresolved finding.
#[test]
fn verified_needs_every_applicable_check_and_shows_the_one_that_is_short() {
    let fixture = handler_fixture();
    for check in &IDENTITY_CHECKS[..3] {
        let recorded = record(&fixture, check, "passed", &[]);
        assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    }
    let short = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    let handler = only_unit(&short, "entry_points");
    assert_eq!(handler["kind"], "handler_export");
    assert_eq!(
        handler["checks"].as_array().expect("checks").len(),
        4,
        "four identity checks apply to one handler"
    );
    assert_eq!(handler["coverage"]["verified_checks"], json!(3));
    assert_eq!(handler["coverage"]["unverified_checks"], json!(1));
    assert_eq!(
        handler["coverage"]["label"], "unverified",
        "three of four checks is not verified: {handler}"
    );

    let recorded = record(&fixture, IDENTITY_CHECKS[3], "passed", &[]);
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    let complete = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    let handler = only_unit(&complete, "entry_points");
    assert_eq!(handler["coverage"]["verified_checks"], json!(4));
    assert_eq!(handler["coverage"]["unverified_checks"], json!(0));
    assert_eq!(handler["coverage"]["label"], "verified");
    assert_eq!(complete["coverage"]["clean_current_units"], json!(1));
    assert_eq!(complete["coverage"]["evaluated_units"], json!(1));
}

/// Rule (e): `not_applicable` needs a rationale, and is excluded from the denominator when it
/// has one instead of counting as a pass.
#[test]
fn not_applicable_needs_a_rationale_and_is_excluded_from_the_denominator() {
    let fixture = handler_fixture();
    let refused = record(&fixture, IDENTITY_CHECKS[0], "not_applicable", &[]);
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    let body = envelope(&refused);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    assert!(
        stderr(&refused).contains("missing_reason")
            && stderr(&refused).contains("security/authentication"),
        "the refusal names the check and the statement it owes: {}",
        stderr(&refused)
    );
    let untouched = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    assert_eq!(
        untouched["coverage"]["excluded_rows"],
        json!(0),
        "a refused statement writes nothing"
    );

    for check in &IDENTITY_CHECKS {
        let recorded = record(
            &fixture,
            check,
            "not_applicable",
            &["--reason", "the handler this check reads is not added here"],
        );
        assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    }
    let data = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    let handler = only_unit(&data, "entry_points");
    assert_eq!(handler["coverage"]["excluded_checks"], json!(4));
    assert_eq!(handler["coverage"]["verified_checks"], json!(0));
    assert_eq!(handler["coverage"]["label"], "excluded");
    let rows = handler["coverage"]["rows"].as_array().expect("rows");
    assert!(
        rows.iter().all(|row| row["label"] == "not_applicable"
            && row["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("not added here"))),
        "each excluded row keeps its rationale: {rows:?}"
    );
    assert_eq!(data["coverage"]["excluded_units"], json!(1));
    assert_eq!(
        data["coverage"]["denominator_units"],
        json!(0),
        "a unit whose every check does not apply is out of the denominator"
    );
    assert_eq!(data["coverage"]["verified_rows"], json!(0));
    assert_eq!(data["coverage"]["clean_current_units"], json!(0));
}

/// Rule (f): evaluated coverage and clean-current coverage are separate numbers, and a fixture
/// exists in which they differ.
#[test]
fn evaluated_and_clean_current_coverage_are_reported_apart() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/db/query.ts",
        "export function load(id: string) {\n  return run(id);\n}\n",
    );
    // A configuration path the change never touches: it is in the tree, not in the delta.
    write(repo, "config/app.json", "{\"debug\": true}\n");
    let base = commit(repo, "base");
    write(
        repo,
        "src/db/query.ts",
        "export function load(id: string) {\n  return client.query(`select * from orders where id = ${id}`);\n}\n",
    );
    write(
        repo,
        "src/api/route.ts",
        "export function GET(request: Request) {\n  return new Response(\"ok\");\n}\n",
    );
    let head = commit(repo, "the change");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let analyzed = run(
        repo,
        &["analysis", "run", "--candidate", &candidate, "--json"],
    );
    assert_eq!(analyzed.status.code(), Some(0), "{}", stderr(&analyzed));
    let fixture = HandlerFixture {
        dir,
        candidate: candidate.clone(),
        head: head.clone(),
    };
    for check in &IDENTITY_CHECKS {
        let recorded = record(&fixture, check, "passed", &[]);
        assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    }

    let data = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &candidate],
    );
    let coverage = &data["coverage"];
    assert_eq!(
        coverage["discovered_units"],
        json!(3),
        "a sink, a handler and a configuration path are discovered: {data}"
    );
    assert_eq!(coverage["denominator_units"], json!(3));
    assert_eq!(coverage["excluded_units"], json!(0));
    assert_eq!(
        coverage["evaluated_units"],
        json!(2),
        "the failed sink check and the passed handler checks were both evaluated"
    );
    assert_eq!(
        coverage["clean_current_units"],
        json!(1),
        "only the handler is clean: a supported finding is evaluated and not clean"
    );
    assert_ne!(coverage["evaluated_units"], coverage["clean_current_units"]);
    assert_eq!(coverage["failed_rows"], json!(1));
    assert_eq!(coverage["verified_rows"], json!(4));
    assert_eq!(
        coverage["unverified_rows"],
        json!(7),
        "the configuration path has no judgement covering it"
    );

    // The human report prints both, so a reader never sees one share alone.
    let text = stdout(&run(
        fixture.dir.path(),
        &["surface", "--ref", "HEAD", "--candidate", &candidate],
    ));
    assert!(
        text.contains("evaluated 2 (66%) of 3; clean-current 1 (33%) of 3"),
        "{text}"
    );
}

/// Rule (g): provenance is never stronger than the read. A pass limited to one subsystem is a
/// `partial_scan`, and nothing in this cut records `full_scan`.
#[test]
fn provenance_is_never_stronger_than_what_was_read() {
    let dir = inventory_repository();
    let whole = surface(dir.path(), &["--ref", "HEAD"]);
    assert_eq!(whole["provenance"], "repository_mapping");
    assert_ne!(
        whole["provenance"], "full_scan",
        "a structural map ran no checks and never claims a full scan"
    );

    let scoped = surface(dir.path(), &["--ref", "HEAD", "--scope", "src/api"]);
    assert_eq!(scoped["scope"], "src/api");
    assert_eq!(
        scoped["provenance"], "partial_scan",
        "a pass that read one subsystem read part of the tree"
    );
    let scoped_units: Vec<&Value> = scoped["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .flat_map(|lane| lane["units"].as_array().expect("units"))
        .collect();
    assert!(
        !scoped_units.is_empty(),
        "the scoped pass still finds the route"
    );
    for unit in &scoped_units {
        assert_eq!(unit["provenance"], "partial_scan", "{unit}");
        assert_eq!(unit["path"], "src/api/routes.ts");
    }
    assert!(
        scoped_units
            .iter()
            .all(|unit| unit["provenance"] != "full_scan"),
        "no entry claims a full scan"
    );

    // A path the pass cannot read is an unknown, and it degrades the provenance instead of
    // disappearing: an unsupported language is not absence.
    let repo = dir.path();
    // Restore the committed text first, so the commit below carries only the new path.
    write(
        repo,
        "src/api/routes.ts",
        "import { handler } from \"./handler\";\nexport const app = express();\nrouter.get(\"/orders\", handler);\n",
    );
    write(repo, "tools/scan.py", "import os\nprint(os.environ)\n");
    commit(repo, "add python");
    let with_unknown = surface(repo, &["--ref", "HEAD"]);
    assert_eq!(with_unknown["provenance"], "partial_scan");
    let unknowns = with_unknown["unknowns"].as_array().expect("unknowns");
    assert_eq!(unknowns.len(), 1);
    assert_eq!(unknowns[0]["kind"], "unsupported_language");
    assert_eq!(unknowns[0]["path"], "tools/scan.py");
    assert_eq!(unknowns[0]["language"], "python");
    assert!(
        unknowns[0]["reason"]
            .as_str()
            .expect("reason")
            .contains("no sink or entry point in it is established"),
        "the unknown says what was not established: {}",
        unknowns[0]
    );
    assert_ne!(
        whole["provenance_reason"], with_unknown["provenance_reason"],
        "the reason states the read, so it moves with the read"
    );
    assert!(
        with_unknown["provenance_reason"]
            .as_str()
            .expect("reason")
            .contains("1 committed path(s)"),
        "the reason names how much the pass left unestablished: {}",
        with_unknown["provenance_reason"]
    );

    // A source path whose text cannot be decoded is unreadable, which is a different
    // statement from absent: it is named, the provenance degrades, and the units the pass
    // did read are still there.
    write_bytes(repo, "src/blob.ts", &[0xff, 0xfe, 0x00, 0x01]);
    commit(repo, "add a blob");
    let unreadable = surface(repo, &["--ref", "HEAD"]);
    assert_eq!(unreadable["provenance"], "partial_scan");
    let unknowns = unreadable["unknowns"].as_array().expect("unknowns");
    let blob = unknowns
        .iter()
        .find(|unknown| unknown["path"] == "src/blob.ts")
        .unwrap_or_else(|| panic!("the unreadable path is named: {unknowns:?}"));
    assert_eq!(blob["kind"], "unreadable_path");
    assert!(
        blob["reason"]
            .as_str()
            .expect("reason")
            .contains("unreadable, which is not the same statement as absent"),
        "{blob}"
    );
    assert_eq!(
        units(&unreadable, "sinks").len(),
        1,
        "a pass that could not read one file still reports the sink it did read"
    );
    assert_eq!(units(&unreadable, "security_configuration").len(), 1);
}

/// Run `surface` and return the exit code, the envelope and the stderr, for a refusal test.
fn refused(repo: &Path, args: &[&str]) -> (Option<i32>, Value, String) {
    let mut arguments = vec!["surface", "--json"];
    arguments.extend_from_slice(args);
    let output = run(repo, &arguments);
    (output.status.code(), envelope(&output), stderr(&output))
}

/// Defect 1: a scope that selects everything, or nothing, is refused and says which rule it
/// broke. The whole tree is the absence of `--scope`, not a scope spelling.
#[test]
fn a_scope_must_be_plain_relative_and_select_something() {
    let dir = inventory_repository();
    let repo = dir.path();

    for scope in ["", "/", "/src"] {
        let (code, body, err) = refused(repo, &["--scope", scope]);
        assert_eq!(code, Some(2), "scope `{scope}` is refused: {err}");
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"]["kind"], "invalid_usage");
        assert!(
            err.contains("--scope"),
            "the refusal names the flag and the way out: {err}"
        );
    }

    let (code, body, err) = refused(repo, &["--scope", "src/absent"]);
    assert_eq!(code, Some(2), "a scope selecting nothing is refused: {err}");
    assert_eq!(body["error"]["kind"], "invalid_usage");
    assert!(
        err.contains("src/absent") && err.contains("selects no committed file"),
        "the refusal names the scope and the commit it selected nothing from: {err}"
    );

    // The whole tree is still reachable: that is the absence of `--scope`.
    let whole = surface(repo, &["--ref", "HEAD"]);
    assert_eq!(whole["provenance"], "repository_mapping");
    assert_eq!(whole["scope"], Value::Null);
}

/// Defect 2: a limited pass never claims it read the repository. An empty lane's reason names
/// the scope it looked in and says the statement is about that scope.
#[test]
fn a_scoped_pass_never_claims_it_read_the_whole_repository() {
    let dir = inventory_repository();
    let scoped = surface(dir.path(), &["--ref", "HEAD", "--scope", "src/api"]);
    let boundaries = lane(&scoped, "trust_boundaries");
    let reason = boundaries["reason"]
        .as_str()
        .expect("the empty lane states why it is empty");
    assert!(
        reason.contains("`src/api`"),
        "the reason names the scope the pass read: {reason}"
    );
    assert!(
        reason.contains("nothing outside it"),
        "the reason says the statement is about the scope and not the repository: {reason}"
    );
    assert!(
        !reason.contains("at this commit"),
        "a scoped pass does not claim the repository was read: {reason}"
    );

    // The unscoped run still makes the repository-wide statement, so the two are distinct.
    let whole = surface(dir.path(), &["--ref", "HEAD"]);
    let reason = lane(&whole, "trust_boundaries")["reason"]
        .as_str()
        .expect("the empty lane states why it is empty");
    assert!(
        reason.contains("at this commit"),
        "the unscoped reason states the repository-wide read: {reason}"
    );
}

/// Defect 3: attachment is exact. A key minted for `prefix:src/leaf#.ts` must never attach to a
/// unit at `src/leaf#.ts`, and both a `#` and a `:` in a path survive the parse.
#[test]
fn a_finding_attaches_only_to_the_exact_path_its_key_names() {
    use reviewgraph_core::native::rules::key_place;

    // The parse itself, pinned for the shapes a path can carry.
    assert_eq!(
        key_place("native:rules:rules/js/sql_injection/interpolated_query:src/leaf#.ts:2-2"),
        Some(("src/leaf#.ts".to_owned(), 2, 2)),
        "a `#` in the path is part of the path"
    );
    assert_eq!(
        key_place("native:rules:rules/js/sql_injection/interpolated_query:prefix:src/leaf#.ts:2-2"),
        Some(("prefix:src/leaf#.ts".to_owned(), 2, 2)),
        "a `:` in the path is part of the path, not a separator the parse drops"
    );
    assert_eq!(
        key_place("native:rules:rules/js/sql_injection/interpolated_query:src/a:1-2:3-3"),
        Some(("src/a:1-2".to_owned(), 3, 3)),
        "the rightmost range decides, so a path may look like one"
    );
    assert_eq!(
        key_place("native:rules:rules/js/not_a_rule/src/leaf.ts:2-2"),
        None,
        "a key naming no catalog rule is no evidence of a place"
    );

    // And the behaviour: two files, each with a unit on its own line 2, and one finding.
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/base.ts", "export const base = 1;\n");
    let base = commit(repo, "base");
    write(
        repo,
        "src/leaf#.ts",
        "export function load(id: string) {\n  router.get(\"/x\", handler);\n  return client.query(`select ${id}`);\n}\n",
    );
    write(
        repo,
        "prefix:src/leaf#.ts",
        "export const prefix = 1;\nconst rows = client.query(`select ${id}`);\n",
    );
    commit(repo, "add both files");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let analyzed = run(
        repo,
        &["analysis", "run", "--candidate", &candidate, "--json"],
    );
    assert_eq!(analyzed.status.code(), Some(0), "{}", stderr(&analyzed));

    let data = surface(repo, &["--ref", "HEAD", "--candidate", &candidate]);
    let entry = units(&data, "entry_points")
        .iter()
        .find(|unit| unit["path"] == "src/leaf#.ts")
        .unwrap_or_else(|| panic!("the route in `src/leaf#.ts` is a unit: {data}"));
    assert_eq!(entry["line_start"], json!(2));
    assert_eq!(
        entry["coverage"]["open_findings"],
        json!(0),
        "the finding keyed to `prefix:src/leaf#.ts` attaches to no unit in `src/leaf#.ts`: {entry}"
    );

    let colon = units(&data, "sinks")
        .iter()
        .find(|unit| unit["path"] == "prefix:src/leaf#.ts")
        .unwrap_or_else(|| panic!("the sink in the colon path is a unit: {data}"));
    assert_eq!(colon["line_start"], json!(2));
    assert_eq!(
        colon["coverage"]["open_findings"],
        json!(1),
        "its own finding attaches to it: {colon}"
    );

    let sharp = units(&data, "sinks")
        .iter()
        .find(|unit| unit["path"] == "src/leaf#.ts")
        .unwrap_or_else(|| panic!("the sink in the `#` path is a unit: {data}"));
    assert_eq!(sharp["line_start"], json!(3));
    assert_eq!(
        sharp["coverage"]["open_findings"],
        json!(1),
        "its own finding attaches to it: {sharp}"
    );
    assert_eq!(
        sharp["coverage"]["rows"][0]["label"], "failed",
        "the rules judgement on the declaration in `src/leaf#.ts` covers its units: the `#`\
         separator does not truncate the file half: {sharp}"
    );
}

/// Defect 4: the code-only reading applies to the entry-point, boundary and control shapes. A
/// shape in a comment or inside a string literal is text; code after a string on the same line
/// is still code.
#[test]
fn an_entry_point_shape_in_a_comment_or_a_string_is_not_an_entry_point() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/app.ts",
        "export const t = 1;\n\
         // router.get(\"/commented\", handler);\n\
         const route = \"app.get(\\\"/string\\\")\";\n\
         /* router.post(\"/block\", handler);\n\
            app.use(\"/middleware\"); */\n\
         const control = \"requireAuth()\";\n\
         router.get(\"/real\", handler);\n\
         const wrap = \"x\"; router.put(\"/after\", handler);\n",
    );
    commit(repo, "base");

    let data = surface(repo, &["--ref", "HEAD"]);
    let entries = units(&data, "entry_points");
    let lines: Vec<i64> = entries
        .iter()
        .map(|unit| unit["line_start"].as_i64().expect("a line"))
        .collect();
    assert_eq!(
        lines,
        [7, 8],
        "only the two code lines are entry points: {entries:?}"
    );
    assert!(
        entries.iter().all(|unit| unit["kind"] == "route"),
        "a commented-out route is not a route: {entries:?}"
    );
    assert!(
        lane(&data, "trust_boundaries")["units"]
            .as_array()
            .expect("units")
            .is_empty(),
        "a middleware call inside a block comment is not a boundary: {data}"
    );
    assert!(
        lane(&data, "access_controls")["units"]
            .as_array()
            .expect("units")
            .is_empty(),
        "a control name inside a string literal is not a control: {data}"
    );
}

/// Defect 5: a current `inconclusive` judgement is an evaluation with an outcome. It counts as
/// evaluated and never as clean.
#[test]
fn an_inconclusive_current_judgement_counts_as_evaluated_and_is_never_clean() {
    let fixture = handler_fixture();
    for check in &IDENTITY_CHECKS {
        let recorded = record(
            &fixture,
            check,
            "inconclusive",
            &["--missing", "the identity paths were not readable"],
        );
        assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    }
    let data = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    let handler = only_unit(&data, "entry_points");
    assert_eq!(handler["coverage"]["inconclusive_checks"], json!(4));
    assert_eq!(handler["coverage"]["verified_checks"], json!(0));
    assert_eq!(
        handler["coverage"]["label"], "unverified",
        "inconclusive is a gap in the four labels: {handler}"
    );
    assert_eq!(
        data["coverage"]["evaluated_units"],
        json!(1),
        "a current judgement with any outcome is an evaluation: {data}"
    );
    assert_eq!(
        data["coverage"]["clean_current_units"],
        json!(0),
        "an inconclusive judgement is never clean: {data}"
    );
    assert_eq!(data["coverage"]["inconclusive_rows"], json!(4));
}

/// Defect 6: a judgement that cites the unit's own path covers it; a judgement that only
/// declares the unit's kind does not. Both halves, in one fixture.
#[test]
fn a_path_exact_citation_covers_its_unit_and_a_kind_only_judgement_does_not() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "settings/site.toml", "[site]\nname = \"x\"\n");
    write(repo, "config/app.json", "{\"debug\": true}\n");
    write(repo, "src/base.ts", "export const base = 1;\n");
    let base = commit(repo, "base");
    write(repo, "src/changed.ts", "export const changed = 1;\n");
    let head = commit(repo, "change");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();

    let record_path = |evidence: &[&str]| {
        let mut arguments = vec![
            "coverage",
            "record",
            "--candidate",
            &candidate,
            "--check",
            "security/security_configuration",
            "--outcome",
            "passed",
            "--commit",
            &head,
        ];
        for id in evidence {
            arguments.push("--evidence");
            arguments.push(id);
        }
        arguments.push("--json");
        run(repo, &arguments)
    };

    // Kind-only: the judgement declares the configuration class and cites no path.
    let kind_only = record_path(&["assets-and-config"]);
    assert_eq!(kind_only.status.code(), Some(0), "{}", stderr(&kind_only));
    let data = surface(repo, &["--ref", "HEAD", "--candidate", &candidate]);
    let site = unit_at(&data, "security_configuration", "settings/site.toml");
    assert_eq!(
        site["coverage"]["verified_checks"],
        json!(0),
        "a declared kind is not read scope: {site}"
    );
    assert_eq!(
        row_label(site, "security/security_configuration"),
        "unverified",
        "the kind-only judgement does not cover the file: {site}"
    );

    // Exact-path: the same check, citing this file at the judged commit.
    let exact = record_path(&["assets-and-config", &format!("{head}:settings/site.toml")]);
    assert_eq!(exact.status.code(), Some(0), "{}", stderr(&exact));
    let data = surface(repo, &["--ref", "HEAD", "--candidate", &candidate]);
    let site = unit_at(&data, "security_configuration", "settings/site.toml");
    assert_eq!(
        row_label(site, "security/security_configuration"),
        "verified",
        "the citation names this file, so the judgement is about it: {site}"
    );
    assert_eq!(site["coverage"]["verified_checks"], json!(1));
    let other = unit_at(&data, "security_configuration", "config/app.json");
    assert_eq!(
        other["coverage"]["verified_checks"],
        json!(0),
        "a citation of one path covers no other path: {other}"
    );
    assert!(
        other["coverage"]["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .all(|row| row["label"] == "unverified"),
        "the kind is not promoted to a read: {other}"
    );
}

/// Defect 7: outside any repository the failure is a Git failure (5), not an unresolved
/// reference (2). Inside one, an unresolved reference stays invalid usage.
#[test]
fn a_directory_that_is_not_a_repository_is_a_runtime_failure() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let (code, body, err) = refused(dir.path(), &["--ref", "HEAD"]);
    assert_eq!(
        code,
        Some(5),
        "no repository is a Git failure, not an unresolved ref: {err}"
    );
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "runtime_failure");
    assert!(
        err.to_lowercase().contains("repository") || err.contains("git"),
        "the failure says what could not be opened: {err}"
    );

    let dir = inventory_repository();
    let (code, body, err) = refused(dir.path(), &["--ref", "does-not-exist"]);
    assert_eq!(
        code,
        Some(2),
        "an unresolved reference stays invalid usage: {err}"
    );
    assert_eq!(body["error"]["kind"], "invalid_usage");
}

/// Defect 8: a refused read leaves no store behind. The candidate is looked up before the store
/// is opened, so a repository that never had one does not gain one from a failure.
#[test]
fn refusing_an_unknown_candidate_leaves_no_store_behind() {
    let dir = inventory_repository();
    let repo = dir.path();
    let (code, body, err) = refused(repo, &["--candidate", "no-such-candidate"]);
    assert_eq!(code, Some(2), "{}", err);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    assert!(
        !repo.join(".git/reviewgraph").exists(),
        "a failing read created the store: {}",
        repo.join(".git/reviewgraph").display()
    );
}

/// Defect 9: when the rows are blocked for a ref, nothing attaches either. Attachment is the
/// same evidence claim the row refused.
#[test]
fn nothing_attaches_when_the_ref_is_not_the_candidates_head() {
    let fixture = sink_fixture();
    // Move the branch past the commit the sink is at, so the sink's tree is reachable only by
    // the explicit ref and the candidate's pinned head is another commit.
    write(
        fixture.dir.path(),
        "src/other.ts",
        "export const other = 1;\n",
    );
    commit(fixture.dir.path(), "move the head");

    let data = surface(
        fixture.dir.path(),
        &["--ref", &fixture.head, "--candidate", &fixture.candidate],
    );
    assert_eq!(data["coverage"]["at_ref"], false);
    let sink = only_unit(&data, "sinks");
    assert_eq!(
        sink["coverage"]["open_findings"],
        json!(0),
        "a finding attaches to nothing when its evidence describes another tree: {sink}"
    );
    assert_eq!(
        data["coverage"]["attached_findings"],
        json!(0),
        "the report counts no attachment: {data}"
    );
    assert_eq!(
        data["coverage"]["unattached_findings"],
        json!(1),
        "the finding is still reported, as unattached: {data}"
    );
    assert_eq!(
        data["coverage"]["unattached"][0]["state"], "open",
        "the unattached finding is the open one: {data}"
    );
}

/// Defect 8, round 2: a refusal leaves an existing store exactly as it found it, in either
/// journal mode, and a successful read still opens it for writing.
#[test]
fn a_refused_candidate_leaves_an_existing_store_byte_identical() {
    let fixture = handler_fixture();
    let store = reviewgraph_storage::database_path(fixture.dir.path()).expect("resolve the store");
    assert!(
        store.exists(),
        "the fixture opened a candidate, so a store exists"
    );

    // A store left in WAL mode, as every successful run leaves it: a refusal changes no byte of
    // the database file. A read-only handle may create the shared-memory index beside a
    // write-ahead-log store; the file itself is what a refusal owes.
    let before = fs::read(&store).expect("read the store");
    let (code, body, err) = refused(fixture.dir.path(), &["--candidate", "no-such-candidate"]);
    assert_eq!(code, Some(2), "{err}");
    assert_eq!(body["error"]["kind"], "invalid_usage");
    assert!(
        fs::read(&store).expect("read the store") == before,
        "a refused command changed a WAL store's bytes"
    );

    // The verifier's repro: a schema-17 store forced into DELETE journal mode. Opening it
    // read-write would switch it back to WAL and rewrite the file; a refusal must not.
    {
        let connection = rusqlite::Connection::open(&store).expect("open the store");
        let mode: String = connection
            .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
            .expect("force DELETE journal mode");
        assert_eq!(mode.to_ascii_lowercase(), "delete");
    }
    let before = fs::read(&store).expect("read the store");
    let (code, body, err) = refused(fixture.dir.path(), &["--candidate", "no-such-candidate"]);
    assert_eq!(code, Some(2), "{err}");
    assert_eq!(body["error"]["kind"], "invalid_usage");
    assert!(
        fs::read(&store).expect("read the store") == before,
        "a refused command changed a DELETE-mode store's bytes"
    );
    for suffix in ["-wal", "-shm"] {
        let sidecar = std::path::PathBuf::from(format!("{}{suffix}", store.display()));
        assert!(
            !sidecar.exists(),
            "a refused command left a sidecar behind: {}",
            sidecar.display()
        );
    }
    let connection = rusqlite::Connection::open(&store).expect("open the store");
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("read the journal mode");
    assert_eq!(
        mode.to_ascii_lowercase(),
        "delete",
        "the refusal left the store in the mode it found it in"
    );
    drop(connection);

    // A successful read is work: it opens the store read-write, which is what puts a store back
    // in the mode the store documents, so the command is not read-only.
    let data = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    assert_eq!(data["coverage"]["candidate_id"], json!(fixture.candidate));
    let connection = rusqlite::Connection::open(&store).expect("open the store");
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("read the journal mode");
    assert_eq!(
        mode.to_ascii_lowercase(),
        "wal",
        "a successful read still opens the store for writing"
    );
}
