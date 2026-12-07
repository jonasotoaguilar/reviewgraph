//! Base promotion at the store's own boundary: which advance the store accepts, what
//! it writes when it accepts one, and what it refuses without writing anything.

use std::fs;
use std::path::Path;
use std::process::Command;

use reviewgraph_storage::{Database, Error, OpenCandidate};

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

/// A repository with `main` at `base` and a `feature` branch one commit ahead.
fn repository() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/lib.ts",
        "export function value() { return 1; }\n",
    );
    let base = commit(repo, "base");
    git(repo, &["checkout", "-q", "-b", "feature"]);
    write(
        repo,
        "src/lib.ts",
        "export function value() { return 2; }\n",
    );
    commit(repo, "change value");
    (dir, base)
}

#[test]
fn a_fast_forward_promotion_moves_the_base_and_reports_the_advance() {
    let (dir, base) = repository();
    let repo = dir.path();
    let mut database = Database::open(repo).expect("open store");
    let candidate = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: "refs/heads/main",
                branch: Some("feature"),
                intent: None,
            },
        )
        .expect("open candidate");
    assert_eq!(candidate.base_commit, base);

    git(repo, &["checkout", "-q", "main"]);
    write(repo, "NOTES.md", "notes\n");
    let advanced = commit(repo, "base advances");
    git(repo, &["checkout", "-q", "feature"]);
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "merge",
            "--no-ff",
            "-m",
            "merge main",
            "main",
        ],
    );
    let head = git(repo, &["rev-parse", "HEAD"]).trim().to_owned();

    let promoted = database
        .promote_candidate(repo, &candidate.id, "main")
        .expect("promote the candidate");
    assert_eq!(promoted.advance.name(), "fast_forward");
    assert_eq!(promoted.outcome.name(), "applied");
    assert_eq!(promoted.from_base, base);
    assert_eq!(promoted.to_base, advanced);
    assert_eq!(promoted.head, head);
    assert_eq!(promoted.to_revision, "main");
    assert!(!promoted.duplicate);

    let stored = database
        .candidate(&candidate.id)
        .expect("read the candidate")
        .expect("the candidate exists");
    assert_eq!(stored.base_revision, "main");
    assert_eq!(stored.base_commit, advanced);

    // A repeat to the same commit writes nothing and says so.
    let repeated = database
        .promote_candidate(repo, &candidate.id, "main")
        .expect("repeat the promotion");
    assert_eq!(repeated.outcome.name(), "unchanged");
    assert!(repeated.duplicate);
    assert_eq!(repeated.to_base, advanced);
}

#[test]
fn an_unclassifiable_advance_is_refused_and_leaves_the_base_pinned() {
    let (dir, base) = repository();
    let repo = dir.path();
    let mut database = Database::open(repo).expect("open store");
    let candidate = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: "refs/heads/main",
                branch: Some("feature"),
                intent: None,
            },
        )
        .expect("open candidate");

    // An unrelated root commit: no ancestry with the base and no parent to merge from.
    git(repo, &["checkout", "-q", "--orphan", "divergent"]);
    git(repo, &["rm", "-q", "-rf", "."]);
    write(
        repo,
        "src/lib.ts",
        "export function value() { return 1; }\n",
    );
    let divergent = commit(repo, "an unrelated root");

    let refused = database
        .promote_candidate(repo, &candidate.id, "divergent")
        .expect_err("an unclassifiable advance is refused");
    match &refused {
        Error::BaseAdvanceUnclassified { from, to, parents } => {
            assert_eq!(from, &base);
            assert_eq!(to, &divergent);
            assert!(parents.is_empty(), "a root commit has no parents");
        }
        other => panic!("unexpected refusal: {other}"),
    }
    let message = refused.to_string();
    assert!(message.contains(&base), "{message}");
    assert!(message.contains(&divergent), "{message}");

    let stored = database
        .candidate(&candidate.id)
        .expect("read the candidate")
        .expect("the candidate exists");
    assert_eq!(stored.base_revision, "refs/heads/main");
    assert_eq!(stored.base_commit, base, "a refusal writes nothing");
}

#[test]
fn reopening_the_branch_after_a_promotion_returns_the_promoted_binding() {
    let (dir, _) = repository();
    let repo = dir.path();
    let mut database = Database::open(repo).expect("open store");
    let candidate = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: "refs/heads/main",
                branch: Some("feature"),
                intent: None,
            },
        )
        .expect("open candidate");

    git(repo, &["checkout", "-q", "main"]);
    write(repo, "NOTES.md", "notes\n");
    let advanced = commit(repo, "base advances");
    git(repo, &["checkout", "-q", "feature"]);
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "merge",
            "--no-ff",
            "-m",
            "merge main",
            "main",
        ],
    );
    let promoted = database
        .promote_candidate(repo, &candidate.id, "main")
        .expect("promote the candidate");
    assert_eq!(promoted.outcome.name(), "applied");
    assert_eq!(promoted.candidate.base_commit, advanced);

    // `candidate open` still never re-pins an existing candidate: it returns the
    // promoted binding instead of reading the base ref again.
    git(repo, &["checkout", "-q", "main"]);
    write(repo, "docs.md", "more notes\n");
    let further = commit(repo, "base advances again");
    let reopened = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: "refs/heads/main",
                branch: Some("feature"),
                intent: Some("a later statement of intent"),
            },
        )
        .expect("reopen the candidate");
    assert_eq!(reopened.id, candidate.id);
    assert_eq!(reopened.base_revision, "main");
    assert_eq!(reopened.base_commit, advanced);
    assert_ne!(reopened.base_commit, further);
    assert_eq!(reopened.intent, None);
}
