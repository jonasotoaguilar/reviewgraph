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
        assert_eq!(row["version"], json!(1), "{id}");
        let reason = row["reason"].as_str().expect("a status states why");
        if enabled_by_default {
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
        "  secrets enabled (default) version 1 status unsupported",
        "    reason no analyzer for module `secrets` yet",
        "  documentation disabled (default) version 1 status skipped",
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
    let status = envelope(&status);
    let secrets = modules(&status)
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
        "  secrets disabled (not the default) version 1 status skipped",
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
        assert_eq!(row["version"], json!(1), "{module}");
        assert!(
            row["reason"].as_str().is_some(),
            "`{module}` states why it is not completed: {row}"
        );
        assert!(
            !matches!(row["status"].as_str(), Some("completed")),
            "`{module}` has no analyzer, so it cannot report a completed run"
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
        text.contains("reason no analyzer for module `secrets` yet"),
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

    // A store that outlived its build records the version it judged under.
    let connection =
        rusqlite::Connection::open(database(&fixture)).expect("open the store directly");
    connection
        .execute_batch(
            "UPDATE analysis_modules SET version = version + 1 WHERE module_id = 'secrets';",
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
    assert!(reason.contains('1') && reason.contains('2'), "{reason}");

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
