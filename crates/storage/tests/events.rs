//! Durable hook events stored for one repository.

use std::path::Path;
use std::process::Command;

use reviewgraph_storage::Database;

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

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create fixture directory");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    dir
}

#[test]
fn records_one_event_per_kind_and_reference_and_detects_a_repeat() {
    let dir = fixture();
    let repo = dir.path();
    let mut database = Database::open(repo).expect("open store");
    let first_commit = "1".repeat(40);
    let second_commit = "2".repeat(40);

    let first = database
        .record_event("post-commit", &first_commit)
        .expect("record the first event");
    assert_eq!(first.event.kind, "post-commit");
    assert_eq!(first.event.reference, first_commit);
    assert!(
        !first.event.recorded_at.is_empty(),
        "a recorded event says when it was recorded"
    );
    assert!(!first.duplicate, "the first observation is a new event");

    let repeat = database
        .record_event("post-commit", &first_commit)
        .expect("record the same event again");
    assert!(repeat.duplicate, "an identical event is already recorded");
    assert_eq!(
        repeat.event.id, first.event.id,
        "a repeat reports the stored row instead of writing a second one"
    );

    let other = database
        .record_event("post-commit", &second_commit)
        .expect("record another commit");
    assert!(!other.duplicate);
    assert_ne!(other.event.id, first.event.id);

    let connection = rusqlite::Connection::open(database.path()).expect("open the store directly");
    let columns: Vec<String> = connection
        .prepare("SELECT name FROM pragma_table_info('events')")
        .expect("read the event table columns")
        .query_map([], |row| row.get(0))
        .expect("query the event table columns")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the event table columns");
    assert_eq!(
        columns,
        vec![
            "id".to_owned(),
            "repository_id".to_owned(),
            "kind".to_owned(),
            "reference".to_owned(),
            "recorded_at".to_owned(),
            "present".to_owned(),
        ],
        "an event records the repository, its kind, what it concerns, when and whether it is still present"
    );

    let rows: Vec<(String, String)> = connection
        .prepare("SELECT kind, reference FROM events ORDER BY id")
        .expect("read the events")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query the events")
        .collect::<rusqlite::Result<_>>()
        .expect("collect the events");
    assert_eq!(
        rows,
        vec![
            ("post-commit".to_owned(), first_commit),
            ("post-commit".to_owned(), second_commit),
        ],
        "one row per distinct event, never one per invocation"
    );
}
