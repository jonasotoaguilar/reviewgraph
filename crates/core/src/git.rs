//! Committed-tree access: read exact blobs of one commit, never the worktree.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::Error;

/// The committed file extensions the structural index reads.
///
/// One list decides which committed files take part in an index, an impact
/// report or a related-history selection, so two readers cannot disagree about
/// what the code under review is.
pub const SOURCE_EXTENSIONS: &[&str] = &["ts", "tsx"];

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

/// Read the exact committed text of the named paths in one commit.
///
/// This is the path-scoped half of [`read_committed_sources`]: a caller that already
/// knows which files it needs reads exactly those, through the same `ls-tree` and
/// `cat-file blob` primitives, so staged, unstaged and untracked worktree state never
/// participates. A path the commit does not carry, a directory, a symlink and a
/// submodule are absent from the result; so is a blob that is not UTF-8 text, because
/// there is no text to read. A path Git reports under another name is not a match for
/// the one asked for.
pub fn read_committed_files(
    repo: &Path,
    rev: &str,
    paths: &[String],
) -> Result<CommittedSources, Error> {
    let commit = resolve_commit(repo, rev)?;
    let mut files = BTreeMap::new();
    for path in paths {
        let Some(entry) = commit_entry(repo, &commit, path)? else {
            continue;
        };
        if !entry.is_regular_file() || entry.path != *path {
            continue;
        }
        let blob = git_output(repo, &["cat-file", "blob", &entry.oid])?;
        if let Ok(text) = String::from_utf8(blob) {
            files.insert(path.clone(), text);
        }
    }
    Ok(CommittedSources { commit, files })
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
    let commit = resolve_commit(repo, rev)?;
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

/// Every regular file one commit's tree carries, in path order.
///
/// The listing comes from `git ls-tree --full-tree -r -z` of the commit, so staged,
/// unstaged and untracked worktree state never participates. A directory is a tree, a
/// submodule is a commit and a symlink is a blob whose content is a link target: none of
/// them is a file with text, so none of them is listed. An entry whose shape this build
/// does not recognize is an error rather than a file silently left out.
///
/// Nothing is read from a blob here, so a caller that needs the text of a few of these
/// paths asks [`read_committed_files`] for exactly those.
pub fn list_committed_files(repo: &Path, rev: &str) -> Result<Vec<TreeEntry>, Error> {
    let commit = resolve_commit(repo, rev)?;
    let listing = git_output(repo, &["ls-tree", "--full-tree", "-r", "-z", &commit])?;
    let mut files = Vec::new();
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
            ("100644" | "100755", "blob") => files.push(TreeEntry {
                mode: mode.to_owned(),
                kind: kind.to_owned(),
                oid: oid.to_owned(),
                path: path.to_owned(),
            }),
            ("120000", "blob") | ("160000", "commit") => {}
            _ => return Err(invalid_entry(entry)),
        }
    }
    Ok(files)
}

/// How one path changed between two commits, as Git reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaChange {
    /// The path does not exist in the base and does in the head.
    Added,
    /// The path exists in the base and not in the head.
    Deleted,
    /// The path exists in both commits with different content or mode.
    Modified,
    /// Git matched the path to a differently named base path.
    Renamed,
}

impl DeltaChange {
    /// The stable name reports use for this change.
    pub fn name(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Deleted => "deleted",
            Self::Modified => "modified",
            Self::Renamed => "renamed",
        }
    }
}

/// One changed file of a committed diff, with Git's line counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDelta {
    change: DeltaChange,
    path: String,
    previous_path: Option<String>,
    added: Option<u64>,
    deleted: Option<u64>,
}

impl FileDelta {
    /// How the path changed.
    pub fn change(&self) -> DeltaChange {
        self.change
    }

    /// Repository-relative path in the head commit.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Repository-relative path in the base commit, for a rename.
    pub fn previous_path(&self) -> Option<&str> {
        self.previous_path.as_deref()
    }

    /// Lines added, or `None` for a binary file with no line count.
    pub fn added(&self) -> Option<u64> {
        self.added
    }

    /// Lines deleted, or `None` for a binary file with no line count.
    pub fn deleted(&self) -> Option<u64> {
        self.deleted
    }

    /// Whether Git reports this file as binary.
    pub fn is_binary(&self) -> bool {
        self.added.is_none()
    }
}

/// The exact committed diff of two revisions, never worktree state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitDelta {
    base: String,
    head: String,
    files: Vec<FileDelta>,
}

impl CommitDelta {
    /// The full object id the base revision resolved to.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The full object id the head revision resolved to.
    pub fn head(&self) -> &str {
        &self.head
    }

    /// Every changed file, ordered by its head path.
    pub fn files(&self) -> &[FileDelta] {
        &self.files
    }
}

/// Read the committed diff of `base..head` with explicit file classification.
///
/// Line counts come from `git diff --numstat` over the two committed trees, so
/// staged, unstaged, and untracked worktree state never participates. Rename
/// detection is explicit (`-M`) and external diff drivers and text conversion
/// are disabled, so nothing reads the worktree. A binary file has no line
/// count: its counts stay absent instead of becoming zero.
pub fn read_commit_delta(repo: &Path, base: &str, head: &str) -> Result<CommitDelta, Error> {
    let base_commit = resolve_commit(repo, base)?;
    let head_commit = resolve_commit(repo, head)?;
    // Attributes normally come from the worktree, so an untracked
    // `.gitattributes` could reclassify a committed delta and even report a text
    // file as binary. Pinning them to the head tree keeps the answer a function
    // of the commits alone. Git older than 2.40 has no such option; there the
    // system attributes file is still suppressed and the worktree file is the
    // only remaining influence.
    let mut common = vec![
        format!("--attr-source={head_commit}"),
        "diff".to_owned(),
        "-z".to_owned(),
        "--find-renames".to_owned(),
        "--no-ext-diff".to_owned(),
        "--no-textconv".to_owned(),
        base_commit.clone(),
        head_commit.clone(),
        "--".to_owned(),
    ];
    let supports_attr_source = supports_attr_source(repo);
    if !supports_attr_source {
        common.remove(0);
    }

    let name_status = {
        let mut args = common.to_vec();
        args.insert(common.len() - 6, "--name-status".to_owned());
        git_output_owned(repo, &args)?
    };
    let numstat = {
        let mut args = common.to_vec();
        args.insert(common.len() - 6, "--numstat".to_owned());
        git_output_owned(repo, &args)?
    };

    let changes = parse_name_status(&name_status)?;
    let mut counts = parse_numstat(&numstat)?;
    let mut files = Vec::with_capacity(changes.len());
    for (change, path, previous_path) in changes {
        let (added, deleted, counted_previous) =
            counts
                .remove(&path)
                .ok_or_else(|| Error::InvalidDiffOutput {
                    detail: format!("no line count for `{path}`"),
                })?;
        if counted_previous.as_deref() != previous_path.as_deref() {
            return Err(Error::InvalidDiffOutput {
                detail: format!("rename paths for `{path}` disagree"),
            });
        }
        files.push(FileDelta {
            change,
            path,
            previous_path,
            added,
            deleted,
        });
    }
    if let Some(path) = counts.keys().next() {
        return Err(Error::InvalidDiffOutput {
            detail: format!("line count for unclassified path `{path}`"),
        });
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));

    Ok(CommitDelta {
        base: base_commit,
        head: head_commit,
        files,
    })
}

/// The commit `rev` names, or the reason it names no commit.
///
/// A revision can only be unresolved inside a repository this build can open, so the
/// repository is asked for first. `git rev-parse --git-dir` failing means there is no
/// repository to resolve anything in — a Git failure, with the command and the standard error
/// Git reported — and it is never reported as "that reference does not exist". The two send a
/// caller to different places: one to `--repo`, the other to a typo in a commit id.
pub fn resolve_commit(repo: &Path, rev: &str) -> Result<String, Error> {
    match git_text(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    ) {
        Ok(commit) => Ok(commit.trim().to_owned()),
        // A failed resolve is only an unresolved reference inside a repository this build can
        // open, so the repository is asked for on the failure path and not on every call: the
        // question costs one Git invocation and only a caller who is already failing pays it.
        Err(Error::Git { .. }) => {
            git_text(repo, &["rev-parse", "--git-dir"])?;
            Err(Error::RevisionNotCommit {
                rev: rev.to_owned(),
            })
        }
        Err(other) => Err(other),
    }
}

/// Whether this Git reads `--attr-source`, which pins attribute lookup to a committed
/// tree instead of the worktree.
///
/// It is probed rather than assumed because Git older than 2.40 has no such option: the
/// system attributes file is still suppressed there, and the worktree file is the only
/// remaining influence on a committed diff.
fn supports_attr_source(repo: &Path) -> bool {
    git_output_owned(
        repo,
        &["--attr-source=HEAD".to_owned(), "version".to_owned()],
    )
    .is_ok()
}

/// The head-side line ranges one committed change adds or modifies in one path.
///
/// The ranges are Git's own notion of an added or modified line, read out of a
/// `--unified=0` patch over the two committed trees: a line that only moved because
/// other lines were inserted above it is context, not a change, and a range is
/// therefore what a caller means by "the change touched this line". `previous` names the
/// base path of a rename, so a renamed file is compared with its own earlier version
/// instead of being read as an entirely new file.
///
/// A pure deletion contributes no range, because the head holds no line it produced. A
/// path the change does not touch at all has none either. A revision Git cannot read is
/// an error rather than an empty answer.
pub fn changed_line_ranges(
    repo: &Path,
    base: &str,
    head: &str,
    path: &str,
    previous: Option<&str>,
) -> Result<Vec<(usize, usize)>, Error> {
    let base_commit = resolve_commit(repo, base)?;
    let head_commit = resolve_commit(repo, head)?;
    let mut args: Vec<String> = Vec::new();
    if supports_attr_source(repo) {
        args.push(format!("--attr-source={head_commit}"));
    }
    for flag in [
        "diff",
        "--unified=0",
        "--no-color",
        "--find-renames",
        "--no-ext-diff",
        "--no-textconv",
    ] {
        args.push(flag.to_owned());
    }
    args.push(base_commit);
    args.push(head_commit);
    args.push("--".to_owned());
    args.push(path.to_owned());
    if let Some(previous) = previous.filter(|previous| *previous != path) {
        args.push(previous.to_owned());
    }
    let patch = git_output_owned(repo, &args)?;
    // The patch's own text may hold anything; only the hunk headers are read, and those
    // are ASCII, so a file whose content is not UTF-8 still yields its ranges.
    hunk_head_ranges(&String::from_utf8_lossy(&patch))
}

/// The head-side ranges of every hunk in one patch.
///
/// A hunk header is `@@ -a,b +c,d @@`, with `,b` and `,d` omitted when the count is one
/// and `d` zero for a hunk that only deletes lines.
fn hunk_head_ranges(patch: &str) -> Result<Vec<(usize, usize)>, Error> {
    let mut ranges = Vec::new();
    for line in patch.lines() {
        let Some(rest) = line.strip_prefix("@@ ") else {
            continue;
        };
        let Some(token) = rest.split_whitespace().find(|token| token.starts_with('+')) else {
            return Err(invalid_diff(format!(
                "hunk header without a head range: `{line}`"
            )));
        };
        let range = &token[1..];
        let (start, count) = match range.split_once(',') {
            Some((start, count)) => (start, count),
            None => (range, "1"),
        };
        let start: usize = start
            .parse()
            .map_err(|_| invalid_diff(format!("hunk head start `{start}` is not a number")))?;
        let count: usize = count
            .parse()
            .map_err(|_| invalid_diff(format!("hunk head count `{count}` is not a number")))?;
        if count == 0 {
            // A hunk that only deletes lines adds nothing to the head version.
            continue;
        }
        ranges.push((start, start + count - 1));
    }
    Ok(ranges)
}

/// One entry of a commit's tree, exactly as `git ls-tree` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    /// Octal mode Git reports, for example `100644`, `040000`, `120000`, `160000`.
    pub mode: String,
    /// Object type: `blob`, `tree` or `commit`.
    pub kind: String,
    /// Full object id of the entry.
    pub oid: String,
    /// Repository-relative path, exactly as Git reports it.
    pub path: String,
}

impl TreeEntry {
    /// Whether this entry is a regular file Git stores as a blob.
    ///
    /// A directory is a tree, a submodule is a commit and a symlink is a blob whose
    /// *content is a link target*: none of them is the file a citation names, and a
    /// symlink is never followed to say otherwise.
    pub fn is_regular_file(&self) -> bool {
        matches!(self.mode.as_str(), "100644" | "100755") && self.kind == "blob"
    }
}

/// The tree id of one commit, as Git resolves it.
///
/// The mapper's submission states the tree it read, and a submission about another tree is a
/// submission about another revision, so the engine compares this id with the one the document
/// names rather than trusting the document's own statement.
pub fn commit_tree(repo: &Path, commit: &str) -> Result<String, Error> {
    let output = git_output(
        repo,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
    )?;
    Ok(String::from_utf8_lossy(&output).trim().to_owned())
}

/// The entry `path` names in `commit`'s tree, when the commit has one.
///
/// One `git ls-tree` read of the exact commit answers the whole question — the mode,
/// the object type and the path Git matched — so a citation can tell a regular file
/// from a directory, a gitlink or a symlink without ever reading a link target. The
/// path is a literal path, never a pathspec expression, and an entry Git reports under
/// another path is not a match for this one.
pub fn commit_entry(repo: &Path, commit: &str, path: &str) -> Result<Option<TreeEntry>, Error> {
    if path.is_empty() {
        return Ok(None);
    }
    let output = Command::new("git")
        .arg("--no-replace-objects")
        .arg("--literal-pathspecs")
        .arg("-C")
        .arg(repo)
        .args([
            "ls-tree",
            "-z",
            "--full-tree",
            "--end-of-options",
            commit,
            "--",
        ])
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Ok(None);
    }
    let listing = String::from_utf8(output.stdout).map_err(|_| Error::Git {
        command: format!("git ls-tree --full-tree {commit}"),
        stderr: "output is not valid UTF-8".to_owned(),
    })?;
    for record in listing.split('\0').filter(|record| !record.is_empty()) {
        let (metadata, entry_path) = match record.split_once('\t') {
            Some(pair) => pair,
            None => continue,
        };
        let mut fields = metadata.split(' ');
        let (Some(mode), Some(kind), Some(oid), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if entry_path == path {
            return Ok(Some(TreeEntry {
                mode: mode.to_owned(),
                kind: kind.to_owned(),
                oid: oid.to_owned(),
                path: entry_path.to_owned(),
            }));
        }
    }
    Ok(None)
}

/// The full ids of every object one hex prefix names, whatever its kind.
///
/// The prefix is resolved as an object prefix (`git rev-parse --disambiguate`),
/// never as a revision: a branch or tag whose name happens to be hex digits is not
/// an object id and names nothing here. Every object kind is listed, so a prefix
/// shared by a commit and a blob names two objects and not one; a caller that needs
/// an unambiguous id must therefore require exactly one entry here, not one entry of
/// the kind it hoped for. A prefix Git cannot read names no object at all. Hex
/// digits are case-insensitive, as they are to Git itself.
pub fn objects(repo: &Path, prefix: &str) -> Result<Vec<String>, Error> {
    let output = Command::new("git")
        .arg("--no-replace-objects")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", &format!("--disambiguate={prefix}")])
        .output()?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    let listing = String::from_utf8(output.stdout).map_err(|_| Error::Git {
        command: format!("git rev-parse --disambiguate={prefix}"),
        stderr: "output is not valid UTF-8".to_owned(),
    })?;
    let mut ids: Vec<String> = listing
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// The parents of `commit`, in Git's own order; empty for a root commit.
///
/// This is a commit's lineage and nothing else: it says which commits a merge
/// integrates, never whether the result is equivalent to anything. A caller that
/// needs a commit's shape — a merge has more than one parent — asks here instead of
/// inferring it from an id.
pub fn parents(repo: &Path, commit: &str) -> Result<Vec<String>, Error> {
    let listing = git_text(
        repo,
        &[
            "rev-list",
            "--no-walk",
            "--parents",
            "--end-of-options",
            commit,
        ],
    )?;
    let mut fields = listing.split_whitespace();
    let Some(named) = fields.next() else {
        return Ok(Vec::new());
    };
    if named != commit {
        return Err(Error::Git {
            command: format!("git rev-list --no-walk --parents {commit}"),
            stderr: format!("asked for `{commit}` and Git answered about `{named}`"),
        });
    }
    Ok(fields.map(str::to_owned).collect())
}

/// Whether `ancestor` is reachable from `descendant`; a commit reaches itself.
///
/// Asked of Git (`git merge-base --is-ancestor`), so the answer is one commit's
/// position in this repository's history rather than a comparison of ids. A
/// revision Git cannot read is an error, never a "no".
pub fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool, Error> {
    let output = Command::new("git")
        .arg("--no-replace-objects")
        .arg("-C")
        .arg(repo)
        .args([
            "merge-base",
            "--is-ancestor",
            "--end-of-options",
            ancestor,
            descendant,
        ])
        .output()?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Error::Git {
            command: format!("git merge-base --is-ancestor {ancestor} {descendant}"),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        }),
    }
}

/// The object hash Git gives `bytes` in this repository, without writing the object.
///
/// `git hash-object --stdin` is the repository's own hash algorithm, so this code
/// carries no second hashing implementation and matches whatever object format the
/// repository uses. The bytes travel on standard input, never on a command line.
pub fn hash_object(repo: &Path, bytes: &[u8]) -> Result<String, Error> {
    let mut child = Command::new("git")
        .arg("--no-replace-objects")
        .arg("-C")
        .arg(repo)
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .expect("standard input is piped")
        .write_all(bytes)?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(Error::Git {
            command: "git hash-object --stdin".to_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    String::from_utf8(output.stdout)
        .map(|hash| hash.trim().to_owned())
        .map_err(|_| Error::Git {
            command: "git hash-object --stdin".to_owned(),
            stderr: "output is not valid UTF-8".to_owned(),
        })
}

/// One `--name-status` record: how a path changed and the rename it came from.
type ChangeRecord = (DeltaChange, String, Option<String>);

fn parse_name_status(output: &[u8]) -> Result<Vec<ChangeRecord>, Error> {
    let tokens = split_tokens(output);
    let mut changes = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let status = tokens[index];
        index += 1;
        if status.is_empty() {
            continue;
        }
        let status = std::str::from_utf8(status)
            .map_err(|_| invalid_diff("file status is not valid UTF-8"))?;
        let first = next_token(&tokens, &mut index)?;
        match status.as_bytes().first().copied() {
            Some(b'A') => changes.push((DeltaChange::Added, first, None)),
            Some(b'D') => changes.push((DeltaChange::Deleted, first, None)),
            Some(b'M') | Some(b'T') => changes.push((DeltaChange::Modified, first, None)),
            Some(b'R') => {
                let path = next_token(&tokens, &mut index)?;
                changes.push((DeltaChange::Renamed, path, Some(first)));
            }
            _ => {
                return Err(invalid_diff(format!("unexpected file status `{status}`")));
            }
        }
    }
    Ok(changes)
}

/// One `--numstat` record; a binary file carries no counts.
type CountRecord = (Option<u64>, Option<u64>, Option<String>);

fn parse_numstat(output: &[u8]) -> Result<BTreeMap<String, CountRecord>, Error> {
    let tokens = split_tokens(output);
    let mut counts = BTreeMap::new();
    let mut index = 0;
    while index < tokens.len() {
        let record = tokens[index];
        index += 1;
        if record.is_empty() {
            continue;
        }
        let record = std::str::from_utf8(record)
            .map_err(|_| invalid_diff("line count record is not valid UTF-8"))?;
        let mut fields = record.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err(invalid_diff(format!(
                "malformed line count record `{record}`"
            )));
        };
        let counts_pair = parse_counts(added, deleted)?;
        let (path, previous_path) = if path.is_empty() {
            let previous = next_token(&tokens, &mut index)?;
            let path = next_token(&tokens, &mut index)?;
            (path, Some(previous))
        } else {
            (path.to_owned(), None)
        };
        let record = (counts_pair.0, counts_pair.1, previous_path);
        if counts.insert(path, record).is_some() {
            return Err(invalid_diff("duplicate line count path"));
        }
    }
    Ok(counts)
}

fn parse_counts(added: &str, deleted: &str) -> Result<(Option<u64>, Option<u64>), Error> {
    match (added, deleted) {
        ("-", "-") => Ok((None, None)),
        ("-", _) | (_, "-") => Err(invalid_diff("only one side of a binary count is absent")),
        _ => {
            let added = added
                .parse()
                .map_err(|_| invalid_diff(format!("added line count `{added}` is not a number")))?;
            let deleted = deleted.parse().map_err(|_| {
                invalid_diff(format!("deleted line count `{deleted}` is not a number"))
            })?;
            Ok((Some(added), Some(deleted)))
        }
    }
}

fn split_tokens(output: &[u8]) -> Vec<&[u8]> {
    output.split(|byte| *byte == 0).collect()
}

fn next_token(tokens: &[&[u8]], index: &mut usize) -> Result<String, Error> {
    let token = tokens
        .get(*index)
        .ok_or_else(|| invalid_diff("diff record ends before its path"))?;
    *index += 1;
    std::str::from_utf8(token)
        .map(str::to_owned)
        .map_err(|_| invalid_diff("diff path is not valid UTF-8"))
}

fn invalid_diff(detail: impl Into<String>) -> Error {
    Error::InvalidDiffOutput {
        detail: detail.into(),
    }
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

fn git_output_owned(repo: &Path, args: &[String]) -> Result<Vec<u8>, Error> {
    let borrowed = args.iter().map(String::as_str).collect::<Vec<_>>();
    git_output(repo, &borrowed)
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
