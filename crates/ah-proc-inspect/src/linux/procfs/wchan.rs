// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reader for `/proc/[pid]/wchan` files.
//!
//! The wchan (wait channel) file contains the symbolic name of the kernel
//! function where the process is currently blocked. This is useful for
//! understanding what a sleeping process is waiting for.
//!
//! # Format
//!
//! The file contains a single string representing the kernel function name.
//! If the process is not sleeping (i.e., it's running), the content is "0"
//! or "running" depending on kernel configuration.
//!
//! Common wait channel names include:
//! - `poll_schedule_timeout` - waiting in poll/select/epoll
//! - `futex_wait_queue` - waiting on a futex (mutex/condvar)
//! - `do_wait` - waiting for child process (wait4)
//! - `schedule` - generic scheduler wait
//! - `hrtimer_nanosleep` - sleeping in nanosleep
//! - `pipe_read` / `pipe_write` - waiting on a pipe
//! - `sk_wait_data` - waiting for socket data
//! - `unix_stream_read_generic` - waiting on Unix socket read
//!
//! # Kernel Configuration
//!
//! Note that reading wchan requires `CONFIG_KALLSYMS` to be enabled in the
//! kernel. If disabled, the file may contain only the hex address or "0".
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>

use crate::error::InspectError;
use std::fs;
use std::path::Path;

/// Represents the wait channel state of a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WchanState {
    /// The process is not waiting (running or runnable).
    Running,

    /// The process is waiting in the specified kernel function.
    Waiting(String),
}

/// Parses the content of a `/proc/[pid]/wchan` file.
///
/// # Arguments
///
/// * `content` - The raw content of the wchan file
///
/// # Returns
///
/// The wchan state (running or waiting in a specific function).
pub fn parse_wchan_content(content: &str) -> WchanState {
    let content = content.trim();

    // "0" indicates the process is not in a wait channel (it's running)
    // Some kernels also show "running" explicitly
    if content.is_empty() || content == "0" || content == "running" {
        return WchanState::Running;
    }

    // Return the kernel function name
    WchanState::Waiting(content.to_string())
}

/// Reads and parses `/proc/[pid]/wchan`.
///
/// # Arguments
///
/// * `pid` - The process ID to read wchan for
///
/// # Returns
///
/// The wchan state or an error.
///
/// # Notes
///
/// This operation may fail with `PermissionDenied` if the caller doesn't
/// have permission to read the wchan file (requires `CAP_SYS_PTRACE` for
/// some processes).
pub fn read_wchan(pid: u32) -> Result<WchanState, InspectError> {
    let path = super::proc_path(pid, "wchan");
    let path = Path::new(&path);

    let content = fs::read_to_string(path).map_err(|e| super::map_io_error(pid, path, e))?;

    Ok(parse_wchan_content(&content))
}

/// Reads and parses `/proc/[pid]/task/[tid]/wchan` for a specific thread.
///
/// # Arguments
///
/// * `pid` - The process ID
/// * `tid` - The thread ID
///
/// # Returns
///
/// The wchan state for the thread.
pub fn read_thread_wchan(pid: u32, tid: u32) -> Result<WchanState, InspectError> {
    let path = super::proc_task_path(pid, tid, "wchan");
    let path = Path::new(&path);

    let content = fs::read_to_string(path).map_err(|e| super::map_io_error(pid, path, e))?;

    Ok(parse_wchan_content(&content))
}

/// Checks if a wchan name indicates the process is waiting for I/O.
///
/// This is a heuristic based on common kernel wait channel names.
///
/// # Arguments
///
/// * `wchan` - The wait channel name
///
/// # Returns
///
/// `true` if the wchan suggests the process is waiting for I/O.
pub fn is_io_wait(wchan: &str) -> bool {
    // Common patterns indicating I/O wait
    wchan.contains("poll")
        || wchan.contains("select")
        || wchan.contains("epoll")
        || wchan.contains("read")
        || wchan.contains("write")
        || wchan.contains("sock")
        || wchan.contains("pipe")
        || wchan.contains("unix_stream")
        || wchan.contains("tcp")
        || wchan.contains("inet")
        || wchan.contains("sk_wait")  // Socket wait functions like sk_wait_data
        || wchan.contains("recvmsg")
        || wchan.contains("sendmsg")
}

/// Checks if a wchan name indicates the process is waiting for a lock.
///
/// This is a heuristic based on common kernel wait channel names.
///
/// # Arguments
///
/// * `wchan` - The wait channel name
///
/// # Returns
///
/// `true` if the wchan suggests the process is waiting for a lock/sync primitive.
pub fn is_lock_wait(wchan: &str) -> bool {
    wchan.contains("futex")
        || wchan.contains("mutex")
        || wchan.contains("rwsem")
        || wchan.contains("semaphore")
        || wchan.contains("lock")
}

/// Checks if a wchan name indicates the process is sleeping (timer).
///
/// # Arguments
///
/// * `wchan` - The wait channel name
///
/// # Returns
///
/// `true` if the wchan suggests the process is in a timed sleep.
pub fn is_timer_wait(wchan: &str) -> bool {
    wchan.contains("nanosleep") || wchan.contains("timer") || wchan.contains("schedule_timeout")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_wchan_running() {
        assert_eq!(parse_wchan_content("0"), WchanState::Running);
        assert_eq!(parse_wchan_content("running"), WchanState::Running);
        assert_eq!(parse_wchan_content(""), WchanState::Running);
        assert_eq!(parse_wchan_content("0\n"), WchanState::Running);
    }

    #[test]
    fn test_parse_wchan_waiting() {
        assert_eq!(
            parse_wchan_content("poll_schedule_timeout"),
            WchanState::Waiting("poll_schedule_timeout".to_string())
        );
        assert_eq!(
            parse_wchan_content("futex_wait_queue\n"),
            WchanState::Waiting("futex_wait_queue".to_string())
        );
        assert_eq!(
            parse_wchan_content("do_wait"),
            WchanState::Waiting("do_wait".to_string())
        );
    }

    #[test]
    fn test_is_io_wait() {
        assert!(is_io_wait("poll_schedule_timeout"));
        assert!(is_io_wait("ep_poll"));
        assert!(is_io_wait("pipe_read"));
        assert!(is_io_wait("sk_wait_data"));
        assert!(is_io_wait("unix_stream_read_generic"));
        assert!(is_io_wait("tcp_recvmsg"));

        assert!(!is_io_wait("futex_wait_queue"));
        assert!(!is_io_wait("schedule"));
        assert!(!is_io_wait("hrtimer_nanosleep"));
    }

    #[test]
    fn test_is_lock_wait() {
        assert!(is_lock_wait("futex_wait_queue"));
        assert!(is_lock_wait("mutex_lock"));
        assert!(is_lock_wait("rwsem_down_read_slowpath"));

        assert!(!is_lock_wait("poll_schedule_timeout"));
        assert!(!is_lock_wait("schedule"));
    }

    #[test]
    fn test_is_timer_wait() {
        assert!(is_timer_wait("hrtimer_nanosleep"));
        assert!(is_timer_wait("schedule_timeout"));
        // Note: poll_schedule_timeout contains "schedule_timeout", so it matches.
        // This is by design - the function checks for timer-related patterns.
        // poll_schedule_timeout is also an I/O wait, but functions can overlap.
        assert!(is_timer_wait("poll_schedule_timeout"));

        assert!(!is_timer_wait("futex_wait_queue"));
    }
}
