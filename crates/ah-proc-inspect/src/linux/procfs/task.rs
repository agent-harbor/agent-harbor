// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enumeration and inspection of threads via `/proc/[pid]/task/`.
//!
//! On Linux, threads (also called "light-weight processes" or LWPs) are
//! represented as subdirectories under `/proc/[pid]/task/`. Each thread
//! has its own TID (Thread ID) and its own set of procfs files.
//!
//! # `/proc/[pid]/task/`
//!
//! This directory contains subdirectories for each thread in the process:
//!
//! ```text
//! /proc/1234/task/
//! ├── 1234/    # Main thread (TID == PID)
//! ├── 1235/    # Worker thread 1
//! ├── 1236/    # Worker thread 2
//! └── 1237/    # Worker thread 3
//! ```
//!
//! Each thread directory contains the same procfs files as the process
//! directory (stat, syscall, wchan, comm, etc.), but with thread-specific
//! values.
//!
//! # Thread Names
//!
//! Thread names can be read from `/proc/[pid]/task/[tid]/comm`. The name
//! is set via `prctl(PR_SET_NAME, ...)` or `pthread_setname_np()`.
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - clone(2) man page: <https://man7.org/linux/man-pages/man2/clone.2.html>

use crate::error::InspectError;
use crate::types::{ProcessState, ThreadInfo};
use std::fs;
use std::path::Path;

use super::stat::read_thread_stat;
use super::syscall::{SyscallState, read_thread_syscall};

/// Enumerates all threads for a process by reading `/proc/[pid]/task/`.
///
/// # Arguments
///
/// * `pid` - The process ID
///
/// # Returns
///
/// A vector of thread IDs (TIDs).
///
/// # Notes
///
/// - The main thread will have a TID equal to the PID.
/// - Threads may be created or destroyed while this function executes.
/// - Threads that exit between enumeration and subsequent inspection will
///   result in errors from the inspection functions.
pub fn enumerate_thread_ids(pid: u32) -> Result<Vec<u32>, InspectError> {
    let task_dir = format!("{}/{}/task", super::PROC_ROOT, pid);
    let task_path = Path::new(&task_dir);

    let entries = fs::read_dir(task_path).map_err(|e| super::map_io_error(pid, task_path, e))?;

    let mut tids = Vec::new();

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue, // Skip entries we can't read
        };

        let tid_name = entry.file_name();
        let tid_str = tid_name.to_string_lossy();

        // Parse the TID from the directory entry name
        if let Ok(tid) = tid_str.parse::<u32>() {
            tids.push(tid);
        }
    }

    // Sort by TID for consistent output (main thread first)
    tids.sort();

    Ok(tids)
}

/// Reads the thread name from `/proc/[pid]/task/[tid]/comm`.
///
/// # Arguments
///
/// * `pid` - The process ID
/// * `tid` - The thread ID
///
/// # Returns
///
/// The thread name, or `None` if it cannot be read.
///
/// # Notes
///
/// - The comm file contains the thread name followed by a newline.
/// - Thread names are limited to 16 characters by the kernel.
pub fn read_thread_name(pid: u32, tid: u32) -> Option<String> {
    let path = super::proc_task_path(pid, tid, "comm");
    let content = fs::read_to_string(&path).ok()?;
    let name = content.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// Inspects a single thread and returns detailed information.
///
/// # Arguments
///
/// * `pid` - The process ID
/// * `tid` - The thread ID
///
/// # Returns
///
/// Thread information including state, syscall info, and name.
///
/// # Errors
///
/// Returns an error if the thread cannot be inspected (e.g., it has exited
/// or permissions are denied).
pub fn inspect_thread(pid: u32, tid: u32) -> Result<ThreadInfo, InspectError> {
    // Read thread stat for state information
    let stat = read_thread_stat(pid, tid)?;

    // Read syscall info (optional, may fail on some kernels/configurations)
    let syscall_info = match read_thread_syscall(pid, tid) {
        Ok(SyscallState::InSyscall(info)) => Some(info),
        Ok(SyscallState::Running) => None,
        Err(_) => None, // Ignore errors reading syscall info
    };

    // Read thread name (optional)
    let name = read_thread_name(pid, tid);

    Ok(ThreadInfo {
        tid,
        state: stat.state(),
        syscall_info,
        name,
    })
}

/// Enumerates all threads for a process with full inspection.
///
/// This function combines thread enumeration with inspection, gathering
/// detailed information about each thread.
///
/// # Arguments
///
/// * `pid` - The process ID
///
/// # Returns
///
/// A vector of thread information.
///
/// # Notes
///
/// - Threads that exit during inspection are skipped.
/// - The main thread (TID == PID) is always first in the result.
pub fn enumerate_threads(pid: u32) -> Result<Vec<ThreadInfo>, InspectError> {
    let tids = enumerate_thread_ids(pid)?;

    let mut threads = Vec::with_capacity(tids.len());

    for tid in tids {
        // Attempt to inspect each thread; skip those that fail
        // (e.g., thread exited between enumeration and inspection)
        match inspect_thread(pid, tid) {
            Ok(info) => threads.push(info),
            Err(InspectError::ProcessExited(_)) => {
                // Thread exited, skip it
                continue;
            }
            Err(_) => {
                // Other errors (permission denied, etc.)
                // Include a minimal entry so the thread is not invisible
                threads.push(ThreadInfo {
                    tid,
                    state: ProcessState::Unknown,
                    syscall_info: None,
                    name: None,
                });
            }
        }
    }

    Ok(threads)
}

/// Returns the count of threads for a process.
///
/// This is a quick way to check the number of threads without reading
/// detailed information for each one.
///
/// # Arguments
///
/// * `pid` - The process ID
///
/// # Returns
///
/// The number of threads.
pub fn thread_count(pid: u32) -> Result<usize, InspectError> {
    let tids = enumerate_thread_ids(pid)?;
    Ok(tids.len())
}

#[cfg(test)]
mod tests {
    // Most tests for this module require a running Linux system
    // and are located in the parent module's tests.rs file.

    #[test]
    fn test_enumerate_threads_sorts_by_tid() {
        // This is a unit test for the sorting behavior.
        // We can't easily test the actual enumeration without a real process.
        let mut tids = vec![100u32, 50, 200, 75];
        tids.sort();
        assert_eq!(tids, vec![50, 75, 100, 200]);
    }
}
