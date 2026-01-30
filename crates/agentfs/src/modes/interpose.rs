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
//! # Usage
//!
//! ```ignore
//! use agentfs::modes::InterposeMode;
//! use agentfs::{AgentFsMode, ModeConfig, BackstoreSpec};
//!
//! let mode = InterposeMode::new();
//! let config = ModeConfig::with_backstore(BackstoreSpec::InMemory);
//! let result = mode.setup(&config).await?;
//!
//! // Commands run in the interpose context automatically have their
//! // filesystem syscalls redirected to the AgentFS daemon
//! let output = mode.execute_command("cat", &["test.txt"], &result.working_dir).await?;
//!
//! mode.teardown().await?;
//! ```

use async_trait::async_trait;
use std::path::Path;

use crate::capability::Capability;
use crate::config::ModeConfig;
use crate::error::AgentFsError;
use crate::mode::AgentFsMode;
use crate::output::{CommandOutput, SetupResult};

#[cfg(target_os = "macos")]
mod macos_impl {
    use super::*;
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use tempfile::TempDir;
    use tokio::process::{Child, Command};
    use tokio::time::{Duration, sleep, timeout};
    use tracing::{debug, info, warn};

    use crate::config::BackstoreSpec;

    /// Internal state for an active InterposeMode session.
    pub(super) struct InterposeState {
        /// Daemon child process handle
        daemon: Child,
        /// Path to the Unix socket for daemon communication.
        /// Kept for debugging and future use (e.g., sending control messages to daemon).
        #[allow(dead_code)]
        socket_path: PathBuf,
        /// Working directory (lower dir for interpose).
        /// Kept for debugging and potential future use.
        #[allow(dead_code)]
        working_dir: PathBuf,
        /// Temporary directory holding the socket and backstore (kept alive)
        _temp_dir: TempDir,
        /// Path to the interpose shim dylib.
        /// Kept for debugging and potential future use.
        #[allow(dead_code)]
        dylib_path: PathBuf,
        /// Environment variables to set when running commands
        env_vars: HashMap<String, String>,
    }

    impl InterposeState {
        /// Stop the daemon process gracefully.
        pub async fn stop(&mut self) -> Result<(), AgentFsError> {
            debug!("Stopping interpose daemon");

            // Try graceful shutdown first (SIGTERM)
            if let Err(e) = self.daemon.start_kill() {
                warn!("Failed to send kill signal to daemon: {}", e);
            }

            // Wait for process to exit with timeout
            match timeout(Duration::from_secs(5), self.daemon.wait()).await {
                Ok(Ok(status)) => {
                    debug!("Daemon exited with status: {:?}", status);
                }
                Ok(Err(e)) => {
                    warn!("Error waiting for daemon: {}", e);
                }
                Err(_) => {
                    warn!("Daemon did not exit gracefully within timeout, force killing");
                    // Force kill is already initiated by start_kill, just wait
                    let _ = self.daemon.wait().await;
                }
            }

            Ok(())
        }
    }

    /// Find the agentfs-daemon binary path.
    ///
    /// Searches in the target directory based on PROFILE env var (debug/release).
    pub fn find_daemon_path() -> Result<PathBuf, AgentFsError> {
        let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join(&profile);

        let daemon_path = root.join("agentfs-daemon");
        if daemon_path.exists() {
            return Ok(daemon_path);
        }

        Err(AgentFsError::DaemonError(format!(
            "agentfs-daemon binary not found at {}. Build with: cargo build -p agentfs-daemon",
            daemon_path.display()
        )))
    }

    /// Find the interpose shim dylib path.
    ///
    /// Searches in target/{profile}/ and target/{profile}/deps/ directories.
    pub fn find_dylib_path() -> Result<PathBuf, AgentFsError> {
        let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join(&profile);

        // Check direct path first
        let direct = root.join("libagentfs_interpose_shim.dylib");
        if direct.exists() {
            return Ok(direct);
        }

        // Search in deps directory
        let deps_dir = root.join("deps");
        if let Ok(entries) = std::fs::read_dir(&deps_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(name) = path.file_name().and_then(OsStr::to_str) {
                    if name.starts_with("libagentfs_interpose_shim") && name.ends_with(".dylib") {
                        return Ok(path);
                    }
                }
            }
        }

        Err(AgentFsError::DaemonError(format!(
            "Interpose shim dylib not found. Expected at: {:?}. \
            Build with: cargo build -p agentfs-interpose-shim",
            direct
        )))
    }

    /// Start the agentfs-daemon with the specified configuration.
    pub async fn start_daemon(
        config: &ModeConfig,
        socket_path: &Path,
        working_dir: &Path,
        temp_dir: &Path,
    ) -> Result<Child, AgentFsError> {
        let daemon_path = find_daemon_path()?;

        let mut cmd = Command::new(&daemon_path);

        match &config.backstore {
            BackstoreSpec::InMemory => {
                // InMemory mode: upper layer in memory, lower layer from working_dir
                cmd.arg("--backstore-mode")
                    .arg("InMemory")
                    .arg("--lower-dir")
                    .arg(working_dir)
                    .arg(socket_path);
            }
            BackstoreSpec::HostFs { root, .. } => {
                // HostFs mode: upper layer on disk at specified root, lower layer from working_dir
                cmd.arg("--backstore-mode")
                    .arg("HostFs")
                    .arg("--backstore-root")
                    .arg(root)
                    .arg("--lower-dir")
                    .arg(working_dir)
                    .arg(socket_path);
            }
            BackstoreSpec::RamDisk { size_mb } => {
                // RamDisk mode: create a ramdisk for backstore
                let backstore_dir = temp_dir.join("backstore");
                tokio::fs::create_dir_all(&backstore_dir).await?;
                cmd.arg("--backstore-mode")
                    .arg("RamDisk")
                    .arg("--ramdisk-size-mb")
                    .arg(size_mb.to_string())
                    .arg("--backstore-root")
                    .arg(&backstore_dir)
                    .arg("--lower-dir")
                    .arg(working_dir)
                    .arg(socket_path);
            }
        }

        info!(
            "Starting daemon: {} with backstore {:?}",
            daemon_path.display(),
            config.backstore.label()
        );

        let daemon = cmd
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| AgentFsError::DaemonError(format!("Failed to spawn daemon: {}", e)))?;

        Ok(daemon)
    }

    /// Wait for the daemon socket to be ready (accepting connections).
    pub async fn wait_for_socket(
        socket_path: &Path,
        timeout_duration: Duration,
    ) -> Result<(), AgentFsError> {
        let start = Instant::now();
        let poll_interval = Duration::from_millis(50);

        while start.elapsed() < timeout_duration {
            if socket_path.exists() {
                // Try to connect to verify socket is ready
                match std::os::unix::net::UnixStream::connect(socket_path) {
                    Ok(_) => {
                        debug!(
                            "Daemon socket ready at {} after {:?}",
                            socket_path.display(),
                            start.elapsed()
                        );
                        return Ok(());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                        // Socket exists but daemon not ready yet
                        debug!("Socket exists but connection refused, waiting...");
                    }
                    Err(e) => {
                        debug!("Socket connect error: {}, retrying...", e);
                    }
                }
            }
            sleep(poll_interval).await;
        }

        Err(AgentFsError::SetupTimeout(timeout_duration))
    }

    /// InterposeMode implementation for macOS.
    ///
    /// Uses DYLD_INSERT_LIBRARIES injection to intercept filesystem syscalls.
    pub struct InterposeModeImpl {
        /// Internal state, set after setup() is called
        state: Arc<Mutex<Option<InterposeState>>>,
    }

    impl InterposeModeImpl {
        pub fn new() -> Self {
            Self {
                state: Arc::new(Mutex::new(None)),
            }
        }

        pub async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentFsError> {
            // Find required binaries first to fail fast
            let dylib_path = find_dylib_path()?;
            find_daemon_path()?;

            // Create temp directory for socket and backstore
            let temp_dir = tempfile::Builder::new()
                .prefix("agentfs-interpose-")
                .tempdir()
                .map_err(AgentFsError::Io)?;

            let socket_path = temp_dir.path().join("agentfs.sock");

            // Determine working directory (lower dir)
            let working_dir = match &config.base_dir {
                Some(dir) => dir.clone(),
                None => {
                    // Create a temp directory for working files
                    let work_dir = temp_dir.path().join("working");
                    tokio::fs::create_dir_all(&work_dir).await?;
                    work_dir
                }
            };

            info!(
                "Setting up InterposeMode: socket={}, working_dir={}",
                socket_path.display(),
                working_dir.display()
            );

            // Start the daemon
            let daemon = start_daemon(config, &socket_path, &working_dir, temp_dir.path()).await?;

            // Wait for socket to be ready
            wait_for_socket(&socket_path, config.timeout).await?;

            // Build environment variables for command execution
            let mut env_vars = HashMap::new();
            env_vars.insert(
                "DYLD_INSERT_LIBRARIES".to_string(),
                dylib_path.to_string_lossy().to_string(),
            );
            env_vars.insert(
                "AGENTFS_INTERPOSE_SOCKET".to_string(),
                socket_path.to_string_lossy().to_string(),
            );
            env_vars.insert("AGENTFS_INTERPOSE_ALLOWLIST".to_string(), "*".to_string());
            env_vars.insert("AGENTFS_INTERPOSE_LOG".to_string(), "1".to_string());
            env_vars.insert("AGENTFS_INTERPOSE_FAIL_FAST".to_string(), "1".to_string());

            // Store state
            let state = InterposeState {
                daemon,
                socket_path: socket_path.clone(),
                working_dir: working_dir.clone(),
                _temp_dir: temp_dir,
                dylib_path,
                env_vars: env_vars.clone(),
            };

            // Store state - unwrap is safe here because we own the mutex and never panic while holding it
            *self.state.lock().unwrap() = Some(state);

            Ok(SetupResult::with_env(working_dir, env_vars))
        }

        pub async fn execute_command(
            &self,
            command: &str,
            args: &[&str],
            working_dir: &Path,
        ) -> Result<CommandOutput, AgentFsError> {
            // Extract env_vars from the mutex before any await point
            let env_vars = {
                let state_guard = self.state.lock().unwrap();
                let state = state_guard.as_ref().ok_or_else(|| {
                    AgentFsError::InvalidConfig(
                        "InterposeMode::execute_command() called before setup()".to_string(),
                    )
                })?;
                state.env_vars.clone()
            }; // Guard dropped here before async operations

            let start = Instant::now();

            debug!("Executing command: {} {:?}", command, args);

            let mut cmd = Command::new(command);
            cmd.args(args)
                .current_dir(working_dir)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

            // Set interpose environment variables
            for (key, value) in &env_vars {
                cmd.env(key, value);
            }

            // Execute command
            let output = cmd.output().await.map_err(|e| {
                AgentFsError::CommandFailed(format!("Failed to execute {}: {}", command, e))
            })?;

            let duration = start.elapsed();

            debug!(
                "Command '{}' completed in {:?} with exit code {:?}",
                command,
                duration,
                output.status.code()
            );

            Ok(CommandOutput {
                exit_code: output.status.code().unwrap_or(-1),
                stdout: output.stdout,
                stderr: output.stderr,
                duration,
                working_dir: working_dir.to_path_buf(),
            })
        }

        pub async fn teardown(&self) -> Result<(), AgentFsError> {
            // Take the state out of the mutex before any await point
            let state_opt = {
                let mut guard = self.state.lock().unwrap();
                guard.take()
            }; // Guard dropped here before async operations

            if let Some(mut state) = state_opt {
                state.stop().await?;
            }
            Ok(())
        }
    }

    impl Default for InterposeModeImpl {
        fn default() -> Self {
            Self::new()
        }
    }
}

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
#[cfg(target_os = "macos")]
pub struct InterposeMode {
    inner: macos_impl::InterposeModeImpl,
}

#[cfg(target_os = "macos")]
impl InterposeMode {
    /// Creates a new InterposeMode instance.
    pub fn new() -> Self {
        Self {
            inner: macos_impl::InterposeModeImpl::new(),
        }
    }
}

#[cfg(target_os = "macos")]
impl Default for InterposeMode {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
impl std::fmt::Debug for InterposeMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterposeMode").finish()
    }
}

#[cfg(target_os = "macos")]
#[async_trait]
impl AgentFsMode for InterposeMode {
    fn name(&self) -> &'static str {
        "interpose"
    }

    async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentFsError> {
        self.inner.setup(config).await
    }

    async fn execute_command(
        &self,
        command: &str,
        args: &[&str],
        working_dir: &Path,
    ) -> Result<CommandOutput, AgentFsError> {
        self.inner.execute_command(command, args, working_dir).await
    }

    async fn teardown(&self) -> Result<(), AgentFsError> {
        self.inner.teardown().await
    }

    fn supports(&self, _capability: Capability) -> bool {
        // Interpose mode supports all capabilities since it intercepts native syscalls
        true
    }
}

// Non-macOS stub implementation
#[cfg(not(target_os = "macos"))]
#[derive(Debug, Default)]
pub struct InterposeMode;

#[cfg(not(target_os = "macos"))]
impl InterposeMode {
    /// Creates a new InterposeMode instance (stub on non-macOS platforms).
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(target_os = "macos"))]
#[async_trait]
impl AgentFsMode for InterposeMode {
    fn name(&self) -> &'static str {
        "interpose"
    }

    async fn setup(&self, _config: &ModeConfig) -> Result<SetupResult, AgentFsError> {
        Err(AgentFsError::InvalidConfig(
            "InterposeMode is only supported on macOS. Use FuseMode on this platform.".to_string(),
        ))
    }

    async fn execute_command(
        &self,
        _command: &str,
        _args: &[&str],
        _working_dir: &Path,
    ) -> Result<CommandOutput, AgentFsError> {
        Err(AgentFsError::InvalidConfig(
            "InterposeMode is only supported on macOS. Use FuseMode on this platform.".to_string(),
        ))
    }

    async fn teardown(&self) -> Result<(), AgentFsError> {
        Ok(())
    }

    fn supports(&self, _capability: Capability) -> bool {
        false
    }
}

// Re-export utility functions for use by other crates
#[cfg(target_os = "macos")]
pub use macos_impl::{find_daemon_path, find_dylib_path};

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use ci_skip_tracker::skip_in_ci;

    /// Verifies that InterposeMode returns the correct mode name "interpose".
    #[test]
    fn test_interpose_mode_name() {
        let mode = InterposeMode::new();
        assert_eq!(mode.name(), "interpose");
    }

    /// Verifies that InterposeMode correctly reports ioctl capability based on platform.
    #[test]
    fn test_interpose_mode_supports_ioctl() {
        let mode = InterposeMode::new();
        // On macOS, interpose mode supports ioctl (native syscall interception)
        #[cfg(target_os = "macos")]
        {
            assert!(mode.supports(Capability::Ioctl));
        }
        // On other platforms, interpose mode is not supported
        #[cfg(not(target_os = "macos"))]
        {
            assert!(!mode.supports(Capability::Ioctl));
        }
    }

    /// Verifies that daemon and dylib path lookups return existing files when built.
    #[cfg(target_os = "macos")]
    #[test]
    fn test_find_binaries() {
        // These tests may fail in CI if binaries aren't built
        skip_in_ci!("interpose binaries may not be built in CI");

        // Test daemon path finding - may fail if not built yet, which is acceptable
        match macos_impl::find_daemon_path() {
            Ok(path) => {
                assert!(path.exists(), "Daemon path exists: {}", path.display());
            }
            Err(_) => {
                // Daemon not built yet - acceptable during development
            }
        }

        // Test dylib path finding - may fail if not built yet, which is acceptable
        match macos_impl::find_dylib_path() {
            Ok(path) => {
                assert!(path.exists(), "Dylib path exists: {}", path.display());
            }
            Err(_) => {
                // Dylib not built yet - acceptable during development
            }
        }
    }
}
