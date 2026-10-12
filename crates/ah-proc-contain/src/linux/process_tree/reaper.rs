// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reaping the orphans a child subreaper adopts, while its session runs.
//!
//! A subreaper is the parent of every orphan below it, and an exited process
//! stays a zombie until its parent reaps it. A launcher that only waits for
//! its own command would collect every `git gc --auto`, `nohup … &` and
//! double-forked helper the session left behind, for hours, each holding a
//! PID and counting against `RLIMIT_NPROC` and the cgroup's `pids.max` —
//! which `init` would have spared them.
//!
//! An [`OrphanReaper`] reaps them, without taking anything else's child:
//!
//! - a child is a candidate only if the caller's selection takes it while it
//!   is **alive** (an exited one can no longer say which mount namespace it
//!   was in), and it is pinned with a pidfd then;
//! - nothing is reaped until the caller has named, with
//!   [`OrphanReaper::own_child`], the child it waits for itself; that one,
//!   and any other it names, is never reaped;
//! - a candidate is reaped through its pidfd (`waitid(P_PIDFD)`, Linux 5.4),
//!   so it is exactly the process that was selected.
//!
//! An orphan that exits before a pass has seen it alive is not reaped (it
//! cannot be told apart from a child the launcher forked itself); it is
//! `init`'s once the launcher exits. A pass every [`REAP_INTERVAL`] keeps
//! that to orphans that lived less than one interval.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::Descendant;
use super::proc_table::{self, Entry};
use crate::linux::pidfd::{PidFd, PidFdError};

/// How often a reaper looks for exited orphans.
pub const REAP_INTERVAL: Duration = Duration::from_secs(1);

/// At most this many living orphans are pinned (one pidfd each); more are
/// left to `init`, so the reaper can never exhaust the file descriptors.
const MAX_PINNED: usize = 512;

/// Selection of the orphans to reap; see [`OrphanReaper::start`].
type Select = Box<dyn Fn(&Descendant) -> bool + Send>;

#[derive(Default)]
struct Shared {
    stop: Mutex<bool>,
    wake: Condvar,
    /// Children the caller waits for itself.
    own: Mutex<HashSet<i32>>,
    reaped: AtomicUsize,
}

/// Reaps, on a thread of its own, the orphans this process adopted as a child
/// subreaper (see the [module](self) documentation). Stops when dropped.
pub struct OrphanReaper {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl OrphanReaper {
    /// Start reaping the children of this process that `select` takes while
    /// they are alive, every `interval`.
    pub fn start(
        select: impl Fn(&Descendant) -> bool + Send + 'static,
        interval: Duration,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        let select: Select = Box::new(select);
        let thread = std::thread::Builder::new()
            .name("orphan-reaper".to_string())
            .spawn(move || run(&worker, &select, interval))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// `pid` is a child this process waits for itself: it is never reaped
    /// here. Reaping starts with the first call.
    pub fn own_child(&self, pid: u32) {
        self.shared
            .own
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pid as i32);
    }

    /// How many orphans have been reaped so far.
    pub fn reaped(&self) -> usize {
        self.shared.reaped.load(Ordering::SeqCst)
    }

    /// Stop reaping; how many orphans were reaped in all.
    pub fn stop(mut self) -> usize {
        self.shutdown();
        self.reaped()
    }

    fn shutdown(&mut self) {
        *self.shared.stop.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for OrphanReaper {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run(shared: &Shared, select: &Select, interval: Duration) {
    let mut pinned: HashMap<i32, PidFd> = HashMap::new();
    let mut warned_full = false;
    loop {
        pass(shared, select, &mut pinned, &mut warned_full);
        let stop = shared.stop.lock().unwrap_or_else(PoisonError::into_inner);
        let (stop, _) = shared
            .wake
            .wait_timeout_while(stop, interval, |stop| !*stop)
            .unwrap_or_else(PoisonError::into_inner);
        if *stop {
            return;
        }
    }
}

fn pass(
    shared: &Shared,
    select: &Select,
    pinned: &mut HashMap<i32, PidFd>,
    warned_full: &mut bool,
) {
    let me = std::process::id() as i32;
    for child in proc_table::process_table().into_iter().filter(|entry| entry.parent == me) {
        if pinned.contains_key(&child.pid) || child.exited() {
            continue;
        }
        if pinned.len() >= MAX_PINNED {
            if !*warned_full {
                *warned_full = true;
                tracing::warn!(
                    limit = MAX_PINNED,
                    "too many orphans to track; the rest are reaped when this process exits"
                );
            }
            break;
        }
        if let Some(pidfd) = pin_selected(&child, select) {
            pinned.insert(child.pid, pidfd);
        }
    }

    let own = shared.own.lock().unwrap_or_else(PoisonError::into_inner);
    if own.is_empty() {
        return;
    }
    pinned.retain(|pid, pidfd| {
        if own.contains(pid) {
            return false;
        }
        if !matches!(pidfd.has_exited(), Ok(true)) {
            return true;
        }
        match reap(pidfd) {
            Reaped::Yes => {
                shared.reaped.fetch_add(1, Ordering::SeqCst);
                tracing::debug!(pid = *pid, "reaped an adopted orphan");
                false
            }
            Reaped::NotYet => true,
            Reaped::NotOurs => false,
        }
    });
}

/// A pidfd for `child` if `select` takes it, and it is still the process the
/// table listed once the pidfd is open.
fn pin_selected(child: &Entry, select: &Select) -> Option<PidFd> {
    let descendant = Descendant::from_entry(child, child.pid);
    if !select(&descendant) {
        return None;
    }
    let pidfd = match PidFd::open(child.pid as u32) {
        Ok(pidfd) => pidfd,
        Err(PidFdError::NotSupported) => return None,
        Err(_) => return None,
    };
    let still = proc_table::read_entry(child.pid)?;
    (still.start_time == child.start_time && still.parent == child.parent).then_some(pidfd)
}

enum Reaped {
    Yes,
    NotYet,
    NotOurs,
}

/// Reap exactly the process `pidfd` refers to, if it has exited.
fn reap(pidfd: &PidFd) -> Reaped {
    // SAFETY: a zeroed siginfo is valid output space for waitid(2); the fd
    // is a live pidfd owned by the caller.
    let (result, info) = unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let result = libc::waitid(
            libc::P_PIDFD,
            pidfd.as_raw_fd() as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG,
        );
        (result, info)
    };
    if result == 0 {
        // SAFETY: waitid filled `info` (si_pid stays 0 when nothing was
        // waitable yet under WNOHANG).
        return if unsafe { info.si_pid() } == 0 {
            Reaped::NotYet
        } else {
            Reaped::Yes
        };
    }
    // ECHILD: no longer our child (re-parented, or reaped by whoever owns
    // it); EINVAL: a kernel without P_PIDFD (before 5.4), where the orphan is
    // left to `init`.
    Reaped::NotOurs
}
