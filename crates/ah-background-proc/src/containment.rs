// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-tree containment for a taken-over background process.
//!
//! Every process the [`BackgroundProcessManager`](crate::BackgroundProcessManager)
//! takes over holds one of these handles, **never a bare pid**
//! (`specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees" item 1). The
//! handle is rooted at the command's initial pid and terminates the entire
//! descendant tree — including a child that called `setsid()` and reparented
//! away from the root — using the platform's containment primitive:
//!
//! * **macOS**: [`ah_proc_contain::ProcessTreeContainedProcess`], the normative
//!   PPID-walk snapshot container (`specs/Agent-Anti-Halting.md` §
//!   "macOS: Process-Tree Snapshot Termination"). `setsid()` does not break a
//!   PPID link, so the walk reaches a reparented grandchild that `killpg`
//!   would miss.
//! * **Linux**: a cgroup v2 directory of the tree's own
//!   ([`ah_proc_contain::linux::AdoptedCgroup`]) **and** the identity-pinned
//!   [`ah_proc_contain::walk`] tree termination. The cgroup is created under
//!   the one the tree's root is in, so the limits the command was started
//!   under (an agent's `systemd-run --scope -p TasksMax=…`) still apply, and
//!   every process of the tree in that cgroup is moved into it, so
//!   everything they fork afterwards is born inside it and
//!   `cgroup.kill` ends all of them atomically; the walk terminates by
//!   `(pid, start_time)`-checked PPID walk, which already reaches `setsid()`
//!   grandchildren and needs nothing of the host. The cgroup tier is best
//!   effort — a host without cgroup v2, without delegation of the root's
//!   cgroup, or with a read-only `/sys/fs/cgroup` has only the walk —
//!   and the two cover each other's gaps where both exist.
//! * **Other platforms**: unsupported; [`TreeContainment::attach`] reports it
//!   rather than silently pretending to contain anything.
//!
//! The termination sequence is the spec's `SIGSTOP`-freeze → `SIGTERM` →
//! `SIGKILL`: the tree is frozen first so nothing forks past the membership
//! snapshot, then signalled to exit, then force-killed and reaped. A hung tree
//! rarely acts on `SIGTERM`; the escalation to `SIGKILL` (which a stopped
//! process cannot block) is what collects it, and survivors are reported rather
//! than hidden.

use std::time::Duration;

use thiserror::Error;

/// Default grace period between `SIGTERM` and `SIGKILL`, matching
/// [`ah_proc_contain`]'s own default.
pub const DEFAULT_GRACEFUL_TIMEOUT: Duration = Duration::from_secs(1);

/// Default time the escalation waits for the tree to drain after `SIGKILL`.
pub const DEFAULT_FORCE_TIMEOUT: Duration = Duration::from_secs(1);

/// Why a process tree could not be contained.
#[derive(Debug, Error)]
pub enum ContainmentError {
    /// `root_pid` could not be adopted as a container root (gone, PID 0/1, or
    /// the calling process).
    #[error("cannot contain the tree rooted at pid {pid}: {reason}")]
    Attach {
        /// The pid that could not be contained.
        pid: u32,
        /// Why, from the platform containment layer.
        reason: String,
    },
    /// This platform has no process-tree containment primitive wired in.
    #[error("process-tree containment is not supported on this platform")]
    Unsupported,
}

/// What the host says the process `pid` is now: its start, in the units the
/// containment's identity checks use (clock ticks since boot on Linux, far
/// finer than a second, so a process that reused a pid is told from the one
/// before it), and its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostProcess {
    /// When it started, in the containment's identity units.
    pub start: u64,
    /// Its parent's pid.
    pub parent: u32,
}

/// The process `pid` names now; `None` when no running process (or only a
/// zombie) has the pid.
#[must_use]
pub fn host_process(pid: u32) -> Option<HostProcess> {
    imp::host_process(pid)
}

/// How much of the platform's containment a handle takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier {
    /// The identity-pinned walk alone: the tree is observed and signalled
    /// where it stands ([`TreeContainment::attach`]).
    WalkOnly,
    /// The walk plus the platform's kernel-side container, which the tree is
    /// moved into ([`TreeContainment::contain`]).
    KernelContainer,
}

/// A containment handle over one taken-over process **tree**, rooted at the
/// command's initial pid.
///
/// Cloning is deliberately not provided: a tree has exactly one owner (the
/// [`BackgroundProcessManager`](crate::BackgroundProcessManager) entry), which
/// terminates and reaps it on cleanup, teardown or drop.
#[derive(Debug)]
pub struct TreeContainment {
    inner: imp::Inner,
}

impl TreeContainment {
    /// Adopt the process tree rooted at `root_pid` **and** move it into the
    /// platform's kernel-side container where there is one: the Linux cgroup
    /// v2 directory of [`Self::cgroup_dir`].
    ///
    /// This is what a takeover uses. It changes the tree — every process of
    /// it is migrated into a new cgroup — so exactly one handle per tree may
    /// be made this way, by its owner. Use [`Self::attach`] to look at a
    /// tree without taking it over.
    ///
    /// # Errors
    ///
    /// [`ContainmentError::Attach`] if the pid is not a live, legal container
    /// root; [`ContainmentError::Unsupported`] on a platform with no primitive.
    pub fn contain(root_pid: u32) -> Result<Self, ContainmentError> {
        imp::attach(root_pid, Tier::KernelContainer).map(|inner| Self { inner })
    }

    /// Adopt the process tree rooted at `root_pid` for observation and
    /// signalling, without moving it anywhere.
    ///
    /// The identity-pinned walk is all of it: nothing about the tree's
    /// placement in the system changes, so a second handle on a tree
    /// someone else owns is harmless and [`Self::cgroup_dir`] is `None`.
    ///
    /// # Errors
    ///
    /// As [`Self::contain`].
    pub fn attach(root_pid: u32) -> Result<Self, ContainmentError> {
        imp::attach(root_pid, Tier::WalkOnly).map(|inner| Self { inner })
    }

    /// [`Self::attach`], but only while `root_pid` still names the process
    /// that started at `start` ([`host_process`]): a pid recycled since
    /// `start` was read is refused, never adopted.
    ///
    /// The check and the pin are one read of the process's state
    /// (`/proc/<pid>/stat`), so nothing can replace the process between them.
    /// Linux only, as that single read is.
    ///
    /// # Errors
    ///
    /// As [`Self::attach`], and [`ContainmentError::Attach`] when the pid
    /// names another process now.
    #[cfg(target_os = "linux")]
    pub fn attach_expecting(root_pid: u32, start: u64) -> Result<Self, ContainmentError> {
        imp::attach_expecting(root_pid, start).map(|inner| Self { inner })
    }

    /// [`Self::contain`], but only while `root_pid` still names the process
    /// that started at `start` ([`host_process`]): a pid recycled since that
    /// start was read is refused before anything of the tree is frozen,
    /// moved or adopted. A takeover holds its command this way, by the start
    /// its transport pinned while the command was still its keeper's child.
    ///
    /// On Linux the check and the pin are one read of the process's state
    /// (`/proc/<pid>/stat`), so nothing can replace the process between
    /// them. On macOS the attach pins the root by a read of its own, so the
    /// start is checked before and after it.
    ///
    /// # Errors
    ///
    /// As [`Self::contain`], and [`ContainmentError::Attach`] when the pid
    /// names another process now.
    pub fn contain_expecting(root_pid: u32, start: u64) -> Result<Self, ContainmentError> {
        imp::contain_expecting(root_pid, start).map(|inner| Self { inner })
    }

    /// The pid the tree was rooted at.
    #[must_use]
    pub fn root_pid(&self) -> u32 {
        self.inner.root_pid()
    }

    /// The pids currently alive in the tree (re-observed each call), the root
    /// first. May be empty once the tree has exited.
    ///
    /// The watchdog calls this for every taken-over tree on every sampling
    /// tick, so it observes the tree from its known members down and costs
    /// the size of the tree, never a listing of the host's process table
    /// (`specs/Agent-Anti-Halting.md` § "Membership refresh cost").
    #[must_use]
    pub fn members(&self) -> Vec<u32> {
        self.inner.members()
    }

    /// Freeze the tree (`SIGSTOP`) so nothing forks past a membership snapshot.
    /// Used for consistent diagnostic capture and as the first step of
    /// [`Self::terminate`].
    pub fn freeze(&self) {
        self.inner.freeze();
    }

    /// Terminate the whole tree with the spec's `SIGSTOP`-freeze → `SIGTERM` →
    /// (`graceful`) → `SIGKILL` → (`force`) → reap sequence.
    ///
    /// Returns the pids still alive after the escalation — empty on success.
    pub fn terminate(&self, graceful: Duration, force: Duration) -> Vec<u32> {
        self.inner.terminate(graceful, force)
    }

    /// The kernel-side container directory this handle created, if its tier
    /// has one: the Linux cgroup v2 directory every member of the tree is
    /// trapped in, whatever it forks into.
    ///
    /// This is what a crash-recovery lease records
    /// ([`LeaseJournal::track_cgroup`](crate::LeaseJournal::track_cgroup)), so
    /// that an `ah` started after the owner was `SIGKILL`ed can `cgroup.kill`
    /// the whole cgroup instead of chasing pids. On Linux this is the
    /// directory the tree was adopted into, or `None` where the host allows
    /// no such directory (no cgroup v2, no delegation, a read-only
    /// `/sys/fs/cgroup`); macOS has no cgroups, so it is always `None`
    /// there.
    #[must_use]
    pub fn cgroup_dir(&self) -> Option<std::path::PathBuf> {
        #[cfg(all(test, not(target_os = "linux")))]
        if let Some(injected) = test_cgroup_dir() {
            return Some(injected);
        }
        self.inner.cgroup_dir()
    }

    /// Give the tree back: undo whatever [`Self::contain`] did to it and
    /// terminate **nothing**.
    ///
    /// The one caller is an owner that reserved a tree and then did not take
    /// it over after all
    /// ([`PreparedTakeover::release`](crate::PreparedTakeover::release)): the
    /// command is still the agent's, so it must not be killed — and it must
    /// not be left in a cgroup Agent Harbor created, owns and then walks away
    /// from either, because nothing would ever remove that directory and no
    /// lease names it for the crash sweep to find. On Linux the tree is moved
    /// back into the cgroup it came from and the directory removed; every
    /// other tier has nothing to undo.
    pub fn release(self) {
        self.inner.release();
    }
}

/// A containment tier that reports a kernel-side container directory, for
/// the tests of everything downstream of [`TreeContainment::cgroup_dir`].
///
/// macOS has no cgroups, so without this seam every assertion there about
/// what the lease records a cgroup directory *as* would compare an empty
/// list with an empty list, and deleting the wiring that records it would
/// pass. Linux has no such problem — its tier creates a real cgroup, and the
/// tests there assert against that — so the seam does not exist on Linux at
/// all and cannot stand in for the real tier's answer. The value is
/// thread-local, so a test that sets it cannot affect another running beside
/// it, and it is set only for the span of a takeover.
#[cfg(all(test, not(target_os = "linux")))]
mod test_tier {
    use std::cell::RefCell;
    use std::path::PathBuf;

    thread_local! {
        static INJECTED: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// The directory the next [`super::TreeContainment::cgroup_dir`] on this
    /// thread reports.
    pub(super) fn get() -> Option<PathBuf> {
        INJECTED.with(|cell| cell.borrow().clone())
    }

    /// Make every containment handle on this thread report `dir` until the
    /// returned guard is dropped.
    #[must_use]
    pub(crate) fn pretend_cgroup_dir(dir: PathBuf) -> Guard {
        INJECTED.with(|cell| *cell.borrow_mut() = Some(dir));
        Guard
    }

    /// Restores the real tier's answer when dropped, so one test's injected
    /// directory can never leak into the next test on the same thread.
    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            INJECTED.with(|cell| *cell.borrow_mut() = None);
        }
    }
}

#[cfg(all(test, not(target_os = "linux")))]
use test_tier::get as test_cgroup_dir;
#[cfg(all(test, not(target_os = "linux")))]
pub(crate) use test_tier::pretend_cgroup_dir;

#[cfg(target_os = "macos")]
mod imp {
    use super::ContainmentError;
    use ah_proc_contain::ProcessTreeContainedProcess;
    use ah_proc_contain::traits::ContainedProcess;
    use nix::sys::signal::Signal;
    use std::time::Duration;

    #[derive(Debug)]
    pub(super) struct Inner(ProcessTreeContainedProcess);

    pub(super) fn host_process(pid: u32) -> Option<super::HostProcess> {
        let signed = i32::try_from(pid).ok()?;
        match ah_proc_contain::walk::probe(signed) {
            ah_proc_contain::walk::Probe::Live(stat) if !stat.zombie => Some(super::HostProcess {
                start: stat.start,
                parent: u32::try_from(stat.ppid).ok()?,
            }),
            _ => None,
        }
    }

    /// macOS has no kernel-side container, so both tiers are the PPID-walk
    /// snapshot and the tier makes no difference here.
    pub(super) fn attach(pid: u32, _tier: super::Tier) -> Result<Inner, ContainmentError> {
        ProcessTreeContainedProcess::attach(pid).map(Inner).map_err(|error| {
            ContainmentError::Attach {
                pid,
                reason: error.to_string(),
            }
        })
    }

    /// The walk pins the root by a read of its own, so the start is checked
    /// on both sides of the attach: a process that replaced the root before
    /// the attach still holds the pid after it, or a later one does, and
    /// either has another start. On macOS an attach only observes (nothing is
    /// moved or signalled), so a handle refused here is simply dropped.
    pub(super) fn contain_expecting(pid: u32, start: u64) -> Result<Inner, ContainmentError> {
        let is_expected = || host_process(pid).map(|process| process.start) == Some(start);
        let another = || ContainmentError::Attach {
            pid,
            reason: "the pid names another process than the one expected".to_string(),
        };
        if !is_expected() {
            return Err(another());
        }
        let inner = attach(pid, super::Tier::KernelContainer)?;
        if !is_expected() {
            return Err(another());
        }
        Ok(inner)
    }

    impl Inner {
        pub(super) fn root_pid(&self) -> u32 {
            self.0.root_pid()
        }

        pub(super) fn members(&self) -> Vec<u32> {
            self.0.list_pids().unwrap_or_default()
        }

        pub(super) fn freeze(&self) {
            // A stopped process cannot fork past the next tree walk.
            let _ = self.0.signal_all(Signal::SIGSTOP);
        }

        /// macOS has no cgroups: the container is the PPID-walk snapshot.
        pub(super) fn cgroup_dir(&self) -> Option<std::path::PathBuf> {
            None
        }

        /// Nothing to undo: the macOS tier only observes and signals, so a
        /// reservation that is released leaves the tree exactly as it found
        /// it.
        pub(super) fn release(&self) {}

        pub(super) fn terminate(&self, graceful: Duration, force: Duration) -> Vec<u32> {
            // Freeze first so a stuck tree cannot spawn a child that the
            // SIGTERM/SIGKILL snapshot then misses, then run the normative
            // macOS SIGTERM → poll → SIGKILL → poll → reap escalation. On a
            // frozen stuck tree SIGTERM stays pending and SIGKILL (which a
            // stopped process cannot block) is what collects it.
            self.freeze();
            self.0
                .terminate(graceful, force)
                .unwrap_or_else(|_| self.0.list_pids().unwrap_or_default())
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::ContainmentError;
    use ah_proc_contain::linux::AdoptedCgroup;

    /// The name every takeover's cgroup starts with.
    const TAKEOVER_CGROUP_PREFIX: &str = "ah-takeover-";
    use ah_proc_contain::walk::{self, Guard, Walker};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// The reason a pid that names another process than the expected one is
    /// refused ([`attach_expecting`]).
    const ANOTHER_PROCESS: &str = "the pid names another process than the one expected";

    /// Linux contains the tree in **two** tiers, both rooted at the
    /// taken-over pid:
    ///
    /// * a cgroup v2 directory of its own, created under this process's own
    ///   cgroup and holding every process of the tree
    ///   ([`AdoptedCgroup`]). Everything those processes fork from then on is
    ///   born inside it — `setsid()` and a double fork included — and
    ///   `cgroup.kill` ends all of them atomically, so nothing can fork out
    ///   from under the kill. This is also the directory a crash-recovery
    ///   lease records, which is what lets an `ah` started after the owner
    ///   was `SIGKILL`ed reap the session with one write instead of chasing
    ///   pids;
    /// * the identity-pinned PPID walk, which needs nothing of the host and
    ///   already reaches `setsid()` grandchildren because it follows parent
    ///   links and re-checks `(pid, start_time)` before every signal.
    ///
    /// The cgroup tier is best effort: a host with no cgroup v2, no
    /// delegation of the root's cgroup, or a read-only
    /// `/sys/fs/cgroup` has none, and the walk alone contains the tree there
    /// exactly as it did before. Where both exist the walk still runs — the
    /// cgroup cannot hold a descendant that was already gone from the walk's
    /// view when the tree was adopted, and the walk cannot reach one that
    /// reparented away, so each covers the other's gap.
    ///
    /// The guard signals the tree **below** its anchor, so the root itself —
    /// the taken-over command — is signalled here, by the same identity
    /// check: only while its pid still names the process that was adopted.
    pub(super) struct Inner {
        root_pid: u32,
        root_start: u64,
        /// The kernel-side container, where the host allows one.
        cgroup: Option<AdoptedCgroup>,
        state: Mutex<State>,
    }

    // `Guard` and `Walker` are not `Debug`, so print only the root pid.
    impl std::fmt::Debug for Inner {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("TreeContainment")
                .field("root_pid", &self.root_pid)
                .finish_non_exhaustive()
        }
    }

    struct State {
        guard: Box<Guard>,
        walker: Walker,
    }

    pub(super) fn host_process(pid: u32) -> Option<super::HostProcess> {
        let signed = i32::try_from(pid).ok()?;
        match walk::probe(signed) {
            walk::Probe::Live(stat) if !stat.zombie => Some(super::HostProcess {
                start: stat.start,
                parent: u32::try_from(stat.ppid).ok()?,
            }),
            _ => None,
        }
    }

    pub(super) fn attach(pid: u32, tier: super::Tier) -> Result<Inner, ContainmentError> {
        attach_pinned(pid, tier, None)
    }

    /// Hold the tree where it stands, only while `pid` names the process that
    /// started at `start`.
    pub(super) fn attach_expecting(pid: u32, start: u64) -> Result<Inner, ContainmentError> {
        attach_pinned(pid, super::Tier::WalkOnly, Some(start))
    }

    /// Contain the tree in its own cgroup, only while `pid` names the
    /// process that started at `start`.
    pub(super) fn contain_expecting(pid: u32, start: u64) -> Result<Inner, ContainmentError> {
        attach_pinned(pid, super::Tier::KernelContainer, Some(start))
    }

    fn attach_pinned(
        pid: u32,
        tier: super::Tier,
        expected_start: Option<u64>,
    ) -> Result<Inner, ContainmentError> {
        let signed = i32::try_from(pid).map_err(|_| ContainmentError::Attach {
            pid,
            reason: "pid out of range".to_string(),
        })?;
        // SAFETY: plain syscall.
        if signed == unsafe { libc::getpid() } {
            return Err(ContainmentError::Attach {
                pid,
                reason: "the calling process is not a container root".to_string(),
            });
        }
        // A zombie has exited: there is nothing left to own, as on macOS.
        let start = match walk::probe(signed) {
            walk::Probe::Live(stat) if !stat.zombie => stat.start,
            _ => {
                return Err(ContainmentError::Attach {
                    pid,
                    reason: "process is not running".to_string(),
                });
            }
        };
        // The same read that pins the root: nothing can replace the process
        // between this check and the pin.
        if expected_start.is_some_and(|expected| expected != start) {
            return Err(ContainmentError::Attach {
                pid,
                reason: ANOTHER_PROCESS.to_string(),
            });
        }
        let guard = Guard::new(signed, start).ok_or_else(|| ContainmentError::Attach {
            pid,
            reason: "pid is not a legal container root".to_string(),
        })?;
        let mut state = State {
            guard,
            walker: Walker::with_capacity(64),
        };
        let cgroup = match tier {
            super::Tier::KernelContainer => adopt_into_cgroup(pid, &mut state),
            super::Tier::WalkOnly => None,
        };
        Ok(Inner {
            root_pid: pid,
            root_start: start,
            cgroup,
            state: Mutex::new(state),
        })
    }

    /// Move the tree rooted at `root` into a cgroup v2 directory of its own,
    /// nested under the cgroup the root is in, where the host allows it
    /// ([`AdoptedCgroup::adopt`]: a process in another cgroup stays there).
    ///
    /// Failure is not an error: it is the ordinary state of a host with no
    /// cgroup v2 (a container with the hierarchy hidden), no delegation of
    /// the root's cgroup, or a `/sys/fs/cgroup` this user may not write.
    /// The caller is contained by the PPID walk either way, so this records
    /// what happened and returns `None`.
    ///
    /// A root already inside another takeover's cgroup (the tree of a
    /// command taken over earlier) gets none either: that cgroup's limits
    /// and its `cgroup.kill` already cover it, and a directory nested in it
    /// would keep the earlier takeover from removing its own.
    fn adopt_into_cgroup(root: u32, state: &mut State) -> Option<AdoptedCgroup> {
        let inside_a_takeover =
            ah_proc_contain::linux::process_cgroup_dir(root).is_some_and(|dir| {
                dir.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(TAKEOVER_CGROUP_PREFIX))
            });
        if inside_a_takeover {
            tracing::debug!(
                component = "ah-background-proc",
                operation = "take_over",
                root,
                "the taken-over tree is inside an earlier takeover's cgroup; it gets no cgroup \
                 of its own and is contained by that cgroup and the identity-pinned PPID walk"
            );
            return None;
        }
        // Unique per adoption, not merely per (owner, root): a pid is a
        // reused number on both counts — this `ah`'s own and the tree's —
        // so a name built from the two alone can collide with a cgroup a
        // crashed run left behind, or with a second live tree. `adopt`
        // refuses an occupied directory rather than adopting strangers, so
        // a collision would cost this tree its cgroup tier; the stamp means
        // there is nothing to collide with in the first place.
        let name = format!(
            "{TAKEOVER_CGROUP_PREFIX}{}-{root}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos())
        );
        let mut tree = || {
            state.walker.remember(&mut state.guard);
            state
                .guard
                .survivors()
                .into_iter()
                .filter_map(|pid| u32::try_from(pid).ok())
                .collect()
        };
        match AdoptedCgroup::adopt(root, &name, &mut tree) {
            Ok((cgroup, refused)) => {
                if !refused.is_empty() {
                    tracing::debug!(
                        component = "ah-background-proc",
                        operation = "take_over",
                        root,
                        cgroup = %cgroup.path().display(),
                        ?refused,
                        "some members of the taken-over tree could not be moved into its \
                         cgroup; the identity-pinned walk is what reaches those"
                    );
                }
                Some(cgroup)
            }
            Err(error) => {
                tracing::debug!(
                    component = "ah-background-proc",
                    operation = "take_over",
                    root,
                    "no cgroup v2 containment for the taken-over tree ({error}); it is \
                     contained by the identity-pinned PPID walk alone"
                );
                None
            }
        }
    }

    impl Inner {
        fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
            let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            f(&mut state)
        }

        pub(super) fn root_pid(&self) -> u32 {
            self.root_pid
        }

        /// The adopted root's pid while it still names that process and has
        /// not exited: gone, a zombie or a recycled pid is not it.
        fn live_root(&self) -> Option<i32> {
            let pid = i32::try_from(self.root_pid).ok()?;
            match walk::probe(pid) {
                walk::Probe::Live(stat) if !stat.zombie && stat.start == self.root_start => {
                    Some(pid)
                }
                _ => None,
            }
        }

        /// The processes in the adopted cgroup that are still **running**.
        ///
        /// `cgroup_exit()` takes an ordinary exiting task off its cgroup's
        /// list before it becomes a zombie, so a pure zombie is not listed
        /// in `cgroup.procs` (measured on 6.18). A **dying group leader
        /// whose threads are still alive** is, though — that is what
        /// `css_task_iter` was changed to include in kernel commit
        /// c03cd7738a83 ("cgroup: Include dying leaders with live threads in
        /// PROCS iterations",
        /// <https://git.kernel.org/torvalds/c/c03cd7738a83>) — and it is
        /// also what the taken-over tree's root looks like for the moment
        /// between its own exit and its last thread's. Counting one as a
        /// survivor would mean a tree that is on its way out is reported as
        /// alive and its cgroup never removed, so the liveness question is
        /// put to `/proc` rather than to the cgroup.
        fn live_cgroup_pids(&self) -> Vec<u32> {
            let Some(cgroup) = self.cgroup.as_ref() else {
                return Vec::new();
            };
            cgroup
                .pids()
                .into_iter()
                .filter(|pid| {
                    i32::try_from(*pid).is_ok_and(
                        |pid| matches!(walk::probe(pid), walk::Probe::Live(stat) if !stat.zombie),
                    )
                })
                .collect()
        }

        /// Signal the root, identity-checked immediately before the signal.
        fn signal_root(&self, signal: libc::c_int) {
            if let Some(pid) = self.live_root() {
                // SAFETY: a pid > 1 that is not this process (attach refused
                // both), checked to name the adopted process just before.
                unsafe {
                    libc::kill(pid, signal);
                }
            }
        }

        pub(super) fn members(&self) -> Vec<u32> {
            self.with_state(|state| {
                // An observation, made on every watchdog tick for as long as
                // the tree is taken over: it must cost the size of the tree,
                // not a listing of the host's process table
                // (`specs/Agent-Anti-Halting.md` § "Membership refresh
                // cost"). The paths that signal keep the table walk.
                if state.walker.remember_tree(&mut state.guard).is_none() {
                    // A kernel without `/proc/<pid>/task/<tid>/children`.
                    state.walker.remember(&mut state.guard);
                }
                // The guard is armed *at* the root and deliberately refuses
                // to admit its own anchor (`walk::Refusal::Anchor`), so
                // `survivors()` is the tree **below** the root. The tree is
                // the root and everything below it — what the macOS tier's
                // `list_pids()` reports — so the live root leads the list
                // here too. Without it a caller asking "what is in this
                // tree" is told one process less than there is on Linux and
                // one less than the same call answers on macOS.
                let mut members: Vec<u32> = self
                    .live_root()
                    .into_iter()
                    // The guard remembers every member it ever proved; only
                    // the ones not proven exited (identity-checked) are the
                    // tree now.
                    .chain(state.guard.survivors())
                    .filter_map(|pid| u32::try_from(pid).ok())
                    .collect();
                // Whatever the cgroup holds is in the tree by construction,
                // including a process forked after the adoption and one that
                // reparented out of the walk's reach.
                for pid in self.live_cgroup_pids() {
                    if !members.contains(&pid) {
                        members.push(pid);
                    }
                }
                members
            })
        }

        pub(super) fn freeze(&self) {
            self.with_state(|state| {
                self.signal_root(libc::SIGSTOP);
                state.walker.remember(&mut state.guard);
                let _ = state.guard.signal_members(libc::SIGSTOP);
            });
        }

        /// The cgroup v2 directory this tree was adopted into, where the
        /// host allowed one to be created. `None` means the tree is
        /// contained by the identity-pinned PPID walk alone.
        pub(super) fn cgroup_dir(&self) -> Option<std::path::PathBuf> {
            self.cgroup.as_ref().map(|cgroup| cgroup.path().to_path_buf())
        }

        /// Move the tree back out of its cgroup and remove the directory,
        /// killing nothing. The walk tier has nothing to undo — it never
        /// moved anything — so this is the whole of it.
        pub(super) fn release(&self) {
            if let Some(cgroup) = self.cgroup.as_ref() {
                if !cgroup.release() {
                    tracing::debug!(
                        component = "ah-background-proc",
                        operation = "take_over",
                        root = self.root_pid,
                        cgroup = %cgroup.path().display(),
                        "a reserved tree's cgroup could not be released; it is kept rather \
                         than orphaned"
                    );
                }
            }
        }

        pub(super) fn terminate(&self, graceful: Duration, force: Duration) -> Vec<u32> {
            self.with_state(|state| {
                // Root first, so it forks nothing past the walk; a stopped
                // process keeps a SIGTERM pending, so the root (unlike a
                // member, which `kill_tree` collects) is continued to act on
                // it, and is SIGKILLed with the tree if it does not.
                self.signal_root(libc::SIGSTOP);
                state.walker.remember(&mut state.guard);
                let _ = state.guard.signal_members(libc::SIGSTOP);
                let _ = state.guard.signal_members(libc::SIGTERM);
                self.signal_root(libc::SIGTERM);
                self.signal_root(libc::SIGCONT);
                sleep_until(graceful, || {
                    state.walker.remember(&mut state.guard);
                    state.guard.survivors().is_empty() && self.live_root().is_none()
                });
                state.walker.kill_tree(&mut state.guard);
                // `kill_tree` re-lists the process table and marks what still
                // descends from the root. A member whose parent exited during
                // the grace period — the `setsid()` grandchild orphaned when
                // its parent took the `SIGTERM`, reparented to pid 1 — no
                // longer does, so the walk cannot mark it and it was left
                // frozen by the `SIGSTOP` above and reported as a survivor:
                // exactly the process containment exists for. The remembered
                // set still reaches it, by the `(pid, start_time)` the guard
                // proved while it was still attached, identity-checked again
                // immediately before this signal.
                let _ = state.guard.signal_members(libc::SIGKILL);
                self.signal_root(libc::SIGKILL);
                // The kernel-side kill goes last, after every pid-addressed
                // one: it is the atomic backstop for whatever the two
                // pid-addressed paths could not name — a descendant forked
                // since the walk's last listing, one that reparented out of
                // the tree — and it cannot be raced, because a process
                // forked during it is born inside the cgroup and killed too.
                if let Some(cgroup) = self.cgroup.as_ref() {
                    cgroup.kill();
                }
                sleep_until(force, || {
                    state.walker.remember(&mut state.guard);
                    state.guard.survivors().is_empty()
                        && self.live_root().is_none()
                        && self.live_cgroup_pids().is_empty()
                });
                let mut survivors: Vec<u32> = self
                    .live_root()
                    .into_iter()
                    .chain(state.guard.survivors())
                    .filter_map(|pid| u32::try_from(pid).ok())
                    .collect();
                for pid in self.live_cgroup_pids() {
                    if !survivors.contains(&pid) {
                        survivors.push(pid);
                    }
                }
                // An emptied cgroup is litter: remove it now rather than
                // leaving it for the next crash-recovery sweep. One that
                // still holds a live process refuses `rmdir`, which is the
                // right outcome — it is still containing something.
                if survivors.is_empty() {
                    if let Some(cgroup) = self.cgroup.as_ref() {
                        cgroup.remove();
                    }
                }
                survivors
            })
        }
    }

    fn sleep_until(budget: Duration, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + budget;
        while Instant::now() < deadline {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    use super::ContainmentError;
    use std::time::Duration;

    #[derive(Debug)]
    pub(super) struct Inner;

    pub(super) fn host_process(_pid: u32) -> Option<super::HostProcess> {
        None
    }

    pub(super) fn attach(_pid: u32, _tier: super::Tier) -> Result<Inner, ContainmentError> {
        Err(ContainmentError::Unsupported)
    }

    pub(super) fn contain_expecting(_pid: u32, _start: u64) -> Result<Inner, ContainmentError> {
        Err(ContainmentError::Unsupported)
    }

    impl Inner {
        pub(super) fn root_pid(&self) -> u32 {
            0
        }
        pub(super) fn members(&self) -> Vec<u32> {
            Vec::new()
        }
        pub(super) fn freeze(&self) {}
        pub(super) fn cgroup_dir(&self) -> Option<std::path::PathBuf> {
            None
        }
        pub(super) fn release(&self) {}
        pub(super) fn terminate(&self, _graceful: Duration, _force: Duration) -> Vec<u32> {
            Vec::new()
        }
    }
}
