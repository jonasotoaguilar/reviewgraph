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
    commit(repo, "add the query");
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
    SinkFixture { dir, candidate }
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
