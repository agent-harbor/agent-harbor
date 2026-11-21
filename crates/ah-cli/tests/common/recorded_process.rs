// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A process a test's stand-in recorded the PID of (`echo $$ > <file>`),
//! killed later only while that PID still names it.
//!
//! A test kills only the PIDs it started, never by name or command-line
//! pattern. A recorded PID is one the test started, but only until that
//! process exits: by the time a cleanup runs the process may be gone (another
//! teardown killed it, or it ended) and its PID reused by an unrelated
//! process. So the process is identified by its PID *and* its start time
//! (`/proc/<pid>/stat` field 22, see `proc_pid_stat(5)`:
//! <https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html>), read while
//! the test knows it is running, and is signalled only while both still
//! match. Linux only, as are the tests that use it.

#![allow(dead_code)] // each test binary uses the part it needs

use std::path::Path;

/// One recorded process: its PID and its start time (clock ticks since
/// boot), which together name it and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordedProcess {
    pid: u32,
    start: u64,
}

impl RecordedProcess {
    /// The process whose PID `pid_file` holds (the first whitespace-separated
    /// word), if it is running now. Call it while the test knows the process
    /// is the one it started (as soon as the file appears).
    pub fn capture(pid_file: &Path) -> Option<Self> {
        let pid = std::fs::read_to_string(pid_file)
            .ok()?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        Some(Self {
            pid,
            start: start_time(pid)?,
        })
    }

    /// A record of `pid` with the given start time, whether or not that is
    /// the start time of the process `pid` names now. Only for tests of the
    /// reuse guard: a record whose start time differs from the live
    /// process's is exactly what a cleanup holds once its PID was reused.
    pub fn from_parts(pid: u32, start: u64) -> Self {
        Self { pid, start }
    }

    /// The start time (clock ticks since boot) of the process `pid` names
    /// now, if any.
    pub fn current_start_time(pid: u32) -> Option<u64> {
        start_time(pid)
    }

    /// The recorded PID.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Whether the recorded process is still running (its PID names a
    /// process with the recorded start time).
    pub fn is_running(&self) -> bool {
        start_time(self.pid) == Some(self.start)
    }

    /// Send `SIGKILL` to the recorded process if it is still running.
    /// Returns whether a signal was sent. Unix only (`kill(2)`); the module
    /// is also included where only its stat parsing is tested.
    #[cfg(unix)]
    pub fn kill(&self) -> bool {
        if !self.is_running() {
            return false;
        }
        let Ok(pid) = libc::pid_t::try_from(self.pid) else {
            return false;
        };
        // SAFETY: plain syscall; the PID was just checked to still name the
        // recorded process (start time), so no other process is signalled.
        unsafe { libc::kill(pid, libc::SIGKILL) == 0 }
    }
}

/// `pid`'s start time from `/proc/<pid>/stat` (field 22, `starttime`), or
/// `None` if no such process exists.
fn start_time(pid: u32) -> Option<u64> {
    start_time_from_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// Field 22 (`starttime`) of a `/proc/<pid>/stat` line. Field 2 (`comm`) is
/// parenthesised and may itself contain spaces and `)`, so the fields are
/// counted from its *last* `)`: everything after it is space-separated,
/// starting at field 3.
pub fn start_time_from_stat(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(22 - 3)?.parse().ok()
}
