// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the macOS classifier observes of one process at one instant, and
//! what changed between two such observations.
//!
//! A [`ProcessSnapshot`] is the L0 read: the task record (CPU and syscall
//! counters, controlling terminal), every thread's Mach run state, and the
//! descriptor inventory. Two snapshots a few hundred milliseconds apart give
//! an [`ActivityDelta`] — CPU consumed and system calls made in between —
//! which is how L1 tells a thread spinning in user space from one blocked in
//! the kernel, and a blocked process from one waking up periodically.

use std::time::{Duration, Instant};

use ah_proc_inspect::macos::libproc::{
    self, MacFdEntry, MacFdKind, MacSocketInfo, MacThreadInfo, TaskSnapshot, ThreadRunState,
};
use ah_proc_inspect::{InspectError, SocketState};

use crate::error::DiagError;

/// The most descriptors one snapshot describes (`MAX_FDS_TO_INSPECT`).
pub const MAX_SNAPSHOT_FDS: usize = ah_proc_inspect::macos::MAX_FDS_TO_INSPECT;

/// One observation of a process. See the module documentation.
#[derive(Debug, Clone)]
pub struct ProcessSnapshot {
    /// The process.
    pub pid: u32,
    /// When it was taken.
    pub taken_at: Instant,
    /// The task record.
    pub task: TaskSnapshot,
    /// Every live thread.
    pub threads: Vec<MacThreadInfo>,
    /// The described descriptors (at most [`MAX_SNAPSHOT_FDS`]).
    pub fds: Vec<MacFdEntry>,
    /// How many descriptors were open in total.
    pub fd_total: usize,
    /// Why the descriptor inventory is missing, when it is.
    pub fds_unavailable: Option<String>,
}

pub(crate) fn diag_error(error: InspectError) -> DiagError {
    error.into()
}

/// [`diag_error`], reading a process that exited (or whose pid now names
/// another process) during the read as gone.
fn gone(error: InspectError) -> DiagError {
    match error {
        InspectError::ProcessExited(pid) => DiagError::ProcessNotFound(pid),
        other => diag_error(other),
    }
}

impl ProcessSnapshot {
    /// Observe `pid`.
    ///
    /// # Errors
    ///
    /// [`DiagError::ProcessNotFound`] when it is gone or a zombie,
    /// [`DiagError::PermissionDenied`] for another user's process. A
    /// descriptor inventory the kernel refuses is recorded in
    /// [`Self::fds_unavailable`] instead of failing the snapshot.
    pub fn capture(pid: u32) -> Result<Self, DiagError> {
        let task = libproc::task_snapshot(pid).map_err(|error| match error {
            InspectError::ProcessExited(pid) => DiagError::ProcessNotFound(pid),
            other => diag_error(other),
        })?;
        let threads = libproc::list_threads(pid).map_err(diag_error)?;
        let (fds, fd_total, fds_unavailable) = match libproc::list_fds(pid, MAX_SNAPSHOT_FDS) {
            Ok((fds, total)) => (fds, total, None),
            Err(error) => (Vec::new(), 0, Some(error.to_string())),
        };
        // The task record, the threads and the descriptors are three reads;
        // they are one process's only if its pid was not recycled between
        // them. A recycled pid means the process being diagnosed is gone.
        libproc::ensure_same_process(pid, task.start_time).map_err(gone)?;
        Ok(Self {
            pid,
            taken_at: Instant::now(),
            task,
            threads,
            fds,
            fd_total,
            fds_unavailable,
        })
    }

    /// Whether `other` observed the same process: the same pid **and** the
    /// same start time. A pid is recycled once its process is reaped, so two
    /// snapshots of one pid taken a level apart can describe two different
    /// processes, and comparing them would diagnose neither.
    pub fn same_process(&self, other: &ProcessSnapshot) -> bool {
        self.pid == other.pid && self.task.start_time == other.task.start_time
    }

    /// `later`, when it observed the same process as `self`; otherwise the
    /// process `self` observed is gone and its pid was recycled
    /// ([`DiagError::ProcessNotFound`]).
    ///
    /// # Errors
    ///
    /// [`DiagError::ProcessNotFound`] on a recycled pid.
    pub fn continued_by(&self, later: ProcessSnapshot) -> Result<ProcessSnapshot, DiagError> {
        if self.same_process(&later) {
            Ok(later)
        } else {
            Err(DiagError::ProcessNotFound(self.pid))
        }
    }

    /// The descriptor at `fd`, if described.
    pub fn fd(&self, fd: u32) -> Option<&MacFdEntry> {
        self.fds.iter().find(|entry| entry.fd == fd)
    }

    /// Whether stdin is a terminal.
    pub fn stdin_is_tty(&self) -> bool {
        self.fd(0).is_some_and(MacFdEntry::is_tty)
    }

    /// Whether stdin is a pipe or FIFO.
    pub fn stdin_is_pipe(&self) -> bool {
        self.fd(0).is_some_and(MacFdEntry::is_pipe)
    }

    /// The path of stdin, when it is a file-system object.
    pub fn stdin_path(&self) -> Option<&str> {
        match self.fd(0).map(|entry| &entry.kind) {
            Some(MacFdKind::Vnode { path, .. }) => path.as_deref(),
            _ => None,
        }
    }

    /// Whether a read from the terminal would be serviced rather than stop
    /// the process: it is in the terminal's foreground group, or it has no
    /// controlling terminal information to say otherwise.
    pub fn terminal_foreground(&self) -> bool {
        self.task.controlling_tty.is_none() || self.task.is_terminal_foreground()
    }

    /// Every socket.
    pub fn sockets(&self) -> impl Iterator<Item = &MacSocketInfo> {
        self.fds.iter().filter_map(MacFdEntry::socket)
    }

    /// Internet-domain TCP sockets in `SYN_SENT` (a connect in progress).
    pub fn connecting_sockets(&self) -> Vec<&MacSocketInfo> {
        self.sockets()
            .filter(|socket| socket.is_inet() && socket.tcp_state == Some(SocketState::SynSent))
            .collect()
    }

    /// Established Internet-domain TCP sockets.
    pub fn established_sockets(&self) -> Vec<&MacSocketInfo> {
        self.sockets()
            .filter(|socket| socket.is_inet() && socket.tcp_state == Some(SocketState::Established))
            .collect()
    }

    /// Internet-domain sockets of any state.
    pub fn inet_socket_count(&self) -> usize {
        self.sockets().filter(|socket| socket.is_inet()).count()
    }

    /// Pipes and FIFOs other than stdin/stdout/stderr, plus stdin when it is
    /// one.
    pub fn readable_pipes(&self) -> Vec<&MacFdEntry> {
        self.fds
            .iter()
            .filter(|entry| entry.is_pipe() && (entry.fd == 0 || entry.fd > 2))
            .collect()
    }

    /// Threads that are not blocked.
    pub fn runnable_threads(&self) -> Vec<&MacThreadInfo> {
        self.threads.iter().filter(|thread| !thread.run_state.is_blocked()).collect()
    }

    /// Whether every thread is blocked.
    pub fn all_threads_blocked(&self) -> bool {
        !self.threads.is_empty() && self.threads.iter().all(|thread| thread.run_state.is_blocked())
    }

    /// Threads in an uninterruptible wait.
    pub fn uninterruptible_threads(&self) -> Vec<&MacThreadInfo> {
        self.threads
            .iter()
            .filter(|thread| thread.run_state == ThreadRunState::Uninterruptible)
            .collect()
    }

    /// The thread with the highest scheduler CPU usage.
    pub fn hottest_thread(&self) -> Option<&MacThreadInfo> {
        self.threads.iter().max_by_key(|thread| thread.cpu_usage_permille)
    }
}

/// The growth of a task counter between two reads. XNU keeps the system
/// call and context switch counters as 32-bit integers that wrap, so the
/// difference is taken modulo 2^32: a saturating difference would read a
/// wrap as no activity at all — exactly the false "quiescent" signal a hang
/// classifier must not produce.
fn counter_delta(after: u64, before: u64) -> u64 {
    // Both values are 32-bit kernel counters widened by `ah-proc-inspect`;
    // the truncation recovers them.
    u64::from((after as u32).wrapping_sub(before as u32))
}

/// What changed between two snapshots of the same process.
#[derive(Debug, Clone)]
pub struct ActivityDelta {
    /// The time between them.
    pub interval: Duration,
    /// CPU consumed by the process in between, in nanoseconds.
    pub cpu_ns: u64,
    /// System calls (BSD + Mach) made in between.
    pub syscalls: u64,
    /// Context switches in between.
    pub context_switches: u64,
    /// Per thread present in both: `(thread id, CPU ns consumed)`.
    pub per_thread_cpu_ns: Vec<(u64, u64)>,
}

impl ActivityDelta {
    /// The delta from `before` to `after`.
    pub fn between(before: &ProcessSnapshot, after: &ProcessSnapshot) -> Self {
        let interval = after.taken_at.saturating_duration_since(before.taken_at);
        let per_thread_cpu_ns = after
            .threads
            .iter()
            .filter_map(|thread| {
                let previous = before.threads.iter().find(|t| t.thread_id == thread.thread_id)?;
                Some((
                    thread.thread_id,
                    thread.cpu_time_ns().saturating_sub(previous.cpu_time_ns()),
                ))
            })
            .collect();
        Self {
            interval,
            cpu_ns: after.task.cpu_time_ns().saturating_sub(before.task.cpu_time_ns()),
            syscalls: counter_delta(after.task.syscalls_unix, before.task.syscalls_unix)
                + counter_delta(after.task.syscalls_mach, before.task.syscalls_mach),
            context_switches: counter_delta(
                after.task.context_switches,
                before.task.context_switches,
            ),
            per_thread_cpu_ns,
        }
    }

    fn seconds(&self) -> f64 {
        self.interval.as_secs_f64().max(1e-3)
    }

    /// CPU use over the interval as a fraction of one CPU (1.0 = one core
    /// fully busy; above 1.0 with several busy threads).
    pub fn cpu_fraction(&self) -> f64 {
        self.cpu_ns as f64 / 1e9 / self.seconds()
    }

    /// System calls per second over the interval.
    pub fn syscall_rate(&self) -> f64 {
        self.syscalls as f64 / self.seconds()
    }

    /// The busiest thread's CPU use as a fraction of one CPU.
    pub fn hottest_thread_fraction(&self) -> Option<(u64, f64)> {
        self.per_thread_cpu_ns
            .iter()
            .max_by_key(|(_, ns)| *ns)
            .map(|(tid, ns)| (*tid, *ns as f64 / 1e9 / self.seconds()))
    }

    /// A one-line description for evidence strings.
    pub fn describe(&self) -> String {
        format!(
            "{:.0}% CPU and {:.0} system calls/s over {} ms",
            self.cpu_fraction() * 100.0,
            self.syscall_rate(),
            self.interval.as_millis()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::counter_delta;

    /// A 32-bit kernel counter that wrapped between two reads still shows
    /// the activity in between, rather than none.
    #[test]
    fn counters_are_differenced_across_a_wrap() {
        assert_eq!(counter_delta(150, 100), 50);
        assert_eq!(counter_delta(10, u64::from(u32::MAX) - 9), 20);
        assert_eq!(counter_delta(7, 7), 0);
    }
}
