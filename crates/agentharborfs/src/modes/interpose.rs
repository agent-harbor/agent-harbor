// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! InterposeMode - library injection backend for AgentHarborFS.
//!
//! This mode intercepts filesystem syscalls at the library level using
//! DYLD_INSERT_LIBRARIES (macOS) or LD_PRELOAD (Linux) to inject a shim library.
//! The shim redirects filesystem operations to the AgentHarborFS daemon via a Unix socket.
//!
//! # Platform Support
//!
//! This mode is supported on macOS, Linux, and Windows.
//!
//! # Usage
//!
//! ```ignore
//! use agentharborfs::modes::InterposeMode;
//! use agentharborfs::{AgentHarborFsMode, ModeConfig, BackstoreSpec};
//!
//! let mode = InterposeMode::new();
//! let config = ModeConfig::with_backstore(BackstoreSpec::InMemory);
//! let result = mode.setup(&config).await?;
//!
//! // Commands run in the interpose context automatically have their
//! // filesystem syscalls redirected to the AgentHarborFS daemon
//! let output = mode.execute_command("cat", &["test.txt"], &result.working_dir).await?;
//!
//! mode.teardown().await?;
//! ```

use async_trait::async_trait;
use std::path::Path;

use crate::capability::Capability;
use crate::config::ModeConfig;
use crate::error::AgentHarborFsError;
use crate::mode::AgentHarborFsMode;
use crate::output::{CommandOutput, SetupResult};

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix_impl {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use tempfile::TempDir;
    use tokio::process::{Child, Command};
    use tokio::time::{Duration, sleep, timeout};
    use tracing::{debug, info, warn};

    use crate::config::BackstoreSpec;

    // Platform-specific constants for library injection
    #[cfg(target_os = "macos")]
    const SHIM_EXT: &str = "dylib";
    #[cfg(target_os = "macos")]
    const PRELOAD_ENV: &str = "DYLD_INSERT_LIBRARIES";

    #[cfg(target_os = "linux")]
    const SHIM_EXT: &str = "so";
    #[cfg(target_os = "linux")]
    const PRELOAD_ENV: &str = "LD_PRELOAD";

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
        /// Path to the interpose shim library (.dylib on macOS, .so on Linux).
        /// Kept for debugging and potential future use.
        #[allow(dead_code)]
        shim_path: PathBuf,
        /// Environment variables to set when running commands
        env_vars: HashMap<String, String>,
    }

    impl InterposeState {
        /// Stop the daemon process gracefully.
        pub async fn stop(&mut self) -> Result<(), AgentHarborFsError> {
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

    /// Find the agentharborfs-daemon binary path.
    ///
    /// Resolution order is shared with every other mode backend — see
    /// [`super::binary_paths`]. It honors `CARGO_TARGET_DIR`, which Nix and this
    /// repo's devshell use to relocate the build directory out of the source
    /// tree; the in-tree `target/<profile>` this previously consulted alone does
    /// not exist under that layout.
    pub fn find_daemon_path() -> Result<PathBuf, AgentHarborFsError> {
        match crate::modes::binary_paths::find_executable(
            "agentharborfs-daemon",
            Some("AGENTHARBORFS_DAEMON_BINARY"),
            Some("CARGO_BIN_EXE_agentharborfs-daemon"),
        ) {
            Ok(Some(path)) => Ok(path),
            Ok(None) => Err(AgentHarborFsError::DaemonError(format!(
                "agentharborfs-daemon binary not found (searched: {}). Build with: cargo build -p agentharborfs-daemon",
                crate::modes::binary_paths::searched_description("agentharborfs-daemon")
            ))),
            Err(explicit) => Err(AgentHarborFsError::DaemonError(format!(
                "AGENTHARBORFS_DAEMON_BINARY does not name an executable file: {}",
                explicit.display()
            ))),
        }
    }

    /// Find the interpose shim library path (.dylib on macOS, .so on Linux).
    ///
    /// Searches each candidate directory's stable name first, then its `deps/`
    /// for Cargo's hash-suffixed copy. See [`super::binary_paths`] for why the
    /// in-tree `target/<profile>` alone is not sufficient.
    pub fn find_shim_path() -> Result<PathBuf, AgentHarborFsError> {
        let file_name = format!("libagentharborfs_interpose_shim.{}", SHIM_EXT);
        crate::modes::binary_paths::find_library(
            &file_name,
            "libagentharborfs_interpose_shim",
            SHIM_EXT,
        )
        .ok_or_else(|| {
            AgentHarborFsError::DaemonError(format!(
                "Interpose shim library not found (searched: {}). \
                    Build with: cargo build -p agentharborfs-interpose-shim",
                crate::modes::binary_paths::searched_description(&file_name)
            ))
        })
    }

    /// Start the agentharborfs-daemon with the specified configuration.
    pub async fn start_daemon(
        config: &ModeConfig,
        socket_path: &Path,
        working_dir: &Path,
        temp_dir: &Path,
    ) -> Result<Child, AgentHarborFsError> {
        let daemon_path = find_daemon_path()?;

        let mut cmd = Command::new(&daemon_path);

        match &config.backstore {
            BackstoreSpec::InMemory => {
                // Interpose mode forwards raw OS file descriptors to the shim, so
                // the upper layer must have a real per-session filesystem root.
                // Use a temporary HostFs upper while preserving InMemory's
                // ephemeral behavior from the caller's perspective.
                let backstore_dir = temp_dir.join("backstore");
                tokio::fs::create_dir_all(&backstore_dir).await?;
                cmd.arg("--backstore-mode")
                    .arg("HostFs")
                    .arg("--backstore-root")
                    .arg(&backstore_dir)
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

        // Discarding daemon stdio is safer than `Stdio::piped()` here: nothing
        // in this crate drains the pipes, so any verbose daemon logging would
        // eventually fill the ~64 KiB kernel pipe buffer and block the daemon
        // mid-response. That manifests downstream as `recvmsg` / `read response
        // length` timeouts in the shim and looks identical to a daemon hang.
        let daemon = cmd
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| {
                AgentHarborFsError::DaemonError(format!("Failed to spawn daemon: {}", e))
            })?;

        Ok(daemon)
    }

    /// Wait for the daemon socket to be ready (accepting connections).
    pub async fn wait_for_socket(
        socket_path: &Path,
        timeout_duration: Duration,
    ) -> Result<(), AgentHarborFsError> {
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

        Err(AgentHarborFsError::SetupTimeout(timeout_duration))
    }

    /// Build the environment inherited by a command using the Unix interpose shim.
    ///
    /// The workspace root is explicit because it may live below a conventional
    /// temporary directory such as `/tmp` or `/dev/shm`. The shim cannot infer
    /// that boundary from the process working directory: callers may launch a
    /// command in a workspace subdirectory or change directory after startup.
    pub(super) fn command_env(
        shim_path: &Path,
        socket_path: &Path,
        working_dir: &Path,
    ) -> HashMap<String, String> {
        HashMap::from([
            (
                PRELOAD_ENV.to_string(),
                shim_path.to_string_lossy().to_string(),
            ),
            (
                "AGENTHARBORFS_INTERPOSE_SOCKET".to_string(),
                socket_path.to_string_lossy().to_string(),
            ),
            (
                "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT".to_string(),
                working_dir.to_string_lossy().to_string(),
            ),
            (
                "AGENTHARBORFS_INTERPOSE_ALLOWLIST".to_string(),
                "*".to_string(),
            ),
            ("AGENTHARBORFS_INTERPOSE_LOG".to_string(), "1".to_string()),
            (
                "AGENTHARBORFS_INTERPOSE_FAIL_FAST".to_string(),
                "1".to_string(),
            ),
        ])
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

        pub async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
            // Find required binaries first to fail fast
            let shim_path = find_shim_path()?;
            find_daemon_path()?;

            // Create temp directory for socket and backstore
            let temp_dir = tempfile::Builder::new()
                .prefix("agentharborfs-interpose-")
                .tempdir()
                .map_err(AgentHarborFsError::Io)?;

            let socket_path = temp_dir.path().join("agentharborfs.sock");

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

            // Build environment variables for command execution.
            let env_vars = command_env(&shim_path, &socket_path, &working_dir);

            // Store state
            let state = InterposeState {
                daemon,
                socket_path: socket_path.clone(),
                working_dir: working_dir.clone(),
                _temp_dir: temp_dir,
                shim_path,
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
        ) -> Result<CommandOutput, AgentHarborFsError> {
            // Extract env_vars from the mutex before any await point
            let env_vars = {
                let state_guard = self.state.lock().unwrap();
                let state = state_guard.as_ref().ok_or_else(|| {
                    AgentHarborFsError::InvalidConfig(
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
                AgentHarborFsError::CommandFailed(format!("Failed to execute {}: {}", command, e))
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

        pub async fn teardown(&self) -> Result<(), AgentHarborFsError> {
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

// =============================================================================
// Windows Interpose Implementation
// =============================================================================

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;
    use tokio::process::Command;
    use tokio::time::sleep;
    use tracing::{debug, info};

    use crate::config::BackstoreSpec;

    /// Internal state for an active Windows interpose session.
    struct InterposeState {
        /// Daemon child process handle
        daemon: tokio::process::Child,
        /// Named pipe path for daemon communication. Retained for
        /// diagnostics and future reconnect flows.
        #[allow(dead_code)]
        pipe_path: PathBuf,
        /// Working directory (lower dir for interpose)
        #[allow(dead_code)]
        working_dir: PathBuf,
        /// Temporary directory (kept alive for cleanup)
        _temp_dir: TempDir,
        /// Path to the interpose shim DLL. Retained for diagnostics
        /// and future re-injection flows.
        #[allow(dead_code)]
        dll_path: PathBuf,
        /// Environment variables to set when running commands
        env_vars: HashMap<String, String>,
    }

    impl InterposeState {
        /// Stop the daemon process.
        async fn stop(&mut self) -> Result<(), AgentHarborFsError> {
            debug!("Stopping interpose daemon");
            let _ = self.daemon.kill().await;
            Ok(())
        }
    }

    /// Find the agentharborfs-daemon.exe binary path.
    ///
    /// Shares the resolution order documented in [`super::binary_paths`], so a
    /// relocated `CARGO_TARGET_DIR` is honored here as it is on Unix.
    pub fn find_daemon_path() -> Result<PathBuf, AgentHarborFsError> {
        match crate::modes::binary_paths::find_executable(
            "agentharborfs-daemon.exe",
            Some("AGENTHARBORFS_DAEMON_BINARY"),
            Some("CARGO_BIN_EXE_agentharborfs-daemon"),
        ) {
            Ok(Some(path)) => Ok(path),
            Ok(None) => Err(AgentHarborFsError::DaemonError(format!(
                "agentharborfs-daemon.exe not found (searched: {}). Build with: cargo build -p agentharborfs-daemon",
                crate::modes::binary_paths::searched_description("agentharborfs-daemon.exe")
            ))),
            Err(explicit) => Err(AgentHarborFsError::DaemonError(format!(
                "AGENTHARBORFS_DAEMON_BINARY does not name an executable file: {}",
                explicit.display()
            ))),
        }
    }

    /// Find the interpose shim DLL path.
    pub fn find_dll_path() -> Result<PathBuf, AgentHarborFsError> {
        crate::modes::binary_paths::find_library(
            "agentharborfs_interpose_shim.dll",
            "agentharborfs_interpose_shim",
            "dll",
        )
        .ok_or_else(|| {
            AgentHarborFsError::DaemonError(format!(
                "Interpose shim DLL not found (searched: {}). \
                Build with: cargo build -p agentharborfs-interpose-shim",
                crate::modes::binary_paths::searched_description(
                    "agentharborfs_interpose_shim.dll"
                )
            ))
        })
    }

    /// Start the agentharborfs-daemon with the specified configuration.
    pub async fn start_daemon(
        config: &ModeConfig,
        pipe_path: &std::path::Path,
        working_dir: &std::path::Path,
        temp_dir: &std::path::Path,
    ) -> Result<tokio::process::Child, AgentHarborFsError> {
        let daemon_path = find_daemon_path()?;

        let mut cmd = Command::new(&daemon_path);

        match &config.backstore {
            BackstoreSpec::InMemory => {
                let backstore_dir = temp_dir.join("backstore");
                tokio::fs::create_dir_all(&backstore_dir).await?;
                cmd.arg("--backstore-mode")
                    .arg("HostFs")
                    .arg("--backstore-root")
                    .arg(&backstore_dir)
                    .arg("--lower-dir")
                    .arg(working_dir)
                    .arg(pipe_path);
            }
            BackstoreSpec::HostFs { root, .. } => {
                cmd.arg("--backstore-mode")
                    .arg("HostFs")
                    .arg("--backstore-root")
                    .arg(root)
                    .arg("--lower-dir")
                    .arg(working_dir)
                    .arg(pipe_path);
            }
            BackstoreSpec::RamDisk { size_mb } => {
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
                    .arg(pipe_path);
            }
        }

        info!(
            "Starting daemon: {} with backstore {:?}",
            daemon_path.display(),
            config.backstore.label()
        );

        // Discarding daemon stdio is safer than `Stdio::piped()` here: nothing
        // in this crate drains the pipes, so any verbose daemon logging would
        // eventually fill the ~64 KiB kernel pipe buffer and block the daemon
        // mid-response. That manifests downstream as `recvmsg` / `read response
        // length` timeouts in the shim and looks identical to a daemon hang.
        let daemon = cmd
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| {
                AgentHarborFsError::DaemonError(format!("Failed to spawn daemon: {}", e))
            })?;

        Ok(daemon)
    }

    /// Wait for the daemon's named pipe to be ready.
    pub async fn wait_for_pipe(
        pipe_path: &std::path::Path,
        timeout_duration: Duration,
    ) -> Result<(), AgentHarborFsError> {
        let pipe_name = ah_ipc::to_pipe_name(pipe_path);
        let start = Instant::now();
        let poll_interval = Duration::from_millis(50);

        while start.elapsed() < timeout_duration {
            // Try to open the pipe to verify it exists and is accepting connections
            match agentharborfs_daemon::named_pipe::SyncNamedPipeStream::connect(&pipe_name) {
                Ok(_stream) => {
                    debug!(
                        "Daemon pipe ready at {} after {:?}",
                        pipe_name,
                        start.elapsed()
                    );
                    return Ok(());
                }
                Err(_) => {
                    // Pipe not ready yet
                    debug!("Pipe not ready, waiting...");
                }
            }
            sleep(poll_interval).await;
        }

        Err(AgentHarborFsError::SetupTimeout(timeout_duration))
    }

    /// InterposeMode implementation for Windows.
    ///
    /// Uses Detours-based DLL injection to intercept Win32 filesystem APIs.
    pub struct InterposeModeImpl {
        state: Arc<Mutex<Option<InterposeState>>>,
    }

    impl InterposeModeImpl {
        pub fn new() -> Self {
            Self {
                state: Arc::new(Mutex::new(None)),
            }
        }

        pub async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
            // Find required binaries first to fail fast
            let dll_path = find_dll_path()?;
            find_daemon_path()?;

            // Create temp directory for pipe path and backstore
            let temp_dir = tempfile::Builder::new()
                .prefix("agentharborfs-interpose-")
                .tempdir()
                .map_err(AgentHarborFsError::Io)?;

            // Use a logical path that will be converted to \\.\pipe\... by the daemon
            let pipe_path = temp_dir.path().join("agentharborfs.pipe");

            // Determine working directory (lower dir)
            let working_dir = match &config.base_dir {
                Some(dir) => dir.clone(),
                None => {
                    let work_dir = temp_dir.path().join("working");
                    tokio::fs::create_dir_all(&work_dir).await?;
                    work_dir
                }
            };

            info!(
                "Setting up InterposeMode (Windows): pipe={}, working_dir={}",
                pipe_path.display(),
                working_dir.display()
            );

            // Start the daemon
            let daemon = start_daemon(config, &pipe_path, &working_dir, temp_dir.path()).await?;

            // Wait for pipe to be ready
            wait_for_pipe(&pipe_path, config.timeout).await?;

            // Build environment variables for command execution
            let pipe_name = ah_ipc::to_pipe_name(&pipe_path);
            let mut env_vars = HashMap::new();
            env_vars.insert("AGENTHARBORFS_INTERPOSE_PIPE".to_string(), pipe_name);
            env_vars.insert(
                "AGENTHARBORFS_INTERPOSE_DLL".to_string(),
                dll_path.to_string_lossy().to_string(),
            );
            env_vars.insert(
                "AGENTHARBORFS_INTERPOSE_ALLOWLIST".to_string(),
                "*".to_string(),
            );
            env_vars.insert("AGENTHARBORFS_INTERPOSE_LOG".to_string(), "1".to_string());
            env_vars.insert(
                "AGENTHARBORFS_INTERPOSE_FAIL_FAST".to_string(),
                "1".to_string(),
            );
            // Tell the shim DLL which directory to interpose (paths outside are passed through)
            env_vars.insert(
                "AGENTHARBORFS_INTERPOSE_WORKDIR".to_string(),
                working_dir.to_string_lossy().to_string(),
            );

            let state = InterposeState {
                daemon,
                pipe_path: pipe_path.clone(),
                working_dir: working_dir.clone(),
                _temp_dir: temp_dir,
                dll_path,
                env_vars: env_vars.clone(),
            };

            *self.state.lock().unwrap() = Some(state);

            Ok(SetupResult::with_env(working_dir, env_vars))
        }

        pub async fn execute_command(
            &self,
            command: &str,
            args: &[&str],
            working_dir: &std::path::Path,
        ) -> Result<CommandOutput, AgentHarborFsError> {
            let env_vars = {
                let state_guard = self.state.lock().unwrap();
                let state = state_guard.as_ref().ok_or_else(|| {
                    AgentHarborFsError::InvalidConfig(
                        "InterposeMode::execute_command() called before setup()".to_string(),
                    )
                })?;
                state.env_vars.clone()
            };

            let start = Instant::now();
            debug!("Executing command: {} {:?}", command, args);

            let mut cmd = Command::new(command);
            cmd.args(args)
                .current_dir(working_dir)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

            // Set interpose environment variables.
            // AGENTHARBORFS_INTERPOSE_DLL tells the child process to load the shim DLL.
            // AGENTHARBORFS_INTERPOSE_PIPE tells the shim where to connect.
            for (key, value) in &env_vars {
                cmd.env(key, value);
            }

            let output = cmd.output().await.map_err(|e| {
                AgentHarborFsError::CommandFailed(format!("Failed to execute {}: {}", command, e))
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

        pub async fn teardown(&self) -> Result<(), AgentHarborFsError> {
            let state_opt = {
                let mut guard = self.state.lock().unwrap();
                guard.take()
            };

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

// =============================================================================
// InterposeMode public type — dispatches to platform-specific impl
// =============================================================================

/// InterposeMode intercepts filesystem syscalls at the library level.
///
/// On macOS, uses DYLD_INSERT_LIBRARIES to inject a shim dylib.
/// On Linux, uses LD_PRELOAD to inject a shim shared library.
/// On Windows, uses Detours-based DLL injection.
/// Provides the most complete syscall coverage, supporting all capabilities.
///
/// # Example
///
/// ```ignore
/// use agentharborfs::modes::InterposeMode;
/// use agentharborfs::{AgentHarborFsMode, ModeConfig};
///
/// let mode = InterposeMode::new();
/// let config = ModeConfig::default();
/// let result = mode.setup(&config).await?;
/// let output = mode.execute_command("cat", &["test.txt"], &result.working_dir).await?;
/// mode.teardown().await?;
/// ```
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub struct InterposeMode {
    inner: unix_impl::InterposeModeImpl,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl InterposeMode {
    pub fn new() -> Self {
        Self {
            inner: unix_impl::InterposeModeImpl::new(),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Default for InterposeMode {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl std::fmt::Debug for InterposeMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterposeMode").finish()
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[async_trait]
impl AgentHarborFsMode for InterposeMode {
    fn name(&self) -> &'static str {
        "interpose"
    }

    async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
        self.inner.setup(config).await
    }

    async fn execute_command(
        &self,
        command: &str,
        args: &[&str],
        working_dir: &Path,
    ) -> Result<CommandOutput, AgentHarborFsError> {
        self.inner.execute_command(command, args, working_dir).await
    }

    async fn teardown(&self) -> Result<(), AgentHarborFsError> {
        self.inner.teardown().await
    }

    fn supports(&self, _capability: Capability) -> bool {
        true
    }
}

// Windows implementation
#[cfg(target_os = "windows")]
pub struct InterposeMode {
    inner: windows_impl::InterposeModeImpl,
}

#[cfg(target_os = "windows")]
impl InterposeMode {
    pub fn new() -> Self {
        Self {
            inner: windows_impl::InterposeModeImpl::new(),
        }
    }
}

#[cfg(target_os = "windows")]
impl Default for InterposeMode {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "windows")]
impl std::fmt::Debug for InterposeMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterposeMode").finish()
    }
}

#[cfg(target_os = "windows")]
#[async_trait]
impl AgentHarborFsMode for InterposeMode {
    fn name(&self) -> &'static str {
        "interpose"
    }

    async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
        self.inner.setup(config).await
    }

    async fn execute_command(
        &self,
        command: &str,
        args: &[&str],
        working_dir: &Path,
    ) -> Result<CommandOutput, AgentHarborFsError> {
        self.inner.execute_command(command, args, working_dir).await
    }

    async fn teardown(&self) -> Result<(), AgentHarborFsError> {
        self.inner.teardown().await
    }

    fn supports(&self, _capability: Capability) -> bool {
        true
    }
}

// Stub for platforms without interpose support
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
#[derive(Debug, Default)]
pub struct InterposeMode;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
impl InterposeMode {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
#[async_trait]
impl AgentHarborFsMode for InterposeMode {
    fn name(&self) -> &'static str {
        "interpose"
    }

    async fn setup(&self, _config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
        Err(AgentHarborFsError::InvalidConfig(
            "InterposeMode is not supported on this platform. Use FuseMode instead.".to_string(),
        ))
    }

    async fn execute_command(
        &self,
        _command: &str,
        _args: &[&str],
        _working_dir: &Path,
    ) -> Result<CommandOutput, AgentHarborFsError> {
        Err(AgentHarborFsError::InvalidConfig(
            "InterposeMode is not supported on this platform. Use FuseMode instead.".to_string(),
        ))
    }

    async fn teardown(&self) -> Result<(), AgentHarborFsError> {
        Ok(())
    }

    fn supports(&self, _capability: Capability) -> bool {
        false
    }
}

// Re-export utility functions for use by other crates
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use unix_impl::{find_daemon_path, find_shim_path};

#[cfg(target_os = "windows")]
pub use windows_impl::{find_daemon_path, find_dll_path};

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use ci_skip_tracker::skip_in_ci;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use std::io::Write;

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
        // On macOS, Linux, and Windows, interpose mode supports ioctl (native syscall interception)
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        {
            assert!(mode.supports(Capability::Ioctl));
        }
        // On other platforms, interpose mode is not supported
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            assert!(!mode.supports(Capability::Ioctl));
        }
    }

    /// Verifies that daemon and shim path lookups return existing files when built.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn test_find_binaries() {
        skip_in_ci!("interpose binaries may not be built in CI");

        if let Ok(path) = unix_impl::find_daemon_path() {
            assert!(path.exists(), "Daemon path exists: {}", path.display());
        }

        if let Ok(path) = unix_impl::find_shim_path() {
            assert!(path.exists(), "Shim path exists: {}", path.display());
        }
    }

    /// Protects the provenance contract between InterposeMode and the Unix shim.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn command_env_identifies_the_exact_workspace_root() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let workspace = std::path::PathBuf::from(format!(
            "/dev/shm/agentharborfs-command-env-{}-{unique}",
            std::process::id()
        ));
        let shim = std::path::Path::new("/opt/agentharborfs/libagentharborfs_interpose_shim.so");
        let socket = std::path::Path::new("/run/user/1000/agentharborfs.sock");
        let env = unix_impl::command_env(shim, socket, &workspace);

        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/agentharborfs");
        std::fs::create_dir_all(&log_dir).expect("create regression log directory");
        let log_path = log_dir.join(format!(
            "interpose-command-env-{}-{unique}.log",
            std::process::id()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create regression log");
        writeln!(log, "env={env:?}").expect("write regression log");

        assert_eq!(
            env.get("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT").map(String::as_str),
            Some(workspace.to_string_lossy().as_ref()),
            "InterposeMode must pass the exact workspace boundary to the shim; log: {}",
            log_path.display()
        );
        assert_eq!(
            env.get("AGENTHARBORFS_INTERPOSE_SOCKET").map(String::as_str),
            Some(socket.to_string_lossy().as_ref()),
            "workspace provenance must accompany the intended daemon socket; log: {}",
            log_path.display()
        );
    }
}
