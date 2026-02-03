// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFsMode trait - unified interface for AgentFS transport backends.
//!
//! This trait abstracts over different AgentFS transport backends (interpose and FUSE),
//! providing a unified interface for setting up, executing commands, and cleaning up
//! AgentFS environments. This is a general-purpose abstraction, not test-specific.

use async_trait::async_trait;
use std::path::Path;

use crate::capability::Capability;
use crate::config::ModeConfig;
use crate::error::AgentFsError;
use crate::output::{CommandOutput, SetupResult};

/// Trait abstracting over different AgentFS transport backends.
///
/// This is a general-purpose abstraction, not test-specific. It can be used
/// for testing, tooling, or any scenario that needs to work with AgentFS
/// in a transport-agnostic way.
///
/// # Implementations
///
/// - `InterposeMode`: Uses DYLD_INSERT_LIBRARIES injection on macOS to intercept
///   filesystem syscalls and redirect them to the AgentFS daemon.
/// - `FuseMode`: Mounts a FUSE filesystem that the application accesses normally.
/// - `FSKitMode`: Uses Apple's FSKit framework (macOS 15.4+) for native user-space
///   filesystem mounting without kernel extensions.
///
/// # Example
///
/// ```ignore
/// use agentfs::{AgentFsMode, ModeConfig, Transport};
/// use agentfs::modes::{InterposeMode, FuseMode, FSKitMode};
///
/// let mode: Box<dyn AgentFsMode> = match transport {
///     Transport::Interpose => Box::new(InterposeMode::new()),
///     Transport::Fuse => Box::new(FuseMode::new()),
///     Transport::FSKit => Box::new(FSKitMode::new()),
/// };
///
/// let config = ModeConfig::default();
/// let result = mode.setup(&config).await?;
/// let output = mode.execute_command("ls", &["-la"], &result.working_dir).await?;
/// mode.teardown().await?;
/// ```
#[async_trait]
pub trait AgentFsMode: Send + Sync {
    /// Human-readable name for logging/diagnostics.
    fn name(&self) -> &'static str;

    /// Setup the AgentFS environment and return the working directory.
    ///
    /// - For InterposeMode: starts agentfs-daemon, creates socket, returns temp dir
    /// - For FuseMode: mounts filesystem via daemon or standalone, returns mount point
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration for the setup operation
    ///
    /// # Returns
    ///
    /// A `SetupResult` containing the working directory and any environment variables
    /// needed to run commands in this mode.
    async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentFsError>;

    /// Execute a command in this mode's context.
    ///
    /// - For InterposeMode: runs command with DYLD_INSERT_LIBRARIES injection
    /// - For FuseMode: runs command normally (filesystem is already mounted)
    ///
    /// # Arguments
    ///
    /// * `command` - The command to execute
    /// * `args` - Arguments to pass to the command
    /// * `working_dir` - Directory to run the command in
    ///
    /// # Returns
    ///
    /// A `CommandOutput` containing exit code, stdout, stderr, and timing information.
    async fn execute_command(
        &self,
        command: &str,
        args: &[&str],
        working_dir: &Path,
    ) -> Result<CommandOutput, AgentFsError>;

    /// Cleanup after use.
    ///
    /// - For InterposeMode: stops daemon, removes socket
    /// - For FuseMode: unmounts filesystem, cleans up mount point
    ///
    /// This method should be idempotent - calling it multiple times should not cause errors.
    async fn teardown(&self) -> Result<(), AgentFsError>;

    /// Whether this mode supports a specific capability.
    ///
    /// Use this to check for capability support before using capability-dependent features.
    /// For example, FUSE-T on macOS doesn't support ioctl operations.
    ///
    /// # Example
    ///
    /// ```ignore
    /// if mode.supports(Capability::Ioctl) {
    ///     // Run ioctl-based tests
    /// } else {
    ///     // Skip or use alternative approach
    /// }
    /// ```
    fn supports(&self, capability: Capability) -> bool;
}
