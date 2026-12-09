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
/// journal mode, and so does a successful read.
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

    // And a successful read is not a write either: the projection is computed through a
    // connection that cannot convert the store, so the store it read is still in DELETE mode,
    // byte-identical, with no sidecar beside it.
    let successful_before = fs::read(&store).expect("read the store");
    let data = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    assert_eq!(data["coverage"]["candidate_id"], json!(fixture.candidate));
    assert!(
        fs::read(&store).expect("read the store") == successful_before,
        "a successful read changed a DELETE-mode store's bytes"
    );
    let connection = rusqlite::Connection::open(&store).expect("open the store");
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("read the journal mode");
    assert_eq!(
        mode.to_ascii_lowercase(),
        "delete",
        "a successful read leaves the journal mode it found"
    );
    drop(connection);
    for suffix in ["-wal", "-shm"] {
        let sidecar = std::path::PathBuf::from(format!("{}{suffix}", store.display()));
        assert!(
            !sidecar.exists(),
            "a successful read left a sidecar behind: {}",
            sidecar.display()
        );
    }
}

// ---------------------------------------------------------------------------------------
// T2: FR-24's edge set over the persisted structural graph, its inferred edges, its explicit
// unknowns and its bounded traversal. One test per rule (a) to (h) of the task.
// ---------------------------------------------------------------------------------------

/// A repository whose committed tree is a call corridor: an exported handler calls a helper,
/// the helper declares a boundary and calls a sink that matches a catalog rule, the corridor
/// reaches a two-file call cycle, and one definition makes no call at all.
///
/// ```text
/// src/entry.ts#GET  --calls--> src/mid.ts#helper --calls--> src/db.ts#query (holds the sink)
/// src/mid.ts#helper --calls--> src/cycle/a.ts#loopA --calls--> src/cycle/b.ts#loopB
/// src/cycle/b.ts#loopB --calls--> src/cycle/a.ts#loopA      (a cycle)
/// src/db.ts#idle                                             (no outgoing call)
/// ```
struct GraphFixture {
    dir: tempfile::TempDir,
    candidate: String,
    /// The commit the candidate pins, which is the commit whose structural graph is stored.
    head: String,
}

fn graph_fixture() -> GraphFixture {
    graph_fixture_with(true)
}

/// The same corridor, with or without the analysis run that records the sink's coverage.
fn graph_fixture_with(analyze: bool) -> GraphFixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/base.ts", "export const base = 1;\n");
    let base = commit(repo, "base");
    write(
        repo,
        "src/entry.ts",
        "import { helper } from \"./mid\";\n\
         \n\
         export function GET(request: any) {\n\
         \x20 requireAuth(request);\n\
         \x20 return helper(request.body);\n\
         }\n",
    );
    write(
        repo,
        "src/mid.ts",
        "import { query } from \"./db\";\n\
         import { loopA } from \"./cycle/a\";\n\
         \n\
         export function helper(input: any) {\n\
         \x20 app.use(guard);\n\
         \x20 external(input);\n\
         \x20 loopA();\n\
         \x20 return query(input);\n\
         }\n",
    );
    write(
        repo,
        "src/db.ts",
        "export function query(value: any) {\n\
         \x20 return exec(`ls ${value}`);\n\
         }\n\
         \n\
         export function idle() {\n\
         \x20 return 1;\n\
         }\n",
    );
    write(
        repo,
        "src/cycle/a.ts",
        "import { loopB } from \"./b\";\n\
         \n\
         export function loopA() {\n\
         \x20 return loopB();\n\
         }\n",
    );
    write(
        repo,
        "src/cycle/b.ts",
        "import { loopA } from \"./a\";\n\
         \n\
         export function loopB() {\n\
         \x20 return loopA();\n\
         }\n",
    );
    let head = commit(repo, "the corridor");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    store_graph(repo, &head);
    if analyze {
        let analyzed = run(
            repo,
            &["analysis", "run", "--candidate", &candidate, "--json"],
        );
        assert_eq!(analyzed.status.code(), Some(0), "{}", stderr(&analyzed));
    }
    GraphFixture {
        dir,
        candidate,
        head,
    }
}

/// Store the structural graph of one commit, as an indexed repository has it.
///
/// The surface command reads the persisted graph and never builds one: a tree whose graph was
/// never stored reports that, and a test that wants edges stores them the way the index does.
fn store_graph(repo: &Path, commit: &str) {
    let sources = reviewgraph_core::read_committed_sources(repo, commit, &["ts"])
        .expect("read the committed sources");
    let graph = reviewgraph_core::StructuralGraph::from_sources(&sources).expect("index the tree");
    let mut database = reviewgraph_storage::Database::open(repo).expect("open the store");
    database
        .store_graph(repo, &graph)
        .expect("store the graph revision");
}

/// Every edge of both provenance kinds, as one list.
fn edges(data: &Value) -> Vec<&Value> {
    let graph = &data["graph"];
    let mut all: Vec<&Value> = graph["edges"]
        .as_array()
        .expect("the graph reports its exact edges")
        .iter()
        .collect();
    all.extend(
        graph["inferred"]
            .as_array()
            .expect("the graph reports its inferred edges")
            .iter(),
    );
    all
}

/// The edges of one kind, from both provenance lists.
fn edges_of<'a>(data: &'a Value, kind: &str) -> Vec<&'a Value> {
    edges(data)
        .into_iter()
        .filter(|edge| edge["kind"] == kind)
        .collect()
}

/// The one edge of `kind` from `from` to `to`.
fn edge<'a>(data: &'a Value, kind: &str, from: &str, to: &str) -> &'a Value {
    edges_of(data, kind)
        .into_iter()
        .find(|edge| edge["from"] == from && edge["to"] == to)
        .unwrap_or_else(|| {
            panic!(
                "the graph holds a `{kind}` edge from `{from}` to `{to}`: {}",
                data["graph"]
            )
        })
}

/// The trace that starts at `start` with the given direction.
fn trace<'a>(data: &'a Value, direction: &str, start: &str) -> &'a Value {
    data["graph"]["traversal"]["traces"]
        .as_array()
        .expect("the graph reports its traces")
        .iter()
        .find(|trace| trace["direction"] == direction && trace["start"] == start)
        .unwrap_or_else(|| {
            panic!(
                "the graph holds a `{direction}` trace from `{start}`: {}",
                data["graph"]["traversal"]
            )
        })
}

/// Whether a trace reached `node`.
fn reached(trace: &Value, node: &str) -> bool {
    trace["steps"]
        .as_array()
        .expect("a trace reports its steps")
        .iter()
        .any(|step| step["node"] == node)
}

/// The corridor without the analysis run: no coverage and no finding is recorded for it.
fn graph_fixture_without_analysis() -> GraphFixture {
    graph_fixture_with(false)
}

/// A `surface` run of the graph fixture with `--json`.
fn graph_surface(fixture: &GraphFixture, args: &[&str]) -> Value {
    surface(
        fixture.dir.path(),
        &[&["--ref", "HEAD", "--candidate", &fixture.candidate], args].concat(),
    )
}

/// Rule (a), one edge per stored fact: a `calls` edge with its endpoints, from a resolved call
/// in the stored graph, and no outgoing call from a definition that makes none.
#[test]
fn a_calls_edge_comes_from_a_resolved_call_and_a_silent_node_has_none() {
    let fixture = graph_fixture();
    let data = graph_surface(&fixture, &[]);
    let graph = &data["graph"];
    assert_eq!(
        graph["stored"], true,
        "the fixture stored the graph: {graph}"
    );
    assert_eq!(graph["commit"], json!(fixture.head));

    let call = edge(&data, "calls", "src/entry.ts#GET", "src/mid.ts#helper");
    assert_eq!(
        call["derivation"], "exact",
        "a resolved call is the graph's own fact: {call}"
    );
    assert_eq!(call["source"], "resolved_calls", "{call}");
    // The store records the calling definition's line, not the call site's, so that is the
    // line the evidence can name: a report that invented the call site's line would print a
    // place it never read.
    assert!(
        call["evidence"]
            .as_str()
            .expect("evidence")
            .contains("src/entry.ts:3"),
        "the evidence names the caller's definition line: {call}"
    );

    // The path continues, and the sink's own definition is a node.
    edge(&data, "calls", "src/mid.ts#helper", "src/db.ts#query");
    edge(&data, "calls", "src/mid.ts#helper", "src/cycle/a.ts#loopA");

    // A definition that calls nothing has no outgoing call edge, and that is not an error.
    assert!(
        edges_of(&data, "calls")
            .into_iter()
            .all(|edge| edge["from"] != "src/db.ts#idle"),
        "no stored call has this caller: {graph}"
    );

    // The other stored rows the edge set reuses: the check that applies to the sink's unit and
    // the finding the analysis attached to it.
    let checked = edge(
        &data,
        "checked_by",
        "src/db.ts#query",
        "check:security/command_injection",
    );
    assert_eq!(checked["source"], "coverage_units", "{checked}");
    let found = edges_of(&data, "has_finding")
        .into_iter()
        .find(|edge| edge["from"] == "src/db.ts#query")
        .expect("the sink's definition carries the finding the analysis made");
    assert_eq!(found["source"], "findings", "{found}");

    // The report states which edge comes from where.
    let sources = graph["sources"]
        .as_array()
        .expect("the graph reports the source of every edge kind")
        .iter()
        .map(|source| {
            (
                source["edge"].as_str().expect("edge name").to_owned(),
                source["source"].as_str().map(str::to_owned),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
        sources["calls"].as_deref(),
        Some("resolved_calls"),
        "{sources:?}"
    );
    assert_eq!(
        sources["has_finding"].as_deref(),
        Some("findings"),
        "{sources:?}"
    );
    assert_eq!(
        sources["checked_by"].as_deref(),
        Some("coverage_units"),
        "{sources:?}"
    );
}

/// Rule (b): an unresolved call site is an explicit unknown at its node, not a missing edge,
/// and the kinds the stored graph does not record are unknown too rather than absent.
#[test]
fn an_unresolved_call_is_an_unknown_at_its_node() {
    let fixture = graph_fixture();
    let data = graph_surface(&fixture, &[]);
    let unknowns = data["graph"]["unknowns"]
        .as_array()
        .expect("the graph reports its unknowns");

    let unresolved = unknowns
        .iter()
        .find(|unknown| unknown["kind"] == "unresolved_call" && unknown["name"] == "external")
        .unwrap_or_else(|| panic!("`external` is an explicit unknown: {unknowns:?}"));
    assert_eq!(unresolved["path"], "src/mid.ts");
    assert_eq!(unresolved["line"], json!(6));
    assert_eq!(
        unresolved["node"], "src/mid.ts#helper",
        "the unknown sits at the definition the call site is in"
    );
    assert!(
        unresolved["note"]
            .as_str()
            .expect("note")
            .contains("no resolved call edge"),
        "{unresolved}"
    );

    // The five kinds FR-24 names as explicit unknowns: the four the stored graph does not
    // record are stated as such, never dropped and never invented as edges.
    let standing = data["graph"]["standing_unknowns"]
        .as_array()
        .expect("the graph states the unknowns no stored row records")
        .iter()
        .map(|unknown| unknown["kind"].as_str().expect("kind"))
        .collect::<Vec<_>>();
    assert_eq!(
        standing,
        [
            "reflection",
            "generated_code",
            "dynamic_dispatch",
            "external_contract"
        ],
        "{standing:?}"
    );

    // The human report says the same, and says why the absence of an edge is not evidence.
    let human = run(
        fixture.dir.path(),
        &[
            "surface",
            "--ref",
            "HEAD",
            "--candidate",
            &fixture.candidate,
        ],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(
        text.contains("unresolved_call src/mid.ts:6 `external`"),
        "{text}"
    );
    assert!(
        text.contains("not recorded by the persisted graph"),
        "{text}"
    );
    assert!(
        text.contains("no edge here is not evidence that none exists"),
        "{text}"
    );
}

/// Rule (c): `guarded_by` is drawn only where a declared control shape is in the same committed
/// path, and its condition is an explicit unknown rather than a proven guard.
#[test]
fn guarded_by_needs_a_declared_control_on_the_same_path() {
    let fixture = graph_fixture();
    let data = graph_surface(&fixture, &[]);

    let guarded = edges_of(&data, "guarded_by");
    assert!(
        guarded.iter().any(|edge| {
            edge["from"] == "src/entry.ts#GET" && edge["to"] == "control:src/entry.ts:4"
        }),
        "the control declared in src/entry.ts guards its definition: {guarded:?}"
    );
    assert!(
        guarded.iter().all(|edge| edge["from"] != "src/db.ts#query"),
        "src/db.ts declares no control shape, so nothing guards its definition: {guarded:?}"
    );

    let edge = edge(
        &data,
        "guarded_by",
        "src/entry.ts#GET",
        "control:src/entry.ts:4",
    );
    assert_eq!(edge["derivation"], "exact", "{edge}");
    assert!(
        edge["evidence"]
            .as_str()
            .expect("evidence")
            .contains("requireAuth("),
        "the evidence names the declared shape: {edge}"
    );
    assert!(
        data["graph"]["unknowns"]
            .as_array()
            .expect("unknowns")
            .iter()
            .any(|unknown| unknown["kind"] == "control_conditions"),
        "the condition a control applies under is an explicit unknown: {}",
        data["graph"]["unknowns"]
    );

    let text = stdout(&run(
        fixture.dir.path(),
        &[
            "surface",
            "--ref",
            "HEAD",
            "--candidate",
            &fixture.candidate,
        ],
    ));
    assert!(text.contains("guarded_by src/entry.ts#GET"), "{text}");
    assert!(
        text.contains("condition it applies under is not recorded"),
        "{text}"
    );
}

/// Rule (d): `may_flow_to` and `crosses_boundary` are inferred, in the data and in both
/// renderings, and neither is stated as data flow.
#[test]
fn the_inferred_edges_are_marked_inferred_and_never_data_flow() {
    let fixture = graph_fixture();
    let data = graph_surface(&fixture, &[]);

    for kind in ["may_flow_to", "crosses_boundary"] {
        let found = edges_of(&data, kind);
        assert!(
            !found.is_empty(),
            "the corridor yields a `{kind}` edge: {}",
            data["graph"]
        );
        for edge in found {
            assert_eq!(edge["derivation"], "inferred", "{edge}");
            assert_eq!(edge["exact"], false, "{edge}");
            let basis = edge["basis"]
                .as_str()
                .expect("an inferred edge states its basis");
            assert!(
                basis.contains("not data flow"),
                "the basis refuses the data-flow reading: {basis}"
            );
        }
    }

    let flow = edge(&data, "may_flow_to", "src/entry.ts#GET", "src/db.ts#query");
    assert!(
        flow["basis"]
            .as_str()
            .expect("basis")
            .contains("no value analysis"),
        "{flow}"
    );
    let crossing = edge(
        &data,
        "crosses_boundary",
        "src/entry.ts#GET",
        "src/db.ts#query",
    );
    assert!(
        crossing["basis"]
            .as_str()
            .expect("basis")
            .contains("src/mid.ts:5"),
        "the crossing names the declared boundary on the path: {crossing}"
    );

    // No inferred edge sits in the exact list, and the exact list never carries one.
    for edge in data["graph"]["edges"]
        .as_array()
        .expect("exact edges")
        .iter()
    {
        assert!(
            edge["kind"] != "may_flow_to" && edge["kind"] != "crosses_boundary",
            "an inferred edge is never reported as exact: {edge}"
        );
    }

    let text = stdout(&run(
        fixture.dir.path(),
        &[
            "surface",
            "--ref",
            "HEAD",
            "--candidate",
            &fixture.candidate,
        ],
    ));
    assert!(text.contains("inferred"), "{text}");
    assert!(
        text.contains("call reachability is not data flow"),
        "the human report refuses the data-flow reading too: {text}"
    );
    assert!(
        text.contains("not a data crossing"),
        "a boundary crossing is a declared shape, not a data crossing: {text}"
    );
}

/// Rule (e): forward entry-to-sink tracing and reverse sink-to-entry analysis reach the same
/// pairs over the same graph.
#[test]
fn forward_and_reverse_traversal_reach_the_same_pairs() {
    let fixture = graph_fixture();
    let data = graph_surface(&fixture, &[]);

    let forward = trace(&data, "forward", "src/entry.ts#GET");
    assert!(
        reached(forward, "src/db.ts#query"),
        "the forward trace from the handler reaches the sink's definition: {forward}"
    );
    let reverse = trace(&data, "reverse", "src/db.ts#query");
    assert!(
        reached(reverse, "src/entry.ts#GET"),
        "the reverse trace from the sink reaches the handler: {reverse}"
    );
    assert_eq!(forward["partial"], false, "{forward}");
    assert_eq!(reverse["partial"], false, "{reverse}");

    // The two directions agree on the pair, which is the one inferred edge between them.
    let pairs = edges_of(&data, "may_flow_to")
        .into_iter()
        .map(|edge| {
            (
                edge["from"].as_str().map(str::to_owned),
                edge["to"].as_str().map(str::to_owned),
            )
        })
        .collect::<Vec<_>>();
    assert!(
        pairs.contains(&(
            Some("src/entry.ts#GET".to_owned()),
            Some("src/db.ts#query".to_owned())
        )),
        "{pairs:?}"
    );

    // Both directions are in the human report.
    let text = stdout(&run(
        fixture.dir.path(),
        &[
            "surface",
            "--ref",
            "HEAD",
            "--candidate",
            &fixture.candidate,
        ],
    ));
    assert!(text.contains("traversal forward"), "{text}");
    assert!(text.contains("traversal reverse"), "{text}");
}

/// Rule (f): a cycle terminates, is detected, and the report summarises the component instead
/// of enumerating it.
#[test]
fn a_call_cycle_terminates_and_is_summarised() {
    let fixture = graph_fixture();
    let data = graph_surface(&fixture, &[]);

    // The traversal terminates: each node appears once, though the cycle is reachable.
    let forward = trace(&data, "forward", "src/entry.ts#GET");
    let steps = forward["steps"].as_array().expect("steps");
    let mut seen = std::collections::BTreeSet::new();
    for step in steps {
        let node = step["node"].as_str().expect("node");
        assert!(
            seen.insert(node.to_owned()),
            "`{node}` is reported twice: {forward}"
        );
    }
    assert!(reached(forward, "src/cycle/a.ts#loopA"), "{forward}");
    assert!(reached(forward, "src/cycle/b.ts#loopB"), "{forward}");

    // The component is summarised, with its members and its size.
    let components = data["graph"]["components"]
        .as_array()
        .expect("the graph reports its strongly connected components");
    assert_eq!(components.len(), 1, "{components:?}");
    assert_eq!(components[0]["size"], json!(2));
    assert_eq!(
        components[0]["nodes"],
        json!(["src/cycle/a.ts#loopA", "src/cycle/b.ts#loopB"])
    );
    assert!(
        components[0]["summary"]
            .as_str()
            .expect("summary")
            .contains("cycle"),
        "{components:?}"
    );

    let text = stdout(&run(
        fixture.dir.path(),
        &[
            "surface",
            "--ref",
            "HEAD",
            "--candidate",
            &fixture.candidate,
        ],
    ));
    assert!(text.contains("cycle src/cycle/a.ts#loopA"), "{text}");
    assert!(
        text.contains("no path enumeration"),
        "the report never claims exhaustive paths: {text}"
    );
}

/// Rule (g): at the bound the result is partial and the truncation is named, and a pair the
/// bound cut short is not reported as an edge that does not exist.
#[test]
fn the_traversal_bound_is_named_and_a_cut_pair_is_unestablished() {
    let fixture = graph_fixture();
    let bounded = graph_surface(&fixture, &["--depth", "1"]);

    let forward = trace(&bounded, "forward", "src/entry.ts#GET");
    assert_eq!(forward["partial"], true, "{forward}");
    assert!(
        forward["stopped_at"]
            .as_str()
            .expect("the truncation is named")
            .contains("depth 1"),
        "{forward}"
    );
    assert!(
        reached(forward, "src/mid.ts#helper"),
        "one edge is inside the bound: {forward}"
    );
    assert!(
        !reached(forward, "src/db.ts#query"),
        "the sink is two edges away and outside the bound: {forward}"
    );

    // The pair is not reported as established, and the report says it was cut, not absent.
    assert!(
        edges_of(&bounded, "may_flow_to")
            .into_iter()
            .all(|edge| edge["to"] != "src/db.ts#query"),
        "a cut pair is not an edge: {}",
        bounded["graph"]["inferred"]
    );
    let cut = bounded["graph"]["unknowns"]
        .as_array()
        .expect("unknowns")
        .iter()
        .find(|unknown| unknown["kind"] == "trace_bound")
        .unwrap_or_else(|| panic!("the bound is an explicit unknown: {}", bounded["graph"]));
    assert!(
        cut["note"]
            .as_str()
            .expect("note")
            .contains("not established"),
        "{cut}"
    );

    let text = stdout(&run(
        fixture.dir.path(),
        &[
            "surface",
            "--ref",
            "HEAD",
            "--candidate",
            &fixture.candidate,
            "--depth",
            "1",
        ],
    ));
    assert!(text.contains("partial"), "{text}");
    assert!(text.contains("depth 1"), "{text}");

    // A depth of zero is not a bound a caller can ask for.
    let refused = run(
        fixture.dir.path(),
        &["surface", "--ref", "HEAD", "--depth", "0", "--json"],
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    assert_eq!(envelope(&refused)["error"]["kind"], "invalid_usage");
}

/// Rule (h): an edge type with no derivable source in this fixture is absent and named, never
/// invented from a plausible neighbour.
#[test]
fn an_edge_with_no_stored_source_is_absent_and_named() {
    let fixture = graph_fixture();
    let data = graph_surface(&fixture, &[]);

    for kind in ["reads", "writes", "depends_on", "exposes"] {
        assert!(
            edges_of(&data, kind).is_empty(),
            "no stored row derives a `{kind}` edge: {}",
            data["graph"]
        );
    }
    let not_drawn = data["graph"]["not_drawn"]
        .as_array()
        .expect("the graph names the edges it does not draw")
        .iter()
        .map(|entry| {
            (
                entry["edge"].as_str().expect("edge name").to_owned(),
                entry["reason"].as_str().expect("reason").to_owned(),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    for kind in ["reads", "writes", "depends_on", "exposes"] {
        assert!(
            not_drawn[kind].contains("no stored source"),
            "`{kind}` states why it is not drawn: {not_drawn:?}"
        );
    }

    let text = stdout(&run(
        fixture.dir.path(),
        &[
            "surface",
            "--ref",
            "HEAD",
            "--candidate",
            &fixture.candidate,
        ],
    ));
    assert!(text.contains("not drawn reads"), "{text}");
}

/// The graph read is a read: a repository that never had a store keeps none, and the report
/// states that no graph is stored instead of drawing an edge set of its own.
#[test]
fn a_graph_read_does_not_create_a_store() {
    let dir = inventory_repository();
    let data = surface(dir.path(), &["--ref", "HEAD"]);
    assert_eq!(data["graph"]["stored"], false, "{}", data["graph"]);
    assert!(
        data["graph"]["edges"]
            .as_array()
            .expect("exact edges")
            .is_empty(),
        "no stored graph means no edge: {}",
        data["graph"]
    );
    assert!(
        !dir.path().join(".git/reviewgraph").exists(),
        "reading the graph created a store the repository never had"
    );

    let human = run(dir.path(), &["surface", "--ref", "HEAD"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    assert!(
        stdout(&human).contains("not stored"),
        "the human report says no graph is stored: {}",
        stdout(&human)
    );
}

/// A revision row is the store's identity for a commit, not a graph: pinning a commit writes
/// one, and a report must not read that as "the graph was read and holds nothing".
#[test]
fn a_revision_row_without_rows_is_not_a_stored_graph() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/api/route.ts",
        "export function GET(request: Request) {\n  return new Response(\"ok\");\n}\n",
    );
    let commit = commit(repo, "base");
    // The candidate pins this very commit as its base, which is what writes the revision row:
    // nothing extracts a graph behind it.
    let opened = run(repo, &["candidate", "open", "--base", &commit, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();

    let data = surface(repo, &["--ref", &commit, "--candidate", &candidate]);
    assert_eq!(
        data["graph"]["revision"], true,
        "pinning the commit wrote the revision row: {}",
        data["graph"]
    );
    assert_eq!(
        data["graph"]["stored"], false,
        "a revision row with no definitions and no calls is not a stored graph: {}",
        data["graph"]
    );
    assert!(
        data["graph"]["unknowns"]
            .as_array()
            .expect("unknowns")
            .iter()
            .any(|unknown| unknown["kind"] == "graph_empty"),
        "the report names the empty revision for what it is: {}",
        data["graph"]["unknowns"]
    );

    let human = run(
        repo,
        &["surface", "--ref", &commit, "--candidate", &candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    assert!(
        stdout(&human).contains("revision only, no definitions or calls stored"),
        "{}",
        stdout(&human)
    );
}

// ---------------------------------------------------------------------------------------
// Round 1 of T2's verification: six defects, one test each (defects 1 and 3 share a fixture).
// ---------------------------------------------------------------------------------------

/// A repository whose committed file holds a handler that calls itself, with the store's graph
/// rows for it written straight into the store: the self-call is the stored fact under test.
fn self_call_fixture() -> GraphFixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/x.ts",
        "export function GET() {\n  return GET();\n}\n",
    );
    let head = commit(repo, "the recursion");
    let opened = run(repo, &["candidate", "open", "--base", &head, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let text_len = fs::read(repo.join("src/x.ts"))
        .expect("read the fixture file")
        .len() as i64;
    store_rows(
        repo,
        &head,
        &[
            ("src/x.ts", "x", "module", 1, 0, text_len),
            ("src/x.ts", "GET", "function", 1, 0, text_len),
        ],
        &[("src/x.ts", "GET", 1, "src/x.ts", "GET", "exact")],
        &[],
    );
    GraphFixture {
        dir,
        candidate,
        head,
    }
}

/// A repository whose committed tree is a two-definition cycle and nothing else, with its graph
/// stored: a trace at the depth limit therefore meets only a node it has already reached.
fn back_edge_fixture() -> GraphFixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/a.ts",
        "import { back } from \"./b\";\n\nexport function GET() {\n  return back();\n}\n",
    );
    write(
        repo,
        "src/b.ts",
        "import { GET } from \"./a\";\n\nexport function back() {\n  return GET();\n}\n",
    );
    let head = commit(repo, "the cycle");
    let opened = run(repo, &["candidate", "open", "--base", &head, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    store_graph(repo, &head);
    GraphFixture {
        dir,
        candidate,
        head,
    }
}

/// Write a graph revision and its rows straight into the store, as an index would.
///
/// A stored row is the fact these tests are about, so a fixture that needs one writes it here
/// instead of depending on what the extractor resolves.
fn store_rows(
    repo: &Path,
    commit: &str,
    definitions: &[(&str, &str, &str, i64, i64, i64)],
    calls: &[(&str, &str, i64, &str, &str, &str)],
    unresolved: &[(&str, &str, i64)],
) {
    let path = reviewgraph_storage::database_path(repo).expect("resolve the store path");
    let connection = rusqlite::Connection::open(&path).expect("open the store");
    let repository: i64 = connection
        .query_row("SELECT id FROM repositories", [], |row| row.get(0))
        .expect("the fixture opened a candidate, so the repository row exists");
    connection
        .execute(
            "INSERT INTO graph_revisions (repository_id, commit_sha, tree_sha, created_at)
             VALUES (?1, ?2, ?3, datetime('now'))
             ON CONFLICT (repository_id, commit_sha) DO NOTHING",
            rusqlite::params![repository, commit, "0".repeat(40)],
        )
        .expect("write the revision row");
    let revision: i64 = connection
        .query_row(
            "SELECT id FROM graph_revisions WHERE repository_id = ?1 AND commit_sha = ?2",
            rusqlite::params![repository, commit],
            |row| row.get(0),
        )
        .expect("read the revision row");
    for (path, name, kind, line, span_start, span_end) in definitions {
        connection
            .execute(
                "INSERT INTO definitions (graph_revision_id, file, name, kind, line, span_start, span_end)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![revision, path, name, kind, line, span_start, span_end],
            )
            .expect("write a definition row");
    }
    for (caller_path, caller_name, caller_line, callee_path, callee_name, confidence) in calls {
        connection
            .execute(
                "INSERT INTO resolved_calls
                     (graph_revision_id, caller_file, caller_name, caller_line, callee_file, callee_name, confidence)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    revision,
                    caller_path,
                    caller_name,
                    caller_line,
                    callee_path,
                    callee_name,
                    confidence
                ],
            )
            .expect("write a call row");
    }
    for (path, name, line) in unresolved {
        connection
            .execute(
                "INSERT INTO unresolved_call_sites (graph_revision_id, file, name, line)
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![revision, path, name, line],
            )
            .expect("write an unresolved call site");
    }
}

/// Defect 1: a stored call from a definition to itself is an edge, and nothing calls it a gap.
#[test]
fn a_stored_self_call_is_an_edge() {
    let fixture = self_call_fixture();
    let data = graph_surface(&fixture, &[]);

    let call = edge(&data, "calls", "src/x.ts#GET", "src/x.ts#GET");
    assert_eq!(call["derivation"], "exact", "{call}");
    assert_eq!(call["source"], "resolved_calls", "{call}");
    assert_eq!(call["exact"], true, "{call}");

    // The self-call is stored, so the node must not be reported as a gap either: no unknown
    // claims the call is missing, ambiguous or unresolved.
    let unknowns = data["graph"]["unknowns"]
        .as_array()
        .expect("unknowns")
        .iter()
        .filter(|unknown| unknown["node"] == "src/x.ts#GET")
        .collect::<Vec<_>>();
    assert!(
        unknowns.is_empty(),
        "the stored self-call leaves no unknown at its node: {unknowns:?}"
    );

    // And the traversal terminates: the recursion is one step back to the start.
    let forward = trace(&data, "forward", "src/x.ts#GET");
    assert_eq!(forward["steps"].as_array().expect("steps").len(), 1);
    assert_eq!(forward["partial"], false, "{forward}");
}

/// Defect 3: a self-loop is a component of size one, summarised like any other cycle.
#[test]
fn a_self_loop_is_summarised_as_a_component() {
    let fixture = self_call_fixture();
    let data = graph_surface(&fixture, &[]);

    let components = data["graph"]["components"]
        .as_array()
        .expect("the graph reports its strongly connected components");
    assert_eq!(components.len(), 1, "{components:?}");
    assert_eq!(components[0]["size"], json!(1));
    assert_eq!(components[0]["nodes"], json!(["src/x.ts#GET"]));
    assert!(
        components[0]["summary"]
            .as_str()
            .expect("summary")
            .contains("cycle"),
        "{components:?}"
    );

    let text = stdout(&run(
        fixture.dir.path(),
        &[
            "surface",
            "--ref",
            "HEAD",
            "--candidate",
            &fixture.candidate,
        ],
    ));
    assert!(text.contains("cycle src/x.ts#GET"), "{text}");
}

/// Defect 2: `checked_by` is drawn from the coverage the store holds, never from the
/// derivation alone, and the count it reports is the count of rows that say nothing was
/// recorded — one predicate, one number.
#[test]
fn checked_by_needs_a_stored_coverage_unit() {
    let fixture = graph_fixture_without_analysis();
    let data = graph_surface(&fixture, &[]);

    assert!(
        edges_of(&data, "checked_by").is_empty(),
        "no coverage is recorded, so no `checked_by` edge is drawn: {}",
        data["graph"]["edges"]
    );
    let nothing_recorded = data["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .flat_map(|lane| lane["units"].as_array().expect("units"))
        .flat_map(|unit| unit["coverage"]["rows"].as_array().expect("rows"))
        .filter(|row| {
            row["note"]
                .as_str()
                .is_some_and(|note| note.contains("no judgement of this check is recorded"))
        })
        .count();
    assert!(
        nothing_recorded > 0,
        "the fixture names review units with no judgement: {data}"
    );
    assert_eq!(
        data["graph"]["checked_by"]["pairs"]["unrecorded"],
        json!(nothing_recorded),
        "the count is the number of rows that say nothing was recorded: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(data["graph"]["checked_by"]["edges"], json!(0));
    assert_eq!(
        accounted_pairs(&data),
        considered_pairs(&data) as i64,
        "every considered pair lands in exactly one category: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(
        pair_category(&data, "unrecorded"),
        considered_pairs(&data) as i64,
        "no judgement of any of those checks exists: {}",
        data["graph"]["checked_by"]
    );
    let unrecorded = data["graph"]["unknowns"]
        .as_array()
        .expect("unknowns")
        .iter()
        .find(|unknown| unknown["kind"] == "checked_by_unrecorded")
        .unwrap_or_else(|| panic!("the absence is stated: {}", data["graph"]["unknowns"]));
    assert!(
        unrecorded["note"]
            .as_str()
            .expect("note")
            .starts_with(&format!("{nothing_recorded} (unit, check) pair(s)")),
        "the note states the same number the rows justify: {unrecorded}"
    );

    // The half that must keep working: with the analysis run, the sink's check is recorded and
    // the edge is drawn.
    let recorded = graph_fixture();
    let data = graph_surface(&recorded, &[]);
    edge(
        &data,
        "checked_by",
        "src/db.ts#query",
        "check:security/command_injection",
    );
}

/// Defect 5: at the depth limit, an edge to a node the trace already reached is a cycle, not a
/// truncation: the trace is complete and no `trace_bound` unknown is recorded for it.
#[test]
fn a_back_edge_at_the_depth_limit_is_a_cycle_not_a_truncation() {
    let fixture = back_edge_fixture();
    let data = graph_surface(&fixture, &["--depth", "1"]);

    let forward = trace(&data, "forward", "src/a.ts#GET");
    assert!(
        reached(forward, "src/b.ts#back"),
        "the one edge inside the bound is followed: {forward}"
    );
    assert_eq!(
        forward["partial"], false,
        "every edge from the last node leads to a node already reached: {forward}"
    );
    assert_eq!(forward["stopped_at"], Value::Null, "{forward}");
    assert_eq!(forward["dropped"], json!(0), "{forward}");

    let bounds = data["graph"]["unknowns"]
        .as_array()
        .expect("unknowns")
        .iter()
        .filter(|unknown| unknown["kind"] == "trace_bound" && unknown["node"] == "src/a.ts#GET")
        .collect::<Vec<_>>();
    assert!(
        bounds.is_empty(),
        "a complete trace records no truncation: {bounds:?}"
    );

    // The cycle is still reported as one.
    assert_eq!(
        data["graph"]["components"][0]["size"],
        json!(2),
        "{}",
        data["graph"]["components"]
    );
}

/// Defect 6: a trace cut by the bound records the same unknown in both directions.
#[test]
fn a_reverse_trace_reports_its_truncation_too() {
    let fixture = graph_fixture();
    let data = graph_surface(&fixture, &["--depth", "1"]);

    let reverse = trace(&data, "reverse", "src/db.ts#query");
    assert_eq!(reverse["partial"], true, "{reverse}");

    let unknowns = data["graph"]["unknowns"]
        .as_array()
        .expect("unknowns")
        .iter()
        .filter(|unknown| unknown["kind"] == "trace_bound")
        .collect::<Vec<_>>();
    let cut = unknowns
        .iter()
        .find(|unknown| unknown["node"] == "src/db.ts#query")
        .unwrap_or_else(|| panic!("the reverse trace states its truncation: {unknowns:?}"));
    let note = cut["note"].as_str().expect("note");
    assert!(
        note.contains("reverse"),
        "the note names the direction: {note}"
    );
    assert!(
        note.contains("not established"),
        "the note refuses the absence reading: {note}"
    );

    // Both directions say it the same way.
    assert!(
        unknowns
            .iter()
            .any(|unknown| unknown["node"] == "src/entry.ts#GET"),
        "the forward trace states its truncation in the same list: {unknowns:?}"
    );
}

// ---------------------------------------------------------------------------------------
// T2 round 2: `checked_by` must be a judgement of the inventory's own commit, and the count
// of pairs it cannot draw must be the count of rows that say nothing was recorded.
// ---------------------------------------------------------------------------------------

/// Rule: `checked_by` is an edge about *this* tree. A judgement recorded at another commit —
/// which the store reports as stale — produces no edge, and the pairs it cannot draw are stated
/// with the commit they were recorded at.
#[test]
fn checked_by_needs_a_judgement_of_the_inventorys_commit() {
    let fixture = sink_fixture();
    // Move the branch head: the analysis ran at the previous commit, so its judgement is now a
    // judgement of another tree and the store reports the row as stale.
    write(
        fixture.dir.path(),
        "src/other.ts",
        "export const other = 1;\n",
    );
    let moved = commit(fixture.dir.path(), "move the head");
    store_graph(fixture.dir.path(), &moved);

    let data = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    let sink = only_unit(&data, "sinks");
    let rows = sink["coverage"]["rows"].as_array().expect("rows");
    assert_eq!(
        rows[0]["state"], "stale",
        "the fixture holds a stale judgement: {rows:?}"
    );
    assert_eq!(
        rows[0]["judged_commit"],
        json!(fixture.head),
        "recorded at the previous commit, not at the inventory's: {rows:?}"
    );
    assert_ne!(fixture.head, moved);

    assert!(
        edges_of(&data, "checked_by").is_empty(),
        "a judgement of another tree draws no `checked_by` edge: {}",
        data["graph"]["edges"]
    );
    assert_eq!(data["graph"]["checked_by"]["edges"], json!(0));
    assert_eq!(
        accounted_pairs(&data),
        considered_pairs(&data) as i64,
        "every considered pair lands in exactly one category: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(pair_category(&data, "drawn"), 0, "no edge is drawn");
    assert!(
        pair_category(&data, "other_tree") >= 1,
        "the pair is counted as a judgement of another tree: {}",
        data["graph"]["checked_by"]
    );
    let unknown = data["graph"]["unknowns"]
        .as_array()
        .expect("unknowns")
        .iter()
        .find(|unknown| unknown["kind"] == "checked_by_other_tree")
        .unwrap_or_else(|| panic!("the absence is stated: {}", data["graph"]["unknowns"]));
    let note = unknown["note"].as_str().expect("note");
    assert!(
        note.contains(&fixture.head),
        "the note names the commit the judgement was recorded at: {note}"
    );
    assert!(
        note.contains(&moved),
        "the note names this inventory's commit: {note}"
    );
}

/// Rule: a judgement recorded at the inventory's own commit keeps its edge, and the edge says
/// whether the store holds that judgement as current or stale.
#[test]
fn a_judgement_of_the_inventorys_commit_keeps_its_edge() {
    let fixture = graph_fixture();
    let data = graph_surface(&fixture, &[]);

    let call = edge(
        &data,
        "checked_by",
        "src/db.ts#query",
        "check:security/command_injection",
    );
    let evidence = call["evidence"].as_str().expect("evidence");
    assert!(
        evidence.contains("current"),
        "the edge names the state the store holds the judgement in: {evidence}"
    );
    assert_eq!(
        data["graph"]["checked_by"]["edges"],
        json!(1),
        "one pair is drawable, on one edge: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(
        data["graph"]["checked_by"]["pairs"]["drawn"],
        json!(1),
        "one unit has the judged check: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(
        data["graph"]["checked_by"]["pairs"]["other_tree"],
        json!(0),
        "nothing was judged at another commit: {}",
        data["graph"]["checked_by"]
    );
}

/// Rule E6: the cycle summary in the human report is the sentence D16 states, pinned exactly.
#[test]
fn the_cycle_summary_is_the_documented_sentence() {
    let fixture = graph_fixture();
    let data = graph_surface(&fixture, &[]);
    assert_eq!(
        data["graph"]["components"][0]["summary"],
        json!(
            "a 2-definition call cycle, summarised by its size and members rather than enumerated"
        )
    );

    let single = self_call_fixture();
    let data = graph_surface(&single, &[]);
    assert_eq!(
        data["graph"]["components"][0]["summary"],
        json!(
            "a 1-definition call cycle, summarised by its size and members rather than enumerated"
        )
    );
}

/// A covering judgement of **this** commit whose derived state is stale still draws its
/// `checked_by` edge, the edge says `stale`, and nothing anywhere calls it a pass or clean.
///
/// The state is reachable through the public command that invalidates a module's judgements:
/// the judgement keeps the commit it was recorded at and the scope it covered, and the store
/// derives `stale` from the module's invalidation marker. This is the classification the round-2
/// predicate claims, and the one that must not rot when a real invalidation feature lands.
#[test]
fn a_stale_judgement_of_this_commit_keeps_its_edge_and_is_never_clean() {
    let fixture = sink_fixture();
    store_graph(fixture.dir.path(), &fixture.head);
    // Invalidating the rules module's judgements is a public command, so the state is not a
    // hand-written row: the judgement of this commit is now stale by the store's own derivation.
    let disabled = run(
        fixture.dir.path(),
        &["analysis", "disable", "rules", "--json"],
    );
    assert_eq!(disabled.status.code(), Some(0), "{}", stderr(&disabled));

    let data = surface(
        fixture.dir.path(),
        &["--ref", "HEAD", "--candidate", &fixture.candidate],
    );
    let sink = only_unit(&data, "sinks");
    let rows = sink["coverage"]["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0]["state"], "stale",
        "the store derives the stale state: {rows:?}"
    );
    assert_eq!(
        rows[0]["judged_commit"],
        json!(fixture.head),
        "the judgement is of this very commit: {rows:?}"
    );
    assert_eq!(rows[0]["recorded_commit"], json!(fixture.head), "{rows:?}");
    assert_eq!(rows[0]["label"], "stale", "{rows:?}");

    // The edge is drawn, and it says exactly which state it represents.
    let call = edge(
        &data,
        "checked_by",
        "src/db/query.ts#load",
        "check:security/sql_injection",
    );
    assert_eq!(call["derivation"], "exact", "{call}");
    assert!(
        call["evidence"]
            .as_str()
            .expect("evidence")
            .contains("reports as stale"),
        "the edge names the state: {call}"
    );
    assert_eq!(
        data["graph"]["checked_by"],
        json!({
            "pairs": {
                "drawn": 1,
                "unrecorded": 0,
                "other_tree": 0,
                "unscoped": 0,
                "unplaced": 0,
            },
            "edges": 1,
        }),
        "the pair is a judgement of this commit, not of another tree"
    );

    // Nothing calls it a pass or clean: the row is stale, nothing is verified, the unit is not
    // evaluated as current and clean-current coverage is zero.
    assert_eq!(data["coverage"]["stale_rows"], json!(1), "{data}");
    assert_eq!(data["coverage"]["verified_rows"], json!(0), "{data}");
    assert_eq!(data["coverage"]["clean_current_units"], json!(0), "{data}");
    assert_eq!(data["coverage"]["evaluated_units"], json!(0), "{data}");
    let text = stdout(&run(
        fixture.dir.path(),
        &[
            "surface",
            "--ref",
            "HEAD",
            "--candidate",
            &fixture.candidate,
        ],
    ));
    assert!(
        text.contains("check security/sql_injection stale"),
        "the human report reads the row as stale: {text}"
    );
    assert!(
        text.contains("clean-current 0 (0%)"),
        "nothing is reported clean: {text}"
    );
}

// ---------------------------------------------------------------------------------------
// T2 round 4: the accounting is per (unit, check) pair; the edge count is per graph edge.
// ---------------------------------------------------------------------------------------

/// The `(unit, check)` pairs the report considered: every row that is not excluded scope.
fn considered_pairs(data: &Value) -> usize {
    data["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .flat_map(|lane| lane["units"].as_array().expect("units"))
        .flat_map(|unit| unit["coverage"]["rows"].as_array().expect("rows"))
        .filter(|row| row["label"] != "not_applicable")
        .count()
}

/// The five pair categories summed: every considered pair must land in exactly one of them, and
/// the drawn-edge count is deliberately outside this sum (two pairs can share one edge).
fn accounted_pairs(data: &Value) -> i64 {
    fn sum(value: &Value) -> i64 {
        match value {
            Value::Number(number) => number.as_i64().unwrap_or_default(),
            Value::Object(fields) => fields.values().map(sum).sum(),
            _ => 0,
        }
    }
    sum(&data["graph"]["checked_by"]["pairs"])
}

/// One `checked_by` pair category, as a number a test can compare.
fn pair_category(data: &Value, category: &str) -> i64 {
    data["graph"]["checked_by"]["pairs"][category]
        .as_i64()
        .unwrap_or_else(|| {
            panic!(
                "`{category}` is a pair category: {}",
                data["graph"]["checked_by"]
            )
        })
}

/// A repository whose committed tree puts an exported handler and two declared control shapes in
/// one definition, with one judgement of this commit covering all three: three `(unit, check)`
/// pairs share one node, and the graph holds one edge for them.
fn shared_edge_fixture() -> GraphFixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/base.ts", "export const base = 1;\n");
    let base = commit(repo, "base");
    write(
        repo,
        "src/x.ts",
        "export function GET() {\n  requireAuth();\n  hasPermission();\n}\n",
    );
    let head = commit(repo, "the guarded handler");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    store_graph(repo, &head);
    // One judgement of this commit, citing the file: it covers every unit of that path, so all
    // three pairs are drawn — and all three sit on the same node for the same check.
    let recorded = run(
        repo,
        &[
            "coverage",
            "record",
            "--candidate",
            &candidate,
            "--check",
            "security/authorization",
            "--outcome",
            "passed",
            "--commit",
            &head,
            "--evidence",
            "identity-paths",
            "--evidence",
            &format!("{head}:src/x.ts"),
            "--json",
        ],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    GraphFixture {
        dir,
        candidate,
        head,
    }
}

/// Rule: every considered `(unit, check)` pair lands in exactly one accounting category, while
/// the number of drawn edges is stated separately because pairs can share one.
#[test]
fn a_shared_graph_edge_keeps_every_pair_in_the_accounting() {
    let fixture = shared_edge_fixture();
    let data = graph_surface(&fixture, &[]);

    let considered = considered_pairs(&data);
    assert!(
        considered >= 3,
        "the fixture considers several pairs: {data}"
    );
    assert_eq!(
        accounted_pairs(&data),
        considered as i64,
        "every considered pair lands in exactly one category: {}",
        data["graph"]["checked_by"]
    );

    // Three pairs are drawn on one node for one check: the accounting says three pairs, the graph
    // says one edge, and both numbers are in the report.
    assert_eq!(
        data["graph"]["checked_by"]["pairs"]["drawn"],
        json!(3),
        "{}",
        data["graph"]["checked_by"]
    );
    assert_eq!(
        data["graph"]["checked_by"]["edges"],
        json!(1),
        "the graph holds one edge for the three pairs: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(
        edges_of(&data, "checked_by").len(),
        1,
        "the report draws one edge: {}",
        data["graph"]["edges"]
    );
}

/// The number of `(unit, check)` pairs the report considered for one check.
fn pairs_of_check(data: &Value, check: &str) -> i64 {
    data["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .flat_map(|lane| lane["units"].as_array().expect("units"))
        .flat_map(|unit| unit["coverage"]["rows"].as_array().expect("rows"))
        .filter(|row| row["check"] == check && row["label"] != "not_applicable")
        .count() as i64
}

/// Rule: a judgement of this commit whose recorded scope covers other units draws no edge for
/// these, and every one of their pairs is accounted as `unscoped` rather than dropped.
///
/// The store records a judgement's symbol dependencies from the reviewed change, so the change
/// here touches a file no unit sits on: the judgement is of this commit and covers nothing the
/// inventory discovered.
#[test]
fn a_judgement_of_this_commit_that_covers_other_units_accounts_every_pair() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/x.ts",
        "export function GET() {\n  requireAuth();\n}\n",
    );
    let base = commit(repo, "the guarded handler");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    // The reviewed change adds a file whose symbol no unit sits on, and the judgement cites no
    // path: it is of this commit and covers none of the discovered units.
    write(repo, "src/h.ts", "export function aside() {}\n");
    let head = commit(repo, "an unrelated helper");
    store_graph(repo, &head);
    let recorded = run(
        repo,
        &[
            "coverage",
            "record",
            "--candidate",
            &candidate,
            "--check",
            "security/authentication",
            "--outcome",
            "passed",
            "--commit",
            &head,
            "--evidence",
            "identity-paths",
            "--json",
        ],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));

    let data = surface(repo, &["--ref", "HEAD", "--candidate", &candidate]);
    let considered = considered_pairs(&data) as i64;
    assert!(considered > 0, "{data}");
    assert_eq!(
        accounted_pairs(&data),
        considered,
        "every considered pair lands in exactly one category: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(
        pair_category(&data, "unscoped"),
        pairs_of_check(&data, "security/authentication"),
        "the judged check was scoped elsewhere for every unit: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(
        pair_category(&data, "drawn"),
        0,
        "nothing was covered: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(
        data["graph"]["checked_by"]["edges"],
        json!(0),
        "{}",
        data["graph"]["checked_by"]
    );
    assert!(
        edges_of(&data, "checked_by").is_empty(),
        "no edge is drawn: {}",
        data["graph"]["edges"]
    );
    assert!(
        data["graph"]["unknowns"]
            .as_array()
            .expect("unknowns")
            .iter()
            .any(|unknown| unknown["kind"] == "checked_by_unscoped"),
        "the absence is stated: {}",
        data["graph"]["unknowns"]
    );
}

/// Rule: a covered pair whose unit sits on no stored definition is accounted as `unplaced`, not
/// drawn and not silently missing.
#[test]
fn a_covered_pair_with_no_node_is_accounted_unplaced() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/base.ts", "export const base = 1;\n");
    let base = commit(repo, "base");
    write(repo, "src/x.ts", "requireAuth();\n");
    write(repo, "src/other.ts", "export const other = 1;\n");
    let head = commit(repo, "the control");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    // The stored graph holds definitions of another file only, so the control unit's line sits on
    // no node: a pair that is covered and cannot be drawn.
    store_rows(
        repo,
        &head,
        &[
            ("src/other.ts", "other", "module", 1, 0, 20),
            ("src/other.ts", "value", "function", 1, 0, 20),
        ],
        &[],
        &[],
    );
    let recorded = run(
        repo,
        &[
            "coverage",
            "record",
            "--candidate",
            &candidate,
            "--check",
            "security/authentication",
            "--outcome",
            "passed",
            "--commit",
            &head,
            "--evidence",
            "identity-paths",
            "--evidence",
            &format!("{head}:src/x.ts"),
            "--json",
        ],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));

    let data = surface(repo, &["--ref", "HEAD", "--candidate", &candidate]);
    let considered = considered_pairs(&data) as i64;
    assert!(considered > 0, "{data}");
    assert_eq!(
        accounted_pairs(&data),
        considered,
        "every considered pair lands in exactly one category: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(
        pair_category(&data, "unplaced"),
        1,
        "the covered pair has no node: {}",
        data["graph"]["checked_by"]
    );
    assert_eq!(
        pair_category(&data, "drawn"),
        0,
        "{}",
        data["graph"]["checked_by"]
    );
    assert_eq!(data["graph"]["checked_by"]["edges"], json!(0));
    assert!(
        data["graph"]["unknowns"]
            .as_array()
            .expect("unknowns")
            .iter()
            .any(|unknown| unknown["kind"] == "no_stored_definition"),
        "the graph already states the unit sits on no definition: {}",
        data["graph"]["unknowns"]
    );
}

/// Force the store into DELETE journal mode and report the database file's bytes.
///
/// The mode matters: `Database::open` sets `journal_mode = WAL`, which rewrites a store left in
/// another mode, so a store in DELETE mode is what shows whether a command that only read it
/// touched it.
fn as_delete_mode(store: &Path) -> Vec<u8> {
    {
        let connection = rusqlite::Connection::open(store).expect("open the store directly");
        let mode: String = connection
            .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
            .expect("force DELETE journal mode");
        assert_eq!(mode.to_ascii_lowercase(), "delete");
    }
    fs::read(store).expect("read the store")
}

/// The store's bytes, its journal mode, and whether either sidecar exists.
fn store_state(store: &Path) -> (Vec<u8>, String, Vec<String>) {
    let connection = rusqlite::Connection::open(store).expect("open the store directly");
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("read the journal mode");
    drop(connection);
    let sidecars: Vec<String> = ["-wal", "-shm"]
        .into_iter()
        .map(|suffix| format!("{}{suffix}", store.display()))
        .filter(|path| Path::new(path).exists())
        .collect();
    (
        fs::read(store).expect("read the store"),
        mode.to_ascii_lowercase(),
        sidecars,
    )
}

/// Rule: a candidate-scoped `surface` reads a DELETE-mode store without converting it.
///
/// The projection is the store's coverage and finding rows read onto an inventory, and it needs a
/// connection that can read rather than one that can write: `Database::open` set
/// `journal_mode = WAL` before any of that happened, so a command that only reads rewrote the
/// store it read. It is now read through a connection that cannot write, and the store it read is
/// left in the mode it was found in, byte-identical, with no sidecar beside it.
#[test]
fn a_candidate_scoped_surface_leaves_a_delete_mode_store_alone() {
    let fixture = handler_fixture();
    let repo = fixture.dir.path();
    let store = reviewgraph_storage::database_path(repo).expect("resolve the store");
    let before = as_delete_mode(&store);

    let data = surface(repo, &["--ref", "HEAD", "--candidate", &fixture.candidate]);
    assert_eq!(
        data["coverage"]["candidate_id"],
        json!(fixture.candidate),
        "the ordinary successful read"
    );
    assert_eq!(data["commit"], json!(fixture.head));

    let (after, mode, sidecars) = store_state(&store);
    assert_eq!(
        after, before,
        "a successful candidate-scoped surface changed the store's bytes"
    );
    assert_eq!(
        mode, "delete",
        "a successful candidate-scoped surface converted the store to WAL"
    );
    assert!(
        sidecars.is_empty(),
        "a successful candidate-scoped surface left sidecars behind: {sidecars:?}"
    );
}

/// Rule: a successful candidate-scoped `surface` leaves a clean WAL store as one file, and the
/// graph it reads is really the stored one.
///
/// The DELETE-mode case is the one C was written for, and it is not the whole rule: a clean
/// write-ahead-log store is one file, and every read the report performs has to leave it that way.
/// The inventory's own graph read is part of the report, so a read-only connection that
/// materialises `-wal` and `-shm` beside it fails this even when the projection is read correctly.
/// The rows stored below are the other half of that: the second read must **return** what the store
/// holds, so a graph read that quietly answered nothing cannot pass a file-set assertion alone.
#[test]
fn a_successful_candidate_surface_leaves_a_clean_wal_store_as_one_file() {
    let fixture = handler_fixture();
    let repo = fixture.dir.path();
    let db = reviewgraph_storage::database_path(repo).unwrap();
    let files = || {
        let mut names: Vec<_> = fs::read_dir(db.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let expected = vec![db.file_name().unwrap().to_os_string()];
    // One stored call the committed tree does not resolve: `StoredOnlyMarker` is a definition only
    // the store holds, so the edge this test asserts can only come from the stored-graph read.
    store_rows(
        repo,
        &fixture.head,
        &[
            ("src/api/route.ts", "GET", "function", 1, 1, 3),
            ("src/base.ts", "StoredOnlyMarker", "function", 1, 1, 1),
        ],
        &[(
            "src/api/route.ts",
            "GET",
            2,
            "src/base.ts",
            "StoredOnlyMarker",
            "exact",
        )],
        &[],
    );
    let before = fs::read(&db).unwrap();
    assert_eq!(&before[18..20], &[2, 2], "the fixture leaves a WAL store");
    assert_eq!(files(), expected);
    let data = surface(repo, &["--ref", "HEAD", "--candidate", &fixture.candidate]);
    assert_eq!(data["coverage"]["candidate_id"], json!(fixture.candidate));
    assert_eq!(
        data["graph"]["stored"], true,
        "the report read the stored graph"
    );
    assert!(
        data["graph"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|edge| {
                edge["source"] == "resolved_calls" && edge["to"] == "src/base.ts#StoredOnlyMarker"
            }),
        "the stored call is an edge in the report: {}",
        data["graph"]["edges"]
    );
    assert_eq!(
        fs::read(&db).unwrap(),
        before,
        "the report changed the store's bytes"
    );
    assert_eq!(files(), expected, "the report left a sidecar behind");
}
