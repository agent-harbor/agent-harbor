// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux process inspector implementation.
//!
//! This module provides the `LinuxProcessInspector` struct, which implements
//! the `ProcessInspector` trait using the Linux `/proc` filesystem.
//!
//! # Architecture
//!
//! The inspector reads various procfs files to gather process information:
//!
//! - `/proc/[pid]/stat` — Process state, CPU times, memory usage
//! - `/proc/[pid]/exe` — Path to the executable (symlink)
//! - `/proc/[pid]/cmdline` — Command line arguments (null-separated)
//! - `/proc/[pid]/status` — Supplementary status information
//! - `/proc/[pid]/task/` — Thread enumeration
//! - `/proc/[pid]/fd/` — File descriptor enumeration
//!
//! # System Information
//!
//! The inspector caches certain system-wide values:
//!
//! - Clock ticks per second (`sysconf(_SC_CLK_TCK)`)
//! - Memory page size (`sysconf(_SC_PAGESIZE)`)
//! - System boot time (from `/proc/stat`)
//!
//! These are read once at inspector creation time.
//!
//! # Thread Safety
//!
//! The inspector is `Send + Sync` and can be safely shared between threads.
//! All methods take `&self` and do not require mutable access.
//!
//! # References
//!
//! - proc(5): <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - sysconf(3): <https://man7.org/linux/man-pages/man3/sysconf.3.html>

use crate::error::InspectError;
use crate::traits::ProcessInspector;
use crate::types::{FdInfo, ProcessInfo, ThreadInfo};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::procfs;
use super::procfs::fdinfo::enumerate_fds;
use super::procfs::stat::read_stat;
use super::procfs::task::enumerate_threads;

/// A Linux implementation of `ProcessInspector` using the procfs filesystem.
///
/// This inspector reads process information from `/proc` and provides
/// methods for inspecting processes, threads, and file descriptors.
///
/// # Example
///
/// ```ignore
/// use ah_proc_inspect::linux::LinuxProcessInspector;
/// use ah_proc_inspect::ProcessInspector;
///
/// let inspector = LinuxProcessInspector::new();
/// let my_pid = std::process::id();
/// let info = inspector.get_process_info(my_pid)?;
/// println!("Process: {} (state: {})", info.name(), info.state.description());
/// ```
#[derive(Debug)]
pub struct LinuxProcessInspector {
    /// Clock ticks per second (from sysconf).
    clock_ticks_per_sec: u64,

    /// Memory page size in bytes (from sysconf).
    page_size: u64,

    /// System boot time as Unix timestamp.
    boot_time: u64,
}

impl Default for LinuxProcessInspector {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxProcessInspector {
    /// Creates a new Linux process inspector.
    ///
    /// This reads system-wide configuration values needed for interpreting
    /// process information (clock ticks, page size, boot time).
    pub fn new() -> Self {
        let clock_ticks_per_sec = procfs::stat::clock_ticks_per_sec();
        let page_size = get_page_size();
        let boot_time = get_boot_time().unwrap_or(0);

        Self {
            clock_ticks_per_sec,
            page_size,
            boot_time,
        }
    }

    /// Returns the system page size in bytes.
    pub fn page_size(&self) -> u64 {
        self.page_size
    }

    /// Returns the clock ticks per second.
    pub fn clock_ticks_per_sec(&self) -> u64 {
        self.clock_ticks_per_sec
    }

    /// Returns the system boot time as Unix timestamp.
    pub fn boot_time(&self) -> u64 {
        self.boot_time
    }

    /// Reads the executable path from `/proc/[pid]/exe`.
    ///
    /// The exe file is a symbolic link to the actual executable.
    fn read_exe(&self, pid: u32) -> Result<PathBuf, InspectError> {
        let path = procfs::proc_path(pid, "exe");
        let path = Path::new(&path);

        fs::read_link(path).map_err(|e| procfs::map_io_error(pid, path, e))
    }

    /// Reads the command line from `/proc/[pid]/cmdline`.
    ///
    /// The cmdline file contains null-separated arguments.
    fn read_cmdline(&self, pid: u32) -> Result<Vec<String>, InspectError> {
        let path = procfs::proc_path(pid, "cmdline");
        let path_ref = Path::new(&path);

        let content = fs::read(path_ref).map_err(|e| procfs::map_io_error(pid, path_ref, e))?;

        // Split by null bytes and filter out empty strings
        let args: Vec<String> = content
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();

        Ok(args)
    }

    /// Enumerates all process IDs on the system.
    ///
    /// This reads all numeric directories in `/proc`.
    fn enumerate_all_pids(&self) -> Result<Vec<u32>, InspectError> {
        let proc_dir = Path::new(procfs::PROC_ROOT);

        let entries = fs::read_dir(proc_dir)
            .map_err(|e| InspectError::IoError(format!("cannot read /proc: {}", e)))?;

        let mut pids = Vec::new();

        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();

            // Only consider numeric directories (PIDs)
            if let Ok(pid) = name_str.parse::<u32>() {
                pids.push(pid);
            }
        }

        Ok(pids)
    }
}

impl ProcessInspector for LinuxProcessInspector {
    fn get_process_info(&self, pid: u32) -> Result<ProcessInfo, InspectError> {
        // Validate the PID first
        procfs::validate_pid(pid)?;

        // Read the stat file for core process information
        let stat = read_stat(pid)?;

        // Read the executable path (may fail for kernel threads or permission issues)
        let exe = self.read_exe(pid).unwrap_or_default();

        // Read the command line (may be empty for kernel threads)
        let cmdline = self.read_cmdline(pid).unwrap_or_default();

        // Calculate start time
        let start_time = stat.start_time(self.boot_time, self.clock_ticks_per_sec);

        // Calculate RSS in bytes
        let rss_bytes = stat.rss_bytes(self.page_size);

        // For CPU percentage, we would need to sample twice with a delay.
        // For now, return 0.0 as this requires external tracking.
        let cpu_percent = 0.0;

        Ok(ProcessInfo {
            pid: stat.pid,
            ppid: stat.ppid,
            exe,
            cmdline,
            state: stat.state(),
            cpu_percent,
            rss_bytes,
            start_time,
        })
    }

    fn enumerate_threads(&self, pid: u32) -> Result<Vec<ThreadInfo>, InspectError> {
        procfs::validate_pid(pid)?;

        // Check that the process exists first
        if !procfs::process_exists(pid) {
            return Err(InspectError::ProcessNotFound(pid));
        }

        enumerate_threads(pid)
    }

    fn enumerate_fds(&self, pid: u32) -> Result<Vec<FdInfo>, InspectError> {
        procfs::validate_pid(pid)?;

        // Check that the process exists first
        if !procfs::process_exists(pid) {
            return Err(InspectError::ProcessNotFound(pid));
        }

        enumerate_fds(pid)
    }

    /// The process `pid` and its descendants, `pid` first, then breadth
    /// first.
    ///
    /// The descent reads each found process's `/proc/<pid>/task/<tid>/children`
    /// (proc(5), `CONFIG_PROC_CHILDREN`), so it costs the tree, not the host
    /// (`specs/Auto-Daemonization.md` R11, RA-M6). It used to rescan the whole
    /// process table once per level of the tree, three reads per process. On
    /// a kernel without `children` files it falls back to that scan.
    ///
    /// The `children` files are a snapshot: a child forked or reparented while
    /// they are read may be missed, as with any walk of a live tree. A process
    /// that cannot be described (it exited meanwhile) is left out.
    fn get_process_tree(&self, pid: u32) -> Result<Vec<ProcessInfo>, InspectError> {
        procfs::validate_pid(pid)?;
        let root = self.get_process_info(pid)?;
        let Some(first) = children_of(pid) else {
            return self.get_process_tree_by_scan(root);
        };
        let mut seen: HashSet<u32> = HashSet::from([pid]);
        let mut tree = vec![root];
        let mut queue: std::collections::VecDeque<u32> = first.into_iter().collect();
        while let Some(child) = queue.pop_front() {
            if !seen.insert(child) {
                continue;
            }
            let Ok(info) = self.get_process_info(child) else {
                continue;
            };
            tree.push(info);
            queue.extend(children_of(child).unwrap_or_default());
        }
        Ok(tree)
    }
}

impl LinuxProcessInspector {
    /// The tree under `root` by rescanning every process on the host, for a
    /// kernel without `/proc/<pid>/task/<tid>/children`.
    fn get_process_tree_by_scan(
        &self,
        root: ProcessInfo,
    ) -> Result<Vec<ProcessInfo>, InspectError> {
        let mut to_visit: HashSet<u32> = HashSet::from([root.pid]);
        let mut tree = vec![root];
        let all_pids = self.enumerate_all_pids()?;
        loop {
            let mut found_new = false;
            for &candidate_pid in &all_pids {
                if tree.iter().any(|p| p.pid == candidate_pid) {
                    continue;
                }
                let Ok(info) = self.get_process_info(candidate_pid) else {
                    continue;
                };
                if to_visit.contains(&info.ppid) {
                    to_visit.insert(candidate_pid);
                    tree.push(info);
                    found_new = true;
                }
            }
            if !found_new {
                break;
            }
        }
        Ok(tree)
    }
}

/// The children of `pid`: the union of its threads' `children` files, or
/// `None` when the kernel has none (`CONFIG_PROC_CHILDREN` off), or `pid` is
/// gone (`Some` of nothing).
fn children_of(pid: u32) -> Option<Vec<u32>> {
    let tasks = match fs::read_dir(format!("{}/{pid}/task", procfs::PROC_ROOT)) {
        Ok(tasks) => tasks,
        Err(_) => return Some(Vec::new()),
    };
    let mut children = Vec::new();
    let mut any_file = false;
    for task in tasks.flatten() {
        match fs::read_to_string(task.path().join("children")) {
            Ok(text) => {
                any_file = true;
                children.extend(text.split_whitespace().filter_map(|pid| pid.parse::<u32>().ok()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            // A thread that exited while the directory was read.
            Err(_) => any_file = true,
        }
    }
    any_file.then_some(children)
}

/// Gets the system memory page size in bytes.
///
/// This reads from `sysconf(_SC_PAGESIZE)`. Falls back to 4096 (common default)
/// if the call fails.
fn get_page_size() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page_size > 0 {
            return page_size as u64;
        }
    }

    // Default value (4KB, common on x86/x86_64)
    4096
}

/// Gets the system boot time as Unix timestamp.
///
/// This parses `/proc/stat` to find the "btime" line.
fn get_boot_time() -> Option<u64> {
    let content = fs::read_to_string("/proc/stat").ok()?;

    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            return rest.trim().parse().ok();
        }
    }

    None
}

// The LinuxProcessInspector is Send + Sync because:
// - It contains only primitive types (u64)
// - All methods are &self and don't use any interior mutability
// - All file operations are independent and don't share state
unsafe impl Send for LinuxProcessInspector {}
unsafe impl Sync for LinuxProcessInspector {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_inspector_creation() {
        let inspector = LinuxProcessInspector::new();

        // Verify sane default values
        assert!(inspector.clock_ticks_per_sec() > 0);
        assert!(inspector.page_size() > 0);
        // Boot time may be 0 if /proc/stat is not readable
    }

    #[test]
    fn test_inspector_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<LinuxProcessInspector>();
    }
}
