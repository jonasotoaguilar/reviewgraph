//! The single-writer lease and the stop request of the repository daemon.
//!
//! One daemon writes one repository: the lease is a file inside the store
//! directory held with an operating-system file lock for as long as the daemon
//! runs, so a second start is refused instead of running a second writer and a
//! lease left behind by a process that died is reclaimed rather than blocking a
//! start forever -- the kernel drops the lock with its process.
//!
//! Stopping is a request addressed to one process id: the running daemon
//! finishes the pass it is in, sees the request, removes it and exits, and a
//! request left over from an earlier daemon is never mistaken for one addressed
//! to this one. What has to outlive the process is recorded in the store, not
//! here: see [`crate::Database::record_daemon_start`] and its neighbours.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::Error;

/// File inside the store directory that carries the single-writer lease.
const LEASE_FILE: &str = "daemon.lock";

/// Whether a process id names a running process.
///
/// Two limits are known and accepted. A pid says a process exists, not that it
/// holds this lease, so a reused pid can make a stale record look current
/// during the brief publication window. And where the platform exposes no
/// cheap answer the pid is trusted outright, because a wrong "dead" verdict
/// would hide a live daemon, which is worse than a stale one.
fn is_alive(pid: u32) -> bool {
    let processes = Path::new("/proc");
    if !processes.is_dir() {
        return true;
    }
    let stat = processes.join(pid.to_string()).join("stat");
    let Ok(stat) = fs::read_to_string(&stat) else {
        return false;
    };
    // The state follows the parenthesised command name, which may itself contain
    // spaces and brackets, so the last `)` is what separates it.
    match stat.rsplit_once(')').map(|(_, rest)| rest.trim_start()) {
        // A zombie has exited and only awaits reaping, so it must never be
        // reported as the lease holder: it cannot be stopped.
        Some(rest) => !matches!(rest.chars().next(), Some('Z') | Some('X') | None),
        None => false,
    }
}

/// How long a reader waits for a new lease holder to publish its pid.
const PID_PUBLISH_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// How often a reader checks whether the pid was published.
const PID_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// File inside the store directory that asks one daemon to stop.
const STOP_FILE: &str = "daemon.stop";

/// File whose modification time wakes a waiting daemon for an extra pass.
///
/// A hook cannot know whether a daemon is running, and must never wait to find
/// out, so it leaves this mark instead: cheap to write, harmless when nobody is
/// listening, and read by the daemon between its interval sleeps.
const WAKE_FILE: &str = "daemon.wake";

/// The daemon coordination files of one repository, resolved once.
#[derive(Debug)]
pub struct DaemonPaths {
    common_dir: PathBuf,
    store: PathBuf,
    lease: PathBuf,
    stop: PathBuf,
    wake: PathBuf,
}

impl DaemonPaths {
    /// Resolve the coordination files of the repository containing `repo`.
    pub fn resolve(repo: &Path) -> Result<Self, Error> {
        let common_dir = crate::git::common_dir(repo)?;
        let store = common_dir.join(crate::STORE_DIRECTORY);
        Ok(Self {
            common_dir,
            lease: store.join(LEASE_FILE),
            stop: store.join(STOP_FILE),
            wake: store.join(WAKE_FILE),
            store,
        })
    }

    /// Ask any listening daemon to reconcile now, and never fail the caller.
    ///
    /// This runs inside someone's commit, so it writes a file and returns; a
    /// store that cannot hold the mark is not worth failing a commit over, and
    /// the next periodic pass covers that case anyway.
    pub fn request_pass(repo: &Path) -> Option<SystemTime> {
        let path = Self::resolve(repo).ok()?.wake;
        let stamp = SystemTime::now();
        let written = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .and_then(|mut file| {
                file.write_all(
                    format!(
                        "{}\n",
                        stamp
                            .duration_since(UNIX_EPOCH)
                            .map(|elapsed| elapsed.as_nanos())
                            .unwrap_or_default()
                    )
                    .as_bytes(),
                )
            });
        written.ok().map(|()| stamp)
    }

    /// When a pass was last requested, if anyone ever asked.
    pub fn wake_stamp(&self) -> Option<SystemTime> {
        fs::metadata(&self.wake)
            .and_then(|metadata| metadata.modified())
            .ok()
    }

    /// Canonical common Git directory the store and the lease belong to.
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    /// What the lease says right now, without holding it.
    pub fn state(&self) -> Result<LeaseState, Error> {
        let mut file = match OpenOptions::new().read(true).write(true).open(&self.lease) {
            Ok(file) => file,
            // No lease file means no daemon has ever taken this repository's
            // lease, so nothing is running.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LeaseState {
                    running: false,
                    pid: None,
                });
            }
            Err(error) => return Err(Error::Io(error)),
        };
        let mut seen = String::new();
        let _ = file.read_to_string(&mut seen);
        file.seek(SeekFrom::Start(0))?;
        match file.try_lock() {
            // Nobody held the lock, so this process may take it: whatever the
            // file says is the leftover of a daemon that has exited.
            Ok(()) => Ok(LeaseState {
                running: false,
                pid: None,
            }),
            Err(std::fs::TryLockError::WouldBlock) => {
                // Locking and publishing the pid are two steps, so a locked
                // lease can still name the daemon before it for a moment. What
                // is there now is therefore not trusted: the reader waits for
                // the file to change, which is how a new holder publishes.
                // A pid whose process no longer exists can only be the daemon
                // before this one, so it is not reported: the reader waits for
                // the live holder to publish instead. A live pid is the holder.
                let mut pid = seen.trim().parse::<u32>().ok().filter(|pid| is_alive(*pid));
                let deadline = std::time::Instant::now() + PID_PUBLISH_WAIT;
                while pid.is_none() && std::time::Instant::now() < deadline {
                    std::thread::sleep(PID_POLL);
                    let mut contents = String::new();
                    let mut retry = OpenOptions::new().read(true).open(&self.lease)?;
                    if retry.read_to_string(&mut contents).is_ok() {
                        pid = contents
                            .trim()
                            .parse::<u32>()
                            .ok()
                            .filter(|pid| is_alive(*pid));
                    }
                }
                Ok(LeaseState { running: true, pid })
            }
            Err(std::fs::TryLockError::Error(error)) => Err(Error::Io(error)),
        }
    }

    /// Take the repository's lease, or report the daemon that holds it.
    pub fn acquire(&self) -> Result<Lease, Error> {
        crate::create_owner_only(&self.store)?;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&self.lease)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                // A starter that loses writes nothing: the winner may have
                // published its pid already, and putting back what this process
                // saw before the attempt would erase it.
                let mut contents = String::new();
                let pid = match file.read_to_string(&mut contents) {
                    Ok(_) => contents.trim().parse().ok(),
                    Err(_) => None,
                };
                return Err(Error::DaemonRunning { pid });
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(Error::Io(error)),
        }
        let pid = std::process::id();
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(format!("{pid}\n").as_bytes())?;
        file.flush()?;
        Ok(Lease {
            // Kept open: closing the file is what releases the lock, so the
            // lease lasts exactly as long as the daemon process.
            file,
            pid,
        })
    }

    /// Ask the daemon `pid` to finish its pass and exit.
    pub fn request_stop(&self, pid: u32) -> Result<(), Error> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&self.stop)?;
        file.write_all(format!("{pid}\n").as_bytes())?;
        Ok(())
    }

    /// Whether `pid` has been asked to stop and has not observed it yet.
    ///
    /// A request addressed to another process, or one that cannot be read right
    /// now, is not a request to this one: the daemon asks again on its next poll
    /// instead of mistaking a leftover for its own.
    pub fn stop_requested(&self, pid: u32) -> bool {
        match std::fs::read_to_string(&self.stop) {
            Ok(text) => text.trim().parse::<u32>() == Ok(pid),
            Err(_) => false,
        }
    }

    /// Remove the stop request this daemon has just observed.
    pub fn clear_stop(&self) -> Result<(), Error> {
        match std::fs::remove_file(&self.stop) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(Error::Io(error)),
        }
    }
}

/// What a repository's daemon lease says right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseState {
    /// True when a live process holds the lease.
    pub running: bool,
    /// Process id the holder recorded, when it recorded one.
    pub pid: Option<u32>,
}

/// The single-writer lease of one repository, held until it is dropped.
#[derive(Debug)]
pub struct Lease {
    /// Held open so the operating-system lock outlives every pass.
    #[allow(dead_code)]
    file: File,
    pid: u32,
}

impl Lease {
    /// Process id this lease records.
    pub fn pid(&self) -> u32 {
        self.pid
    }
}
