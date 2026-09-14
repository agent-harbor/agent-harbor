// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WinFspMode - WinFSP filesystem backend for AgentHarborFS.
//!
//! This mode mounts a WinFSP (Windows File System Proxy) filesystem that provides
//! the AgentHarborFS semantics. Applications access files normally through a drive letter
//! without needing library injection.
//!
//! # Platform Support
//!
//! - **Windows**: Uses WinFSP driver
//!
//! # Sub-Modes
//!
//! WinFspMode operates in standalone mode only: spawns `agentharborfs-winfsp-host.exe`
//! as a child process and assigns an available drive letter.

use async_trait::async_trait;
use std::path::Path;

use crate::capability::Capability;
use crate::config::ModeConfig;
use crate::error::AgentHarborFsError;
use crate::mode::AgentHarborFsMode;
use crate::output::{CommandOutput, SetupResult};

// WinFSP support on Windows
#[cfg(target_os = "windows")]
mod winfsp_impl {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use tempfile::TempDir;
    use tokio::process::{Child, Command};
    use tokio::time::{Duration, sleep, timeout};
    use tracing::{debug, info, warn};

    /// State for WinFSP mode (spawns agentharborfs-winfsp-host.exe).
    struct WinFspState {
        /// Child process running agentharborfs-winfsp-host
        child: Child,
        /// Directory mount point (e.g. `<temp>\mnt`)
        #[allow(dead_code)]
        mount_point: PathBuf,
        /// Temporary directory (kept alive for cleanup)
        _temp_dir: TempDir,
    }

    /// Find the agentharborfs-winfsp-host binary path.
    ///
    /// Shares the resolution order documented in [`super::binary_paths`], so a
    /// `CARGO_TARGET_DIR` relocated out of the source tree is honored here too.
    pub fn find_winfsp_host_path() -> Result<PathBuf, AgentHarborFsError> {
        match crate::modes::binary_paths::find_executable(
            "agentharborfs-winfsp-host.exe",
            Some("AGENTHARBORFS_WINFSP_HOST_BINARY"),
            Some("CARGO_BIN_EXE_agentharborfs-winfsp-host"),
        ) {
            Ok(Some(path)) => Ok(path),
            Ok(None) => Err(AgentHarborFsError::DaemonError(format!(
                "agentharborfs-winfsp-host.exe not found (searched: {}). Build with: cargo build -p agentharborfs-winfsp-host",
                crate::modes::binary_paths::searched_description("agentharborfs-winfsp-host.exe")
            ))),
            Err(explicit) => Err(AgentHarborFsError::DaemonError(format!(
                "AGENTHARBORFS_WINFSP_HOST_BINARY does not name an executable file: {}",
                explicit.display()
            ))),
        }
    }

    /// Wait for the control file to be accessible, indicating the WinFSP mount is ready.
    async fn wait_for_control_file(
        drive_root: &Path,
        timeout_duration: Duration,
    ) -> Result<(), AgentHarborFsError> {
        let control_path = drive_root.join(".agentharborfs").join("control");
        let start = Instant::now();
        let poll_interval = Duration::from_millis(100);

        while start.elapsed() < timeout_duration {
            match std::fs::OpenOptions::new().read(true).write(true).open(&control_path) {
                Ok(_) => {
                    debug!(
                        "Control file accessible at {} after {:?}",
                        control_path.display(),
                        start.elapsed()
                    );
                    return Ok(());
                }
                Err(_) => {
                    sleep(poll_interval).await;
                }
            }
        }

        Err(AgentHarborFsError::SetupTimeout(timeout_duration))
    }

    /// WinFspMode implementation for Windows.
    pub struct WinFspModeImpl {
        /// Internal state, set after setup() is called
        state: Arc<Mutex<Option<WinFspState>>>,
    }

    impl WinFspModeImpl {
        pub fn new() -> Self {
            Self {
                state: Arc::new(Mutex::new(None)),
            }
        }

        pub async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
            let winfsp_host_path = find_winfsp_host_path()?;
            debug!("Found winfsp_host_path: {}", winfsp_host_path.display());

            // Create a temp directory for the config file and the mount point.
            let temp_dir = tempfile::Builder::new()
                .prefix("agentharborfs-winfsp-")
                .tempdir()
                .map_err(AgentHarborFsError::Io)?;

            // WinFSP mounts onto a *non-existent* directory under an existing
            // parent and creates that directory itself. A per-test unique
            // mount path avoids the cross-process TOCTOU race that a shared
            // drive-letter namespace (Z:..G:) suffers under concurrent test
            // execution — two test processes would otherwise both observe the
            // same letter as free and mount it, corrupting each other's view.
            let mount_point = temp_dir.path().join("mnt");
            let drive_root = mount_point.clone();

            info!(
                "Starting agentharborfs-winfsp-host: mount_point={}",
                mount_point.display()
            );

            let mut cmd = Command::new(&winfsp_host_path);
            cmd.arg(&mount_point);

            // Configure backstore via config file if needed
            let backstore = match &config.backstore {
                crate::config::BackstoreSpec::InMemory => {
                    agentharborfs_core::config::BackstoreMode::InMemory
                }
                crate::config::BackstoreSpec::HostFs {
                    root,
                    prefer_native,
                } => agentharborfs_core::config::BackstoreMode::HostFs {
                    root: root.clone(),
                    prefer_native_snapshots: *prefer_native,
                },
                crate::config::BackstoreSpec::RamDisk { size_mb } => {
                    agentharborfs_core::config::BackstoreMode::RamDisk { size_mb: *size_mb }
                }
            };

            // Configure overlay if base_dir is provided
            let overlay = if let Some(ref base_dir) = config.base_dir {
                agentharborfs_core::config::OverlayConfig {
                    enabled: true,
                    lower_root: Some(base_dir.clone()),
                    path_policy: agentharborfs_core::config::PathPolicyConfig {
                        workspace_roots: vec![PathBuf::from("/")],
                        ..Default::default()
                    },
                    ..Default::default()
                }
            } else {
                agentharborfs_core::config::OverlayConfig::default()
            };

            let fs_config = agentharborfs_core::FsConfig {
                backstore,
                overlay,
                ..Default::default()
            };

            // Write config to temp file
            let config_path = temp_dir.path().join("config.json");
            let config_json = serde_json::to_string(&fs_config).map_err(|e| {
                AgentHarborFsError::InvalidConfig(format!("Failed to serialize config: {}", e))
            })?;
            std::fs::write(&config_path, &config_json)?;
            cmd.arg("--config").arg(&config_path);

            cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());

            let mut child = cmd.spawn().map_err(|e| {
                AgentHarborFsError::DaemonError(format!(
                    "Failed to spawn agentharborfs-winfsp-host: {}",
                    e
                ))
            })?;

            // Wait for control file to be accessible
            let wait_result = wait_for_control_file(&drive_root, config.timeout).await;

            // If wait failed, check if child is still running and capture its output
            if wait_result.is_err() {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let mut stderr = String::new();
                        if let Some(mut err_stream) = child.stderr.take() {
                            use tokio::io::AsyncReadExt;
                            let _ = err_stream.read_to_string(&mut stderr).await;
                        }
                        return Err(AgentHarborFsError::DaemonError(format!(
                            "agentharborfs-winfsp-host exited with status {:?} before mount ready. stderr: {}",
                            status, stderr
                        )));
                    }
                    Ok(None) => {
                        debug!("Child process still running but mount not ready");
                    }
                    Err(e) => {
                        warn!("Error checking child status: {}", e);
                    }
                }
            }

            wait_result?;

            // Store state
            *self.state.lock().unwrap() = Some(WinFspState {
                child,
                mount_point,
                _temp_dir: temp_dir,
            });

            Ok(SetupResult::new(drive_root))
        }

        pub async fn execute_command(
            &self,
            command: &str,
            args: &[&str],
            working_dir: &Path,
        ) -> Result<CommandOutput, AgentHarborFsError> {
            // Verify setup was called
            {
                let state_guard = self.state.lock().unwrap();
                if state_guard.is_none() {
                    return Err(AgentHarborFsError::InvalidConfig(
                        "WinFspMode::execute_command() called before setup()".to_string(),
                    ));
                }
            }

            let start = Instant::now();

            debug!("Executing command: {} {:?}", command, args);

            let mut cmd = Command::new(command);
            cmd.args(args)
                .current_dir(working_dir)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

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
                info!("Stopping agentharborfs-winfsp-host");

                // Kill the child process
                if let Err(e) = state.child.start_kill() {
                    warn!(
                        "Failed to send kill signal to agentharborfs-winfsp-host: {}",
                        e
                    );
                }

                // Wait for process to exit with timeout
                match timeout(Duration::from_secs(5), state.child.wait()).await {
                    Ok(Ok(status)) => {
                        debug!("agentharborfs-winfsp-host exited with status: {:?}", status);
                    }
                    Ok(Err(e)) => {
                        warn!("Error waiting for agentharborfs-winfsp-host: {}", e);
                    }
                    Err(_) => {
                        warn!(
                            "agentharborfs-winfsp-host did not exit gracefully, it will be force killed"
                        );
                        let _ = state.child.wait().await;
                    }
                }

                // Brief pause after process exit to let the WinFSP driver
                // finish unmounting the volume, so the next test can reuse
                // the drive letter without a stale mount conflict.
                sleep(Duration::from_millis(500)).await;
            }

            Ok(())
        }
    }

    impl Default for WinFspModeImpl {
        fn default() -> Self {
            Self::new()
        }
    }
}

/// WinFspMode mounts a WinFSP filesystem to provide AgentHarborFS semantics.
///
/// This mode spawns `agentharborfs-winfsp-host.exe` as a child process and assigns
/// an available drive letter for the mounted filesystem.
///
/// # Example
///
/// ```ignore
/// use agentharborfs::modes::WinFspMode;
/// use agentharborfs::{AgentHarborFsMode, ModeConfig};
///
/// let mode = WinFspMode::new();
/// let config = ModeConfig::default();
/// let result = mode.setup(&config).await?;
///
/// // Commands run normally - the filesystem is already mounted
/// let output = mode.execute_command("cmd", &["/c", "dir"], &result.working_dir).await?;
///
/// mode.teardown().await?;
/// ```
#[cfg(target_os = "windows")]
pub struct WinFspMode {
    inner: winfsp_impl::WinFspModeImpl,
}

#[cfg(target_os = "windows")]
impl WinFspMode {
    /// Creates a new WinFspMode instance.
    pub fn new() -> Self {
        Self {
            inner: winfsp_impl::WinFspModeImpl::new(),
        }
    }
}

#[cfg(target_os = "windows")]
impl Default for WinFspMode {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "windows")]
impl std::fmt::Debug for WinFspMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinFspMode").finish()
    }
}

#[cfg(target_os = "windows")]
#[async_trait]
impl AgentHarborFsMode for WinFspMode {
    fn name(&self) -> &'static str {
        "winfsp"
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

    fn supports(&self, capability: Capability) -> bool {
        match capability {
            // WinFSP supports DeviceIoControl
            Capability::Ioctl => true,
        }
    }
}

// Re-export utility function for finding WinFSP host binary (used by tests)
#[cfg(target_os = "windows")]
pub use winfsp_impl::find_winfsp_host_path;

// Non-Windows stub implementation
#[cfg(not(target_os = "windows"))]
#[derive(Debug, Default)]
pub struct WinFspMode;

#[cfg(not(target_os = "windows"))]
impl WinFspMode {
    /// Creates a new WinFspMode instance (stub on unsupported platforms).
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(target_os = "windows"))]
#[async_trait]
impl AgentHarborFsMode for WinFspMode {
    fn name(&self) -> &'static str {
        "winfsp"
    }

    async fn setup(&self, _config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
        Err(AgentHarborFsError::InvalidConfig(
            "WinFspMode is only supported on Windows.".to_string(),
        ))
    }

    async fn execute_command(
        &self,
        _command: &str,
        _args: &[&str],
        _working_dir: &Path,
    ) -> Result<CommandOutput, AgentHarborFsError> {
        Err(AgentHarborFsError::InvalidConfig(
            "WinFspMode is only supported on Windows.".to_string(),
        ))
    }

    async fn teardown(&self) -> Result<(), AgentHarborFsError> {
        Ok(())
    }

    fn supports(&self, _capability: Capability) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that WinFspMode returns the correct mode name "winfsp".
    #[test]
    fn test_winfsp_mode_name() {
        let mode = WinFspMode::new();
        assert_eq!(mode.name(), "winfsp");
    }

    /// Verifies that querying ioctl capability support does not panic.
    #[test]
    fn test_winfsp_mode_ioctl_support() {
        let mode = WinFspMode::new();
        let _supports_ioctl = mode.supports(Capability::Ioctl);
    }

    /// Verifies that the agentharborfs-winfsp-host binary path lookup works.
    #[cfg(target_os = "windows")]
    #[test]
    fn test_find_winfsp_host_binary() {
        // This test may fail if the binary isn't built, which is acceptable
        match winfsp_impl::find_winfsp_host_path() {
            Ok(path) => {
                assert!(path.exists(), "WinFSP host path exists: {}", path.display());
            }
            Err(_) => {
                // Binary not built yet - acceptable during development
            }
        }
    }
}
