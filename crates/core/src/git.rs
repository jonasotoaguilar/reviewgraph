//! Committed-tree access: read exact blobs of one commit, never the worktree.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use crate::Error;

/// The exact committed text of every selected file in one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedSources {
    commit: String,
    files: BTreeMap<String, String>,
}

impl CommittedSources {
    /// The full object id of the commit these sources were read from.
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// Repository-relative path to exact blob text, as committed.
    pub fn files(&self) -> &BTreeMap<String, String> {
        &self.files
    }
}

/// Read the exact blobs of `rev` for every file whose extension is listed.
///
/// The sources come from `git ls-tree` plus `git cat-file blob`, so staged,
/// unstaged, and untracked worktree state never participates. A revision that
/// does not resolve to a commit is an error rather than a fallback to the
/// worktree.
pub fn read_committed_sources(
    repo: &Path,
    rev: &str,
    extensions: &[&str],
) -> Result<CommittedSources, Error> {
    let commit = git_text(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .map_err(|_| Error::RevisionNotCommit {
        rev: rev.to_owned(),
    })?;
    let commit = commit.trim().to_owned();
    let listing = git_output(repo, &["ls-tree", "--full-tree", "-r", "-z", &commit])?;

    let mut files = BTreeMap::new();
    for entry in listing.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        let (metadata, path) = parse_entry(entry)?;
        let mut fields = metadata.split(' ');
        let (mode, kind, oid) = match (fields.next(), fields.next(), fields.next(), fields.next()) {
            (Some(mode), Some(kind), Some(oid), None) => (mode, kind, oid),
            _ => return Err(invalid_entry(entry)),
        };
        match (mode, kind) {
            ("100644" | "100755", "blob") => {
                if !is_selected(path, extensions) {
                    continue;
                }
                let blob = git_output(repo, &["cat-file", "blob", oid])?;
                let text = String::from_utf8(blob).map_err(|_| Error::NonUtf8Source {
                    path: path.to_owned(),
                })?;
                files.insert(path.to_owned(), text);
            }
            // A symlink's blob is a link target and a submodule entry is a
            // foreign commit: neither carries source text to read.
            ("120000", "blob") | ("160000", "commit") => {}
            _ => return Err(invalid_entry(entry)),
        }
    }

    Ok(CommittedSources { commit, files })
}

/// Split one NUL-terminated `git ls-tree -z` entry into metadata and path.
fn parse_entry(entry: &[u8]) -> Result<(&str, &str), Error> {
    let tab = entry
        .iter()
        .position(|byte| *byte == b'\t')
        .ok_or_else(|| invalid_entry(entry))?;
    let metadata = std::str::from_utf8(&entry[..tab]).map_err(|_| invalid_entry(entry))?;
    let path = std::str::from_utf8(&entry[tab + 1..]).map_err(|_| invalid_entry(entry))?;
    Ok((metadata, path))
}

fn invalid_entry(entry: &[u8]) -> Error {
    Error::InvalidTreeEntry {
        entry: String::from_utf8_lossy(entry).into_owned(),
    }
}

fn is_selected(path: &str, extensions: &[&str]) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extensions.contains(&extension))
}

fn git_output(repo: &Path, args: &[&str]) -> Result<Vec<u8>, Error> {
    let output = Command::new("git")
        .arg("--no-replace-objects")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(Error::Git {
            command: format!("git {}", args.join(" ")),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(output.stdout)
}

fn git_text(repo: &Path, args: &[&str]) -> Result<String, Error> {
    String::from_utf8(git_output(repo, args)?).map_err(|_| Error::Git {
        command: format!("git {}", args.join(" ")),
        stderr: "output is not valid UTF-8".to_owned(),
    })
}
