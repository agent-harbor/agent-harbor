// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-thread data: `proc_pidinfo(PROC_PIDLISTTHREADIDS)` +
//! `proc_pidinfo(PROC_PIDTHREADID64INFO)`.
//!
//! This is the "basic thread state" `specs/Agent-Anti-Halting.md` § "macOS
//! Degraded Mode" allows at L1 without `task_for_pid`: the Mach run state
//! (running, waiting, uninterruptible, stopped), the scheduler's decayed CPU
//! usage, cumulative CPU times and the thread name. What a waiting thread
//! waits **on** is not exposed — macOS has no wait-channel or current-syscall
//! equivalent outside `task_for_pid` — which is why the classifier pairs this
//! with descriptor inventory and, at L2, with stack sampling.

use serde::{Deserialize, Serialize};

use super::ffi;
use super::{c_chars_to_string, c_pid, clear_errno, errno, map_errno, pidinfo_struct};
use crate::error::InspectError;
use crate::types::ProcessState;

/// A Mach thread run state (`TH_STATE_*`, `<mach/thread_info.h>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ThreadRunState {
    /// On a CPU or runnable.
    Running,
    /// Stopped (suspended).
    Stopped,
    /// Blocked, interruptibly — a read, a lock, a sleep, a `kevent`...
    Waiting,
    /// Blocked uninterruptibly (typically in the file system or a driver).
    Uninterruptible,
    /// Halted at a clean point (exiting).
    Halted,
    /// A value this crate does not know.
    Unknown(i32),
}

impl ThreadRunState {
    /// Decode `pth_run_state`.
    pub fn from_raw(raw: i32) -> Self {
        match raw {
            libc::TH_STATE_RUNNING => Self::Running,
            libc::TH_STATE_STOPPED => Self::Stopped,
            libc::TH_STATE_WAITING => Self::Waiting,
            libc::TH_STATE_UNINTERRUPTIBLE => Self::Uninterruptible,
            libc::TH_STATE_HALTED => Self::Halted,
            other => Self::Unknown(other),
        }
    }

    /// Whether the thread is blocked (interruptibly or not).
    pub fn is_blocked(self) -> bool {
        matches!(self, Self::Waiting | Self::Uninterruptible)
    }

    /// The generic state.
    pub fn process_state(self) -> ProcessState {
        match self {
            Self::Running => ProcessState::Running,
            Self::Waiting | Self::Uninterruptible => ProcessState::Sleeping,
            Self::Stopped | Self::Halted => ProcessState::Stopped,
            Self::Unknown(_) => ProcessState::Unknown,
        }
    }

    /// A short lowercase label for evidence strings.
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Waiting => "waiting",
            Self::Uninterruptible => "uninterruptible",
            Self::Halted => "halted",
            Self::Unknown(_) => "unknown",
        }
    }
}

/// One thread's [`ThreadRunState`], CPU accounting and name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacThreadInfo {
    /// The 64-bit thread id (`pthread_threadid_np`, `sample`'s
    /// `Thread_<id>`). When the kernel only lists `cthread_self` handles
    /// (see [`list_threads`]) this is that handle instead.
    pub thread_id: u64,
    /// Whether `thread_id` is a real thread id (`true`) or a handle.
    pub id_is_thread_id: bool,
    /// Mach run state.
    pub run_state: ThreadRunState,
    /// Scheduler CPU usage, decayed, in permille of one CPU
    /// (`TH_USAGE_SCALE` = 1000 is 100%).
    pub cpu_usage_permille: u32,
    /// User CPU time in nanoseconds.
    pub user_time_ns: u64,
    /// System CPU time in nanoseconds.
    pub system_time_ns: u64,
    /// Seconds the thread has been sleeping (`pth_sleep_time`).
    pub sleep_time_secs: u32,
    /// The thread name (`pthread_setname_np`), if any.
    pub name: Option<String>,
}

impl MacThreadInfo {
    /// User plus system CPU time in nanoseconds.
    pub fn cpu_time_ns(&self) -> u64 {
        self.user_time_ns.saturating_add(self.system_time_ns)
    }
}

/// List a process's thread identifiers with `flavor`, growing the buffer
/// until the result fits.
fn list_ids(pid: u32, flavor: libc::c_int, what: &str) -> Result<Vec<u64>, InspectError> {
    let cpid = c_pid(pid)?;
    let mut capacity = 64usize;
    loop {
        let mut ids = vec![0u64; capacity];
        let bytes = libc::c_int::try_from(capacity * std::mem::size_of::<u64>())
            .map_err(|_| InspectError::IoError(format!("{what}: buffer too large")))?;
        clear_errno();
        // SAFETY: the buffer is valid for `bytes` bytes.
        let written =
            unsafe { libc::proc_pidinfo(cpid, flavor, 0, ids.as_mut_ptr().cast(), bytes) };
        // A live process has at least one thread, so even a 0 with `errno`
        // unset is a failure here; `map_errno` says which.
        if written <= 0 {
            return Err(map_errno(pid, errno(), what));
        }
        let count = usize::try_from(written).unwrap_or(0) / std::mem::size_of::<u64>();
        // A full buffer may have been truncated; grow (bounded) and retry.
        if count < capacity || capacity >= 65_536 {
            ids.truncate(count);
            return Ok(ids);
        }
        capacity *= 4;
    }
}

fn thread_info(
    pid: u32,
    id: u64,
    by_thread_id: bool,
) -> Result<libc::proc_threadinfo, InspectError> {
    let (flavor, what) = if by_thread_id {
        (ffi::PROC_PIDTHREADID64INFO, "PROC_PIDTHREADID64INFO")
    } else {
        (libc::PROC_PIDTHREADINFO, "PROC_PIDTHREADINFO")
    };
    // SAFETY: `proc_threadinfo` is plain data; both flavours fill it.
    unsafe { pidinfo_struct(pid, flavor, id, what) }
}

/// Every live thread of `pid` with its run state and CPU accounting.
///
/// Threads are listed by 64-bit thread id (`PROC_PIDLISTTHREADIDS`, so they
/// correlate with `sample(1)` output); on a kernel that rejects that flavour
/// the public `PROC_PIDLISTTHREADS` handles are used instead. A thread that
/// exits between listing and query is skipped.
///
/// # Errors
///
/// As [`super::task_info::task_snapshot`].
pub fn list_threads(pid: u32) -> Result<Vec<MacThreadInfo>, InspectError> {
    let (ids, by_thread_id) =
        match list_ids(pid, ffi::PROC_PIDLISTTHREADIDS, "PROC_PIDLISTTHREADIDS") {
            Ok(ids) => (ids, true),
            Err(InspectError::IoError(_)) => (
                list_ids(pid, ffi::PROC_PIDLISTTHREADS, "PROC_PIDLISTTHREADS")?,
                false,
            ),
            Err(other) => return Err(other),
        };
    let mut threads = Vec::with_capacity(ids.len());
    for id in ids {
        match thread_info(pid, id, by_thread_id) {
            Ok(info) => {
                if info.pth_flags & ffi::TH_FLAGS_IDLE != 0 {
                    continue;
                }
                let name = c_chars_to_string(&info.pth_name);
                threads.push(MacThreadInfo {
                    thread_id: id,
                    id_is_thread_id: by_thread_id,
                    run_state: ThreadRunState::from_raw(info.pth_run_state),
                    cpu_usage_permille: u32::try_from(info.pth_cpu_usage).unwrap_or(0),
                    user_time_ns: info.pth_user_time,
                    system_time_ns: info.pth_system_time,
                    sleep_time_secs: u32::try_from(info.pth_sleep_time).unwrap_or(0),
                    name: (!name.is_empty()).then_some(name),
                });
            }
            // XNU answers `ESRCH` both for a thread that exited between the
            // listing and the query and for a process that is gone; only the
            // latter fails the listing.
            Err(InspectError::PermissionDenied(reason)) => {
                return Err(InspectError::PermissionDenied(reason));
            }
            // The kernel filled a different structure than declared: every
            // thread would fail the same way, so skipping them would report
            // a process with no threads instead of the real problem.
            Err(error @ InspectError::ParseError(_)) => return Err(error),
            Err(other) => {
                if super::process_exists(pid) {
                    continue;
                }
                return Err(other);
            }
        }
    }
    Ok(threads)
}
