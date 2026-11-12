// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux cgroup v2-based process containment.
//!
//! This module provides process containment using Linux cgroup v2 (unified
//! hierarchy). It supports atomic freeze/thaw and kill operations when the
//! kernel provides the necessary interfaces.
//!
//! # Kernel Requirements
//!
//! | Feature                    | Minimum Kernel |
//! | -------------------------- | -------------- |
//! | cgroup v2 basic            | 4.5            |
//! | cgroup.freeze              | 5.2            |
//! | clone3 + CLONE_INTO_CGROUP | 5.7            |
//! | cgroup.kill                | 5.14           |
//!
//! # Architecture
//!
//! - [`detect`]: Capability detection for cgroup v2 features
//! - [`container`]: The main [`CgroupContainer`] implementation
//! - [`spawn`]: Process spawning within cgroups
//! - [`freeze`]: Freeze/thaw operations
//! - [`kill`]: Kill operations (atomic and iterative)
//!
//! # Usage
//!
//! ```ignore
//! use ah_proc_contain::linux::CgroupContainer;
//! use ah_proc_contain::ProcessContainer;
//! use std::process::Command;
//!
//! // Create a container with auto-detected capabilities
//! let container = CgroupContainer::new_with_detection()?;
//! println!("Containment tier: {:?}", container.tier());
//!
//! // Spawn a process within containment
//! let mut cmd = Command::new("/bin/sleep");
//! cmd.arg("10");
//! let contained = container.spawn(&cmd)?;
//!
//! // Freeze all processes (if supported)
//! contained.freeze()?;
//!
//! // Kill all processes
//! contained.kill()?;
//!
//! // Wait for processes to exit
//! use std::time::Duration;
//! contained.wait_empty(Duration::from_secs(5))?;
//! ```
//!
//! # References
//!
//! - [cgroup v2 Documentation](https://docs.kernel.org/admin-guide/cgroup-v2.html)
//! - [Control Group v2](https://www.kernel.org/doc/Documentation/cgroup-v2.txt)

pub mod adopt;
pub mod container;
pub mod detect;
pub mod freeze;
pub mod kill;
pub mod spawn;

// Re-export main types for convenience
pub use adopt::{AdoptError, AdoptedCgroup, own_cgroup_dir, process_cgroup_dir};
pub use container::{CgroupContainedProcess, CgroupContainer, CgroupContainerConfig};
pub use detect::{CGROUP_ROOT, CgroupCapabilities};

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// Test that all submodules are accessible.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_module_exports() {
        // Test that types are accessible
        let _: detect::CgroupCapabilities = Default::default();
        let _: CgroupContainerConfig = Default::default();

        // Test that functions are accessible
        let _ = detect::cgroup_v2_available(std::path::Path::new("/nonexistent"));
        let _ = freeze::is_frozen(std::path::Path::new("/nonexistent"));
        let _ = kill::is_kill_available(std::path::Path::new("/nonexistent"));
    }

    /// Integration test that verifies the full container lifecycle.
    /// Requires cgroup v2 access and elevated privileges.
    #[test]
    #[serial_test::parallel(process_state)]
    #[ignore]
    #[allow(unused_imports)]
    fn test_container_lifecycle_integration() {
        use std::process::Command;
        use std::time::Duration;

        use crate::traits::{ContainedProcess, ProcessContainer};

        // Try to create a container
        let container = match CgroupContainer::new_with_detection() {
            Ok(c) => c,
            Err(e) => {
                println!("Cannot create container: {e}");
                return;
            }
        };

        println!("Container tier: {:?}", container.tier());
        println!("Capabilities: {:?}", container.capabilities());

        // Spawn a test process
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("60");

        let contained = match container.spawn(&cmd) {
            Ok(c) => c,
            Err(e) => {
                println!("Cannot spawn process: {e}");
                return;
            }
        };

        println!("Container ID: {}", contained.id());

        // Give process time to start
        std::thread::sleep(Duration::from_millis(100));

        // List PIDs
        match contained.list_pids() {
            Ok(pids) => println!("PIDs: {pids:?}"),
            Err(e) => println!("Cannot list PIDs: {e}"),
        }

        // Try to freeze (may not be supported)
        match contained.freeze() {
            Ok(()) => {
                println!("Freeze succeeded");
                // Thaw before kill
                let _ = contained.thaw();
            }
            Err(e) => println!("Freeze not supported: {e}"),
        }

        // Kill all processes
        match contained.kill() {
            Ok(()) => println!("Kill succeeded"),
            Err(e) => println!("Kill failed: {e}"),
        }

        // Wait for empty
        match contained.wait_empty(Duration::from_secs(5)) {
            Ok(true) => println!("Container emptied"),
            Ok(false) => println!("Timeout waiting for container to empty"),
            Err(e) => println!("Wait failed: {e}"),
        }
    }

    /// Test that child processes inherit cgroup membership.
    /// Requires cgroup v2 access and elevated privileges.
    #[test]
    #[serial_test::parallel(process_state)]
    #[ignore]
    #[allow(unused_imports)]
    fn test_child_inherits_cgroup() {
        use std::process::Command;
        use std::time::Duration;

        use crate::traits::{ContainedProcess, ProcessContainer};

        // Create a container
        let container = match CgroupContainer::new_with_detection() {
            Ok(c) => c,
            Err(e) => {
                println!("Cannot create container: {e}");
                return;
            }
        };

        // Spawn a shell script that forks a child
        // The child should inherit the parent's cgroup membership
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 60 & sleep 60"]);

        let contained = match container.spawn(&cmd) {
            Ok(c) => c,
            Err(e) => {
                println!("Cannot spawn process: {e}");
                return;
            }
        };

        // Give processes time to fork
        std::thread::sleep(Duration::from_millis(500));

        // Check that multiple PIDs are in the cgroup
        match contained.list_pids() {
            Ok(pids) => {
                println!("PIDs in cgroup: {pids:?}");
                // Should have the shell + 2 sleep processes
                assert!(
                    pids.len() >= 2,
                    "Expected at least 2 processes, got {}",
                    pids.len()
                );
            }
            Err(e) => {
                println!("Cannot list PIDs: {e}");
            }
        }

        // Kill all processes - should kill the children too
        let _ = contained.kill();
        let _ = contained.wait_empty(Duration::from_secs(5));
    }

    /// Test cgroup cleanup on drop.
    /// Requires cgroup v2 access and elevated privileges.
    #[test]
    #[serial_test::parallel(process_state)]
    #[ignore]
    #[allow(unused_imports)]
    fn test_cgroup_cleanup_on_drop() {
        use std::process::Command;
        use std::time::Duration;

        use crate::traits::ProcessContainer;

        let container = match CgroupContainer::new_with_detection() {
            Ok(c) => c,
            Err(e) => {
                println!("Cannot create container: {e}");
                return;
            }
        };

        let cgroup_path: std::path::PathBuf;

        {
            // Spawn a process
            let mut cmd = Command::new("/bin/sleep");
            cmd.arg("1");

            let contained = match container.spawn(&cmd) {
                Ok(c) => c,
                Err(e) => {
                    println!("Cannot spawn process: {e}");
                    return;
                }
            };

            // Get the cgroup path from the container ID
            cgroup_path = std::path::PathBuf::from(contained.id().as_str());

            // Verify cgroup exists
            assert!(cgroup_path.exists(), "Cgroup should exist while contained");

            // Wait for process to exit naturally
            std::thread::sleep(Duration::from_secs(2));

            // contained is dropped here
        }

        // Give drop a moment to clean up
        std::thread::sleep(Duration::from_millis(100));

        // Verify cgroup was removed
        assert!(!cgroup_path.exists(), "Cgroup should be removed after drop");
    }
}
