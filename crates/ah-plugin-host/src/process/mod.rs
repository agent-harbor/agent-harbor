// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verified, contained child launch and process-tree cleanup.
//!
//! Every child is launched with a constructed environment (nothing inherited),
//! the package root as its working directory, piped stdio, and inside an
//! OS-level tree container. Launching is blocking work (hashing, copying,
//! `fork`/`CreateProcess`); the host runs it on Tokio's blocking pool.
//!
//! # The executable that runs is the executable that was verified
//!
//! Re-hashing a file by path and then spawning that path leaves a window in
//! which the file can be swapped. Each platform narrows or closes it, without
//! ever relocating the program (a plugin finds its own files next to its
//! executable, through `argv[0]`, `$0`, `__dirname` or `/proc/self/exe`):
//!
//! * **Windows** — the executable is opened with `FILE_SHARE_READ` only and
//!   hashed through that handle, which stays open until `CreateProcess` has
//!   mapped the image. While it is open nobody can write, delete, rename or
//!   replace the file, or rename any directory above it, so the path names the
//!   hashed bytes throughout. (Sharing modes:
//!   <https://learn.microsoft.com/windows/win32/fileio/creating-and-opening-files>.)
//! * **Linux / macOS** — the file is opened once and hashed through that
//!   descriptor; its identity (device, inode, size, modification and
//!   status-change times) is recorded and must be unchanged after hashing and
//!   again immediately before `execve`. On Linux a native image is executed
//!   *through the verified descriptor* (`execveat(…, AT_EMPTY_PATH)`), so a
//!   path swapped after verification cannot substitute other bytes, and the
//!   kernel still reports the real path as `/proc/self/exe`. A `#!` script
//!   (and, on macOS, which has no `execveat`, every image) is executed by its
//!   real path after checking that the path still names the verified file.
//!   Nothing is copied, so nothing is left behind when an owner is killed and
//!   no temporary directory needs to allow execution. Residual windows,
//!   documented in `specs/Plugin-Framework.md`: a same-size in-place rewrite
//!   of the verified inode within the file system's timestamp granularity,
//!   between the final check and the kernel's read of the image; and, for
//!   scripts and macOS images, a path swap in the microseconds between that
//!   check and `execve`, plus the interpreter re-opening the script by path.
//!
//! # Process-tree containment
//!
//! * **Windows** — `ah_proc_contain::windows::WindowsCommandJob` starts the
//!   child *suspended*, assigns it to a private, anonymous,
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Job (with the memory ceiling as
//!   `JOB_OBJECT_LIMIT_JOB_MEMORY`, breakaway not permitted) and only then
//!   resumes it, so no descendant can run outside the Job. Termination
//!   addresses the Job. If the owner process dies, its last Job handle closes
//!   and Windows kills the whole tree.
//! * **Linux / macOS** — every generation gets its own [reaper](reaper): a
//!   small, separate program the owner starts with `posix_spawn` (by default
//!   the owner's own executable, which serves as a reaper through
//!   [`crate::reaper::main_if_requested`]; see that module for the contract).
//!   It is the child's parent, the owner-death watchdog and the *only*
//!   process that signals the tree, through a [guard](walk) that refuses
//!   anything not proven to descend from the reaper (never `init`, the owner
//!   or the owner's ancestors). Its memory is its own (what loading its
//!   executable costs), not a copy-on-write image of the owner. The child leads its own process group.
//!   Termination stops (`SIGSTOP`) every descendant of the reaper pass by
//!   pass, so nothing forks past the walk, then kills them, every member
//!   remembered before a graceful shutdown request, and the child's process
//!   group (while the root is unreaped, so its PGID cannot be recycled). Then,
//!   by containment:
//!   * **Linux with a writable cgroup v2** ([`TreeContainment::LinuxCgroup`])
//!     — the root also joins a dedicated cgroup below the owner's own cgroup
//!     before it executes (`cgroup.procs`), so every descendant stays in it;
//!     termination also writes `cgroup.kill` (kernels 5.14+) and retirement
//!     removes it
//!     (<https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files>).
//!   * **Linux without one** ([`TreeContainment::LinuxSubreaper`]) — the
//!     reaper is a child subreaper (`PR_SET_CHILD_SUBREAPER`, unprivileged), so
//!     a descendant that loses its parent — a double fork, a `setsid()`
//!     escapee, a root that exited first — is reparented to the reaper, not to
//!     `init`, and is still killed. This is the common case of a foreground
//!     owner in a login session's root-owned `session-N.scope`.
//!   * **macOS** ([`TreeContainment::ProcessGroupAndDescendants`]) — no
//!     subreaper exists. The walk reads every user's processes (another
//!     user's through `sysctl(KERN_PROC_PID)`; see the [walk](walk)); one the
//!     kernel refuses to describe even so (a MAC policy) is not killed, but
//!     makes the listing partial, so its tree is never reported dead. A
//!     descendant that both left the process group and lost every parent
//!     between it and the root before the kill (a double fork, or a root that
//!     exited by itself) is reparented to `launchd` and can no longer be
//!     attributed to the child: that is the one case this mode neither kills
//!     nor reports.
//!
//! **`/proc` must be this process's own** (Linux). Every proof of descent
//! reads `/proc/<pid>`, while `pidfd_open` and `kill` name processes in the
//! caller's PID namespace; with a `/proc` of another namespace (`unshare -p`
//! without `--mount-proc`, `bwrap --unshare-pid` with the host `/proc`) the
//! process checked would not be the process signalled. The owner, the reaper
//! and every [guard](walk) therefore refuse to run unless `/proc/self/status`
//! lists exactly one namespace PID equal to `getpid()`: such a launch fails
//! with the persistent [`PersistentReason::ContainmentUnavailable`](crate::PersistentReason)
//! and nothing is ever signalled. A `/proc/self/status` that exists but cannot
//! be read (no descriptor left, no memory) decides nothing: that launch fails
//! as a transient spawn failure ([`ProcUnreadable`]) and is retried.
//!
//! **Transient and persistent launch failures.** Only causes that retrying
//! cannot change halt a child: a missing hook, a reaper executable that cannot
//! be executed or does not answer the hello, a foreign `/proc`, an executable
//! that drifted from its digest. Running out of descriptors (`EMFILE`,
//! `ENFILE`), memory (`ENOMEM`) or processes (`EAGAIN`), an interrupted call
//! and every other passing condition — anywhere in staging, the `/proc` check,
//! cgroup creation, the reaper's spawn and handshake — is a spawn failure: the
//! child restarts with backoff once the resource is back ([`is_transient`]).
//!
//! The reaper holds the owner's ends of the child's stdio pipes, so a child
//! cannot notice its owner's death or a closed pipe (stdin EOF, `EPIPE`) and
//! exit before its tree is killed.
//!
//! The root is observed with `waitid(…, WNOWAIT)` by the reaper and reaped
//! only *after* the tree was killed, so its PID/PGID cannot be recycled while
//! the tree is still addressed (the discipline of `ah-core`'s executor).
//!
//! **Owner death on unix.** An owner killed by `SIGKILL` runs no destructors.
//! The reaper holds one end of a socket whose other end only the owner holds;
//! end-of-file on it — the owner retiring the generation, or dying — makes the
//! reaper kill the tree, reap it, remove the cgroup and exit. It blocks every
//! signal and leaves the owner's session, so neither a terminal hang-up nor a
//! signal to the owner's process group stops it first. It is not in the data
//! path: the child's stdio pipes connect child and owner directly.
//!
//! **Reaper death on unix.** The owner notices at once (end-of-file on the
//! reaper's event pipe, which only the reaper holds) and fails over as far as
//! the OS allows: on Linux the root was started with
//! `PR_SET_PDEATHSIG(SIGKILL)`, so the kernel kills it with its reaper, and
//! with a cgroup the owner writes the generation's `cgroup.kill`, which kills
//! every member, and removes the emptied cgroup. Not covered: without a
//! cgroup, descendants of the root (other than the root itself) on Linux, and
//! the whole tree on macOS, which has neither mechanism; they are left to exit
//! at the end-of-file on their stdin when the owner tears the generation down.
//! The root's parent-death signal is itself not guaranteed: the kernel clears
//! it when the root executes a set-user-ID, set-group-ID or file-capability
//! image, and the root may clear it with `prctl(PR_SET_PDEATHSIG, 0)`. Nothing
//! outside the root can read it (no `/proc` field shows it), so the reaper
//! cannot tell; such a root survives its reaper's death without a cgroup.
//! An unprivileged process cannot lower the reaper's out-of-memory priority
//! below the owner's, but the reaper's tiny resident size gives it the lowest
//! `oom_score` of the three.

use std::io;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::watch;

use crate::health::ExitStatusInfo;
use crate::identity::Digest;
use crate::plan::{ChildPlan, PlanError};

#[cfg(windows)]
#[path = "windows.rs"]
mod imp;

#[cfg(unix)]
#[path = "unix.rs"]
mod imp;

#[cfg(target_os = "linux")]
mod cgroup;
#[cfg(unix)]
mod reaper;
#[cfg(unix)]
use ah_proc_contain::walk;

#[cfg(unix)]
pub use ah_proc_contain::command_supervisor;

/// Serve as a reaper: the process was started with
/// [`crate::reaper::REAPER_ARGUMENT`]. Never returns.
#[cfg(unix)]
pub(crate) fn serve_as_reaper() -> ! {
    reaper::serve_as_reaper()
}

/// Record the identity of this process's executable file (macOS, from the
/// reaper hook: `CurrentExe` reapers run it by path, and an upgrade may
/// replace it under a long-running owner).
#[cfg(target_os = "macos")]
pub(crate) fn record_owner_image() {
    reaper::record_owner_image();
}

/// How (and whether) `memory-max-bytes` is enforced on this platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryEnforcement {
    /// Windows: committed memory of the whole Job (all descendants combined).
    JobCommittedMemory,
    /// Linux: `RLIMIT_DATA` per process (inherited by descendants).
    PerProcessDataLimit,
    /// No kernel enforcement is available (macOS).
    NotEnforced,
}

/// The memory-ceiling mechanism this build uses.
pub const fn memory_enforcement() -> MemoryEnforcement {
    #[cfg(windows)]
    {
        MemoryEnforcement::JobCommittedMemory
    }
    #[cfg(target_os = "linux")]
    {
        MemoryEnforcement::PerProcessDataLimit
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        MemoryEnforcement::NotEnforced
    }
}

/// The mechanism that owns one generation's whole process tree. See the
/// [module documentation](self) for what each one guarantees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TreeContainment {
    /// A private kill-on-close Job Object (Windows).
    WindowsJob,
    /// A dedicated cgroup v2 below the owner's cgroup (Linux): no descendant
    /// can leave it.
    LinuxCgroup,
    /// The descendants of the generation's reaper, a child subreaper that
    /// adopts every orphaned descendant, plus the process group (Linux without
    /// a writable cgroup): no descendant can leave it either.
    LinuxSubreaper,
    /// The process group plus every descendant reachable through parent links
    /// from the reaper (macOS): a descendant that left the group and lost its
    /// parents first is not covered.
    ProcessGroupAndDescendants,
}

/// Whether a Linux owner contains children in cgroups.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LinuxCgroupUse {
    /// Use a child cgroup when the owner's cgroup v2 is writable (delegated);
    /// otherwise contain through the reaper alone
    /// ([`TreeContainment::LinuxSubreaper`]). A refused join switches the
    /// owner to the reaper alone for its later launches.
    #[default]
    WhenWritable,
    /// Never create cgroups (for owners whose cgroup is managed by someone
    /// else): [`TreeContainment::LinuxSubreaper`]. Ignored on other
    /// platforms.
    Never,
}

/// The program a Linux / macOS owner runs as each generation's reaper (see
/// [`crate::reaper`] for the contract). Ignored on Windows, which has no
/// reaper.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ReaperExecutable {
    /// The owner's own executable (`/proc/self/exe` on Linux, so even a
    /// replaced or deleted binary runs the very image of the owner). Its
    /// `main` must call [`crate::reaper::main_if_requested`] first; an owner
    /// that never called it fails every launch with
    /// [`PersistentReason::ContainmentUnavailable`](crate::PersistentReason).
    ///
    /// macOS has no name for the running image and executes the path, so an
    /// upgrade that replaces or removes the binary under a long-running owner
    /// changes what runs: a replacement that still answers as this owner's
    /// reaper is used; a path that cannot be executed (removed, or still being
    /// written) fails each launch transiently, naming the upgrade; and a
    /// replacement that does not answer (another reaper protocol version)
    /// halts the child with `containment-unavailable` and a diagnostic to
    /// restart the owner. The hook records the file's identity at start-up to
    /// tell these apart.
    #[default]
    CurrentExe,
    /// Another executable whose `main` calls
    /// [`crate::reaper::main_if_requested`] first (for owners that cannot
    /// install the hook themselves, such as test harnesses). Trusted like the
    /// owner itself: it runs with the owner's identity and environment.
    Path(PathBuf),
}

/// Owner-local launch options (not part of the digest-pinned plan).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostOptions {
    /// Linux cgroup containment.
    pub linux_cgroup: LinuxCgroupUse,
    /// The program that serves as each generation's reaper (Linux / macOS).
    pub reaper: ReaperExecutable,
}

/// A launched child: async stdio plus the tree handle.
pub(crate) struct Launched {
    pub(crate) stdin: ChildStdin,
    pub(crate) stdout: ChildStdout,
    pub(crate) stderr: ChildStderr,
    pub(crate) tree: Arc<ProcessTree>,
}

/// Why a launch failed.
#[derive(Debug)]
pub(crate) enum LaunchError {
    /// The executable is unavailable or no longer matches its pinned digest;
    /// nothing was executed.
    Integrity(PlanError),
    /// The process (or its containment) could not be created; a later
    /// attempt may succeed.
    Spawn(io::Error),
    /// Containment is impossible for this owner as configured; retrying
    /// cannot help, and nothing was executed or signalled. (Unix only:
    /// Windows' Job is always available.)
    #[cfg_attr(windows, allow(dead_code))]
    Containment(ContainmentError),
}

/// Why this owner cannot contain a child at all (unix: the reaper and
/// `/proc`; Windows has neither and never reports one).
#[derive(Debug)]
#[cfg_attr(windows, allow(dead_code))]
pub(crate) enum ContainmentError {
    /// `/proc` belongs to another PID namespace (or is missing), so no
    /// process can be proven to be the one signalled (Linux).
    ForeignProc,
    /// [`ReaperExecutable::CurrentExe`] was chosen, but this process never
    /// called [`crate::reaper::main_if_requested`].
    ReaperHookMissing,
    /// The reaper executable could not be executed, or did not answer the
    /// reaper handshake (no hook, or another protocol version).
    ReaperUnavailable(String),
    /// [`ReaperExecutable::CurrentExe`] on macOS (which runs it by path): an
    /// upgrade replaced this owner's executable after the owner started, and
    /// the program now at its path does not answer as this owner's reaper
    /// (another protocol version, or no hook). Only restarting the owner (or
    /// restoring its executable and resetting the circuit) helps.
    OwnerExecutableReplaced(String),
}

impl std::fmt::Display for ContainmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForeignProc => f.write_str(
                "/proc belongs to another PID namespace; process-tree containment is impossible",
            ),
            Self::ReaperHookMissing => f.write_str(concat!(
                "this executable never called ah_plugin_host::reaper::main_if_requested(), ",
                "so it cannot serve as its own reaper"
            )),
            Self::ReaperUnavailable(why) => write!(f, "the reaper executable is unusable: {why}"),
            Self::OwnerExecutableReplaced(why) => write!(
                f,
                "{why}; restart the owner to run plugins again (or restore its executable and \
                 reset the circuit)"
            ),
        }
    }
}

/// `/proc/self/status` exists but could not be read (this errno), so whether
/// `/proc` is this process's own was not decided: a passing condition (most
/// likely no descriptor or memory left), never a foreign `/proc`. Carried as a
/// [`LaunchError::Spawn`], so the launch is retried with backoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(windows, allow(dead_code))]
pub(crate) struct ProcUnreadable(pub(crate) i32);

impl std::fmt::Display for ProcUnreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "/proc/self/status could not be read to check the PID namespace ({}); retrying",
            io::Error::from_raw_os_error(self.0)
        )
    }
}

impl std::error::Error for ProcUnreadable {}

impl From<ProcUnreadable> for LaunchError {
    fn from(error: ProcUnreadable) -> Self {
        Self::Spawn(io::Error::new(
            io::Error::from_raw_os_error(error.0).kind(),
            error,
        ))
    }
}

/// Whether `error` is a passing condition — a shortage of descriptors,
/// memory, processes or system resources, an interrupted call, a file busy
/// being written or (Windows) locked by another process — that a later
/// attempt may get past.
pub(crate) fn is_transient(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::OutOfMemory
    ) {
        return true;
    }
    let Some(code) = error.raw_os_error() else {
        return false;
    };
    #[cfg(unix)]
    {
        matches!(
            code,
            libc::EMFILE
                | libc::ENFILE
                | libc::ENOMEM
                | libc::EAGAIN
                | libc::EINTR
                | libc::ENOBUFS
                | libc::ETXTBSY
        )
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            ERROR_COMMITMENT_LIMIT, ERROR_LOCK_VIOLATION, ERROR_NO_SYSTEM_RESOURCES,
            ERROR_NONPAGED_SYSTEM_RESOURCES, ERROR_NOT_ENOUGH_MEMORY, ERROR_OUTOFMEMORY,
            ERROR_PAGED_SYSTEM_RESOURCES, ERROR_PAGEFILE_QUOTA, ERROR_SHARING_VIOLATION,
            ERROR_TOO_MANY_OPEN_FILES, ERROR_WORKING_SET_QUOTA,
        };
        u32::try_from(code).is_ok_and(|code| {
            matches!(
                code,
                ERROR_TOO_MANY_OPEN_FILES
                    | ERROR_NOT_ENOUGH_MEMORY
                    | ERROR_OUTOFMEMORY
                    | ERROR_SHARING_VIOLATION
                    | ERROR_LOCK_VIOLATION
                    | ERROR_NO_SYSTEM_RESOURCES
                    | ERROR_NONPAGED_SYSTEM_RESOURCES
                    | ERROR_PAGED_SYSTEM_RESOURCES
                    | ERROR_WORKING_SET_QUOTA
                    | ERROR_PAGEFILE_QUOTA
                    | ERROR_COMMITMENT_LIMIT
            )
        })
    }
}

/// The launch error for an executable that could not be opened or read: a
/// passing condition ([`is_transient`]) is a spawn failure, retried with
/// backoff; anything else means the executable is unavailable — an
/// integrity failure, which halts the child.
fn unreadable(plan: &ChildPlan, error: &io::Error) -> LaunchError {
    if is_transient(error) {
        let again = match error.raw_os_error() {
            Some(code) => io::Error::from_raw_os_error(code),
            None => io::Error::new(error.kind(), error.to_string()),
        };
        LaunchError::Spawn(io::Error::new(
            again.kind(),
            format!(
                "the plugin executable {} could not be read: {again}",
                plan.executable().display()
            ),
        ))
    } else {
        LaunchError::Integrity(plan.unavailable(error))
    }
}

/// The root's observed exit (`status` is `None` when it could not be read).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootExit {
    pub(crate) status: Option<ExitStatusInfo>,
}

/// Ownership of one child's whole process tree.
pub(crate) struct ProcessTree {
    pid: u32,
    containment: TreeContainment,
    exit: watch::Receiver<Option<RootExit>>,
    imp: imp::Tree,
}

impl ProcessTree {
    /// Diagnostic PID of the root.
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    /// The mechanism containing this tree.
    pub(crate) fn containment(&self) -> TreeContainment {
        self.containment
    }

    /// Kill every process in the tree, synchronously, idempotently and
    /// bounded, and return whether the tree is **proven dead**. On unix the
    /// reaper kills it and then tries for up to 2 s to prove it dead (the
    /// root and every process it signalled or remembered exited, a complete
    /// walk finds no live descendant, a cgroup is empty); it answers
    /// "unconfirmed" if it cannot — `false` here — and a reaper that does not
    /// answer within the 5 s command timeout is failed over (`true` only when
    /// a cgroup proves the tree dead). On Windows it terminates the Job and
    /// waits (up to 5 s) until the Job's processes have exited. It blocks, so
    /// async code calls [`Self::kill_off_worker`].
    pub(crate) fn kill(&self) -> bool {
        self.imp.kill()
    }

    /// [`Self::kill`] on Tokio's blocking pool, so an async worker never
    /// waits for the reaper.
    pub(crate) async fn kill_off_worker(self: &Arc<Self>) -> bool {
        let tree = self.clone();
        tokio::task::spawn_blocking(move || tree.kill()).await.unwrap_or(false)
    }

    /// Called before the child is asked to exit gracefully: a root that exits
    /// on request orphans its descendants, so where containment is a
    /// process-tree walk the current descendants are recorded now and killed
    /// with the tree.
    pub(crate) fn before_graceful_exit(&self) {
        self.imp.before_graceful_exit();
    }

    /// [`Self::before_graceful_exit`] on Tokio's blocking pool (it waits for
    /// the reaper's acknowledgement).
    pub(crate) async fn before_graceful_exit_off_worker(self: &Arc<Self>) {
        let tree = self.clone();
        let _ = tokio::task::spawn_blocking(move || tree.before_graceful_exit()).await;
    }

    /// Wait until the root process exits (descendants may still be alive).
    pub(crate) async fn wait_root(&self) -> RootExit {
        let mut exit = self.exit.clone();
        loop {
            if let Some(observed) = *exit.borrow_and_update() {
                return observed;
            }
            if exit.changed().await.is_err() {
                // The observer ended without publishing (cannot happen in
                // practice); report an unknown status rather than hang.
                return RootExit { status: None };
            }
        }
    }

    /// Terminate the whole tree and confirm retirement within `timeout`.
    pub(crate) async fn retire(&self, timeout: Duration) -> io::Result<()> {
        self.imp.retire(timeout).await
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        // Last reference gone without an explicit retirement (owner dropped
        // mid-flight, task aborted): never leave the tree running. `Drop`
        // cannot await, so this kill blocks the dropping thread — possibly an
        // async worker — for as long as the reaper takes to answer it
        // (milliseconds: one walk and the root's exit; at most the reaper's
        // 2 s proof bound, or the 5 s command timeout if it is stuck). It is
        // synchronous on purpose: when an owner's `PluginHost` drop returns,
        // its trees are dead — or a tree that could not be proven dead was
        // reported (`HostShared::drop` kills first and reports that).
        let _ = self.imp.kill();
    }
}

/// Verify and launch `plan`'s executable inside a fresh tree container.
/// Blocking; must run inside a Tokio runtime context (the host calls it from
/// `spawn_blocking`).
pub(crate) fn launch(plan: &ChildPlan, options: HostOptions) -> Result<Launched, LaunchError> {
    let staged = imp::stage(plan)?;
    imp::launch(plan, staged, options)
}

/// The command Windows starts from: frozen arguments, the constructed
/// environment only, the package root as working directory, piped stdio.
/// (Unix prepares the same from raw parts for the reaper.)
#[cfg(windows)]
fn command(plan: &ChildPlan, program: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command
        .args(plan.args())
        .env_clear()
        .envs(plan.env())
        .current_dir(plan.package_root())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    command
}

/// Stream `reader` through BLAKE3, handing every chunk to `sink` as well, and
/// compare the digest with the plan's pin. Read errors are integrity failures
/// (the executable is unavailable) unless they are passing ([`unreadable`]);
/// `sink` errors are returned as spawn failures by the caller.
fn hash_through(
    plan: &ChildPlan,
    reader: &mut impl io::Read,
    mut sink: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<(), LaunchError> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(unreadable(plan, &error)),
        };
        hasher.update(&buffer[..read]);
        sink(&buffer[..read]).map_err(LaunchError::Spawn)?;
    }
    let actual = Digest::from_bytes(*hasher.finalize().as_bytes());
    plan.check_digest(actual).map_err(LaunchError::Integrity)
}

#[cfg(test)]
mod tests {
    //! The executable that is launched is the executable that was verified:
    //! a swap after planning is caught, and a swap racing the launch can never
    //! slip unverified bytes in.

    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::{LaunchError, imp};
    use crate::identity::{
        Digest, IsolationScope, OwnerInstance, OwnerInstanceId, OwnerRole, PackageId,
        PackageIdentity, PackageVersion, PluginId, ProtocolRange, ProtocolVersion,
    };
    use crate::plan::{ChildPlan, ChildSpec, HostPlan, PlanError};
    use crate::policy::{PluginHostPolicy, PluginHostPolicyConfig};
    use crate::test_log::{ensure, logged};

    const GOOD: &[u8] = b"verified executable bytes";
    const EVIL: &[u8] = b"swapped-in executable bytes";

    /// A package root holding `bin/tool` = [`GOOD`], and its one-child plan.
    fn planned() -> Result<(tempfile::TempDir, HostPlan), String> {
        planned_with(GOOD, &[])
    }

    /// A package root holding `bin/tool` = `bytes` (executable), and its
    /// one-child plan running it with `args`.
    fn planned_with(bytes: &[u8], args: &[&str]) -> Result<(tempfile::TempDir, HostPlan), String> {
        planned_named(bytes, args, "tool")
    }

    /// [`planned_with`] with the staged executable under a chosen file name.
    ///
    /// The name is not cosmetic: `argv[0]` is the executable's real path (see
    /// `reaper::Exec`), and a multi-call binary decides which tool it is from
    /// it. The dev shell's `sleep` is a symlink to GNU `coreutils`, so staged
    /// as `tool` it reports an unknown program and exits at once instead of
    /// sleeping -- leaving nothing whose `/proc/<pid>/exe` could be read.
    fn planned_named(
        bytes: &[u8],
        args: &[&str],
        name: &str,
    ) -> Result<(tempfile::TempDir, HostPlan), String> {
        let dir = tempfile::Builder::new()
            .prefix("ahph-stage-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        std::fs::create_dir_all(dir.path().join("bin")).map_err(|e| e.to_string())?;
        std::fs::write(dir.path().join("bin").join(name), bytes).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                dir.path().join("bin").join(name),
                std::fs::Permissions::from_mode(0o755),
            )
            .map_err(|e| e.to_string())?;
        }
        let range = ProtocolRange::exactly(ProtocolVersion::new(1, 0));
        let spec = ChildSpec {
            plugin: PluginId::new("tool").map_err(|e| e.to_string())?,
            scope: IsolationScope::new("shared").map_err(|e| e.to_string())?,
            package: PackageIdentity {
                id: PackageId::new("pkg").map_err(|e| e.to_string())?,
                version: PackageVersion::new("1").map_err(|e| e.to_string())?,
            },
            package_root: dir.path().to_path_buf(),
            executable: PathBuf::from("bin").join(name),
            executable_digest: Digest::of_bytes(bytes),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: BTreeMap::new(),
            protocol: range,
            capabilities: BTreeSet::new(),
            limit_requests: PluginHostPolicyConfig::default(),
        };
        let owner = OwnerInstance::new(
            OwnerRole::new("test").map_err(|e| e.to_string())?,
            OwnerInstanceId::new("stage").map_err(|e| e.to_string())?,
        );
        let plan = HostPlan::builder(owner, PluginHostPolicy::default())
            .child(spec)
            .build(range)
            .map_err(|e| e.to_string())?;
        Ok((dir, plan))
    }

    fn child(plan: &HostPlan) -> Result<&ChildPlan, String> {
        plan.children().next().ok_or_else(|| "no child".to_owned())
    }

    /// Atomically replace `target` with `bytes` (write a sibling, rename over).
    fn replace(target: &Path, bytes: &[u8], scratch: &str) -> std::io::Result<()> {
        let sibling = target.with_extension(scratch);
        std::fs::write(&sibling, bytes)?;
        let renamed = std::fs::rename(&sibling, target);
        if renamed.is_err() {
            let _ = std::fs::remove_file(&sibling);
        }
        renamed
    }

    /// The bytes a staged launch would execute.
    fn staged_bytes(staged: &imp::Staged, child: &ChildPlan) -> std::io::Result<Vec<u8>> {
        #[cfg(unix)]
        {
            // The verified file itself, through the staged descriptor.
            let _ = child;
            staged.bytes()
        }
        #[cfg(windows)]
        {
            // The locked original is what CreateProcess maps.
            let _ = staged;
            std::fs::read(child.executable())
        }
    }

    fn is_drift(result: &Result<imp::Staged, LaunchError>) -> bool {
        matches!(
            result,
            Err(LaunchError::Integrity(PlanError::DigestDrift { .. }))
        )
    }

    #[test]
    fn a_swap_after_planning_is_detected_and_a_staged_launch_cannot_be_swapped() {
        logged(
            "a_swap_after_planning_is_detected_and_a_staged_launch_cannot_be_swapped",
            |log| {
                let (_dir, plan) = planned()?;
                let child = child(&plan)?;
                let staged = imp::stage(child).map_err(|e| format!("{e:?}"))?;
                ensure!(
                    log,
                    staged_bytes(&staged, child).map_err(|e| e.to_string())? == GOOD,
                    "the staged launch holds the verified bytes"
                );
                #[cfg(unix)]
                {
                    // Nothing was copied or relocated: the staged descriptor
                    // is the planned file itself.
                    let same = staged.identity_of(child.executable());
                    ensure!(
                        log,
                        same == Some(true),
                        "the staged file is not the planned executable: {same:?}"
                    );
                }
                let swap = replace(child.executable(), EVIL, "swap");
                let write = std::fs::write(child.executable(), EVIL);
                log.line(format!("while staged: replace {swap:?}, write {write:?}"));
                #[cfg(windows)]
                {
                    // The share-mode lock refuses every change, including to
                    // the directories above the file.
                    let parent = child.executable().parent().ok_or("parent")?;
                    let moved = parent.with_file_name("moved");
                    let rename_parent = std::fs::rename(parent, &moved);
                    let delete = std::fs::remove_file(child.executable());
                    log.line(format!(
                        "rename parent {rename_parent:?}, delete {delete:?}"
                    ));
                    ensure!(
                        log,
                        swap.is_err()
                            && write.is_err()
                            && rename_parent.is_err()
                            && delete.is_err(),
                        "the locked executable and its directories cannot change"
                    );
                }
                ensure!(
                    log,
                    staged_bytes(&staged, child).map_err(|e| e.to_string())? == GOOD,
                    "what would execute is still exactly the verified bytes"
                );
                #[cfg(unix)]
                {
                    // The swap replaced the path, not the verified file (whose
                    // bytes are still the verified ones, above). Unlinking it
                    // changed its status-change time, so a launch from this
                    // staging would be refused as changed.
                    let swapped = staged.identity_of(child.executable());
                    let unchanged = staged.still_verified();
                    log.line(format!(
                        "after the swap: verified file unchanged {unchanged}"
                    ));
                    ensure!(
                        log,
                        swapped == Some(false),
                        "the path still names the verified file: {swapped:?}"
                    );
                }
                drop(staged);
                // After planning, with the lock gone: drift is detected and
                // nothing is staged.
                replace(child.executable(), EVIL, "after").map_err(|e| e.to_string())?;
                let drifted = imp::stage(child);
                let detected = is_drift(&drifted);
                ensure!(log, detected, "drift detected: {:?}", drifted.err());
                Ok(())
            },
        );
    }

    /// The verified file changed *in place* (same inode) after staging: the
    /// root refuses to execute it and the launch is an integrity failure, not
    /// a spawn failure. An unchanged staging of the same bytes proceeds to
    /// `execve` (which fails only because the bytes are not a program).
    // Unix only: Windows' share-mode lock makes the in-place write itself
    // fail, which the swap test above asserts.
    #[cfg(unix)]
    #[test]
    fn an_in_place_change_after_staging_is_refused_at_launch() {
        logged(
            "an_in_place_change_after_staging_is_refused_at_launch",
            |log| {
                use std::io::Write;
                use std::os::unix::fs::PermissionsExt;
                let (_dir, plan) = planned()?;
                let child = child(&plan)?;
                std::fs::set_permissions(
                    child.executable(),
                    std::fs::Permissions::from_mode(0o755),
                )
                .map_err(|e| e.to_string())?;
                let unchanged = imp::stage(child).map_err(|e| format!("{e:?}"))?;
                let proceeded = imp::launch(child, unchanged, crate::test_reaper::options()?);
                let proceeded = proceeded.err().map(|e| format!("{e:?}"));
                log.line(format!("unchanged: {proceeded:?}"));
                ensure!(
                    log,
                    proceeded.as_deref().is_some_and(|e| e.starts_with("Spawn(")),
                    "an unchanged staging must reach execve: {proceeded:?}"
                );
                let staged = imp::stage(child).map_err(|e| format!("{e:?}"))?;
                // Past any timestamp granularity, so the change is visible.
                std::thread::sleep(Duration::from_millis(50));
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(child.executable())
                    .and_then(|mut file| file.write_all(b" and more"))
                    .map_err(|e| e.to_string())?;
                ensure!(
                    log,
                    !staged.still_verified(),
                    "the in-place change went unnoticed"
                );
                let refused = imp::launch(child, staged, crate::test_reaper::options()?);
                let changed = matches!(
                    refused,
                    Err(LaunchError::Integrity(PlanError::ExecutableChanged { .. }))
                );
                log.line(format!(
                    "changed in place: {:?}",
                    refused.err().map(|e| format!("{e:?}"))
                ));
                ensure!(log, changed, "the changed executable was not refused");
                Ok(())
            },
        );
    }

    /// A swapper keeps replacing the executable with good and evil bytes while
    /// launches are staged. Every staging either fails as drift or yields
    /// exactly the verified bytes — never the evil ones.
    #[test]
    fn staging_under_a_concurrent_swapper_never_yields_unverified_bytes() {
        logged(
            "staging_under_a_concurrent_swapper_never_yields_unverified_bytes",
            |log| {
                let (_dir, plan) = planned()?;
                let child = child(&plan)?;
                let target = child.executable().to_path_buf();
                let stop = Arc::new(AtomicBool::new(false));
                let swapper = {
                    let stop = stop.clone();
                    let target = target.clone();
                    std::thread::spawn(move || {
                        let mut swaps = 0u64;
                        let mut index = 0u64;
                        while !stop.load(Ordering::Relaxed) {
                            let bytes = if index.is_multiple_of(2) { EVIL } else { GOOD };
                            if replace(&target, bytes, "race").is_ok() {
                                swaps += 1;
                            }
                            index += 1;
                        }
                        swaps
                    })
                };
                let (mut verified, mut drift, mut unavailable) = (0u64, 0u64, 0u64);
                let started = Instant::now();
                let mut mismatch = None;
                // At least three seconds, and until both outcomes were seen
                // (bounded, for a pathological scheduler).
                while started.elapsed() < Duration::from_secs(3)
                    || ((verified == 0 || drift == 0)
                        && started.elapsed() < Duration::from_secs(60))
                {
                    match imp::stage(child) {
                        Ok(staged) => {
                            verified += 1;
                            let bytes = staged_bytes(&staged, child).map_err(|e| e.to_string())?;
                            if bytes != GOOD {
                                mismatch = Some(String::from_utf8_lossy(&bytes).into_owned());
                                break;
                            }
                        }
                        Err(LaunchError::Integrity(PlanError::DigestDrift { .. })) => drift += 1,
                        // The swapper's rename can momentarily leave the path
                        // unopenable (a sharing violation on Windows).
                        Err(_) => unavailable += 1,
                    }
                }
                stop.store(true, Ordering::Relaxed);
                let swaps = swapper.join().map_err(|_| "swapper panicked")?;
                log.line(format!(
                    "{verified} verified, {drift} drift, {unavailable} unavailable, {swaps} swaps"
                ));
                ensure!(
                    log,
                    mismatch.is_none(),
                    "unverified bytes staged: {mismatch:?}"
                );
                ensure!(
                    log,
                    verified > 0 && drift > 0 && swaps > 0,
                    "the race was exercised in both directions"
                );
                Ok(())
            },
        );
    }

    /// A native image staged, then its *directory* swapped — which leaves the
    /// verified inode, and so its identity (status-change time included),
    /// untouched, so no identity check can notice: Linux executes the verified
    /// descriptor (`execveat`), so the verified program runs, from the moved
    /// file (`/proc/<pid>/exe`), and the file now at the path never runs.
    /// Executing native images by path, as scripts are, would instead refuse
    /// the launch as changed (or, without the path check, run the swapped-in
    /// file). Linux only: macOS has no `execveat` and executes every image by
    /// path (a residual window documented in the spec).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_native_image_runs_through_its_verified_descriptor_after_a_directory_swap() {
        logged(
            "a_native_image_runs_through_its_verified_descriptor_after_a_directory_swap",
            |log| {
                use std::os::unix::fs::PermissionsExt;
                let native =
                    std::fs::read(crate::test_tools::tool("sleep")?).map_err(|e| e.to_string())?;
                // Named `sleep`: this stages the real multi-call coreutils
                // binary, which dispatches on `argv[0]`.
                let (dir, plan) = planned_named(&native, &["30"], "sleep")?;
                let child = child(&plan)?;
                let staged = imp::stage(child).map_err(|e| format!("{e:?}"))?;
                let bin = dir.path().join("bin");
                let moved = dir.path().join("bin.verified");
                std::fs::rename(&bin, &moved).map_err(|e| e.to_string())?;
                std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
                let marker = dir.path().join("swapped-in-file-ran");
                std::fs::write(
                    bin.join("sleep"),
                    format!("#!/bin/sh\ntouch '{}'\nexec sleep 30\n", marker.display()),
                )
                .map_err(|e| e.to_string())?;
                std::fs::set_permissions(bin.join("sleep"), std::fs::Permissions::from_mode(0o755))
                    .map_err(|e| e.to_string())?;
                let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
                let _entered = runtime.enter();
                let launched = imp::launch(child, staged, crate::test_reaper::options()?);
                let (outcome, image) = match &launched {
                    Ok(launched) => {
                        let pid = launched.tree.pid();
                        // Long enough for a swapped-in script to have run.
                        std::thread::sleep(Duration::from_millis(300));
                        let image = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
                        (format!("running {pid}"), image)
                    }
                    Err(error) => (format!("refused: {error:?}"), None),
                };
                log.line(format!(
                    "after the directory swap: {outcome}, image {image:?}, swapped-in file ran \
                     {}",
                    marker.exists()
                ));
                if let Ok(launched) = launched {
                    let retired = runtime.block_on(launched.tree.retire(Duration::from_secs(30)));
                    log.line(format!("retired: {retired:?}"));
                }
                ensure!(log, !marker.exists(), "the swapped-in file ran");
                ensure!(
                    log,
                    image.as_deref() == Some(moved.join("sleep").as_path()),
                    "the verified image did not run through its descriptor: {outcome}"
                );
                Ok(())
            },
        );
    }

    /// Only a cause retrying cannot change halts a child: a shortage of
    /// descriptors, memory, processes or (Windows) a file locked by another
    /// process is passing, so an executable that cannot be opened for such a
    /// reason fails the launch as a spawn failure (retried with backoff),
    /// while a missing one is an integrity failure.
    #[test]
    fn passing_shortages_are_transient_and_a_missing_executable_is_not() {
        logged(
            "passing_shortages_are_transient_and_a_missing_executable_is_not",
            |log| {
                #[cfg(unix)]
                let (passing, lasting) = (
                    vec![
                        libc::EMFILE,
                        libc::ENFILE,
                        libc::ENOMEM,
                        libc::EAGAIN,
                        libc::EINTR,
                        libc::ENOBUFS,
                        libc::ETXTBSY,
                    ],
                    vec![libc::ENOENT, libc::EACCES, libc::ENOTDIR, libc::EINVAL],
                );
                // ERROR_TOO_MANY_OPEN_FILES, ERROR_NOT_ENOUGH_MEMORY,
                // ERROR_OUTOFMEMORY, ERROR_SHARING_VIOLATION,
                // ERROR_LOCK_VIOLATION, ERROR_NO_SYSTEM_RESOURCES,
                // ERROR_COMMITMENT_LIMIT; then FILE_NOT_FOUND,
                // PATH_NOT_FOUND, ACCESS_DENIED.
                #[cfg(windows)]
                let (passing, lasting) = (vec![4, 8, 14, 32, 33, 1450, 1455], vec![2, 3, 5]);
                for code in &passing {
                    ensure!(
                        log,
                        super::is_transient(&std::io::Error::from_raw_os_error(*code)),
                        "os error {code} is passing"
                    );
                }
                for code in &lasting {
                    ensure!(
                        log,
                        !super::is_transient(&std::io::Error::from_raw_os_error(*code)),
                        "os error {code} is not passing"
                    );
                }
                let (_dir, plan) = planned()?;
                let child = child(&plan)?;
                let shortage =
                    super::unreadable(child, &std::io::Error::from_raw_os_error(passing[0]));
                let missing =
                    super::unreadable(child, &std::io::Error::from_raw_os_error(lasting[0]));
                log.line(format!("shortage: {shortage:?}; missing: {missing:?}"));
                ensure!(
                    log,
                    matches!(shortage, LaunchError::Spawn(_)),
                    "a shortage halted the child"
                );
                ensure!(
                    log,
                    matches!(
                        missing,
                        LaunchError::Integrity(PlanError::ExecutableUnavailable { .. })
                    ),
                    "a missing executable was not an integrity failure"
                );
                Ok(())
            },
        );
    }

    /// The launch's own classification steps (unix): a cgroup (or its
    /// `cgroup.procs`) that cannot be had for a passing reason fails the
    /// launch transiently and otherwise means "no cgroup" (Linux); a refused
    /// join falls back only when it is final and a cgroup was being joined;
    /// and a reaper program that fails to execute for a passing reason is
    /// retried, while one that cannot be executed at all halts the child.
    #[cfg(unix)]
    #[test]
    fn launch_failures_are_classified_by_their_cause() {
        logged("launch_failures_are_classified_by_their_cause", |log| {
            use super::reaper::{ReaperProgram, SpawnFailure};
            use super::{ContainmentError, ReaperExecutable};
            let os = std::io::Error::from_raw_os_error;
            #[cfg(target_os = "linux")]
            {
                let had = imp::usable::<u8>(Ok(7));
                let passing = imp::usable::<u8>(Err(os(libc::EMFILE)));
                let refused = imp::usable::<u8>(Err(os(libc::EACCES)));
                log.line(format!("cgroup: {had:?} / {passing:?} / {refused:?}"));
                ensure!(
                    log,
                    matches!(had, Ok(Some(7)))
                        && matches!(passing, Err(LaunchError::Spawn(_)))
                        && matches!(refused, Ok(None)),
                    "cgroup availability misclassified"
                );
            }
            let final_refusal = imp::refused_join(libc::EACCES, true);
            let passing_refusal = imp::refused_join(libc::ENOMEM, true);
            let without_cgroup = imp::refused_join(libc::EACCES, false);
            log.line(format!(
                "refused join: {final_refusal:?} / {passing_refusal:?} / {without_cgroup:?}"
            ));
            ensure!(
                log,
                final_refusal.is_none()
                    && matches!(passing_refusal, Some(LaunchError::Spawn(_)))
                    && matches!(without_cgroup, Some(LaunchError::Spawn(_))),
                "refused joins misclassified"
            );
            let program = ReaperProgram::resolve(&ReaperExecutable::Path(
                "/nonexistent/ah-plugin-host-reaper".into(),
            ))
            .map_err(|e| e.to_string())?;
            let mut verdicts = Vec::new();
            for (failure, persistent) in [
                (SpawnFailure::Exec(os(libc::EAGAIN)), false),
                (SpawnFailure::Exec(os(libc::EMFILE)), false),
                (SpawnFailure::Exec(os(libc::ENOENT)), true),
                (SpawnFailure::Exec(os(libc::ENOEXEC)), true),
                (SpawnFailure::Setup(os(libc::ENOENT)), false),
            ] {
                let shown = format!("{failure:?}");
                let error = imp::spawn_failed(&program, failure);
                let halted = matches!(
                    error,
                    LaunchError::Containment(ContainmentError::ReaperUnavailable(_))
                );
                verdicts.push(format!("{shown}: {error:?}"));
                ensure!(log, halted == persistent, "{shown} classified as {error:?}");
            }
            log.line(format!("reaper spawn failures: {verdicts:?}"));
            Ok(())
        });
    }

    // Unix only: descriptor limits (`RLIMIT_NOFILE`) and the reaper's
    // descriptor-hungry launch exist there; Windows launches through a Job
    // and has per-process handle quotas in the millions.
    #[cfg(unix)]
    mod descriptors;
    // Every OS: judging a re-run of this test binary needs no namespace (the
    // namespace tests are its Linux consumer).
    mod inner_run;
    #[cfg(target_os = "linux")]
    mod namespace;
}
