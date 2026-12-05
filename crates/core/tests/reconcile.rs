//! FR-27's evidence grammar and the symbol reading it shares with the selection.
//!
//! These are the engine-side facts a reconciliation is checked against: an
//! evidence path exists at the pinned commit, a hex evidence id names an object
//! prefix instead of a ref, and a symbol scope is one the pinned commit defines.
//! Every fixture is a real Git repository, so the checks run against committed
//! objects rather than a stub.

use std::fs;
use std::path::Path;
use std::process::Command;

use reviewgraph_core::reconcile::{commit_path, missing_symbols, plain_path, symbol_id};
use reviewgraph_core::{commit_has_path, commit_objects};

fn git(repo: &Path, args: &[&str]) {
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
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git is available");
    String::from_utf8(output.stdout)
        .expect("git stdout is UTF-8")
        .trim()
        .to_owned()
}

fn write(repo: &Path, path: &str, contents: &str) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    fs::write(path, contents).expect("write fixture file");
}

/// A repository whose pinned commit defines `src/api.ts#target`.
fn repository() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/api.ts",
        "export function target() { return 1; }\n",
    );
    let pin = commit(repo, "pin");
    (dir, pin)
}

#[test]
fn a_path_evidence_names_a_plain_repository_relative_path() {
    let pin = "0123456789abcdef0123456789abcdef01234567";

    // The path form is the pinned commit, a colon, and the path it cites.
    assert_eq!(
        commit_path(&format!("{pin}:src/api.ts"), pin),
        Some("src/api.ts")
    );
    assert_eq!(commit_path(pin, pin), None);
    assert_eq!(commit_path(&format!("{pin}:"), pin), None);
    assert_eq!(commit_path("0123456:src/api.ts", pin), None);
    // Another commit's full id is not this pin, so its path binds nothing here.
    let other = "89abcdef0123456789abcdef0123456789abcdef";
    assert_eq!(commit_path(&format!("{other}:src/api.ts"), pin), None);

    // A plain path stays inside the repository at every segment.
    for plain in ["src/api.ts", "src/deep/nested/file.ts", "a"] {
        assert!(plain_path(plain), "`{plain}` is a plain path");
    }
    for escaped in [
        "",
        "/etc/passwd",
        "../secret.ts",
        "src/../secret.ts",
        "src/./api.ts",
        "src//api.ts",
        "-src/api.ts",
        "src/api.ts/",
    ] {
        assert!(!plain_path(escaped), "`{escaped}` is not a plain path");
    }
}

#[test]
fn a_path_evidence_must_exist_at_the_pinned_commit() {
    let (dir, pin) = repository();
    let repo = dir.path();
    // A file that only exists after the pin is not evidence for the pin.
    write(repo, "src/added-later.ts", "export const later = 1;\n");
    let _later = commit(repo, "later");

    assert!(commit_has_path(repo, &pin, "src/api.ts").expect("read the pinned tree"));
    assert!(!commit_has_path(repo, &pin, "src/added-later.ts").expect("read the pinned tree"));
    assert!(!commit_has_path(repo, &pin, "missing/nonexistent.ts").expect("read the pinned tree"));
    // The worktree has the file, but the pin is what evidence cites.
    assert!(repo.join("src/added-later.ts").exists());
}

#[test]
fn a_hex_evidence_id_names_an_object_prefix_and_never_a_ref() {
    let (dir, pin) = repository();
    let repo = dir.path();
    // A branch and a tag whose names are hex digits below the pin: resolving the
    // id as a revision would accept them, resolving it as an object prefix does
    // not, because a ref is not an object id.
    git(repo, &["branch", "deadbee", &pin]);
    git(repo, &["tag", "deadbee", &pin]);
    assert_eq!(
        commit_objects(repo, "deadbee").expect("list the object prefix"),
        Vec::<String>::new(),
        "a ref named like a hex prefix is not an object prefix"
    );

    // The pin's own abbreviation names exactly the pin, in either case.
    let abbreviated = pin[..7].to_owned();
    assert_eq!(
        commit_objects(repo, &abbreviated).expect("list the object prefix"),
        vec![pin.clone()]
    );
    assert_eq!(
        commit_objects(repo, &abbreviated.to_uppercase()).expect("list the object prefix"),
        vec![pin.clone()],
        "hex digits are case-insensitive"
    );
    assert_eq!(
        commit_objects(repo, &pin).expect("list the object prefix"),
        vec![pin.clone()]
    );

    // A prefix of another commit names that commit, not the pin.
    write(
        repo,
        "src/api.ts",
        "export function target() { return 2; }\n",
    );
    let later = commit(repo, "later");
    assert_ne!(later, pin);
    assert_eq!(
        commit_objects(repo, &later[..7]).expect("list the object prefix"),
        vec![later]
    );
}

#[test]
fn a_symbol_scope_is_missing_when_the_pinned_commit_does_not_define_it() {
    let (dir, pin) = repository();
    let repo = dir.path();

    assert!(
        missing_symbols(repo, &pin, &[symbol_id("src/api.ts", "target")])
            .expect("read the pinned sources")
            .is_empty(),
        "the pin defines the symbol"
    );

    for planted in [
        // A name the file never defines.
        symbol_id("src/api.ts", "ghost"),
        // A file the pin does not have.
        symbol_id("src/ghost.ts", "target"),
        // The right name at the wrong path.
        symbol_id("src/other.ts", "target"),
    ] {
        let missing = missing_symbols(repo, &pin, std::slice::from_ref(&planted))
            .expect("read the pinned sources");
        assert_eq!(missing, vec![planted], "the pin does not define it");
    }
}
