// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core traits for process inspection.
//!
//! This module defines the `ProcessInspector` trait that provides a
//! platform-agnostic interface for inspecting processes, their threads,
//! and their file descriptors.

use crate::error::InspectError;
use crate::types::{FdInfo, ProcessInfo, ThreadInfo};

/// A trait for inspecting processes on the current system.
///
/// Implementations of this trait provide platform-specific functionality
/// for gathering information about running processes. The trait is designed
/// to be `Send + Sync` to allow use in concurrent contexts.
///
/// # Platform Support
///
/// - **Linux**: Can be implemented using the `/proc` filesystem.
/// - **macOS**: Can be implemented using `libproc` and related APIs.
/// - **Windows**: Can be implemented using the Windows API (future).
///
/// # Example
///
/// ```ignore
/// use ah_proc_inspect::{ProcessInspector, ProcessInfo};
///
/// fn inspect_current_process(inspector: &impl ProcessInspector) -> Result<(), InspectError> {
///     let pid = std::process::id();
///     let info = inspector.get_process_info(pid)?;
///     println!("Process: {} (PID {})", info.name(), info.pid);
///     Ok(())
/// }
/// ```
pub trait ProcessInspector: Send + Sync {
    /// Gets information about a specific process.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to inspect.
    ///
    /// # Returns
    ///
    /// Returns `Ok(ProcessInfo)` with details about the process, or an
    /// `Err(InspectError)` if the process could not be inspected.
    ///
    /// # Errors
    ///
    /// - `InspectError::ProcessNotFound` - The process does not exist.
    /// - `InspectError::PermissionDenied` - Insufficient permissions.
    /// - `InspectError::ProcessExited` - The process exited during inspection.
    fn get_process_info(&self, pid: u32) -> Result<ProcessInfo, InspectError>;

    /// Enumerates all threads belonging to a process.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID whose threads should be enumerated.
    ///
    /// # Returns
    ///
    /// Returns `Ok(Vec<ThreadInfo>)` with information about each thread,
    /// or an `Err(InspectError)` if the threads could not be enumerated.
    ///
    /// # Notes
    ///
    /// - On Linux, this reads from `/proc/[pid]/task/`.
    /// - The main thread will have a TID equal to the PID.
    /// - The number of threads can change while this method executes.
    fn enumerate_threads(&self, pid: u32) -> Result<Vec<ThreadInfo>, InspectError>;

    /// Enumerates all file descriptors opened by a process.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID whose file descriptors should be enumerated.
    ///
    /// # Returns
    ///
    /// Returns `Ok(Vec<FdInfo>)` with information about each file descriptor,
    /// or an `Err(InspectError)` if the file descriptors could not be enumerated.
    ///
    /// # Notes
    ///
    /// - On Linux, this reads from `/proc/[pid]/fd/` and `/proc/[pid]/fdinfo/`.
    /// - Some file descriptors may not be readable due to permissions.
    /// - The set of file descriptors can change while this method executes.
    fn enumerate_fds(&self, pid: u32) -> Result<Vec<FdInfo>, InspectError>;

    /// Gets the process tree rooted at a specific process.
    ///
    /// This method returns the specified process and all of its descendants
    /// (children, grandchildren, etc.).
    ///
    /// # Arguments
    ///
    /// * `pid` - The root process ID of the tree to inspect.
    ///
    /// # Returns
    ///
    /// Returns `Ok(Vec<ProcessInfo>)` containing the root process first,
    /// followed by all descendants in no particular order. Returns
    /// `Err(InspectError)` if the process tree could not be enumerated.
    ///
    /// # Notes
    ///
    /// - The root process (with the given PID) is always the first element.
    /// - The order of descendants is implementation-defined.
    /// - Child processes may exit while this method executes; such processes
    ///   may or may not be included in the result.
    fn get_process_tree(&self, pid: u32) -> Result<Vec<ProcessInfo>, InspectError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test that the trait is object-safe
    fn _assert_object_safety(_: &dyn ProcessInspector) {}

    // Test that trait bounds are satisfied
    fn _assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn test_trait_bounds() {
        // This test ensures the trait can be used as a trait object
        // and satisfies Send + Sync requirements
        fn check_bounds<T: ProcessInspector>() {
            _assert_send_sync::<T>();
        }

        // The test compiles if the bounds are correct
        // We don't actually call check_bounds because we need a concrete type
        let _ = check_bounds::<crate::mock::MockProcessInspector>;
    }
}
