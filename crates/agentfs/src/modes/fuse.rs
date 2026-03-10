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
//! # Sub-Modes
//!
//! FuseMode supports two sub-modes:
//!
//! - **Standalone mode** (default): Spawns `agentfs-fuse-host` as a child process.
//!   No sudo required on macOS with macFUSE.
//! - **Daemon mode**: Connects to an already-running `ah-fs-snapshots-daemon`.
//!   Requires sudo for the daemon.

use async_trait::async_trait;
use std::path::Path;

use crate::capability::Capability;
use crate::config::ModeConfig;
use crate::error::AgentFsError;
use crate::mode::AgentFsMode;
use crate::output::{CommandOutput, SetupResult};

// FUSE support on Linux and macOS
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod fuse_impl {
    use super::*;
    use crate::config::BackstoreSpec;
    use ah_fs_snapshots_daemon::client::{
        AgentfsFuseBackstore, AgentfsFuseMountRequest, AgentfsFuseState, AgentfsHostFsBackstore,
        AgentfsRamDiskBackstore, DaemonClient, get_default_socket_path,
    };
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use tempfile::TempDir;
    use tokio::process::{Child, Command};
    use tokio::time::{Duration, sleep, timeout};
    use tracing::{debug, info, warn};
    use uuid::Uuid;

    /// Convert BackstoreSpec to the daemon protocol type.
    fn backstore_to_proto(spec: &BackstoreSpec) -> Result<AgentfsFuseBackstore, AgentFsError> {
        Ok(match spec {
            BackstoreSpec::InMemory => AgentfsFuseBackstore::InMemory(Vec::new()),
            BackstoreSpec::HostFs {
                root,
                prefer_native,
            } => AgentfsFuseBackstore::HostFs(AgentfsHostFsBackstore {
                root: root
                    .to_str()
                    .ok_or_else(|| {
                        AgentFsError::InvalidConfig("hostfs root must be valid UTF-8".to_string())
                    })?
                    .as_bytes()
                    .to_vec(),
                prefer_native_snapshots: *prefer_native,
            }),
            BackstoreSpec::RamDisk { size_mb } => {
                AgentfsFuseBackstore::RamDisk(AgentfsRamDiskBackstore { size_mb: *size_mb })
            }
        })
    }

    /// State for standalone mode (spawns agentfs-fuse-host).
    struct StandaloneState {
        /// Child process running agentfs-fuse-host
        child: Child,
        /// Mount point path (kept for potential future use, e.g., diagnostics)
        #[allow(dead_code)]
        mount_point: PathBuf,
        /// Temporary directory (kept alive for cleanup)
        _temp_dir: TempDir,
    }

    /// State for daemon mode (connects to ah-fs-snapshots-daemon).
    struct DaemonState {
        /// Client for daemon communication
        client: DaemonClient,
        /// Mount point path
        mount_point: PathBuf,
        /// Socket path (kept for potential future use, e.g., diagnostics)
        #[allow(dead_code)]
        socket_path: PathBuf,
    }

    /// Internal state for FuseMode.
    enum FuseState {
        /// Standalone mode - spawns agentfs-fuse-host child process
        Standalone(StandaloneState),
        /// Daemon mode - connects to ah-fs-snapshots-daemon
        Daemon(DaemonState),
    }

    /// Find the agentfs-fuse-host binary path.
    pub fn find_fuse_host_path() -> Result<PathBuf, AgentFsError> {
        let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join(&profile);

        let host_path = root.join("agentfs-fuse-host");
        if host_path.exists() {
            return Ok(host_path);
        }

        Err(AgentFsError::DaemonError(format!(
            "agentfs-fuse-host binary not found at {}. Build with: cargo build -p agentfs-fuse-host",
            host_path.display()
        )))
    }

    /// Wait for the control file to be accessible, indicating the FUSE mount is ready.
    async fn wait_for_control_file(
        mount_point: &Path,
        timeout_duration: Duration,
    ) -> Result<(), AgentFsError> {
        let control_path = mount_point.join(".agentfs").join("control");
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

        Err(AgentFsError::SetupTimeout(timeout_duration))
    }

    /// Create a unique mount point directory.
    fn create_unique_mount_point(temp_dir: &Path) -> Result<PathBuf, AgentFsError> {
        let mount_point = temp_dir.join("mount");
        std::fs::create_dir_all(&mount_point)?;
        Ok(mount_point)
    }

    /// Start agentfs-fuse-host as a child process (standalone mode).
    async fn start_standalone(
        config: &ModeConfig,
    ) -> Result<(StandaloneState, PathBuf), AgentFsError> {
        let fuse_host_path = find_fuse_host_path()?;
        debug!("Found fuse_host_path: {}", fuse_host_path.display());

        // Create temp directory for mount point
        let temp_dir = tempfile::Builder::new()
            .prefix("agentfs-fuse-")
            .tempdir()
            .map_err(AgentFsError::Io)?;

        let mount_point = create_unique_mount_point(temp_dir.path())?;
        debug!("Created mount_point: {}", mount_point.display());

        info!(
            "Starting agentfs-fuse-host in standalone mode: mount_point={}",
            mount_point.display()
        );

        let mut cmd = Command::new(&fuse_host_path);
        cmd.arg(&mount_point).arg("--auto-unmount");

        // Configure backstore via config file
        let backstore = match &config.backstore {
            BackstoreSpec::InMemory => agentfs_core::config::BackstoreMode::InMemory,
            BackstoreSpec::HostFs {
                root,
                prefer_native,
            } => agentfs_core::config::BackstoreMode::HostFs {
                root: root.clone(),
                prefer_native_snapshots: *prefer_native,
            },
            BackstoreSpec::RamDisk { size_mb } => {
                agentfs_core::config::BackstoreMode::RamDisk { size_mb: *size_mb }
            }
        };

        // Configure overlay if base_dir is provided.
        // base_dir serves as the lower layer (read-only base filesystem),
        // while backstore is the upper layer (where writes go).
        //
        // For FUSE mode, we set workspace_roots=["/"] so that all VFS paths
        // are treated as writable workspace. This is necessary because:
        // - VFS paths in FUSE mode are like "/" or "/file.txt"
        // - lower_root is an absolute host path like "/tmp/lower"
        // - The default path classification would treat all VFS paths as
        //   "outside workspace" and block writes
        let overlay = if let Some(ref base_dir) = config.base_dir {
            agentfs_core::config::OverlayConfig {
                enabled: true,
                lower_root: Some(base_dir.clone()),
                path_policy: agentfs_core::config::PathPolicyConfig {
                    // Mark the entire VFS root as writable workspace
                    workspace_roots: vec![PathBuf::from("/")],
                    ..Default::default()
                },
                ..Default::default()
            }
        } else {
            agentfs_core::config::OverlayConfig::default()
        };

        // Get current user's uid/gid for proper permission handling.
        // With default_permissions mount option, the kernel enforces permission
        // checks based on file ownership. We need files to be owned by the
        // current user to allow writes.
        let current_uid = unsafe { libc::geteuid() };
        let current_gid = unsafe { libc::getegid() };

        let fs_config = agentfs_core::FsConfig {
            backstore,
            overlay,
            security: agentfs_core::config::SecurityPolicy {
                default_uid: current_uid,
                default_gid: current_gid,
                ..Default::default()
            },
            ..Default::default()
        };

        // Write config to temp file
        let config_path = temp_dir.path().join("config.json");
        let config_json = serde_json::to_string(&fs_config).map_err(|e| {
            AgentFsError::InvalidConfig(format!("Failed to serialize config: {}", e))
        })?;
        std::fs::write(&config_path, &config_json)?;
        cmd.arg("--config").arg(&config_path);

        cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| {
            AgentFsError::DaemonError(format!("Failed to spawn agentfs-fuse-host: {}", e))
        })?;

        // Wait for control file to be accessible
        let wait_result = wait_for_control_file(&mount_point, config.timeout).await;

        // If wait failed, check if child is still running and capture its output
        if wait_result.is_err() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    // Child exited - capture stderr
                    let mut stderr = String::new();
                    if let Some(mut err_stream) = child.stderr.take() {
                        use tokio::io::AsyncReadExt;
                        let _ = err_stream.read_to_string(&mut stderr).await;
                    }
                    return Err(AgentFsError::DaemonError(format!(
                        "agentfs-fuse-host exited with status {:?} before mount ready. stderr: {}",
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

        Ok((
            StandaloneState {
                child,
                mount_point: mount_point.clone(),
                _temp_dir: temp_dir,
            },
            mount_point,
        ))
    }

    /// Start via daemon mode (connects to ah-fs-snapshots-daemon).
    async fn start_daemon_mode(
        config: &ModeConfig,
    ) -> Result<(DaemonState, PathBuf), AgentFsError> {
        let socket_path = config
            .daemon_socket
            .clone()
            .unwrap_or_else(|| PathBuf::from(get_default_socket_path()));

        let client = DaemonClient::with_socket_path(&socket_path);

        if !client.socket_exists() {
            return Err(AgentFsError::DaemonError(format!(
                "Daemon socket not found at {}. Start the daemon first.",
                socket_path.display()
            )));
        }

        // Create unique mount point
        let mount_point = PathBuf::from(format!("/tmp/agentfs-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&mount_point)?;

        info!(
            "Mounting AgentFS FUSE via daemon: socket={}, mount_point={}",
            socket_path.display(),
            mount_point.display()
        );

        // Check for existing mount and unmount if needed
        if let Ok(status) = client.status_agentfs_fuse() {
            if AgentfsFuseState::from_code(status.state) == AgentfsFuseState::Running {
                info!("Unmounting existing AgentFS FUSE mount before reconfiguration");
                let _ = client.unmount_agentfs_fuse();
            }
        }

        // Create mount request
        let request = AgentfsFuseMountRequest {
            mount_point: mount_point
                .to_str()
                .ok_or_else(|| {
                    AgentFsError::InvalidConfig("mount point must be valid UTF-8".to_string())
                })?
                .as_bytes()
                .to_vec(),
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
            allow_other: true,
            allow_root: false,
            auto_unmount: true,
            writeback_cache: false,
            mount_timeout_ms: 15_000,
            backstore: backstore_to_proto(&config.backstore)?,
            materialization_mode: ah_fs_snapshots_daemon::types::AgentfsMaterializationMode::lazy(),
        };

        // Create hostfs root if needed
        if let BackstoreSpec::HostFs { root, .. } = &config.backstore {
            if !root.exists() {
                std::fs::create_dir_all(root)?;
            }
        }

        // Mount via daemon
        match client.mount_agentfs_fuse(request) {
            Ok(_status) => {
                // Wait for control file to be accessible
                wait_for_control_file(&mount_point, config.timeout).await?;
            }
            Err(e) => {
                // Cleanup mount point on failure
                let _ = std::fs::remove_dir(&mount_point);
                return Err(AgentFsError::MountFailed(format!(
                    "Failed to mount via daemon: {}",
                    e
                )));
            }
        }

        Ok((
            DaemonState {
                client,
                mount_point: mount_point.clone(),
                socket_path,
            },
            mount_point,
        ))
    }

    /// FuseMode implementation for Linux and macOS.
    pub struct FuseModeImpl {
        /// Internal state, set after setup() is called
        state: Arc<Mutex<Option<FuseState>>>,
    }

    impl FuseModeImpl {
        pub fn new() -> Self {
            Self {
                state: Arc::new(Mutex::new(None)),
            }
        }

        pub async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentFsError> {
            let (state, mount_point) = if config.fuse_standalone {
                let (standalone, mount_point) = start_standalone(config).await?;
                (FuseState::Standalone(standalone), mount_point)
            } else {
                let (daemon, mount_point) = start_daemon_mode(config).await?;
                (FuseState::Daemon(daemon), mount_point)
            };

            // Store state
            *self.state.lock().unwrap() = Some(state);

            // FuseMode doesn't need environment variables - the filesystem is already mounted
            Ok(SetupResult::new(mount_point))
        }

        pub async fn execute_command(
            &self,
            command: &str,
            args: &[&str],
            working_dir: &Path,
        ) -> Result<CommandOutput, AgentFsError> {
            // Verify setup was called
            {
                let state_guard = self.state.lock().unwrap();
                if state_guard.is_none() {
                    return Err(AgentFsError::InvalidConfig(
                        "FuseMode::execute_command() called before setup()".to_string(),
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

            // No environment injection needed for FUSE mode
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
            // Take the state out of the mutex
            let state_opt = {
                let mut guard = self.state.lock().unwrap();
                guard.take()
            };

            if let Some(state) = state_opt {
                match state {
                    FuseState::Standalone(mut standalone) => {
                        info!("Stopping standalone agentfs-fuse-host");

                        // Try graceful shutdown first (SIGTERM)
                        if let Err(e) = standalone.child.start_kill() {
                            warn!("Failed to send kill signal to agentfs-fuse-host: {}", e);
                        }

                        // Wait for process to exit with timeout
                        match timeout(Duration::from_secs(5), standalone.child.wait()).await {
                            Ok(Ok(status)) => {
                                debug!("agentfs-fuse-host exited with status: {:?}", status);
                            }
                            Ok(Err(e)) => {
                                warn!("Error waiting for agentfs-fuse-host: {}", e);
                            }
                            Err(_) => {
                                warn!(
                                    "agentfs-fuse-host did not exit gracefully, it will be force killed"
                                );
                                let _ = standalone.child.wait().await;
                            }
                        }

                        // Mount point cleanup is handled by auto_unmount flag and temp_dir drop
                    }
                    FuseState::Daemon(daemon) => {
                        info!("Unmounting AgentFS FUSE via daemon");

                        if let Err(e) = daemon.client.unmount_agentfs_fuse() {
                            warn!("Failed to unmount AgentFS FUSE via daemon: {}", e);
                            // Try force unmount as fallback
                            force_unmount(&daemon.mount_point).await;
                        }

                        // Cleanup mount point directory
                        if daemon.mount_point.exists() {
                            let _ = std::fs::remove_dir(&daemon.mount_point);
                        }
                    }
                }
            }

            Ok(())
        }
    }

    impl Default for FuseModeImpl {
        fn default() -> Self {
            Self::new()
        }
    }

    /// Force unmount a filesystem (last resort).
    async fn force_unmount(mount_point: &Path) {
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("umount").arg("-f").arg(mount_point).output().await;
        }
        #[cfg(target_os = "linux")]
        {
            let _ = Command::new("fusermount").arg("-uz").arg(mount_point).output().await;
        }
    }
}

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
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub struct FuseMode {
    inner: fuse_impl::FuseModeImpl,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl FuseMode {
    /// Creates a new FuseMode instance.
    pub fn new() -> Self {
        Self {
            inner: fuse_impl::FuseModeImpl::new(),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Default for FuseMode {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl std::fmt::Debug for FuseMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FuseMode").finish()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[async_trait]
impl AgentFsMode for FuseMode {
    fn name(&self) -> &'static str {
        "fuse"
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

    fn supports(&self, capability: Capability) -> bool {
        match capability {
            // ioctl is not supported on FUSE-T (macOS alternative to macFUSE)
            Capability::Ioctl => is_macfuse(),
        }
    }
}

/// Detects whether macFUSE is installed (vs FUSE-T).
///
/// macFUSE supports ioctl, while FUSE-T does not.
#[cfg(target_os = "macos")]
fn is_macfuse() -> bool {
    Path::new("/Library/Filesystems/macfuse.fs").exists()
}

#[cfg(target_os = "linux")]
fn is_macfuse() -> bool {
    // On Linux, we use libfuse which supports ioctl
    true
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn is_macfuse() -> bool {
    false
}

// Non-Linux/macOS stub implementation
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[derive(Debug, Default)]
pub struct FuseMode;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl FuseMode {
    /// Creates a new FuseMode instance (stub on unsupported platforms).
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[async_trait]
impl AgentFsMode for FuseMode {
    fn name(&self) -> &'static str {
        "fuse"
    }

    async fn setup(&self, _config: &ModeConfig) -> Result<SetupResult, AgentFsError> {
        Err(AgentFsError::InvalidConfig(
            "FuseMode is only supported on Linux and macOS.".to_string(),
        ))
    }

    async fn execute_command(
        &self,
        _command: &str,
        _args: &[&str],
        _working_dir: &Path,
    ) -> Result<CommandOutput, AgentFsError> {
        Err(AgentFsError::InvalidConfig(
            "FuseMode is only supported on Linux and macOS.".to_string(),
        ))
    }

    async fn teardown(&self) -> Result<(), AgentFsError> {
        Ok(())
    }

    fn supports(&self, _capability: Capability) -> bool {
        false
    }
}

// Re-export utility function for finding FUSE host binary (used by tests and other crates)
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unused_imports)]
pub use fuse_impl::find_fuse_host_path;

#[cfg(test)]
mod tests {
    use super::*;
    use ci_skip_tracker::skip_in_ci;

    // =========================================================================
    // Unit tests (no filesystem operations)
    // =========================================================================

    /// Verifies that FuseMode returns the correct mode name "fuse".
    #[test]
    fn test_fuse_mode_name() {
        let mode = FuseMode::new();
        assert_eq!(mode.name(), "fuse");
    }

    /// Verifies that querying ioctl capability support does not panic.
    #[test]
    fn test_fuse_mode_ioctl_support() {
        let mode = FuseMode::new();
        // Ioctl support depends on FUSE implementation:
        // - macFUSE: supports ioctl
        // - FUSE-T: does not support ioctl
        // - Linux libfuse: supports ioctl
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            // Just verify we can call supports() without panic
            let _supports_ioctl = mode.supports(Capability::Ioctl);
        }
    }

    /// Verifies that macFUSE detection logic executes without panicking.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn test_macfuse_detection() {
        // This test verifies the detection logic runs without panic
        let _is_macfuse = is_macfuse();
        // On macOS, should detect macFUSE vs FUSE-T
        // On Linux, should always return true (libfuse supports ioctl)
    }

    /// Verifies that the agentfs-fuse-host binary path lookup returns an existing file when built.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn test_find_fuse_host_binary() {
        // This test may fail if the binary isn't built, which is acceptable
        skip_in_ci!("FUSE binary may not be built in CI");

        match fuse_impl::find_fuse_host_path() {
            Ok(path) => {
                assert!(path.exists(), "FUSE host path exists: {}", path.display());
            }
            Err(_) => {
                // Binary not built yet - acceptable during development
            }
        }
    }

    // =========================================================================
    // Integration tests (actual filesystem operations)
    //
    // These tests require:
    // - macFUSE (macOS) or libfuse (Linux) to be installed
    // - agentfs-fuse-host binary to be built: cargo build -p agentfs-fuse-host
    //
    // Run with: cargo test -p agentfs -- --ignored
    // =========================================================================

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    mod integration {
        use super::*;
        use crate::config::{BackstoreSpec, ModeConfig};
        use ci_skip_tracker::skip_in_ci_async;
        use std::time::Duration;
        use tracing::warn;

        /// Check if FUSE is available on the system.
        fn fuse_available() -> bool {
            #[cfg(target_os = "macos")]
            {
                // Check for macFUSE or FUSE-T
                std::path::Path::new("/Library/Filesystems/macfuse.fs").exists()
                    || std::path::Path::new("/Library/Filesystems/fuse-t.fs").exists()
            }
            #[cfg(target_os = "linux")]
            {
                // Check for /dev/fuse
                std::path::Path::new("/dev/fuse").exists()
            }
        }

        /// Check if the agentfs-fuse-host binary is built with FUSE support.
        fn fuse_host_available() -> bool {
            fuse_impl::find_fuse_host_path().is_ok()
        }

        /// Check if the current process can access the FUSE device.
        ///
        /// On macOS, mounting FUSE filesystems requires elevated privileges or
        /// special permissions. This check attempts to open the macFUSE device
        /// to verify we have the necessary permissions.
        #[cfg(target_os = "macos")]
        fn fuse_device_accessible() -> bool {
            use std::fs::OpenOptions;
            // Try common macFUSE device paths
            let device_paths = ["/dev/osxfuse0", "/dev/macfuse0"];
            for path in device_paths {
                if std::path::Path::new(path).exists() {
                    // Try to open with read/write
                    if OpenOptions::new().read(true).write(true).open(path).is_ok() {
                        return true;
                    }
                }
            }
            false
        }

        #[cfg(target_os = "linux")]
        fn fuse_device_accessible() -> bool {
            use std::fs::OpenOptions;
            // On Linux, /dev/fuse is typically accessible to the fuse group
            OpenOptions::new().read(true).write(true).open("/dev/fuse").is_ok()
        }

        /// Check that FUSE infrastructure is available.
        ///
        /// Returns `true` if FUSE is available and tests should run.
        /// Returns `false` on macOS if FUSE infrastructure is missing (graceful skip).
        /// Panics on Linux if FUSE infrastructure is missing (hard requirement).
        fn require_fuse_or_skip() -> bool {
            if !fuse_available() {
                #[cfg(target_os = "linux")]
                panic!("FUSE not installed (libfuse). This is required on Linux.");
                #[cfg(not(target_os = "linux"))]
                {
                    warn!("Skipping test: FUSE not installed (macFUSE/FUSE-T)");
                    return false;
                }
            }
            if !fuse_host_available() {
                #[cfg(target_os = "linux")]
                panic!(
                    "agentfs-fuse-host not built. Run: cargo build -p agentfs-fuse-host --features fuse"
                );
                #[cfg(not(target_os = "linux"))]
                {
                    warn!("Skipping test: agentfs-fuse-host not built");
                    return false;
                }
            }
            #[cfg(target_os = "macos")]
            {
                let kext_check = std::process::Command::new("kextstat")
                    .arg("-l")
                    .arg("-b")
                    .arg("io.macfuse.filesystems.macfuse")
                    .output();
                if let Ok(output) = kext_check {
                    if !output.status.success() || output.stdout.is_empty() {
                        warn!("Skipping test: macFUSE kernel extension not loaded");
                        return false;
                    }
                }
            }

            // Check if we can access the FUSE device (have permissions to mount)
            if !fuse_device_accessible() {
                #[cfg(target_os = "linux")]
                panic!(
                    "Cannot access /dev/fuse. Ensure you are in the 'fuse' group or run with sudo."
                );
                #[cfg(not(target_os = "linux"))]
                {
                    warn!("Skipping test: FUSE device not accessible (permissions issue)");
                    return false;
                }
            }

            true
        }

        /// Test that FuseMode can set up and tear down in standalone mode.
        ///
        /// This test verifies:
        /// - Spawning agentfs-fuse-host as a child process
        /// - Waiting for the control file to be accessible
        /// - Graceful teardown of the FUSE mount
        #[tokio::test]
        async fn test_fuse_mode_standalone_setup_teardown() {
            skip_in_ci_async!("FUSE filesystem not available in CI runners");
            if !require_fuse_or_skip() {
                return;
            }

            let mode = FuseMode::new();
            let config = ModeConfig {
                backstore: BackstoreSpec::InMemory,
                timeout: Duration::from_secs(30),
                fuse_standalone: true,
                ..Default::default()
            };

            // Setup should succeed and return a working directory
            let result = mode.setup(&config).await;
            match result {
                Ok(setup_result) => {
                    assert!(
                        setup_result.working_dir.exists(),
                        "Mount point should exist: {}",
                        setup_result.working_dir.display()
                    );

                    // Control file should be accessible
                    let control_path = setup_result.working_dir.join(".agentfs").join("control");
                    assert!(
                        control_path.exists(),
                        "Control file should exist: {}",
                        control_path.display()
                    );

                    // Teardown should succeed
                    let teardown_result = mode.teardown().await;
                    assert!(
                        teardown_result.is_ok(),
                        "Teardown failed: {:?}",
                        teardown_result.err()
                    );
                }
                Err(e) => {
                    // Print helpful error message
                    warn!("Setup failed: {:?}", e);
                    warn!("This may indicate:");
                    warn!("  - macFUSE/libfuse is not properly installed");
                    warn!("  - The agentfs-fuse-host binary crashed on startup");
                    warn!("  - Permissions issue with FUSE mount");
                    panic!("FuseMode setup failed: {:?}", e);
                }
            }
        }

        /// Test that FuseMode can execute a simple command against the FUSE mount.
        ///
        /// This test verifies:
        /// - Commands run in the context of the FUSE mount
        /// - stdout/stderr are captured correctly
        /// - Exit codes are reported correctly
        #[tokio::test]
        async fn test_fuse_mode_execute_command() {
            skip_in_ci_async!("FUSE filesystem not available in CI runners");
            if !require_fuse_or_skip() {
                return;
            }

            let mode = FuseMode::new();
            let config = ModeConfig {
                backstore: BackstoreSpec::InMemory,
                timeout: Duration::from_secs(30),
                fuse_standalone: true,
                ..Default::default()
            };

            let setup_result = mode
                .setup(&config)
                .await
                .expect("Setup should succeed for execute_command test");

            // Execute 'ls' command - should succeed on the mount point
            let output = mode
                .execute_command("ls", &["-la"], &setup_result.working_dir)
                .await
                .expect("ls command should succeed");

            assert_eq!(output.exit_code, 0, "ls should exit with code 0");
            assert!(
                !output.stdout.is_empty(),
                "ls should produce some output for the mount point"
            );

            // Execute 'echo' command to verify stdout capture
            let echo_output = mode
                .execute_command("echo", &["hello", "fuse"], &setup_result.working_dir)
                .await
                .expect("echo command should succeed");

            assert_eq!(echo_output.exit_code, 0);
            let stdout_str = String::from_utf8_lossy(&echo_output.stdout);
            assert!(
                stdout_str.contains("hello fuse"),
                "echo output should contain 'hello fuse', got: {}",
                stdout_str
            );

            // Teardown
            mode.teardown()
                .await
                .expect("Teardown should succeed after execute_command test");
        }

        /// Test that FuseMode can create and read files on the FUSE mount.
        ///
        /// This test verifies actual filesystem operations work through FUSE.
        #[tokio::test]
        async fn test_fuse_mode_file_operations() {
            skip_in_ci_async!("FUSE filesystem not available in CI runners");
            if !require_fuse_or_skip() {
                return;
            }

            let mode = FuseMode::new();
            let config = ModeConfig {
                backstore: BackstoreSpec::InMemory,
                timeout: Duration::from_secs(30),
                fuse_standalone: true,
                ..Default::default()
            };

            let setup_result = mode
                .setup(&config)
                .await
                .expect("Setup should succeed for file_operations test");

            let test_file = setup_result.working_dir.join("test_file.txt");
            let test_content = "Hello from FuseMode integration test!";

            // Create a file using shell commands (via execute_command)
            // We use sh -c to handle the redirection
            let write_output = mode
                .execute_command(
                    "sh",
                    &[
                        "-c",
                        &format!("echo '{}' > '{}'", test_content, test_file.display()),
                    ],
                    &setup_result.working_dir,
                )
                .await
                .expect("write command should succeed");

            assert_eq!(
                write_output.exit_code,
                0,
                "write should exit with code 0, stderr: {}",
                String::from_utf8_lossy(&write_output.stderr)
            );

            // Read the file back
            let read_output = mode
                .execute_command(
                    "cat",
                    &[test_file.to_str().unwrap()],
                    &setup_result.working_dir,
                )
                .await
                .expect("cat command should succeed");

            assert_eq!(read_output.exit_code, 0, "cat should exit with code 0");
            let read_content = String::from_utf8_lossy(&read_output.stdout);
            assert!(
                read_content.contains(test_content),
                "File content should contain '{}', got: {}",
                test_content,
                read_content
            );

            // Teardown
            mode.teardown()
                .await
                .expect("Teardown should succeed after file_operations test");
        }

        /// Test that teardown handles already-unmounted filesystems gracefully.
        #[tokio::test]
        async fn test_fuse_mode_teardown_idempotent() {
            skip_in_ci_async!("FUSE filesystem not available in CI runners");
            if !require_fuse_or_skip() {
                return;
            }

            let mode = FuseMode::new();
            let config = ModeConfig {
                backstore: BackstoreSpec::InMemory,
                timeout: Duration::from_secs(30),
                fuse_standalone: true,
                ..Default::default()
            };

            let _setup_result = mode
                .setup(&config)
                .await
                .expect("Setup should succeed for teardown_idempotent test");

            // First teardown should succeed
            mode.teardown().await.expect("First teardown should succeed");

            // Second teardown should also succeed (idempotent)
            let second_teardown = mode.teardown().await;
            assert!(
                second_teardown.is_ok(),
                "Second teardown should be idempotent, got: {:?}",
                second_teardown.err()
            );
        }
    }
}
