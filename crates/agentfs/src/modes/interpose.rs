// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! InterposeMode - DYLD_INSERT_LIBRARIES injection backend for AgentFS.
//!
//! This mode intercepts filesystem syscalls at the library level on macOS using
//! DYLD_INSERT_LIBRARIES to inject a shim library. The shim redirects filesystem
//! operations to the AgentFS daemon via a Unix socket.
//!
//! # Platform Support
//!
//! This mode is only supported on macOS. On Linux, use `FuseMode` instead.
//!
//! # Implementation Status
//!
//! This is a stub implementation. The full implementation will be completed in M2
//! by migrating code from `agentfs-interpose-e2e-tests`.

use async_trait::async_trait;
use std::path::Path;

use crate::capability::Capability;
use crate::config::ModeConfig;
use crate::error::AgentFsError;
use crate::mode::AgentFsMode;
use crate::output::{CommandOutput, SetupResult};

/// InterposeMode uses DYLD_INSERT_LIBRARIES injection to intercept filesystem syscalls.
///
/// This mode is specific to macOS and provides the most complete syscall coverage,
/// supporting all capabilities including ioctl, mmap, and advanced file operations.
///
/// # Example
///
/// ```ignore
/// use agentfs::modes::InterposeMode;
/// use agentfs::{AgentFsMode, ModeConfig};
///
/// let mode = InterposeMode::new();
/// let config = ModeConfig::default();
/// let result = mode.setup(&config).await?;
///
/// // Commands run in the interpose context automatically have their
/// // filesystem syscalls redirected to the AgentFS daemon
/// let output = mode.execute_command("cat", &["test.txt"], &result.working_dir).await?;
///
/// mode.teardown().await?;
/// ```
#[derive(Debug, Default)]
pub struct InterposeMode {
    // Fields will be added in M2:
    // - daemon_handle: Option<DaemonHandle>
    // - socket_path: Option<PathBuf>
    // - working_dir: Option<PathBuf>
}

impl InterposeMode {
    /// Creates a new InterposeMode instance.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl AgentFsMode for InterposeMode {
    fn name(&self) -> &'static str {
        "interpose"
    }

    async fn setup(&self, _config: &ModeConfig) -> Result<SetupResult, AgentFsError> {
        // Stub implementation - will be completed in M2
        // The full implementation will:
        // 1. Create temporary directory for socket and working files
        // 2. Find agentfs-daemon binary path
        // 3. Start daemon process with backstore config
        // 4. Wait for socket to exist and accept connections
        // 5. Return SetupResult with working_dir and env_vars
        Err(AgentFsError::Other(anyhow::anyhow!(
            "InterposeMode::setup() is not yet implemented (planned for M2)"
        )))
    }

    async fn execute_command(
        &self,
        _command: &str,
        _args: &[&str],
        _working_dir: &Path,
    ) -> Result<CommandOutput, AgentFsError> {
        // Stub implementation - will be completed in M2
        // The full implementation will:
        // 1. Build command with DYLD_INSERT_LIBRARIES env var
        // 2. Add AGENTFS_INTERPOSE_SOCKET and AGENTFS_INTERPOSE_ALLOWLIST
        // 3. Execute command and capture output
        // 4. Return CommandOutput with results
        Err(AgentFsError::Other(anyhow::anyhow!(
            "InterposeMode::execute_command() is not yet implemented (planned for M2)"
        )))
    }

    async fn teardown(&self) -> Result<(), AgentFsError> {
        // Stub implementation - will be completed in M2
        // The full implementation will:
        // 1. Stop daemon process gracefully
        // 2. Remove socket file
        // 3. Clean up temporary directories
        Ok(())
    }

    fn supports(&self, _capability: Capability) -> bool {
        // Interpose mode supports all capabilities since it intercepts native syscalls
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_interpose_mode_name() {
        let mode = InterposeMode::new();
        assert_eq!(mode.name(), "interpose");
    }

    #[test]
    fn test_interpose_mode_supports_all_capabilities() {
        let mode = InterposeMode::new();
        assert!(mode.supports(Capability::Ioctl));
        assert!(mode.supports(Capability::Mmap));
        assert!(mode.supports(Capability::Xattr));
        assert!(mode.supports(Capability::Locking));
        assert!(mode.supports(Capability::FsEvents));
    }
}
