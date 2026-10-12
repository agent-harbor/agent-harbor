// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-scoped HostFs backstore directories and the leases that make
//! them reclaimable.
//!
//! # Why a HostFs backstore is process-scoped
//!
//! A HostFs backstore is **not** durable state. `HostFsBackend` names its
//! content blobs from an in-memory counter that starts at 1 in every
//! process (`storage.rs`, `content_path`), and every piece of metadata
//! that maps an overlay path to a blob lives in the owning `FsCore`'s
//! memory. Once the process that created a backstore is gone, nothing can
//! ever read that directory again — and a second process pointed at the
//! same directory would overwrite the first one's blobs. So the only
//! correct lifetime for a backstore directory is the lifetime of the
//! process (or processes) using it.
//!
//! # The leak this module closes
//!
//! Before this module, nothing tied a backstore directory to that
//! lifetime:
//!
//! - The interpose sandbox backstore (`ah sandbox` on Windows) was a
//!   `tempfile::TempDir`. Its `Drop` never runs when `ah` is killed
//!   (`TerminateProcess`, a nextest timeout, `Ctrl+C` without a handler),
//!   and when it does run it swallows `remove_dir_all` errors — which is
//!   exactly what happens while a just-killed process of the sandbox tree
//!   still holds a file open without `FILE_SHARE_DELETE`.
//! - The WinFsp host's backstore was a fixed per-workspace directory the
//!   host is always `TerminateProcess`-ed out of, so it was never removed
//!   at all — one directory per temp-dir workspace a test ever mounted.
//!
//! `D:\AgentHarbor\agentharborfs-backstores` accumulated 17.5 GB that way
//! in eleven days.
//!
//! # Design: a lease file next to every backstore directory
//!
//! ```text
//! <parent>/<name>/        the backstore root handed to FsCore / the daemon
//! <parent>/<name>.lease   the ownership lease
//! ```
//!
//! Every process that uses `<name>/` holds the lease file open with a
//! **shared** advisory lock ([`std::fs::File::try_lock_shared`] —
//! `LockFileEx` on Windows, `flock(2)` on Unix). The operating system
//! drops such a lock when the holding handle is closed, and closes every
//! handle when the process dies *for any reason*, so "the lock can be
//! taken exclusively" means exactly "no process that ever attached to
//! this backstore is still alive". That is the liveness test the sweep
//! uses, and it is PID-reuse-safe by construction: no process identifier
//! is ever stored or compared. A PID recorded in the lease would be
//! recycled by an unrelated process long before a stale backstore is
//! found; a held lock cannot be inherited by a stranger.
//!
//! - **Creation** ([`SessionBackstore::create_in`]) creates the lease
//!   first, locks it, re-checks that a concurrent sweep did not reclaim it
//!   in the unlocked instant after creation, and only then creates the
//!   directory. A directory therefore never exists without a lease that
//!   was live at the time it was created.
//! - **Additional users** ([`attach`]) — e.g. the `agentharborfs-daemon`
//!   an `ah` session spawns — take their own shared lock, and refuse to
//!   run if they cannot (the lease is being reclaimed) or if the directory
//!   is already gone.
//! - **Teardown** ([`SessionBackstore::close`], also run by `Drop`)
//!   releases the owner's shared lock and tries to take an exclusive one.
//!   Only if that succeeds — nobody else is attached — is the directory
//!   removed, with a bounded retry for handles of just-terminated
//!   processes that the kernel has not finished closing. The lease file is
//!   removed **last**, so a teardown that cannot finish leaves a lease the
//!   next sweep will act on instead of an orphaned directory.
//! - **Reclaim** ([`sweep_stale_sessions`] / [`sweep_backstore_base`])
//!   visits every `*.lease` in a directory, takes each one exclusively
//!   *without blocking*, and removes the directory and then the lease only
//!   when that succeeds. A lease held by anyone is skipped and reported as
//!   live. Directories without a lease are never touched: they may belong
//!   to a build of AgentHarbor that predates leases and is still running.
//!
//! Spec: `specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md`
//! § "Session backstore lifecycle".

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Suffix of the lease file that sits next to every leased backstore
/// directory (`<name>` ↔ `<name>.lease`).
pub const LEASE_SUFFIX: &str = ".lease";

/// Subdirectory of a backstore base that holds the per-session backstores
/// of Windows interpose sandbox sessions (`ah sandbox`).
pub const INTERPOSE_SESSIONS_DIR: &str = "interpose-sessions";

/// Name prefix of an interpose sandbox session backstore.
pub const INTERPOSE_SESSION_PREFIX: &str = "agentharborfs-interpose-backstore-";

/// Infix between the workspace leaf and the random token of a
/// filesystem-host session backstore (`<leaf>-<hash>.host-<token>`).
pub const HOST_SESSION_INFIX: &str = ".host-";

/// How long an owner's teardown keeps retrying removal while handles of
/// just-terminated processes are still being closed by the kernel.
///
/// Termination of a Job Object's processes is asynchronous, and a process
/// that opened a file without `FILE_SHARE_DELETE` (the MSVCRT default)
/// blocks deleting it until its handle table has been run down. Five
/// seconds is two orders of magnitude above what that takes on an idle
/// machine; if it is exceeded the lease is kept and the next sweep
/// finishes the job, so the bound trades latency for nothing but a
/// deferred reclaim.
pub const TEARDOWN_RETRY_BUDGET: Duration = Duration::from_secs(5);

/// Retry budget a sweep spends on one stale backstore. Shorter than the
/// teardown budget: a sweep runs on some *other* session's start-up path.
pub const SWEEP_RETRY_BUDGET: Duration = Duration::from_secs(1);

const MAX_CREATE_ATTEMPTS: usize = 16;

/// A backstore directory owned by this process for as long as the value
/// lives, together with the lease that makes it reclaimable if this
/// process dies before [`SessionBackstore::close`] runs.
#[derive(Debug)]
pub struct SessionBackstore {
    root: PathBuf,
    lease_path: PathBuf,
    lease: Option<File>,
    teardown_budget: Duration,
}

/// What [`SessionBackstore::close`] managed to do.
#[derive(Debug)]
pub enum TeardownOutcome {
    /// The directory and its lease are gone.
    Removed,
    /// Another process still holds the lease, so the directory was left
    /// alone; the sweep that runs after that process exits reclaims it.
    StillInUse,
    /// Removal failed; the lease was kept (unlocked) so the next sweep
    /// retries. Carries the last error.
    Retained(io::Error),
    /// `close` had already run.
    AlreadyClosed,
}

impl SessionBackstore {
    /// Create a new leased backstore directory under `parent`, named
    /// `<prefix><random-token>`.
    ///
    /// `parent` is created if it does not exist. The lease is taken
    /// before the directory exists (see the module docs for why that
    /// ordering is what makes a concurrent sweep safe).
    pub fn create_in(parent: &Path, prefix: &str) -> io::Result<Self> {
        std::fs::create_dir_all(parent)?;
        let mut last_collision: Option<io::Error> = None;
        for _ in 0..MAX_CREATE_ATTEMPTS {
            let name = format!("{prefix}{}", unique_token());
            let root = parent.join(&name);
            let lease_path = parent.join(format!("{name}{LEASE_SUFFIX}"));

            let mut lease = match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&lease_path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    last_collision = Some(error);
                    continue;
                }
                Err(error) => return Err(error),
            };

            // Human-readable provenance, written BEFORE locking: on Windows
            // a shared `LockFileEx` lock denies writes to its range even
            // through the handle that holds it. Never read back by any
            // liveness decision — the lock alone is authoritative.
            let _ = writeln!(
                lease,
                "agentharborfs session backstore lease\nroot={}\npid={}\nexe={}\n",
                root.display(),
                std::process::id(),
                std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(),
            );

            match lease.try_lock_shared() {
                Ok(()) => {}
                // A sweep saw the lease in the instant between creation and
                // locking, found it unlocked, and is reclaiming it (it will
                // delete the name). Leave it to the sweep and pick a new one.
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Error(error)) => {
                    drop(lease);
                    let _ = std::fs::remove_file(&lease_path);
                    return Err(error);
                }
            }

            // The same race, one step later: the sweep may already have
            // finished and removed the name, leaving us locking an unlinked
            // file. A sweep deletes the name only while holding the lock
            // exclusively, which it cannot do while we hold it shared — so
            // if the name is still there now, it stays ours.
            if !lease_path.exists() {
                continue;
            }

            match std::fs::create_dir(&root) {
                Ok(()) => {}
                Err(error) => {
                    // `AlreadyExists` here is a random-token collision with
                    // an unleased directory; anything else is fatal. Either
                    // way our lease must not outlive this attempt.
                    let _ = lease.unlock();
                    drop(lease);
                    let _ = std::fs::remove_file(&lease_path);
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        last_collision = Some(error);
                        continue;
                    }
                    return Err(error);
                }
            }

            return Ok(Self {
                root,
                lease_path,
                lease: Some(lease),
                teardown_budget: TEARDOWN_RETRY_BUDGET,
            });
        }
        Err(last_collision.unwrap_or_else(|| {
            io::Error::other(format!(
                "could not create a leased backstore under {} after {MAX_CREATE_ATTEMPTS} attempts",
                parent.display()
            ))
        }))
    }

    /// The backstore directory to hand to `FsCore` / the daemon.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The lease file; pass it to every other process that will use
    /// [`Self::root`] so it can [`attach`].
    pub fn lease_path(&self) -> &Path {
        &self.lease_path
    }

    /// Override how long [`Self::close`] retries removal. Tests use this
    /// to make "a straggler outlives the budget" cheap to reproduce.
    pub fn with_teardown_budget(mut self, budget: Duration) -> Self {
        self.teardown_budget = budget;
        self
    }

    /// Remove the backstore now, unless another process still uses it.
    ///
    /// Callers must first stop every process they started against the
    /// backstore (and wait for it). Anything this call cannot finish is
    /// left behind *leased but unlocked*, so the next
    /// [`sweep_stale_sessions`] completes it.
    pub fn close(mut self) -> TeardownOutcome {
        self.teardown()
    }

    fn teardown(&mut self) -> TeardownOutcome {
        let Some(lease) = self.lease.take() else {
            return TeardownOutcome::AlreadyClosed;
        };
        // Locks do not upgrade in place, so release ours and ask for an
        // exclusive one. If a sweep grabs it in between, it will do the
        // removal for us; we then report `StillInUse`, which is harmless.
        let _ = lease.unlock();
        match lock_exclusive_within(&lease, self.teardown_budget) {
            Ok(true) => {}
            Ok(false) => return TeardownOutcome::StillInUse,
            Err(error) => return TeardownOutcome::Retained(error),
        }
        match remove_dir_all_within(&self.root, self.teardown_budget) {
            Ok(()) => {
                // Removed while we still hold the lock exclusively, so no
                // attacher can slip in between the directory and the lease.
                let _ = std::fs::remove_file(&self.lease_path);
                TeardownOutcome::Removed
            }
            Err(error) => TeardownOutcome::Retained(error),
        }
    }
}

impl Drop for SessionBackstore {
    fn drop(&mut self) {
        match self.teardown() {
            TeardownOutcome::Removed | TeardownOutcome::AlreadyClosed => {}
            TeardownOutcome::StillInUse => tracing::info!(
                target: "agentharborfs::backstore",
                root = %self.root.display(),
                "session backstore is still attached by another process; \
                 leaving it for the next sweep"
            ),
            TeardownOutcome::Retained(error) => tracing::warn!(
                target: "agentharborfs::backstore",
                root = %self.root.display(),
                error = %error,
                "could not remove session backstore; its lease is kept so the \
                 next sweep reclaims it"
            ),
        }
    }
}

/// A shared hold on another process's [`SessionBackstore`] lease.
///
/// Keep it alive for as long as the backstore is in use; dropping it (or
/// the process exiting) releases the hold.
#[derive(Debug)]
pub struct LeaseAttachment {
    _lease: File,
}

/// Attach to the lease at `lease_path`, proving that `root` is a live
/// session backstore and keeping it from being swept while the returned
/// value lives.
///
/// Fails when the lease does not exist, is held exclusively (a sweep or
/// the owner's teardown is removing the backstore), or `root` is no longer
/// a directory. A process that gets an error here must not use `root`.
pub fn attach(lease_path: &Path, root: &Path) -> io::Result<LeaseAttachment> {
    let lease = OpenOptions::new().read(true).open(lease_path)?;
    match lease.try_lock_shared() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "backstore lease {} is held exclusively: the backstore is being reclaimed",
                    lease_path.display()
                ),
            ));
        }
        Err(TryLockError::Error(error)) => return Err(error),
    }
    // Checked only after locking: a sweep removes the directory while
    // holding the lease exclusively, so a directory that is present now
    // cannot be removed until we let go.
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "backstore {} guarded by lease {} no longer exists",
                root.display(),
                lease_path.display()
            ),
        ));
    }
    Ok(LeaseAttachment { _lease: lease })
}

/// What a sweep found.
#[derive(Debug, Default)]
pub struct SweepReport {
    /// Stale backstores (and their leases) that were removed.
    pub reclaimed: Vec<PathBuf>,
    /// Backstores whose lease is still held — never touched.
    pub live: Vec<PathBuf>,
    /// Stale backstores that could not be (fully) removed; their leases
    /// are kept so a later sweep retries.
    pub failed: Vec<(PathBuf, String)>,
}

impl SweepReport {
    fn merge(&mut self, other: SweepReport) {
        self.reclaimed.extend(other.reclaimed);
        self.live.extend(other.live);
        self.failed.extend(other.failed);
    }
}

/// Sweep `base` for host sessions (and interpose sessions) whose owner is
/// gone, then create this process's own leased host session backstore
/// there, named `<workspace-leaf>-<hash>.host-<token>` so a human can still
/// tell which workspace a directory belonged to.
///
/// This is the default backstore of a filesystem host started without an
/// explicit `--backstore-root`
/// (`specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md` § 7).
pub fn allocate_host_session_in(
    base: &Path,
    workspace: &Path,
) -> io::Result<(SessionBackstore, SweepReport)> {
    let report = sweep_backstore_base(base);
    let prefix = format!(
        "{}{HOST_SESSION_INFIX}",
        crate::config::backstore_leaf_for_workspace(workspace)
    );
    let session = SessionBackstore::create_in(base, &prefix)?;
    Ok((session, report))
}

/// [`allocate_host_session_in`] under the backstore base the placement
/// rules choose for `workspace`
/// ([`crate::config::backstore_placement_for_workspace`]).
pub fn allocate_host_session(workspace: &Path) -> io::Result<(SessionBackstore, SweepReport)> {
    let base = crate::config::backstore_placement_for_workspace(workspace).base;
    allocate_host_session_in(&base, workspace)
}

/// Reclaim every stale leased backstore directly under `parent`.
///
/// Safe to run at any time, from any number of processes at once: a
/// backstore is removed only while its lease is held exclusively by the
/// sweeping process, which the operating system grants only when no
/// process that attached to it is alive. Directories without a lease are
/// never touched.
pub fn sweep_stale_sessions(parent: &Path) -> SweepReport {
    sweep_stale_sessions_with_budget(parent, SWEEP_RETRY_BUDGET)
}

/// [`sweep_stale_sessions`] over both places a backstore base holds
/// session backstores: the base itself (filesystem-host sessions) and its
/// [`INTERPOSE_SESSIONS_DIR`] (interpose sandbox sessions).
pub fn sweep_backstore_base(base: &Path) -> SweepReport {
    let mut report = sweep_stale_sessions(base);
    report.merge(sweep_stale_sessions(&base.join(INTERPOSE_SESSIONS_DIR)));
    report
}

fn sweep_stale_sessions_with_budget(parent: &Path, budget: Duration) -> SweepReport {
    let mut report = SweepReport::default();
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(_) => return report,
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Some(stem) = name.strip_suffix(LEASE_SUFFIX) else {
            continue;
        };
        if stem.is_empty() || !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let lease_path = entry.path();
        let root = parent.join(stem);

        let lease = match OpenOptions::new().read(true).write(true).open(&lease_path) {
            Ok(file) => file,
            // Reclaimed by a concurrent sweep, or closed by its owner.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                report.failed.push((root, format!("opening lease: {error}")));
                continue;
            }
        };
        match lease.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                report.live.push(root);
                continue;
            }
            Err(TryLockError::Error(error)) => {
                report.failed.push((root, format!("locking lease: {error}")));
                continue;
            }
        }
        match remove_dir_all_within(&root, budget) {
            Ok(()) => {
                let _ = std::fs::remove_file(&lease_path);
                tracing::info!(
                    target: "agentharborfs::backstore",
                    root = %root.display(),
                    "reclaimed stale session backstore (its owner is gone)"
                );
                report.reclaimed.push(root);
            }
            Err(error) => {
                tracing::warn!(
                    target: "agentharborfs::backstore",
                    root = %root.display(),
                    error = %error,
                    "could not reclaim stale session backstore; will retry on the next sweep"
                );
                report.failed.push((root, error.to_string()));
            }
        }
    }
    report
}

/// Take `lease` exclusively, retrying for up to `budget`: a process that
/// has just been waited for may not have had its lock released yet
/// (`LockFileEx` documents that release on process exit is asynchronous).
fn lock_exclusive_within(lease: &File, budget: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + budget;
    let mut backoff = Duration::from_millis(5);
    loop {
        match lease.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_millis(200));
    }
}

/// `remove_dir_all`, treating "already gone" as success and retrying for
/// up to `budget` while something still holds a file inside open.
fn remove_dir_all_within(root: &Path, budget: Duration) -> io::Result<()> {
    let deadline = Instant::now() + budget;
    let mut backoff = Duration::from_millis(10);
    loop {
        let result = match std::fs::symlink_metadata(root) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => Err(error),
            // Never follow a link out of the base: remove the link itself.
            Ok(meta) if meta.file_type().is_symlink() => {
                std::fs::remove_file(root).or_else(|_| std::fs::remove_dir(root))
            }
            Ok(_) => std::fs::remove_dir_all(root),
        };
        match result {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                if Instant::now() >= deadline {
                    return Err(error);
                }
            }
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_millis(250));
    }
}

/// A short, unique, filesystem-safe token. Uniqueness only has to hold
/// among concurrently created names — `create_new` rejects collisions and
/// the caller retries — so a hash of (process, time, counter) suffices.
fn unique_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let mut hasher = blake3::Hasher::new();
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(&nanos.to_le_bytes());
    hasher.update(&COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    hasher.update(format!("{:?}", std::thread::current().id()).as_bytes());
    hex::encode(&hasher.finalize().as_bytes()[..8])
}

#[cfg(test)]
mod tests;
