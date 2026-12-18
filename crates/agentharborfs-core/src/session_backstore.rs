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
//! # What a sweep may delete, and how (audit-mgr SEC-639)
//!
//! A sweep derives the directory it deletes from a lease file's *name*,
//! and the backstore base is a directory other code can write to: on
//! Windows the default base, `<volume>\AgentHarbor\agentharborfs-backstores`,
//! is created under a volume root whose default ACL lets every
//! authenticated user add files to it, and an interpose-mode sandbox runs
//! with the user's own token. Before this rule a lease named `..lease`
//! (stem `.`) removed the base itself, every live session included, and
//! `...lease` (stem `..`) removed the base's parent, and
//! `interpose-sessions.lease` removed every interpose session. Three checks now
//! stand between a lease name and a delete:
//!
//! 1. **The name rule** ([`is_valid_session_name`]). A stem is acted on
//!    only if it is a name [`SessionBackstore::create_in`] can generate:
//!    `agentharborfs-interpose-backstore-<token>` or
//!    `<leaf>-<hash>.host-<token>`, where `<token>` and `<hash>` are 16
//!    lowercase hex digits and `<leaf>` is 1 to 48 characters of
//!    `[A-Za-z0-9._-]` other than `.` and `..` (a leading `.` is allowed:
//!    a workspace named `.dotfiles` has one, and the stem is still one
//!    path component). `create_in` refuses a prefix
//!    that would produce anything else, so creator and sweeper agree. Any
//!    other `*.lease` is skipped, logged and listed in
//!    [`SweepReport::rejected`]; it is never opened, locked or removed.
//! 2. **A held parent, and containment.** A sweep opens the swept
//!    directory once, before it lists it, and holds it to the end: on Unix
//!    an `O_DIRECTORY | O_NOFOLLOW` descriptor; on Windows a handle opened
//!    with `FILE_FLAG_OPEN_REPARSE_POINT` and `FILE_LIST_DIRECTORY` access
//!    but without `FILE_SHARE_DELETE` — data access is what sharing checks
//!    count, so while it is held the directory cannot be renamed or
//!    deleted. A parent that is a link (a junction or symbolic link on
//!    Windows) is refused. Its identity — `(st_dev, st_ino)`, or the
//!    volume serial number and 128-bit `FILE_ID_INFO` file id — is
//!    recorded. Before any delete the root is examined without following
//!    it: a symbolic link, a Windows junction or other name-surrogate
//!    reparse point, or a non-directory is refused — not followed, not
//!    removed, its lease kept and listed as rejected on every sweep. A
//!    root on another device than the parent is refused too, and on Unix
//!    so is a root replaced by another directory between its examination
//!    and its opening. Then the root must be a direct child of the held
//!    parent: on Unix its `..` must have the parent's identity; on Windows
//!    the parent path is first re-checked against the recorded identity,
//!    the root's canonical path must name the examined object under the
//!    same name, and its parent must have the recorded identity too.
//! 3. **No-follow removal.** On Unix *everything* — the listing, opening
//!    and locking each lease (`O_NONBLOCK`, then checked to be a regular
//!    file), examining and removing each root, removing the lease — is
//!    done relative to the held descriptor, so replacing the parent's path
//!    (or any directory above it) by a link redirects nothing. The tree is
//!    removed with `fstatat(AT_SYMLINK_NOFOLLOW)`,
//!    `openat(O_DIRECTORY | O_NOFOLLOW)` and `unlinkat` relative to each
//!    directory's own descriptor: a link is unlinked as itself; a
//!    directory whose `st_dev` differs from the root's (a mount of another
//!    filesystem; a bind mount of the same filesystem is not detected) or
//!    nested more than 128 deep fails the removal (reported, retried next
//!    sweep); a directory replaced between examination and opening is
//!    detected by its identity. On Windows `std::fs::remove_dir_all` is
//!    used on the canonical root: since Rust 1.58.1 (CVE-2022-21658) it
//!    opens every entry with `FILE_FLAG_OPEN_REPARSE_POINT` and removes a
//!    junction or symbolic link as itself. Windows leases and roots are
//!    still reached by path. The residual window is a directory *above*
//!    the held parent replaced by a junction between the last check and
//!    `remove_dir_all`; for the default base that is the volume root's
//!    `AgentHarbor`, writable by every authenticated user under the
//!    default ACL, so the window stays reachable until the base gets an
//!    owner-only ACL (the queued follow-up; operator item 141), which is
//!    the real fix.
//!
//! The owner's teardown goes through the same checks and the same
//! removal. It has no sweep-held parent, so `create_in` records the
//! parent's identity, and teardown opens `root.parent()` the same no-follow
//! way and deletes only if it is still that directory.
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

/// Length of the random token [`SessionBackstore::create_in`] appends
/// (lowercase hex of 8 bytes, [`unique_token`]), and of the workspace hash
/// in a host session's leaf (`config::backstore_leaf_for_workspace`).
const TOKEN_HEX_LEN: usize = 16;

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
    /// Identity of the directory `create_in` made the root in; teardown
    /// deletes only if `root.parent()` still names that directory.
    parent_identity: DirIdentity,
}

/// What [`SessionBackstore::close`] managed to do.
#[derive(Debug)]
pub enum TeardownOutcome {
    /// The directory and its lease are gone.
    Removed,
    /// Another process still holds the lease, so the directory was left
    /// alone; the sweep that runs after that process exits reclaims it.
    StillInUse,
    /// The directory was not (fully) removed; the lease was kept
    /// (unlocked). Carries the last error or the reason for refusing.
    ///
    /// A removal that *failed* (a straggler handle, say) is retried by the
    /// next sweep. A removal that was *refused* — the root is a link or a
    /// redirecting reparse point, is not a directory, or its parent path no
    /// longer names the directory `create_in` used — is never retried: every
    /// later sweep leaves it alone, lists its lease in
    /// [`SweepReport::rejected`] and logs it, until a human looks.
    Retained(io::Error),
    /// `close` had already run.
    AlreadyClosed,
}

impl SessionBackstore {
    /// Create a new leased backstore directory under `parent`, named
    /// `<prefix><random-token>`.
    ///
    /// `prefix` must be [`INTERPOSE_SESSION_PREFIX`] or a host prefix
    /// `<leaf>-<hash>.host-` (`config::backstore_leaf_for_workspace` +
    /// [`HOST_SESSION_INFIX`]): a
    /// prefix that would produce a name [`is_valid_session_name`] rejects is
    /// refused with [`io::ErrorKind::InvalidInput`] before anything is
    /// created, because a sweep would never reclaim such a backstore.
    ///
    /// `parent` is created if it does not exist. The lease is taken
    /// before the directory exists (see the module docs for why that
    /// ordering is what makes a concurrent sweep safe).
    pub fn create_in(parent: &Path, prefix: &str) -> io::Result<Self> {
        // The token is always TOKEN_HEX_LEN lowercase hex digits, so a
        // name with an all-zero token is valid exactly when every name
        // this prefix can produce is.
        let probe = format!("{prefix}{}", "0".repeat(TOKEN_HEX_LEN));
        if !is_valid_session_name(&probe) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "session backstore prefix {prefix:?} would produce names a sweep \
                     refuses to act on (see session_backstore::is_valid_session_name)"
                ),
            ));
        }
        std::fs::create_dir_all(parent)?;
        // Recorded so teardown can tell that `parent` still names this
        // directory. Also refuses a `parent` that is itself a link.
        let parent_identity = HeldParent::open(parent)?.identity;
        let mut last_collision: Option<io::Error> = None;
        for _ in 0..MAX_CREATE_ATTEMPTS {
            let name = format!("{prefix}{}", unique_token());
            debug_assert!(is_valid_session_name(&name), "{name:?}");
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
                parent_identity,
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
        // The same checks and no-follow removal a sweep uses: the root
        // came from `create_in`, but a link may have been put in its place,
        // or a path component above it swapped.
        let parent_path = match self.root.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let (Some(name), Some(lease_name)) = (
            self.root.file_name().and_then(|n| n.to_str()),
            self.lease_path.file_name(),
        ) else {
            return TeardownOutcome::Retained(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("session backstore root {} has no name", self.root.display()),
            ));
        };
        let held = match HeldParent::open(parent_path) {
            Ok(held) => held,
            // The parent (and with it the root and the lease) is gone:
            // nothing is left to remove, and nothing was removed through a
            // path we did not check. `Removed` describes the end state, as
            // "already gone is success" does for the root itself.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return TeardownOutcome::Removed;
            }
            Err(error) => return TeardownOutcome::Retained(error),
        };
        if let Err(reason) = check_identity(&held.path, held.identity, self.parent_identity) {
            return TeardownOutcome::Retained(io::Error::other(reason));
        }
        match remove_session_root_within(&held, name, self.teardown_budget) {
            Ok(Removal::Removed) => {
                // Removed while we still hold the lock exclusively, so no
                // attacher can slip in between the directory and the lease.
                let _ = held.remove_lease(lease_name);
                TeardownOutcome::Removed
            }
            // Kept leased (and unlocked once `lease` drops); every later
            // sweep refuses it the same way and lists it as rejected.
            Ok(Removal::Refused(reason)) => TeardownOutcome::Retained(io::Error::other(reason)),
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
                "could not remove session backstore; its lease is kept: a later \
                 sweep retries a failed removal, and lists a refused one as \
                 rejected on every sweep"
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
    /// `*.lease` files the sweep refused to act on, with the reason: a
    /// name [`is_valid_session_name`] rejects, a lease that is not a
    /// regular file, or a root that is a link, a reparse point, not a
    /// directory, or does not resolve to a direct child of the swept
    /// directory. The path is the lease's. Nothing named by such a lease
    /// is opened, locked or removed (a refused root's lease was locked
    /// only to learn it is stale, and is released untouched).
    pub rejected: Vec<(PathBuf, String)>,
}

impl SweepReport {
    fn merge(&mut self, other: SweepReport) {
        self.reclaimed.extend(other.reclaimed);
        self.live.extend(other.live);
        self.failed.extend(other.failed);
        self.rejected.extend(other.rejected);
    }

    fn reject(&mut self, lease_path: PathBuf, reason: String) {
        tracing::warn!(
            target: "agentharborfs::backstore",
            lease = %lease_path.display(),
            reason = %reason,
            "refusing to act on a session backstore lease"
        );
        self.rejected.push((lease_path, reason));
    }
}

/// Whether `name` is a session backstore name [`SessionBackstore::create_in`]
/// can generate — the only names a sweep will act on.
///
/// Exactly two forms, from the two creators:
///
/// - `agentharborfs-interpose-backstore-<token>` ([`INTERPOSE_SESSION_PREFIX`],
///   `ah sandbox` on Windows);
/// - `<leaf>-<hash>.host-<token>` ([`HOST_SESSION_INFIX`],
///   `agentharborfs-winfsp-host`; `<leaf>-<hash>` is
///   `config::backstore_leaf_for_workspace`).
///
/// `<token>` and `<hash>` are 16 lowercase hex digits; `<leaf>` is 1 to 48
/// characters of `[A-Za-z0-9._-]` (the creator's own bound and alphabet),
/// other than `.` and `..`, which no workspace directory name produces. A
/// leaf may start with `.`: the whole stem is still a single path component
/// that cannot be `.` or `..`. Everything else is refused — in particular
/// `.`, `..`, the empty name, and any name with a `/`, `\` or NUL.
pub fn is_valid_session_name(name: &str) -> bool {
    // Belt and braces: the forms below cannot match these, but they are
    // the stems that would escape the swept directory.
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.strip_prefix(INTERPOSE_SESSION_PREFIX).is_some_and(is_session_token) {
        return true;
    }
    let Some((head, token)) = name.rsplit_once(HOST_SESSION_INFIX) else {
        return false;
    };
    let Some((leaf, hash)) = head.rsplit_once('-') else {
        return false;
    };
    is_session_token(token) && is_session_token(hash) && is_host_leaf(leaf)
}

fn is_session_token(token: &str) -> bool {
    token.len() == TOKEN_HEX_LEN && token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_host_leaf(leaf: &str) -> bool {
    (1..=crate::config::MAX_BACKSTORE_LEAF_LEN).contains(&leaf.len())
        && leaf != "."
        && leaf != ".."
        && leaf
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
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
    // Held for the whole sweep: on Unix every lease and root below is
    // reached relative to this descriptor, so swapping `parent` (or any
    // component above it) for a link redirects nothing.
    let held = match HeldParent::open(parent) {
        Ok(held) => held,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return report,
        Err(error) => {
            report.reject(
                parent.to_path_buf(),
                format!("cannot hold the swept directory open without following a link: {error}"),
            );
            return report;
        }
    };
    let names = match held.list() {
        Ok(names) => names,
        Err(_) => return report,
    };
    for file_name in names {
        let lease_path = parent.join(&file_name);
        let Some(name) = file_name.to_str() else {
            if file_name.to_string_lossy().ends_with(LEASE_SUFFIX) {
                report.reject(lease_path, "lease name is not valid UTF-8".to_string());
            }
            continue;
        };
        let Some(stem) = name.strip_suffix(LEASE_SUFFIX) else {
            continue;
        };
        // The stem names the directory this sweep would delete: act only
        // on a name a creator in this module can have generated (SEC-639).
        if !is_valid_session_name(stem) {
            report.reject(
                lease_path,
                format!("{stem:?} is not a session name this module creates"),
            );
            continue;
        }
        let root = parent.join(stem);
        match held.is_regular_file(&file_name) {
            Ok(true) => {}
            Ok(false) => {
                report.reject(lease_path, "lease is not a regular file".to_string());
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                report.failed.push((root, format!("examining lease: {error}")));
                continue;
            }
        }

        let lease = match held.open_lease(&file_name) {
            Ok(file) => file,
            // Reclaimed by a concurrent sweep, or closed by its owner.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            // Replaced by something other than a regular file since it was
            // examined (`open_file_at`'s `fstat` check).
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                report.reject(lease_path, format!("lease is not a regular file: {error}"));
                continue;
            }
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
        run_before_remove_hook(&root);
        match remove_session_root_within(&held, stem, budget) {
            Ok(Removal::Removed) => {
                let _ = held.remove_lease(&file_name);
                tracing::info!(
                    target: "agentharborfs::backstore",
                    root = %root.display(),
                    "reclaimed stale session backstore (its owner is gone)"
                );
                report.reclaimed.push(root);
            }
            // The lease stays (unlocked when `lease` drops); the root is
            // never touched.
            Ok(Removal::Refused(reason)) => report.reject(lease_path, reason),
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

/// Test-only: the callback type of [`BEFORE_REMOVE_HOOK`].
#[cfg(test)]
type BeforeRemoveHook = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    /// Test-only: run by a sweep between locking a stale lease and removing
    /// its root, so a test can swap paths in exactly that window.
    static BEFORE_REMOVE_HOOK: std::cell::RefCell<Option<BeforeRemoveHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, unix))]
thread_local! {
    /// Test-only: run by the Unix root check between its `fstatat` of the
    /// root and its `openat`, so a test can swap the root in that window.
    static AFTER_ROOT_STAT_HOOK: std::cell::RefCell<Option<BeforeRemoveHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, unix))]
fn run_after_root_stat_hook(root: &Path) {
    AFTER_ROOT_STAT_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(root);
        }
    });
}

#[cfg(all(not(test), unix))]
fn run_after_root_stat_hook(_root: &Path) {}

#[cfg(test)]
fn run_before_remove_hook(root: &Path) {
    BEFORE_REMOVE_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(root);
        }
    });
}

#[cfg(not(test))]
fn run_before_remove_hook(_root: &Path) {}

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

/// Identity of a directory: `(st_dev, st_ino)` on Unix, `(volume serial
/// number, file index)` on Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirIdentity {
    device: u64,
    /// 128 bits: a Windows `FILE_ID_INFO` file id (ReFS ids do not fit in
    /// 64 bits); an inode number on Unix.
    index: u128,
}

/// `found`, the identity of the directory `path` names now, must be
/// `expected`, the one recorded earlier.
fn check_identity(path: &Path, found: DirIdentity, expected: DirIdentity) -> Result<(), String> {
    if found != expected {
        return Err(format!(
            "{} no longer names the directory it named before ({found:?}, expected \
             {expected:?}); refusing to delete through it",
            path.display()
        ));
    }
    Ok(())
}

/// The directory a sweep or a teardown works in, held open for as long as
/// it works there (module docs, check 2).
///
/// Unix: an `O_DIRECTORY | O_NOFOLLOW` descriptor; every lease and root is
/// then reached relative to it. Windows: a handle opened with
/// `FILE_FLAG_OPEN_REPARSE_POINT`, `FILE_LIST_DIRECTORY` access and
/// **without** `FILE_SHARE_DELETE`. Sharing is checked only against data
/// access (`FILE_LIST_DIRECTORY` is `FILE_READ_DATA` on a directory), so it
/// is that access which makes a later open for `DELETE` — a rename or a
/// delete of the directory — fail with a sharing violation while the handle
/// is held. Leases and roots are still reached by path, and the path is
/// re-checked against the held identity before every delete.
#[derive(Debug)]
struct HeldParent {
    /// The path as the caller gave it (reports and messages).
    path: PathBuf,
    identity: DirIdentity,
    #[cfg(unix)]
    fd: std::os::fd::OwnedFd,
    #[cfg(windows)]
    _handle: File,
}

#[cfg(unix)]
impl HeldParent {
    /// Open `path` as a directory; a final component that is a link is
    /// refused (`ELOOP`), not followed.
    fn open(path: &Path) -> io::Result<Self> {
        let fd = nofollow::open_dir(path)?;
        let identity = nofollow::identity(&nofollow::fstat(&fd)?);
        Ok(Self {
            path: path.to_path_buf(),
            identity,
            fd,
        })
    }

    fn raw(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd as _;
        self.fd.as_raw_fd()
    }

    fn list(&self) -> io::Result<Vec<std::ffi::OsString>> {
        use std::os::unix::ffi::OsStringExt as _;
        Ok(nofollow::list(&self.fd)?
            .into_iter()
            .map(|name| std::ffi::OsString::from_vec(name.into_bytes()))
            .collect())
    }

    fn is_regular_file(&self, name: &std::ffi::OsStr) -> io::Result<bool> {
        let st = nofollow::lstat_at(self.raw(), &nofollow::c_name(name)?)?;
        Ok(nofollow::is_regular(&st))
    }

    fn open_lease(&self, name: &std::ffi::OsStr) -> io::Result<File> {
        nofollow::open_file_at(self.raw(), &nofollow::c_name(name)?)
    }

    /// Remove a lease file; "already gone" is success.
    fn remove_lease(&self, name: &std::ffi::OsStr) -> io::Result<()> {
        nofollow::unlink_at(self.raw(), &nofollow::c_name(name)?, 0)
    }
}

#[cfg(windows)]
impl HeldParent {
    /// Open `path` as a directory, not following it if it is a reparse
    /// point, and refuse it if it is a junction or symbolic link (the same
    /// rule as for a root; other reparse points are directories like any
    /// other). The handle pins the directory against rename and delete.
    fn open(path: &Path) -> io::Result<Self> {
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
        let handle = win::open_held_dir(path)?;
        let (identity, attributes) = win::identity(&handle)?;
        if win::is_name_surrogate(&handle, attributes)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is a junction or symbolic link; set \
                     AH_AGENTHARBORFS_BACKSTORE_BASE to the directory it points at",
                    path.display()
                ),
            ));
        }
        if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a directory", path.display()),
            ));
        }
        Ok(Self {
            path: path.to_path_buf(),
            identity,
            _handle: handle,
        })
    }

    fn list(&self) -> io::Result<Vec<std::ffi::OsString>> {
        std::fs::read_dir(&self.path)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect()
    }

    fn is_regular_file(&self, name: &std::ffi::OsStr) -> io::Result<bool> {
        // `is_file` is false for a symbolic link or junction.
        Ok(std::fs::symlink_metadata(self.path.join(name))?.file_type().is_file())
    }

    fn open_lease(&self, name: &std::ffi::OsStr) -> io::Result<File> {
        OpenOptions::new().read(true).write(true).open(self.path.join(name))
    }

    /// Remove a lease file; "already gone" is success.
    fn remove_lease(&self, name: &std::ffi::OsStr) -> io::Result<()> {
        match std::fs::remove_file(self.path.join(name)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Before every delete: the path must still name the held directory,
    /// and must not have become a junction or symbolic link.
    fn recheck(&self) -> io::Result<Result<(), String>> {
        let now = win::open_no_follow(&self.path)?;
        let (identity, attributes) = win::identity(&now)?;
        if win::is_name_surrogate(&now, attributes)? {
            return Ok(Err(format!(
                "{} has become a junction or symbolic link; refusing to delete through it",
                self.path.display()
            )));
        }
        Ok(check_identity(&self.path, identity, self.identity))
    }
}

/// What [`remove_session_root_within`] did.
#[derive(Debug)]
enum Removal {
    /// The root is gone (or never existed).
    Removed,
    /// The root failed a containment check; nothing was removed.
    Refused(String),
}

/// A root [`vet_session_root`] accepted, ready to remove.
#[derive(Debug)]
enum Vetted {
    /// Nothing there: "already gone".
    Absent,
    /// A real directory that is a direct child of the held parent.
    Directory(VettedRoot),
    /// Must not be removed, for the reason given.
    Refused(String),
}

/// Unix: the root, open (`O_NOFOLLOW`) relative to the held parent, and
/// its device (the removal never leaves it).
#[cfg(unix)]
#[derive(Debug)]
struct VettedRoot {
    fd: std::os::fd::OwnedFd,
    device: libc::dev_t,
}

/// Windows: the root's canonical path.
#[cfg(windows)]
#[derive(Debug)]
struct VettedRoot {
    canonical: PathBuf,
}

/// The containment check every removal passes first (module docs, check
/// 2). `name` has already passed [`is_valid_session_name`]; this check
/// holds on its own all the same, so `.` or `..` is refused here too.
#[cfg(unix)]
fn vet_session_root(parent: &HeldParent, name: &str) -> io::Result<Vetted> {
    use std::os::fd::AsRawFd as _;
    let c_name = nofollow::c_name(std::ffi::OsStr::new(name))?;
    let st = match nofollow::lstat_at(parent.raw(), &c_name) {
        Ok(st) => st,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vetted::Absent),
        Err(error) => return Err(error),
    };
    if nofollow::is_link(&st) {
        return Ok(Vetted::Refused(format!(
            "{} is a symbolic link; refusing to follow or remove it",
            parent.path.join(name).display()
        )));
    }
    if !nofollow::is_dir(&st) {
        return Ok(Vetted::Refused(format!(
            "{} is not a directory",
            parent.path.join(name).display()
        )));
    }
    if nofollow::identity(&st).device != parent.identity.device {
        return Ok(Vetted::Refused(format!(
            "{} is on another filesystem than {}",
            parent.path.join(name).display(),
            parent.path.display()
        )));
    }
    run_after_root_stat_hook(&parent.path.join(name));
    // A swap to a link since the `fstatat` fails here (`ELOOP`).
    let fd = match nofollow::open_dir_at(parent.raw(), &c_name) {
        Ok(fd) => fd,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vetted::Absent),
        Err(error) => return Err(error),
    };
    // A swap to another directory since the `fstatat` (another session
    // renamed into this name, say) is refused, not retried: a retry would
    // examine the newcomer afresh and accept it.
    if nofollow::identity(&nofollow::fstat(&fd)?) != nofollow::identity(&st) {
        return Ok(Vetted::Refused(format!(
            "{} was replaced while it was examined; refusing to remove it",
            parent.path.join(name).display()
        )));
    }
    // Containment: the root's `..` must be the held parent itself.
    let dot_dot = nofollow::identity(&nofollow::lstat_at(fd.as_raw_fd(), c"..")?);
    if dot_dot != parent.identity {
        return Ok(Vetted::Refused(format!(
            "{} is not directly inside {}",
            parent.path.join(name).display(),
            parent.path.display()
        )));
    }
    Ok(Vetted::Directory(VettedRoot {
        fd,
        device: st.st_dev,
    }))
}

/// Windows: the same checks by path, after re-checking that the parent
/// path still names the held directory.
#[cfg(windows)]
fn vet_session_root(parent: &HeldParent, name: &str) -> io::Result<Vetted> {
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
    if let Err(reason) = parent.recheck()? {
        return Ok(Vetted::Refused(reason));
    }
    let root = parent.path.join(name);
    // Held until the canonical path is shown to name this same object.
    let handle = match win::open_no_follow(&root) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vetted::Absent),
        Err(error) => return Err(error),
    };
    let (root_identity, attributes) = win::identity(&handle)?;
    if win::is_name_surrogate(&handle, attributes)? {
        return Ok(Vetted::Refused(format!(
            "{} is a junction or symbolic link; refusing to follow or remove it",
            root.display()
        )));
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Ok(Vetted::Refused(format!(
            "{} is not a directory",
            root.display()
        )));
    }
    // `canonicalize` resolves the name again and follows links, so its
    // answer is trusted only if it names the object checked above, has
    // the same last component, and sits directly in the held parent.
    let canonical = std::fs::canonicalize(&root)?;
    let (canonical_identity, _) = win::identity(&win::open_no_follow(&canonical)?)?;
    if canonical_identity != root_identity
        || canonical.file_name() != Some(std::ffi::OsStr::new(name))
    {
        return Ok(Vetted::Refused(format!(
            "{} resolves to {}, which is not the directory examined",
            root.display(),
            canonical.display()
        )));
    }
    let Some(canonical_parent) = canonical.parent() else {
        return Ok(Vetted::Refused(format!(
            "{} resolves to {}, which has no parent",
            root.display(),
            canonical.display()
        )));
    };
    let (canonical_parent_identity, _) = win::identity(&win::open_no_follow(canonical_parent)?)?;
    if canonical_parent_identity != parent.identity {
        return Ok(Vetted::Refused(format!(
            "{} resolves to {}, which is not directly inside {}",
            root.display(),
            canonical.display(),
            parent.path.display()
        )));
    }
    drop(handle);
    Ok(Vetted::Directory(VettedRoot { canonical }))
}

/// Unix: remove the vetted root and everything below it through
/// descriptors (module docs, check 3), then the root's own name relative
/// to the held parent.
#[cfg(unix)]
fn remove_vetted_root(parent: &HeldParent, name: &str, root: VettedRoot) -> io::Result<()> {
    let c_name = nofollow::c_name(std::ffi::OsStr::new(name))?;
    nofollow::remove_contents(&root.fd, root.device, 1)?;
    drop(root);
    nofollow::unlink_at(parent.raw(), &c_name, libc::AT_REMOVEDIR)
}

/// Windows: `std::fs::remove_dir_all` on the canonical root. Since Rust
/// 1.58.1 (CVE-2022-21658) it opens each entry with
/// `FILE_FLAG_OPEN_REPARSE_POINT` and removes a junction or symbolic link
/// as itself rather than descending through it — including the root,
/// should it be swapped for one after [`vet_session_root`].
///
/// Residual window: the held parent cannot be renamed or deleted (see
/// [`HeldParent`]), and the canonical path was just shown to name the
/// examined root, but `remove_dir_all` resolves that path once more. A
/// directory *above* the parent renamed away and replaced by a junction
/// between the check and this call would redirect it. For the default
/// base that directory is the volume root's `AgentHarbor`, which inherits
/// the same "Authenticated Users: Modify" right as the base, so the window
/// is reachable by another local user under the default ACL. The real fix
/// is the queued follow-up that gives the base an owner-only ACL (operator
/// item 141 confirms the inherited ACL); until it lands this is a race,
/// not a closed hole.
#[cfg(windows)]
fn remove_vetted_root(_parent: &HeldParent, _name: &str, root: VettedRoot) -> io::Result<()> {
    std::fs::remove_dir_all(&root.canonical)
}

/// Remove the session root `name` inside `parent` after [`vet_session_root`]
/// accepts it, treating "already gone" as success and retrying for up to
/// `budget` while something still holds a file inside open. The checks are
/// repeated before every attempt, so a root replaced by a link between
/// attempts is refused rather than followed.
fn remove_session_root_within(
    parent: &HeldParent,
    name: &str,
    budget: Duration,
) -> io::Result<Removal> {
    let deadline = Instant::now() + budget;
    let mut backoff = Duration::from_millis(10);
    loop {
        let result = match vet_session_root(parent, name) {
            Ok(Vetted::Absent) => return Ok(Removal::Removed),
            Ok(Vetted::Refused(reason)) => return Ok(Removal::Refused(reason)),
            Ok(Vetted::Directory(root)) => remove_vetted_root(parent, name, root),
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => return Ok(Removal::Removed),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Removal::Removed),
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

/// Windows handle helpers for the checks above.
#[cfg(windows)]
mod win {
    use super::DirIdentity;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::{AsHandle as _, AsRawHandle as _};
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo,
        GetFileInformationByHandle, GetFileInformationByHandleEx,
    };

    /// `IsReparseTagNameSurrogate`: the tag names another object — a
    /// junction or a symbolic link, the kinds that redirect a path. Other
    /// reparse points (a ProjFS placeholder, a cloud-files directory) are
    /// the directory itself and are removed like any other.
    const REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;

    const NO_FOLLOW: u32 = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;

    /// Open `path` (file or directory) for attributes only, not following a
    /// reparse point, sharing everything. `FILE_READ_ATTRIBUTES` is not
    /// subject to sharing checks, so this handle pins nothing.
    pub(super) fn open_no_follow(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(NO_FOLLOW)
            .open(path)
    }

    /// Open the directory `path` to hold it, not following a reparse point.
    /// `FILE_LIST_DIRECTORY` is data access, which sharing checks count, so
    /// leaving out `FILE_SHARE_DELETE` makes every later open for `DELETE` —
    /// renaming or deleting the directory — fail while this handle lives.
    pub(super) fn open_held_dir(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(NO_FOLLOW)
            .open(path)
    }

    /// The object's identity and its attributes. The identity is the
    /// 128-bit `FILE_ID_INFO` (volume serial number, file id), which is
    /// unique on ReFS where the 64-bit file index of
    /// `GetFileInformationByHandle` need not be; on a file system that does
    /// not answer `FileIdInfo` it falls back to the 64-bit index.
    pub(super) fn identity(file: &File) -> io::Result<(DirIdentity, u32)> {
        // SAFETY: plain-data out structure, for which all-zero is valid.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is live for the borrow of `file`; `info` is
        // writable for one `BY_HANDLE_FILE_INFORMATION`.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: plain-data out structure, for which all-zero is valid.
        let mut id: FILE_ID_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: the handle is live; `id` is writable for the size passed.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&mut id as *mut FILE_ID_INFO).cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        };
        let identity = if ok != 0 {
            DirIdentity {
                device: id.VolumeSerialNumber,
                index: u128::from_le_bytes(id.FileId.Identifier),
            }
        } else {
            DirIdentity {
                device: u64::from(info.dwVolumeSerialNumber),
                index: (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow),
            }
        };
        Ok((identity, info.dwFileAttributes))
    }

    /// Whether the object is a name-surrogate reparse point (a junction or
    /// a symbolic link).
    pub(super) fn is_name_surrogate(file: &File, attributes: u32) -> io::Result<bool> {
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            return Ok(false);
        }
        let tag = crate::win_host_object::query_handle(file.as_handle())?.reparse_tag;
        Ok(tag & REPARSE_TAG_NAME_SURROGATE != 0)
    }
}

/// Descriptor-relative, no-follow directory removal for Unix.
#[cfg(unix)]
mod nofollow {
    use super::DirIdentity;
    use std::ffi::{CStr, CString, OsStr};
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    /// Deepest nesting below a root that is removed. Each level holds one
    /// descriptor open (macOS's default limit is 256), so a deeper tree
    /// fails the removal — reported, retried by the next sweep — rather
    /// than exhausting descriptors or the stack.
    const MAX_REMOVE_DEPTH: usize = 128;

    fn cvt(ret: libc::c_int) -> io::Result<libc::c_int> {
        if ret == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(ret)
        }
    }

    /// [`cvt`], retrying a call a signal interrupted (`EINTR`).
    fn cvt_r(mut call: impl FnMut() -> libc::c_int) -> io::Result<libc::c_int> {
        loop {
            match cvt(call()) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                other => return other,
            }
        }
    }

    pub(super) fn c_name(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL"))
    }

    fn owned(fd: libc::c_int) -> OwnedFd {
        // SAFETY: every caller passes a descriptor a successful `open`,
        // `openat` or `fcntl(F_DUPFD_CLOEXEC)` just returned, owned by no
        // one else.
        unsafe { OwnedFd::from_raw_fd(fd) }
    }

    const DIR_FLAGS: libc::c_int =
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

    /// Open `dir` as a directory; a final component that is a link fails
    /// (`ELOOP`) instead of being followed.
    pub(super) fn open_dir(dir: &Path) -> io::Result<OwnedFd> {
        let path = c_name(dir.as_os_str())?;
        // SAFETY: `path` is a valid NUL-terminated string for the call.
        let fd = cvt_r(|| unsafe { libc::open(path.as_ptr(), DIR_FLAGS) })?;
        Ok(owned(fd))
    }

    /// Open the directory `name` inside `dir`, failing (`ELOOP` /
    /// `ENOTDIR`) rather than following a link.
    pub(super) fn open_dir_at(dir: RawFd, name: &CStr) -> io::Result<OwnedFd> {
        // SAFETY: `dir` is a live descriptor and `name` NUL-terminated.
        let fd = cvt_r(|| unsafe { libc::openat(dir, name.as_ptr(), DIR_FLAGS) })?;
        Ok(owned(fd))
    }

    /// Open the regular file `name` inside `dir` for reading and writing,
    /// failing (`ELOOP`) rather than following a link.
    ///
    /// `O_NONBLOCK` keeps a FIFO or device swapped in since the name was
    /// examined from blocking the open; the opened object must then be a
    /// regular file, or the call fails with `InvalidData`.
    pub(super) fn open_file_at(dir: RawFd, name: &CStr) -> io::Result<File> {
        let flags = libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        // SAFETY: `dir` is a live descriptor and `name` NUL-terminated.
        let fd = owned(cvt_r(|| unsafe {
            libc::openat(dir, name.as_ptr(), flags)
        })?);
        if !is_regular(&fstat(&fd)?) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a regular file",
            ));
        }
        Ok(File::from(fd))
    }

    /// `fstatat(dir, name, AT_SYMLINK_NOFOLLOW)`: what `name` itself is.
    pub(super) fn lstat_at(dir: RawFd, name: &CStr) -> io::Result<libc::stat> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `dir` is a live descriptor, `name` NUL-terminated, and
        // `st` writable for one `stat`.
        cvt_r(|| unsafe {
            libc::fstatat(
                dir,
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        // SAFETY: `fstatat` succeeded, so it initialised `st`.
        Ok(unsafe { st.assume_init() })
    }

    /// `fstat(fd)`.
    pub(super) fn fstat(fd: &OwnedFd) -> io::Result<libc::stat> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `fd` is live and `st` writable for one `stat`.
        cvt_r(|| unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) })?;
        // SAFETY: `fstat` succeeded, so it initialised `st`.
        Ok(unsafe { st.assume_init() })
    }

    // `dev_t` / `ino_t` differ per platform (`i32` device on macOS).
    #[allow(clippy::unnecessary_cast)]
    pub(super) fn identity(st: &libc::stat) -> DirIdentity {
        DirIdentity {
            device: st.st_dev as u64,
            index: u128::from(st.st_ino as u64),
        }
    }

    fn file_type(st: &libc::stat) -> libc::mode_t {
        st.st_mode & libc::S_IFMT
    }

    pub(super) fn is_dir(st: &libc::stat) -> bool {
        file_type(st) == libc::S_IFDIR
    }

    pub(super) fn is_link(st: &libc::stat) -> bool {
        file_type(st) == libc::S_IFLNK
    }

    pub(super) fn is_regular(st: &libc::stat) -> bool {
        file_type(st) == libc::S_IFREG
    }

    /// `unlinkat`, treating "already gone" as success.
    pub(super) fn unlink_at(dir: RawFd, name: &CStr, flags: libc::c_int) -> io::Result<()> {
        // SAFETY: `dir` is a live descriptor and `name` NUL-terminated.
        match cvt_r(|| unsafe { libc::unlinkat(dir, name.as_ptr(), flags) }) {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Whether this target lets [`clear_errno`] reset `errno`, so that a
    /// `readdir` error can be told from the end of the directory.
    const ERRNO_CLEARABLE: bool = cfg!(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd"
    ));

    fn clear_errno() {
        // SAFETY (each block): the errno location of the calling thread is
        // valid for writes for the thread's lifetime.
        #[cfg(target_os = "linux")]
        unsafe {
            *libc::__errno_location() = 0;
        }
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        unsafe {
            *libc::__error() = 0;
        }
        #[cfg(any(target_os = "android", target_os = "netbsd", target_os = "openbsd"))]
        unsafe {
            *libc::__errno() = 0;
        }
    }

    /// The names in `dir`, without `.` and `..`. Read through a duplicate
    /// descriptor, which `closedir` closes; `dir` stays open.
    pub(super) fn list(dir: &OwnedFd) -> io::Result<Vec<CString>> {
        // SAFETY: `dir` is a live descriptor.
        let dup = cvt_r(|| unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) })?;
        // The duplicate shares the original's offset: rewind it, so a
        // second listing through the same descriptor starts at the top.
        // SAFETY: `dup` is a live descriptor we own.
        if unsafe { libc::lseek(dup, 0, libc::SEEK_SET) } == -1 {
            let error = io::Error::last_os_error();
            drop(owned(dup));
            return Err(error);
        }
        // SAFETY: `dup` is ours; on success the stream owns it.
        let stream = unsafe { libc::fdopendir(dup) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            drop(owned(dup));
            return Err(error);
        }
        let mut names = Vec::new();
        let result = loop {
            clear_errno();
            // SAFETY: `stream` is a live directory stream used by this
            // thread only.
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                let error = io::Error::last_os_error();
                if ERRNO_CLEARABLE && error.raw_os_error().is_some_and(|code| code != 0) {
                    break Err(error);
                }
                break Ok(());
            }
            // SAFETY: `readdir` returned a valid entry whose `d_name` is
            // NUL-terminated and valid until the next `readdir` on
            // `stream`; it is copied out before that.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if name.to_bytes() != b"." && name.to_bytes() != b".." {
                names.push(name.to_owned());
            }
        };
        // SAFETY: `stream` is live and closed exactly once (closing `dup`).
        unsafe { libc::closedir(stream) };
        result.map(|()| names)
    }

    fn refuse(message: &str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message.to_string())
    }

    /// Remove everything inside `dir` (at `depth` below the root, on
    /// `device`): links and files are unlinked as themselves; directories
    /// are emptied through their own descriptor (opened `O_NOFOLLOW`, and
    /// checked to be the directory examined) and then removed. A directory
    /// whose `st_dev` differs from the root's (a mount of another
    /// filesystem — a bind mount of the same filesystem has the same
    /// `st_dev` and is not detected) or deeper than [`MAX_REMOVE_DEPTH`]
    /// fails the removal.
    pub(super) fn remove_contents(
        dir: &OwnedFd,
        device: libc::dev_t,
        depth: usize,
    ) -> io::Result<()> {
        for child in list(dir)? {
            let st = match lstat_at(dir.as_raw_fd(), &child) {
                Ok(st) => st,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if !is_dir(&st) {
                unlink_at(dir.as_raw_fd(), &child, 0)?;
                continue;
            }
            if st.st_dev != device {
                return Err(refuse(
                    "session backstore contains a mount of another filesystem; not removing across it",
                ));
            }
            if depth >= MAX_REMOVE_DEPTH {
                return Err(refuse("session backstore is nested too deeply to remove"));
            }
            let sub = match open_dir_at(dir.as_raw_fd(), &child) {
                Ok(sub) => sub,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let opened = fstat(&sub)?;
            if opened.st_dev != st.st_dev || opened.st_ino != st.st_ino {
                return Err(refuse(
                    "a directory in the session backstore changed while it was removed",
                ));
            }
            remove_contents(&sub, device, depth + 1)?;
            drop(sub);
            unlink_at(dir.as_raw_fd(), &child, libc::AT_REMOVEDIR)?;
        }
        Ok(())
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
