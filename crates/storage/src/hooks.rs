//! Reversible installation of the Git hooks ReviewGraph dispatches through.
//!
//! Git runs exactly one file per hook name, so installing reviewgraph means
//! taking that name for a dispatcher. A hook that was already there is never
//! overwritten: it is preserved under a recorded name and the dispatcher chains
//! to it when it is executable, so the user's hook keeps running. Uninstall
//! removes the dispatcher, puts the preserved file back and removes the record,
//! restoring the directory to exactly what it held before.
//!
//! Only Git's default hook directory is managed. This build never writes
//! `core.hooksPath` and reports any other layout as unsupported instead of
//! guessing where Git looks.
//!
//! The dispatcher records one durable event and never fails the Git command that
//! ran it: a recording failure is appended to a log beside the store. It starts
//! no model and opens no network.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::error::Error;
use crate::git;
use crate::{Database, RecordedEvent, create_owner_only, cutoff_text_for};

/// The hook names this build installs a dispatcher for.
const MANAGED_HOOKS: [&str; 1] = [POST_COMMIT];

/// The hook that observes a commit Git has just created.
pub const POST_COMMIT: &str = "post-commit";

/// Suffix of the name a pre-existing hook is preserved under.
const CHAINED_SUFFIX: &str = ".reviewgraph-chained";

/// Text every hook file this build wrote carries; anything else is a foreign hook.
const MARKER: &str = "# Managed by reviewgraph";

/// The install record, inside the store directory.
const RECORD_FILE: &str = "hooks.record";

/// The first line of the install record, so a foreign file is never parsed as one.
const RECORD_VERSION: &str = "reviewgraph-hooks 1";

/// The log of hook failures, inside the store directory.
const LOG_FILE: &str = "hooks.log";

/// Whether this build can manage the repository's hook layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookLayout {
    /// Git's default hook directory, which reviewgraph manages.
    Managed,
    /// A layout reviewgraph reports instead of modifying.
    Unsupported {
        /// Why the layout is not managed.
        reason: String,
    },
}

/// What one managed hook path holds right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookState {
    /// Nothing is installed under that name.
    Absent,
    /// A hook that predates reviewgraph, which install would chain.
    Foreign,
    /// The reviewgraph dispatcher, chaining nothing.
    Installed,
    /// The reviewgraph dispatcher, chaining a preserved hook.
    Chained,
    /// Something is there that cannot be managed reversibly.
    Conflict {
        /// What is inconsistent and why it is not managed.
        reason: String,
    },
}

/// One hook name this build manages, and what its path holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedHook {
    /// Hook name, e.g. `post-commit`.
    pub name: &'static str,
    /// Absolute path Git runs for that name.
    pub path: PathBuf,
    /// What the path holds right now.
    pub state: HookState,
    /// The preserved hook the dispatcher chains to, when it chains one.
    pub chained: Option<PathBuf>,
}

/// What the hooks of one repository look like.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookStatus {
    /// Canonical common Git directory of the repository.
    pub repository: PathBuf,
    /// Directory Git runs hooks from.
    pub hooks_dir: PathBuf,
    /// Whether that directory is managed.
    pub layout: HookLayout,
    /// The install record, existing or not.
    pub record: PathBuf,
    /// Every managed hook name, in install order.
    pub hooks: Vec<ManagedHook>,
}

/// Install the dispatcher, chaining a hook that already exists.
pub fn install(repo: &Path) -> Result<HookStatus, Error> {
    let resolved = resolve(repo)?;
    let hooks_dir = resolved.managed()?.to_path_buf();
    if !hooks_dir.is_dir() {
        return Err(Error::HooksUnsupported {
            reason: format!("hook directory `{}` does not exist", hooks_dir.display()),
        });
    }

    let store = crate::store_directory(repo)?;
    create_owner_only(&store)?;
    let mut record = Record::load(&store)?;
    let binary = std::env::current_exe()?;
    let binary = fs::canonicalize(&binary).unwrap_or(binary);

    // Every path is validated before anything is written, so a conflict leaves
    // the directory untouched instead of half installed.
    let plans = MANAGED_HOOKS
        .iter()
        .map(|name| plan(&hooks_dir, name, record.get(name)))
        .collect::<Result<Vec<_>, _>>()?;

    // The record is published before the directory is touched. Preparing it
    // first means a store that cannot hold the record fails here, with the
    // hooks still exactly as they were, instead of stranding a dispatcher that
    // no record can describe and no uninstall can undo.
    for plan in &plans {
        record.set(plan.name, plan.chained.clone());
    }
    record.prepare(&store)?;

    let mut applied: Vec<&Plan> = Vec::new();
    for plan in &plans {
        let chained_path = plan.chained.as_ref().map(|name| hooks_dir.join(name));
        let outcome = (|| -> Result<(), Error> {
            if let Some(foreign) = &plan.foreign {
                fs::rename(
                    foreign,
                    chained_path
                        .as_deref()
                        .expect("a plan that preserves a hook names its file"),
                )?;
            }
            write_hook(
                &plan.path,
                &dispatcher(&binary, plan.name, chained_path.as_deref()),
            )
        })();
        if let Err(error) = outcome {
            // Undo what this attempt changed, so a failed install leaves the
            // hook directory as it was found.
            for done in applied {
                let _ = fs::remove_file(&done.path);
                if let (Some(foreign), Some(chained)) =
                    (done.foreign.as_ref(), done.chained.as_ref())
                {
                    let _ = fs::rename(foreign, hooks_dir.join(chained));
                }
            }
            let _ = fs::remove_file(store.join(format!("{RECORD_FILE}.new")));
            return Err(error);
        }
        applied.push(plan);
    }
    record.publish(&store)?;

    status(repo)
}

/// Report what is installed, what is chained and what conflicts.
///
/// A layout this build must not modify is reported, not rejected: asking what
/// the hooks look like is not a failure.
pub fn status(repo: &Path) -> Result<HookStatus, Error> {
    let layout = resolve(repo)?;
    let store = crate::store_directory(repo)?;
    let record = Record::load(&store)?;
    let mut hooks = Vec::new();
    if matches!(layout.layout, HookLayout::Managed) {
        for name in MANAGED_HOOKS {
            hooks.push(hook_state(&layout.hooks_dir, name, record.get(name))?);
        }
    }
    Ok(HookStatus {
        repository: git::common_dir(repo)?,
        hooks_dir: layout.hooks_dir,
        layout: layout.layout,
        record: store.join(RECORD_FILE),
        hooks,
    })
}

/// Remove the dispatcher and restore every hook it replaced.
///
/// Uninstalling a repository whose hooks were never installed changes nothing.
/// A hook path that is no longer what the install record describes is reported
/// as a conflict and left in place rather than deleted.
pub fn uninstall(repo: &Path) -> Result<HookStatus, Error> {
    let resolved = resolve(repo)?;
    let hooks_dir = resolved.managed()?.to_path_buf();
    let store = crate::store_directory(repo)?;
    let record = Record::load(&store)?;
    let record_path = store.join(RECORD_FILE);

    // Validate every recorded hook before restoring anything.
    for name in MANAGED_HOOKS {
        let Some(entry) = record.get(name) else {
            continue;
        };
        let path = hooks_dir.join(name);
        match occupant(&path)? {
            Occupant::Ours => {
                if let Some(chained) = &entry.chained
                    && !hooks_dir.join(chained).exists()
                {
                    return Err(conflict(
                        name,
                        format!(
                            "the hook it chained, `{}`, is missing",
                            hooks_dir.join(chained).display()
                        ),
                    ));
                }
            }
            Occupant::Missing => {
                return Err(conflict(
                    name,
                    format!("the installed hook `{}` is missing", path.display()),
                ));
            }
            Occupant::Foreign => {
                return Err(conflict(
                    name,
                    format!(
                        "`{}` no longer holds the hook reviewgraph installed",
                        path.display()
                    ),
                ));
            }
        }
    }

    for name in MANAGED_HOOKS {
        let Some(entry) = record.get(name) else {
            continue;
        };
        let path = hooks_dir.join(name);
        fs::remove_file(&path)?;
        if let Some(chained) = &entry.chained {
            fs::rename(hooks_dir.join(chained), &path)?;
        }
    }
    match fs::remove_file(&record_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::Io(error)),
    }

    status(repo)
}

/// Record the event a `post-commit` hook observes: the commit `HEAD` names now.
///
/// Recording the same commit twice stores one row and reports the repeat as a
/// duplicate, so an overlapping hook invocation does not become a second event.
pub fn record_post_commit(repo: &Path) -> Result<RecordedEvent, Error> {
    let commit =
        git::rev_parse(repo, "HEAD^{commit}")?.ok_or_else(|| Error::RevisionNotCommit {
            rev: "HEAD".to_owned(),
        })?;
    // A hook runs inside someone's `git commit`, so it must not spend the normal
    // write timeout waiting for a store that another process holds. Failing fast
    // is correct here: reconciliation recovers the event from Git itself.
    let mut database = Database::open_for_hook(repo)?;
    database.record_event(POST_COMMIT, &commit)
}

/// Append one hook failure to the log beside the store.
///
/// This is the only place a hook failure is allowed to surface, because the
/// Git command that ran the hook must not fail. Reconciliation reads the same
/// durable state later, so a lost recording is recovered instead of lost.
pub fn log_failure(repo: &Path, message: &str) -> Result<PathBuf, Error> {
    let store = crate::store_directory(repo)?;
    let one_line = message.replace(['\n', '\r'], " ");
    let line = format!("{} {one_line}\n", cutoff_text_for(SystemTime::now()));
    let mut first_error = None;
    // The store may itself be the thing that failed, so the log falls back to
    // the common Git directory. A failure that cannot be written down anywhere
    // is the one case a hook cannot report.
    for candidate in [
        store.join(LOG_FILE),
        crate::git::common_dir(repo)?.join(LOG_FILE),
    ] {
        let directory = candidate
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| store.clone());
        let attempt = create_owner_only(&directory).and_then(|()| {
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&candidate)?;
            file.write_all(line.as_bytes())?;
            Ok(candidate.clone())
        });
        match attempt {
            Ok(path) => return Ok(path),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    Err(first_error.expect("at least one log location was attempted"))
}

/// A repository's hook directory and whether this build may manage it.
struct Layout {
    hooks_dir: PathBuf,
    layout: HookLayout,
}

impl Layout {
    /// The managed hook directory, or the failure that says why it is not managed.
    fn managed(&self) -> Result<&Path, Error> {
        match &self.layout {
            HookLayout::Managed => Ok(&self.hooks_dir),
            HookLayout::Unsupported { reason } => Err(Error::HooksUnsupported {
                reason: reason.clone(),
            }),
        }
    }
}

fn resolve(repo: &Path) -> Result<Layout, Error> {
    match git::config_value(repo, "core.hooksPath")? {
        None => Ok(Layout {
            hooks_dir: git::common_dir(repo)?.join("hooks"),
            layout: HookLayout::Managed,
        }),
        Some(value) => Ok(Layout {
            hooks_dir: git::hooks_path(repo)?,
            layout: HookLayout::Unsupported {
                reason: format!(
                    "core.hooksPath is set to `{value}` and reviewgraph never changes it"
                ),
            },
        }),
    }
}

/// What one install will do to one hook name, decided before any write.
struct Plan {
    name: &'static str,
    path: PathBuf,
    /// Name of the preserved hook this install chains to, when it chains one.
    chained: Option<String>,
    /// Path of the foreign hook to preserve, when one is in the way.
    foreign: Option<PathBuf>,
}

fn plan(hooks_dir: &Path, name: &'static str, entry: Option<&RecordEntry>) -> Result<Plan, Error> {
    let path = hooks_dir.join(name);
    let chained_name = format!("{name}{CHAINED_SUFFIX}");
    let chained_path = hooks_dir.join(&chained_name);
    match (entry, occupant(&path)?) {
        (Some(entry), Occupant::Ours) => {
            if entry.chained.is_some() && !chained_path.exists() {
                return Err(conflict(
                    name,
                    format!(
                        "the hook it chains, `{}`, is missing",
                        chained_path.display()
                    ),
                ));
            }
            Ok(Plan {
                name,
                path,
                chained: entry.chained.clone(),
                foreign: None,
            })
        }
        (Some(_), _) => Err(conflict(
            name,
            format!(
                "reviewgraph recorded an install but `{}` does not hold its dispatcher",
                path.display()
            ),
        )),
        (None, Occupant::Ours) => Err(conflict(
            name,
            format!(
                "`{}` holds a reviewgraph dispatcher that no install recorded",
                path.display()
            ),
        )),
        (None, Occupant::Missing) if chained_path.exists() => Err(conflict(
            name,
            format!(
                "`{}` exists but no install recorded it",
                chained_path.display()
            ),
        )),
        (None, Occupant::Missing) => Ok(Plan {
            name,
            path,
            chained: None,
            foreign: None,
        }),
        (None, Occupant::Foreign) => {
            if chained_path.exists() {
                return Err(conflict(
                    name,
                    format!("`{}` already exists", chained_path.display()),
                ));
            }
            Ok(Plan {
                name,
                path: path.clone(),
                chained: Some(chained_name),
                foreign: Some(path),
            })
        }
    }
}

/// What is stored at one hook path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Occupant {
    Missing,
    Ours,
    Foreign,
}

fn occupant(path: &Path) -> Result<Occupant, Error> {
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Occupant::Missing),
        Err(error) => return Err(Error::Io(error)),
    }
    let mut head = Vec::new();
    match fs::File::open(path) {
        Ok(file) => {
            file.take(1024).read_to_end(&mut head)?;
        }
        // A path that exists but cannot be read is not a hook this build wrote,
        // and a hook it did not write is never overwritten.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Occupant::Foreign);
        }
        Err(error) => return Err(Error::Io(error)),
    }
    if String::from_utf8_lossy(&head).contains(MARKER) {
        Ok(Occupant::Ours)
    } else {
        Ok(Occupant::Foreign)
    }
}

/// The state of one managed hook name, derived from the files and the record.
fn hook_state(
    hooks_dir: &Path,
    name: &'static str,
    entry: Option<&RecordEntry>,
) -> Result<ManagedHook, Error> {
    let path = hooks_dir.join(name);
    let chained_name = format!("{name}{CHAINED_SUFFIX}");
    let chained_path = hooks_dir.join(&chained_name);
    let occupied = occupant(&path)?;
    let chained_exists = chained_path.exists();
    let (state, chained) = match (entry, occupied) {
        (None, Occupant::Missing | Occupant::Foreign) if chained_exists => (
            HookState::Conflict {
                reason: format!(
                    "`{}` exists but no install recorded it",
                    chained_path.display()
                ),
            },
            None,
        ),
        (None, Occupant::Missing) => (HookState::Absent, None),
        (None, Occupant::Foreign) => (HookState::Foreign, None),
        (None, Occupant::Ours) => (
            HookState::Conflict {
                reason: "the dispatcher is installed without an install record".to_owned(),
            },
            None,
        ),
        (Some(_), Occupant::Missing) => (
            HookState::Conflict {
                reason: format!("the installed hook `{}` is missing", path.display()),
            },
            None,
        ),
        (Some(_), Occupant::Foreign) => (
            HookState::Conflict {
                reason: format!(
                    "`{}` no longer holds the hook reviewgraph installed",
                    path.display()
                ),
            },
            None,
        ),
        (Some(entry), Occupant::Ours) => match (&entry.chained, chained_exists) {
            (Some(_), true) => (HookState::Chained, Some(chained_path)),
            (Some(_), false) => (
                HookState::Conflict {
                    reason: format!(
                        "the hook it chains, `{}`, is missing",
                        chained_path.display()
                    ),
                },
                None,
            ),
            (None, true) => (
                HookState::Conflict {
                    reason: format!(
                        "`{}` is present but no install recorded chaining it",
                        chained_path.display()
                    ),
                },
                None,
            ),
            (None, false) => (HookState::Installed, None),
        },
    };
    Ok(ManagedHook {
        name,
        path,
        state,
        chained,
    })
}

/// The dispatcher written under a managed hook name.
///
/// It records one event, then runs the preserved hook when there is one and it
/// is executable, and finally exits with that hook's status. Recording never
/// changes the exit status, so a broken store cannot fail the Git command.
fn dispatcher(binary: &Path, name: &str, chained: Option<&Path>) -> String {
    let mut script = String::new();
    script.push_str("#!/bin/sh\n");
    script.push_str(MARKER);
    script.push_str(&format!(
        ": records one `{name}` event and never fails the Git command.\n"
    ));
    script.push_str(MARKER);
    script.push_str(": remove this file with `reviewgraph hooks uninstall`.\n");
    script.push_str(&format!(
        "{} hooks record --kind {name} >/dev/null 2>&1 || true\n",
        quote(binary)
    ));
    script.push_str("status=0\n");
    if let Some(chained) = chained {
        script.push_str(&format!(
            "if [ -x {chained} ]; then\n    {chained} \"$@\"\n    status=$?\nfi\n",
            chained = quote(chained)
        ));
    }
    script.push_str("exit \"$status\"\n");
    script
}

/// One path as a single shell word, whatever characters it holds.
fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

fn write_hook(path: &Path, contents: &str) -> Result<(), Error> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o755)
        .open(path)?;
    file.write_all(contents.as_bytes())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn conflict(hook: &str, reason: String) -> Error {
    Error::HooksConflict {
        hook: hook.to_owned(),
        reason,
    }
}

/// What one install recorded about one hook name.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordEntry {
    hook: String,
    /// Name of the preserved hook the dispatcher chains to, when it chains one.
    chained: Option<String>,
}

/// The prior state of every hook an install touched.
#[derive(Debug, Default)]
struct Record {
    entries: Vec<RecordEntry>,
}

impl Record {
    fn load(store: &Path) -> Result<Self, Error> {
        let path = store.join(RECORD_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(Error::Io(error)),
        };
        Self::parse(&path, &text)
    }

    fn parse(path: &Path, text: &str) -> Result<Self, Error> {
        let unusable = |reason: &str| Error::HooksRecord {
            path: path.to_path_buf(),
            reason: reason.to_owned(),
        };
        let mut lines = text.lines();
        if lines.next() != Some(RECORD_VERSION) {
            return Err(unusable("it does not start with a record this build wrote"));
        }
        let mut entries = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            let ["hook", hook, chained] = fields[..] else {
                return Err(unusable("a line is not `hook <name> <chained>`"));
            };
            entries.push(RecordEntry {
                hook: hook.to_owned(),
                chained: (chained != "-").then(|| chained.to_owned()),
            });
        }
        Ok(Self { entries })
    }

    fn get(&self, hook: &str) -> Option<&RecordEntry> {
        self.entries.iter().find(|entry| entry.hook == hook)
    }

    fn set(&mut self, hook: &str, chained: Option<String>) {
        match self.entries.iter_mut().find(|entry| entry.hook == hook) {
            Some(entry) => entry.chained = chained,
            None => self.entries.push(RecordEntry {
                hook: hook.to_owned(),
                chained,
            }),
        }
    }

    /// Write the pending record, leaving the published one untouched.
    ///
    /// This is the step that can fail for store reasons, so callers run it
    /// before mutating anything they may need to undo.
    fn prepare(&self, store: &Path) -> Result<(), Error> {
        let mut text = format!("{RECORD_VERSION}\n");
        for entry in &self.entries {
            text.push_str(&format!(
                "hook\t{}\t{}\n",
                entry.hook,
                entry.chained.as_deref().unwrap_or("-")
            ));
        }
        let pending = store.join(format!("{RECORD_FILE}.new"));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&pending)?;
        file.write_all(text.as_bytes())?;
        fs::set_permissions(&pending, fs::Permissions::from_mode(0o600))?;
        drop(file);
        Ok(())
    }

    /// Publish the pending record written by [`Record::prepare`].
    fn publish(&self, store: &Path) -> Result<(), Error> {
        fs::rename(
            store.join(format!("{RECORD_FILE}.new")),
            store.join(RECORD_FILE),
        )?;
        Ok(())
    }
}
