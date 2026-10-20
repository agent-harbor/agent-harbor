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
//! * **Linux**: the identity-pinned [`ah_proc_contain::walk`] tree termination
//!   (cgroup v2 containment is Agent Notification Channel M13; this path
//!   terminates by `(pid, start_time)`-checked PPID walk, which already reaches
//!   `setsid()` grandchildren).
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
    /// Adopt the process tree rooted at `root_pid`.
    ///
    /// # Errors
    ///
    /// [`ContainmentError::Attach`] if the pid is not a live, legal container
    /// root; [`ContainmentError::Unsupported`] on a platform with no primitive.
    pub fn attach(root_pid: u32) -> Result<Self, ContainmentError> {
        imp::attach(root_pid).map(|inner| Self { inner })
    }

    /// The pid the tree was rooted at.
    #[must_use]
    pub fn root_pid(&self) -> u32 {
        self.inner.root_pid()
    }

    /// The pids currently alive in the tree (re-walked each call). May be
    /// empty once the tree has exited.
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
    /// the whole cgroup instead of chasing pids. **No tier in this build
    /// returns one**: macOS has no cgroups and the Linux tier here is the
    /// identity-pinned PPID walk, with the cgroup v2 tier left to Agent
    /// Notification Channel M13. The lease side is wired and tested, so M13
    /// fills this in and the recording follows.
    #[must_use]
    pub fn cgroup_dir(&self) -> Option<std::path::PathBuf> {
        #[cfg(test)]
        if let Some(injected) = test_cgroup_dir() {
            return Some(injected);
        }
        self.inner.cgroup_dir()
    }
}

/// A containment tier that reports a kernel-side container directory, for
/// the tests of everything downstream of [`TreeContainment::cgroup_dir`].
///
/// No tier in this build creates one — macOS has no cgroups and the Linux
/// tier here is the identity-pinned PPID walk — so without this seam every
/// assertion about what the lease records a cgroup directory *as* would
/// compare an empty list with an empty list, and deleting the wiring that
/// records it would pass. The value is thread-local, so a test that sets it
/// cannot affect another running beside it, and it is set only for the span
/// of a takeover.
#[cfg(test)]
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

#[cfg(test)]
use test_tier::get as test_cgroup_dir;
#[cfg(test)]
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

    pub(super) fn attach(pid: u32) -> Result<Inner, ContainmentError> {
        ProcessTreeContainedProcess::attach(pid).map(Inner).map_err(|error| {
            ContainmentError::Attach {
                pid,
                reason: error.to_string(),
            }
        })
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
    use ah_proc_contain::walk::{self, Guard, Walker};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Linux adopts the tree through the identity-pinned PPID walk. cgroup v2
    /// containment is Agent Notification Channel M13; this path already reaches
    /// `setsid()` grandchildren because the walk follows parent links and
    /// re-checks `(pid, start_time)` before every signal.
    ///
    /// The guard signals the tree **below** its anchor, so the root itself —
    /// the taken-over command — is signalled here, by the same identity
    /// check: only while its pid still names the process that was adopted.
    pub(super) struct Inner {
        root_pid: u32,
        root_start: u64,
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

    pub(super) fn attach(pid: u32) -> Result<Inner, ContainmentError> {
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
        let guard = Guard::new(signed, start).ok_or_else(|| ContainmentError::Attach {
            pid,
            reason: "pid is not a legal container root".to_string(),
        })?;
        Ok(Inner {
            root_pid: pid,
            root_start: start,
            state: Mutex::new(State {
                guard,
                walker: Walker::with_capacity(64),
            }),
        })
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
                state.walker.remember(&mut state.guard);
                // The guard remembers every member it ever proved below the
                // root; only the ones not proven exited (identity-checked) are
                // the tree now. The root is a member while it still names the
                // adopted process, as on macOS and as `terminate` reports it.
                self.live_root()
                    .into_iter()
                    .chain(state.guard.survivors())
                    .filter_map(|pid| u32::try_from(pid).ok())
                    .collect()
            })
        }

        pub(super) fn freeze(&self) {
            self.with_state(|state| {
                self.signal_root(libc::SIGSTOP);
                state.walker.remember(&mut state.guard);
                let _ = state.guard.signal_members(libc::SIGSTOP);
            });
        }

        /// The cgroup v2 tier that would create one is Agent Notification
        /// Channel M13; this tier contains the tree by identity-pinned PPID
        /// walk and creates no directory.
        pub(super) fn cgroup_dir(&self) -> Option<std::path::PathBuf> {
            None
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
                // `kill_tree` reaches what still descends from the root. A
                // member whose parent exited during the grace period (a
                // `setsid()` grandchild orphaned when its parent took the
                // SIGTERM) no longer does, and was left stopped by the freeze;
                // it is still a remembered member, identity-checked here.
                let _ = state.guard.signal_members(libc::SIGKILL);
                self.signal_root(libc::SIGKILL);
                sleep_until(force, || {
                    state.walker.remember(&mut state.guard);
                    state.guard.survivors().is_empty() && self.live_root().is_none()
                });
                self.live_root()
                    .into_iter()
                    .chain(state.guard.survivors())
                    .filter_map(|pid| u32::try_from(pid).ok())
                    .collect()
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

    pub(super) fn attach(_pid: u32) -> Result<Inner, ContainmentError> {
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
        pub(super) fn terminate(&self, _graceful: Duration, _force: Duration) -> Vec<u32> {
            Vec::new()
        }
    }
}
