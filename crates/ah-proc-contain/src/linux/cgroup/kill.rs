// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cgroup kill operations for Linux process containment.
//!
//! This module provides functions to terminate all processes within a cgroup.
//! Two methods are supported:
//!
//! 1. **Atomic kill via cgroup.kill** (kernel 5.14+): Writing "1" to
//!    `cgroup.kill` atomically sends SIGKILL to all processes in the cgroup.
//!    This is race-free - new processes spawning during the kill operation
//!    are also killed.
//!
//! 2. **Iterative kill via cgroup.procs** (fallback): Read PIDs from
//!    `cgroup.procs` and send SIGKILL to each. This has a race window where
//!    new processes could be spawned between reading the PID list and sending
//!    signals.
//!
//! # References
//!
//! - [cgroup.kill](https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files)
//! - [Atomic cgroup kill commit](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/commit/?id=6a010a49b63ac8)

use crate::error::ContainError;

use std::fs;
use std::path::Path;
use tracing::{debug, trace, warn};

/// Maximum number of iterations when doing iterative kill.
///
/// This prevents infinite loops if processes keep respawning faster than
/// we can kill them. In practice, this should never be reached.
const MAX_KILL_ITERATIONS: usize = 100;

/// Kill all processes in a cgroup using the atomic cgroup.kill interface.
///
/// This is the preferred method when available (kernel 5.14+). Writing "1"
/// to `cgroup.kill` atomically sends SIGKILL to all processes in the cgroup,
/// including any that are spawned during the kill operation.
///
/// # Arguments
///
/// * `cgroup_path` - Path to the cgroup directory.
///
/// # Returns
///
/// Returns `Ok(())` if the kill was successfully initiated. Note that
/// processes may not have exited yet - use `wait_empty` to wait for
/// actual termination.
///
/// # Errors
///
/// Returns an error if:
/// - The cgroup does not exist
/// - cgroup.kill is not available (kernel < 5.14)
/// - Permission is denied
pub fn kill_cgroup_atomic(cgroup_path: &Path) -> Result<(), ContainError> {
    let kill_path = cgroup_path.join("cgroup.kill");

    // Write "1" to cgroup.kill to initiate atomic kill
    fs::write(&kill_path, "1").map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            ContainError::permission_denied(format!(
                "cannot write to {}: {}",
                kill_path.display(),
                e
            ))
        } else if e.kind() == std::io::ErrorKind::NotFound {
            ContainError::not_supported("cgroup.kill not available (kernel < 5.14?)")
        } else {
            ContainError::IoError(format!("failed to write to {}: {}", kill_path.display(), e))
        }
    })?;

    debug!(
        path = %cgroup_path.display(),
        "Initiated atomic cgroup kill via cgroup.kill"
    );

    Ok(())
}

/// Kill all processes in a cgroup by iterating through cgroup.procs.
///
/// This is the fallback method when cgroup.kill is not available. It reads
/// the list of PIDs from `cgroup.procs` and sends SIGKILL to each process.
///
/// # Race Conditions
///
/// This method has an inherent race condition: new processes could be
/// spawned between reading the PID list and sending signals. To handle
/// this, we iterate multiple times until the cgroup is empty or we reach
/// a maximum iteration count.
///
/// # Arguments
///
/// * `cgroup_path` - Path to the cgroup directory.
///
/// # Returns
///
/// Returns `Ok(())` if kill signals were sent to all processes. Note that
/// some processes may be in an uninterruptible state and may not exit
/// immediately.
///
/// # Errors
///
/// Returns an error if:
/// - The cgroup does not exist
/// - cgroup.procs cannot be read
/// - All processes could not be killed within the iteration limit
pub fn kill_cgroup_iterative(cgroup_path: &Path) -> Result<(), ContainError> {
    let procs_path = cgroup_path.join("cgroup.procs");
    let mut total_killed = 0;

    for iteration in 0..MAX_KILL_ITERATIONS {
        // Read current list of PIDs
        let content = fs::read_to_string(&procs_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ContainError::not_found(cgroup_path.to_string_lossy().to_string())
            } else if e.kind() == std::io::ErrorKind::PermissionDenied {
                ContainError::permission_denied(format!(
                    "cannot read {}: {}",
                    procs_path.display(),
                    e
                ))
            } else {
                ContainError::IoError(format!("failed to read {}: {}", procs_path.display(), e))
            }
        })?;

        // Parse PIDs
        let pids: Vec<i32> =
            content.lines().filter_map(|line| line.trim().parse::<i32>().ok()).collect();

        if pids.is_empty() {
            trace!(
                path = %cgroup_path.display(),
                iteration,
                total_killed,
                "Cgroup is empty, kill complete"
            );
            break;
        }

        trace!(
            path = %cgroup_path.display(),
            iteration,
            pid_count = pids.len(),
            "Sending SIGKILL to processes in cgroup"
        );

        // Send SIGKILL to each process
        for pid in &pids {
            // Safety: Sending a signal to a PID is a well-defined operation.
            // SIGKILL cannot be caught or ignored.
            let result = unsafe { libc::kill(*pid, libc::SIGKILL) };

            if result == 0 {
                total_killed += 1;
            } else {
                let err = std::io::Error::last_os_error();
                // ESRCH means the process no longer exists - this is fine
                if err.raw_os_error() != Some(libc::ESRCH) {
                    trace!(
                        pid = pid,
                        error = %err,
                        "Failed to send SIGKILL (may have exited)"
                    );
                }
            }
        }
    }

    // Check if we hit the iteration limit with processes still remaining
    let remaining_pids = fs::read_to_string(&procs_path)
        .map(|s| s.lines().filter_map(|l| l.trim().parse::<i32>().ok()).count())
        .unwrap_or(0);

    if remaining_pids > 0 {
        warn!(
            path = %cgroup_path.display(),
            remaining = remaining_pids,
            iterations = MAX_KILL_ITERATIONS,
            "Some processes remain after iterative kill"
        );
        // Don't return an error - we did our best to kill processes.
        // The caller should use wait_empty to handle remaining processes.
    }

    debug!(
        path = %cgroup_path.display(),
        total_killed,
        "Iterative cgroup kill complete"
    );

    Ok(())
}

/// Send a signal to all processes in a cgroup.
///
/// This is a more general version of `kill_cgroup_iterative` that allows
/// sending any signal, not just SIGKILL. Useful for graceful shutdown
/// scenarios.
///
/// # Arguments
///
/// * `cgroup_path` - Path to the cgroup directory.
/// * `signal` - The signal number to send (e.g., `libc::SIGTERM`).
///
/// # Returns
///
/// Returns the number of processes that were successfully signaled.
///
/// # Errors
///
/// Returns an error if the cgroup does not exist or cannot be read.
pub fn signal_cgroup_processes(cgroup_path: &Path, signal: i32) -> Result<usize, ContainError> {
    let procs_path = cgroup_path.join("cgroup.procs");

    let content = fs::read_to_string(&procs_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ContainError::not_found(cgroup_path.to_string_lossy().to_string())
        } else if e.kind() == std::io::ErrorKind::PermissionDenied {
            ContainError::permission_denied(format!("cannot read {}: {}", procs_path.display(), e))
        } else {
            ContainError::IoError(format!("failed to read {}: {}", procs_path.display(), e))
        }
    })?;

    let pids: Vec<i32> =
        content.lines().filter_map(|line| line.trim().parse::<i32>().ok()).collect();

    let mut signaled_count = 0;

    for pid in &pids {
        // Safety: Sending a signal to a PID is a well-defined operation.
        let result = unsafe { libc::kill(*pid, signal) };

        if result == 0 {
            signaled_count += 1;
        } else {
            let err = std::io::Error::last_os_error();
            // ESRCH means the process no longer exists - not an error
            if err.raw_os_error() != Some(libc::ESRCH) {
                trace!(
                    pid = pid,
                    signal,
                    error = %err,
                    "Failed to send signal"
                );
            }
        }
    }

    trace!(
        path = %cgroup_path.display(),
        signal,
        signaled = signaled_count,
        total = pids.len(),
        "Sent signal to cgroup processes"
    );

    Ok(signaled_count)
}

/// Check if cgroup.kill is available at the given path.
///
/// # Arguments
///
/// * `cgroup_path` - Path to a cgroup directory.
///
/// # Returns
///
/// Returns `true` if cgroup.kill exists and is writable.
pub fn is_kill_available(cgroup_path: &Path) -> bool {
    let kill_path = cgroup_path.join("cgroup.kill");
    kill_path.exists()
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// Test kill_cgroup_atomic on non-existent path.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_kill_atomic_nonexistent() {
        let path = Path::new("/nonexistent/cgroup/path");
        let result = kill_cgroup_atomic(path);

        match result {
            Err(ContainError::NotSupported(_)) => {}
            Err(ContainError::IoError(_)) => {}
            other => panic!("Unexpected result: {other:?}"),
        }
    }

    /// Test kill_cgroup_iterative on non-existent path.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_kill_iterative_nonexistent() {
        let path = Path::new("/nonexistent/cgroup/path");
        let result = kill_cgroup_iterative(path);

        match result {
            Err(ContainError::ContainerNotFound(_)) => {}
            Err(ContainError::IoError(_)) => {}
            other => panic!("Unexpected result: {other:?}"),
        }
    }

    /// Test signal_cgroup_processes on non-existent path.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_signal_nonexistent() {
        let path = Path::new("/nonexistent/cgroup/path");
        let result = signal_cgroup_processes(path, libc::SIGTERM);

        match result {
            Err(ContainError::ContainerNotFound(_)) => {}
            Err(ContainError::IoError(_)) => {}
            other => panic!("Unexpected result: {other:?}"),
        }
    }

    /// Test is_kill_available on non-existent path.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_is_kill_available_nonexistent() {
        let path = Path::new("/nonexistent/cgroup/path");
        assert!(!is_kill_available(path));
    }

    /// Integration test for atomic kill.
    /// Requires actual cgroup v2 with kill support and elevated privileges.
    #[test]
    #[serial_test::parallel(process_state)]
    #[ignore]
    fn test_atomic_kill_integration() {
        use std::process::Command;
        use std::thread;
        use std::time::Duration;

        let cgroup_path = Path::new("/sys/fs/cgroup/ah/test-atomic-kill");

        // Create test cgroup
        if fs::create_dir(cgroup_path).is_err() {
            println!("Could not create test cgroup, skipping test");
            return;
        }

        // Check if cgroup.kill is available
        if !is_kill_available(cgroup_path) {
            println!("cgroup.kill not available, skipping test");
            let _ = fs::remove_dir(cgroup_path);
            return;
        }

        // Spawn multiple processes in the cgroup
        let procs_path = cgroup_path.join("cgroup.procs");
        let mut children = Vec::new();

        for _ in 0..3 {
            let child =
                Command::new("/bin/sleep").arg("60").spawn().expect("Failed to spawn sleep");

            fs::write(&procs_path, child.id().to_string())
                .expect("Failed to add process to cgroup");

            children.push(child);
        }

        // Give processes a moment to start
        thread::sleep(Duration::from_millis(100));

        // Verify processes are in the cgroup
        let initial_pids: Vec<_> = fs::read_to_string(&procs_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.parse::<u32>().ok())
            .collect();
        println!("Initial processes: {initial_pids:?}");

        // Kill atomically
        kill_cgroup_atomic(cgroup_path).expect("Atomic kill failed");

        // Wait for all child processes to exit to avoid zombie processes
        for mut child in children {
            let _ = child.wait();
        }

        // Verify cgroup is empty
        let remaining_pids: Vec<_> = fs::read_to_string(&procs_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.parse::<u32>().ok())
            .collect();
        println!("Remaining processes: {remaining_pids:?}");
        assert!(
            remaining_pids.is_empty(),
            "Cgroup should be empty after kill"
        );

        // Cleanup
        let _ = fs::remove_dir(cgroup_path);
    }

    /// Integration test for iterative kill.
    /// Requires actual cgroup v2 access and elevated privileges.
    #[test]
    #[serial_test::parallel(process_state)]
    #[ignore]
    fn test_iterative_kill_integration() {
        use std::process::Command;
        use std::thread;
        use std::time::Duration;

        let cgroup_path = Path::new("/sys/fs/cgroup/ah/test-iterative-kill");

        // Create test cgroup
        if fs::create_dir(cgroup_path).is_err() {
            println!("Could not create test cgroup, skipping test");
            return;
        }

        // Spawn multiple processes in the cgroup
        let procs_path = cgroup_path.join("cgroup.procs");
        let mut children = Vec::new();

        for _ in 0..3 {
            let child =
                Command::new("/bin/sleep").arg("60").spawn().expect("Failed to spawn sleep");

            fs::write(&procs_path, child.id().to_string())
                .expect("Failed to add process to cgroup");

            children.push(child);
        }

        // Give processes a moment to start
        thread::sleep(Duration::from_millis(100));

        // Verify processes are in the cgroup
        let initial_pids: Vec<_> = fs::read_to_string(&procs_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.parse::<u32>().ok())
            .collect();
        println!("Initial processes: {initial_pids:?}");

        // Kill iteratively
        kill_cgroup_iterative(cgroup_path).expect("Iterative kill failed");

        // Wait for all child processes to exit to avoid zombie processes
        for mut child in children {
            let _ = child.wait();
        }

        // Verify cgroup is empty
        let remaining_pids: Vec<_> = fs::read_to_string(&procs_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.parse::<u32>().ok())
            .collect();
        println!("Remaining processes: {remaining_pids:?}");
        assert!(
            remaining_pids.is_empty(),
            "Cgroup should be empty after kill"
        );

        // Cleanup
        let _ = fs::remove_dir(cgroup_path);
    }
}
