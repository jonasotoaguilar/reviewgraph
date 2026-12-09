//! The annotation store's own guarantees: the tables the mapper submission writes, and the two
//! constraints that make a mapper annotation unable to impersonate what the engine established.
//!
//! The schema is the third refusal layer. The contract refuses a document, the writer takes the
//! provenance from its own constant, and the columns themselves admit no other value — so a bug
//! in the first two layers still cannot store an exact edge or a `native` annotation.

use std::fs;
use std::path::Path;
use std::process::Command;

use reviewgraph_storage::{Database, Error, SCHEMA_VERSION};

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

fn write(repo: &Path, path: &str, contents: &str) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    fs::write(path, contents).expect("write fixture file");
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

fn repository() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/query.ts",
        "export function load(id: string) { return id; }\n",
    );
    let head = commit(repo, "base");
    (dir, head)
}

fn table_names(connection: &rusqlite::Connection) -> Vec<String> {
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .expect("read the schema");
    statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query the table names")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect the table names")
}

/// The store reaches the current version, and the five annotation tables are part of it.
#[test]
fn the_store_reaches_the_annotation_schema() {
    let (dir, _) = repository();
    let path = {
        let database = Database::open(dir.path()).expect("open the store");
        database.path().to_path_buf()
    };
    assert_eq!(SCHEMA_VERSION, 20);
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the schema version");
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    let names = table_names(&connection);
    for table in [
        "annotations",
        "annotation_nodes",
        "annotation_edges",
        "annotation_checks",
        "annotation_evidence",
        "annotation_gaps",
    ] {
        assert!(
            names.iter().any(|name| name == table),
            "`{table}` is part of schema {SCHEMA_VERSION}: {names:?}"
        );
    }
}

/// A store at 17 upgrades to 18, keeps every row, and gains the annotation tables empty.
#[test]
fn an_upgrade_from_seventeen_keeps_every_row() {
    let (dir, _) = repository();
    let before = {
        let database = Database::open(dir.path()).expect("open the store");
        let candidates = database.candidates().expect("list candidates");
        assert!(candidates.is_empty(), "the fixture opened no candidate");
        database.path().to_path_buf()
    };
    let connection = rusqlite::Connection::open(&before).expect("open the store directly");
    // A row that exists before the upgrade, and must exist after it.
    connection
        .execute(
            "INSERT INTO events (repository_id, kind, reference, recorded_at)
             VALUES (1, 'test', 'kept', '2026-01-01T00:00:00Z')",
            [],
        )
        .expect("insert a row at seventeen");
    // The store a schema-17 build left behind: the annotation tables did not exist yet, so
    // dropping them here recreates that shape rather than faking a version over this build's
    // tables.
    connection
        .execute_batch(
            "DROP INDEX annotations_by_submission;
             DROP INDEX annotations_by_revision;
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
             PRAGMA user_version = 17;",
        )
        .expect("claim seventeen without the annotation tables");
    drop(connection);

    let database = Database::open(dir.path()).expect("the store upgrades");
    let path = database.path().to_path_buf();
    drop(database);
    let connection = rusqlite::Connection::open(&path).expect("open the upgraded store");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read the schema version");
    assert_eq!(version, i64::from(SCHEMA_VERSION));
    let kept: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'test' AND reference = 'kept'",
            [],
            |row| row.get(0),
        )
        .expect("count the kept row");
    assert_eq!(kept, 1, "the upgrade keeps every row");
    let names = table_names(&connection);
    assert!(
        names.iter().any(|name| name == "annotations"),
        "the upgrade added the annotation tables: {names:?}"
    );
    let annotations: i64 = connection
        .query_row("SELECT COUNT(*) FROM annotations", [], |row| row.get(0))
        .expect("count annotations");
    assert_eq!(annotations, 0, "an upgrade adds no annotation");
}

/// Refusal layer three, first half: no row can claim `native` provenance.
///
/// A native fact is the projection of the store's own graph, coverage and finding rows. A stored
/// row claiming `native` would be an impersonation of that projection with no source behind it,
/// so the column admits the three provenances that are proposals and refuses the one that is not.
#[test]
fn an_annotation_cannot_claim_native_provenance() {
    let (dir, head) = repository();
    let path = {
        let database = Database::open(dir.path()).expect("open the store");
        database.path().to_path_buf()
    };
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let repository_id: i64 = connection
        .query_row("SELECT id FROM repositories", [], |row| row.get(0))
        .expect("the store holds one repository");
    let insert = |provenance: &str| {
        // One document per row: the submission identity is unique, and these rows are about the
        // provenance column, not about duplicate detection.
        let document = format!("{{\"provenance\":\"{provenance}\"}}");
        connection.execute(
            "INSERT INTO annotations (repository_id, commit_sha, tree_sha, candidate_id,
                                      provenance, confidence, tool, scope, document, submitted_at)
             VALUES (?1, ?2, ?2, NULL, ?3, 'medium', 'rg_map_submit', NULL, ?4,
                     '2026-01-01T00:00:00Z')",
            rusqlite::params![repository_id, head, provenance, document],
        )
    };
    let error = insert("native").expect_err("a row claiming native is refused");
    assert!(
        error.to_string().contains("CHECK"),
        "the refusal is the column's own constraint: {error}"
    );
    for provenance in ["mapper", "reviewer", "user"] {
        insert(provenance).unwrap_or_else(|error| {
            panic!("`{provenance}` is a provenance a row may carry: {error}")
        });
    }
}

/// Refusal layer three, second half: no annotation edge can be stored as exact.
#[test]
fn an_annotation_edge_cannot_be_stored_exact() {
    let (dir, head) = repository();
    let path = {
        let database = Database::open(dir.path()).expect("open the store");
        database.path().to_path_buf()
    };
    let connection = rusqlite::Connection::open(&path).expect("open the store directly");
    let repository_id: i64 = connection
        .query_row("SELECT id FROM repositories", [], |row| row.get(0))
        .expect("the store holds one repository");
    connection
        .execute(
            "INSERT INTO annotations (id, repository_id, commit_sha, tree_sha, candidate_id,
                                      provenance, confidence, tool, scope, document, submitted_at)
             VALUES (1, ?1, ?2, ?2, NULL, 'mapper', 'medium', 'rg_map_submit', NULL, '{}',
                     '2026-01-01T00:00:00Z')",
            rusqlite::params![repository_id, head],
        )
        .expect("insert an annotation");
    let insert = |inferred: i64| {
        connection.execute(
            "INSERT INTO annotation_edges (annotation_id, position, from_key, to_key, kind,
                                           inferred, confidence, basis)
             VALUES (1, ?1, 'n1', 'n2', 'may_flow_to', ?2, 'low', 'a basis')",
            rusqlite::params![inferred, inferred],
        )
    };
    let error = insert(0).expect_err("an edge stored as exact is refused");
    assert!(
        error.to_string().contains("CHECK"),
        "the refusal is the column's own constraint: {error}"
    );
    insert(1).expect("an inferred edge is what this table holds");
}

/// A repository with an indexed graph revision and a store ready for a submission.
fn indexed() -> (tempfile::TempDir, String, Database) {
    let (dir, head) = repository();
    let sources =
        reviewgraph_core::read_committed_sources(dir.path(), &head, &["ts"]).expect("read sources");
    let graph = reviewgraph_core::StructuralGraph::from_sources(&sources).expect("index the tree");
    let mut database = Database::open(dir.path()).expect("open the store");
    database
        .store_graph(dir.path(), &graph)
        .expect("store the graph revision");
    (dir, head, database)
}

/// One submission about `commit`, with `document` as its canonical text.
fn submission(commit: &str, evidence: &[&str]) -> reviewgraph_core::mapper::Submission {
    reviewgraph_core::mapper::Submission {
        commit: commit.to_owned(),
        tree: commit.to_owned(),
        scope: Some("src".to_owned()),
        // A value the store must not read: the writer owns the provenance.
        provenance: "native".to_owned(),
        confidence: "medium".to_owned(),
        nodes: vec![reviewgraph_core::mapper::Node {
            key: "n1".to_owned(),
            path: "src/query.ts".to_owned(),
            name: Some("load".to_owned()),
            line_start: Some(1),
            line_end: Some(1),
            kind: "sink".to_owned(),
            note: "the query".to_owned(),
        }],
        edges: vec![reviewgraph_core::mapper::Edge {
            from: "n1".to_owned(),
            to: "n1".to_owned(),
            kind: "calls".to_owned(),
            confidence: "low".to_owned(),
            basis: "a reading".to_owned(),
        }],
        checks: Vec::new(),
        evidence: evidence.iter().map(|id| (*id).to_owned()).collect(),
        unusable_evidence: Vec::new(),
        gaps: Vec::new(),
    }
}

/// Refusal layer two: the writer stores its own provenance, whatever the submission says.
///
/// The contract already refuses a document claiming anything but `mapper`, and this pins the
/// layer beneath it: a submission value that says `native` reaches the store and is still stored
/// as `mapper`, so the guarantee rests on the writer and the column, not on the contract alone.
#[test]
fn the_writer_stores_mapper_provenance_whatever_the_submission_claims() {
    let (dir, head, mut database) = indexed();
    let submission = submission(&head, &["identity-paths"]);
    assert_eq!(
        submission.provenance, "native",
        "the value the writer must ignore"
    );
    let recorded = database
        .record_annotation(dir.path(), None, &submission, "{\"submission\":1}")
        .expect("record the annotation");
    assert_eq!(recorded.provenance, "mapper");
    assert_eq!(recorded.edges, 1, "the self-edge is one edge");
    let stored = database.annotations(&head, None).expect("read it back");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].provenance, "mapper");
    assert_eq!(stored[0].edges[0].kind, "calls");
}

/// The same document twice is one annotation, and the second call writes nothing.
#[test]
fn a_repeated_submission_is_one_annotation() {
    let (dir, head, mut database) = indexed();
    let submission = submission(&head, &["identity-paths"]);
    let first = database
        .record_annotation(dir.path(), None, &submission, "{\"submission\":2}")
        .expect("record the annotation");
    assert!(!first.duplicate);
    let again = database
        .record_annotation(dir.path(), None, &submission, "{\"submission\":2}")
        .expect("the repeat is accepted");
    assert!(again.duplicate);
    assert_eq!(again.id, first.id);
    assert_eq!(
        database.annotations(&head, None).expect("read them").len(),
        1,
        "an identical re-submission writes nothing"
    );
}

/// A revision the store has not indexed is refused as not ready, and nothing is written.
#[test]
fn a_revision_the_store_has_not_indexed_cannot_carry_annotations() {
    let (dir, _head, mut database) = indexed();
    let unindexed = "0".repeat(40);
    let submission = submission(&unindexed, &["identity-paths"]);
    let error = database
        .record_annotation(dir.path(), None, &submission, "{\"submission\":3}")
        .expect_err("an unindexed revision is refused");
    match &error {
        Error::AnnotationRevisionNotIndexed { commit } => assert_eq!(commit, &unindexed),
        other => panic!("the refusal is about the index, not {other:?}"),
    }
    let message = error.to_string();
    assert!(
        message.contains("not indexed") && !message.contains("does not exist"),
        "the refusal says the revision is not indexed: {message}"
    );
    assert_eq!(
        database
            .annotations(&unindexed, None)
            .expect("read the revision")
            .len(),
        0,
        "a refused submission writes nothing"
    );
}

/// Evidence resolves from the sources that can hold it, and an id that resolves from none is
/// refused with every offending id named.
#[test]
fn evidence_resolves_from_its_source_or_is_refused_by_name() {
    let (dir, head, mut database) = indexed();
    let citation = format!("{head}:src/query.ts");
    let with_citation = submission(&head, &["identity-paths", citation.as_str()]);
    let recorded = database
        .record_annotation(dir.path(), None, &with_citation, "{\"submission\":4}")
        .expect("record the annotation");
    assert_eq!(recorded.evidence, 2);
    let stored = database.annotations(&head, None).expect("read it back");
    assert_eq!(
        stored[0]
            .evidence
            .iter()
            .map(|evidence| (evidence.id.as_str(), evidence.source.as_str()))
            .collect::<Vec<_>>(),
        vec![("identity-paths", "declared"), (citation.as_str(), "path"),],
        "a declared name and a committed path are what a bare-ref submission can cite"
    );
    // Without a candidate there is no recorded coverage or finding evidence to cite, and the
    // statement and its counts are one thing: an unavailable source counts nothing.
    let sources = stored[0].sources();
    assert!(!sources[0].available);
    assert_eq!(sources[0].ids, 0);
    assert!(!sources[1].available);
    assert_eq!(sources[1].ids, 0);
    assert!(sources[2].available);
    assert_eq!(sources[2].ids, 1, "the declared name is what resolved");
    assert!(sources[3].available);
    assert_eq!(sources[3].ids, 1, "the committed path resolved too");

    let missing = submission(&head, &["no-such-evidence", "also-missing"]);
    let error = database
        .record_annotation(dir.path(), None, &missing, "{\"submission\":5}")
        .expect_err("an unresolvable id is refused");
    let Error::AnnotationEvidenceUnresolved { ids } = &error else {
        panic!("the refusal names the ids, not {error:?}");
    };
    assert_eq!(ids.len(), 2, "every offending id is named: {ids:?}");
    for (index, id) in ["no-such-evidence", "also-missing"].into_iter().enumerate() {
        assert!(
            ids[index].contains(id),
            "the refusal names `{id}` with its reason: {}",
            ids[index]
        );
    }
    assert_eq!(
        database.annotations(&head, None).expect("read them").len(),
        1,
        "the refused submission wrote nothing"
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

/// Rule: the annotation admission leaves a clean WAL store as one file, whichever it answers.
///
/// The admission decides a refusal and an already-stored document before the store is opened for
/// writing, and it now also decides the ordinary case through a read that creates nothing: a
/// clean WAL store stays the single file it was, and its bytes are untouched.
#[test]
fn an_admission_leaves_a_clean_wal_store_as_one_file() {
    let (dir, head, database) = indexed();
    let store = database.path().to_path_buf();
    drop(database);
    let before = clean_wal_store(&store);
    assert_eq!(
        store_files(&store),
        one_file(&store),
        "the fixture starts clean"
    );

    // The ordinary successful read: nothing refuses this submission, so the caller writes it.
    let admitted = submission(&head, &["identity-paths"]);
    assert!(
        matches!(
            reviewgraph_storage::annotation_admission(
                dir.path(),
                &head,
                None,
                &admitted,
                "{\"admission\":1}"
            )
            .expect("admission"),
            reviewgraph_storage::AnnotationAdmission::Ready
        ),
        "the fixture's document is admitted"
    );
    assert_eq!(
        store_files(&store),
        one_file(&store),
        "an admitted submission left a sidecar behind"
    );
    assert_eq!(
        fs::read(&store).expect("read the store"),
        before,
        "an admitted submission changed the store's bytes"
    );

    // The refusal: an evidence id that resolves from nowhere.
    let refused = submission(&head, &["no-such-evidence"]);
    assert!(
        matches!(
            reviewgraph_storage::annotation_admission(
                dir.path(),
                &head,
                None,
                &refused,
                "{\"admission\":2}"
            )
            .expect("admission"),
            reviewgraph_storage::AnnotationAdmission::Refused(_)
        ),
        "the fixture's second document is refused"
    );
    assert_eq!(
        store_files(&store),
        one_file(&store),
        "a refused submission left a sidecar behind"
    );
    assert_eq!(
        fs::read(&store).expect("read the store"),
        before,
        "a refused submission changed the store's bytes"
    );
}

/// Rule: the annotation admission leaves a live WAL's frames and sidecars exactly as it found them.
///
/// The store holds committed frames that were never checkpointed, so reading it goes through the
/// log and its index. The admission must neither checkpoint, nor truncate, nor delete, nor append.
#[test]
fn an_admission_keeps_a_live_wal_and_its_sidecars() {
    let (dir, head, database) = indexed();
    let store = database.path().to_path_buf();
    drop(database);
    let live = rusqlite::Connection::open(&store).expect("open the store");
    live.execute_batch("PRAGMA wal_autocheckpoint=0;")
        .expect("keep committed frames in the WAL");
    live.execute(
        "INSERT INTO events (repository_id, kind, reference, recorded_at)
         VALUES ((SELECT id FROM repositories), 'test', 'live', '2026-01-01T00:00:00Z')",
        [],
    )
    .expect("write to the WAL");
    let wal = std::path::PathBuf::from(format!("{}-wal", store.display()));
    let shm = std::path::PathBuf::from(format!("{}-shm", store.display()));
    let main_before = fs::read(&store).expect("read the store");
    let wal_before = fs::read(&wal).expect("read the log");
    assert!(
        wal_before.len() > 32 && shm.is_file(),
        "the fixture holds a live write-ahead log"
    );
    let files = store_files(&store);

    let admitted = submission(&head, &["identity-paths"]);
    assert!(
        matches!(
            reviewgraph_storage::annotation_admission(
                dir.path(),
                &head,
                None,
                &admitted,
                "{\"admission\":3}"
            )
            .expect("admission"),
            reviewgraph_storage::AnnotationAdmission::Ready
        ),
        "the live log is how the revision row is readable"
    );
    assert_eq!(
        store_files(&store),
        files,
        "the admission changed the file set"
    );
    assert_eq!(
        fs::read(&store).expect("read the store"),
        main_before,
        "the admission changed the store's bytes"
    );
    assert_eq!(
        fs::read(&wal).expect("read the log"),
        wal_before,
        "the admission checkpointed, truncated or appended to the log"
    );
    assert!(shm.is_file(), "the admission removed the WAL index");
    drop(live);
}
