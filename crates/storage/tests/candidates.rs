//! Candidate identity and store location against real Git repositories.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use reviewgraph_storage::{Database, Error, OpenCandidate, SCHEMA_VERSION};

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
    fs::write(repo.join(path), contents).expect("write fixture file");
}

fn init(repo: &Path) {
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "lib.ts", "export function value() { return 1; }\n");
}

/// A repository on `main` with a `feature` branch one commit ahead of the base.
struct Fixture {
    dir: tempfile::TempDir,
    base: String,
    head: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    init(repo);
    let base = commit(repo, "base");
    git(repo, &["branch", "feature"]);
    write(repo, "lib.ts", "export function value() { return 2; }\n");
    let head = commit(repo, "base advances");
    Fixture { dir, base, head }
}

#[test]
fn two_branches_open_distinct_candidates_with_their_own_base() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    git(repo, &["branch", "side"]);
    let mut database = Database::open(repo).expect("open store");

    let pinned = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &fixture.base,
                branch: Some("feature"),
                intent: None,
            },
        )
        .expect("open candidate on feature");
    let current = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: "refs/heads/main",
                branch: Some("side"),
                intent: Some("check the side branch"),
            },
        )
        .expect("open candidate on side");

    assert_ne!(pinned.id, current.id);
    assert_eq!(pinned.branch_ref, "refs/heads/feature");
    assert_eq!(current.branch_ref, "refs/heads/side");
    assert_eq!(pinned.base_revision, fixture.base);
    assert_eq!(pinned.base_commit, fixture.base);
    assert_eq!(current.base_revision, "refs/heads/main");
    assert_eq!(current.base_commit, fixture.head);
    assert_ne!(pinned.base_commit, current.base_commit);
    assert_eq!(pinned.head_commit, fixture.base);
    assert_eq!(current.head_commit, fixture.head);
    assert_eq!(pinned.state, "open");
    assert_eq!(pinned.generation, 1);
    assert_eq!(pinned.intent, None);
    assert_eq!(current.intent.as_deref(), Some("check the side branch"));
    assert_eq!(database.candidates().expect("list candidates").len(), 2);
}

#[test]
fn reopening_a_branch_returns_the_stored_candidate() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");

    let opened = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &fixture.base,
                branch: Some("feature"),
                intent: None,
            },
        )
        .expect("open candidate");
    let reopened = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: "refs/heads/main",
                branch: Some("refs/heads/feature"),
                intent: Some("a later statement of intent"),
            },
        )
        .expect("reopen candidate");

    assert_eq!(opened, reopened);
    assert_eq!(opened.base_commit, fixture.base);
    assert_eq!(reopened.intent, None);
    assert_eq!(database.candidates().expect("list candidates").len(), 1);
}

#[test]
fn advancing_the_base_ref_leaves_a_stored_candidate_pinned() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    init(repo);
    let base = commit(repo, "base");
    git(repo, &["branch", "feature"]);

    let mut database = Database::open(repo).expect("open store");
    let opened = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: "refs/heads/main",
                branch: Some("feature"),
                intent: None,
            },
        )
        .expect("open candidate");
    assert_eq!(opened.base_commit, base);

    write(repo, "lib.ts", "export function value() { return 3; }\n");
    let advanced = commit(repo, "base advances");
    assert_ne!(advanced, base);

    drop(database);
    let mut database = Database::open(repo).expect("reopen store");
    let stored = database.candidates().expect("list candidates");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].base_commit, base);
    assert_eq!(stored[0].head_commit, base);

    let reopened = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: "refs/heads/main",
                branch: Some("feature"),
                intent: None,
            },
        )
        .expect("reopen candidate");
    assert_eq!(reopened, opened);
    assert_eq!(
        reopened.base_commit, base,
        "the advanced base ref does not repin the candidate"
    );
}

#[test]
fn stored_candidates_survive_a_reopened_database() {
    let fixture = fixture();
    let repo = fixture.dir.path();

    let opened = {
        let mut database = Database::open(repo).expect("open store");
        database
            .open_candidate(
                repo,
                &OpenCandidate {
                    base: &fixture.base,
                    branch: None,
                    intent: None,
                },
            )
            .expect("open candidate on the checked-out branch")
    };
    assert_eq!(opened.branch_ref, "refs/heads/main");

    let database = Database::open(repo).expect("reopen store");
    assert_eq!(
        database.candidates().expect("list candidates"),
        vec![opened.clone()]
    );
    assert_eq!(
        database.candidate(&opened.id).expect("read one candidate"),
        Some(opened)
    );
    assert_eq!(database.candidate("missing").expect("read unknown"), None);
}

#[test]
fn linked_worktrees_share_the_store_and_a_separate_clone_does_not() {
    let dir = tempfile::tempdir().expect("create scratch directory");
    let origin = dir.path().join("origin");
    fs::create_dir(&origin).expect("create origin directory");
    init(&origin);
    commit(&origin, "base");
    git(
        &origin,
        &["worktree", "add", "-q", "../linked", "-b", "linked"],
    );
    let linked = dir.path().join("linked");

    let origin_store = Database::open(&origin).expect("open origin store");
    let linked_store = Database::open(&linked).expect("open linked store");
    assert_eq!(origin_store.path(), linked_store.path());
    assert_eq!(
        origin_store.repository().common_dir(),
        linked_store.repository().common_dir()
    );

    let mut linked_store = linked_store;
    let candidate = linked_store
        .open_candidate(
            &linked,
            &OpenCandidate {
                base: "refs/heads/main",
                branch: None,
                intent: None,
            },
        )
        .expect("open candidate from the linked worktree");
    assert_eq!(candidate.branch_ref, "refs/heads/linked");
    assert_eq!(
        origin_store.candidates().expect("list candidates"),
        vec![candidate]
    );

    let clone = dir.path().join("clone");
    git(
        dir.path(),
        &["clone", "-q", "origin", clone.to_str().expect("utf-8 path")],
    );
    let clone_store = Database::open(&clone).expect("open cloned store");
    assert_ne!(clone_store.path(), origin_store.path());
    assert!(
        clone_store
            .candidates()
            .expect("list candidates")
            .is_empty(),
        "a separate clone keeps its own store"
    );
}

#[test]
fn the_migration_runs_twice_and_records_the_schema_version() {
    let fixture = fixture();
    let repo = fixture.dir.path();

    let path = {
        let mut database = Database::open(repo).expect("open store");
        database
            .open_candidate(
                repo,
                &OpenCandidate {
                    base: &fixture.base,
                    branch: Some("feature"),
                    intent: None,
                },
            )
            .expect("open candidate");
        database.path().to_path_buf()
    };

    let database = Database::open(repo).expect("second open applies no migration");
    assert_eq!(database.path(), path);
    assert_eq!(database.candidates().expect("list candidates").len(), 1);

    let connection = rusqlite::Connection::open(&path).expect("open the database directly");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the schema version");
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    assert_eq!(SCHEMA_VERSION, 20);
}

#[test]
fn the_store_directory_and_database_are_owner_only() {
    let fixture = fixture();
    let database = Database::open(fixture.dir.path()).expect("open store");

    let directory = database.path().parent().expect("the database has a parent");
    assert_eq!(directory.file_name().unwrap(), "reviewgraph");
    let directory_mode = fs::metadata(directory)
        .expect("read the store directory")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(directory_mode, 0o700);
    let file_mode = fs::metadata(database.path())
        .expect("read the database file")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600);
}

#[test]
fn refs_record_the_full_symbolic_name_and_last_seen_commit() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).expect("open store");
    let candidate = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: &fixture.base,
                branch: Some("feature"),
                intent: None,
            },
        )
        .expect("open candidate");

    let connection =
        rusqlite::Connection::open(database.path()).expect("open the database directly");
    let (name, last_seen): (String, String) = connection
        .query_row("SELECT name, last_seen_commit FROM refs", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .expect("read the recorded ref");
    assert_eq!(name, "refs/heads/feature");
    assert_eq!(last_seen, candidate.head_commit);

    let (common_dir, repositories): (String, i64) = connection
        .query_row(
            "SELECT common_dir, (SELECT count(*) FROM repositories) FROM repositories",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read the repository row");
    assert_eq!(
        common_dir,
        database.repository().common_dir().to_str().unwrap()
    );
    assert_eq!(repositories, 1);
}

#[test]
fn closing_a_candidate_keeps_history_and_forces_a_new_one() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let mut database = Database::open(repo).unwrap();
    let opened = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: "main",
                branch: None,
                intent: Some("audit the read path"),
            },
        )
        .unwrap();

    let closed = database
        .close_candidate(&opened.id, Some("shipped"))
        .unwrap();
    assert_eq!(closed.state, "closed");
    assert_eq!(closed.closed_reason.as_deref(), Some("shipped"));
    assert_eq!(closed.base_commit, opened.base_commit);

    match database.close_candidate(&opened.id, Some("again")) {
        Err(Error::CandidateAlreadyClosed { id }) => assert_eq!(id, opened.id),
        other => panic!("expected an already-closed rejection, got {other:?}"),
    }
    assert_eq!(
        database
            .candidate(&opened.id)
            .unwrap()
            .unwrap()
            .closed_reason,
        Some("shipped".to_owned())
    );

    let reopened = database
        .open_candidate(
            repo,
            &OpenCandidate {
                base: "main",
                branch: None,
                intent: None,
            },
        )
        .unwrap();
    assert_ne!(reopened.id, opened.id);
    assert_eq!(reopened.state, "open");
    assert_eq!(database.candidates().unwrap().len(), 2);
}

#[test]
fn schema_reaches_the_current_version_and_reapplies_nothing() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let first = Database::open(repo).unwrap();
    let path = first.path().to_path_buf();
    drop(first);

    let connection = rusqlite::Connection::open(&path).unwrap();
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    assert_eq!(version, 20);
    let columns: Vec<String> = connection
        .prepare("SELECT name FROM pragma_table_info('candidates')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(columns.contains(&"closed_reason".to_owned()));
    assert!(columns.contains(&"closed_at".to_owned()));

    let revision_columns: Vec<String> = connection
        .prepare("SELECT name FROM pragma_table_info('graph_revisions')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        revision_columns.contains(&"created_at".to_owned()),
        "a stored revision records when it was written: {revision_columns:?}"
    );

    let daemon_columns: Vec<String> = connection
        .prepare("SELECT name FROM pragma_table_info('daemon')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        daemon_columns.contains(&"last_failure_reason".to_owned()),
        "the daemon record keeps why a reconciliation failed: {daemon_columns:?}"
    );

    drop(connection);
    Database::open(repo).unwrap();
}

/// A candidate lookup that is only deciding whether to refuse reads the store read-only: it
/// answers from a store in the mode the store is in and never writes the database file.
///
/// SQLite creates the `-shm` index (and an empty `-wal`) beside a write-ahead-log store even for
/// a read-only handle when the directory is writable, which is why this asserts the database
/// file and its journal mode rather than the directory: the file is what a refusal owes.
#[test]
fn a_candidate_lookup_reads_the_store_without_changing_it() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let candidate = {
        let mut database = Database::open(repo).expect("open store");
        database
            .open_candidate(
                repo,
                &OpenCandidate {
                    base: &fixture.base,
                    branch: None,
                    intent: None,
                },
            )
            .expect("open candidate")
            .id
    };
    let path = reviewgraph_storage::database_path(repo).expect("resolve the store");
    let before = fs::read(&path).expect("read the store");

    assert_eq!(
        reviewgraph_storage::candidate_exists(repo, &candidate).expect("read-only lookup"),
        Some(true),
        "a store in write-ahead-log mode answers from a read-only handle"
    );
    assert_eq!(
        reviewgraph_storage::candidate_exists(repo, "no-such-candidate").expect("read-only lookup"),
        Some(false)
    );
    assert!(
        fs::read(&path).expect("read the store") == before,
        "the read-only lookup changed the store's bytes"
    );
    let connection =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("reopen the store read-only");
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("read the journal mode");
    assert_eq!(
        mode.to_ascii_lowercase(),
        "wal",
        "the lookup left the journal mode as it found it"
    );

    // A repository with no store answers before any file is touched.
    let empty = tempfile::tempdir().expect("create fixture directory");
    init(empty.path());
    commit(empty.path(), "base");
    assert_eq!(
        reviewgraph_storage::candidate_exists(empty.path(), "anything").expect("read-only lookup"),
        Some(false)
    );
    assert!(
        !empty.path().join(".git/reviewgraph").exists(),
        "the lookup created a store"
    );
}

/// Every file in the store's directory, by name, without opening anything.
fn store_files(store: &Path) -> Vec<String> {
    let directory = store.parent().expect("the store has a directory");
    let mut names: Vec<String> = fs::read_dir(directory)
        .expect("read the store directory")
        .map(|entry| {
            entry
                .expect("a directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// Leave a WAL store as a clean close does — every page checkpointed, no sidecar — and report the
/// bytes the main file holds then.
fn clean_wal_store(store: &Path) -> Vec<u8> {
    {
        let connection = rusqlite::Connection::open(store).expect("open the store");
        connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("checkpoint the store");
    }
    fs::read(store).expect("read the store")
}

/// The one file a clean store is: the database itself.
fn one_file(store: &Path) -> Vec<String> {
    vec![
        store
            .file_name()
            .expect("the store has a name")
            .to_string_lossy()
            .into_owned(),
    ]
}

/// Rule: the candidate lookup leaves a clean WAL store as one file, for either answer.
///
/// A clean close of a WAL store leaves the single database file. A read-only connection
/// materialises `-wal` and `-shm` beside that store when they are absent, so a lookup that answers
/// "this candidate exists" and one that answers "it does not" both used to leave three files where
/// the store was one.
#[test]
fn a_candidate_lookup_leaves_a_clean_wal_store_as_one_file() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let candidate = {
        let mut database = Database::open(repo).expect("open store");
        database
            .open_candidate(
                repo,
                &OpenCandidate {
                    base: &fixture.base,
                    branch: None,
                    intent: None,
                },
            )
            .expect("open candidate")
            .id
    };
    let store = reviewgraph_storage::database_path(repo).expect("resolve the store");
    let before = clean_wal_store(&store);
    assert_eq!(
        store_files(&store),
        one_file(&store),
        "the fixture starts clean"
    );

    assert_eq!(
        reviewgraph_storage::candidate_exists(repo, &candidate).expect("lookup"),
        Some(true),
        "the ordinary successful read"
    );
    assert_eq!(
        store_files(&store),
        one_file(&store),
        "a successful lookup left a sidecar behind"
    );
    assert_eq!(
        fs::read(&store).expect("read the store"),
        before,
        "a successful lookup changed the store's bytes"
    );

    assert_eq!(
        reviewgraph_storage::candidate_exists(repo, "no-such-candidate").expect("lookup"),
        Some(false),
        "the refusal"
    );
    assert_eq!(
        store_files(&store),
        one_file(&store),
        "a refused lookup left a sidecar behind"
    );
    assert_eq!(
        fs::read(&store).expect("read the store"),
        before,
        "a refused lookup changed the store's bytes"
    );
}

/// Rule: the candidate lookup leaves a live WAL's frames and sidecars exactly as it found them.
///
/// This store is not the clean one: `-wal` holds committed frames that were never checkpointed, so
/// the candidate row is only readable through the log, and its `-shm` is present. Reading it must
/// neither checkpoint, nor truncate, nor delete, nor append.
#[test]
fn a_candidate_lookup_keeps_a_live_wal_and_its_sidecars() {
    let fixture = fixture();
    let repo = fixture.dir.path();
    let candidate = {
        let mut database = Database::open(repo).expect("open store");
        database
            .open_candidate(
                repo,
                &OpenCandidate {
                    base: &fixture.base,
                    branch: None,
                    intent: None,
                },
            )
            .expect("open candidate")
            .id
    };
    let store = reviewgraph_storage::database_path(repo).expect("resolve the store");
    let live = rusqlite::Connection::open(&store).expect("open the store");
    live.execute_batch("PRAGMA wal_autocheckpoint=0;")
        .expect("keep committed frames in the WAL");
    live.execute(
        "UPDATE candidates SET intent = 'a live write' WHERE id = ?1",
        [&candidate],
    )
    .expect("write to the WAL");
    let wal = PathBuf::from(format!("{}-wal", store.display()));
    let shm = PathBuf::from(format!("{}-shm", store.display()));
    let main_before = fs::read(&store).expect("read the store");
    let wal_before = fs::read(&wal).expect("read the log");
    assert!(
        wal_before.len() > 32 && shm.is_file(),
        "the fixture holds a live write-ahead log"
    );
    let files = store_files(&store);

    assert_eq!(
        reviewgraph_storage::candidate_exists(repo, &candidate).expect("lookup"),
        Some(true),
        "the live log is how the candidate row is readable"
    );
    assert_eq!(
        store_files(&store),
        files,
        "the lookup changed the file set"
    );
    assert_eq!(
        fs::read(&store).expect("read the store"),
        main_before,
        "the lookup changed the store's bytes"
    );
    assert_eq!(
        fs::read(&wal).expect("read the log"),
        wal_before,
        "the lookup checkpointed, truncated or appended to the log"
    );
    assert!(shm.is_file(), "the lookup removed the WAL index");
    drop(live);
}
