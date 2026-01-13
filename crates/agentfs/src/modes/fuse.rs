// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FuseMode - FUSE filesystem backend for AgentFS.
//!
//! This mode mounts a FUSE (Filesystem in Userspace) filesystem that provides
//! the AgentFS semantics. Applications access files normally through the mount
//! point without needing library injection.
//!
//! # Platform Support
//!
//! - **Linux**: Uses libfuse
//! - **macOS**: Uses macFUSE or FUSE-T
//!
//! # FUSE Implementation Detection
//!
//! On macOS, there are two FUSE implementations with different capabilities:
//!
//! - **macFUSE**: Full-featured, supports ioctl
//! - **FUSE-T**: Lighter-weight, does NOT support ioctl
//!
//! Use `mode.supports(Capability::Ioctl)` to check for ioctl support at runtime.
//!
//! # Implementation Status
//!
//! This is a stub implementation. The full implementation will be completed in M3
//! by migrating code from `fs-snapshots-test-harness`.

use async_trait::async_trait;
use std::path::Path;

use crate::capability::Capability;
use crate::config::ModeConfig;
use crate::error::AgentFsError;
use crate::mode::AgentFsMode;
use crate::output::{CommandOutput, SetupResult};

/// FuseMode mounts a FUSE filesystem to provide AgentFS semantics.
///
/// This mode supports two sub-modes:
///
/// - **Standalone mode** (default): Spawns `agentfs-fuse-host` as a child process.
///   No sudo required on macOS with macFUSE.
/// - **Daemon mode**: Connects to an already-running `ah-fs-snapshots-daemon`.
///   Requires sudo for the daemon.
///
/// # Example
///
/// ```ignore
/// use agentfs::modes::FuseMode;
/// use agentfs::{AgentFsMode, ModeConfig};
///
/// let mode = FuseMode::new();
/// let config = ModeConfig::default();  // Uses standalone mode
/// let result = mode.setup(&config).await?;
///
/// // Commands run normally - the filesystem is already mounted
/// let output = mode.execute_command("cat", &["test.txt"], &result.working_dir).await?;
///
/// mode.teardown().await?;
/// ```
#[derive(Debug, Default)]
pub struct FuseMode {
    // Fields will be added in M3:
    // - mount_point: Option<PathBuf>
    // - child_process: Option<Child>  // For standalone mode
    // - daemon_client: Option<DaemonClient>  // For daemon mode
    // - is_macfuse: bool  // For capability detection
}

impl FuseMode {
    /// Creates a new FuseMode instance.
    pub fn new() -> Self {
        Self::default()
    }

    /// Detects whether macFUSE is installed (vs FUSE-T).
    ///
    /// macFUSE supports ioctl, while FUSE-T does not.
    #[cfg(target_os = "macos")]
    fn is_macfuse() -> bool {
        Path::new("/Library/Filesystems/macfuse.fs").exists()
    }

    #[cfg(not(target_os = "macos"))]
    fn is_macfuse() -> bool {
        // On Linux, we use libfuse which supports ioctl
        true
    }
}

#[async_trait]
impl AgentFsMode for FuseMode {
    fn name(&self) -> &'static str {
        "fuse"
    }

    async fn setup(&self, _config: &ModeConfig) -> Result<SetupResult, AgentFsError> {
        // Stub implementation - will be completed in M3
        // The full implementation will:
        //
        // Standalone mode (config.fuse_standalone = true):
        // 1. Create unique mount point: /tmp/agentfs-test-<uuid>
        // 2. Spawn agentfs-fuse-host as child process with --auto-unmount
        // 3. Wait for control file .agentfs/control to be accessible
        // 4. Store child process handle for teardown
        //
        // Daemon mode (config.fuse_standalone = false):
        // 1. Create unique mount point
        // 2. Connect to ah-fs-snapshots-daemon via socket
        // 3. Send AgentfsFuseMountRequest
        // 4. Wait for control file to be accessible
        Err(AgentFsError::Other(anyhow::anyhow!(
            "FuseMode::setup() is not yet implemented (planned for M3)"
        )))
    }

    async fn execute_command(
        &self,
        _command: &str,
        _args: &[&str],
        _working_dir: &Path,
    ) -> Result<CommandOutput, AgentFsError> {
        // Stub implementation - will be completed in M3
        // The full implementation will:
        // 1. Run command as regular process (no injection needed)
        // 2. Set working directory to mount point
        // 3. Capture output
        // 4. Return CommandOutput
        Err(AgentFsError::Other(anyhow::anyhow!(
            "FuseMode::execute_command() is not yet implemented (planned for M3)"
        )))
    }

    async fn teardown(&self) -> Result<(), AgentFsError> {
        // Stub implementation - will be completed in M3
        // The full implementation will:
        //
        // Standalone mode:
        // 1. Send SIGTERM to child process
        // 2. Wait for graceful exit with timeout
        // 3. Force kill if timeout
        // 4. Clean up mount point
        //
        // Daemon mode:
        // 1. Send unmount request to daemon
        // 2. Wait for unmount completion
        // 3. Clean up mount point
        Ok(())
    }

    fn supports(&self, capability: Capability) -> bool {
        match capability {
            // ioctl is not supported on FUSE-T (macOS alternative to macFUSE)
            Capability::Ioctl => Self::is_macfuse(),
            // All other capabilities are supported
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fuse_mode_name() {
        let mode = FuseMode::new();
        assert_eq!(mode.name(), "fuse");
    }

    #[test]
    fn test_fuse_mode_supports_basic_capabilities() {
        let mode = FuseMode::new();
        // These should always be supported regardless of FUSE implementation
        assert!(mode.supports(Capability::Xattr));
        assert!(mode.supports(Capability::Symlink));
        assert!(mode.supports(Capability::Hardlink));
        assert!(mode.supports(Capability::Locking));
    }
}
