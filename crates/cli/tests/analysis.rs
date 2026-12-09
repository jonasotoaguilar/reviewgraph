//! End-to-end behaviour of `reviewgraph analysis`: every module's documented default,
//! its status when it has no analyzer yet, the enable/disable lifecycle and the
//! native-analysis section the close report carries.
//!
//! Nothing below starts a Pi session or calls a model; every expectation reads the
//! envelope the command printed.

use std::fs;
use std::path::{Path, PathBuf};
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

/// A repository whose candidate is pinned at a change that modified one symbol.
struct Fixture {
    dir: tempfile::TempDir,
    candidate: String,
    head: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "lib.ts",
        "export function value() { return 1; }\nexport function helper() { return 2; }\n",
    );
    let base = commit(repo, "base");
    write(
        repo,
        "lib.ts",
        "export function value() { return 3; }\nexport function helper() { return 2; }\n",
    );
    let head = commit(repo, "change value");

    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let opened = envelope(&opened);
    let candidate = opened["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    Fixture {
        dir,
        candidate,
        head,
    }
}

impl Fixture {
    fn repo(&self) -> &Path {
        self.dir.path()
    }
}

/// The database file of the fixture's store, for the one fixture that has to age a
/// recorded module version the way a store outliving its build is aged.
fn database(fixture: &Fixture) -> PathBuf {
    reviewgraph_storage::database_path(fixture.repo()).expect("resolve the database path")
}

/// Every module row of a `analysis status` report, keyed by module id.
fn modules(report: &Value) -> Vec<(String, Value)> {
    report["data"]["modules"]
        .as_array()
        .unwrap_or_else(|| panic!("no modules section: {report}"))
        .iter()
        .map(|row| {
            (
                row["module"].as_str().expect("module id").to_owned(),
                row.clone(),
            )
        })
        .collect()
}

#[test]
fn a_fresh_repository_reports_every_module_with_its_default_and_no_analyzer() {
    let fixture = fixture();
    let output = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let report = envelope(&output);
    assert_eq!(report["ok"], true);
    let rows = modules(&report);
    assert_eq!(
        rows.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["secrets", "dependencies", "rules", "documentation", "tests"],
        "every module is reported, in the documented order"
    );
    for (id, row) in &rows {
        let enabled_by_default = matches!(id.as_str(), "secrets" | "dependencies" | "rules");
        assert_eq!(row["enabled"], json!(enabled_by_default), "{id}");
        assert_eq!(row["enabled_by_default"], json!(enabled_by_default), "{id}");
        let version = match id.as_str() {
            "secrets" => 4,
            "dependencies" => 3,
            "rules" => 4,
            "documentation" => 4,
            "tests" => 2,
            _ => 1,
        };
        assert_eq!(row["version"], json!(version), "{id}");
        let reason = row["reason"].as_str().expect("a status states why");
        if matches!(id.as_str(), "secrets" | "dependencies" | "rules") {
            // The build ships these analyzers; they have not run in this store yet.
            assert_eq!(row["status"], "unsupported", "{id}");
            assert!(reason.contains("has not run"), "{id}: {reason}");
        } else if enabled_by_default {
            assert_eq!(row["status"], "unsupported", "{id}");
            assert!(reason.contains("no analyzer"), "{id}: {reason}");
        } else {
            assert_eq!(row["status"], "skipped", "{id}");
            assert!(reason.contains("disabled"), "{id}: {reason}");
            assert!(
                reason.contains(id.as_str()),
                "the reason names the module: {id}: {reason}"
            );
        }
    }

    let human = run(fixture.repo(), &["analysis", "status"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for line in [
        "modules 5",
        "  secrets enabled (default) version 4 status unsupported",
        "    reason module `secrets` has not run for this repository yet",
        "  documentation disabled (default) version 4 status skipped",
        "    reason module `documentation` is disabled",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }
}

#[test]
fn disabling_a_module_reports_skipped_and_leaves_its_checks_unreviewed() {
    let fixture = fixture();
    let disabled = run(
        fixture.repo(),
        &["analysis", "disable", "secrets", "--json"],
    );
    assert_eq!(disabled.status.code(), Some(0), "{}", stderr(&disabled));
    let report = envelope(&disabled);
    assert_eq!(report["data"]["changed"], true);
    assert_eq!(report["data"]["module"]["module"], "secrets");
    assert_eq!(report["data"]["module"]["enabled"], false);
    assert_eq!(report["data"]["module"]["status"], "skipped");
    assert!(
        report["data"]["module"]["reason"]
            .as_str()
            .expect("a skipped module states why")
            .contains("disabled")
    );

    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let status_body = envelope(&status);
    let secrets = modules(&status_body)
        .into_iter()
        .find(|(id, _)| id == "secrets")
        .expect("the secrets module is reported")
        .1;
    assert_eq!(secrets["enabled"], false);
    assert_eq!(secrets["status"], "skipped");
    // D1: the checks the module owns are unreviewed, never a pass by silence.
    let coverage = run(
        fixture.repo(),
        &["coverage", "--candidate", &fixture.candidate, "--json"],
    );
    assert_eq!(coverage.status.code(), Some(0), "{}", stderr(&coverage));
    let coverage = envelope(&coverage);
    assert_eq!(
        coverage["data"]["units"],
        json!([]),
        "a module that did not run records no coverage"
    );

    let closed = run(
        fixture.repo(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let closed = envelope(&closed);
    let secrets = closed["data"]["analysis"]
        .as_array()
        .expect("the close report carries the module section")
        .iter()
        .find(|row| row["module"] == "secrets")
        .expect("the secrets module is reported")
        .clone();
    assert_eq!(secrets["enabled"], false);
    assert_eq!(secrets["status"], "skipped");

    let human = run(
        fixture.repo(),
        &["candidate", "close", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for line in [
        "analysis 5 modules",
        "  secrets disabled (not the default) version 4 status skipped",
        "    reason module `secrets` is disabled",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }
}

#[test]
fn enabling_restores_the_module() {
    let fixture = fixture();
    let disabled = run(fixture.repo(), &["analysis", "disable", "tests", "--json"]);
    assert_eq!(disabled.status.code(), Some(0), "{}", stderr(&disabled));
    assert_eq!(envelope(&disabled)["data"]["module"]["status"], "skipped");

    let enabled = run(fixture.repo(), &["analysis", "enable", "tests", "--json"]);
    assert_eq!(enabled.status.code(), Some(0), "{}", stderr(&enabled));
    let report = envelope(&enabled);
    assert_eq!(report["data"]["changed"], true);
    assert_eq!(report["data"]["module"]["enabled"], true);
    assert_eq!(report["data"]["module"]["enabled_by_default"], false);
    assert_eq!(report["data"]["module"]["status"], "unsupported");

    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let status = envelope(&status);
    let tests = modules(&status)
        .into_iter()
        .find(|(id, _)| id == "tests")
        .expect("the tests module is reported")
        .1;
    assert_eq!(tests["enabled"], true);
    assert_eq!(tests["status"], "unsupported");
    assert_eq!(
        status["data"]["modules"]
            .as_array()
            .expect("modules")
            .iter()
            .filter(|row| row["module"] == "documentation")
            .map(|row| row["enabled"].clone())
            .collect::<Vec<_>>(),
        vec![json!(false)],
        "enabling one module leaves the other opt-in module alone"
    );
}

#[test]
fn the_close_report_lists_every_module_even_when_nothing_ran() {
    let fixture = fixture();
    let closed = run(
        fixture.repo(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let closed = envelope(&closed);
    assert_eq!(closed["data"]["coverage"], json!([]));
    let analysis = closed["data"]["analysis"]
        .as_array()
        .expect("the close report carries the module section");
    assert_eq!(
        analysis
            .iter()
            .map(|row| row["module"].as_str().expect("module id"))
            .collect::<Vec<_>>(),
        ["secrets", "dependencies", "rules", "documentation", "tests"],
        "every module is listed, not only the ones that produced something"
    );
    for row in analysis {
        let module = row["module"].as_str().expect("module id");
        assert!(row["enabled_by_default"].is_boolean(), "{module}");
        let version = match module {
            "secrets" => 4,
            "dependencies" => 3,
            "rules" => 4,
            "documentation" => 4,
            "tests" => 2,
            _ => 1,
        };
        assert_eq!(row["version"], json!(version), "{module}");
        assert!(
            row["reason"].as_str().is_some(),
            "`{module}` states why it is not completed: {row}"
        );
        assert!(
            !matches!(row["status"].as_str(), Some("completed")),
            "`{module}` has not run, so it cannot report a completed run"
        );
    }

    let human = run(
        fixture.repo(),
        &["candidate", "close", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(text.contains("analysis 5 modules"), "{text}");
    for module in ["secrets", "dependencies", "rules", "documentation", "tests"] {
        assert!(
            text.contains(&format!("  {module} ")),
            "the close report names `{module}`: {text}"
        );
    }
    assert!(
        text.contains("reason module `secrets` holds no judgement for this candidate yet"),
        "{text}"
    );
}

#[test]
fn an_unknown_module_is_refused_and_nothing_is_written() {
    let fixture = fixture();
    let before = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(before.status.code(), Some(0), "{}", stderr(&before));
    let before = envelope(&before);

    let refused = run(fixture.repo(), &["analysis", "disable", "sast", "--json"]);
    assert_eq!(
        refused.status.code(),
        Some(2),
        "an unknown module is a caller mistake: {}",
        stderr(&refused)
    );
    let refused = envelope(&refused);
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["error"]["kind"], "invalid_usage");
    let message = refused["error"]["message"]
        .as_str()
        .expect("the refusal states why");
    assert!(message.contains("sast"), "{message}");
    assert!(
        message.contains("secrets") && message.contains("documentation"),
        "the refusal lists the closed set: {message}"
    );

    let after = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(after.status.code(), Some(0), "{}", stderr(&after));
    assert_eq!(
        envelope(&after)["data"]["modules"],
        before["data"]["modules"],
        "the refusal wrote nothing"
    );
}

#[test]
fn a_module_version_moved_shows_stale_and_stales_the_units_it_owns() {
    let fixture = fixture();
    let recorded = run(
        fixture.repo(),
        &[
            "coverage",
            "record",
            "--candidate",
            &fixture.candidate,
            "--check",
            "security/secret_exposure",
            "--outcome",
            "inconclusive",
            "--commit",
            &fixture.head,
            "--missing",
            "the scan needs a credential rule set this build does not ship",
            "--json",
        ],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));
    assert_eq!(envelope(&recorded)["data"]["state"], "current");

    // A store that outlived its build records the version it judged under, in the
    // registry and on the unit that holds the judgement.
    let connection =
        rusqlite::Connection::open(database(&fixture)).expect("open the store directly");
    connection
        .execute_batch(
            "UPDATE analysis_modules SET version = version + 1 WHERE module_id = 'secrets';
             UPDATE coverage_units SET module_version = module_version + 1
              WHERE check_id = 'security/secret_exposure';",
        )
        .expect("move the recorded module version");
    drop(connection);

    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let status = envelope(&status);
    let secrets = modules(&status)
        .into_iter()
        .find(|(id, _)| id == "secrets")
        .expect("the secrets module is reported")
        .1;
    assert_eq!(secrets["status"], "stale");
    let reason = secrets["reason"]
        .as_str()
        .expect("a stale module states why");
    let declared = secrets["version"]
        .as_u64()
        .expect("the module declares a version");
    assert!(
        reason.contains(&declared.to_string()),
        "the reason names the version the engine declares: {reason}"
    );
    assert!(
        reason.contains(&(declared + 1).to_string()),
        "the reason names the version the store recorded: {reason}"
    );

    let coverage = run(
        fixture.repo(),
        &["coverage", "--candidate", &fixture.candidate, "--json"],
    );
    assert_eq!(coverage.status.code(), Some(0), "{}", stderr(&coverage));
    let coverage = envelope(&coverage);
    let unit = &coverage["data"]["units"][0];
    assert_eq!(unit["check"], "security/secret_exposure");
    assert_eq!(unit["state"], "stale");
    assert!(
        unit["stale_reason"]
            .as_str()
            .expect("a stale unit states why")
            .contains("secrets"),
        "{unit}"
    );
}

/// The second defect the second round of independent verification found: a store this
/// build opens was recorded under an earlier rule set, so it reports `stale` with both
/// versions and no remedy.
#[test]
fn a_store_recorded_under_an_earlier_rule_set_states_what_moved_and_the_remedy() {
    let fixture = fixture();
    let db = database(&fixture);
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));

    // A store the earlier build wrote records the version it judged under: the
    // dependencies rule set moved from two to three in this build.
    let connection = rusqlite::Connection::open(&db).expect("open the store directly");
    connection
        .execute(
            "UPDATE analysis_modules SET version = 2 WHERE module_id = 'dependencies'",
            [],
        )
        .expect("age the recorded rule set");
    drop(connection);

    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let dependencies = modules(&envelope(&status))
        .into_iter()
        .find(|(id, _)| id == "dependencies")
        .expect("the dependencies module is reported")
        .1;
    assert_eq!(dependencies["status"], "stale", "{dependencies}");
    assert_eq!(dependencies["version"], json!(3), "{dependencies}");
    let reason = dependencies["reason"]
        .as_str()
        .expect("a stale module states why")
        .to_owned();
    assert!(
        reason.contains("rule set moved from 2 to 3"),
        "the reason names the move: {reason}"
    );
    assert!(
        reason.contains("run analysis again in this repository"),
        "the reason states the remedy: {reason}"
    );
    assert!(
        reason.contains("under the current rules"),
        "the remedy says what running again buys: {reason}"
    );

    let human = run(fixture.repo(), &["analysis", "status"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    assert!(
        stdout(&human).contains(&format!("    reason {reason}")),
        "the readable report states the same reason: {}",
        stdout(&human)
    );

    // The close report reads the same fact, so it states the same thing.
    let closed = run(
        fixture.repo(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let row = close_module(&envelope(&closed), "dependencies");
    assert_eq!(row["status"], "stale", "{row}");
    let closed_reason = row["reason"].as_str().expect("a stale module states why");
    assert!(
        closed_reason.contains("rule set moved from 2 to 3")
            && closed_reason.contains("run analysis again in this repository"),
        "the close report states the move and the remedy: {row}"
    );
}

// ---------------------------------------------------------------------------
// The secrets module end to end: AC-18, D3 and the close report.
// ---------------------------------------------------------------------------

const FAKE_AWS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
const FAKE_PRIVATE_KEY_BODY: &str = "MIIEowIBAAKCAQEA0fakeprivatematerial0notarealkey0example";

/// A repository whose change adds a fake AWS key and a fake private key block.
///
/// The files are force-added: a developer's global Git ignore may rule out a
/// credential-shaped name (`*.pem`, `*.key`, `.env*`), and what a fixture commits must
/// not depend on the machine it runs on.
fn secrets_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    write(repo, "lib.ts", "export function value() { return 3; }\n");
    write(
        repo,
        "config/prod.env",
        &format!("AWS_ACCESS_KEY_ID={FAKE_AWS_KEY}\n"),
    );
    write(
        repo,
        "certs/server.pem",
        &format!(
            "-----BEGIN RSA PRIVATE KEY-----\n{FAKE_PRIVATE_KEY_BODY}\n-----END RSA PRIVATE KEY-----\n"
        ),
    );
    git(
        repo,
        &["add", "-f", "--", "config/prod.env", "certs/server.pem"],
    );
    let head = commit(repo, "add a credential");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    Fixture {
        dir,
        candidate,
        head,
    }
}

fn sqlite(args: &[&str]) -> String {
    let output = Command::new("sqlite3")
        .args(args)
        .output()
        .expect("sqlite3 is available");
    assert!(
        output.status.success(),
        "sqlite3 {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("sqlite3 stdout is UTF-8")
}

/// Fold the write-ahead log into the store, so an immutable reader sees every row.
fn checkpoint(db: &Path) {
    sqlite(&[
        db.to_str().expect("the store path is UTF-8"),
        "PRAGMA wal_checkpoint(TRUNCATE);",
    ]);
}

/// Every row of every table, read from an immutable snapshot of the store.
fn store_rows(db: &Path) -> String {
    checkpoint(db);
    let uri = format!("file:{}?immutable=1", db.display());
    let tables = sqlite(&[
        "-readonly",
        &uri,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    ]);
    let mut rows = String::new();
    for table in tables
        .lines()
        .map(str::trim)
        .filter(|table| !table.is_empty())
    {
        rows.push_str(&sqlite(&[
            "-readonly",
            &uri,
            &format!("SELECT * FROM \"{table}\";"),
        ]));
    }
    rows
}

fn store_count(db: &Path, sql: &str) -> String {
    checkpoint(db);
    let uri = format!("file:{}?immutable=1", db.display());
    sqlite(&["-readonly", &uri, sql]).trim().to_owned()
}

/// Whether the store file, or either of its sidecars, carries `needle` as bytes.
fn store_carries(db: &Path, needle: &str) -> bool {
    let mut files = vec![db.to_path_buf()];
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", db.display()));
        if sidecar.exists() {
            files.push(sidecar);
        }
    }
    files.iter().any(|file| {
        Command::new("grep")
            .args(["-a", "-q", "-F", needle])
            .arg(file)
            .status()
            .expect("grep is available")
            .success()
    })
}

#[test]
fn a_credential_in_the_change_is_reported_redacted_and_never_stored_or_printed() {
    let fixture = secrets_fixture();
    let db = database(&fixture);
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    assert_eq!(stderr(&executed), "");
    let report = envelope(&executed);
    assert_eq!(report["ok"], true);
    let secrets = modules(&report)
        .into_iter()
        .find(|(id, _)| id == "secrets")
        .expect("the secrets module is reported")
        .1;
    assert_eq!(secrets["status"], "completed");
    let scan = &secrets["scan"];
    assert_eq!(scan["files_read"], json!(3));
    assert_eq!(scan["source_files"], json!(1));
    assert_eq!(scan["config_files"], json!(1));
    assert_eq!(scan["artifact_files"], json!(1));
    assert_eq!(scan["findings"], json!(2));
    assert_eq!(scan["new_findings"], json!(2));

    let findings = secrets["findings"]
        .as_array()
        .expect("the run lists its redacted findings");
    assert_eq!(findings.len(), 2);
    let aws = findings
        .iter()
        .find(|finding| finding["rule"] == "secrets/aws_access_key_id")
        .expect("the AWS shape is reported with its rule id");
    assert_eq!(aws["path"], "config/prod.env");
    assert_eq!(aws["line_start"], json!(1));
    assert_eq!(aws["line_end"], json!(1));
    let identifier = aws["identifier"].as_str().expect("a masked identifier");
    assert!(identifier.starts_with("aws_access_key_id#"), "{identifier}");
    assert!(!identifier.contains("AKIA"), "{identifier}");
    assert_eq!(aws["severity"], "critical");
    assert_eq!(aws["confidence"], "high");
    let block = findings
        .iter()
        .find(|finding| finding["rule"] == "secrets/private_key_block")
        .expect("the private key block is reported with its rule id");
    assert_eq!(block["path"], "certs/server.pem");
    assert_eq!(block["line_start"], json!(1));
    assert_eq!(block["line_end"], json!(3));

    let human = run(
        fixture.repo(),
        &["analysis", "run", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for line in [
        "  secrets enabled (default) version 4 status completed",
        "    finding secrets/aws_access_key_id config/prod.env:1-1",
        "    finding secrets/private_key_block certs/server.pem:1-3",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }

    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let status_body = envelope(&status);
    let secrets = modules(&status_body)
        .into_iter()
        .find(|(id, _)| id == "secrets")
        .expect("the secrets module is reported")
        .1;
    assert_eq!(secrets["status"], "completed");
    assert_eq!(secrets["version"], json!(4));
    let reason = secrets["reason"]
        .as_str()
        .expect("a result states its counts");
    assert!(
        reason.contains("scanned 3 file(s) (1 source, 1 config, 1 artifact)"),
        "{reason}"
    );
    assert!(reason.contains("2 finding(s)"), "{reason}");

    // D2 and W7 D4: the finding is `proposed`, so the close report shows it as
    // unverified instead of publishing it.
    let closed = run(
        fixture.repo(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let closed_body = envelope(&closed);
    let unverified = closed_body["data"]["findings"]["unverified"]
        .as_array()
        .expect("the unverified section");
    assert_eq!(
        unverified.len(),
        2,
        "both findings are unverified: {unverified:?}"
    );
    let entry = unverified
        .iter()
        .find(|entry| {
            entry["deduplication_key"]
                .as_str()
                .is_some_and(|key| key.contains("secrets/aws_access_key_id"))
        })
        .expect("the AWS finding is unverified");
    assert_eq!(entry["verification_status"], "proposed");
    assert_eq!(
        entry["title"],
        "secrets/aws_access_key_id: config/prod.env:1"
    );
    let analysis = closed_body["data"]["analysis"]
        .as_array()
        .expect("the close report carries the module section")
        .iter()
        .find(|row| row["module"] == "secrets")
        .expect("the secrets module is reported")
        .clone();
    assert_eq!(analysis["status"], "completed");
    assert!(
        analysis["reason"]
            .as_str()
            .expect("a completed module states what its judgement is")
            .contains("security/secret_exposure"),
        "{analysis}"
    );
    assert!(
        analysis["repository"]["reason"]
            .as_str()
            .expect("the repository's result states its counts")
            .contains("2 finding(s)"),
        "the scope the run read stays in the close report beside the candidate's verdict: \
         {analysis}"
    );

    // D3: the value appears in no stored row, in no byte of the store and in no
    // output of any command that produced the finding.
    let printed = [
        stdout(&executed),
        stdout(&human),
        stdout(&status),
        stdout(&closed),
        stderr(&executed),
        stderr(&human),
        stderr(&status),
        stderr(&closed),
    ]
    .concat();
    let rows = store_rows(&db);
    assert!(
        rows.contains("secrets/aws_access_key_id"),
        "every table of the store was read: {rows}"
    );
    for secret in [FAKE_AWS_KEY, FAKE_PRIVATE_KEY_BODY] {
        assert!(!printed.contains(secret), "a command printed the value");
        assert!(!rows.contains(secret), "a stored row carries the value");
        assert!(
            !store_carries(&db, secret),
            "a byte of the store carries the value"
        );
    }
    assert!(
        !printed.contains("AKIA"),
        "no command printed a prefix of the value"
    );
}

#[test]
fn a_disabled_secrets_module_is_skipped_by_the_run_and_records_nothing() {
    let fixture = secrets_fixture();
    let disabled = run(
        fixture.repo(),
        &["analysis", "disable", "secrets", "--json"],
    );
    assert_eq!(disabled.status.code(), Some(0), "{}", stderr(&disabled));
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    let secrets = modules(&envelope(&executed))
        .into_iter()
        .find(|(id, _)| id == "secrets")
        .expect("the secrets module is reported")
        .1;
    assert_eq!(secrets["status"], "skipped");
    assert!(secrets["scan"].is_null(), "a skipped module did not scan");
    assert_eq!(secrets["findings"], json!([]));

    let coverage = run(
        fixture.repo(),
        &["coverage", "--candidate", &fixture.candidate, "--json"],
    );
    assert_eq!(coverage.status.code(), Some(0), "{}", stderr(&coverage));
    let coverage = envelope(&coverage);
    assert!(
        coverage["data"]["units"]
            .as_array()
            .expect("units")
            .iter()
            .all(|unit| unit["check"] != "security/secret_exposure"),
        "the disabled module's check stays unreviewed: {coverage}"
    );
    let closed = run(
        fixture.repo(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let closed = envelope(&closed);
    assert_eq!(
        closed["data"]["findings"]["unverified"],
        json!([]),
        "no finding appears"
    );
    let analysis = closed["data"]["analysis"]
        .as_array()
        .expect("the module section")
        .iter()
        .find(|row| row["module"] == "secrets")
        .expect("the secrets module is reported")
        .clone();
    assert_eq!(analysis["status"], "skipped");
}

#[test]
fn close_reports_the_module_stale_after_its_scanned_configuration_changes() {
    let fixture = secrets_fixture();
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    let executed = envelope(&executed);
    assert_eq!(
        executed["data"]["modules"]
            .as_array()
            .expect("modules")
            .iter()
            .find(|row| row["module"] == "secrets")
            .expect("the secrets module is reported")["status"],
        "completed"
    );

    // The very configuration file the scan read changes, and the branch moves with it.
    write(fixture.repo(), "config/prod.env", "# rotated\n");
    git(fixture.repo(), &["add", "-f", "--", "config/prod.env"]);
    let moved = commit(fixture.repo(), "rotate the credential");
    assert_ne!(moved, fixture.head, "the fixture really committed");

    let coverage = run(
        fixture.repo(),
        &["coverage", "--candidate", &fixture.candidate, "--json"],
    );
    assert_eq!(coverage.status.code(), Some(0), "{}", stderr(&coverage));
    let coverage = envelope(&coverage);
    assert_eq!(
        unit_of(&coverage, "security/secret_exposure")["state"],
        "stale"
    );

    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let status_body = envelope(&status);
    let secrets = modules(&status_body)
        .into_iter()
        .find(|(id, _)| id == "secrets")
        .expect("the secrets module is reported")
        .1;
    assert_eq!(
        secrets["status"], "stale",
        "a module whose scan is stale does not report completed: {secrets}"
    );
    let reason = secrets["reason"]
        .as_str()
        .expect("a stale module states why");
    assert!(reason.contains("config/prod.env"), "{reason}");

    let closed = run(
        fixture.repo(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let closed_body = envelope(&closed);
    let closed_unit = closed_unit_of(&closed_body, "security/secret_exposure");
    assert_eq!(closed_unit["state"], "stale");
    assert!(
        closed_unit["stale_reason"]
            .as_str()
            .expect("a stale unit states why")
            .contains("configuration"),
        "{closed_unit}"
    );
    let analysis = closed_body["data"]["analysis"]
        .as_array()
        .expect("the close report carries the module section")
        .iter()
        .find(|row| row["module"] == "secrets")
        .expect("the secrets module is reported")
        .clone();
    assert_eq!(analysis["status"], "stale", "{analysis}");
    assert!(
        analysis["reason"]
            .as_str()
            .expect("a stale module states why")
            .contains("security/secret_exposure"),
        "{analysis}"
    );

    let human = run(
        fixture.repo(),
        &["candidate", "close", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(
        text.contains("  secrets enabled (default) version 4 status stale"),
        "{text}"
    );
}

#[test]
fn disabling_a_module_after_a_run_invalidates_the_judgement_it_made() {
    let fixture = secrets_fixture();
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    let coverage = run(
        fixture.repo(),
        &["coverage", "--candidate", &fixture.candidate, "--json"],
    );
    assert_eq!(coverage.status.code(), Some(0), "{}", stderr(&coverage));
    assert_eq!(
        unit_of(&envelope(&coverage), "security/secret_exposure")["state"],
        "current"
    );

    let disabled = run(
        fixture.repo(),
        &["analysis", "disable", "secrets", "--json"],
    );
    assert_eq!(disabled.status.code(), Some(0), "{}", stderr(&disabled));
    assert_eq!(envelope(&disabled)["data"]["module"]["status"], "skipped");

    let coverage = run(
        fixture.repo(),
        &["coverage", "--candidate", &fixture.candidate, "--json"],
    );
    assert_eq!(coverage.status.code(), Some(0), "{}", stderr(&coverage));
    let coverage = envelope(&coverage);
    let unit = unit_of(&coverage, "security/secret_exposure");
    assert_eq!(
        unit["state"], "stale",
        "the judgement of a module that will not run again is not current: {unit}"
    );
    let reason = unit["stale_reason"]
        .as_str()
        .expect("a stale unit states why");
    assert!(reason.contains("secrets"), "{reason}");
    assert!(reason.contains("disabled"), "{reason}");

    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let secrets = modules(&envelope(&status))
        .into_iter()
        .find(|(id, _)| id == "secrets")
        .expect("the secrets module is reported")
        .1;
    assert_eq!(secrets["status"], "skipped");

    let closed = run(
        fixture.repo(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let closed_body = envelope(&closed);
    assert_eq!(
        closed_unit_of(&closed_body, "security/secret_exposure")["state"],
        "stale",
        "the close report shows the unit stale instead of current"
    );
    let analysis = closed_body["data"]["analysis"]
        .as_array()
        .expect("the module section")
        .iter()
        .find(|row| row["module"] == "secrets")
        .expect("the secrets module is reported")
        .clone();
    assert_eq!(analysis["status"], "skipped");

    let human = run(
        fixture.repo(),
        &["candidate", "close", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(
        text.contains("  secrets disabled (not the default) version 4 status skipped"),
        "{text}"
    );
    assert!(text.contains("stale"), "{text}");
}

#[test]
fn a_second_run_at_the_same_commit_adds_no_finding_and_says_so() {
    let fixture = secrets_fixture();
    let db = database(&fixture);
    let first = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let first = modules(&envelope(&first))
        .into_iter()
        .find(|(id, _)| id == "secrets")
        .expect("the secrets module is reported")
        .1;
    assert_eq!(first["scan"]["new_findings"], json!(2));
    let second = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(second.status.code(), Some(0), "{}", stderr(&second));
    let second = modules(&envelope(&second))
        .into_iter()
        .find(|(id, _)| id == "secrets")
        .expect("the secrets module is reported")
        .1;
    assert_eq!(second["status"], "completed");
    assert_eq!(second["scan"]["findings"], json!(2));
    assert_eq!(second["scan"]["new_findings"], json!(0));
    assert!(
        second["reason"]
            .as_str()
            .expect("the second run states what it did")
            .contains("0 new"),
        "{second}"
    );
    let keys = |report: &Value| {
        report["findings"]
            .as_array()
            .expect("the run lists its findings")
            .iter()
            .map(|finding| {
                (
                    finding["deduplication_key"].clone(),
                    finding["identifier"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        keys(&first),
        keys(&second),
        "the same redacted findings, only one of them new"
    );
    assert_eq!(
        store_count(&db, "SELECT count(*) FROM findings;"),
        "2",
        "the deduplication key keeps one row per hit"
    );
}

/// Bytes that are not UTF-8 text, so the committed-tree reader cannot read the file.
const NOT_TEXT: &[u8] = b"\x00\x01\x02binary\xff\xfe";

fn write_bytes(repo: &Path, path: &str, contents: &[u8]) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    fs::write(path, contents).expect("write fixture file");
}

#[test]
fn an_unreadable_file_leaves_the_run_a_successful_report() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    write(
        repo,
        "lib.ts",
        "export function value() { return 1; }\n// one more line\n",
    );
    write(
        repo,
        "config/prod.env",
        &format!("AWS_ACCESS_KEY_ID={FAKE_AWS_KEY}\n"),
    );
    git(repo, &["add", "-f", "--", "config/prod.env"]);
    commit(repo, "add a credential");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let first = run(
        repo,
        &["analysis", "run", "--candidate", &candidate, "--json"],
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));

    // The branch moves on and the change grows a file that is not text at all.
    write(
        repo,
        "lib.ts",
        "export function value() { return 1; }\n// two more lines\n",
    );
    write_bytes(repo, "data.bin", NOT_TEXT);
    git(repo, &["add", "-f", "--", "data.bin"]);
    commit(repo, "add a binary file");
    let second = run(
        repo,
        &["analysis", "run", "--candidate", &candidate, "--json"],
    );
    assert_eq!(
        second.status.code(),
        Some(0),
        "a successful report with an unreadable file is not a runtime failure: {}",
        stderr(&second)
    );
    assert_eq!(stderr(&second), "");
    let report = envelope(&second);
    assert_eq!(report["ok"], true);
    assert_eq!(report["warnings"], json!([]));
    let secrets = modules(&report)
        .into_iter()
        .find(|(id, _)| id == "secrets")
        .expect("the secrets module is reported")
        .1;
    assert_eq!(secrets["status"], "completed");
    assert_eq!(secrets["scan"]["findings"], json!(1));
    assert_eq!(secrets["scan"]["new_findings"], json!(0));
    let reason = secrets["reason"]
        .as_str()
        .expect("the run states what it did");
    assert!(reason.contains("data.bin"), "{reason}");
    let findings = secrets["findings"]
        .as_array()
        .expect("the run lists its findings");
    assert_eq!(findings.len(), 1, "the credential is still reported");
    assert_eq!(findings[0]["path"], "config/prod.env");
    assert_eq!(findings[0]["new"], false);

    // The close report shows the module honestly instead of a failed run.
    let closed = run(
        repo,
        &["candidate", "close", "--candidate", &candidate, "--json"],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let printed = closed.stdout.clone();
    let closed = envelope(&closed);
    let secrets = closed["data"]["analysis"]
        .as_array()
        .expect("the close report carries the module section")
        .iter()
        .find(|row| row["module"] == "secrets")
        .expect("the secrets module is reported")
        .clone();
    assert_eq!(
        secrets["status"], "completed",
        "the rerun re-judged the credential it re-found, so the candidate's judgement \
         describes the head the change grew: {secrets}"
    );
    let reason = secrets["reason"]
        .as_str()
        .expect("the close report states what the module did");
    assert!(
        reason.contains("security/secret_exposure"),
        "the reason names the check the candidate's judgement covers: {reason}"
    );
    assert!(
        reason.contains("failed"),
        "the reason states the outcome the rerun reached: {reason}"
    );
    assert!(
        !String::from_utf8_lossy(&printed).contains("missing_finding"),
        "no judgement is refused: {}",
        String::from_utf8_lossy(&printed)
    );
}

/// A repository whose base is clean and which carries two candidate branches from it:
/// `feat/a` adds a credential and `feat/b` changes the source differently, with no
/// credential.
struct TwoCandidates {
    dir: tempfile::TempDir,
    a: String,
    b: String,
}

impl TwoCandidates {
    fn repo(&self) -> &Path {
        self.dir.path()
    }
}

fn two_candidates() -> TwoCandidates {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");

    git(repo, &["checkout", "-q", "-b", "feat/a"]);
    write(repo, "lib.ts", "export function value() { return 3; }\n");
    write(
        repo,
        "config/prod.env",
        &format!("AWS_ACCESS_KEY_ID={FAKE_AWS_KEY}\n"),
    );
    git(repo, &["add", "-f", "--", "config/prod.env"]);
    commit(repo, "add a credential");

    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["checkout", "-q", "-b", "feat/b"]);
    write(
        repo,
        "lib.ts",
        "export function value() { return 1; }\nexport function helper() { return 2; }\n",
    );
    commit(repo, "a clean change");

    let open = |branch: &str| -> String {
        let opened = run(
            repo,
            &[
                "candidate",
                "open",
                "--base",
                &base,
                "--branch",
                branch,
                "--json",
            ],
        );
        assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
        envelope(&opened)["data"]["candidate"]["id"]
            .as_str()
            .expect("candidate id")
            .to_owned()
    };
    TwoCandidates {
        a: open("feat/a"),
        b: open("feat/b"),
        dir,
    }
}

/// The coverage unit a close report states for `check`.
fn closed_unit_of<'a>(closed: &'a Value, check: &str) -> &'a Value {
    closed["data"]["coverage"]
        .as_array()
        .and_then(|units| units.iter().find(|unit| unit["check"] == check))
        .unwrap_or_else(|| panic!("`{check}` carries a unit: {closed}"))
}

/// The coverage unit `coverage` reports for `check`.
fn unit_of<'a>(coverage: &'a Value, check: &str) -> &'a Value {
    coverage["data"]["units"]
        .as_array()
        .and_then(|units| units.iter().find(|unit| unit["check"] == check))
        .unwrap_or_else(|| panic!("`{check}` carries a unit: {coverage}"))
}

/// The state and stale reason `coverage` reports for one candidate's credential unit.
fn coverage_state_of(repo: &Path, candidate: &str) -> (String, String) {
    let coverage = run(repo, &["coverage", "--candidate", candidate, "--json"]);
    assert_eq!(coverage.status.code(), Some(0), "{}", stderr(&coverage));
    let coverage = envelope(&coverage);
    let unit = unit_of(&coverage, "security/secret_exposure");
    (
        unit["state"].as_str().unwrap_or_default().to_owned(),
        unit["stale_reason"].as_str().unwrap_or_default().to_owned(),
    )
}

#[test]
fn a_run_in_another_candidate_leaves_the_invalidated_candidate_stale() {
    let fixture = two_candidates();
    let repo = fixture.repo();

    let executed = run(
        repo,
        &["analysis", "run", "--candidate", &fixture.a, "--json"],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    assert_eq!(coverage_state_of(repo, &fixture.a).0, "current");

    let disabled = run(repo, &["analysis", "disable", "secrets", "--json"]);
    assert_eq!(disabled.status.code(), Some(0), "{}", stderr(&disabled));
    let enabled = run(repo, &["analysis", "enable", "secrets", "--json"]);
    assert_eq!(enabled.status.code(), Some(0), "{}", stderr(&enabled));
    assert_eq!(
        envelope(&enabled)["data"]["module"]["status"],
        "stale",
        "re-enabling does not resurrect the invalidated result"
    );
    let (state, reason) = coverage_state_of(repo, &fixture.a);
    assert_eq!(state, "stale", "A is stale until it is judged again");
    assert!(reason.contains("secrets"), "{reason}");
    assert!(reason.contains("disabled"), "{reason}");

    // A clean candidate on another branch from the same base, run afterwards.
    let executed = run(
        repo,
        &["analysis", "run", "--candidate", &fixture.b, "--json"],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    assert_eq!(
        coverage_state_of(repo, &fixture.b).0,
        "current",
        "B was judged by the run in B"
    );
    let (state, reason) = coverage_state_of(repo, &fixture.a);
    assert_eq!(
        state, "stale",
        "a run in another candidate is not a judgement of A: {reason}"
    );
    assert!(reason.contains("disabled"), "{reason}");

    // A itself re-judges it, and only then is it current again.
    let executed = run(
        repo,
        &["analysis", "run", "--candidate", &fixture.a, "--json"],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    assert_eq!(coverage_state_of(repo, &fixture.a).0, "current");
    assert_eq!(coverage_state_of(repo, &fixture.b).0, "current");
}

/// One module row of a close report, by module id.
fn close_module(report: &Value, module: &str) -> Value {
    report["data"]["analysis"]
        .as_array()
        .unwrap_or_else(|| panic!("no module section: {report}"))
        .iter()
        .find(|row| row["module"] == module)
        .unwrap_or_else(|| panic!("`{module}` is reported: {report}"))
        .clone()
}

#[test]
fn a_close_report_states_the_candidate_it_closes_and_not_another_candidates_result() {
    let fixture = two_candidates();
    let repo = fixture.repo();

    let executed = run(
        repo,
        &["analysis", "run", "--candidate", &fixture.a, "--json"],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    let disabled = run(repo, &["analysis", "disable", "secrets", "--json"]);
    assert_eq!(disabled.status.code(), Some(0), "{}", stderr(&disabled));
    let enabled = run(repo, &["analysis", "enable", "secrets", "--json"]);
    assert_eq!(enabled.status.code(), Some(0), "{}", stderr(&enabled));
    // A clean candidate on another branch from the same base, judged afterwards: its
    // judgement is the repository's newest one, and it says nothing about A.
    let executed = run(
        repo,
        &["analysis", "run", "--candidate", &fixture.b, "--json"],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));

    // A closes only once B has run, because both builds refuse to run analysis on a
    // closed candidate.
    let closed = run(
        repo,
        &["candidate", "close", "--candidate", &fixture.a, "--json"],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let closed = envelope(&closed);
    let secrets = close_module(&closed, "secrets");
    assert_eq!(
        secrets["status"], "stale",
        "A's own judgement is what the disable invalidated, and B's run judges nothing of \
         A's: {secrets}"
    );
    let reason = secrets["reason"]
        .as_str()
        .expect("a stale module states why");
    assert!(reason.contains("secrets"), "{reason}");
    assert!(
        reason.contains("disabled"),
        "the reason names the disablement: {reason}"
    );
    assert_eq!(
        secrets["repository"]["status"], "completed",
        "the repository's own result is stated beside A's verdict, not claimed for A: {secrets}"
    );

    let human = run(repo, &["candidate", "close", "--candidate", &fixture.a]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(
        text.contains("  secrets enabled (default) version 4 status stale"),
        "{text}"
    );
    assert!(text.contains("    repository completed"), "{text}");

    let closed = run(
        repo,
        &["candidate", "close", "--candidate", &fixture.b, "--json"],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let closed = envelope(&closed);
    assert_eq!(
        close_module(&closed, "secrets")["status"],
        "completed",
        "B was judged by the run in B"
    );
}

#[test]
fn a_store_from_an_earlier_build_of_sixteen_is_refused_with_the_remedy_not_a_sql_error() {
    let fixture = fixture();
    let db = database(&fixture);
    let recorded = run(
        fixture.repo(),
        &[
            "coverage",
            "record",
            "--candidate",
            &fixture.candidate,
            "--check",
            "resilience/slo_compliance",
            "--outcome",
            "inconclusive",
            "--commit",
            &fixture.head,
            "--missing",
            "the repository declares no SLO definition",
            "--json",
        ],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));

    // The shape an earlier build of schema sixteen left behind: the version that build
    // advertised, without the module columns on the unit and without the network column
    // schema seventeen adds. The column cannot be dropped from the table the CHECK
    // constraint names, so the table is rebuilt in its sixteen shape.
    let connection = rusqlite::Connection::open(&db).expect("open the store directly");
    connection
        .execute_batch(
            "ALTER TABLE analysis_modules RENAME TO analysis_modules_seventeen;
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
             INSERT INTO analysis_modules
                 (repository_id, module_id, enabled, version, last_status, last_reason,
                  updated_at)
                 SELECT repository_id, module_id, enabled, version, last_status,
                        last_reason, updated_at
                   FROM analysis_modules_seventeen;
             DROP TABLE analysis_modules_seventeen;
             ALTER TABLE coverage_units DROP COLUMN module_version;
             ALTER TABLE coverage_units DROP COLUMN module_invalidated_reason;
             DROP TABLE annotation_gaps;
             DROP TABLE annotation_evidence;
             DROP TABLE annotation_checks;
             DROP TABLE annotation_edges;
             DROP TABLE annotation_nodes;
             DROP INDEX scans_identity;
             DROP INDEX scan_units_identity;
             DROP TABLE scan_promotions;
             DROP TABLE scan_evidence;
             DROP TABLE scan_units;
             DROP TABLE scan_tasks;
             DROP TABLE scans;
             DROP TABLE annotations;
             PRAGMA user_version = 16;",
        )
        .expect("rewind the store to the shape an earlier build wrote");
    drop(connection);
    checkpoint(&db);
    let before = fs::read(&db).expect("read the store");

    let refused = run(
        fixture.repo(),
        &["coverage", "--candidate", &fixture.candidate, "--json"],
    );
    let after = fs::read(&db).expect("read the store");

    assert_eq!(
        refused.status.code(),
        Some(5),
        "a store that cannot be opened is a runtime failure: {}",
        stderr(&refused)
    );
    let refused = envelope(&refused);
    assert_eq!(refused["ok"], false);
    assert_eq!(
        refused["error"]["kind"], "runtime_failure",
        "the store's own unopenable class, not a coverage failure: {refused}"
    );
    let message = refused["error"]["message"]
        .as_str()
        .expect("the refusal states why");
    assert!(
        message.contains("coverage_units.module_version"),
        "the refusal names the missing column: {message}"
    );
    assert!(
        message.contains("schema version 16"),
        "the refusal names the version the store claims: {message}"
    );
    assert!(
        message.contains("recreated") && message.contains("deleting"),
        "the refusal states the remedy a person can act on: {message}"
    );
    assert!(
        !message.contains("no such column"),
        "the store is refused while it opens, not by a SQL error deep in a query: {message}"
    );
    assert_eq!(
        before, after,
        "the refusal wrote nothing to the store it could not open"
    );
}

/// A close reads its own candidate's unit version, never another candidate's
/// result, and an unknown version is never current.
#[test]
fn a_close_reads_its_own_unit_version_after_another_candidate_runs() {
    let fixture = two_candidates();
    let repo = fixture.repo();
    for id in [&fixture.a, &fixture.b] {
        let result = run(repo, &["analysis", "run", "--candidate", id, "--json"]);
        assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
        assert_eq!(coverage_state_of(repo, id).0, "current");
    }

    let store = reviewgraph_storage::database_path(fixture.repo()).expect("resolve the store");
    let connection = rusqlite::Connection::open(&store).expect("open the store");
    assert_eq!(
        connection
            .execute(
                "UPDATE coverage_units SET module_version = module_version - 1 \
                 WHERE candidate_id = ?1 AND check_id = 'security/secret_exposure'",
                [&fixture.a],
            )
            .expect("age one candidate's unit version"),
        1
    );
    drop(connection);

    assert_eq!(coverage_state_of(repo, &fixture.b).0, "current");
    let (state, reason) = coverage_state_of(repo, &fixture.a);
    assert_eq!(state, "stale", "{reason}");
    assert!(
        reason.contains("version 4 is declared, 3 was recorded"),
        "{reason}"
    );
    for (id, expected) in [(&fixture.a, "stale"), (&fixture.b, "completed")] {
        let result = run(repo, &["candidate", "close", "--candidate", id, "--json"]);
        assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
        let row = close_module(&envelope(&result), "secrets");
        assert_eq!(row["status"], expected, "{row}");
        assert_eq!(row["repository"]["status"], "completed", "{row}");
        if expected == "stale" {
            assert!(
                row["reason"]
                    .as_str()
                    .expect("a stale module states why")
                    .ends_with(&reason),
                "{row}"
            );
        }
    }

    let connection = rusqlite::Connection::open(&store).expect("open the store");
    connection
        .execute(
            "UPDATE coverage_units SET module_version = NULL, module_invalidated_reason = NULL \
             WHERE candidate_id = ?1",
            [&fixture.a],
        )
        .expect("forget the unit's module facts");
    drop(connection);
    assert_eq!(coverage_state_of(repo, &fixture.a).0, "stale");
}

// ---------------------------------------------------------------------------
// The dependencies module: S6, D4 and D6.
// ---------------------------------------------------------------------------

use std::time::SystemTime;

use reviewgraph_core::native::dependencies::{
    CACHE_FILE, MAX_NESTING_DEPTH, day_text, utc_day_number,
};

/// A `Cargo.lock` whose resolved `openssl` is `version`.
fn cargo_lock(version: &str) -> String {
    format!(
        "# This file is automatically @generated by Cargo.\n\
         version = 3\n\
         \n\
         [[package]]\n\
         name = \"app\"\n\
         version = \"0.1.0\"\n\
         \n\
         [[package]]\n\
         name = \"openssl\"\n\
         version = \"{version}\"\n"
    )
}

/// A repository whose change moves a manifest and a lockfile that resolve a
/// vulnerable `openssl`.
fn dependencies_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    write(repo, "lib.ts", "export function value() { return 3; }\n");
    write(
        repo,
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write(repo, "Cargo.lock", &cargo_lock("0.10.55"));
    let head = commit(repo, "add a vulnerable dependency");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    Fixture {
        dir,
        candidate,
        head,
    }
}

/// Write the engine's advisory cache where the engine reads it.
fn write_cache(fixture: &Fixture) {
    let store =
        reviewgraph_storage::store_directory(fixture.repo()).expect("resolve the store directory");
    fs::create_dir_all(&store).expect("create the store directory");
    let path = store.join(CACHE_FILE);
    let fetched_at = day_text(utc_day_number(SystemTime::now()));
    fs::write(
        &path,
        format!(
            "{{\"fetched_at\": \"{fetched_at}\", \"advisories\": [\
             {{\"ecosystem\": \"cargo\", \"package\": \"openssl\", \"id\": \"RUSTSEC-2023-0071\", \
             \"severity\": \"medium\", \"published\": \"2023-11-01\", \"affected\": [\"0.10.55\"]}}]}}"
        ),
    )
    .expect("write the advisory cache");
}

#[test]
fn a_dependency_advisory_is_reported_by_the_run_and_stored_proposed() {
    let fixture = dependencies_fixture();
    write_cache(&fixture);
    let db = database(&fixture);
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    assert_eq!(stderr(&executed), "");
    let report = envelope(&executed);
    assert_eq!(report["ok"], true);
    let dependencies = modules(&report)
        .into_iter()
        .find(|(id, _)| id == "dependencies")
        .expect("the dependencies module is reported")
        .1;
    assert_eq!(dependencies["status"], "completed");
    assert_eq!(dependencies["version"], json!(3));
    let scan = &dependencies["scan"];
    assert_eq!(scan["files_read"], json!(2));
    assert_eq!(scan["config_files"], json!(2));
    assert_eq!(scan["findings"], json!(1));
    assert_eq!(scan["new_findings"], json!(1));
    let findings = dependencies["findings"]
        .as_array()
        .expect("the run lists the advisory it matched");
    assert_eq!(findings.len(), 1);
    let finding = &findings[0];
    assert_eq!(finding["rule"], "RUSTSEC-2023-0071");
    assert_eq!(finding["path"], "Cargo.lock");
    assert_eq!(finding["line_start"], json!(9));
    assert_eq!(finding["line_end"], json!(10));
    assert_eq!(finding["identifier"], "openssl@0.10.55");
    assert_eq!(finding["severity"], "medium");
    assert_eq!(finding["new"], true);

    // The finding is `proposed`, so it never skips the challenge (D2).
    assert_eq!(
        store_count(
            &db,
            "SELECT count(*) FROM findings WHERE verification_status = 'proposed'"
        ),
        "1"
    );
    let rows = store_rows(&db);
    for line in [
        "origin: native",
        "advisory: RUSTSEC-2023-0071",
        "package: openssl",
        "version: 0.10.55",
        "path: Cargo.lock",
    ] {
        assert!(rows.contains(line), "a stored row carries `{line}`");
    }
    assert_eq!(
        store_count(
            &db,
            "SELECT count(*) FROM coverage_units
              WHERE check_id = 'security/dependency_risk' AND outcome = 'failed'"
        ),
        "1",
        "the module judged the check it owns"
    );

    let human = run(
        fixture.repo(),
        &["analysis", "run", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for line in [
        "  dependencies enabled (default) version 3 status completed",
        "    reason read 1 manifest(s) and 1 lockfile(s)",
        "    finding RUSTSEC-2023-0071 Cargo.lock:9-10 openssl@0.10.55 medium/high",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }
}

/// A: the defect the independent verification found (D8). The lockfile keeps its hit while
/// the manifest moves, so the judgement goes stale and the rerun has to judge the
/// advisory its own scan re-found. Before the fix the rerun reported `completed` with "this
/// run judges nothing" and the coverage stayed stale for ever.
#[test]
fn a_rerun_after_a_manifest_change_judges_the_advisory_its_scan_re_found() {
    let fixture = dependencies_fixture();
    write_cache(&fixture);
    let db = database(&fixture);
    let first = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let dependencies = modules(&envelope(&first))
        .into_iter()
        .find(|(id, _)| id == "dependencies")
        .expect("the dependencies module is reported")
        .1;
    assert_eq!(dependencies["status"], "completed");
    assert_eq!(dependencies["scan"]["new_findings"], json!(1));

    // The manifest moves; the lockfile and its advisory hit do not.
    write(
        fixture.repo(),
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nopenssl = \"0.10.55\"\n",
    );
    let moved = commit(fixture.repo(), "move the manifest");
    let stale = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(stale.status.code(), Some(0), "{}", stderr(&stale));
    let stale = modules(&envelope(&stale))
        .into_iter()
        .find(|(id, _)| id == "dependencies")
        .expect("the dependencies module is reported")
        .1;
    assert_eq!(
        stale["status"], "stale",
        "the judgement no longer describes the pinned head"
    );

    // The rerun re-finds the hit in its own scan, so it judges it again at the new head.
    let second = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(
        second.status.code(),
        Some(0),
        "the rerun states a result instead of refusing its own judgement: {}",
        stderr(&second)
    );
    let second = envelope(&second);
    assert_eq!(second["data"]["commit"], moved);
    let dependencies = modules(&second)
        .into_iter()
        .find(|(id, _)| id == "dependencies")
        .expect("the dependencies module is reported")
        .1;
    assert_eq!(dependencies["status"], "completed");
    let reason = dependencies["reason"]
        .as_str()
        .expect("a completed run states what it did");
    assert!(
        !reason.contains("judges nothing"),
        "the rerun judges the hit it re-found: {reason}"
    );
    assert_eq!(dependencies["scan"]["findings"], json!(1));
    assert_eq!(dependencies["scan"]["new_findings"], json!(0));
    assert_eq!(
        dependencies["findings"][0]["new"],
        json!(false),
        "the hit is the finding the candidate already holds"
    );

    // One finding, not two, and the unit it judged describes the new head.
    assert_eq!(store_count(&db, "SELECT count(*) FROM findings;"), "1");
    assert_eq!(
        store_count(
            &db,
            &format!(
                "SELECT count(*) FROM coverage_units
                  WHERE check_id = 'security/dependency_risk' AND outcome = 'failed'
                    AND judged_commit = '{moved}'"
            )
        ),
        "1",
        "the rerun recorded a fresh judgement at the new head"
    );

    // The module reports completed again, because its unit describes the pinned head.
    let after = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(after.status.code(), Some(0), "{}", stderr(&after));
    let after = modules(&envelope(&after))
        .into_iter()
        .find(|(id, _)| id == "dependencies")
        .expect("the dependencies module is reported")
        .1;
    assert_eq!(
        after["status"], "completed",
        "the coverage is current again: {after}"
    );
}

#[test]
fn an_absent_advisory_cache_is_reported_stale_and_never_silently_passed() {
    let fixture = dependencies_fixture();
    let db = database(&fixture);
    let expected = reviewgraph_storage::store_directory(fixture.repo())
        .expect("resolve the store directory")
        .join(CACHE_FILE);
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(
        executed.status.code(),
        Some(0),
        "an absent cache is a stated result, not a failure: {}",
        stderr(&executed)
    );
    assert_eq!(stderr(&executed), "");
    let report = envelope(&executed);
    let dependencies = modules(&report)
        .into_iter()
        .find(|(id, _)| id == "dependencies")
        .expect("the dependencies module is reported")
        .1;
    assert_eq!(
        dependencies["status"], "stale",
        "absence is never a silent pass (S6)"
    );
    let reason = dependencies["reason"]
        .as_str()
        .expect("a stale module states why");
    assert!(reason.contains("absent"), "{reason}");
    assert!(
        reason.contains(&expected.display().to_string()),
        "the reason names the path it looked for: {reason}"
    );
    assert_eq!(dependencies["scan"]["findings"], json!(0));
    assert_eq!(dependencies["findings"].as_array().map(Vec::len), Some(0));
    assert_eq!(
        store_count(
            &db,
            "SELECT count(*) FROM coverage_units WHERE check_id = 'security/dependency_risk'"
        ),
        "0",
        "the check stays unreviewed"
    );

    let human = run(
        fixture.repo(),
        &["analysis", "run", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for line in [
        "  dependencies enabled (default) version 3 status stale",
        "    reason the advisory cache is absent",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }
}

/// E: a hostile cache must not abort the process. The reader refuses a document nested
/// past its documented limit, so the module reports `failed`, the report is printed and
/// the command exits as a runtime failure — never as the stack overflow (exit 134, no
/// report, no dependency row) the defect produced.
#[test]
fn a_deeply_nested_cache_fails_the_module_instead_of_aborting() {
    let fixture = dependencies_fixture();
    let db = database(&fixture);
    let store =
        reviewgraph_storage::store_directory(fixture.repo()).expect("resolve the store directory");
    fs::create_dir_all(&store).expect("create the store directory");
    let levels = MAX_NESTING_DEPTH;
    let fetched_at = day_text(utc_day_number(SystemTime::now()));
    fs::write(
        store.join(CACHE_FILE),
        format!(
            "{{\"fetched_at\": \"{fetched_at}\", \"advisories\": [], \"extra\": {} {}}}",
            "[".repeat(levels),
            "]".repeat(levels)
        ),
    )
    .expect("write the hostile advisory cache");

    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(
        executed.status.code(),
        Some(5),
        "a module that could not read its input is a reported runtime failure: {}",
        stderr(&executed)
    );
    let report = envelope(&executed);
    assert_eq!(
        report["ok"], true,
        "the run reports before it exits: {report}"
    );
    let dependencies = modules(&report)
        .into_iter()
        .find(|(id, _)| id == "dependencies")
        .expect("the dependencies module is reported")
        .1;
    assert_eq!(dependencies["status"], "failed");
    let reason = dependencies["reason"]
        .as_str()
        .expect("a failed module states why");
    assert!(
        reason.contains("could not be read"),
        "the reason states that the cache could not be read: {reason}"
    );
    assert!(
        reason.contains(&MAX_NESTING_DEPTH.to_string()),
        "the reason names the limit the reader enforced: {reason}"
    );
    assert_eq!(
        store_count(
            &db,
            "SELECT count(*) FROM coverage_units WHERE check_id = 'security/dependency_risk'"
        ),
        "0",
        "nothing about the change is claimed from a cache nobody could read"
    );
}

// ---------------------------------------------------------------------------
// The rules module end to end: S7's rule match in the run report.
// ---------------------------------------------------------------------------

/// One TypeScript line the `security/sql_injection` rule matches.
const INTERPOLATED_QUERY: &str = "export function find(req) { return db.query(`SELECT * FROM users WHERE id = ${req.query.id}`); }\n";

/// A repository whose change adds one TypeScript file holding that line.
fn rules_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    let base = commit(repo, "base");
    write(repo, "query.ts", INTERPOLATED_QUERY);
    let head = commit(repo, "add a query");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    Fixture {
        dir,
        candidate,
        head,
    }
}

#[test]
fn a_rule_match_is_reported_by_the_run_with_its_rule_check_path_and_lines() {
    let fixture = rules_fixture();
    let db = database(&fixture);
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    assert_eq!(stderr(&executed), "");
    let report = envelope(&executed);
    assert_eq!(report["data"]["commit"], json!(fixture.head));
    let rules = modules(&report)
        .into_iter()
        .find(|(id, _)| id == "rules")
        .expect("the rules module is reported")
        .1;
    assert_eq!(rules["status"], "completed");
    assert_eq!(rules["version"], 4);
    assert_eq!(rules["scan"]["source_files"], 1);
    assert_eq!(rules["findings"].as_array().map(Vec::len), Some(1));
    let finding = &rules["findings"][0];
    assert_eq!(finding["rule"], "rules/js/sql_injection/interpolated_query");
    assert_eq!(finding["path"], "query.ts");
    assert_eq!(finding["line_start"], 1);
    assert_eq!(finding["line_end"], 1);
    assert_eq!(finding["identifier"], "security/sql_injection");
    assert_eq!(finding["new"], true);
    assert!(
        finding["deduplication_key"]
            .as_str()
            .expect("a finding states its key")
            .starts_with("native:rules:"),
        "the key attributes the finding to this module: {finding}"
    );

    // D2: the finding is stored `proposed`, so a later reconciliation cannot erase it
    // by silence and it never skips the challenge.
    assert_eq!(
        store_count(
            &db,
            "SELECT verification_status FROM findings WHERE deduplication_key = \
             'native:rules:rules/js/sql_injection/interpolated_query:query.ts:1-1'"
        ),
        "proposed"
    );

    let human = run(
        fixture.repo(),
        &["analysis", "run", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for line in [
        "  rules enabled (default) version 4 status completed",
        "    finding rules/js/sql_injection/interpolated_query query.ts:1-1 security/sql_injection",
        "judged 7 of 7 check(s)",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }
}

/// A repository whose change keeps one documented export and adds an undocumented one.
///
/// The documentation module is opted out by D5, so the run before the opt-in records
/// nothing about it at all.
fn documented_api_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
    write(
        repo,
        "docs/api.md",
        "# API\n\nThe `value` function returns one.\n",
    );
    commit(repo, "base");
    let base = git(repo, &["rev-parse", "HEAD"]).trim().to_owned();
    write(repo, "lib.ts", "export function value() { return 3; }\n");
    write(
        repo,
        "src/render.ts",
        "export function render(node, label) { node.textContent = label; }\n",
    );
    let head = commit(repo, "add a renderer");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    Fixture {
        dir,
        candidate,
        head,
    }
}

#[test]
fn the_documentation_module_stays_off_until_enabled_and_then_judges_the_change() {
    let fixture = documented_api_fixture();
    let module_row = |value: &Value, id: &str| {
        modules(value)
            .into_iter()
            .find(|(row, _)| row == id)
            .expect("the module is reported")
            .1
    };

    // D5: nobody asked, so `analysis status` reports it disabled and a run records
    // nothing for it.
    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let status = envelope(&status);
    let documentation = module_row(&status, "documentation");
    assert_eq!(documentation["enabled"], false);
    assert_eq!(documentation["enabled_by_default"], false);
    assert_eq!(documentation["network"], false);
    assert_eq!(documentation["version"], json!(4));
    assert_eq!(documentation["status"], "skipped");

    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    let executed = envelope(&executed);
    let documentation = module_row(&executed, "documentation");
    assert_eq!(documentation["status"], "skipped");
    assert_eq!(
        documentation["findings"].as_array().map(Vec::len),
        Some(0),
        "a disabled module reports no finding"
    );

    // After the opt-in, the same change is judged against the repository's own docs.
    let enabled = run(
        fixture.repo(),
        &["analysis", "enable", "documentation", "--json"],
    );
    assert_eq!(enabled.status.code(), Some(0), "{}", stderr(&enabled));
    let enabled = envelope(&enabled);
    assert_eq!(enabled["data"]["changed"], true);
    assert_eq!(enabled["data"]["module"]["enabled"], true);

    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    let executed = envelope(&executed);
    let documentation = module_row(&executed, "documentation");
    assert_eq!(documentation["status"], "completed");
    let reason = documentation["reason"]
        .as_str()
        .expect("a completed run states what it read and associated");
    assert!(
        reason.contains("`value` declared at lib.ts:1-1 is documented at docs/api.md:3-3"),
        "the documented item is associated with its origin, instant and version: {reason}"
    );
    assert!(reason.contains("origin local"), "{reason}");
    assert!(
        reason.contains("retrieved 20") && reason.contains("version unverifiable"),
        "the association states the run's instant and the version it recorded: {reason}"
    );
    let findings = documentation["findings"]
        .as_array()
        .expect("the run lists its findings");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(
        findings[0]["rule"],
        "documentation/undocumented_external_api"
    );
    assert_eq!(findings[0]["path"], "src/render.ts");
    assert_eq!(findings[0]["identifier"], "render");
    assert_eq!(findings[0]["line_start"], json!(1));
    assert_eq!(findings[0]["new"], true);

    let human = run(
        fixture.repo(),
        &["analysis", "run", "--candidate", &fixture.candidate],
    );
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for line in [
        "  documentation enabled (not the default) version 4 status completed",
        "    finding documentation/undocumented_external_api src/render.ts:1-1",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }

    // The finding is `proposed`, so the close report shows it as unverified.
    let closed = run(
        fixture.repo(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let closed = envelope(&closed);
    let unverified = closed["data"]["findings"]["unverified"]
        .as_array()
        .expect("the unverified section");
    assert_eq!(unverified.len(), 1, "{unverified:?}");
    assert_eq!(unverified[0]["verification_status"], "proposed");
    let analysis = closed["data"]["analysis"]
        .as_array()
        .expect("the close report carries the module section")
        .iter()
        .find(|row| row["module"] == "documentation")
        .expect("the documentation module is reported")
        .clone();
    assert_eq!(analysis["status"], "completed");
}

#[test]
fn the_network_opt_in_is_recorded_reported_and_never_pretends_to_fetch() {
    let fixture = documented_api_fixture();
    let module_row = |value: &Value, id: &str| {
        modules(value)
            .into_iter()
            .find(|(row, _)| row == id)
            .expect("the module is reported")
            .1
    };

    // The opt-in belongs to the documentation module: asking for one elsewhere is refused
    // as the caller's mistake, not recorded on a module that has nowhere to send it.
    for module in ["rules", "secrets", "dependencies", "tests"] {
        let refused = run(
            fixture.repo(),
            &["analysis", "enable", module, "--network", "--json"],
        );
        assert_eq!(
            refused.status.code(),
            Some(2),
            "`{module}` has no network opt-in: {}",
            stderr(&refused)
        );
        let refused = envelope(&refused);
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["error"]["kind"], "invalid_usage");
        assert!(
            refused["error"]["message"]
                .as_str()
                .expect("a refusal states why")
                .contains("no network opt-in"),
            "{refused}"
        );
    }
    // A disabled module holds no standing decision, so an opt-in cannot be recorded by the
    // command that disables it.
    let refused = run(
        fixture.repo(),
        &[
            "analysis",
            "disable",
            "documentation",
            "--network",
            "--json",
        ],
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));

    let enabled = run(
        fixture.repo(),
        &["analysis", "enable", "documentation", "--network", "--json"],
    );
    assert_eq!(enabled.status.code(), Some(0), "{}", stderr(&enabled));
    let enabled = envelope(&enabled);
    assert_eq!(enabled["data"]["changed"], true);
    assert_eq!(enabled["data"]["module"]["network"], true);
    assert_eq!(enabled["data"]["module"]["enabled"], true);

    // `analysis status` states the decision on the documentation row, in words, and says
    // what this build does with it.
    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    assert_eq!(
        module_row(&envelope(&status), "documentation")["network"],
        true
    );
    let human = run(fixture.repo(), &["analysis", "status"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    for line in [
        "  documentation enabled (not the default) version 4 status unsupported",
        "    network opt-in on (this build ships no network client, so no request is made)",
    ] {
        assert!(text.contains(line), "`{text}` carries `{line}`");
    }

    // A run with the opt-in on is `failed`: no client ships, no request was made, nothing
    // was scanned and no retrieval is claimed anywhere.
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(
        executed.status.code(),
        Some(5),
        "a module that reports `failed` is a runtime failure: {}",
        stderr(&executed)
    );
    let executed = envelope(&executed);
    let documentation = module_row(&executed, "documentation");
    assert_eq!(documentation["status"], "failed");
    assert_eq!(documentation["network"], true);
    let reason = documentation["reason"]
        .as_str()
        .expect("a failed module states why");
    for expected in [
        "no documentation network client",
        "no request was made",
        "nothing was retrieved from the network",
    ] {
        assert!(reason.contains(expected), "`{reason}` states `{expected}`");
    }
    assert_eq!(documentation["scan"], Value::Null, "{documentation}");
    assert_eq!(documentation["findings"], json!([]), "{documentation}");

    let db = database(&fixture);
    for claim in [
        "origin local",
        "retrieved 20",
        "docs/api.md",
        "undocumented_external_api",
    ] {
        assert!(
            !store_rows(&db).contains(claim),
            "no stored row claims `{claim}`"
        );
        assert!(
            !store_carries(&db, claim),
            "no byte of the store claims `{claim}`"
        );
    }
    assert_eq!(
        store_count(
            &db,
            "SELECT count(*) FROM findings WHERE deduplication_key LIKE 'native:documentation:%';"
        ),
        "0",
        "no documentation finding was written"
    );

    // The close report states the decision on the module row too.
    let closed = run(
        fixture.repo(),
        &[
            "candidate",
            "close",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(closed.status.code(), Some(0), "{}", stderr(&closed));
    let closed = envelope(&closed);
    let analysis = closed["data"]["analysis"]
        .as_array()
        .expect("the close report carries the module section")
        .iter()
        .find(|row| row["module"] == "documentation")
        .expect("the documentation module is reported")
        .clone();
    assert_eq!(analysis["network"], true);
    assert_eq!(
        analysis["status"], "unsupported",
        "this candidate holds no judgement, because the run judged nothing: {analysis}"
    );
    assert_eq!(
        analysis["repository"]["status"], "failed",
        "the repository's own result is stated beside it, so the refusal is not hidden: {analysis}"
    );

    // `--no-network` takes the decision back, and the module runs on local sources again.
    let cleared = run(
        fixture.repo(),
        &[
            "analysis",
            "enable",
            "documentation",
            "--no-network",
            "--json",
        ],
    );
    assert_eq!(cleared.status.code(), Some(0), "{}", stderr(&cleared));
    let cleared = envelope(&cleared);
    assert_eq!(cleared["data"]["changed"], true);
    assert_eq!(cleared["data"]["module"]["network"], false);
    // The decision is part of the module's input, so the result the failed run recorded
    // under the opposite decision no longer stands, and the reason the same call reports
    // states the decision that is recorded now.
    assert_eq!(cleared["data"]["module"]["status"], "stale", "{cleared}");
    let reason = cleared["data"]["module"]["reason"]
        .as_str()
        .expect("a stale module states why")
        .to_owned();
    assert!(
        reason.contains("network opt-in is off"),
        "the reason states the opt-in is off: {reason}"
    );
    let status = run(fixture.repo(), &["analysis", "status"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    assert!(
        !stdout(&status).contains("network opt-in on"),
        "the cleared decision is stated nowhere: {}",
        stdout(&status)
    );
    assert!(
        stdout(&status).contains(&format!("    reason {reason}")),
        "the readable report states the same reason: {}",
        stdout(&status)
    );
}

#[test]
fn two_network_decisions_with_no_run_between_state_the_decision_that_stands() {
    let fixture = documented_api_fixture();
    let module_row = |value: &Value, id: &str| {
        modules(value)
            .into_iter()
            .find(|(row, _)| row == id)
            .expect("the module is reported")
            .1
    };

    // A run under the local decision records the result the two decisions supersede.
    let enabled = run(
        fixture.repo(),
        &["analysis", "enable", "documentation", "--json"],
    );
    assert_eq!(enabled.status.code(), Some(0), "{}", stderr(&enabled));
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    assert_eq!(
        module_row(&envelope(&executed), "documentation")["status"],
        "completed"
    );

    // Two decisions with no run between them: the second supersedes the first, so every
    // report of the module states the decision that stands now.
    let opted_in = run(
        fixture.repo(),
        &["analysis", "enable", "documentation", "--network", "--json"],
    );
    assert_eq!(opted_in.status.code(), Some(0), "{}", stderr(&opted_in));
    let opted_in = envelope(&opted_in);
    assert_eq!(opted_in["data"]["module"]["network"], true);
    assert_eq!(opted_in["data"]["module"]["status"], "stale");

    let opted_out = run(
        fixture.repo(),
        &[
            "analysis",
            "enable",
            "documentation",
            "--no-network",
            "--json",
        ],
    );
    assert_eq!(opted_out.status.code(), Some(0), "{}", stderr(&opted_out));
    let opted_out = envelope(&opted_out);
    assert_eq!(opted_out["data"]["changed"], true);
    assert_eq!(opted_out["data"]["module"]["network"], false);
    assert_eq!(
        opted_out["data"]["module"]["status"], "stale",
        "the second decision leaves the earlier result invalidated: {opted_out}"
    );
    let reason = opted_out["data"]["module"]["reason"]
        .as_str()
        .expect("a stale module states why")
        .to_owned();
    assert!(
        reason.contains("network opt-in is off now"),
        "the reason states the decision that stands now: {reason}"
    );
    assert!(
        !reason.contains("network opt-in is on"),
        "the superseded decision is no longer stated: {reason}"
    );

    // `analysis status` reports the decision the module holds now, in both shapes.
    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let documentation = module_row(&envelope(&status), "documentation");
    assert_eq!(documentation["network"], false);
    assert_eq!(documentation["status"], "stale");
    assert_eq!(documentation["reason"].as_str(), Some(reason.as_str()));

    let human = run(fixture.repo(), &["analysis", "status"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(
        !text.contains("network opt-in on"),
        "the superseded decision is stated nowhere: {text}"
    );
    assert!(
        text.contains(&format!("    reason {reason}")),
        "the readable report states the same reason: {text}"
    );

    // The store itself states the decision that stands, so no reader of the row is shown
    // the decision the second one replaced.
    let db = database(&fixture);
    assert_eq!(
        store_count(
            &db,
            "SELECT network FROM analysis_modules WHERE module_id = 'documentation';"
        ),
        "0"
    );
    assert_eq!(
        store_count(
            &db,
            "SELECT last_status FROM analysis_modules WHERE module_id = 'documentation';"
        ),
        "stale",
        "the flip keeps the stale-ness it found"
    );
    let stored = store_count(
        &db,
        "SELECT last_reason FROM analysis_modules WHERE module_id = 'documentation';",
    );
    assert!(
        stored.contains("network opt-in is off now"),
        "the stored reason states the decision that stands now: {stored}"
    );
    assert!(
        !stored.contains("network opt-in is on"),
        "the store holds no superseded decision: {stored}"
    );
}

#[test]
fn a_disable_that_clears_the_network_decision_states_that_it_was_cleared() {
    let fixture = documented_api_fixture();
    let module_row = |value: &Value, id: &str| {
        modules(value)
            .into_iter()
            .find(|(row, _)| row == id)
            .expect("the module is reported")
            .1
    };

    // A run under the local decision, then the opt-in: the result the disablement
    // invalidates is the one the opt-in already staled.
    let enabled = run(
        fixture.repo(),
        &["analysis", "enable", "documentation", "--json"],
    );
    assert_eq!(enabled.status.code(), Some(0), "{}", stderr(&enabled));
    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    assert_eq!(
        module_row(&envelope(&executed), "documentation")["status"],
        "completed"
    );
    let opted_in = run(
        fixture.repo(),
        &["analysis", "enable", "documentation", "--network", "--json"],
    );
    assert_eq!(opted_in.status.code(), Some(0), "{}", stderr(&opted_in));
    let opted_in = envelope(&opted_in);
    assert_eq!(opted_in["data"]["module"]["network"], true);
    assert_eq!(opted_in["data"]["module"]["status"], "stale");

    // The call that disables the module clears the decision it holds, so the result it
    // invalidates states that decision as cleared instead of stating it as on.
    let disabled = run(
        fixture.repo(),
        &["analysis", "disable", "documentation", "--json"],
    );
    assert_eq!(disabled.status.code(), Some(0), "{}", stderr(&disabled));
    let disabled = envelope(&disabled);
    assert_eq!(disabled["data"]["changed"], true);
    assert_eq!(disabled["data"]["module"]["enabled"], false);
    assert_eq!(disabled["data"]["module"]["network"], false);
    assert_eq!(disabled["data"]["module"]["status"], "skipped");

    let db = database(&fixture);
    assert_eq!(
        store_count(
            &db,
            "SELECT network FROM analysis_modules WHERE module_id = 'documentation';"
        ),
        "0",
        "the disablement clears the recorded decision"
    );
    assert_eq!(
        store_count(
            &db,
            "SELECT last_status FROM analysis_modules WHERE module_id = 'documentation';"
        ),
        "stale"
    );
    let stored = store_count(
        &db,
        "SELECT last_reason FROM analysis_modules WHERE module_id = 'documentation';",
    );
    assert!(
        stored.contains("disabled"),
        "the stored reason states the disablement: {stored}"
    );
    assert!(
        stored.contains("network opt-in") && stored.contains("was cleared"),
        "the stored reason states the decision that was cleared: {stored}"
    );
    assert!(
        !stored.contains("network opt-in is on"),
        "the store holds no decision the disablement cleared: {stored}"
    );

    // `analysis status` states the module is disabled and the decision it held is off.
    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let documentation = module_row(&envelope(&status), "documentation");
    assert_eq!(documentation["enabled"], false);
    assert_eq!(documentation["network"], false);
    assert_eq!(documentation["status"], "skipped");
    assert!(
        documentation["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("disabled"),
        "{documentation}"
    );
    let human = run(fixture.repo(), &["analysis", "status"]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(
        text.contains("status skipped"),
        "the module reports itself disabled: {text}"
    );
    assert!(
        !text.contains("network opt-in on"),
        "the cleared decision is stated nowhere: {text}"
    );

    // Re-enabling restores the module, not the decision: the module is enabled, the opt-in
    // is off, and no reason claims it is on.
    let reenabled = run(
        fixture.repo(),
        &["analysis", "enable", "documentation", "--json"],
    );
    assert_eq!(reenabled.status.code(), Some(0), "{}", stderr(&reenabled));
    let reenabled = envelope(&reenabled);
    assert_eq!(reenabled["data"]["module"]["enabled"], true);
    assert_eq!(reenabled["data"]["module"]["network"], false);
    assert_eq!(reenabled["data"]["module"]["status"], "stale");
    let reason = reenabled["data"]["module"]["reason"]
        .as_str()
        .expect("a stale module states why")
        .to_owned();
    assert!(
        !reason.contains("network opt-in is on"),
        "no reason claims the cleared decision is back on: {reason}"
    );
    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let documentation = module_row(&envelope(&status), "documentation");
    assert_eq!(documentation["network"], false);
    assert_eq!(
        documentation["reason"].as_str(),
        Some(reason.as_str()),
        "the report states the reason the store holds"
    );
}

#[test]
fn the_tests_module_is_off_until_a_person_enables_it_and_then_judges_the_change() {
    let fixture = fixture();
    let check = "correctness/regression_tests";

    // D5: a project-code question is opted out, so the module is `skipped` and records
    // nothing; its check carries no judgement at all.
    let status = run(fixture.repo(), &["analysis", "status", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let report = envelope(&status);
    let tests = modules(&report)
        .into_iter()
        .find(|(id, _)| id == "tests")
        .expect("the tests module is reported")
        .1;
    assert_eq!(tests["enabled"], json!(false));
    assert_eq!(tests["enabled_by_default"], json!(false));
    assert_eq!(tests["version"], json!(2));
    assert_eq!(tests["status"], "skipped");
    assert!(
        tests["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("disabled"),
        "{tests}"
    );

    let coverage = run(
        fixture.repo(),
        &["coverage", "--candidate", &fixture.candidate, "--json"],
    );
    assert_eq!(coverage.status.code(), Some(0), "{}", stderr(&coverage));
    let coverage = envelope(&coverage);
    assert!(
        coverage["data"]["units"]
            .as_array()
            .expect("units")
            .iter()
            .all(|unit| unit["check"] != check),
        "a disabled module judges nothing: {coverage}"
    );

    // A person asks for it, and only then does it run.
    let enabled = run(fixture.repo(), &["analysis", "enable", "tests", "--json"]);
    assert_eq!(enabled.status.code(), Some(0), "{}", stderr(&enabled));
    let enabled = envelope(&enabled);
    assert_eq!(enabled["data"]["changed"], json!(true));
    assert_eq!(enabled["data"]["module"]["status"], "unsupported");
    assert!(
        enabled["data"]["module"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("has not run"),
        "{enabled}"
    );

    let executed = run(
        fixture.repo(),
        &[
            "analysis",
            "run",
            "--candidate",
            &fixture.candidate,
            "--json",
        ],
    );
    assert_eq!(executed.status.code(), Some(0), "{}", stderr(&executed));
    let executed = envelope(&executed);
    let tests = modules(&executed)
        .into_iter()
        .find(|(id, _)| id == "tests")
        .expect("the tests module is reported")
        .1;
    assert_eq!(tests["status"], "completed");
    assert_eq!(
        tests["scan"]["files_read"],
        json!(1),
        "the one changed production file is what the module reads"
    );
    assert_eq!(
        tests["findings"].as_array().map(Vec::len),
        Some(1),
        "the change has no associated test, so one static gap is reported: {tests}"
    );
    assert_eq!(
        tests["findings"][0]["rule"],
        "tests/unassociated_production_change"
    );

    let coverage = run(
        fixture.repo(),
        &["coverage", "--candidate", &fixture.candidate, "--json"],
    );
    assert_eq!(coverage.status.code(), Some(0), "{}", stderr(&coverage));
    let coverage = envelope(&coverage);
    let unit = unit_of(&coverage, check);
    assert_eq!(unit["outcome"], "failed");
    assert_eq!(unit["state"], "current");
}
