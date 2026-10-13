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
//! - an exited child is reaped only if the caller's selection takes it *as a
//!   zombie*. An exited process no longer says which mount namespace it was
//!   in, but it still has its credentials — so its user namespace
//!   ([`Descendant::user_namespace`], what
//!   [`outside_user_namespace`](super::outside_user_namespace) selects) — and its process group. A thread's children are no evidence:
//!   when a thread exits, the kernel re-parents its children to another
//!   thread of the process (`find_new_reaper` in `kernel/exit.c`), so the
//!   children of an idle tokio blocking thread that ended look exactly like
//!   adopted orphans;
//! - nothing is reaped until the caller has named, with
//!   [`OrphanReaper::own_child`], the child it waits for itself; that one,
//!   and any other it names, is never reaped;
//! - each pass first asks the kernel whether any child has exited at all
//!   (`waitid(P_ALL, WEXITED | WNOHANG | WNOWAIT)`, which reaps nothing), and
//!   only then lists this process's children (zombies included) the way the
//!   walker finds hidden children for [`crate::walk::Walker::kill_children`]
//!   — `/proc/self/task/*/children`, not a scan of all of `/proc` — and
//!   reaps each selected zombie by PID (a child's PID cannot be recycled
//!   before its parent reaps it). An orphan that exited before any pass saw
//!   it alive is reaped like any other.
//!
//! On a kernel without `/proc/<pid>/task/<tid>/children`
//! (`CONFIG_PROC_CHILDREN` unset) nothing is reaped, with one warning: the
//! orphans are `init`'s once the launcher exits.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::Descendant;
use crate::walk;

/// How often a reaper looks for exited orphans.
pub const REAP_INTERVAL: Duration = Duration::from_secs(1);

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
    /// Start reaping, every `interval`, the exited children of this process
    /// that `select` takes. `select` sees each as the zombie it is: its
    /// process group and user namespace can be read, its mount namespace
    /// cannot.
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
    let mut warned = false;
    loop {
        pass(shared, select, &mut warned);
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

fn pass(shared: &Shared, select: &Select, warned: &mut bool) {
    let own = shared.own.lock().unwrap_or_else(PoisonError::into_inner);
    if own.is_empty() || !a_child_has_exited() {
        return;
    }
    let mut children = Vec::new();
    if !walk::for_each_listed_child(&mut |pid| children.push(pid)) {
        if !*warned {
            *warned = true;
            tracing::warn!(
                "this kernel does not list a process's children (CONFIG_PROC_CHILDREN): the \
                 orphans the session leaves behind are reaped when this process exits"
            );
        }
        return;
    }
    for pid in children {
        if own.contains(&pid) {
            continue;
        }
        let Some(stat) = walk::read_stat(pid).filter(|stat| stat.zombie) else {
            continue;
        };
        if !select(&Descendant::exited(pid, &stat)) {
            continue;
        }
        if reap(pid) {
            shared.reaped.fetch_add(1, Ordering::SeqCst);
            tracing::debug!(pid, "reaped an adopted orphan");
        }
    }
}

/// Whether any child of this process has exited and is waiting to be reaped.
/// Reaps nothing (`WNOWAIT`).
fn a_child_has_exited() -> bool {
    // SAFETY: a zeroed siginfo is valid output space for waitid(2).
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(
            libc::P_ALL,
            0,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) == 0
            && info.si_pid() != 0
    }
}

/// Reap the child `pid` if it has exited; whether it was reaped.
fn reap(pid: i32) -> bool {
    // SAFETY: a zeroed siginfo is valid output space for waitid(2).
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG,
        ) == 0
            && info.si_pid() != 0
    }
}
