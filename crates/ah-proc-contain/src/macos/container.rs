// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS [`ProcessContainer`] / [`ContainedProcess`] implementation.
//!
//! See the [module docs](super) for why this is a process-*tree* container
//! rather than a process-*group* one, and for the tier it reports.

use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nix::sys::signal::Signal;
use tracing::{debug, trace, warn};

use crate::error::ContainError;
use crate::id::ContainerId;
use crate::tier::ContainmentTier;
use crate::traits::{ContainedProcess, ProcessContainer};

use super::tree::{
    ProcessIdentity, ProcessTable, is_current_now, is_signallable_pid, signal_tree,
    sort_deepest_first, walk_descendants,
};

/// How often the escalation and [`ContainedProcess::wait_empty`] loops re-check
/// membership.
///
/// Matches the interval `ah_mux_ah::AhPane::kill` uses, so the two paths take
/// the same time to notice the same exit.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Default grace period between SIGTERM and SIGKILL in [`ProcessTreeContainedProcess::terminate`].
pub const DEFAULT_GRACEFUL_TIMEOUT: Duration = Duration::from_secs(1);

/// Default time [`ProcessTreeContainedProcess::terminate`] waits after SIGKILL.
pub const DEFAULT_FORCE_TIMEOUT: Duration = Duration::from_secs(1);

/// Factory for macOS process-tree containers.
///
/// # Containment tier
///
/// [`ProcessContainer::tier`] always reports
/// [`ContainmentTier::ProcessGroupOnly`]. That value names the containment
/// *primitive* macOS offers — a process group and nothing else — and all three
/// of the tier's capability predicates are exactly right for this container:
/// it cannot freeze atomically, it is not escape-proof, and it requires PID
/// enumeration. What the tier name does **not** describe is how this container
/// terminates, which is a PPID-tree sweep and is strictly stronger than
/// `killpg`. See the [module docs](super) for the full argument.
#[derive(Debug)]
pub struct ProcessTreeContainer {
    /// Monotonic counter making each container's [`ContainerId`] unique within
    /// this process even when two roots briefly share a PID across reuse.
    next_id: AtomicU64,
}

impl Default for ProcessTreeContainer {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessTreeContainer {
    /// Create a factory.
    ///
    /// There is nothing to set up: macOS has no boundary object to allocate, so
    /// construction cannot fail and acquires no kernel resource.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(0),
        }
    }

    fn next_serial(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }
}

/// Rebuild a runnable [`Command`] from a borrowed one.
///
/// [`ProcessContainer::spawn`] takes `&Command`, but spawning needs `&mut`, so
/// the command has to be reconstructed. `std::process::Command` exposes
/// accessors for the program, arguments, environment *changes* and working
/// directory, and for nothing else.
///
/// The following therefore cannot be carried over, because the standard library
/// provides no way to read them back:
///
/// - **stdio configuration** (`stdin`/`stdout`/`stderr`): the child inherits
///   this process's descriptors.
/// - **`env_clear()`**: `get_envs()` reports the explicit additions and
///   removals but not whether the inherited environment was cleared, so a
///   cleared command is rebuilt as a non-cleared one.
/// - **`uid`/`gid`/`pre_exec` hooks** from `std::os::unix::process::CommandExt`.
///
/// Callers that need any of those should spawn the process themselves and use
/// [`ProcessTreeContainedProcess::adopt`], which imposes no such restriction.
fn rebuild_command(cmd: &Command) -> Command {
    let mut rebuilt = Command::new(cmd.get_program());
    rebuilt.args(cmd.get_args());
    if let Some(dir) = cmd.get_current_dir() {
        rebuilt.current_dir(dir);
    }
    for (key, value) in cmd.get_envs() {
        match value {
            Some(value) => rebuilt.env(key, value),
            None => rebuilt.env_remove(key),
        };
    }
    rebuilt
}

impl ProcessContainer for ProcessTreeContainer {
    /// Spawn `cmd` as the root of a new tree container.
    ///
    /// The child is placed in its own process group before `exec`, via
    /// `CommandExt::process_group(0)`. That is race-free (the `setpgid(0, 0)`
    /// happens in the forked child, so no window exists in which the child is
    /// in the caller's group) and it is what the reported tier records. It is
    /// deliberately *not* what termination uses.
    ///
    /// See [`rebuild_command`] for the command attributes that cannot survive
    /// the `&Command` signature; use [`ProcessTreeContainedProcess::adopt`]
    /// when they matter.
    fn spawn(&self, cmd: &Command) -> Result<Box<dyn ContainedProcess>, ContainError> {
        use std::os::unix::process::CommandExt as _;

        let mut rebuilt = rebuild_command(cmd);
        // Placing the child in its own group costs nothing and keeps a stray
        // `kill(-pgid, …)` from anyone else reaching the invoking shell.
        rebuilt.process_group(0);

        let child = rebuilt.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                ContainError::permission_denied(format!(
                    "cannot execute {:?}: {error}",
                    cmd.get_program()
                ))
            } else {
                ContainError::spawn_failed(format!(
                    "failed to spawn {:?}: {error}",
                    cmd.get_program()
                ))
            }
        })?;

        let contained = ProcessTreeContainedProcess::adopt_with_serial(child, self.next_serial())?;
        Ok(Box::new(contained))
    }

    /// Always [`ContainmentTier::ProcessGroupOnly`]; see the type docs.
    fn tier(&self) -> ContainmentTier {
        ContainmentTier::ProcessGroupOnly
    }
}

/// A tree of processes rooted at one spawned or adopted process.
///
/// # What membership means here
///
/// There is no kernel object holding these processes together, so membership is
/// **discovered by observation**: every operation walks PPID links from the
/// root and from every process this container has previously seen, and unions
/// the result into a remembered set. Walking from previously-seen processes as
/// well as from the root is what keeps a helper that daemonized out of the
/// root's tree reachable — it was observed while the root still owned it, and
/// it stays a walk root from then on, so even processes it creates *after*
/// being reparented are found.
///
/// The hole this leaves is exact and unavoidable without a boundary: a
/// descendant that double-forks and is reparented **in between two
/// observations** was never seen, so nothing links it to this container and it
/// will not be terminated. macOS provides no mechanism that would find it.
///
/// # What is not implemented, and why
///
/// - [`freeze`](ContainedProcess::freeze) and [`thaw`](ContainedProcess::thaw)
///   return [`ContainError::FreezeNotSupported`]. This is a real gap, not an
///   oversight: freeze exists to give diagnostics a *consistent* snapshot, and
///   a `SIGSTOP` sweep over an enumerated tree cannot provide one — a process
///   that forks between two `SIGSTOP` deliveries leaves a running child inside
///   a container the caller has been told is frozen, which is worse than an
///   honest refusal. Callers that want the best-effort behaviour anyway can
///   send `SIGSTOP` themselves over [`list_pids`](ContainedProcess::list_pids),
///   which is what [`ContainError::FreezeNotSupported`] documents.
/// - Dropping this handle does **not** terminate anything. Unlike a Windows Job
///   Object there is no `KILL_ON_JOB_CLOSE` to inherit the semantics from, and
///   silently killing a tree on drop would make every early return in a caller
///   a process-killing operation. Call [`kill`](ContainedProcess::kill) or
///   [`terminate`](Self::terminate) explicitly. Drop *does* reap an owned root,
///   so a dropped container leaves no zombie behind.
#[derive(Debug)]
pub struct ProcessTreeContainedProcess {
    id: ContainerId,
    /// The root, captured when the container was created.
    root: ProcessIdentity,
    /// Handle to the root when this container spawned or adopted it.
    ///
    /// Required for `waitpid`: a direct child that has been `SIGKILL`ed stays a
    /// zombie until its parent reaps it, and only the owner can do that.
    child: Mutex<Option<Child>>,
    /// Every process this container has ever observed and that was still alive
    /// at the last observation. See the type docs.
    members: Mutex<Vec<ProcessIdentity>>,
}

impl ProcessTreeContainedProcess {
    /// Take ownership of an already-spawned child and make it a container root.
    ///
    /// Use this rather than [`ProcessContainer::spawn`] whenever the command
    /// needs stdio redirection, a `pre_exec` hook, or a cleared environment —
    /// none of which survive the trait's `&Command` signature.
    ///
    /// # Errors
    ///
    /// [`ContainError::ContainerNotFound`] if the child has already exited and
    /// been reaped, leaving nothing to identify.
    pub fn adopt(child: Child) -> Result<Self, ContainError> {
        Self::adopt_with_serial(child, 0)
    }

    fn adopt_with_serial(child: Child, serial: u64) -> Result<Self, ContainError> {
        let pid = child.id();
        let root = Self::identify_root(pid)?;
        Ok(Self::assemble(root, Some(child), serial))
    }

    /// Track a process this container did not spawn.
    ///
    /// The tree is still discovered and terminated in full, but the root cannot
    /// be `waitpid`-reaped through this handle, because only its real parent
    /// may do that. If `pid` is a direct child of this process, prefer
    /// [`Self::adopt`] so the root does not linger as a zombie.
    ///
    /// # Errors
    ///
    /// [`ContainError::ContainerNotFound`] if `pid` does not name a live
    /// process, or names one that must never be signalled (PID 0, PID 1, or the
    /// caller itself).
    pub fn attach(pid: u32) -> Result<Self, ContainError> {
        let root = Self::identify_root(pid)?;
        Ok(Self::assemble(root, None, 0))
    }

    fn identify_root(pid: u32) -> Result<ProcessIdentity, ContainError> {
        if !is_signallable_pid(pid) {
            return Err(ContainError::not_found(format!(
                "pid {pid} is not a legal container root (0, 1 and the calling process are refused)"
            )));
        }
        let table = ProcessTable::capture();
        table
            .identify(pid, 0)
            .ok_or_else(|| ContainError::not_found(format!("pid {pid} is not running")))
    }

    fn assemble(root: ProcessIdentity, child: Option<Child>, serial: u64) -> Self {
        // The identity, not just the PID, goes into the container id: two
        // containers created either side of a PID reuse must not look alike in
        // a log. The serial disambiguates the remaining case of two containers
        // created for the same process.
        let id = ContainerId::new(format!(
            "macos-tree:{}@{}#{serial}",
            root.pid, root.start_time
        ));
        debug!(container = %id.as_str(), pid = root.pid, "Created macOS process-tree container");
        Self {
            id,
            members: Mutex::new(vec![root.clone()]),
            root,
            child: Mutex::new(child),
        }
    }

    /// The root process's identity as captured at container creation.
    #[must_use]
    pub fn root_pid(&self) -> u32 {
        self.root.pid
    }

    /// Lock a mutex, tolerating poisoning.
    ///
    /// A panic in another thread while it held one of these locks says nothing
    /// about the validity of the data: both are plain `Vec`/`Option` updates
    /// with no invariant that a mid-update panic could break. Refusing to
    /// terminate a process tree because an unrelated thread panicked would turn
    /// one failure into a leaked process tree, so the guard is recovered.
    fn lock<'a, T>(mutex: &'a Mutex<T>, what: &str) -> MutexGuard<'a, T> {
        mutex.lock().unwrap_or_else(|poisoned| {
            warn!(what, "recovering poisoned macOS container lock");
            poisoned.into_inner()
        })
    }

    /// Reap the owned root if it has exited.
    ///
    /// Without this a `SIGKILL`ed direct child stays a zombie for as long as
    /// this container lives, and `wait_empty` would be reporting "empty" while
    /// a PID is still held.
    fn reap_owned_child(&self) {
        let mut owned = Self::lock(&self.child, "child");
        let Some(child) = owned.as_mut() else {
            return;
        };
        match child.try_wait() {
            // Reaped: drop the handle so the PID is never waited on twice.
            Ok(Some(status)) => {
                trace!(pid = self.root.pid, ?status, "reaped macOS container root");
                *owned = None;
            }
            Ok(None) => {}
            Err(error) => {
                warn!(pid = self.root.pid, %error, "failed to reap macOS container root");
                *owned = None;
            }
        }
    }

    /// Re-walk the tree, refresh remembered membership, and return it.
    ///
    /// The returned vector is ordered deepest-first and contains only processes
    /// that were alive at the moment of the walk.
    fn observe(&self) -> Vec<ProcessIdentity> {
        self.reap_owned_child();

        let mut members = Self::lock(&self.members, "members");
        // Targeted, not a table scan: this is what a watchdog calls every
        // tick for every tree it guards (see `tree`'s "Cost" docs).
        let live = walk_descendants(&members);
        members.clear();
        members.extend(live.iter().cloned());
        live
    }

    /// [`Self::observe`], also handing back the table the walk was based on.
    ///
    /// Callers that signal immediately afterwards reuse it rather than paying
    /// for a second full scan of the process table on the kill path.
    fn observe_with_table(&self) -> (Vec<ProcessIdentity>, ProcessTable) {
        self.reap_owned_child();

        let mut members = Self::lock(&self.members, "members");
        let table = ProcessTable::capture();

        // Walking from every remembered member, not only from the root, is what
        // keeps a reparented helper (and anything it starts afterwards) inside
        // the container. Dead members are dropped by the walk itself, which
        // bounds the remembered set: a reparented process is still *alive*, so
        // it survives this filter; only genuinely exited ones are forgotten.
        let live = table.descendants_of_all(&members);
        members.clear();
        members.extend(live.iter().cloned());
        (live, table)
    }

    /// Membership as of the last [`Self::observe`], re-checked for liveness.
    ///
    /// Cheaper than `observe` because it skips the full tree walk; used by the
    /// polling loops, where discovering *new* descendants after a `SIGKILL`
    /// sweep is not the question being asked.
    fn survivors(&self) -> Vec<ProcessIdentity> {
        self.reap_owned_child();
        let members = Self::lock(&self.members, "members");
        let mut alive: Vec<ProcessIdentity> =
            members.iter().filter(|identity| is_current_now(identity)).cloned().collect();
        sort_deepest_first(&mut alive);
        alive
    }

    /// True when nothing this container knows about is still running.
    fn is_empty(&self) -> bool {
        self.survivors().is_empty() && Self::lock(&self.child, "child").is_none()
    }

    /// Send `signal` to every currently-known member, deepest-first.
    ///
    /// Re-observes first, so the signal reaches descendants created since the
    /// last call. Returns the identities that were alive when the sweep began.
    ///
    /// # Errors
    ///
    /// [`ContainError::PermissionDenied`] if any delivery was refused for lack
    /// of privilege. A member that had already exited is not an error.
    pub fn signal_all(&self, signal: Signal) -> Result<Vec<ProcessIdentity>, ContainError> {
        let (identities, mut table) = self.observe_with_table();
        let denied = signal_tree(&mut table, &identities, signal);
        if denied {
            return Err(ContainError::permission_denied(format!(
                "not permitted to send {signal:?} to every process under pid {}",
                self.root.pid
            )));
        }
        Ok(identities)
    }

    /// SIGTERM the tree, wait, then SIGKILL whatever survived, then reap.
    ///
    /// This is the escalation the spec prescribes for macOS hang termination
    /// (`specs/Agent-Anti-Halting.md`, "macOS: Process-Tree Snapshot
    /// Termination"). It is an inherent method rather than the trait's
    /// [`kill`](ContainedProcess::kill) because the trait documents `kill` as
    /// "sends SIGKILL", and a `kill` that quietly waited a second first would
    /// be a different operation wearing the same name.
    ///
    /// Returns the PIDs still alive after the escalation — empty on success.
    ///
    /// # Errors
    ///
    /// [`ContainError::PermissionDenied`] if a signal was refused for lack of
    /// privilege. Survivors are reported through the return value, not as an
    /// error, so a caller can decide whether a survivor is fatal.
    pub fn terminate(
        &self,
        graceful_timeout: Duration,
        force_timeout: Duration,
    ) -> Result<Vec<u32>, ContainError> {
        self.signal_all(Signal::SIGTERM)?;
        if !self.wait_until_empty(graceful_timeout) {
            // Re-walk rather than reusing the SIGTERM membership: a process
            // that forked during the grace window is a member too, and the
            // SIGKILL stage is the last chance to reach it.
            let (survivors, mut table) = self.observe_with_table();
            if signal_tree(&mut table, &survivors, Signal::SIGKILL) {
                return Err(ContainError::permission_denied(format!(
                    "not permitted to SIGKILL every survivor under pid {}",
                    self.root.pid
                )));
            }
            // The owned handle cannot suffer PID reuse while it stays unreaped,
            // so it is the safe last resort if the root escaped the tree walk.
            if let Some(child) = Self::lock(&self.child, "child").as_mut() {
                let _ = child.kill();
            }
            self.wait_until_empty(force_timeout);
        }
        Ok(self.observe().into_iter().map(|identity| identity.pid).collect())
    }

    /// Poll until the container is empty or `timeout` elapses.
    ///
    /// A `timeout` of [`Duration::ZERO`] performs exactly one check, which is
    /// what [`ContainedProcess::wait_empty`] documents.
    fn wait_until_empty(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.is_empty() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(POLL_INTERVAL.min(timeout));
        }
    }
}

impl ContainedProcess for ProcessTreeContainedProcess {
    fn id(&self) -> ContainerId {
        self.id.clone()
    }

    /// Every process currently known to be in the tree.
    ///
    /// Re-walks PPID links, so descendants created since the last call are
    /// included. An empty result means the tree has fully exited; it is not an
    /// error, because a tree container has no boundary object whose absence
    /// could be reported as [`ContainError::ContainerNotFound`].
    fn list_pids(&self) -> Result<Vec<u32>, ContainError> {
        Ok(self.observe().into_iter().map(|identity| identity.pid).collect())
    }

    /// Always [`ContainError::FreezeNotSupported`]. See the type docs for why
    /// this is a deliberate refusal rather than a missing feature.
    fn freeze(&self) -> Result<(), ContainError> {
        Err(ContainError::FreezeNotSupported)
    }

    /// Always [`ContainError::FreezeNotSupported`]; nothing can be frozen, so
    /// nothing can be thawed.
    fn thaw(&self) -> Result<(), ContainError> {
        Err(ContainError::FreezeNotSupported)
    }

    /// SIGKILL every process in the tree, deepest-first.
    ///
    /// Membership is re-walked immediately before the sweep, and each delivery
    /// re-checks that the PID still names the process it was captured from.
    /// Deepest-first matters: signalling a parent first would reparent its
    /// children to `launchd` and break the links the rest of the sweep needs.
    ///
    /// For the SIGTERM-then-SIGKILL escalation the spec prescribes, call
    /// [`terminate`](Self::terminate) instead.
    fn kill(&self) -> Result<(), ContainError> {
        self.signal_all(Signal::SIGKILL)?;
        // SIGKILL delivery is asynchronous, so this will usually find the root
        // still running; it is here so that a caller which never reaches
        // `wait_empty` still gets the reap attempt on a root that had already
        // exited before the sweep.
        self.reap_owned_child();
        Ok(())
    }

    fn wait_empty(&self, timeout: Duration) -> Result<bool, ContainError> {
        Ok(self.wait_until_empty(timeout))
    }
}

impl Drop for ProcessTreeContainedProcess {
    /// Reap the owned root if it has already exited. Does **not** terminate
    /// anything; see the type docs.
    fn drop(&mut self) {
        self.reap_owned_child();
    }
}
