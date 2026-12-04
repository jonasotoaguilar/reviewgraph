//! Git boundary for repository identity: the common directory, the checked-out
//! branch and commit ids. The worktree is only the execution context; the store
//! is keyed by the common directory every linked worktree shares.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::Error;

/// Absolute path reported by `git rev-parse --git-common-dir`, canonically resolved.
pub(crate) fn common_dir(repo: &Path) -> Result<PathBuf, Error> {
    let command = "git rev-parse --path-format=absolute --git-common-dir";
    let output = run(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    if !output.status.success() {
        return Err(git_failure(command, &output));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| Error::Git {
            command: command.to_owned(),
            stderr: "output is not valid UTF-8".to_owned(),
        })?
        .trim_end_matches(['\n', '\r'])
        .to_owned();
    Ok(std::fs::canonicalize(PathBuf::from(text))?)
}

/// Full symbolic name of the branch checked out at `repo`, or `None` when detached.
/// Whether `HEAD` is detached, so a caller can say so instead of guessing.
pub(crate) fn detached_head(repo: &Path) -> Result<bool, Error> {
    let output = run(repo, &["symbolic-ref", "-q", "HEAD"])?;
    Ok(!output.status.success())
}

pub(crate) fn current_branch(repo: &Path) -> Result<Option<String>, Error> {
    let output = run(repo, &["symbolic-ref", "--quiet", "HEAD"])?;
    if !output.status.success() {
        // `--quiet` makes a detached HEAD the only expected failure here; the
        // common directory was already resolved, so the path is a repository.
        return Ok(None);
    }
    let text = String::from_utf8(output.stdout).map_err(|_| Error::Git {
        command: "git symbolic-ref --quiet HEAD".to_owned(),
        stderr: "output is not valid UTF-8".to_owned(),
    })?;
    Ok(Some(text.trim_end_matches(['\n', '\r']).to_owned()))
}

/// Resolve a revision expression to a full object id, or `None` when it does not resolve.
pub(crate) fn rev_parse(repo: &Path, spec: &str) -> Result<Option<String>, Error> {
    let output = run(repo, &["rev-parse", "--verify", "--end-of-options", spec])?;
    if !output.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8(output.stdout).map_err(|_| Error::Git {
        command: format!("git rev-parse --verify {spec}"),
        stderr: "output is not valid UTF-8".to_owned(),
    })?;
    Ok(Some(text.trim_end_matches(['\n', '\r']).to_owned()))
}

/// Value of one Git configuration key, or `None` when the key is unset.
pub(crate) fn config_value(repo: &Path, key: &str) -> Result<Option<String>, Error> {
    let output = run(repo, &["config", "--get", key])?;
    if !output.status.success() {
        // `git config --get` exits 1 for an unset key; anything else is a failure.
        if output.status.code() == Some(1) {
            return Ok(None);
        }
        return Err(git_failure(&format!("git config --get {key}"), &output));
    }
    let text = String::from_utf8(output.stdout).map_err(|_| Error::Git {
        command: format!("git config --get {key}"),
        stderr: "output is not valid UTF-8".to_owned(),
    })?;
    Ok(Some(text.trim_end_matches(['\n', '\r']).to_owned()))
}

/// Absolute directory Git runs hooks from, honouring `core.hooksPath`.
pub(crate) fn hooks_path(repo: &Path) -> Result<PathBuf, Error> {
    let command = "git rev-parse --path-format=absolute --git-path hooks";
    let output = run(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-path", "hooks"],
    )?;
    if !output.status.success() {
        return Err(git_failure(command, &output));
    }
    let text = String::from_utf8(output.stdout).map_err(|_| Error::Git {
        command: command.to_owned(),
        stderr: "output is not valid UTF-8".to_owned(),
    })?;
    Ok(PathBuf::from(text.trim_end_matches(['\n', '\r'])))
}

/// Every commit reachable from the repository's refs, as Git reports them now.
///
/// Only refs that already exist locally are read: this neither fetches nor
/// changes a ref or a commit. `HEAD` is deliberately excluded: a commit that
/// exists only on a detached HEAD is not on any branch, so recording it would
/// claim history that a later checkout silently marks gone. The commits are
/// deduplicated and sorted, so a caller records each one once in a stable order.
pub(crate) fn reachable_commits(repo: &Path) -> Result<BTreeSet<String>, Error> {
    let command = "git rev-list --branches --tags --remotes";
    let output = run(repo, &["rev-list", "--branches", "--tags", "--remotes"])?;
    if !output.status.success() {
        return Err(git_failure(command, &output));
    }
    let text = String::from_utf8(output.stdout).map_err(|_| Error::Git {
        command: command.to_owned(),
        stderr: "output is not valid UTF-8".to_owned(),
    })?;
    Ok(text
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

fn run(repo: &Path, args: &[&str]) -> Result<Output, Error> {
    Command::new("git")
        .arg("--no-replace-objects")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(Error::Io)
}

fn git_failure(command: &str, output: &Output) -> Error {
    Error::Git {
        command: command.to_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    }
}
