// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock implementation of the process inspector for testing.
//!
//! This module provides a configurable mock implementation of the
//! `ProcessInspector` trait that can be used in unit tests without
//! requiring access to actual process information.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::error::InspectError;
use crate::traits::ProcessInspector;
use crate::types::{FdInfo, ProcessInfo, ThreadInfo};

/// A mock implementation of `ProcessInspector` for testing.
///
/// This inspector allows configuring specific responses for different
/// process IDs, making it easy to test code that depends on process
/// inspection without needing actual processes.
///
/// # Thread Safety
///
/// The mock inspector uses internal locking to be thread-safe,
/// satisfying the `Send + Sync` bounds of the `ProcessInspector` trait.
///
/// # Example
///
/// ```
/// use ah_proc_inspect::{MockProcessInspector, ProcessInspector, ProcessInfo, ProcessState};
/// use std::path::PathBuf;
/// use std::time::SystemTime;
///
/// let mut mock = MockProcessInspector::new();
///
/// // Configure a mock process
/// let info = ProcessInfo {
///     pid: 1234,
///     ppid: 1,
///     exe: PathBuf::from("/usr/bin/test"),
///     cmdline: vec!["test".to_string(), "--arg".to_string()],
///     state: ProcessState::Running,
///     cpu_percent: 5.0,
///     rss_bytes: 1024 * 1024,
///     start_time: SystemTime::UNIX_EPOCH,
/// };
/// mock.add_process(info);
///
/// // Use the mock
/// let result = mock.get_process_info(1234);
/// assert!(result.is_ok());
/// ```
#[derive(Debug, Default)]
pub struct MockProcessInspector {
    /// Configured process information keyed by PID.
    processes: Arc<Mutex<HashMap<u32, ProcessInfo>>>,

    /// Configured thread information keyed by PID.
    threads: Arc<Mutex<HashMap<u32, Vec<ThreadInfo>>>>,

    /// Configured file descriptor information keyed by PID.
    fds: Arc<Mutex<HashMap<u32, Vec<FdInfo>>>>,

    /// Configured process trees keyed by root PID.
    ///
    /// If a tree is not configured, `get_process_tree` will
    /// build one from the configured processes based on PPID.
    process_trees: Arc<Mutex<HashMap<u32, Vec<ProcessInfo>>>>,

    /// Errors to return for specific PIDs.
    ///
    /// If a PID is in this map, all operations on that PID will
    /// return the configured error.
    errors: Arc<Mutex<HashMap<u32, InspectError>>>,
}

impl MockProcessInspector {
    /// Creates a new empty mock inspector.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a process to the mock.
    ///
    /// Subsequent calls to `get_process_info` with this PID will
    /// return the configured information.
    pub fn add_process(&mut self, info: ProcessInfo) {
        if let Ok(mut processes) = self.processes.lock() {
            processes.insert(info.pid, info);
        }
    }

    /// Adds multiple processes to the mock.
    pub fn add_processes(&mut self, infos: impl IntoIterator<Item = ProcessInfo>) {
        if let Ok(mut processes) = self.processes.lock() {
            for info in infos {
                processes.insert(info.pid, info);
            }
        }
    }

    /// Sets the threads for a process.
    ///
    /// Subsequent calls to `enumerate_threads` with this PID will
    /// return the configured threads.
    pub fn set_threads(&mut self, pid: u32, threads: Vec<ThreadInfo>) {
        if let Ok(mut thread_map) = self.threads.lock() {
            thread_map.insert(pid, threads);
        }
    }

    /// Sets the file descriptors for a process.
    ///
    /// Subsequent calls to `enumerate_fds` with this PID will
    /// return the configured file descriptors.
    pub fn set_fds(&mut self, pid: u32, fds: Vec<FdInfo>) {
        if let Ok(mut fd_map) = self.fds.lock() {
            fd_map.insert(pid, fds);
        }
    }

    /// Sets a pre-configured process tree.
    ///
    /// If set, `get_process_tree` will return this exact tree
    /// instead of building one from the configured processes.
    pub fn set_process_tree(&mut self, root_pid: u32, tree: Vec<ProcessInfo>) {
        if let Ok(mut trees) = self.process_trees.lock() {
            trees.insert(root_pid, tree);
        }
    }

    /// Configures an error to be returned for a specific PID.
    ///
    /// All inspection operations on this PID will return the
    /// configured error until the error is cleared.
    pub fn set_error(&mut self, pid: u32, error: InspectError) {
        if let Ok(mut errors) = self.errors.lock() {
            errors.insert(pid, error);
        }
    }

    /// Clears a previously configured error for a PID.
    pub fn clear_error(&mut self, pid: u32) {
        if let Ok(mut errors) = self.errors.lock() {
            errors.remove(&pid);
        }
    }

    /// Clears all configured data from the mock.
    pub fn clear(&mut self) {
        if let Ok(mut processes) = self.processes.lock() {
            processes.clear();
        }
        if let Ok(mut threads) = self.threads.lock() {
            threads.clear();
        }
        if let Ok(mut fds) = self.fds.lock() {
            fds.clear();
        }
        if let Ok(mut trees) = self.process_trees.lock() {
            trees.clear();
        }
        if let Ok(mut errors) = self.errors.lock() {
            errors.clear();
        }
    }

    /// Checks if an error is configured for the given PID.
    ///
    /// Returns `Err` with the configured error if one exists,
    /// otherwise returns `Ok(())`.
    fn check_error(&self, pid: u32) -> Result<(), InspectError> {
        if let Ok(errors) = self.errors.lock() {
            if let Some(error) = errors.get(&pid) {
                return Err(error.clone());
            }
        }
        Ok(())
    }
}

impl ProcessInspector for MockProcessInspector {
    fn get_process_info(&self, pid: u32) -> Result<ProcessInfo, InspectError> {
        // Check for configured errors first
        self.check_error(pid)?;

        // Return configured process info
        if let Ok(processes) = self.processes.lock() {
            if let Some(info) = processes.get(&pid) {
                return Ok(info.clone());
            }
        }

        Err(InspectError::ProcessNotFound(pid))
    }

    fn enumerate_threads(&self, pid: u32) -> Result<Vec<ThreadInfo>, InspectError> {
        // Check for configured errors first
        self.check_error(pid)?;

        // Verify the process exists
        if let Ok(processes) = self.processes.lock() {
            if !processes.contains_key(&pid) {
                return Err(InspectError::ProcessNotFound(pid));
            }
        }

        // Return configured threads, or empty vector if none configured
        if let Ok(threads) = self.threads.lock() {
            if let Some(thread_list) = threads.get(&pid) {
                return Ok(thread_list.clone());
            }
        }

        // Default: return a single main thread
        Ok(vec![ThreadInfo::new(pid)])
    }

    fn enumerate_fds(&self, pid: u32) -> Result<Vec<FdInfo>, InspectError> {
        // Check for configured errors first
        self.check_error(pid)?;

        // Verify the process exists
        if let Ok(processes) = self.processes.lock() {
            if !processes.contains_key(&pid) {
                return Err(InspectError::ProcessNotFound(pid));
            }
        }

        // Return configured FDs, or empty vector if none configured
        if let Ok(fds) = self.fds.lock() {
            if let Some(fd_list) = fds.get(&pid) {
                return Ok(fd_list.clone());
            }
        }

        Ok(Vec::new())
    }

    fn get_process_tree(&self, pid: u32) -> Result<Vec<ProcessInfo>, InspectError> {
        // Check for configured errors first
        self.check_error(pid)?;

        // Return pre-configured tree if available
        if let Ok(trees) = self.process_trees.lock() {
            if let Some(tree) = trees.get(&pid) {
                return Ok(tree.clone());
            }
        }

        // Build tree from configured processes
        let processes = self
            .processes
            .lock()
            .map_err(|_| InspectError::IoError("lock poisoned".to_string()))?;

        // Find the root process
        let root = processes.get(&pid).ok_or(InspectError::ProcessNotFound(pid))?.clone();

        let mut result = vec![root];

        // Find all descendants (simple BFS)
        let mut to_visit: Vec<u32> = vec![pid];
        while let Some(current_pid) = to_visit.pop() {
            for (child_pid, child_info) in processes.iter() {
                if child_info.ppid == current_pid && *child_pid != current_pid {
                    result.push(child_info.clone());
                    to_visit.push(*child_pid);
                }
            }
        }

        Ok(result)
    }
}

impl Clone for MockProcessInspector {
    fn clone(&self) -> Self {
        Self {
            processes: Arc::clone(&self.processes),
            threads: Arc::clone(&self.threads),
            fds: Arc::clone(&self.fds),
            process_trees: Arc::clone(&self.process_trees),
            errors: Arc::clone(&self.errors),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::types::{FdType, ProcessState};
    use std::path::PathBuf;
    use std::time::SystemTime;

    fn create_test_process(pid: u32, ppid: u32) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid,
            exe: PathBuf::from(format!("/usr/bin/proc{}", pid)),
            cmdline: vec![format!("proc{}", pid)],
            state: ProcessState::Running,
            cpu_percent: 1.0,
            rss_bytes: 1024,
            start_time: SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn test_mock_get_process_info() {
        let mut mock = MockProcessInspector::new();
        let info = create_test_process(1234, 1);
        mock.add_process(info.clone());

        let result = mock.get_process_info(1234);
        assert!(result.is_ok());
        assert_eq!(result.as_ref().map(|p| p.pid), Ok(1234));

        // Non-existent process should return error
        let result = mock.get_process_info(9999);
        assert!(matches!(result, Err(InspectError::ProcessNotFound(9999))));
    }

    #[test]
    fn test_mock_enumerate_threads() {
        let mut mock = MockProcessInspector::new();
        mock.add_process(create_test_process(1234, 1));

        let thread1 = ThreadInfo::new(1234);
        let thread2 = ThreadInfo::new(1235);
        mock.set_threads(1234, vec![thread1, thread2]);

        let result = mock.enumerate_threads(1234);
        assert!(result.is_ok());
        let threads = result.ok();
        assert_eq!(threads.as_ref().map(|t| t.len()), Some(2));

        // Default behavior (no threads configured) returns main thread
        mock.add_process(create_test_process(5678, 1));
        let result = mock.enumerate_threads(5678);
        assert!(result.is_ok());
        assert_eq!(result.ok().as_ref().map(|t| t.len()), Some(1));
    }

    #[test]
    fn test_mock_enumerate_fds() {
        let mut mock = MockProcessInspector::new();
        mock.add_process(create_test_process(1234, 1));

        let fd1 = FdInfo::file(0, "/dev/null");
        let fd2 = FdInfo::new(3, FdType::Pipe);
        mock.set_fds(1234, vec![fd1, fd2]);

        let result = mock.enumerate_fds(1234);
        assert!(result.is_ok());
        let fds = result.unwrap();
        assert_eq!(fds.len(), 2);

        // Default behavior returns empty vector
        mock.add_process(create_test_process(5678, 1));
        let result = mock.enumerate_fds(5678);
        assert!(result.is_ok());
        assert!(result.map(|f| f.is_empty()).unwrap_or(false));
    }

    #[test]
    fn test_mock_process_tree() {
        let mut mock = MockProcessInspector::new();

        // Create a process tree:
        // 1 (init)
        //   -> 100 (parent)
        //      -> 101 (child1)
        //      -> 102 (child2)
        //         -> 103 (grandchild)
        mock.add_process(create_test_process(1, 0));
        mock.add_process(create_test_process(100, 1));
        mock.add_process(create_test_process(101, 100));
        mock.add_process(create_test_process(102, 100));
        mock.add_process(create_test_process(103, 102));

        let result = mock.get_process_tree(100);
        assert!(result.is_ok());

        let tree = result.ok();
        assert_eq!(tree.as_ref().map(|t| t.len()), Some(4)); // 100, 101, 102, 103

        // First element should be the root
        assert_eq!(
            tree.as_ref().and_then(|t| t.first().map(|p| p.pid)),
            Some(100)
        );
    }

    #[test]
    fn test_mock_configured_error() {
        let mut mock = MockProcessInspector::new();
        mock.add_process(create_test_process(1234, 1));
        mock.set_error(1234, InspectError::PermissionDenied("test".to_string()));

        // All operations should return the configured error
        assert!(matches!(
            mock.get_process_info(1234),
            Err(InspectError::PermissionDenied(_))
        ));
        assert!(matches!(
            mock.enumerate_threads(1234),
            Err(InspectError::PermissionDenied(_))
        ));
        assert!(matches!(
            mock.enumerate_fds(1234),
            Err(InspectError::PermissionDenied(_))
        ));
        assert!(matches!(
            mock.get_process_tree(1234),
            Err(InspectError::PermissionDenied(_))
        ));

        // Clear the error
        mock.clear_error(1234);
        assert!(mock.get_process_info(1234).is_ok());
    }

    #[test]
    fn test_mock_clear() {
        let mut mock = MockProcessInspector::new();
        mock.add_process(create_test_process(1234, 1));
        mock.set_threads(1234, vec![ThreadInfo::new(1234)]);
        mock.set_fds(1234, vec![FdInfo::file(0, "/dev/null")]);
        mock.set_error(5678, InspectError::ProcessNotFound(5678));

        mock.clear();

        // All data should be cleared
        assert!(matches!(
            mock.get_process_info(1234),
            Err(InspectError::ProcessNotFound(1234))
        ));
    }

    #[test]
    fn test_mock_clone_shares_state() {
        let mut mock = MockProcessInspector::new();
        mock.add_process(create_test_process(1234, 1));

        let mock_clone = mock.clone();

        // Both should see the same data
        assert!(mock.get_process_info(1234).is_ok());
        assert!(mock_clone.get_process_info(1234).is_ok());

        // Adding to one affects both (shared state via Arc)
        mock.add_process(create_test_process(5678, 1));
        assert!(mock_clone.get_process_info(5678).is_ok());
    }

    #[test]
    fn test_mock_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<MockProcessInspector>();
    }
}
