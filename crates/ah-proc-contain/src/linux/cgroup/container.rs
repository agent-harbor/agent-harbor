// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cgroup-based process container implementation for Linux.
//!
//! This module provides the [`CgroupContainer`] type, which implements the
//! [`ProcessContainer`] trait using Linux cgroup v2 for process containment.
//! It supports atomic freeze/thaw and kill operations when available.

use crate::error::ContainError;
use crate::id::ContainerId;
use crate::tier::ContainmentTier;
use crate::traits::{ContainedProcess, ProcessContainer};

use super::detect::{self, CGROUP_ROOT, CgroupCapabilities};
use super::freeze::{freeze_cgroup, thaw_cgroup};
use super::kill::{kill_cgroup_atomic, kill_cgroup_iterative};
use super::spawn::spawn_in_cgroup;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tracing::{debug, trace, warn};

/// Configuration for creating cgroup containers.
#[derive(Debug, Clone)]
pub struct CgroupContainerConfig {
    /// Root path for cgroup v2 filesystem (default: `/sys/fs/cgroup`).
    pub cgroup_root: PathBuf,
    /// Base path under the cgroup root where containers will be created.
    /// For example, `/sys/fs/cgroup/ah` would create containers as
    /// `/sys/fs/cgroup/ah/container-<id>`.
    pub base_path: PathBuf,
    /// Prefix for container directory names.
    pub container_prefix: String,
}

impl Default for CgroupContainerConfig {
    fn default() -> Self {
        Self {
            cgroup_root: PathBuf::from(CGROUP_ROOT),
            base_path: PathBuf::from(CGROUP_ROOT).join("ah"),
            container_prefix: "ah-container-".to_string(),
        }
    }
}

impl CgroupContainerConfig {
    /// Create a new configuration with a custom base path.
    #[must_use]
    pub fn with_base_path(mut self, base_path: impl Into<PathBuf>) -> Self {
        self.base_path = base_path.into();
        self
    }

    /// Create a new configuration with a custom container prefix.
    #[must_use]
    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.container_prefix = prefix.into();
        self
    }
}

/// A process container factory using Linux cgroup v2.
///
/// `CgroupContainer` creates and manages cgroup-based process containers.
/// It detects available cgroup v2 features and provides the appropriate
/// containment tier based on kernel capabilities.
///
/// # Features
///
/// - **Atomic freeze/thaw**: Suspends/resumes all processes atomically (kernel 5.2+)
/// - **Atomic kill**: Kills all processes atomically (kernel 5.14+)
/// - **Race-free spawn**: Uses clone3 + CLONE_INTO_CGROUP (kernel 5.7+)
///
/// # Example
///
/// ```ignore
/// use ah_proc_contain::linux::CgroupContainer;
/// use std::process::Command;
///
/// // Create a container with detected capabilities
/// let container = CgroupContainer::new_with_detection()?;
/// println!("Containment tier: {:?}", container.tier());
///
/// // Spawn a process within the container
/// let mut cmd = Command::new("/bin/sleep");
/// cmd.arg("10");
/// let contained = container.spawn(&cmd)?;
///
/// // The process and all its descendants are now contained
/// println!("Contained PIDs: {:?}", contained.list_pids()?);
/// ```
pub struct CgroupContainer {
    /// Configuration for this container factory.
    config: CgroupContainerConfig,
    /// Detected cgroup capabilities.
    capabilities: CgroupCapabilities,
    /// Counter for generating unique container IDs.
    next_id: std::sync::atomic::AtomicU64,
}

impl CgroupContainer {
    /// Create a new cgroup container factory with automatic capability detection.
    ///
    /// This constructor probes the system to determine available cgroup v2
    /// features and configures the container factory accordingly.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - cgroup v2 is not available
    /// - The base path cannot be created
    pub fn new_with_detection() -> Result<Self, ContainError> {
        Self::new_with_config(CgroupContainerConfig::default())
    }

    /// Create a new cgroup container factory with the given configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - cgroup v2 is not available
    /// - The base path cannot be created
    pub fn new_with_config(config: CgroupContainerConfig) -> Result<Self, ContainError> {
        // Detect capabilities at the configured paths
        let capabilities = detect::detect_capabilities(&config.cgroup_root, &config.base_path);

        if !capabilities.cgroup_v2_available {
            return Err(ContainError::not_supported(
                "cgroup v2 is not available on this system",
            ));
        }

        if !capabilities.cgroup_v2_writable {
            return Err(ContainError::permission_denied(
                "cannot write to cgroup filesystem (need elevated privileges?)",
            ));
        }

        // Ensure the base path exists
        if !config.base_path.exists() {
            fs::create_dir_all(&config.base_path).map_err(|e| {
                ContainError::IoError(format!(
                    "failed to create cgroup base path {}: {}",
                    config.base_path.display(),
                    e
                ))
            })?;
            debug!(path = %config.base_path.display(), "Created cgroup base path");
        }

        debug!(
            capabilities = ?capabilities,
            base_path = %config.base_path.display(),
            "Initialized cgroup container factory"
        );

        Ok(Self {
            config,
            capabilities,
            next_id: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Create a container factory with pre-detected capabilities.
    ///
    /// This is useful when you want to cache capability detection results
    /// or use custom capability values for testing.
    ///
    /// # Errors
    ///
    /// Returns an error if the base path cannot be created when needed.
    pub fn new_with_capabilities(
        config: CgroupContainerConfig,
        capabilities: CgroupCapabilities,
    ) -> Result<Self, ContainError> {
        // Ensure the base path exists if we have write capability
        if capabilities.cgroup_v2_writable && !config.base_path.exists() {
            fs::create_dir_all(&config.base_path).map_err(|e| {
                ContainError::IoError(format!(
                    "failed to create cgroup base path {}: {}",
                    config.base_path.display(),
                    e
                ))
            })?;
        }

        Ok(Self {
            config,
            capabilities,
            next_id: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Returns the detected cgroup capabilities.
    #[must_use]
    pub fn capabilities(&self) -> &CgroupCapabilities {
        &self.capabilities
    }

    /// Generate a unique cgroup path for a new container.
    fn generate_cgroup_path(&self) -> PathBuf {
        let id = self.next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let pid = std::process::id();
        let name = format!("{}{}-{}", self.config.container_prefix, pid, id);
        self.config.base_path.join(name)
    }
}

impl ProcessContainer for CgroupContainer {
    fn spawn(&self, cmd: &Command) -> Result<Box<dyn ContainedProcess>, ContainError> {
        // Generate a unique cgroup path for this container
        let cgroup_path = self.generate_cgroup_path();

        // Create the cgroup directory
        fs::create_dir(&cgroup_path).map_err(|e| {
            ContainError::IoError(format!(
                "failed to create cgroup directory {}: {}",
                cgroup_path.display(),
                e
            ))
        })?;

        debug!(path = %cgroup_path.display(), "Created cgroup for new container");

        // Spawn the process within the cgroup
        let child_pid = match spawn_in_cgroup(cmd, &cgroup_path, &self.capabilities) {
            Ok(pid) => pid,
            Err(e) => {
                // Clean up the cgroup directory on spawn failure
                let _ = fs::remove_dir(&cgroup_path);
                return Err(e);
            }
        };

        debug!(
            pid = child_pid,
            path = %cgroup_path.display(),
            "Spawned process in cgroup"
        );

        let container_id = ContainerId::new(cgroup_path.to_string_lossy().to_string());

        Ok(Box::new(CgroupContainedProcess {
            id: container_id,
            cgroup_path,
            capabilities: self.capabilities.clone(),
            destroyed: Arc::new(AtomicBool::new(false)),
        }))
    }

    fn tier(&self) -> ContainmentTier {
        if self.capabilities.has_full_containment() {
            ContainmentTier::FullContainment
        } else if self.capabilities.has_partial_containment() {
            ContainmentTier::PartialContainment
        } else {
            ContainmentTier::ProcessGroupOnly
        }
    }
}

/// A handle to a contained process group in a cgroup.
///
/// This struct represents an active container with running processes.
/// When dropped, it attempts to clean up the cgroup directory.
#[derive(Debug)]
pub struct CgroupContainedProcess {
    /// Unique identifier for this container.
    id: ContainerId,
    /// Path to the cgroup directory.
    cgroup_path: PathBuf,
    /// Detected cgroup capabilities.
    capabilities: CgroupCapabilities,
    /// Whether this container has been destroyed.
    destroyed: Arc<AtomicBool>,
}

impl CgroupContainedProcess {
    /// Returns the path to the cgroup directory for this container.
    #[must_use]
    pub fn cgroup_path(&self) -> &Path {
        &self.cgroup_path
    }

    /// Check if the container has been marked as destroyed.
    fn check_not_destroyed(&self) -> Result<(), ContainError> {
        if self.destroyed.load(Ordering::SeqCst) {
            Err(ContainError::AlreadyDestroyed)
        } else {
            Ok(())
        }
    }

    /// Read the list of PIDs from cgroup.procs.
    fn read_pids(&self) -> Result<Vec<u32>, ContainError> {
        let procs_path = self.cgroup_path.join("cgroup.procs");

        let content = fs::read_to_string(&procs_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ContainError::not_found(self.id.as_str())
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

        let pids: Vec<u32> =
            content.lines().filter_map(|line| line.trim().parse::<u32>().ok()).collect();

        Ok(pids)
    }

    /// Clean up the cgroup directory.
    ///
    /// This method attempts to remove the cgroup directory. It may fail if
    /// processes are still running in the cgroup (EBUSY).
    fn cleanup(&self) -> Result<(), ContainError> {
        // Mark as destroyed first to prevent concurrent operations
        self.destroyed.store(true, Ordering::SeqCst);

        // Try to remove the cgroup directory
        match fs::remove_dir(&self.cgroup_path) {
            Ok(()) => {
                debug!(path = %self.cgroup_path.display(), "Cleaned up cgroup directory");
                Ok(())
            }
            Err(e) => {
                // EBUSY is expected if processes are still running
                if e.kind() == std::io::ErrorKind::NotFound {
                    // Already removed, that's fine
                    Ok(())
                } else if e.raw_os_error() == Some(libc::EBUSY) {
                    warn!(
                        path = %self.cgroup_path.display(),
                        "Cannot remove cgroup: processes still running"
                    );
                    Err(ContainError::IoError(
                        "cgroup busy: processes still running".to_string(),
                    ))
                } else {
                    warn!(
                        path = %self.cgroup_path.display(),
                        error = %e,
                        "Failed to remove cgroup directory"
                    );
                    Err(ContainError::IoError(format!(
                        "failed to remove cgroup {}: {}",
                        self.cgroup_path.display(),
                        e
                    )))
                }
            }
        }
    }
}

impl ContainedProcess for CgroupContainedProcess {
    fn id(&self) -> ContainerId {
        self.id.clone()
    }

    fn list_pids(&self) -> Result<Vec<u32>, ContainError> {
        self.check_not_destroyed()?;
        self.read_pids()
    }

    fn freeze(&self) -> Result<(), ContainError> {
        self.check_not_destroyed()?;

        if !self.capabilities.freeze_available {
            return Err(ContainError::FreezeNotSupported);
        }

        freeze_cgroup(&self.cgroup_path)
    }

    fn thaw(&self) -> Result<(), ContainError> {
        self.check_not_destroyed()?;

        if !self.capabilities.freeze_available {
            return Err(ContainError::FreezeNotSupported);
        }

        thaw_cgroup(&self.cgroup_path)
    }

    fn kill(&self) -> Result<(), ContainError> {
        self.check_not_destroyed()?;

        // Use atomic kill if available, otherwise fall back to iterative
        if self.capabilities.kill_available {
            kill_cgroup_atomic(&self.cgroup_path)
        } else {
            kill_cgroup_iterative(&self.cgroup_path)
        }
    }

    fn wait_empty(&self, timeout: Duration) -> Result<bool, ContainError> {
        self.check_not_destroyed()?;

        let deadline = std::time::Instant::now() + timeout;
        let poll_interval = Duration::from_millis(10);

        loop {
            let pids = self.read_pids()?;

            if pids.is_empty() {
                trace!(path = %self.cgroup_path.display(), "Cgroup is empty");
                return Ok(true);
            }

            if std::time::Instant::now() >= deadline {
                trace!(
                    path = %self.cgroup_path.display(),
                    remaining_pids = pids.len(),
                    "Timeout waiting for cgroup to empty"
                );
                return Ok(false);
            }

            // Sleep before next poll
            std::thread::sleep(poll_interval);
        }
    }
}

impl Drop for CgroupContainedProcess {
    fn drop(&mut self) {
        // Attempt cleanup on drop, but don't panic if it fails
        if !self.destroyed.load(Ordering::SeqCst) {
            // Try to kill any remaining processes before cleanup
            let _ = self.kill();

            // Give processes a moment to exit
            std::thread::sleep(Duration::from_millis(50));

            // Try to cleanup
            let _ = self.cleanup();
        }
    }
}

// Ensure thread safety
unsafe impl Send for CgroupContainedProcess {}
unsafe impl Sync for CgroupContainedProcess {}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// Test CgroupContainerConfig default values.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_config_defaults() {
        let config = CgroupContainerConfig::default();
        assert_eq!(config.cgroup_root, PathBuf::from(CGROUP_ROOT));
        assert_eq!(config.base_path, PathBuf::from(CGROUP_ROOT).join("ah"));
        assert_eq!(config.container_prefix, "ah-container-");
    }

    /// Test CgroupContainerConfig builder methods.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_config_builder() {
        let config = CgroupContainerConfig::default()
            .with_base_path("/custom/path")
            .with_prefix("test-");

        assert_eq!(config.base_path, PathBuf::from("/custom/path"));
        assert_eq!(config.container_prefix, "test-");
    }

    /// Test containment tier detection based on capabilities.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_tier_from_capabilities() {
        // Full containment requires v2, writable, and freeze
        let full_caps = CgroupCapabilities {
            cgroup_v2_available: true,
            cgroup_v2_writable: true,
            freeze_available: true,
            kill_available: true,
            clone_into_cgroup_available: true,
        };

        // Create a mock container to test tier detection
        // We can't actually create the container without cgroup access,
        // but we can test the tier logic directly
        assert!(full_caps.has_full_containment());

        let partial_caps = CgroupCapabilities {
            cgroup_v2_available: true,
            cgroup_v2_writable: true,
            freeze_available: false,
            kill_available: false,
            clone_into_cgroup_available: false,
        };
        assert!(!partial_caps.has_full_containment());
        assert!(partial_caps.has_partial_containment());
    }

    /// Integration test for container creation.
    /// Requires cgroup v2 access and elevated privileges.
    #[test]
    #[serial_test::parallel(process_state)]
    #[ignore]
    fn test_container_creation_integration() {
        // This test requires actual cgroup v2 access
        let container = CgroupContainer::new_with_detection();
        match container {
            Ok(c) => {
                println!("Created container factory");
                println!("Tier: {:?}", c.tier());
                println!("Capabilities: {:?}", c.capabilities());
            }
            Err(e) => {
                println!("Failed to create container: {e}");
                // Not a failure - expected without privileges
            }
        }
    }
}
