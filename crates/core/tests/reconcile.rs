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

use reviewgraph_core::reconcile::{
    commit_path, commit_path_shape, missing_symbols, plain_path, source_hash, symbol_id,
    symbol_sources,
};
use reviewgraph_core::{commit_entry, is_ancestor, objects};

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

fn rev_parse(repo: &Path, name: &str) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", name])
        .output()
        .expect("git is available");
    assert!(output.status.success(), "git rev-parse {name} failed");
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
    assert_eq!(
        commit_path(&format!("{pin}:"), pin),
        Some(""),
        "an empty path is still a path citation, refused later as naming no file"
    );
    // An abbreviation names the pin here as it does in `ref`: one rule decides both, so this
    // form used to be refused by a second comparison that demanded the full id (D20).
    assert_eq!(commit_path("0123456:src/api.ts", pin), Some("src/api.ts"));
    assert_eq!(
        commit_path("fedcba9:src/api.ts", pin),
        None,
        "another commit's abbreviation names another commit"
    );

    // `<hex>:<rest>` is a commit-path shape whatever the rest is, so a mistyped or
    // stale commit id can never fall through to opaque engine text.
    assert_eq!(
        commit_path_shape(&format!("{pin}:src/api.ts")),
        Some((pin, "src/api.ts"))
    );
    assert_eq!(commit_path_shape(&format!("{pin}:")), Some((pin, "")));
    assert_eq!(
        commit_path_shape(&format!("{}:", "b".repeat(40))),
        Some(("b".repeat(40).as_str(), ""))
    );
    // The shape is exhaustive: any colon makes it a citation, however wrong the
    // commit half is, so nothing with a colon can fall through to opaque text.
    assert_eq!(
        commit_path_shape("0123456:src/api.ts"),
        Some(("0123456", "src/api.ts"))
    );
    assert_eq!(
        commit_path_shape("abc123:src/api.ts"),
        Some(("abc123", "src/api.ts")),
        "six digits is no commit, but the shape still says it is a citation"
    );
    assert_eq!(commit_path_shape(":src/api.ts"), Some(("", "src/api.ts")));
    assert_eq!(commit_path_shape(":"), Some(("", "")));
    assert_eq!(commit_path_shape("evidence-1"), None);
    assert_eq!(commit_path_shape("src/api.ts"), None);
    // Only a hex commit half can be bound to the pin, so the others never match.
    assert_eq!(commit_path(":src/api.ts", pin), None);
    assert_eq!(commit_path(":", pin), None);
    assert_eq!(commit_path("abc123:src/api.ts", pin), None);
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

    let api = commit_entry(repo, &pin, "src/api.ts")
        .expect("read the pinned tree")
        .expect("the pin carries the path");
    assert_eq!(api.mode, "100644");
    assert!(api.is_regular_file());
    assert_eq!(api.path, "src/api.ts");
    assert_eq!(
        commit_entry(repo, &pin, "src/added-later.ts").expect("read the pinned tree"),
        None
    );
    assert_eq!(
        commit_entry(repo, &pin, "missing/nonexistent.ts").expect("read the pinned tree"),
        None
    );
    assert_eq!(
        commit_entry(repo, &pin, "").expect("no path is no entry"),
        None
    );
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
        objects(repo, "deadbee").expect("list the object prefix"),
        Vec::<String>::new(),
        "a ref named like a hex prefix is not an object prefix"
    );

    // The pin's own abbreviation names exactly the pin, in either case.
    let abbreviated = pin[..7].to_owned();
    assert_eq!(
        objects(repo, &abbreviated).expect("list the object prefix"),
        vec![pin.clone()]
    );
    assert_eq!(
        objects(repo, &abbreviated.to_uppercase()).expect("list the object prefix"),
        vec![pin.clone()],
        "hex digits are case-insensitive"
    );
    assert_eq!(
        objects(repo, &pin).expect("list the object prefix"),
        vec![pin.clone()]
    );

    // Every object kind counts, so an abridgement names whatever it matches: a ref
    // named like a prefix names nothing, while a blob's own id names the blob.
    let blob = rev_parse(repo, "HEAD:src/api.ts");
    assert_eq!(
        objects(repo, &blob).expect("list the object prefix"),
        vec![blob],
        "a blob is an object this prefix names"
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
        objects(repo, &later[..7]).expect("list the object prefix"),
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

/// A repository whose pinned commit defines `src/api.ts#target` and a second file
/// that defines a symbol twice (a module and a function of the same name).
fn spanning_repository() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/api.ts",
        "export function target() { return 1; }\nexport function other() { return 2; }\n",
    );
    write(
        repo,
        "src/loose.ts",
        "export function loose() { return 3; }\n",
    );
    let pin = commit(repo, "pin");
    (dir, pin)
}

#[test]
fn a_symbol_source_is_the_span_its_commit_defines() {
    let (dir, pin) = spanning_repository();
    let repo = dir.path();
    let sources = symbol_sources(repo, &pin).expect("read the pinned symbols");

    assert_eq!(
        sources.get(&symbol_id("src/api.ts", "target")),
        Some(&"export function target() { return 1; }".to_owned()),
        "a symbol's source is its own span, not the file around it"
    );
    // A scope the file only carries as its module falls back to the file text.
    assert_eq!(
        sources.get(&symbol_id("src/api.ts", "api")),
        Some(
            &"export function target() { return 1; }\nexport function other() { return 2; }\n"
                .to_owned()
        )
    );
    assert_eq!(
        sources.get(&symbol_id("src/loose.ts", "loose")),
        Some(&"export function loose() { return 3; }".to_owned()),
        "the code definition wins over the module of the same name"
    );
    assert!(
        !sources.contains_key(&symbol_id("src/api.ts", "ghost")),
        "a symbol the commit does not define has no source"
    );
}

#[test]
fn a_source_hash_is_the_object_hash_git_reports() {
    let (dir, pin) = spanning_repository();
    let repo = dir.path();
    let text = "export function target() { return 1; }";
    let hashed = source_hash(repo, text).expect("hash the span");
    let expected = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["hash-object", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(text.as_bytes())?;
            child.wait_with_output()
        })
        .expect("run git hash-object");
    assert_eq!(
        hashed.trim(),
        String::from_utf8(expected.stdout)
            .expect("hash is UTF-8")
            .trim()
    );
    assert_eq!(hashed.trim().len(), 40, "the repository hashes in SHA-1");
    assert_ne!(
        source_hash(repo, "export function target() { return 2; }").expect("hash"),
        hashed
    );
    let _ = pin;
}

#[test]
fn an_ancestor_check_answers_by_reachability() {
    let (dir, pin) = spanning_repository();
    let repo = dir.path();
    write(
        repo,
        "src/api.ts",
        "export function target() { return 9; }\n",
    );
    let later = commit(repo, "later");
    // A sibling line of history: neither commit reaches the other.
    git(repo, &["checkout", "-q", "-b", "side", &pin]);
    write(
        repo,
        "src/side.ts",
        "export function side() { return 1; }\n",
    );
    let sibling = commit(repo, "sibling");

    assert!(
        is_ancestor(repo, &pin, &pin).expect("same commit"),
        "a commit reaches itself"
    );
    assert!(is_ancestor(repo, &pin, &later).expect("earlier reaches later"));
    assert!(!is_ancestor(repo, &later, &pin).expect("later does not reach earlier"));
    assert!(
        !is_ancestor(repo, &sibling, &pin).expect("sibling does not reach the pin"),
        "a commit off the pin's history never reaches it"
    );
}

#[test]
fn only_a_regular_file_is_a_citable_entry() {
    // A cited path has to be a regular file at the pin: a directory is a tree, a
    // submodule is a commit and a symlink is a link target, and none of them is the
    // file a citation names.
    let (dir, _) = spanning_repository();
    let repo = dir.path();
    write(repo, "src/odd.ts/inner.ts", "export const inner = 1;\n");
    std::os::unix::fs::symlink("api.ts", repo.join("src/link.ts")).expect("create a symlink");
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
            "entries",
        ],
    );
    let pin = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git is available");
    let pin = String::from_utf8(pin.stdout)
        .expect("sha is UTF-8")
        .trim()
        .to_owned();
    git(
        repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{pin},src/sub"),
        ],
    );
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "gitlink",
        ],
    );
    let head = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git is available");
    let head = String::from_utf8(head.stdout)
        .expect("sha is UTF-8")
        .trim()
        .to_owned();

    let modes = [
        ("src/api.ts", Some(("100644", true))),
        ("src/odd.ts", Some(("040000", false))),
        ("src/link.ts", Some(("120000", false))),
        ("src/sub", Some(("160000", false))),
        ("src", Some(("040000", false))),
        ("src/ghost.ts", None),
    ];
    for (path, expected) in modes {
        let entry = commit_entry(repo, &head, path).expect("read the pinned tree");
        match expected {
            Some((mode, regular)) => {
                let entry = entry.unwrap_or_else(|| panic!("`{path}` is in the tree"));
                assert_eq!(entry.mode, mode, "`{path}` has the mode Git reports");
                assert_eq!(entry.is_regular_file(), regular, "`{path}`");
                assert_eq!(entry.path, path);
            }
            None => assert_eq!(entry, None, "`{path}` is not in the tree"),
        }
    }
}
