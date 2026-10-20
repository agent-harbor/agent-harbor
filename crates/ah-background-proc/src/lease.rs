// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crash-resilient orphan reaping: the per-session **process lease** and the
//! sweep that acts on one whose owner is gone
//! (`specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees" item 3).
//!
//! # Why a file
//!
//! A taken-over command is Agent Harbor's: the agent was told it finished, so
//! the harness will never clean it up, and
//! [`BackgroundProcessManager::terminate_all`](crate::BackgroundProcessManager::terminate_all)
//! is what ends it at session end. A recorder killed with `SIGKILL` runs
//! neither that nor its `Drop`, and the tree it owned keeps running with
//! nobody left who knows it exists. Everything needed to find it again
//! therefore has to be **outside** the recorder's memory before the command is
//! detached, which is what [`LeaseJournal`] writes:
//!
//! ```text
//! ~/.agent-harbor/run/leases/<session_id>.json
//! ```
//!
//! holding the session, the owning process's identity, the Linux cgroup
//! directories the session created, and the identity of every taken-over root
//! and remembered descendant. The file is written atomically (a temporary file
//! in the same directory, then `rename`), and it is removed **only** once a
//! teardown has confirmed the tree is dead — a lease that outlives its tree
//! costs one sweep, a lease deleted too early loses the tree for ever.
//!
//! # What a sweep may touch, and what it may never touch
//!
//! [`reap_orphaned_leases_in`] reads every lease and leaves alone every one
//! whose owner is still alive — `(pid, start_time)`, never the pid alone, so
//! a recycled pid is not mistaken for a live recorder. For a lease whose
//! owner is gone it runs the three recoveries the spec names, in order:
//!
//! 1. **The Linux cgroup backstop.** Every descendant of a session whose
//!    commands ran in a cgroup v2 directory is still inside it, whatever it
//!    forked into, so `cgroup.kill` ends all of them at once and the
//!    directories are then removed. (The cgroup containment itself is Agent
//!    Notification Channel M13; this path reaps what it will create, and does
//!    nothing when the lease names no cgroup.)
//! 2. **The identity-pinned tree walk.** Each `tracked_members` seed is
//!    checked against the live process table by `(pid, start_time)` and, when
//!    it still names the same process, its whole tree — including children it
//!    spawned after the crash — is terminated through the guarded
//!    `SIGSTOP` → `SIGTERM` → `SIGKILL` sequence
//!    ([`ah_proc_contain::walk`], which re-checks the identity before every
//!    signal).
//! 3. **The environment tag sweep.** A descendant that double-forked and was
//!    reparented to `launchd` / `init` has no link left to the tree, but it
//!    still carries the `AH_SESSION_ID` its `execve` gave it in its **kernel**
//!    environment, which it cannot edit away. Children of pid 1 whose kernel
//!    environment names *this* session are terminated the same guarded way.
//!
//! Three properties hold throughout, and each is a test:
//!
//! * **A recycled pid is never signalled.** Every seed and every member is
//!   addressed by identity; a live process whose pid matches a dead member's
//!   but whose start time does not is not the member and is left running.
//! * **Another session's or another user's processes are never touched.** The
//!   tag sweep compares the session id exactly, and the kernel serves a
//!   process's environment only to a reader privileged for it, so another
//!   user's process reads as "no tag" rather than as a match.
//! * **Two sweeps never fight.** Each lease is held under an exclusive
//!   `flock` on `<session_id>.lock` while it is reaped; a second `ah` finding
//!   the lock held skips that lease instead of signalling the same tree
//!   twice (and instead of blocking the command it is delaying).
//!
//! # The time bound
//!
//! The sweep runs on paths a user is waiting on — `ah` startup, a new
//! session — so it takes a [`Duration`] budget and stops starting new work
//! once it is spent, leaving the rest for the next sweep. The common case
//! costs one `read_dir` of an empty directory.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The environment variable every process of a session inherits, and the one
/// the sweep's OS-level association matches on.
pub const SESSION_ID_ENV: &str = "AH_SESSION_ID";

/// The lease format this build writes and understands. A lease of another
/// version is left alone rather than acted on: the file says which processes
/// may be signalled, and a reader that does not understand it must not guess.
pub const LEASE_VERSION: u32 = 1;

/// The most members one lease records. A session runs a handful of taken-over
/// commands, each a small tree; the bound keeps a runaway fork bomb from
/// growing the file without limit, and the environment tag sweep still
/// reaches anything the list could not hold.
pub const MAX_TRACKED_MEMBERS: usize = 4096;

/// A process named the way every signal in this module addresses one: by pid
/// **and** start time, so a pid the kernel has since handed to another process
/// is never mistaken for it.
///
/// The start time is [`ah_proc_contain::walk::start_time`]'s — microseconds
/// since the epoch on macOS, kernel ticks since boot on Linux — so the whole
/// reaper, the containment handles and the lease all compare the same number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProcessIdentity {
    /// The process id.
    pub pid: u32,
    /// Its start time, which with the pid is its identity.
    pub start_time: u64,
}

impl ProcessIdentity {
    /// The identity of `pid` as the process table reads it now, or `None`
    /// when no such process is **running**.
    ///
    /// A zombie is not running: it holds a pid until its parent reaps it but
    /// cannot execute a single instruction, and a sweep that counted one as a
    /// survivor would keep its session's lease for ever — the parent that
    /// would reap it is the Agent Harbor process that crashed.
    #[must_use]
    pub fn of(pid: u32) -> Option<Self> {
        let signed = i32::try_from(pid).ok()?;
        let stat = ah_proc_contain::walk::read_stat(signed)?;
        (!stat.zombie).then_some(Self {
            pid,
            start_time: stat.start,
        })
    }

    /// This process's own identity (the owner a lease records).
    #[must_use]
    pub fn current() -> Option<Self> {
        Self::of(std::process::id())
    }

    /// Whether the pid still names **this** process, running.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        Self::of(self.pid) == Some(*self)
    }
}

/// The persisted record of one session's live, Agent-Harbor-owned processes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLease {
    /// [`LEASE_VERSION`] when this build wrote it.
    pub version: u32,
    /// The session whose processes these are. Also the value the sweep's
    /// environment tag must equal exactly.
    pub session_id: String,
    /// The Agent Harbor process that owns them. While it is alive the lease
    /// is none of a sweep's business.
    pub owner: ProcessIdentity,
    /// Linux cgroup v2 directories created for the session (empty elsewhere).
    #[serde(default)]
    pub cgroup_paths: Vec<PathBuf>,
    /// Every taken-over root and remembered descendant, by identity.
    #[serde(default)]
    pub tracked_members: Vec<ProcessIdentity>,
}

impl SessionLease {
    /// A lease for `session_id` owned by this process.
    #[must_use]
    pub fn new(session_id: impl Into<String>, owner: ProcessIdentity) -> Self {
        Self {
            version: LEASE_VERSION,
            session_id: session_id.into(),
            owner,
            cgroup_paths: Vec::new(),
            tracked_members: Vec::new(),
        }
    }
}

/// Where leases live: `<run dir>/leases`, under the same base every other
/// piece of Agent Harbor state uses (so an `AH_HOME` that isolates a test
/// isolates its leases, and a sweep in one worktree never reaps another's).
#[must_use]
pub fn default_lease_dir() -> Option<PathBuf> {
    Some(ah_domain_types::ah_run_dir()?.join("leases"))
}

/// The lease file of `session_id` in `dir`.
///
/// The session id is used as a file name, so one that is not a plain
/// identifier is refused rather than escaped: a lease path is also a lock
/// path, and a session id with a separator in it could name a file outside
/// the lease directory.
fn lease_path(dir: &Path, session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty()
        || session_id.len() > 128
        || !session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        || session_id.starts_with('.')
    {
        return None;
    }
    Some(dir.join(format!("{session_id}.json")))
}

/// Create `dir` (and its parents) with the private mode a run directory has.
fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Owner-only: the lease names processes a reader could signal, and
        // the sibling `background/` directory holds the control sockets.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write `lease` to its file atomically: a temporary file in the same
/// directory, then `rename`, so a reader never sees a half-written lease and
/// a crash mid-write leaves the previous one.
fn write_atomically(dir: &Path, lease: &SessionLease) -> io::Result<PathBuf> {
    let path = lease_path(dir, &lease.session_id).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{:?} is not a usable session id for a lease file name",
                lease.session_id
            ),
        )
    })?;
    ensure_private_dir(dir)?;
    let temporary = dir.join(format!(".{}.{}.tmp", lease.session_id, std::process::id()));
    let body = serde_json::to_vec_pretty(lease)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    std::fs::write(&temporary, &body)?;
    match std::fs::rename(&temporary, &path) {
        Ok(()) => Ok(path),
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            Err(error)
        }
    }
}

/// The writer's side of a session's lease: the owner keeps one, records every
/// process it takes over, and releases it once its teardown has confirmed the
/// tree is dead.
///
/// Every operation is best-effort and logged: a lease that cannot be written
/// loses crash recovery for that session, which must never stop the session
/// itself from running.
#[derive(Debug)]
pub struct LeaseJournal {
    dir: PathBuf,
    lease: SessionLease,
    /// Members already written, so a refresh that learns nothing new does no
    /// I/O (the walker reports the same tree on every tick).
    written: BTreeSet<ProcessIdentity>,
    /// The lease file is on disk (so [`Self::release`] has something to
    /// remove and a failed first write is retried).
    persisted: bool,
}

impl LeaseJournal {
    /// Open the journal of `session_id` in the default lease directory, owned
    /// by this process. `None` when there is no lease directory to write in
    /// or the session id cannot name a file.
    #[must_use]
    pub fn open(session_id: &str) -> Option<Self> {
        Self::in_dir(default_lease_dir()?, session_id)
    }

    /// [`Self::open`] in an explicit directory (tests, and a caller that
    /// resolved the run directory itself).
    #[must_use]
    pub fn in_dir(dir: impl Into<PathBuf>, session_id: &str) -> Option<Self> {
        let dir = dir.into();
        lease_path(&dir, session_id)?;
        let owner = ProcessIdentity::current()?;
        let mut journal = Self {
            dir,
            lease: SessionLease::new(session_id, owner),
            written: BTreeSet::new(),
            persisted: false,
        };
        // A session's lease exists from the moment the session starts, before
        // anything is taken over: a recorder killed between its first command
        // and its first takeover still leaves the tag sweep a session to look
        // for.
        journal.persist();
        Some(journal)
    }

    /// The lease as it stands.
    #[must_use]
    pub fn lease(&self) -> &SessionLease {
        &self.lease
    }

    /// The session this journal is for.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.lease.session_id
    }

    /// Record `members` as processes this session owns, writing the lease
    /// again when any of them is new.
    ///
    /// Called when a command is taken over (with its root) and whenever the
    /// walker observes the tree again (with its members), so a descendant
    /// that appears after the takeover is a seed of the next sweep too.
    pub fn track(&mut self, members: impl IntoIterator<Item = ProcessIdentity>) {
        let mut added = false;
        for member in members {
            if self.lease.tracked_members.len() >= MAX_TRACKED_MEMBERS {
                break;
            }
            if self.written.insert(member) {
                self.lease.tracked_members.push(member);
                added = true;
            }
        }
        if added || !self.persisted {
            self.persist();
        }
    }

    /// Record a Linux cgroup v2 directory the session created.
    pub fn track_cgroup(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        if !self.lease.cgroup_paths.contains(&path) {
            self.lease.cgroup_paths.push(path);
            self.persist();
        }
    }

    /// Remove the lease: the owner's teardown has confirmed the tree is dead,
    /// so there is nothing left for a sweep to find.
    ///
    /// A caller whose teardown reported survivors must **not** call this: the
    /// lease is what a later `ah` uses to finish the job.
    pub fn release(&mut self) {
        let Some(path) = lease_path(&self.dir, &self.lease.session_id) else {
            return;
        };
        match std::fs::remove_file(&path) {
            Ok(()) | Err(_) => {}
        }
        let _ = std::fs::remove_file(lock_path(&path));
        self.persisted = false;
        tracing::debug!(
            component = "ah-background-proc",
            operation = "lease",
            session_id = %self.lease.session_id,
            lease = %path.display(),
            "released the session's process lease: its taken-over trees are confirmed dead"
        );
    }

    fn persist(&mut self) {
        match write_atomically(&self.dir, &self.lease) {
            Ok(path) => {
                self.persisted = true;
                tracing::debug!(
                    component = "ah-background-proc",
                    operation = "lease",
                    session_id = %self.lease.session_id,
                    lease = %path.display(),
                    members = self.lease.tracked_members.len(),
                    "persisted the session's process lease"
                );
            }
            Err(error) => {
                self.persisted = false;
                tracing::warn!(
                    component = "ah-background-proc",
                    operation = "lease",
                    session_id = %self.lease.session_id,
                    dir = %self.dir.display(),
                    "could not persist the session's process lease ({error}); a crash of this \
                     recorder would leave its taken-over processes to be found by their session \
                     tag alone"
                );
            }
        }
    }
}

/// The lock file beside a lease.
fn lock_path(lease: &Path) -> PathBuf {
    lease.with_extension("lock")
}

/// What one [`reap_orphaned_leases_in`] did. Every count is of leases unless
/// its name says processes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReapReport {
    /// Lease files read.
    pub leases_seen: usize,
    /// Leases whose owner was still alive, left untouched.
    pub owners_alive: usize,
    /// Leases another sweep held the lock on, left for it.
    pub locked_elsewhere: usize,
    /// Leases reaped and removed.
    pub reaped: usize,
    /// Leases whose tree could not be proven dead, kept for the next sweep.
    pub incomplete: usize,
    /// Leases this build will not act on (a version it does not understand,
    /// or a file that does not parse).
    pub unreadable: usize,
    /// Processes this sweep terminated.
    pub processes_terminated: usize,
    /// The budget ran out before every lease was looked at.
    pub budget_exhausted: bool,
}

/// Sweep the default lease directory. See [`reap_orphaned_leases_in`].
pub fn reap_orphaned_leases(budget: Duration) -> ReapReport {
    match default_lease_dir() {
        Some(dir) => reap_orphaned_leases_in(&dir, budget),
        None => ReapReport::default(),
    }
}

/// Reap every lease in `dir` whose owner is gone, spending at most `budget`.
///
/// Safe to run concurrently from several processes, and safe to run when
/// nothing crashed: a lease whose owner is alive is read and left alone. See
/// the module documentation for what each recovery does and what the sweep
/// may never touch.
pub fn reap_orphaned_leases_in(dir: &Path, budget: Duration) -> ReapReport {
    let deadline = Instant::now() + budget;
    let mut report = ReapReport::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        // No lease directory yet is the ordinary case: nothing has ever been
        // taken over on this host.
        return report;
    };
    let mut leases: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    leases.sort();
    for path in leases {
        if Instant::now() >= deadline {
            report.budget_exhausted = true;
            tracing::debug!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                "the crash-recovery sweep's budget ran out; the remaining leases are left for \
                 the next sweep"
            );
            break;
        }
        report.leases_seen += 1;
        reap_one(&path, deadline, &mut report);
    }
    if report.reaped > 0 || report.processes_terminated > 0 {
        tracing::info!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            leases_seen = report.leases_seen,
            reaped = report.reaped,
            processes_terminated = report.processes_terminated,
            "reaped processes a crashed Agent Harbor left behind"
        );
    }
    report
}

/// Reap the lease at `path`, if its owner is gone and no other sweep holds it.
fn reap_one(path: &Path, deadline: Instant, report: &mut ReapReport) {
    let Some(lease) = read_lease(path) else {
        // A lease that vanished between the listing and the read was reaped
        // by another sweep; only one this build will not act on is
        // "unreadable".
        if path.exists() {
            report.unreadable += 1;
        }
        return;
    };
    // Cheap check first: a live owner is the overwhelmingly common case, and
    // it must cost no lock and no process-table walk.
    if lease.owner.is_alive() {
        report.owners_alive += 1;
        return;
    }
    let Some(_lock) = LeaseLock::acquire(&lock_path(path)) else {
        report.locked_elsewhere += 1;
        tracing::debug!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            session_id = %lease.session_id,
            "another process is already reaping this lease"
        );
        return;
    };
    // Re-read under the lock: between the two reads the lease may have been
    // reaped and removed, or rewritten by a restarted owner.
    let Some(lease) = read_lease(path) else {
        return;
    };
    if lease.owner.is_alive() {
        report.owners_alive += 1;
        return;
    }
    tracing::info!(
        component = "ah-background-proc",
        operation = "reap_orphaned_leases",
        session_id = %lease.session_id,
        owner_pid = lease.owner.pid,
        members = lease.tracked_members.len(),
        "an Agent Harbor process died without releasing its session's processes; reaping them"
    );

    let mut clean = reap_cgroups(&lease);

    let mut terminated = 0usize;
    for member in &lease.tracked_members {
        if Instant::now() >= deadline {
            report.budget_exhausted = true;
            clean = false;
            break;
        }
        let outcome = terminate_identified_tree(*member);
        terminated += outcome.terminated;
        clean &= outcome.survivors.is_empty();
    }

    // The tag sweep runs even when every seed was already gone: its whole
    // purpose is the descendant that left the tree before the crash.
    if Instant::now() < deadline {
        let outcome = reap_by_session_tag(&lease.session_id, deadline);
        terminated += outcome.terminated;
        clean &= outcome.survivors.is_empty();
    } else {
        report.budget_exhausted = true;
        clean = false;
    }

    report.processes_terminated += terminated;
    if clean {
        let _ = std::fs::remove_file(path);
        report.reaped += 1;
    } else {
        report.incomplete += 1;
        tracing::warn!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            session_id = %lease.session_id,
            "the orphaned session's processes are not all proven dead; keeping its lease so the \
             next sweep finishes the job"
        );
    }
}

/// Read and validate one lease file.
fn read_lease(path: &Path) -> Option<SessionLease> {
    let body = std::fs::read(path).ok()?;
    let lease: SessionLease = match serde_json::from_slice(&body) {
        Ok(lease) => lease,
        Err(error) => {
            tracing::warn!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                lease = %path.display(),
                "ignoring a lease file that does not parse ({error}); it names processes that \
                 may be signalled, so it is never guessed at"
            );
            return None;
        }
    };
    if lease.version != LEASE_VERSION {
        tracing::warn!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            lease = %path.display(),
            version = lease.version,
            "ignoring a lease written in a format this build does not understand"
        );
        return None;
    }
    // A lease whose file name is not its session id is not this session's
    // lease: acting on it would let a file dropped in the directory name any
    // session's tag.
    let expected = lease_path(path.parent().unwrap_or(Path::new(".")), &lease.session_id)?;
    if expected != path {
        tracing::warn!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            lease = %path.display(),
            "ignoring a lease whose file name is not its session id"
        );
        return None;
    }
    Some(lease)
}

/// An exclusive, non-blocking hold on one lease. Dropping it releases the
/// lock; the file is left behind (removing it would race another holder).
struct LeaseLock {
    file: std::fs::File,
}

impl LeaseLock {
    /// Take the lock, or `None` when another process holds it (or the file
    /// cannot be created, in which case no sweep can safely proceed).
    fn acquire(path: &Path) -> Option<Self> {
        let file = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(path);
        let file = file.ok()?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: an owned, open descriptor.
            let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if locked != 0 {
                return None;
            }
        }
        Some(Self { file })
    }
}

#[cfg(unix)]
impl Drop for LeaseLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: an owned, open descriptor; the lock is released with it in
        // any case, this just does not wait for the close.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// What terminating one tree achieved.
#[derive(Debug, Default)]
struct TerminationOutcome {
    /// How many processes were signalled to death.
    terminated: usize,
    /// Pids still alive afterwards (empty on success).
    survivors: Vec<u32>,
}

/// Terminate the tree rooted at `root` — but only if `root` still names the
/// process the lease recorded.
///
/// The whole walk is identity-pinned: [`ah_proc_contain::walk::Guard`] arms
/// only for a live process with the recorded start time, admits a descendant
/// only after re-reading its parent links up to the anchor, and re-checks the
/// identity immediately before every signal. A pid the kernel reused is
/// therefore never signalled, whether it took the root's pid or a member's.
fn terminate_identified_tree(root: ProcessIdentity) -> TerminationOutcome {
    use ah_proc_contain::walk::{Guard, Walker};

    let mut outcome = TerminationOutcome::default();
    let Ok(anchor) = i32::try_from(root.pid) else {
        return outcome;
    };
    // The recorded process is gone, or its pid now names another process:
    // there is nothing of this seed left to terminate, and the pid's current
    // occupant is none of our business.
    if !root.is_alive() {
        return outcome;
    }
    let Some(mut guard) = Guard::new(anchor, root.start_time) else {
        return outcome;
    };
    let mut walker = Walker::with_capacity(64);

    // Freeze first, root included, so nothing forks past the membership
    // snapshot, and remember every member **before** anything is asked to
    // exit: a parent that dies first orphans its children, which the PPID
    // walk can then no longer attribute to this tree. The remembered set is
    // what still reaches them, because every signal through the guard is
    // re-checked against the member's own `(pid, start_time)` rather than
    // against its ancestry.
    signal_root(root, libc::SIGSTOP);
    walker.remember(&mut guard);
    guard.signal_members(libc::SIGSTOP);
    walker.remember(&mut guard);
    let snapshot: Vec<ProcessIdentity> = std::iter::once(root)
        .chain(guard.members().iter().filter_map(|&(pid, start)| {
            u32::try_from(pid).ok().map(|pid| ProcessIdentity {
                pid,
                start_time: start,
            })
        }))
        .collect();

    guard.signal_members(libc::SIGTERM);
    signal_root(root, libc::SIGTERM);
    let dead = |member: &ProcessIdentity| !member.is_alive();
    wait_until(crate::containment::DEFAULT_GRACEFUL_TIMEOUT, || {
        snapshot.iter().all(dead)
    });

    // The escalation a hung tree needs. `signal_members` reaches a member
    // whose parent has already exited — the stopped `setsid()` grandchild
    // that ignores `SIGTERM` is exactly that process — and `kill_tree` adds
    // anything that appeared below the anchor since the snapshot.
    guard.signal_members(libc::SIGKILL);
    walker.kill_tree(&mut guard);
    signal_root(root, libc::SIGKILL);
    wait_until(crate::containment::DEFAULT_FORCE_TIMEOUT, || {
        snapshot.iter().all(dead)
    });

    // What this call actually ended: every process it froze that is no
    // longer running. Counting signals instead would count a member twice
    // (frozen, then killed) and miss one that `SIGTERM` was enough for.
    outcome.terminated = snapshot.iter().filter(|member| dead(member)).count();
    outcome.survivors = snapshot
        .iter()
        .filter(|member| member.is_alive())
        .map(|member| member.pid)
        .collect();
    if !outcome.survivors.is_empty() {
        tracing::warn!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            root = root.pid,
            survivors = ?outcome.survivors,
            "a crashed session's process tree had survivors after the termination sequence"
        );
    }
    outcome
}

/// Signal the tree's **root**, which the guard deliberately refuses: a guard
/// armed at an anchor signals that anchor's descendants, never the anchor
/// itself. The identity is re-checked here immediately before the `kill`, so
/// the recycled-pid guarantee is the same.
///
/// Returns whether the signal was delivered.
fn signal_root(root: ProcessIdentity, signal: libc::c_int) -> bool {
    let Ok(pid) = i32::try_from(root.pid) else {
        return false;
    };
    // `kill(0, …)` is "my process group" and `kill(1, …)` is init; neither is
    // ever a tree root, and signalling this process would kill the sweep.
    if pid <= 1 || root.pid == std::process::id() {
        return false;
    }
    if !root.is_alive() {
        return false;
    }
    // SAFETY: a positive pid, checked to name the recorded process in the
    // instruction before this one.
    unsafe { libc::kill(pid, signal) == 0 }
}

/// Poll `done` until it is true or `budget` is spent.
fn wait_until(budget: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The environment tag sweep: processes reparented to pid 1 whose kernel
/// environment names `session_id`, and their trees.
fn reap_by_session_tag(session_id: &str, deadline: Instant) -> TerminationOutcome {
    let mut outcome = TerminationOutcome::default();
    let orphans = reparented_pids();
    if orphans.is_empty() {
        return outcome;
    }
    for pid in orphans {
        if Instant::now() >= deadline {
            outcome.survivors.push(pid);
            break;
        }
        // The kernel serves a process's environment only to a reader
        // privileged for it, so another user's process answers with an error
        // here and is skipped — never matched, never signalled.
        let tagged = match ah_proc_inspect::process_env_var(pid, SESSION_ID_ENV) {
            Ok(Some(value)) => value == session_id,
            Ok(None) | Err(_) => false,
        };
        if !tagged {
            continue;
        }
        let Some(identity) = ProcessIdentity::of(pid) else {
            continue;
        };
        tracing::info!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            session_id,
            pid,
            "a process of the crashed session was reparented away from its tree; its kernel \
             environment still names the session, so it is terminated with it"
        );
        let terminated = terminate_identified_tree(identity);
        outcome.terminated += terminated.terminated + 1;
        outcome.survivors.extend(terminated.survivors);
    }
    outcome
}

/// Every process whose parent is pid 1 — the ones that could have left a
/// tree. A process still inside its tree is reached by the walk instead.
fn reparented_pids() -> Vec<u32> {
    let mut walker = ah_proc_contain::walk::Walker::with_capacity(512);
    walker
        .descendants(1)
        .into_iter()
        .filter(|entry| entry.ppid() == 1)
        .filter_map(|entry| u32::try_from(entry.pid()).ok())
        .filter(|pid| *pid != std::process::id())
        .collect()
}

/// Kill and remove the Linux cgroup v2 directories a crashed session created.
///
/// Returns whether every directory named is gone afterwards. On a platform
/// with no cgroups the lease names none and this is a no-op reporting
/// success.
fn reap_cgroups(lease: &SessionLease) -> bool {
    let mut clean = true;
    for path in &lease.cgroup_paths {
        if !path.exists() {
            continue;
        }
        // `cgroup.kill` is the whole point of the cgroup backstop: it
        // `SIGKILL`s every process in the cgroup **and its descendants**
        // atomically, so nothing can fork out from under the sweep. (Kernel
        // 5.14 and later; on an older kernel the write fails and the
        // identity-pinned walk and the tag sweep are what reap the session.)
        let kill = path.join("cgroup.kill");
        if let Err(error) = std::fs::write(&kill, b"1") {
            tracing::debug!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                cgroup = %path.display(),
                "cgroup.kill is unavailable ({error}); the identity-pinned walk and the session \
                 tag sweep reap this session instead"
            );
        }
        // The directory can only be removed once it is empty of processes,
        // which `cgroup.kill` makes true promptly but not instantly.
        let mut removed = false;
        wait_until(Duration::from_millis(500), || {
            removed = std::fs::remove_dir(path).is_ok();
            removed || !path.exists()
        });
        if path.exists() {
            clean = false;
            tracing::warn!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                cgroup = %path.display(),
                "the crashed session's cgroup still exists after cgroup.kill"
            );
        } else {
            tracing::info!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                cgroup = %path.display(),
                "killed and removed a crashed session's cgroup"
            );
        }
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_id_that_is_not_a_plain_identifier_names_no_lease_file() {
        let dir = Path::new("/run/leases");
        assert!(lease_path(dir, "ses_abc-1.2").is_some());
        for bad in ["", "../escape", "a/b", ".hidden", "with space"] {
            assert!(lease_path(dir, bad).is_none(), "{bad}");
        }
        assert!(lease_path(dir, &"x".repeat(129)).is_none());
    }

    #[test]
    fn a_lease_round_trips_through_its_file() {
        let dir = tempfile::tempdir().expect("scratch");
        let mut journal =
            LeaseJournal::in_dir(dir.path(), "ses_round_trip").expect("open the journal");
        journal.track([ProcessIdentity {
            pid: 4242,
            start_time: 7,
        }]);
        let path = lease_path(dir.path(), "ses_round_trip").expect("path");
        let read = read_lease(&path).expect("read the lease back");
        assert_eq!(read.session_id, "ses_round_trip");
        assert_eq!(
            read.tracked_members,
            vec![ProcessIdentity {
                pid: 4242,
                start_time: 7
            }]
        );
        assert_eq!(
            read.owner,
            ProcessIdentity::current().expect("own identity")
        );
        journal.release();
        assert!(!path.exists(), "release removes the lease");
    }

    /// A lease whose owner is this very process is a live session's: a sweep
    /// reads it, leaves it alone and signals nothing.
    #[test]
    fn a_lease_whose_owner_is_alive_is_left_alone() {
        let dir = tempfile::tempdir().expect("scratch");
        let mut journal = LeaseJournal::in_dir(dir.path(), "ses_alive").expect("open");
        journal.track([ProcessIdentity {
            pid: 999_999,
            start_time: 1,
        }]);
        let report = reap_orphaned_leases_in(dir.path(), Duration::from_secs(5));
        assert_eq!(report.leases_seen, 1);
        assert_eq!(report.owners_alive, 1);
        assert_eq!(report.reaped, 0);
        assert!(
            lease_path(dir.path(), "ses_alive").is_some_and(|path| path.exists()),
            "a live session's lease is kept"
        );
    }

    /// A file in the lease directory that this build does not understand is
    /// never acted on: it names processes a sweep would signal.
    #[test]
    fn an_unreadable_or_foreign_lease_is_ignored() {
        let dir = tempfile::tempdir().expect("scratch");
        std::fs::write(dir.path().join("ses_garbage.json"), b"{not json").expect("write");
        std::fs::write(
            dir.path().join("ses_future.json"),
            serde_json::json!({
                "version": LEASE_VERSION + 1,
                "session_id": "ses_future",
                "owner": { "pid": 2, "start_time": 1 },
            })
            .to_string(),
        )
        .expect("write");
        // A lease whose body names another session than its file name: the
        // file name is what a sweep trusts.
        std::fs::write(
            dir.path().join("ses_mismatch.json"),
            serde_json::to_string(&SessionLease::new(
                "ses_other",
                ProcessIdentity {
                    pid: 2,
                    start_time: 1,
                },
            ))
            .expect("serialize"),
        )
        .expect("write");
        let report = reap_orphaned_leases_in(dir.path(), Duration::from_secs(5));
        assert_eq!(report.leases_seen, 3);
        assert_eq!(report.unreadable, 3);
        assert_eq!(report.reaped, 0);
    }

    /// The sweep stops starting work once its budget is spent, so it can be
    /// run on a path a user is waiting on.
    #[test]
    fn the_sweep_stops_at_its_budget() {
        let dir = tempfile::tempdir().expect("scratch");
        for index in 0..8 {
            let mut journal =
                LeaseJournal::in_dir(dir.path(), &format!("ses_budget{index}")).expect("open");
            journal.track([]);
        }
        let report = reap_orphaned_leases_in(dir.path(), Duration::ZERO);
        assert!(report.budget_exhausted, "a zero budget starts no work");
        assert_eq!(report.leases_seen, 0);
        assert_eq!(report.processes_terminated, 0);
    }

    /// An empty (or missing) lease directory is the ordinary case and costs
    /// one directory read.
    /// The identity-pinned termination itself, in isolation: a live process
    /// named by `(pid, start_time)` is ended, and the same pid with another
    /// start time is not.
    #[test]
    fn an_identified_tree_is_terminated_and_a_recycled_pid_is_not() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("120")
            .spawn()
            .expect("spawn a probe process");
        let pid = child.id();
        let identity = ProcessIdentity::of(pid).expect("the probe is running");

        // A seed whose start time does not match is not this process.
        let recycled = ProcessIdentity {
            pid,
            start_time: identity.start_time.wrapping_add(1),
        };
        let skipped = terminate_identified_tree(recycled);
        assert_eq!(skipped.terminated, 0, "a recycled pid is not signalled");
        assert!(ProcessIdentity::of(pid).is_some(), "it is still running");

        let outcome = terminate_identified_tree(identity);
        assert!(
            outcome.terminated >= 1,
            "the identified process is terminated: {outcome:?}"
        );
        assert!(
            outcome.survivors.is_empty(),
            "nothing survives: {outcome:?}"
        );
        assert!(
            ProcessIdentity::of(pid).is_none(),
            "the process is really gone, not merely signalled"
        );
        let _ = child.wait();
    }

    #[test]
    fn a_missing_lease_directory_is_not_an_error() {
        let dir = tempfile::tempdir().expect("scratch");
        let report = reap_orphaned_leases_in(&dir.path().join("never-created"), Duration::ZERO);
        assert_eq!(report, ReapReport::default());
    }
}
