//! Repository-scoped persistence for ReviewGraph.
//!
//! One SQLite database per repository lives under the resolved common Git
//! directory (`<git-common-dir>/reviewgraph/`), so every linked worktree of one
//! clone shares it while separate clones do not. A repository row is keyed by
//! the canonical common directory; refs record their full symbolic name and last
//! seen commit; and a candidate is a stable identity bound to a repository, a
//! branch ref, a pinned base revision and the committed head it was opened at.
//!
//! Every connection enables write-ahead journaling and foreign keys, every write
//! is one bounded immediate transaction, and no Pi session identifier takes part
//! in candidate identity.

mod error;
mod git;

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub use error::Error;

/// The schema version this build writes and understands.
pub const SCHEMA_VERSION: u32 = 1;

/// Directory, relative to the common Git directory, that holds the store.
const STORE_DIRECTORY: &str = "reviewgraph";

/// Database file name inside [`STORE_DIRECTORY`].
const DATABASE_FILE: &str = "reviewgraph.sqlite3";

/// How long a writer waits for the one coordinated writer before failing.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Schema version one: repositories, refs, graph revisions and candidates.
const MIGRATION_1: &str = "
CREATE TABLE repositories (
    id INTEGER PRIMARY KEY,
    common_dir TEXT NOT NULL UNIQUE
);

CREATE TABLE refs (
    id INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    name TEXT NOT NULL,
    last_seen_commit TEXT NOT NULL,
    UNIQUE (repository_id, name)
);

CREATE TABLE graph_revisions (
    id INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    commit_sha TEXT NOT NULL,
    tree_sha TEXT NOT NULL,
    UNIQUE (repository_id, commit_sha)
);

CREATE TABLE candidates (
    id TEXT PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id),
    branch_ref TEXT NOT NULL,
    base_revision TEXT NOT NULL,
    base_commit_id INTEGER NOT NULL REFERENCES graph_revisions (id),
    head_commit TEXT NOT NULL,
    generation INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('open', 'draining', 'frozen', 'remediating', 'closed')),
    intent TEXT
);

CREATE UNIQUE INDEX candidates_active_branch
    ON candidates (repository_id, branch_ref)
    WHERE state <> 'closed';
";

/// A repository as keyed by its canonical common Git directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    id: i64,
    common_dir: PathBuf,
}

impl Repository {
    /// Canonical absolute path of the common Git directory.
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }
}

/// One candidate: a stable identity bound to a branch, a pinned base and a head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Stable identifier minted once and preserved across restarts.
    pub id: String,
    /// Full symbolic name of the bound branch, e.g. `refs/heads/feature`.
    pub branch_ref: String,
    /// Base revision exactly as supplied when the candidate was opened.
    pub base_revision: String,
    /// Commit the base revision resolved to when the candidate was opened.
    pub base_commit: String,
    /// Commit the bound branch resolved to when the candidate was opened.
    pub head_commit: String,
    /// Review generation of this candidate.
    pub generation: i64,
    /// Lifecycle state, `open` for a freshly opened candidate.
    pub state: String,
    /// Optional statement of intent supplied when the candidate was opened.
    pub intent: Option<String>,
}

/// What to bind when opening a candidate.
#[derive(Debug, Clone, Copy)]
pub struct OpenCandidate<'a> {
    /// Base revision to pin to the commit it resolves to now.
    pub base: &'a str,
    /// Branch to bind: a full ref name, a short branch name, or `None` for the
    /// branch checked out in the worktree the candidate is opened from.
    pub branch: Option<&'a str>,
    /// Optional statement of intent recorded with the candidate.
    pub intent: Option<&'a str>,
}

/// The store of one repository.
pub struct Database {
    connection: Connection,
    path: PathBuf,
    repository: Repository,
}

impl Database {
    /// Open, creating if absent, the store for the repository containing `repo`.
    pub fn open(repo: &Path) -> Result<Self, Error> {
        let common_dir = git::common_dir(repo)?;
        let directory = common_dir.join(STORE_DIRECTORY);
        create_owner_only(&directory)?;
        let path = directory.join(DATABASE_FILE);

        let mut connection = connect(&path)?;
        migrate(&mut connection)?;
        let repository = upsert_repository(&mut connection, &common_dir)?;
        Ok(Self {
            connection,
            path,
            repository,
        })
    }

    /// Absolute path of this repository's database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The repository this store belongs to.
    pub fn repository(&self) -> &Repository {
        &self.repository
    }

    /// Open a candidate for a branch, or return the active candidate already
    /// bound to it without changing its pinned base, head or intent.
    ///
    /// `worktree` is the execution context the branch and revisions are resolved
    /// in; the store itself is shared by every worktree of the repository.
    pub fn open_candidate(
        &mut self,
        worktree: &Path,
        request: &OpenCandidate<'_>,
    ) -> Result<Candidate, Error> {
        let branch_ref = match request.branch {
            Some(name) => full_branch_ref(name),
            None => git::current_branch(worktree)?.ok_or(Error::DetachedHead)?,
        };
        let head_commit = git::rev_parse(worktree, &format!("{branch_ref}^{{commit}}"))?
            .ok_or_else(|| Error::BranchNotCommit {
                branch: branch_ref.clone(),
            })?;
        let base_commit = git::rev_parse(worktree, &format!("{}^{{commit}}", request.base))?
            .ok_or_else(|| Error::RevisionNotCommit {
                rev: request.base.to_owned(),
            })?;
        let tree_sha =
            git::rev_parse(worktree, &format!("{base_commit}^{{tree}}"))?.ok_or_else(|| {
                Error::RevisionNotCommit {
                    rev: request.base.to_owned(),
                }
            })?;

        let repository_id = self.repository.id;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO refs (repository_id, name, last_seen_commit) VALUES (?1, ?2, ?3)
             ON CONFLICT (repository_id, name)
             DO UPDATE SET last_seen_commit = excluded.last_seen_commit",
            params![repository_id, branch_ref, head_commit],
        )?;

        // One active candidate per branch: reopening returns the stored one, so
        // neither its identity nor its pinned base changes.
        if let Some(candidate) = active_candidate(&transaction, repository_id, &branch_ref)? {
            transaction.commit()?;
            return Ok(candidate);
        }

        transaction.execute(
            "INSERT INTO graph_revisions (repository_id, commit_sha, tree_sha)
             VALUES (?1, ?2, ?3)
             ON CONFLICT (repository_id, commit_sha) DO NOTHING",
            params![repository_id, base_commit, tree_sha],
        )?;
        let base_commit_id: i64 = transaction.query_row(
            "SELECT id FROM graph_revisions WHERE repository_id = ?1 AND commit_sha = ?2",
            params![repository_id, base_commit],
            |row| row.get(0),
        )?;

        let id = mint_uuid(&transaction)?;
        let generation = 1;
        let state = "open";
        transaction.execute(
            "INSERT INTO candidates
                (id, repository_id, branch_ref, base_revision, base_commit_id, head_commit, generation, state, intent)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                repository_id,
                branch_ref,
                request.base,
                base_commit_id,
                head_commit,
                generation,
                state,
                request.intent
            ],
        )?;
        transaction.commit()?;

        Ok(Candidate {
            id,
            branch_ref,
            base_revision: request.base.to_owned(),
            base_commit,
            head_commit,
            generation,
            state: state.to_owned(),
            intent: request.intent.map(str::to_owned),
        })
    }

    /// Every candidate stored for this repository, ordered by branch ref.
    pub fn candidates(&self) -> Result<Vec<Candidate>, Error> {
        select_candidates(&self.connection, self.repository.id)
    }

    /// The candidate with `id`, if this repository stores one.
    pub fn candidate(&self, id: &str) -> Result<Option<Candidate>, Error> {
        select_candidate(&self.connection, self.repository.id, id)
    }
}

/// Connect with secure permissions, write-ahead journaling and foreign keys.
fn connect(path: &Path) -> Result<Connection, Error> {
    let connection = Connection::open(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    let journal_mode: String =
        connection.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(Error::JournalMode { mode: journal_mode });
    }
    connection.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(connection)
}

/// Apply every forward migration this build knows, recording the version so a
/// second open of the same database is a no-op.
fn migrate(connection: &mut Connection) -> Result<(), Error> {
    let found: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if found > i64::from(SCHEMA_VERSION) {
        return Err(Error::UnsupportedSchema {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    if found == i64::from(SCHEMA_VERSION) {
        return Ok(());
    }

    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute_batch(MIGRATION_1)?;
    transaction.pragma_update(None, "user_version", i64::from(SCHEMA_VERSION))?;
    transaction.commit()?;
    Ok(())
}

/// Find or create the repository row keyed by the canonical common directory.
fn upsert_repository(connection: &mut Connection, common_dir: &Path) -> Result<Repository, Error> {
    let common_dir_key = common_dir.to_str().ok_or_else(|| Error::NonUtf8Path {
        path: common_dir.to_path_buf(),
    })?;

    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute(
        "INSERT INTO repositories (common_dir) VALUES (?1)
         ON CONFLICT (common_dir) DO NOTHING",
        [common_dir_key],
    )?;
    let id: i64 = transaction.query_row(
        "SELECT id FROM repositories WHERE common_dir = ?1",
        [common_dir_key],
        |row| row.get(0),
    )?;
    transaction.commit()?;

    Ok(Repository {
        id,
        common_dir: common_dir.to_path_buf(),
    })
}

/// The candidate rows, joined to the pinned base commit they reference.
const CANDIDATE_SELECT: &str = "
SELECT c.id, c.branch_ref, c.base_revision, r.commit_sha, c.head_commit,
       c.generation, c.state, c.intent
FROM candidates c
JOIN graph_revisions r ON r.id = c.base_commit_id";

fn select_candidate(
    connection: &Connection,
    repository_id: i64,
    id: &str,
) -> Result<Option<Candidate>, Error> {
    let statement = format!("{CANDIDATE_SELECT} WHERE c.repository_id = ?1 AND c.id = ?2");
    Ok(connection
        .query_row(&statement, params![repository_id, id], candidate_row)
        .optional()?)
}

fn active_candidate(
    connection: &Connection,
    repository_id: i64,
    branch_ref: &str,
) -> Result<Option<Candidate>, Error> {
    let statement = format!(
        "{CANDIDATE_SELECT}
         WHERE c.repository_id = ?1 AND c.branch_ref = ?2 AND c.state <> 'closed'"
    );
    Ok(connection
        .query_row(
            &statement,
            params![repository_id, branch_ref],
            candidate_row,
        )
        .optional()?)
}

fn select_candidates(connection: &Connection, repository_id: i64) -> Result<Vec<Candidate>, Error> {
    let statement =
        format!("{CANDIDATE_SELECT} WHERE c.repository_id = ?1 ORDER BY c.branch_ref, c.id");
    let mut prepared = connection.prepare(&statement)?;
    let rows = prepared.query_map([repository_id], candidate_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn candidate_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Candidate> {
    Ok(Candidate {
        id: row.get(0)?,
        branch_ref: row.get(1)?,
        base_revision: row.get(2)?,
        base_commit: row.get(3)?,
        head_commit: row.get(4)?,
        generation: row.get(5)?,
        state: row.get(6)?,
        intent: row.get(7)?,
    })
}

/// A branch name as supplied, expanded to its full symbolic ref name.
fn full_branch_ref(name: &str) -> String {
    if name.starts_with("refs/") {
        name.to_owned()
    } else {
        format!("refs/heads/{name}")
    }
}

/// Mint a version 4 UUID from SQLite's random bytes: no dependency, no process.
fn mint_uuid(connection: &Connection) -> Result<String, Error> {
    let random: Vec<u8> = connection.query_row("SELECT randomblob(16)", [], |row| row.get(0))?;
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&random[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    let mut id = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        id.push_str(&format!("{byte:02x}"));
    }
    Ok(id)
}

/// Create the store directory readable and writable by its owner only.
fn create_owner_only(directory: &Path) -> Result<(), Error> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enables_write_ahead_journaling_and_foreign_keys() {
        let directory = tempfile::tempdir().expect("create scratch directory");
        let path = directory.path().join(DATABASE_FILE);
        let connection = connect(&path).expect("connect");

        let journal_mode: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("read journal mode");
        assert_eq!(journal_mode, "wal");
        let foreign_keys: i64 = connection
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("read foreign keys");
        assert_eq!(foreign_keys, 1);
    }

    #[test]
    fn mints_distinct_version_four_identifiers() {
        let directory = tempfile::tempdir().expect("create scratch directory");
        let path = directory.path().join(DATABASE_FILE);
        let connection = connect(&path).expect("connect");

        let first = mint_uuid(&connection).expect("mint");
        let second = mint_uuid(&connection).expect("mint");
        assert_ne!(first, second);
        assert_eq!(first.len(), 36);
        assert_eq!(first.as_bytes()[14], b'4', "version nibble: {first}");
        assert!(
            matches!(first.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "variant nibble: {first}"
        );
    }
}
