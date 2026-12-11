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
//! <state base>/run/leases/<session_id>.json
//! ```
//!
//! where `<state base>` is [`ah_domain_types::ah_state_base_dir`]'s —
//! `~/Library/Application Support/agent-harbor` on macOS,
//! `${XDG_STATE_HOME:-~/.local/state}/agent-harbor` on Linux,
//! `%LOCALAPPDATA%\agent-harbor` on Windows, or `AH_HOME` when it is set.
//!
//! The file holds the session, the owning process's identity, the boot the
//! lease was written in, the Linux cgroup directories the session created, and
//! the identity of every taken-over root and remembered descendant. It is
//! written atomically (a temporary file in the same directory, then `rename`),
//! and it is removed **only** once a teardown has confirmed the tree is dead —
//! a lease that outlives its tree costs one sweep, a lease deleted too early
//! loses the tree for ever.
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
//!    directories are then removed. The directories come from the lease's
//!    `cgroup_paths`, which [`LeaseJournal::track_cgroup`] fills from
//!    [`TreeContainment::cgroup_dir`](crate::TreeContainment::cgroup_dir)
//!    whenever a tree is taken over under a containment tier that created
//!    one. The Linux tier does (Agent Notification Channel M13), where the
//!    host delegates the cgroup the tree's root is in; macOS has no cgroups, so
//!    `cgroup_paths` is empty there and the kill-and-remove half below is
//!    exercised by its own test instead.
//! 2. **The identity-pinned tree walk.** Each `tracked_members` seed is
//!    checked against the live process table by `(pid, start_time)` and, when
//!    it still names the same process, its whole tree — including children it
//!    spawned after the crash — is terminated through the guarded
//!    `SIGSTOP` → `SIGTERM` → `SIGKILL` sequence
//!    ([`ah_proc_contain::walk`], which re-checks the identity before every
//!    signal).
//! 3. **The environment tag sweep.** A descendant that double-forked and was
//!    reparented away from it has no link left to the tree, but it
//!    still carries the `AH_SESSION_ID` its `execve` gave it in its **kernel**
//!    environment, which it cannot edit away. Every process whose kernel
//!    environment names *this* session and whose parent's does not has left
//!    its tree, wherever it was reparented (pid 1, or a child subreaper such
//!    as `systemd --user`), and is terminated with its tree the same guarded
//!    way. The lease is read again between the scan and the first signal: a
//!    session resumed under the same id rewrites it before launching
//!    anything, so a rewritten lease means the scan may have seen the live
//!    incarnation, and nothing is signalled.
//!
//! Five properties hold throughout, and each is a test:
//!
//! * **A recycled pid is never signalled.** Every seed and every member is
//!   addressed by identity; a live process whose pid matches a dead member's
//!   but whose start time does not is not the member and is left running.
//! * **Another session's or another user's processes are never touched.** The
//!   tag sweep compares the session id exactly, and the kernel serves a
//!   process's environment only to a reader privileged for it, so another
//!   user's process reads as "no tag" rather than as a match.
//! * **A process this one descends from is never signalled.** See
//!   "The ancestor guard" below.
//! * **An unreadable probe never reaps.** See "Failing closed" below.
//! * **Two sweeps never fight.** Each lease is held under an exclusive
//!   `flock` on `<session_id>.lock` while it is reaped; a second `ah` finding
//!   the lock held skips that lease instead of signalling the same tree
//!   twice (and instead of blocking the command it is delaying).
//!
//! # Failing closed
//!
//! Reading a process's state can fail without the process being gone: the
//! kernel may refuse the read ([`ah_proc_contain::walk::Probe::Hidden`]) or
//! the read may fail for a reason that says nothing at all — a shortage of
//! descriptors or memory, a malformed record
//! ([`ah_proc_contain::walk::Probe::Unknown`]). Treating either as "not
//! running" is the worst bug this module could have: the owner of a **live**
//! session would read as dead once, and the sweep would terminate a running
//! session's trees. So every liveness decision here fails closed, exactly as
//! `ah_proc_contain::walk` does ("Unknown state is never taken for an exit"):
//!
//! * [`ProcessIdentity::is_alive`] is "**not proven dead**" — an unreadable
//!   probe answers `true`. It decides whether a lease is left alone, whether
//!   a tree is proven dead, and what counts as a survivor.
//! * [`ProcessIdentity::is_confirmed_running`] is "**proven to be this
//!   process, running**" — an unreadable probe answers `false`. It decides
//!   whether anything is signalled.
//!
//! The two together mean an unreadable process is neither reaped nor
//! forgotten: nothing is signalled, and its lease is kept for the next sweep.
//!
//! A pid whose state cannot be read is not the same as a pid that is not
//! ours, so an unreadable probe is resolved further with `kill(pid, 0)`,
//! which needs no read access: `ESRCH` means the pid names nothing (the owner
//! is gone), `EPERM` means it names a **different user's** process, and an
//! Agent Harbor process of this user with that pid is therefore gone too.
//! Only "the pid exists, belongs to this user, and its state cannot be read"
//! is genuinely unknown, and that state is transient by nature, so the owner
//! probe retries it [`OWNER_PROBE_ATTEMPTS`] times before giving up.
//!
//! A lease whose owner stays unreadable is **not** reaped and does not leak
//! silently: it is counted as [`ReapReport::owners_unreadable`] and logged at
//! `WARN` on every sweep, naming the lease file and the owner pid, because
//! the resolution is a human's — confirm the pid is not an Agent Harbor
//! process and delete the file. The processes it names are then reaped by the
//! next sweep (once the probe succeeds) or by the reboot that clears the
//! lease (see "Leases do not outlive a boot").
//!
//! # The ancestor guard
//!
//! A sweep runs inside some process tree, and after a recorder crash that
//! tree can be the very one being reaped: the agent the recorder launched is
//! orphaned and still carries the session's `AH_SESSION_ID`, so an
//! `ah` command **the agent itself runs** would find its own parent in the
//! tag sweep. Signalling it would kill the process that is waiting for this
//! command's output.
//!
//! So the sweep never signals this process or any process it descends from —
//! the same guarantee [`ah_proc_contain::walk::Guard`] already gives for tree
//! members (`Refusal::Ancestor`), extended to the two places that address a
//! pid outside the guard: the seed roots and the tag sweep's orphans. A lease
//! skipped for this reason is **kept**, counted as
//! [`ReapReport::incomplete`], and reaped by the next `ah` that is not a
//! descendant of it.
//!
//! # Leases do not outlive a boot
//!
//! On Linux a process's start time is measured in clock ticks **since boot**,
//! so after a reboot a `(pid, start_time)` pair can name a completely
//! different process; the leases, which live under the state root, survive
//! the reboot that invalidates them. Each lease therefore records the boot it
//! was written in ([`current_boot_id`], `/proc/sys/kernel/random/boot_id`),
//! and a lease from another boot is deleted unread: nothing it names can
//! still be running. macOS needs no boot id — its start time is absolute
//! microseconds since the epoch — and records none; a lease whose boot id and
//! this host's disagree about even *existing* is refused rather than guessed
//! at.
//!
//! # The time bound
//!
//! The sweep runs on paths a user is waiting on — `ah` startup, a new
//! session — so it takes a [`Duration`] budget, and the budget is a real
//! wall-clock bound rather than a start-work one: every wait inside it (the
//! `SIGTERM` grace period, the post-`SIGKILL` drain, the cgroup removal
//! poll) is clamped to what is left of the budget, and no new seed or orphan
//! is started once it is spent.
//!
//! A tree is never left half-terminated by the clamp. The signals are always
//! sent in order and always reach `SIGKILL`, which a stopped process cannot
//! block; only the *waiting for them to take effect* is shortened, and only
//! when the budget cannot afford the whole wait (`SweepContext::grace`), so
//! the sweep at session initialization is no harsher than the teardown an
//! owner performs itself. What the sweep then cannot observe it does not
//! claim: the lease is kept as [`ReapReport::incomplete`] and the next sweep,
//! for which the tree is already gone, removes it.
//!
//! The bound is the budget plus the one step in flight when it expires — a
//! process-table listing and one signal pass over one tree — which is
//! [`REAP_BUDGET_OVERRUN`] on the hosts this is measured on
//! (`the_reap_of_a_live_tree_stays_inside_its_wall_clock_budget`). With
//! [`STARTUP_REAP_BUDGET`], an `ah` invocation that finds a crashed session's
//! lease therefore costs under a second more than one that does not, and the
//! ordinary case — nothing has crashed — costs one `read_dir` of an empty
//! directory.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_proc_contain::walk::Probe;
use serde::{Deserialize, Serialize};

/// The environment variable every process of a session inherits, and the one
/// the sweep's OS-level association matches on.
pub const SESSION_ID_ENV: &str = "AH_SESSION_ID";

/// The lease format this build writes and understands. A lease of another
/// version is left alone rather than acted on: the file says which processes
/// may be signalled, and a reader that does not understand it must not guess.
///
/// Version 2 added [`SessionLease::boot_id`], without which a Linux lease
/// cannot be told from one written before the last reboot.
pub const LEASE_VERSION: u32 = 2;

/// The lease formats this build can **act on**. A version outside this set
/// is one whose meaning this build does not know, so it is left alone.
///
/// Version 1 is in the set because its field set is version 2's minus
/// `boot_id`: the same `owner`, the same `tracked_members`, the same
/// `cgroup_paths`, and it deserializes into [`SessionLease`] with
/// `boot_id: None`. Refusing it — which is what this build did before —
/// achieved nothing but a warning on every sweep, for ever, while the
/// processes it names kept running. What a missing boot id costs it is
/// stated where it is paid, in [`lease_verdict`]: on a host with a boot id
/// its `(pid, start_time)` identities cannot be trusted, so they are never
/// signalled, and the sweep falls back to the recoveries that do not depend
/// on them.
pub const SUPPORTED_LEASE_VERSIONS: &[u32] = &[1, LEASE_VERSION];

/// The most members one lease records. A session runs a handful of taken-over
/// commands, each a small tree; the bound keeps a runaway fork bomb from
/// growing the file without limit, and the environment tag sweep still
/// reaches anything the list could not hold.
pub const MAX_TRACKED_MEMBERS: usize = 4096;

/// How many times the sweep re-probes an owner whose state it could not read
/// before giving up on the lease for this sweep. An unreadable same-user
/// process is a transient condition (a shortage of descriptors or memory, a
/// torn read), so a handful of attempts a few milliseconds apart resolves
/// nearly all of them without the sweep ever reaping on a guess.
pub const OWNER_PROBE_ATTEMPTS: usize = 3;

/// How long the owner probe waits between [`OWNER_PROBE_ATTEMPTS`].
pub const OWNER_PROBE_RETRY: Duration = Duration::from_millis(5);

/// The wall-clock budget the sweep at `ah` startup is given. Every `ah`
/// invocation runs it, so it is what a user cannot notice; see "The time
/// bound" in the module documentation for what the budget does and does not
/// promise.
pub const STARTUP_REAP_BUDGET: Duration = Duration::from_millis(250);

/// The wall-clock budget the sweep at session initialization is given. A
/// session is about to start processes of its own, and five seconds of its
/// startup is worth not leaving a crashed predecessor's tree running beside
/// it; what the budget does not finish, the next sweep does.
pub const SESSION_START_REAP_BUDGET: Duration = Duration::from_secs(5);

/// The most a sweep may overrun its budget by: the step in flight when the
/// budget expires cannot be preempted, and the longest such step is one
/// process-table listing plus one signal pass over one tree. Asserted by
/// `the_reap_of_a_live_tree_stays_inside_its_wall_clock_budget`, which adds a
/// measurement-noise allowance on top of it -- see `MEASUREMENT_NOISE` there
/// for why a wall-clock reading on a busy host is not the same quantity.
pub const REAP_BUDGET_OVERRUN: Duration = Duration::from_millis(750);

/// The most ancestors of this process the sweep records in its exclusion
/// list. Deeper than any real `shell → agent → ah` chain — and a chain that
/// did exceed it would lose its *outermost* entries from the exclusion list,
/// which is the one direction that matters: the processes an `ah` is run by
/// and must not kill (the agent, its shell) are the nearest ones, and they
/// are what the first 64 entries hold.
const MAX_ANCESTRY: usize = 64;

/// A process named the way every signal in this module addresses one: by pid
/// **and** start time, so a pid the kernel has since handed to another process
/// is never mistaken for it.
///
/// The start time is [`ah_proc_contain::walk::start_time`]'s — microseconds
/// since the epoch on macOS, kernel ticks since boot on Linux — so the whole
/// reaper, the containment handles and the lease all compare the same number.
/// Because the Linux value is boot-relative, a lease also records the boot it
/// was written in; see [`current_boot_id`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProcessIdentity {
    /// The process id.
    pub pid: u32,
    /// Its start time, which with the pid is its identity.
    pub start_time: u64,
}

/// What a liveness probe could establish about a process a lease names.
///
/// The distinction is the whole point: see "Failing closed" in the module
/// documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    /// The pid names the recorded process and it is running.
    Alive,
    /// It is gone, a zombie, or its pid names a different process now.
    Exited,
    /// Its state could not be read, so nothing is known about it. Never an
    /// exit: a sweep that reaped on this would kill a live session's tree.
    Unreadable,
}

/// What `kill(pid, 0)` says about a pid whose state could not be read. The
/// signal probe needs no read access, so it still separates "gone" and
/// "another user's" from "genuinely unknown".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignalProbe {
    /// The pid exists and this process may signal it: it is this user's.
    Permitted,
    /// `EPERM` — the pid exists but belongs to another user, so it is not the
    /// Agent Harbor process the lease recorded.
    Denied,
    /// `ESRCH` — no process has that pid.
    NoSuchProcess,
    /// Anything else (`EINVAL` cannot happen for signal 0); nothing learned.
    Inconclusive,
}

/// `kill(pid, 0)`: does this pid exist, and may we signal it?
fn signal_probe(pid: u32) -> SignalProbe {
    let Ok(signed) = i32::try_from(pid) else {
        return SignalProbe::NoSuchProcess;
    };
    if signed <= 0 {
        // `kill(0, …)` is "my process group" and would answer about us.
        return SignalProbe::Inconclusive;
    }
    // SAFETY: signal 0 delivers nothing; it only performs the existence and
    // permission checks. A positive pid, so no group is addressed.
    if unsafe { libc::kill(signed, 0) } == 0 {
        return SignalProbe::Permitted;
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => SignalProbe::NoSuchProcess,
        Some(libc::EPERM) => SignalProbe::Denied,
        _ => SignalProbe::Inconclusive,
    }
}

/// Decide a recorded process's liveness from its state probe, falling back to
/// `signal` only when the state could not be read.
///
/// Split out from [`ProcessIdentity::liveness`] so the whole decision table —
/// including the states this host cannot be made to produce on demand — is
/// unit-testable (`an_unreadable_probe_never_reads_as_an_exit`).
fn decide_liveness(
    probe: Probe,
    start_time: u64,
    signal: impl FnOnce() -> SignalProbe,
) -> Liveness {
    match probe {
        // A zombie is not running: it holds a pid until its parent reaps it
        // but cannot execute a single instruction, and a sweep that counted
        // one as a survivor would keep its session's lease for ever — the
        // parent that would reap it is the Agent Harbor process that crashed.
        Probe::Live(stat) if stat.zombie || stat.start != start_time => Liveness::Exited,
        Probe::Live(_) => Liveness::Alive,
        Probe::Gone => Liveness::Exited,
        // The kernel would not describe it. That is not an exit — but it may
        // still be provably not *our* process.
        Probe::Hidden | Probe::Unknown => match signal() {
            SignalProbe::NoSuchProcess => Liveness::Exited,
            // The pid is another user's, so the Agent Harbor process of this
            // user that the lease recorded is gone.
            SignalProbe::Denied => Liveness::Exited,
            SignalProbe::Permitted | SignalProbe::Inconclusive => Liveness::Unreadable,
        },
    }
}

impl ProcessIdentity {
    /// The identity of `pid` as the process table reads it now, or `None`
    /// when it cannot be read as a **running** process.
    ///
    /// This is an identity *read*, not a liveness *test*: a process whose
    /// state the kernel will not describe has no readable start time, so it
    /// has no identity to return, and `None` here never means "it exited".
    /// [`Self::liveness`] is the test.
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

    /// What can be established about this process right now.
    #[must_use]
    pub fn liveness(&self) -> Liveness {
        let Ok(signed) = i32::try_from(self.pid) else {
            return Liveness::Exited;
        };
        decide_liveness(
            ah_proc_contain::walk::probe(signed),
            self.start_time,
            || signal_probe(self.pid),
        )
    }

    /// Whether the pid is **not proven** to have stopped naming this process.
    ///
    /// Fails closed: a probe that could not be read answers `true`. This is
    /// the predicate for "may this lease be reaped", "is this tree dead" and
    /// "did anything survive the termination" — every question whose wrong
    /// answer destroys something.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        !matches!(self.liveness(), Liveness::Exited)
    }

    /// Whether the pid **provably** names this process, running.
    ///
    /// Fails closed the other way: a probe that could not be read answers
    /// `false`. This is the predicate for "may this pid be signalled", so a
    /// pid whose occupant cannot be identified is never signalled.
    #[must_use]
    pub fn is_confirmed_running(&self) -> bool {
        matches!(self.liveness(), Liveness::Alive)
    }
}

/// The identifier of the running boot, or `None` on a platform whose process
/// start times are absolute and therefore need none.
///
/// Linux measures a process's start time in clock ticks since boot, so a
/// `(pid, start_time)` pair written before a reboot can name an unrelated
/// process after it. `/proc/sys/kernel/random/boot_id` is a fresh UUID per
/// boot (`proc(5)`, <https://man7.org/linux/man-pages/man5/proc.5.html>), so a
/// lease carrying it can be told apart from one this boot wrote. macOS start
/// times are microseconds since the epoch and never collide across boots.
#[must_use]
pub fn current_boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Whether a lease was written in the boot that is running now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BootMatch {
    /// The lease is this boot's; its `(pid, start_time)` pairs mean what they
    /// say.
    ThisBoot,
    /// The lease predates a reboot: nothing it names can still be running.
    OtherBoot,
    /// The lease and this host disagree about whether a boot id exists at all
    /// — a lease copied between platforms, or written when
    /// `/proc/sys/kernel/random/boot_id` could not be read. Its identities
    /// cannot be trusted, so it is never acted on.
    Undecidable,
}

/// Compare a lease's recorded boot id with the running one. Pure, so the
/// whole table is unit-testable on a platform that has no boot id.
fn boot_match(lease: Option<&str>, current: Option<&str>) -> BootMatch {
    match (lease, current) {
        (None, None) => BootMatch::ThisBoot,
        (Some(recorded), Some(running)) if recorded == running => BootMatch::ThisBoot,
        (Some(_), Some(_)) => BootMatch::OtherBoot,
        (None, Some(_)) | (Some(_), None) => BootMatch::Undecidable,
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
    /// The boot this lease was written in ([`current_boot_id`]): `None` on a
    /// platform whose start times are absolute. `#[serde(default)]` so a
    /// lease from an older format still parses and is refused by the version
    /// check rather than by a parse error.
    #[serde(default)]
    pub boot_id: Option<String>,
    /// Linux cgroup v2 directories created for the session (empty elsewhere).
    #[serde(default)]
    pub cgroup_paths: Vec<PathBuf>,
    /// Every taken-over root and remembered descendant, by identity.
    #[serde(default)]
    pub tracked_members: Vec<ProcessIdentity>,
}

impl SessionLease {
    /// A lease for `session_id` owned by this process, in this boot.
    #[must_use]
    pub fn new(session_id: impl Into<String>, owner: ProcessIdentity) -> Self {
        Self {
            version: LEASE_VERSION,
            session_id: session_id.into(),
            owner,
            boot_id: current_boot_id(),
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

    /// Record a Linux cgroup v2 directory the session created, so a sweep
    /// after a crash can `cgroup.kill` everything still inside it.
    ///
    /// Called by
    /// [`BackgroundProcessManager`](crate::BackgroundProcessManager) for every
    /// tree it takes over, with whatever
    /// [`TreeContainment::cgroup_dir`](crate::TreeContainment::cgroup_dir)
    /// reports. Only a cgroup containment tier reports one: the Linux tier
    /// where the host delegates the cgroup the tree's root is in, and
    /// nothing on macOS.
    pub fn track_cgroup(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        if !self.lease.cgroup_paths.contains(&path) {
            tracing::debug!(
                component = "ah-background-proc",
                operation = "lease",
                session_id = %self.lease.session_id,
                cgroup = %path.display(),
                "recorded a cgroup directory in the session's lease; a sweep after a crash \
                 kills everything still inside it"
            );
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
        remove_lease_files(&path);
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

/// Remove a lease and the lock file beside it, leaving nothing in the
/// directory for a session that is finished.
///
/// Unlinking the lock while this process still holds the `flock` is correct
/// on Unix — the lock lives on the open file description, not on the name —
/// and another sweep that had already opened the same file simply finds the
/// lease gone when it re-reads it under its own lock.
fn remove_lease_files(lease: &Path) {
    let _ = std::fs::remove_file(lease);
    let _ = std::fs::remove_file(lock_path(lease));
}

/// What one [`reap_orphaned_leases_in`] did. Every count is of leases unless
/// its name says processes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReapReport {
    /// Lease files read.
    pub leases_seen: usize,
    /// Leases whose owner was still alive, left untouched.
    pub owners_alive: usize,
    /// Leases whose owner's state could not be read even after
    /// [`OWNER_PROBE_ATTEMPTS`]. Nothing was signalled and the lease was kept:
    /// see "Failing closed" in the module documentation.
    pub owners_unreadable: usize,
    /// Leases written before the last reboot, deleted unread.
    pub from_other_boot: usize,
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

/// Reap every lease in `dir` whose owner is gone, spending at most `budget`
/// (plus at most [`REAP_BUDGET_OVERRUN`] for the step in flight when it
/// expires).
///
/// Safe to run concurrently from several processes, and safe to run when
/// nothing crashed: a lease whose owner is alive is read and left alone. See
/// the module documentation for what each recovery does and what the sweep
/// may never touch.
pub fn reap_orphaned_leases_in(dir: &Path, budget: Duration) -> ReapReport {
    reap_orphaned_leases_within(dir, budget, current_boot_id().as_deref())
}

/// [`reap_orphaned_leases_in`] with the running boot's id given explicitly.
///
/// The boot id is an input of the environment rather than of the caller, so
/// the public entry point reads it; this form exists so the boot-rollover
/// behaviour can be tested on a host whose boot cannot be changed.
pub(crate) fn reap_orphaned_leases_within(
    dir: &Path,
    budget: Duration,
    boot_id: Option<&str>,
) -> ReapReport {
    let sweep = SweepContext::new(budget, boot_id);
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
        if sweep.spent() {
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
        reap_one(&path, &sweep, &mut report);
    }
    if report.reaped > 0 || report.processes_terminated > 0 || report.from_other_boot > 0 {
        tracing::info!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            leases_seen = report.leases_seen,
            reaped = report.reaped,
            from_other_boot = report.from_other_boot,
            processes_terminated = report.processes_terminated,
            "reaped processes a crashed Agent Harbor left behind"
        );
    }
    report
}

/// How old the last sweep may be before a short-lived `ah` runs one itself
/// ([`reap_orphaned_leases_if_due`]). The daemon sweeps every
/// [`DAEMON_SWEEP_PERIOD`], half of this, so while it runs no other process
/// sweeps at all; when it is down, every process of the host together sweeps
/// at most once per interval.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// How often the per-user daemon sweeps (`specs/Auto-Daemonization.md`
/// § "Work that runs once per host", R5). Half of [`SWEEP_INTERVAL`], so the
/// stamp it leaves is never old enough for a short-lived `ah` to sweep again.
pub const DAEMON_SWEEP_PERIOD: Duration = Duration::from_secs(30);

/// The file in the lease directory whose modification time is when the last
/// complete sweep of it finished. A session id cannot start with `.`
/// ([`lease_path`]), so neither this nor [`SWEEP_LOCK`] can be a lease's.
const SWEEP_STAMP: &str = ".last-sweep";

/// The lock a stamped sweep holds, so that the processes that find the stamp
/// old at the same moment run one sweep between them, not one each.
const SWEEP_LOCK: &str = ".sweep.lock";

/// Sweep the default lease directory unless it was swept within `interval`.
/// See [`reap_orphaned_leases_if_due_in`].
pub fn reap_orphaned_leases_if_due(interval: Duration, budget: Duration) -> Option<ReapReport> {
    reap_orphaned_leases_if_due_in(&default_lease_dir()?, interval, budget)
}

/// The sweep a short-lived `ah` runs at its start: [`reap_orphaned_leases_in`],
/// but only when the last complete sweep of `dir` is older than `interval`,
/// and only in one process of all those that find it so at once. `None` when
/// it did not sweep.
///
/// Every `ah` used to sweep at its start, reading every lease: with N
/// sessions each running hooks, that is N × leases reads, about N² across the
/// host (`specs/Auto-Daemonization.md` R5). The daemon now sweeps on its own
/// period ([`reap_orphaned_leases_and_stamp`]) and leaves the stamp this
/// checks, so the ordinary cost here is one `stat`. Without a daemon, the
/// stamp still limits the host to one sweep per interval.
///
/// The stamp is written only after a sweep that looked at every lease: one
/// whose budget ran out leaves the stamp as it was, so the next `ah` carries
/// on where it stopped, as before. A directory that does not exist has
/// nothing to sweep and is not created.
pub fn reap_orphaned_leases_if_due_in(
    dir: &Path,
    interval: Duration,
    budget: Duration,
) -> Option<ReapReport> {
    if swept_within(dir, interval) {
        return None;
    }
    stamped_sweep(dir, budget, Some(interval))
}

/// The daemon's sweep of the default lease directory: every lease, whatever
/// the stamp says, then the stamp. See [`reap_orphaned_leases_and_stamp_in`].
pub fn reap_orphaned_leases_and_stamp(budget: Duration) -> Option<ReapReport> {
    reap_orphaned_leases_and_stamp_in(&default_lease_dir()?, budget)
}

/// Sweep `dir` and stamp it, so the short-lived processes skip theirs
/// ([`reap_orphaned_leases_if_due_in`]). `None` when another process is
/// sweeping it right now (that sweep stamps it) or it does not exist.
pub fn reap_orphaned_leases_and_stamp_in(dir: &Path, budget: Duration) -> Option<ReapReport> {
    stamped_sweep(dir, budget, None)
}

/// Whether `dir` was completely swept within `interval` of now. A stamp
/// dated in the future (the clock was set back) does not count: it would
/// otherwise stop every sweep until the clock caught up with it.
fn swept_within(dir: &Path, interval: Duration) -> bool {
    let Ok(modified) = std::fs::metadata(dir.join(SWEEP_STAMP)).and_then(|meta| meta.modified())
    else {
        return false;
    };
    std::time::SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age < interval)
}

/// Sweep `dir` under [`SWEEP_LOCK`] and stamp it when the sweep was complete.
/// With `due_after`, the stamp is read again under the lock and a fresh one
/// ends the call: another process swept between this one's check and its
/// lock. `None` when nothing was swept.
fn stamped_sweep(dir: &Path, budget: Duration, due_after: Option<Duration>) -> Option<ReapReport> {
    // Opening the lock creates it, in an existing directory only: a missing
    // directory has no leases, and the sweep never creates it.
    let lock = LeaseLock::acquire(&dir.join(SWEEP_LOCK))?;
    if due_after.is_some_and(|interval| swept_within(dir, interval)) {
        return None;
    }
    let report = reap_orphaned_leases_in(dir, budget);
    if !report.budget_exhausted {
        if let Err(error) = stamp(&dir.join(SWEEP_STAMP)) {
            // Only costs an extra sweep: the next `ah` finds no stamp.
            tracing::debug!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                dir = %dir.display(),
                "could not stamp the swept lease directory: {error}"
            );
        }
    }
    drop(lock);
    Some(report)
}

/// Set `path`'s modification time to now, creating it empty if need be.
fn stamp(path: &Path) -> io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    file.set_modified(std::time::SystemTime::now())
}

/// Everything one sweep holds for the whole of its run: when it must stop,
/// which processes it may never signal, and which boot it is running in.
pub(crate) struct SweepContext {
    /// When the budget is spent.
    deadline: Instant,
    /// This process and every process it descends from, which the sweep never
    /// signals (see "The ancestor guard" in the module documentation). Read
    /// once per sweep: a chain that changes under us can only shrink (a
    /// parent exits), and continuing to spare a pid that has since been
    /// recycled is the safe direction.
    ancestry: Vec<u32>,
    /// The running boot's id, or `None` on a platform that has none.
    boot_id: Option<String>,
}

impl SweepContext {
    pub(crate) fn new(budget: Duration, boot_id: Option<&str>) -> Self {
        Self {
            deadline: Instant::now() + budget,
            ancestry: own_ancestry(),
            boot_id: boot_id.map(ToOwned::to_owned),
        }
    }

    /// Whether the budget is spent.
    fn spent(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// What is left of the budget (zero once it is spent).
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// `budget`, shortened to what is left of the sweep's own budget.
    fn clamp(&self, budget: Duration) -> Duration {
        budget.min(self.remaining())
    }

    /// How long one tree is given between its `SIGTERM` and its `SIGKILL`.
    ///
    /// The whole of [`DEFAULT_GRACEFUL_TIMEOUT`] when the budget can afford
    /// it — a sweep at session initialization must be no harsher than the
    /// ordinary teardown an owner performs — and never more than *half* of
    /// what is left of the budget, so the `SIGKILL` escalation and its drain
    /// always get a share of it too.
    ///
    /// [`DEFAULT_GRACEFUL_TIMEOUT`]: crate::containment::DEFAULT_GRACEFUL_TIMEOUT
    fn grace(&self) -> Duration {
        crate::containment::DEFAULT_GRACEFUL_TIMEOUT.min(self.remaining().div_f32(2.0))
    }

    /// Whether `pid` is this process or one it descends from.
    fn is_own_ancestry(&self, pid: u32) -> bool {
        self.ancestry.contains(&pid)
    }

    /// Treat `pid` as an ancestor of this process.
    ///
    /// A test cannot make itself a descendant of a process it starts, so this
    /// is the only way to drive the ancestor guard against a real, spawned
    /// process. It appends to the chain the production code computed; it
    /// replaces nothing and changes no decision but the membership of that
    /// chain, which is exactly the input under test.
    #[cfg(test)]
    pub(crate) fn pretend_ancestor(&mut self, pid: u32) {
        self.ancestry.push(pid);
    }
}

/// This process's pid and every ancestor of it, up to pid 1.
///
/// The same chain [`ah_proc_contain::walk::Guard::arm`] records for its own
/// refusals; the sweep needs its own copy because it also addresses pids
/// outside any guard (a seed root, a tagged orphan).
fn own_ancestry() -> Vec<u32> {
    let mut chain = Vec::with_capacity(16);
    let mut pid = i32::try_from(std::process::id()).unwrap_or(0);
    for _ in 0..MAX_ANCESTRY {
        if pid <= 0 {
            break;
        }
        if let Ok(value) = u32::try_from(pid) {
            chain.push(value);
        }
        if pid <= 1 {
            break;
        }
        match ah_proc_contain::walk::read_stat(pid) {
            Some(stat) => pid = stat.ppid,
            None => break,
        }
    }
    chain
}

/// What a sweep does with one lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeaseVerdict {
    /// Run the three recoveries and remove the lease if they prove the
    /// session's processes dead.
    Reap,
    /// Its owner is running: the lease is that Agent Harbor's business.
    LeaveToOwner,
    /// Its owner's state could not be read. Nothing is signalled and the
    /// lease is kept; a human resolves it if the probe never succeeds.
    LeaveUnreadable,
    /// It predates the last reboot: delete it unread.
    RemoveStale,
    /// Its boot id cannot be compared with this host's, so the
    /// `(pid, start_time)` identities it names cannot be trusted — but the
    /// recoveries that do not rest on them can still run, and then the lease
    /// is removed rather than kept for ever.
    ///
    /// Two leases reach this: a **version 1** lease, written before the boot
    /// id existed, and a lease copied from a host of the other kind. For
    /// both, the cgroup directories are paths and the `AH_SESSION_ID`
    /// environment sweep reads the environment of a process that is **alive
    /// right now** and matches the session exactly, so neither can ever
    /// touch a recycled pid whatever boot the lease came from. The
    /// identity-pinned seeds are skipped, the lease is deleted, and anything
    /// those seeds would have reached that the tag sweep did not is left to
    /// the operator — which is strictly more than the previous behaviour,
    /// where nothing happened at all.
    ReapBootIndependent,
}

/// The whole policy of what a sweep does with a lease, as a function of the
/// two facts it establishes about it. Pure, so the table — including the
/// combinations this host cannot be made to produce — is a unit test.
///
/// The boot check comes first and does not depend on the owner: an owner
/// probe against a pid from a previous boot describes whatever process holds
/// that pid now, which is exactly the confusion the boot id exists to end.
fn lease_verdict(
    boot: BootMatch,
    owner: impl FnOnce() -> Liveness,
    owner_still_this_session: impl FnOnce() -> bool,
) -> LeaseVerdict {
    match boot {
        BootMatch::OtherBoot => LeaseVerdict::RemoveStale,
        // With no comparable boot id the owner's `(pid, start_time)` means
        // nothing, so the owner probe is replaced by the one check that does
        // not depend on it: does that pid name a process of **this session**
        // right now? If it does, the session is alive and the lease is its
        // owner's business.
        BootMatch::Undecidable => {
            if owner_still_this_session() {
                LeaseVerdict::LeaveToOwner
            } else {
                LeaseVerdict::ReapBootIndependent
            }
        }
        BootMatch::ThisBoot => match owner() {
            Liveness::Alive => LeaseVerdict::LeaveToOwner,
            Liveness::Unreadable => LeaseVerdict::LeaveUnreadable,
            Liveness::Exited => LeaseVerdict::Reap,
        },
    }
}

/// Whether `owner` currently names a **live** process whose kernel
/// environment carries `session_id` — the boot-independent owner check.
///
/// Only the pid is used: a start time measured in ticks since boot is
/// exactly what cannot be compared here. What makes this safe instead is
/// that the environment is read from the process that holds the pid *now*,
/// and only a process of this very session matches.
fn owner_is_live_session_process(owner: ProcessIdentity, session_id: &str) -> bool {
    matches!(
        ah_proc_inspect::process_env_var(owner.pid, SESSION_ID_ENV),
        Ok(Some(value)) if value == session_id
    )
}

/// The owner's liveness, re-probed while it is unreadable (see
/// [`OWNER_PROBE_ATTEMPTS`]).
fn owner_liveness(owner: ProcessIdentity) -> Liveness {
    for attempt in 0..OWNER_PROBE_ATTEMPTS {
        match owner.liveness() {
            Liveness::Unreadable => {
                if attempt + 1 < OWNER_PROBE_ATTEMPTS {
                    std::thread::sleep(OWNER_PROBE_RETRY);
                }
            }
            decided => return decided,
        }
    }
    Liveness::Unreadable
}

/// What [`verdict_allows_reaping`] tells its caller to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReapPlan {
    /// Do nothing: the verdict was acted on here.
    Stop,
    /// Run every recovery, and remove the lease only once they prove the
    /// session's processes dead.
    Full,
    /// Run only the recoveries that do not rest on `(pid, start_time)`, then
    /// remove the lease whatever they found
    /// ([`LeaseVerdict::ReapBootIndependent`]).
    BootIndependent,
}

/// Apply [`lease_verdict`] to one lease: act on the verdicts that need no
/// recovery, and tell the caller which recovery to run.
fn verdict_allows_reaping(
    path: &Path,
    lease: &SessionLease,
    sweep: &SweepContext,
    report: &mut ReapReport,
) -> ReapPlan {
    let boot = boot_match(lease.boot_id.as_deref(), sweep.boot_id.as_deref());
    match lease_verdict(
        boot,
        || owner_liveness(lease.owner),
        || owner_is_live_session_process(lease.owner, &lease.session_id),
    ) {
        LeaseVerdict::Reap => ReapPlan::Full,
        LeaseVerdict::LeaveToOwner => {
            report.owners_alive += 1;
            ReapPlan::Stop
        }
        LeaseVerdict::LeaveUnreadable => {
            report.owners_unreadable += 1;
            tracing::warn!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                session_id = %lease.session_id,
                owner_pid = lease.owner.pid,
                lease = %path.display(),
                "the owner of this session's process lease could not be probed, so it is \
                 assumed to be running and nothing is signalled; if no Agent Harbor process has \
                 that pid, delete the lease file to let the next sweep reap the session's \
                 processes"
            );
            ReapPlan::Stop
        }
        LeaseVerdict::RemoveStale => {
            tracing::info!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                session_id = %lease.session_id,
                lease = %path.display(),
                "removing a process lease written before the last reboot; its processes did not \
                 survive it and its (pid, start_time) pairs would name unrelated processes now"
            );
            remove_lease_files(path);
            report.from_other_boot += 1;
            ReapPlan::Stop
        }
        LeaseVerdict::ReapBootIndependent => {
            tracing::info!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                session_id = %lease.session_id,
                lease = %path.display(),
                version = lease.version,
                "this process lease carries no boot id this host can compare, so its recorded \
                 (pid, start_time) seeds cannot be trusted; reaping its cgroups and the \
                 processes whose kernel environment still names the session, then removing it"
            );
            ReapPlan::BootIndependent
        }
    }
}

/// Reap the lease at `path`, if its owner is gone and no other sweep holds it.
fn reap_one(path: &Path, sweep: &SweepContext, report: &mut ReapReport) {
    let Some(lease) = read_lease(path) else {
        // A lease that vanished between the listing and the read was reaped
        // by another sweep; only one this build will not act on is
        // "unreadable".
        if path.exists() {
            report.unreadable += 1;
        }
        return;
    };
    // The boot check costs nothing and settles whether the identities in the
    // file mean anything at all; the owner probe is the next cheapest check,
    // and a live owner — the overwhelmingly common case — must cost no lock
    // and no process-table walk.
    if verdict_allows_reaping(path, &lease, sweep, report) == ReapPlan::Stop {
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
        if !path.exists() {
            // Another sweep reaped the lease between our two reads and took
            // its lock file with it; the one we are holding is the empty
            // file `acquire` just recreated, and nothing else refers to it.
            let _ = std::fs::remove_file(lock_path(path));
        }
        return;
    };
    let plan = verdict_allows_reaping(path, &lease, sweep, report);
    if plan == ReapPlan::Stop {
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

    let mut clean = reap_cgroups(&lease, sweep);

    let mut terminated = 0usize;
    // A lease with no comparable boot id never signals a recorded identity:
    // see `LeaseVerdict::ReapBootIndependent`.
    for member in lease.tracked_members.iter().filter(|_| plan == ReapPlan::Full) {
        // A seed is either terminated through to `SIGKILL` or not started at
        // all: a tree must never be left frozen by a budget that expired
        // between the `SIGSTOP` and the `SIGKILL`.
        if sweep.spent() {
            report.budget_exhausted = true;
            clean = false;
            break;
        }
        let outcome = terminate_identified_tree(*member, sweep);
        terminated += outcome.terminated;
        clean &= outcome.survivors.is_empty();
    }

    // The tag sweep runs even when every seed was already gone: its whole
    // purpose is the descendant that left the tree before the crash.
    let mut superseded = false;
    if sweep.spent() {
        report.budget_exhausted = true;
        clean = false;
    } else {
        let outcome =
            reap_by_session_tag(&lease.session_id, sweep, || lease_unchanged(path, &lease));
        terminated += outcome.terminated;
        clean &= outcome.survivors.is_empty() && !outcome.unfinished;
        if outcome.unfinished {
            report.budget_exhausted = true;
        }
        superseded = outcome.superseded;
    }

    report.processes_terminated += terminated;
    // A lease a restarted owner rewrote while this sweep ran is that owner's
    // now, and removing it would cost the live session its crash recovery.
    if superseded || !lease_unchanged(path, &lease) {
        report.owners_alive += 1;
        return;
    }
    // A boot-independent reap has done everything it will ever be able to do
    // for this lease, so it is removed whatever the recoveries found:
    // keeping it would only reproduce the warning-every-sweep it replaced.
    if clean || plan == ReapPlan::BootIndependent {
        remove_lease_files(path);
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

/// Whether the lease at `path` is still exactly `lease`: only its owner ever
/// writes it, and that owner is dead, so a change means a restarted owner
/// (the same session, resumed) has taken it over, and a missing file means
/// that owner released it.
fn lease_unchanged(path: &Path, lease: &SessionLease) -> bool {
    read_lease(path).as_ref() == Some(lease)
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
    if !SUPPORTED_LEASE_VERSIONS.contains(&lease.version) {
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
/// lock; the file is left behind unless the lease itself was removed, in
/// which case [`remove_lease_files`] takes it with it.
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
pub(crate) struct TerminationOutcome {
    /// How many processes were signalled to death.
    pub(crate) terminated: usize,
    /// Pids still alive — or not proven dead — afterwards (empty on success).
    pub(crate) survivors: Vec<u32>,
    /// The budget ran out before the tag sweep had read every process's
    /// tag, so a process it did not read may still be the session's: the
    /// lease is kept for the next sweep.
    pub(crate) unfinished: bool,
    /// The lease was rewritten (or released) by a restarted owner while the
    /// tag sweep ran, so nothing was signalled and the lease is that owner's.
    pub(crate) superseded: bool,
}

/// Terminate the tree rooted at `root` — but only if `root` still names the
/// process the lease recorded, and is not a process this one descends from.
///
/// The whole walk is identity-pinned: [`ah_proc_contain::walk::Guard`] arms
/// only for a live process with the recorded start time, admits a descendant
/// only after re-reading its parent links up to the anchor, and re-checks the
/// identity immediately before every signal. A pid the kernel reused is
/// therefore never signalled, whether it took the root's pid or a member's.
///
/// Every wait is clamped to what is left of `sweep`'s budget, but the signal
/// sequence always runs to `SIGKILL`, so a clamped termination leaves a dying
/// tree rather than a frozen one. A tree that could not be *observed* to die
/// is reported as a survivor, which keeps its lease for the next sweep.
fn terminate_identified_tree(root: ProcessIdentity, sweep: &SweepContext) -> TerminationOutcome {
    use ah_proc_contain::walk::{Guard, Walker};

    let mut outcome = TerminationOutcome::default();
    let Ok(anchor) = i32::try_from(root.pid) else {
        return outcome;
    };
    // Never the hand that feeds us: after a recorder crash the agent that
    // runs this very `ah` can itself be a seed of the lease, and killing it
    // would kill the caller's parent. The lease is kept instead, and an `ah`
    // outside this chain finishes the job.
    if sweep.is_own_ancestry(root.pid) {
        tracing::warn!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            root = root.pid,
            "a crashed session's process is this sweep's own process or an ancestor of it; it is \
             left running and its lease is kept for an `ah` that does not descend from it"
        );
        outcome.survivors.push(root.pid);
        return outcome;
    }
    match root.liveness() {
        // The recorded process is gone, or its pid now names another process:
        // there is nothing of this seed left to terminate, and the pid's
        // current occupant is none of our business.
        Liveness::Exited => return outcome,
        // Unreadable is never an exit and never a licence to signal: the pid
        // may be a recycled one, so nothing is sent and the seed is reported
        // as not proven dead.
        Liveness::Unreadable => {
            tracing::warn!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                root = root.pid,
                "a crashed session's seed could not be identified; it is neither signalled nor \
                 written off, and its lease is kept for the next sweep"
            );
            outcome.survivors.push(root.pid);
            return outcome;
        }
        Liveness::Alive => {}
    }
    let Some(mut guard) = Guard::new(anchor, root.start_time) else {
        // It was alive an instant ago and the guard will not arm: either it
        // has just exited or the process table turned unreadable. Neither is
        // proof, so the seed is kept.
        outcome.survivors.push(root.pid);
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
    signal_root(root, libc::SIGSTOP, sweep);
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
    signal_root(root, libc::SIGTERM, sweep);
    let dead = |member: &ProcessIdentity| !member.is_alive();
    wait_until(sweep.grace(), || snapshot.iter().all(dead));

    // The escalation a hung tree needs. `signal_members` reaches a member
    // whose parent has already exited — the stopped `setsid()` grandchild
    // that ignores `SIGTERM` is exactly that process — and `kill_tree` adds
    // anything that appeared below the anchor since the snapshot. This runs
    // whatever the budget says: a frozen tree that was never `SIGKILL`ed
    // would stay frozen until the next sweep.
    guard.signal_members(libc::SIGKILL);
    walker.kill_tree(&mut guard);
    signal_root(root, libc::SIGKILL, sweep);
    wait_until(
        sweep.clamp(crate::containment::DEFAULT_FORCE_TIMEOUT),
        || snapshot.iter().all(dead),
    );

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
            "a crashed session's process tree was not proven dead after the termination sequence"
        );
    }
    outcome
}

/// Signal the tree's **root**, which the guard deliberately refuses: a guard
/// armed at an anchor signals that anchor's descendants, never the anchor
/// itself. The two checks the guard would have made are made here instead:
/// the identity is re-checked immediately before the `kill`, so the
/// recycled-pid guarantee is the same, and the sweep's own ancestry is
/// excluded, so a sweep never signals a process it descends from.
///
/// Returns whether the signal was delivered.
fn signal_root(root: ProcessIdentity, signal: libc::c_int, sweep: &SweepContext) -> bool {
    let Ok(pid) = i32::try_from(root.pid) else {
        return false;
    };
    // `kill(0, …)` is "my process group" and `kill(1, …)` is init; neither is
    // ever a tree root.
    if pid <= 1 {
        return false;
    }
    // This process and everything it descends from, which includes the agent
    // an orphaned `ah` is running under.
    if sweep.is_own_ancestry(root.pid) {
        return false;
    }
    // Proof, not the absence of disproof: an unreadable pid is never
    // signalled.
    if !root.is_confirmed_running() {
        return false;
    }
    // SAFETY: a positive pid, checked to name the recorded process in the
    // instruction before this one.
    unsafe { libc::kill(pid, signal) == 0 }
}

/// Poll `done` until it is true or `budget` is spent.
fn wait_until(budget: Duration, mut done: impl FnMut() -> bool) {
    if budget.is_zero() {
        return;
    }
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The environment tag sweep: the processes of `session_id` that left their
/// tree ([`session_roots`]), and their trees.
///
/// `lease_unchanged` is asked once the scan is done and before anything is
/// signalled. A crashed session can be resumed under the same id, and a
/// restarted owner rewrites the lease before it launches anything, so a
/// process of the *live* incarnation that the scan saw implies a rewritten
/// lease: when it answers `false` nothing is signalled and
/// [`TerminationOutcome::superseded`] is set.
pub(crate) fn reap_by_session_tag(
    session_id: &str,
    sweep: &SweepContext,
    lease_unchanged: impl FnOnce() -> bool,
) -> TerminationOutcome {
    let mut outcome = TerminationOutcome::default();
    let Some(orphans) = session_roots(session_id, sweep) else {
        outcome.unfinished = true;
        return outcome;
    };
    if orphans.is_empty() {
        return outcome;
    }
    if !lease_unchanged() {
        tracing::info!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            session_id,
            "the session's lease was rewritten while its processes were being looked for: a \
             restarted owner has it, so nothing is signalled"
        );
        outcome.superseded = true;
        return outcome;
    }
    for pid in orphans {
        if sweep.spent() {
            outcome.survivors.push(pid);
            break;
        }
        // The orphan that is this sweep's own ancestor: after a recorder
        // crash the agent is itself a tagged orphan, and the `ah` it
        // runs must not kill it. Reported as a survivor so the lease is kept.
        if sweep.is_own_ancestry(pid) {
            tracing::warn!(
                component = "ah-background-proc",
                operation = "reap_orphaned_leases",
                session_id,
                pid,
                "a process of the crashed session is this sweep's own process or an ancestor of \
                 it; it is left running and the session's lease is kept for an `ah` that does \
                 not descend from it"
            );
            outcome.survivors.push(pid);
            continue;
        }
        let Some(identity) = ProcessIdentity::of(pid) else {
            // It carries the tag but its state cannot be read, so it cannot
            // be addressed by identity: nothing is signalled and the lease is
            // kept.
            outcome.survivors.push(pid);
            continue;
        };
        // The scan read this pid's tag before every earlier root's
        // termination, so the pid may name another process by now. Reading
        // the tag again *after* taking the identity ties the two together:
        // every signal re-checks that identity, and the tag read here is
        // from the process holding it (or from a later one, whose identity
        // then no longer matches and which is never signalled).
        match ah_proc_inspect::process_env_var(pid, SESSION_ID_ENV) {
            Ok(Some(value)) if value == session_id => {}
            // Exited and recycled, or never this session's after all.
            Ok(_) => continue,
            // Not proven to be someone else's: not signalled, not forgotten.
            Err(_) => {
                outcome.survivors.push(pid);
                continue;
            }
        }
        tracing::info!(
            component = "ah-background-proc",
            operation = "reap_orphaned_leases",
            session_id,
            pid,
            "a process of the crashed session was reparented away from its tree; its kernel \
             environment still names the session, so it is terminated with it"
        );
        // `terminate_identified_tree`'s snapshot already begins with the
        // root, so its count includes this orphan: adding one for it again
        // would report one more process ended than the sweep ended.
        let terminated = terminate_identified_tree(identity, sweep);
        outcome.terminated += terminated.terminated;
        outcome.survivors.extend(terminated.survivors);
    }
    outcome
}

/// The processes of `session_id` that left their tree, read from the live
/// process table: see [`tagged_roots`]. `None` when the sweep's budget ran
/// out before every process's tag was read.
///
/// Every process's environment is read, so on a busy host the scan is the
/// sweep's longest step, and a read can wait on a process whose memory map
/// is busy. It stops with the budget, like every other step, which keeps the
/// startup sweep inside its wall-clock bound; the next sweep (the one at
/// session initialization has [`SESSION_START_REAP_BUDGET`]) finishes it.
///
/// The kernel serves a process's environment only to a reader privileged for
/// it, so another user's process answers with an error and reads as untagged
/// — never matched, never signalled.
fn session_roots(session_id: &str, sweep: &SweepContext) -> Option<Vec<u32>> {
    let mut walker = ah_proc_contain::walk::Walker::with_capacity(512);
    // Every process descends from pid 1 (`launchd` / `init`, or a pid
    // namespace's init), so its descendants are the whole table.
    let entries: Vec<(u32, u32)> = walker
        .descendants(1)
        .into_iter()
        .filter_map(|entry| {
            Some((
                u32::try_from(entry.pid()).ok()?,
                u32::try_from(entry.ppid()).ok()?,
            ))
        })
        .collect();
    tagged_roots(&entries, std::process::id(), |pid| {
        if sweep.spent() {
            return None;
        }
        Some(matches!(
            ah_proc_inspect::process_env_var(pid, SESSION_ID_ENV),
            Ok(Some(value)) if value == session_id
        ))
    })
}

/// The roots of a session's processes that left their tree: each process in
/// `entries` (`(pid, ppid)` pairs) that `is_tagged` and whose parent is not,
/// in pid order; `None` as soon as `is_tagged` answers `None` (it could not
/// afford to read another tag).
///
/// `own_pid`, the sweeping process, is never a root. As a parent it counts
/// like any other process, so a tagged sweeper's tagged children stay inside
/// its tree, and a tagged child of an untagged sweeper is a root: the sweeper
/// may be the child subreaper that adopted it. A sweeper that launched
/// children under the session's id is that session's restarted owner, and
/// rewrote the lease first, which stops the sweep before any signal
/// ([`reap_by_session_tag`]).
///
/// A double-forked descendant is reparented to its nearest living ancestor
/// that is a child subreaper (`prctl(PR_SET_CHILD_SUBREAPER)`: `systemd
/// --user`, a container's init, a service manager), and to pid 1 only when
/// there is none
/// (<https://man7.org/linux/man-pages/man2/prctl.2.html>).
/// Linux exposes no other process's subreaper flag, so where the orphan went
/// cannot tell it apart. What can is the tag: every process of the session
/// carries it from its `execve`, so a tagged process under an untagged parent
/// is one whose tagged ancestors are gone. A tagged process under a tagged
/// parent is reached through that parent's tree instead. Its parent's pid
/// alone decides, so each process's environment is read once.
fn tagged_roots(
    entries: &[(u32, u32)],
    own_pid: u32,
    mut is_tagged: impl FnMut(u32) -> Option<bool>,
) -> Option<Vec<u32>> {
    let mut tagged = BTreeSet::new();
    for (pid, _) in entries {
        if is_tagged(*pid)? {
            tagged.insert(*pid);
        }
    }
    let mut roots: Vec<u32> = entries
        .iter()
        .filter(|(pid, ppid)| *pid != own_pid && tagged.contains(pid) && !tagged.contains(ppid))
        .map(|(pid, _)| *pid)
        .collect();
    roots.sort_unstable();
    Some(roots)
}

/// Kill and remove the Linux cgroup v2 directories a crashed session created.
///
/// Returns whether every directory named is gone afterwards. On a platform
/// with no cgroups the lease names none and this is a no-op reporting
/// success.
fn reap_cgroups(lease: &SessionLease, sweep: &SweepContext) -> bool {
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
        let mut removed = std::fs::remove_dir(path).is_ok();
        if !removed {
            wait_until(sweep.clamp(Duration::from_millis(500)), || {
                removed = std::fs::remove_dir(path).is_ok();
                removed || !path.exists()
            });
        }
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
    use ah_proc_contain::walk::Stat;

    /// A context with a budget and no deadline worries, for the unit tests
    /// that drive one recovery at a time.
    fn sweep_context(budget: Duration) -> SweepContext {
        SweepContext::new(budget, current_boot_id().as_deref())
    }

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
        assert_eq!(
            read.boot_id,
            current_boot_id(),
            "a lease records the boot it was written in"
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

    /// The identity-pinned termination itself, in isolation: a live process
    /// named by `(pid, start_time)` is ended, and the same pid with another
    /// start time is not.
    #[test]
    fn an_identified_tree_is_terminated_and_a_recycled_pid_is_not() {
        let mut tree = ah_test_process_tree::ProcessTree::new("lease_identified_tree");
        // `sleep` from `PATH`: NixOS has no `/bin/sleep`.
        let mut command = std::process::Command::new("sleep");
        command.arg("120");
        let child = tree.spawn(&mut command).expect("spawn a probe process");
        let pid = child.id();
        let identity = ProcessIdentity::of(pid).expect("the probe is running");
        let sweep = sweep_context(Duration::from_secs(30));

        // A seed whose start time does not match is not this process.
        let recycled = ProcessIdentity {
            pid,
            start_time: identity.start_time.wrapping_add(1),
        };
        let skipped = terminate_identified_tree(recycled, &sweep);
        assert_eq!(skipped.terminated, 0, "a recycled pid is not signalled");
        assert!(ProcessIdentity::of(pid).is_some(), "it is still running");

        let outcome = terminate_identified_tree(identity, &sweep);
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
    }

    /// The tag sweep's candidates are the session's processes that left
    /// their tree, wherever they were reparented: a tagged process whose
    /// parent is untagged, whether that parent is pid 1 or a child subreaper
    /// such as `systemd --user` (issue 2026-11-12, orphans adopted by a
    /// subreaper were never swept). A tagged process under a tagged parent is
    /// not a root, the sweeper itself never is, and its tagged children stay
    /// inside its tree; an untagged sweeper's tagged child is a root, since
    /// the sweeper may be the subreaper that adopted it.
    #[test]
    fn the_tag_sweep_takes_the_sessions_roots_wherever_they_were_reparented() {
        const SUBREAPER: u32 = 8772;
        const SWEEPER: u32 = 400;
        let entries = [
            (SUBREAPER, 1),
            // An orphan `init` adopted, and its tagged child.
            (100, 1),
            (101, 100),
            // An orphan the subreaper adopted, and its tagged child.
            (200, SUBREAPER),
            (201, 200),
            // An untagged process under the subreaper, and its tagged child:
            // the child left its tree too.
            (300, SUBREAPER),
            (301, 300),
            // An `ah` that runs inside the session, and its tagged child.
            (SWEEPER, 101),
            (401, SWEEPER),
            // Untagged.
            (500, 1),
        ];
        let tagged = [100, 101, 200, 201, 301, SWEEPER, 401];
        let roots = tagged_roots(&entries, SWEEPER, |pid| Some(tagged.contains(&pid)));
        assert_eq!(roots, Some(vec![100, 200, 301]));

        // The sweeper as a root is left out, and its tagged child is not a
        // root in its place.
        let entries = [(SWEEPER, SUBREAPER), (401, SWEEPER), (SUBREAPER, 1)];
        let roots = tagged_roots(&entries, SWEEPER, |pid| Some([SWEEPER, 401].contains(&pid)));
        assert_eq!(roots, Some(Vec::new()));

        // An untagged sweeper's tagged child is a root: the sweeper may be
        // the subreaper that adopted it (a session-start sweep in a process
        // that is one). It is not spared as the sweeper's own child.
        let roots = tagged_roots(&entries, SWEEPER, |pid| Some(pid == 401));
        assert_eq!(roots, Some(vec![401]));
    }

    /// A tag scan the budget cut short names no roots at all: a process it
    /// did not read could be a tagged one's parent, so any root it found
    /// could be wrong, and the lease is kept for the next sweep instead.
    #[test]
    fn a_tag_scan_the_budget_cuts_short_answers_nothing() {
        let entries = [(100, 1), (101, 100), (102, 1)];
        let mut read = 0;
        let roots = tagged_roots(&entries, 400, |_| {
            read += 1;
            (read < 2).then_some(true)
        });
        assert_eq!(roots, None);
        assert_eq!(read, 2, "nothing is read after the budget runs out");
    }

    #[test]
    fn a_missing_lease_directory_is_not_an_error() {
        let dir = tempfile::tempdir().expect("scratch");
        let report = reap_orphaned_leases_in(&dir.path().join("never-created"), Duration::ZERO);
        assert_eq!(report, ReapReport::default());
    }

    /// The whole liveness decision table, including the states this host
    /// cannot be made to produce on demand. A probe the kernel would not
    /// answer is **never** an exit unless `kill(pid, 0)` proves the pid is
    /// gone or belongs to another user: `is_alive` ("not proven dead") says
    /// yes, `is_confirmed_running` ("proven to be this process") says no, so
    /// an unreadable process is neither reaped nor signalled.
    #[test]
    fn an_unreadable_probe_never_reads_as_an_exit() {
        let live = Stat {
            ppid: 1,
            start: 100,
            zombie: false,
        };
        let never =
            || -> SignalProbe { unreachable!("a readable probe must not need the signal probe") };

        assert_eq!(
            decide_liveness(Probe::Live(live), 100, never),
            Liveness::Alive
        );
        assert_eq!(
            decide_liveness(Probe::Live(live), 101, never),
            Liveness::Exited,
            "a recycled pid is an exit of the process the lease recorded"
        );
        assert_eq!(
            decide_liveness(
                Probe::Live(Stat {
                    zombie: true,
                    ..live
                }),
                100,
                never
            ),
            Liveness::Exited,
            "a zombie cannot execute an instruction"
        );
        assert_eq!(decide_liveness(Probe::Gone, 100, never), Liveness::Exited);

        for unreadable in [Probe::Hidden, Probe::Unknown] {
            assert_eq!(
                decide_liveness(unreadable, 100, || SignalProbe::Permitted),
                Liveness::Unreadable,
                "{unreadable:?}: this user's process whose state will not be read is unknown, \
                 never an exit"
            );
            assert_eq!(
                decide_liveness(unreadable, 100, || SignalProbe::Inconclusive),
                Liveness::Unreadable,
                "{unreadable:?}: an inconclusive signal probe decides nothing"
            );
            assert_eq!(
                decide_liveness(unreadable, 100, || SignalProbe::NoSuchProcess),
                Liveness::Exited,
                "{unreadable:?}: ESRCH proves the pid names nothing"
            );
            assert_eq!(
                decide_liveness(unreadable, 100, || SignalProbe::Denied),
                Liveness::Exited,
                "{unreadable:?}: EPERM proves the pid is another user's, so this user's Agent \
                 Harbor process with it is gone"
            );
        }
    }

    /// `kill(pid, 0)` against the three answers this test can actually
    /// produce: our own pid (permitted), pid 1 (`launchd` / `init`, another
    /// user's unless this runs as root), and a pid nothing holds.
    #[test]
    fn the_signal_probe_separates_gone_from_another_users_process() {
        assert_eq!(signal_probe(std::process::id()), SignalProbe::Permitted);
        // Pick a pid far above anything the host is likely to hold.
        let absent = (1..=64)
            .map(|offset| u32::MAX / 2 - offset)
            .find(|pid| signal_probe(*pid) == SignalProbe::NoSuchProcess);
        assert!(
            absent.is_some(),
            "some high pid must be free for the ESRCH case"
        );
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(
                signal_probe(1),
                SignalProbe::Denied,
                "pid 1 belongs to root, so a non-root process may not signal it"
            );
        }
    }

    /// What a sweep does with a lease, as a function of the two facts it
    /// establishes about it — the policy the fail-closed rules add up to.
    ///
    /// The combination that matters most is the middle row: an owner whose
    /// state could not be read is **never** a licence to reap, because the
    /// session it owns may be running right now.
    #[test]
    fn an_unreadable_owner_is_never_a_licence_to_reap() {
        let cases = [
            (BootMatch::ThisBoot, Liveness::Exited, LeaseVerdict::Reap),
            (
                BootMatch::ThisBoot,
                Liveness::Alive,
                LeaseVerdict::LeaveToOwner,
            ),
            (
                BootMatch::ThisBoot,
                Liveness::Unreadable,
                LeaseVerdict::LeaveUnreadable,
            ),
            (
                BootMatch::OtherBoot,
                Liveness::Exited,
                LeaseVerdict::RemoveStale,
            ),
            (
                BootMatch::OtherBoot,
                Liveness::Alive,
                LeaseVerdict::RemoveStale,
            ),
            // No comparable boot id (a version 1 lease, or one copied from
            // a host of the other kind): the owner probe is not consulted
            // at all — its `(pid, start_time)` is exactly what cannot be
            // trusted — and the boot-independent recoveries run instead.
            (
                BootMatch::Undecidable,
                Liveness::Exited,
                LeaseVerdict::ReapBootIndependent,
            ),
            (
                BootMatch::Undecidable,
                Liveness::Alive,
                LeaseVerdict::ReapBootIndependent,
            ),
        ];
        for (boot, owner, expected) in cases {
            assert_eq!(
                lease_verdict(boot, || owner, || false),
                expected,
                "{boot:?} + {owner:?}"
            );
        }
        // …unless the owner pid still names a process of this very session,
        // which is boot-independent evidence that the session is running.
        assert_eq!(
            lease_verdict(BootMatch::Undecidable, || Liveness::Exited, || true),
            LeaseVerdict::LeaveToOwner,
            "a live, session-tagged owner pid keeps its lease even with no boot id"
        );
    }

    /// The sweep's handling of [`LeaseVerdict::LeaveUnreadable`]: nothing is
    /// signalled, the lease stays on disk, and the report says a human has
    /// to resolve it (the warning naming the file is how they are told).
    #[test]
    fn a_lease_whose_owner_cannot_be_probed_is_kept_and_reported() {
        let dir = tempfile::tempdir().expect("scratch");
        // The owner's boot id is this host's, so the boot check passes and
        // the verdict turns entirely on the owner probe.
        let mut lease = SessionLease::new(
            "ses_unreadable",
            ProcessIdentity {
                pid: 4242,
                start_time: 1,
            },
        );
        lease.tracked_members = vec![ProcessIdentity {
            pid: 4243,
            start_time: 2,
        }];
        let path = lease_path(dir.path(), "ses_unreadable").expect("path");
        std::fs::write(&path, serde_json::to_vec(&lease).expect("serialize")).expect("write");

        let sweep = sweep_context(Duration::from_secs(5));
        let mut report = ReapReport::default();
        // `verdict_allows_reaping` with the owner probe forced to the state
        // this host cannot be made to produce on demand.
        let verdict = lease_verdict(
            boot_match(lease.boot_id.as_deref(), sweep.boot_id.as_deref()),
            || Liveness::Unreadable,
            || false,
        );
        assert_eq!(verdict, LeaseVerdict::LeaveUnreadable);
        // And the real path for an owner that is simply gone, which proves
        // the same lease *would* have been reaped but for the probe.
        assert_eq!(
            verdict_allows_reaping(&path, &lease, &sweep, &mut report),
            ReapPlan::Full,
            "a lease whose owner pid names nothing is reapable: {report:?}"
        );
        assert_eq!(report.owners_unreadable, 0);
        assert!(path.exists(), "nothing has removed the lease yet");
    }

    /// The boot-id comparison, which on Linux is what keeps a recycled
    /// `(pid, start_time)` from a previous boot out of the sweep.
    #[test]
    fn a_lease_from_another_boot_is_never_acted_on() {
        assert_eq!(boot_match(None, None), BootMatch::ThisBoot);
        assert_eq!(boot_match(Some("a"), Some("a")), BootMatch::ThisBoot);
        assert_eq!(boot_match(Some("a"), Some("b")), BootMatch::OtherBoot);
        assert_eq!(boot_match(Some("a"), None), BootMatch::Undecidable);
        assert_eq!(boot_match(None, Some("b")), BootMatch::Undecidable);

        #[cfg(target_os = "linux")]
        assert!(
            current_boot_id().is_some(),
            "Linux start times are boot-relative, so a boot id is required"
        );
        #[cfg(not(target_os = "linux"))]
        assert!(
            current_boot_id().is_none(),
            "a platform with absolute start times records no boot id"
        );
    }

    /// A lease written before the last reboot is deleted unread: its
    /// `(pid, start_time)` pairs would name unrelated processes, and nothing
    /// it named survived the reboot. Its owner here is **this** process, so a
    /// sweep that ignored the boot id would read it as a live session's
    /// lease and keep it for ever.
    #[test]
    fn a_lease_from_a_previous_boot_is_removed_without_being_acted_on() {
        let dir = tempfile::tempdir().expect("scratch");
        let mut lease = SessionLease::new(
            "ses_previous_boot",
            ProcessIdentity::current().expect("own identity"),
        );
        lease.boot_id = Some("11111111-1111-1111-1111-111111111111".to_string());
        lease.tracked_members = vec![ProcessIdentity::current().expect("own identity")];
        let path = lease_path(dir.path(), "ses_previous_boot").expect("path");
        std::fs::write(&path, serde_json::to_vec(&lease).expect("serialize")).expect("write");
        // The lock file a previous sweep would have left beside it.
        std::fs::write(lock_path(&path), b"").expect("write the lock");

        let report = reap_orphaned_leases_within(
            dir.path(),
            Duration::from_secs(5),
            Some("22222222-2222-2222-2222-222222222222"),
        );
        assert_eq!(report.from_other_boot, 1, "{report:?}");
        assert_eq!(report.owners_alive, 0, "its owner is not even probed");
        assert_eq!(report.reaped, 0);
        assert!(!path.exists(), "the stale lease is removed");
        assert!(
            !lock_path(&path).exists(),
            "and so is the lock file beside it"
        );

        // The same lease under the boot that wrote it is a live session's.
        std::fs::write(&path, serde_json::to_vec(&lease).expect("serialize")).expect("write");
        let report = reap_orphaned_leases_within(
            dir.path(),
            Duration::from_secs(5),
            Some("11111111-1111-1111-1111-111111111111"),
        );
        assert_eq!(report.from_other_boot, 0, "{report:?}");
        assert_eq!(report.owners_alive, 1, "{report:?}");
        assert!(path.exists());
    }

    /// The cgroup backstop's own half, which needs no Linux and no cgroup
    /// mount: a lease naming directories has `cgroup.kill` written to each
    /// and the directory removed, and the lease is reaped only when every one
    /// of them is gone.
    ///
    /// A directory on an ordinary filesystem cannot model a cgroup exactly —
    /// `rmdir` of a real cgroup succeeds although the kernel's control files
    /// are still in it — so the two halves are driven separately: a
    /// directory the write cannot reach (the degraded path on a pre-5.14
    /// kernel, where the identity walk and the tag sweep do the reaping) is
    /// removed and reports clean, and a directory that cannot be emptied
    /// reports what it could not finish rather than claiming success. Run as
    /// root the first half would fail loudly rather than pass silently,
    /// which is the right way round.
    #[test]
    fn the_cgroup_backstop_kills_and_removes_the_directories_a_lease_names() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = tempfile::tempdir().expect("scratch");
        let mut lease = SessionLease::new("ses_cgroup", ProcessIdentity::current().unwrap());
        let sweep = sweep_context(Duration::from_secs(5));

        let removable = scratch.path().join("session-removable");
        std::fs::create_dir_all(&removable).expect("create");
        std::fs::set_permissions(&removable, std::fs::Permissions::from_mode(0o500))
            .expect("make the directory unwritable");
        lease.cgroup_paths = vec![removable.clone(), scratch.path().join("never-created")];
        assert!(
            reap_cgroups(&lease, &sweep),
            "every directory the lease names is gone afterwards"
        );
        assert!(!removable.exists(), "the cgroup directory is removed");

        // A writable one: `cgroup.kill` is written with the "1" the kernel
        // reads as "kill everything in this cgroup and below".
        let writable = scratch.path().join("session-writable");
        std::fs::create_dir_all(&writable).expect("create");
        lease.cgroup_paths = vec![writable.clone()];
        assert!(
            !reap_cgroups(&lease, &sweep),
            "a directory that cannot be emptied keeps the lease for the next sweep"
        );
        assert_eq!(
            std::fs::read_to_string(writable.join("cgroup.kill")).expect("cgroup.kill"),
            "1",
            "the sweep asks the kernel to kill the whole cgroup"
        );
        assert!(writable.exists());
    }

    /// `track_cgroup` is what fills `cgroup_paths`: a directory recorded once
    /// is in the lease on disk, and recording it again writes nothing new.
    #[test]
    fn a_tracked_cgroup_directory_reaches_the_lease_file() {
        let dir = tempfile::tempdir().expect("scratch");
        let mut journal = LeaseJournal::in_dir(dir.path(), "ses_track_cgroup").expect("open");
        let cgroup = PathBuf::from("/sys/fs/cgroup/agent-harbor/session-ses_track_cgroup");
        journal.track_cgroup(&cgroup);
        journal.track_cgroup(&cgroup);
        let path = lease_path(dir.path(), "ses_track_cgroup").expect("path");
        let read = read_lease(&path).expect("read the lease back");
        assert_eq!(
            read.cgroup_paths,
            vec![cgroup],
            "the directory is recorded exactly once"
        );
    }

    /// The grace period the clamp leaves a tree. The budget is a wall-clock
    /// bound, but bounding it must not make the sweep harsher than the
    /// ordinary teardown an owner performs: a sweep with room for the whole
    /// of `DEFAULT_GRACEFUL_TIMEOUT` gives the whole of it, and only a sweep
    /// that cannot afford it shortens it — never below half of what is left,
    /// so the `SIGKILL` escalation always gets its share.
    #[test]
    fn a_roomy_budget_still_gives_a_tree_the_whole_sigterm_grace() {
        let roomy = sweep_context(SESSION_START_REAP_BUDGET);
        assert_eq!(
            roomy.grace(),
            crate::containment::DEFAULT_GRACEFUL_TIMEOUT,
            "the session-initialization sweep is no harsher than an owner's own teardown"
        );

        let tight = sweep_context(STARTUP_REAP_BUDGET);
        let grace = tight.grace();
        assert!(
            !grace.is_zero() && grace <= STARTUP_REAP_BUDGET.div_f32(2.0),
            "the startup sweep shortens the grace to at most half its budget, not to nothing: \
             {grace:?}"
        );

        assert!(
            sweep_context(Duration::ZERO).grace().is_zero(),
            "a spent budget waits for nothing"
        );
    }

    /// The sweep never signals the process running it, nor any process it
    /// descends from: after a recorder crash the agent that runs `ah` is
    /// itself an orphaned, tagged member of the crashed session.
    #[test]
    fn the_sweep_never_signals_its_own_ancestry() {
        let sweep = sweep_context(Duration::from_secs(5));
        let own = ProcessIdentity::current().expect("own identity");
        assert!(
            sweep.is_own_ancestry(own.pid),
            "this process is in its own ancestry"
        );
        assert!(
            sweep.ancestry.len() >= 2,
            "a test binary has at least one ancestor: {:?}",
            sweep.ancestry
        );
        for &pid in &sweep.ancestry {
            let identity = match ProcessIdentity::of(pid) {
                Some(identity) => identity,
                // A parent that exited while the test ran: not signallable
                // either way.
                None => continue,
            };
            assert!(
                !signal_root(identity, libc::SIGTERM, &sweep),
                "the sweep refused to signal its ancestor {pid}"
            );
            let outcome = terminate_identified_tree(identity, &sweep);
            assert_eq!(
                outcome.terminated, 0,
                "the sweep terminated nothing of its own ancestry ({pid})"
            );
            assert_eq!(
                outcome.survivors,
                vec![pid],
                "and reported it as a survivor, so the lease is kept ({pid})"
            );
        }
        // Everything is still running, this test included.
        assert!(own.is_confirmed_running());
    }

    /// A lease a crashed recorder left: its owner is this process's pid with
    /// a start time that is not this process's, so it names nothing alive.
    /// It tracks nothing, so the sweep reaps it by removing it.
    fn write_crashed_lease(dir: &Path, session_id: &str) -> PathBuf {
        let own = ProcessIdentity::current().expect("own identity");
        let dead_owner = ProcessIdentity {
            pid: own.pid,
            start_time: own.start_time.wrapping_add(1),
        };
        let path = lease_path(dir, session_id).expect("a plain session id");
        std::fs::write(
            &path,
            serde_json::to_vec(&SessionLease::new(session_id, dead_owner)).expect("serialize"),
        )
        .expect("write the lease");
        path
    }

    /// R5 (`specs/Auto-Daemonization.md` § "Work that runs once per host"):
    /// 50 processes starting within one interval, with no daemon, sweep the
    /// lease directory once between them. They start together, so the lock,
    /// not only the stamp, is what makes it one.
    #[test]
    fn lease_sweep_runs_once_per_interval() {
        let dir = tempfile::tempdir().expect("scratch");
        let first = write_crashed_lease(dir.path(), "ses_crashed_first");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(50));
        let sweeps: usize = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..50)
                .map(|_| {
                    let barrier = barrier.clone();
                    let dir = dir.path();
                    scope.spawn(move || {
                        barrier.wait();
                        reap_orphaned_leases_if_due_in(dir, SWEEP_INTERVAL, Duration::from_secs(5))
                            .is_some()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| usize::from(handle.join().expect("join")))
                .sum()
        });
        assert_eq!(sweeps, 1, "one sweep for 50 concurrent starts");
        assert!(!first.exists(), "the one sweep reaped the crashed lease");

        // A crash after that sweep waits for the next interval…
        let second = write_crashed_lease(dir.path(), "ses_crashed_second");
        for _ in 0..50 {
            assert!(
                reap_orphaned_leases_if_due_in(dir.path(), SWEEP_INTERVAL, Duration::from_secs(5))
                    .is_none()
            );
        }
        assert!(second.exists(), "no sweep within the interval");

        // …and is reaped by the first start after it.
        let stamp = dir.path().join(SWEEP_STAMP);
        let aged = std::time::SystemTime::now() - SWEEP_INTERVAL - Duration::from_secs(1);
        std::fs::File::options()
            .write(true)
            .open(&stamp)
            .and_then(|file| file.set_modified(aged))
            .expect("age the stamp");
        assert!(
            reap_orphaned_leases_if_due_in(dir.path(), SWEEP_INTERVAL, Duration::from_secs(5))
                .is_some()
        );
        assert!(!second.exists(), "the sweep after the interval reaped it");
    }

    /// The daemon's sweep ignores the stamp and renews it, so while it runs
    /// on its period no short-lived process sweeps; a stamp dated in the
    /// future does not hold sweeps off; a directory that does not exist is
    /// neither swept nor created.
    #[test]
    fn the_daemons_sweep_stamps_the_directory_for_everyone_else() {
        let dir = tempfile::tempdir().expect("scratch");
        assert!(
            reap_orphaned_leases_if_due_in(dir.path(), SWEEP_INTERVAL, Duration::from_secs(5))
                .is_some(),
            "no stamp yet: due"
        );
        let crashed = write_crashed_lease(dir.path(), "ses_crashed_daemon");
        assert!(
            reap_orphaned_leases_and_stamp_in(dir.path(), Duration::from_secs(5)).is_some(),
            "the daemon sweeps whatever the stamp says"
        );
        assert!(!crashed.exists());
        assert!(
            reap_orphaned_leases_if_due_in(dir.path(), SWEEP_INTERVAL, Duration::from_secs(5))
                .is_none(),
            "the daemon's stamp holds the short-lived sweep off"
        );
        assert!(DAEMON_SWEEP_PERIOD < SWEEP_INTERVAL);

        let future = std::time::SystemTime::now() + Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(dir.path().join(SWEEP_STAMP))
            .and_then(|file| file.set_modified(future))
            .expect("date the stamp ahead");
        assert!(
            reap_orphaned_leases_if_due_in(dir.path(), SWEEP_INTERVAL, Duration::from_secs(5))
                .is_some(),
            "a stamp in the future (a clock set back) does not stop sweeps"
        );

        let missing = dir.path().join("absent");
        assert!(
            reap_orphaned_leases_if_due_in(&missing, SWEEP_INTERVAL, Duration::from_secs(5))
                .is_none()
        );
        assert!(reap_orphaned_leases_and_stamp_in(&missing, Duration::from_secs(5)).is_none());
        assert!(
            !missing.exists(),
            "a sweep never creates the lease directory"
        );
    }

    /// A sweep whose budget ran out does not stamp: the next start carries on.
    #[test]
    fn an_unfinished_sweep_leaves_the_directory_due() {
        let dir = tempfile::tempdir().expect("scratch");
        write_crashed_lease(dir.path(), "ses_unfinished");
        let report = reap_orphaned_leases_if_due_in(dir.path(), SWEEP_INTERVAL, Duration::ZERO)
            .expect("due");
        assert!(report.budget_exhausted, "{report:?}");
        assert!(!dir.path().join(SWEEP_STAMP).exists());
        assert!(
            reap_orphaned_leases_if_due_in(dir.path(), SWEEP_INTERVAL, Duration::from_secs(5))
                .is_some()
        );
    }

    /// Only the recorded process is confirmed running: this process is, and
    /// the same pid with another start time (the pid recycled for an
    /// unrelated process) is not, so it is never signalled.
    #[test]
    fn only_the_recorded_process_is_confirmed_running() {
        let own = ProcessIdentity::current().expect("own identity");
        assert!(own.is_confirmed_running());
        let recycled = ProcessIdentity {
            pid: own.pid,
            start_time: own.start_time + 1,
        };
        assert!(!recycled.is_confirmed_running());
        assert!(!recycled.is_alive());
    }

    /// On Linux the boot id is the kernel's per-boot UUID
    /// (`/proc/sys/kernel/random/boot_id`, `proc(5)`), as read now.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_boot_id_is_the_kernel_s_per_boot_uuid() {
        let id = current_boot_id().expect("Linux has a boot id");
        let kernel = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .expect("the kernel's boot id");
        assert_eq!(id, kernel.trim());
        assert_eq!(id.len(), 36, "a UUID: {id:?}");
    }

    /// A long session id that can still name a file has a lease, and one
    /// past what a file name can hold (`NAME_MAX`, 255 bytes) has none.
    #[test]
    fn a_long_session_id_has_a_lease_only_while_it_can_name_a_file() {
        let dir = tempfile::tempdir().expect("scratch");
        let long = "s".repeat(128);
        let journal = LeaseJournal::in_dir(dir.path(), &long).expect("a 128-character id");
        assert_eq!(journal.session_id(), long);
        assert!(LeaseJournal::in_dir(dir.path(), &"s".repeat(300)).is_none());
    }
}
