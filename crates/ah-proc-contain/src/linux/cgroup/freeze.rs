// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cgroup freeze/thaw operations for Linux process containment.
//!
//! This module provides functions to atomically freeze and thaw all processes
//! within a cgroup using the cgroup v2 freezer controller (kernel 5.2+).
//!
//! # How Freezing Works
//!
//! When a cgroup is frozen:
//! - All processes in the cgroup are put into an uninterruptible sleep state
//! - No code executes in the frozen processes
//! - The processes remain in memory with their state preserved
//! - New processes spawned into the cgroup are immediately frozen
//!
//! The freeze operation is atomic at the kernel level - there's no window
//! where some processes are frozen and others are not.
//!
//! # cgroup.freeze Interface
//!
//! - Write "1" to `cgroup.freeze` to initiate freeze
//! - Write "0" to `cgroup.freeze` to initiate thaw
//! - Read `cgroup.events` for "frozen 1" to confirm freeze complete
//! - The `frozen` field transitions: 0 -> 1 when all processes are frozen
//!
//! # References
//!
//! - [cgroup v2 freezer](https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files)

use crate::error::ContainError;

use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, trace, warn};

/// Default timeout for freeze operations.
const FREEZE_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval when waiting for freeze to complete.
const FREEZE_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Freeze all processes in a cgroup.
///
/// This function initiates a freeze operation on the specified cgroup and
/// waits for the freeze to complete. Freezing suspends all process execution
/// atomically.
///
/// # Arguments
///
/// * `cgroup_path` - Path to the cgroup directory.
///
/// # Returns
///
/// Returns `Ok(())` when all processes are frozen.
///
/// # Errors
///
/// Returns an error if:
/// - The cgroup does not exist
/// - cgroup.freeze is not available (kernel < 5.2)
/// - Permission is denied
/// - The freeze times out
pub fn freeze_cgroup(cgroup_path: &Path) -> Result<(), ContainError> {
    freeze_cgroup_with_timeout(cgroup_path, FREEZE_TIMEOUT)
}

/// Freeze all processes in a cgroup with a custom timeout.
///
/// # Arguments
///
/// * `cgroup_path` - Path to the cgroup directory.
/// * `timeout` - Maximum time to wait for the freeze to complete.
///
/// # Returns
///
/// Returns `Ok(())` when all processes are frozen.
pub fn freeze_cgroup_with_timeout(
    cgroup_path: &Path,
    timeout: Duration,
) -> Result<(), ContainError> {
    let freeze_path = cgroup_path.join("cgroup.freeze");

    // Write "1" to cgroup.freeze to initiate the freeze
    fs::write(&freeze_path, "1").map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            ContainError::permission_denied(format!(
                "cannot write to {}: {}",
                freeze_path.display(),
                e
            ))
        } else if e.kind() == std::io::ErrorKind::NotFound {
            ContainError::FreezeNotSupported
        } else {
            ContainError::IoError(format!(
                "failed to write to {}: {}",
                freeze_path.display(),
                e
            ))
        }
    })?;

    debug!(path = %cgroup_path.display(), "Initiated cgroup freeze");

    // Wait for the freeze to complete by polling cgroup.events
    wait_for_frozen_state(cgroup_path, true, timeout)?;

    debug!(path = %cgroup_path.display(), "Cgroup freeze complete");

    Ok(())
}

/// Thaw (resume) all processes in a cgroup.
///
/// This function thaws a previously frozen cgroup, allowing processes to
/// resume execution.
///
/// # Arguments
///
/// * `cgroup_path` - Path to the cgroup directory.
///
/// # Returns
///
/// Returns `Ok(())` when all processes have been thawed. Thawing a cgroup
/// that is not frozen is a no-op and succeeds.
///
/// # Errors
///
/// Returns an error if:
/// - The cgroup does not exist
/// - cgroup.freeze is not available (kernel < 5.2)
/// - Permission is denied
pub fn thaw_cgroup(cgroup_path: &Path) -> Result<(), ContainError> {
    thaw_cgroup_with_timeout(cgroup_path, FREEZE_TIMEOUT)
}

/// Thaw all processes in a cgroup with a custom timeout.
///
/// # Arguments
///
/// * `cgroup_path` - Path to the cgroup directory.
/// * `timeout` - Maximum time to wait for the thaw to complete.
///
/// # Returns
///
/// Returns `Ok(())` when all processes have been thawed.
pub fn thaw_cgroup_with_timeout(cgroup_path: &Path, timeout: Duration) -> Result<(), ContainError> {
    let freeze_path = cgroup_path.join("cgroup.freeze");

    // Write "0" to cgroup.freeze to initiate the thaw
    fs::write(&freeze_path, "0").map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            ContainError::permission_denied(format!(
                "cannot write to {}: {}",
                freeze_path.display(),
                e
            ))
        } else if e.kind() == std::io::ErrorKind::NotFound {
            ContainError::FreezeNotSupported
        } else {
            ContainError::IoError(format!(
                "failed to write to {}: {}",
                freeze_path.display(),
                e
            ))
        }
    })?;

    debug!(path = %cgroup_path.display(), "Initiated cgroup thaw");

    // Wait for the thaw to complete
    wait_for_frozen_state(cgroup_path, false, timeout)?;

    debug!(path = %cgroup_path.display(), "Cgroup thaw complete");

    Ok(())
}

/// Wait for the cgroup to reach a specific frozen state.
///
/// This function polls `cgroup.events` until the `frozen` field matches
/// the expected state or the timeout expires.
///
/// # Arguments
///
/// * `cgroup_path` - Path to the cgroup directory.
/// * `expected_frozen` - `true` to wait for frozen, `false` for thawed.
/// * `timeout` - Maximum time to wait.
///
/// # Returns
///
/// Returns `Ok(())` when the expected state is reached.
fn wait_for_frozen_state(
    cgroup_path: &Path,
    expected_frozen: bool,
    timeout: Duration,
) -> Result<(), ContainError> {
    let events_path = cgroup_path.join("cgroup.events");
    let deadline = Instant::now() + timeout;
    let expected_value = if expected_frozen { 1 } else { 0 };

    loop {
        // Read current state from cgroup.events
        let events = fs::read_to_string(&events_path).map_err(|e| {
            ContainError::IoError(format!("failed to read {}: {}", events_path.display(), e))
        })?;

        // Parse the frozen state
        // cgroup.events contains lines like:
        // populated 1
        // frozen 0
        if let Some(frozen_value) = parse_frozen_state(&events) {
            if frozen_value == expected_value {
                trace!(
                    path = %cgroup_path.display(),
                    frozen = frozen_value,
                    "Reached expected frozen state"
                );
                return Ok(());
            }
            trace!(
                path = %cgroup_path.display(),
                frozen = frozen_value,
                expected = expected_value,
                "Waiting for frozen state change"
            );
        }

        // Check for timeout
        if Instant::now() >= deadline {
            warn!(
                path = %cgroup_path.display(),
                expected_frozen,
                "Timeout waiting for frozen state"
            );
            return Err(ContainError::Timeout);
        }

        // Sleep before next poll
        thread::sleep(FREEZE_POLL_INTERVAL);
    }
}

/// Parse the frozen state from cgroup.events content.
///
/// # Arguments
///
/// * `events` - Content of cgroup.events file.
///
/// # Returns
///
/// Returns `Some(value)` where value is 0 (thawed) or 1 (frozen),
/// or `None` if the frozen line is not found.
fn parse_frozen_state(events: &str) -> Option<u8> {
    for line in events.lines() {
        let line = line.trim();
        if line.starts_with("frozen ") {
            if let Some(value_str) = line.strip_prefix("frozen ") {
                if let Ok(value) = value_str.trim().parse::<u8>() {
                    return Some(value);
                }
            }
        }
    }
    None
}

/// Check if a cgroup is currently frozen.
///
/// # Arguments
///
/// * `cgroup_path` - Path to the cgroup directory.
///
/// # Returns
///
/// Returns `Ok(true)` if frozen, `Ok(false)` if thawed or freeze not supported.
pub fn is_frozen(cgroup_path: &Path) -> Result<bool, ContainError> {
    let events_path = cgroup_path.join("cgroup.events");

    let events = match fs::read_to_string(&events_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // cgroup.events not found means freeze not supported or cgroup gone
            return Ok(false);
        }
        Err(e) => {
            return Err(ContainError::IoError(format!(
                "failed to read {}: {}",
                events_path.display(),
                e
            )));
        }
    };

    // Parse frozen state
    let frozen = parse_frozen_state(&events).unwrap_or(0) == 1;

    Ok(frozen)
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// Test parsing frozen state from cgroup.events.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_parse_frozen_state() {
        // Typical cgroup.events content when thawed
        let events_thawed = "populated 1\nfrozen 0\n";
        assert_eq!(parse_frozen_state(events_thawed), Some(0));

        // Typical cgroup.events content when frozen
        let events_frozen = "populated 1\nfrozen 1\n";
        assert_eq!(parse_frozen_state(events_frozen), Some(1));

        // No frozen line (older kernel or different cgroup)
        let events_no_frozen = "populated 1\n";
        assert_eq!(parse_frozen_state(events_no_frozen), None);

        // Extra whitespace
        let events_whitespace = "  populated 1  \n  frozen 1  \n";
        assert_eq!(parse_frozen_state(events_whitespace), Some(1));

        // Invalid frozen value (should return None for non-parseable)
        let events_invalid = "populated 1\nfrozen invalid\n";
        assert_eq!(parse_frozen_state(events_invalid), None);
    }

    /// Test freeze_cgroup on non-existent path returns appropriate error.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_freeze_nonexistent() {
        let path = Path::new("/nonexistent/cgroup/path");
        let result = freeze_cgroup(path);

        // Should fail with FreezeNotSupported (NotFound maps to this)
        match result {
            Err(ContainError::FreezeNotSupported) => {}
            Err(ContainError::IoError(_)) => {}
            other => panic!("Unexpected result: {other:?}"),
        }
    }

    /// Test thaw_cgroup on non-existent path returns appropriate error.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_thaw_nonexistent() {
        let path = Path::new("/nonexistent/cgroup/path");
        let result = thaw_cgroup(path);

        match result {
            Err(ContainError::FreezeNotSupported) => {}
            Err(ContainError::IoError(_)) => {}
            other => panic!("Unexpected result: {other:?}"),
        }
    }

    /// Test is_frozen on non-existent path.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_is_frozen_nonexistent() {
        let path = Path::new("/nonexistent/cgroup/path");
        let result = is_frozen(path);

        // Should return Ok(false) since cgroup.events won't be found
        assert_eq!(result.ok(), Some(false));
    }

    /// Integration test for freeze/thaw operations.
    /// Requires actual cgroup v2 with freeze support and elevated privileges.
    #[test]
    #[serial_test::parallel(process_state)]
    #[ignore]
    fn test_freeze_thaw_integration() {
        use std::process::Command;

        let cgroup_path = Path::new("/sys/fs/cgroup/ah/test-freeze");

        // Create test cgroup
        if fs::create_dir(cgroup_path).is_err() {
            println!("Could not create test cgroup, skipping test");
            return;
        }

        // Spawn a process in the cgroup
        let procs_path = cgroup_path.join("cgroup.procs");
        let mut child =
            Command::new("/bin/sleep").arg("60").spawn().expect("Failed to spawn sleep");
        let child_pid = child.id() as i32;

        // Add process to cgroup
        fs::write(&procs_path, child.id().to_string()).expect("Failed to add process to cgroup");

        // Test freeze
        match freeze_cgroup_with_timeout(cgroup_path, Duration::from_secs(2)) {
            Ok(()) => {
                println!("Freeze succeeded");
                assert!(is_frozen(cgroup_path).unwrap_or(false));
            }
            Err(ContainError::FreezeNotSupported) => {
                println!("Freeze not supported, skipping test");
                // Kill process and cleanup
                unsafe {
                    libc::kill(child_pid, libc::SIGKILL);
                }
                let _ = child.wait();
                let _ = fs::remove_dir(cgroup_path);
                return;
            }
            Err(e) => {
                panic!("Unexpected freeze error: {e}");
            }
        }

        // Test thaw
        thaw_cgroup_with_timeout(cgroup_path, Duration::from_secs(2)).expect("Thaw failed");
        println!("Thaw succeeded");
        assert!(!is_frozen(cgroup_path).unwrap_or(true));

        // Cleanup
        unsafe {
            libc::kill(child_pid, libc::SIGKILL);
        }
        let _ = child.wait();
        thread::sleep(Duration::from_millis(100));
        let _ = fs::remove_dir(cgroup_path);
    }
}
