// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FuseMode - FUSE filesystem backend for AgentHarborFS.
//!
//! This mode mounts a FUSE (Filesystem in Userspace) filesystem that provides
//! the AgentHarborFS semantics. Applications access files normally through the mount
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
//! - **Standalone mode** (default): Spawns `agentharborfs-fuse-host` as a child process.
//!   No sudo required on macOS with macFUSE.
//! - **Daemon mode**: Connects to an already-running `ah-fs-snapshots-daemon`.
//!   Requires sudo for the daemon.

use async_trait::async_trait;
use std::path::Path;

use crate::capability::Capability;
use crate::config::ModeConfig;
use crate::error::AgentHarborFsError;
use crate::mode::AgentHarborFsMode;
use crate::output::{CommandOutput, SetupResult};

// FUSE support on Linux and macOS
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod fuse_impl {
    use super::*;
    use crate::config::BackstoreSpec;
    use ah_fs_snapshots_daemon::client::{
        AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsFuseState,
        AgentHarborFsHostFsBackstore, AgentHarborFsRamDiskBackstore, DaemonClient,
        get_default_socket_path,
    };
    use ah_process_output::ReliableOutput;
    use std::path::PathBuf;
    use std::process::{Child as StdChild, Command as StdCommand, Stdio};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use tempfile::TempDir;
    use tokio::process::Command;
    use tokio::time::{Duration, sleep};
    use tracing::{debug, info, warn};
    use uuid::Uuid;

    /// Convert BackstoreSpec to the daemon protocol type.
    fn backstore_to_proto(
        spec: &BackstoreSpec,
    ) -> Result<AgentHarborFsFuseBackstore, AgentHarborFsError> {
        Ok(match spec {
            BackstoreSpec::InMemory => AgentHarborFsFuseBackstore::InMemory(Vec::new()),
            BackstoreSpec::HostFs {
                root,
                prefer_native,
            } => AgentHarborFsFuseBackstore::HostFs(AgentHarborFsHostFsBackstore {
                root: root
                    .to_str()
                    .ok_or_else(|| {
                        AgentHarborFsError::InvalidConfig(
                            "hostfs root must be valid UTF-8".to_string(),
                        )
                    })?
                    .as_bytes()
                    .to_vec(),
                prefer_native_snapshots: *prefer_native,
            }),
            BackstoreSpec::RamDisk { size_mb } => {
                AgentHarborFsFuseBackstore::RamDisk(AgentHarborFsRamDiskBackstore {
                    size_mb: *size_mb,
                })
            }
        })
    }

    /// State for standalone mode (spawns agentharborfs-fuse-host).
    struct StandaloneState {
        /// Child process running agentharborfs-fuse-host
        child: StdChild,
        /// Mount point path (kept for potential future use, e.g., diagnostics)
        #[allow(dead_code)]
        mount_point: PathBuf,
        /// Temporary directory (kept alive for cleanup)
        _temp_dir: TempDir,
    }

    impl Drop for StandaloneState {
        fn drop(&mut self) {
            cleanup_standalone_process_blocking(&mut self.child, &self.mount_point);
        }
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
        /// Standalone mode - spawns agentharborfs-fuse-host child process
        Standalone(StandaloneState),
        /// Daemon mode - connects to ah-fs-snapshots-daemon
        Daemon(DaemonState),
    }

    /// Find the `agentharborfs-fuse-host` binary used by standalone mounts.
    ///
    /// Nix relocates Cargo output through `CARGO_TARGET_DIR`, so consulting only
    /// the source tree's `target/` directory can silently launch an obsolete
    /// binary. Prefer Cargo's explicit binary/target paths, then a packaged
    /// sibling and `PATH`, with the source-tree target retained as a final
    /// compatibility fallback.
    pub fn find_fuse_host_path() -> Result<PathBuf, AgentHarborFsError> {
        let binary_name = if cfg!(windows) {
            "agentharborfs-fuse-host.exe"
        } else {
            "agentharborfs-fuse-host"
        };
        match crate::modes::binary_paths::find_executable(
            binary_name,
            Some("AGENTHARBORFS_FUSE_HOST_BINARY"),
            Some("CARGO_BIN_EXE_agentharborfs-fuse-host"),
        ) {
            Ok(Some(path)) => Ok(path),
            Ok(None) => Err(AgentHarborFsError::DaemonError(format!(
                "agentharborfs-fuse-host binary not found (searched: {}). Build with: cargo build -p agentharborfs-fuse-host --features fuse",
                crate::modes::binary_paths::searched_description(binary_name)
            ))),
            Err(explicit) => Err(AgentHarborFsError::DaemonError(format!(
                "AGENTHARBORFS_FUSE_HOST_BINARY does not name an executable file: {}",
                explicit.display()
            ))),
        }
    }

    /// Wait for the mount to be visible in the OS mount table.
    ///
    /// Avoid probing paths inside the FUSE mount here. On macOS, a not-quite-ready
    /// or wedged macFUSE mount can block a `stat`/`open` syscall indefinitely,
    /// which defeats Rust-side timeouts and leaves the test process stuck.
    async fn wait_for_control_file(
        mount_point: &Path,
        timeout_duration: Duration,
    ) -> Result<(), AgentHarborFsError> {
        let start = Instant::now();
        let poll_interval = Duration::from_millis(100);

        while start.elapsed() < timeout_duration {
            if mount_point_visible(mount_point) {
                debug!(
                    "FUSE mount visible at {} after {:?}",
                    mount_point.display(),
                    start.elapsed()
                );
                return Ok(());
            }
            sleep(poll_interval).await;
        }

        Err(AgentHarborFsError::SetupTimeout(timeout_duration))
    }

    fn mount_point_visible(mount_point: &Path) -> bool {
        let Ok(output) = StdCommand::new("mount").reliable_output() else {
            return false;
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        mount_output_contains_path(&stdout, mount_point)
    }

    fn mount_output_contains_path(output: &str, mount_point: &Path) -> bool {
        let mount = mount_point.to_string_lossy();
        output.lines().any(|line| {
            line.contains(&format!(" on {} ", mount))
                || line.contains(&format!(" on {} (", mount))
                || line.ends_with(&format!(" on {}", mount))
        })
    }

    async fn wait_std_child_exit(
        child: &mut StdChild,
        wait_duration: Duration,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        let start = Instant::now();
        let poll_interval = Duration::from_millis(100);

        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Some(status));
            }
            if start.elapsed() >= wait_duration {
                return Ok(None);
            }
            sleep(poll_interval).await;
        }
    }

    fn wait_std_child_exit_blocking(
        child: &mut StdChild,
        wait_duration: Duration,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        let start = Instant::now();
        let poll_interval = Duration::from_millis(100);

        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Some(status));
            }
            if start.elapsed() >= wait_duration {
                return Ok(None);
            }
            std::thread::sleep(poll_interval);
        }
    }

    fn read_process_log(path: &Path) -> String {
        const MAX_LOG_BYTES: usize = 64 * 1024;

        let Ok(bytes) = std::fs::read(path) else {
            return String::new();
        };

        let bytes = if bytes.len() > MAX_LOG_BYTES {
            &bytes[bytes.len() - MAX_LOG_BYTES..]
        } else {
            &bytes
        };

        String::from_utf8_lossy(bytes).into_owned()
    }

    /// Create a unique mount point directory.
    fn create_unique_mount_point(temp_dir: &Path) -> Result<PathBuf, AgentHarborFsError> {
        let mount_point = temp_dir.join("mount");
        std::fs::create_dir_all(&mount_point)?;
        Ok(mount_point)
    }

    /// Start agentharborfs-fuse-host as a child process (standalone mode).
    async fn start_standalone(
        config: &ModeConfig,
    ) -> Result<(StandaloneState, PathBuf), AgentHarborFsError> {
        let fuse_host_path = find_fuse_host_path()?;
        debug!("Found fuse_host_path: {}", fuse_host_path.display());

        // Create temp directory for mount point
        let temp_dir = tempfile::Builder::new()
            .prefix("agentharborfs-fuse-")
            .tempdir()
            .map_err(AgentHarborFsError::Io)?;

        let mount_point = create_unique_mount_point(temp_dir.path())?;
        debug!("Created mount_point: {}", mount_point.display());

        info!(
            "Starting agentharborfs-fuse-host in standalone mode: mount_point={}",
            mount_point.display()
        );

        let mut cmd = StdCommand::new(&fuse_host_path);
        cmd.arg(&mount_point).arg("--auto-unmount");

        // Configure backstore via config file
        let backstore = match &config.backstore {
            BackstoreSpec::InMemory => agentharborfs_core::config::BackstoreMode::InMemory,
            BackstoreSpec::HostFs {
                root,
                prefer_native,
            } => agentharborfs_core::config::BackstoreMode::HostFs {
                root: root.clone(),
                prefer_native_snapshots: *prefer_native,
            },
            BackstoreSpec::RamDisk { size_mb } => {
                agentharborfs_core::config::BackstoreMode::RamDisk { size_mb: *size_mb }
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
            agentharborfs_core::config::OverlayConfig {
                enabled: true,
                lower_root: Some(base_dir.clone()),
                path_policy: agentharborfs_core::config::PathPolicyConfig {
                    // Mark the entire VFS root as writable workspace
                    workspace_roots: vec![PathBuf::from("/")],
                    ..Default::default()
                },
                ..Default::default()
            }
        } else {
            agentharborfs_core::config::OverlayConfig::default()
        };

        // Get current user's uid/gid for proper permission handling.
        // With default_permissions mount option, the kernel enforces permission
        // checks based on file ownership. We need files to be owned by the
        // current user to allow writes.
        let current_uid = unsafe { libc::geteuid() };
        let current_gid = unsafe { libc::getegid() };

        let fs_config = agentharborfs_core::FsConfig {
            backstore,
            overlay,
            security: agentharborfs_core::config::SecurityPolicy {
                enforce_posix_permissions: true,
                default_uid: current_uid,
                default_gid: current_gid,
                root_bypass_permissions: false,
                ..Default::default()
            },
            ..Default::default()
        };

        // Write config to temp file
        let config_path = temp_dir.path().join("config.json");
        let config_json = serde_json::to_string(&fs_config).map_err(|e| {
            AgentHarborFsError::InvalidConfig(format!("Failed to serialize config: {}", e))
        })?;
        std::fs::write(&config_path, &config_json)?;
        cmd.arg("--config").arg(&config_path);

        // Do not keep stderr as a pipe. macFUSE's mount helper can inherit the
        // descriptor and keep it open after the host process exits, which makes
        // a blocking read hang the test process. A temp log file gives us the
        // same diagnostics without depending on pipe EOF.
        let stderr_path = temp_dir.path().join("agentharborfs-fuse-host.stderr.log");
        let stderr_file = std::fs::File::create(&stderr_path).map_err(AgentHarborFsError::Io)?;

        cmd.stdout(Stdio::null()).stderr(Stdio::from(stderr_file));

        let mut child = cmd.spawn().map_err(|e| {
            AgentHarborFsError::DaemonError(format!(
                "Failed to spawn agentharborfs-fuse-host: {}",
                e
            ))
        })?;

        // Wait for control file to be accessible. If readiness fails after the
        // host started, tear the partial mount down before returning: otherwise
        // optional FUSE tests that skip on setup failure leave macFUSE hosts
        // running under launchd/init.
        let wait_result = wait_for_control_file(&mount_point, config.timeout).await;
        if let Err(wait_err) = wait_result {
            match child.try_wait() {
                Ok(Some(status)) => {
                    force_unmount(&mount_point).await;
                    let stderr = read_process_log(&stderr_path);
                    return Err(AgentHarborFsError::DaemonError(format!(
                        "agentharborfs-fuse-host exited with status {:?} before mount ready: {}. stderr: {}",
                        status, wait_err, stderr
                    )));
                }
                Ok(None) => {
                    warn!(
                        "agentharborfs-fuse-host did not become ready before timeout; cleaning up partial mount at {}",
                        mount_point.display()
                    );
                    force_unmount(&mount_point).await;
                    if let Err(e) = child.kill() {
                        warn!("Failed to kill unready agentharborfs-fuse-host: {}", e);
                    }
                    let wait_status = wait_std_child_exit(&mut child, Duration::from_secs(5)).await;
                    let stderr = match wait_status {
                        Ok(Some(_)) => read_process_log(&stderr_path),
                        _ => String::new(),
                    };
                    return Err(AgentHarborFsError::DaemonError(format!(
                        "agentharborfs-fuse-host did not expose the mount before timeout: {}; cleanup status: {:?}; stderr: {}",
                        wait_err, wait_status, stderr
                    )));
                }
                Err(e) => {
                    force_unmount(&mount_point).await;
                    if let Err(kill_err) = child.kill() {
                        warn!(
                            "Failed to kill agentharborfs-fuse-host after try_wait error: {}",
                            kill_err
                        );
                    }
                    let _ = wait_std_child_exit(&mut child, Duration::from_secs(5)).await;
                    return Err(AgentHarborFsError::DaemonError(format!(
                        "error checking agentharborfs-fuse-host status after mount readiness failure: {}; readiness error: {}",
                        e, wait_err
                    )));
                }
            }
        }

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
    ) -> Result<(DaemonState, PathBuf), AgentHarborFsError> {
        let socket_path = config
            .daemon_socket
            .clone()
            .unwrap_or_else(|| PathBuf::from(get_default_socket_path()));

        let client = DaemonClient::with_socket_path(&socket_path);

        if !client.socket_exists() {
            return Err(AgentHarborFsError::DaemonError(format!(
                "Daemon socket not found at {}. Start the daemon first.",
                socket_path.display()
            )));
        }

        // A unique mount point beneath this user's per-user root, which the
        // daemon names: it serves a mount point nowhere else, and makes this
        // one itself (the directories above it are the daemon's). A daemon
        // that predates `ResolveUserRoot` also predates that rule and gets
        // the former mount point under /tmp, made here.
        // SAFETY: geteuid and getegid have no preconditions and cannot fail.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let leaf = format!("agentharborfs-test-{}", Uuid::new_v4());
        let mount_point = match client.user_root_if_supported(uid, gid) {
            Ok(Some(user_root)) => user_root.join(leaf),
            Ok(None) => {
                let mount_point = PathBuf::from("/tmp").join(leaf);
                std::fs::create_dir_all(&mount_point)?;
                mount_point
            }
            Err(e) => {
                return Err(AgentHarborFsError::DaemonError(format!(
                    "Failed to resolve the daemon's per-user root: {}",
                    e
                )));
            }
        };

        info!(
            "Mounting AgentHarborFS FUSE via daemon: socket={}, mount_point={}",
            socket_path.display(),
            mount_point.display()
        );

        // Check for existing mount and unmount if needed
        let mount_point_bytes = mount_point.to_string_lossy().into_owned().into_bytes();
        if let Ok(status) = client.status_agentharborfs_fuse(&mount_point_bytes) {
            if AgentHarborFsFuseState::from_code(status.state) == AgentHarborFsFuseState::Running {
                info!("Unmounting existing AgentHarborFS FUSE mount before reconfiguration");
                let _ = client.unmount_agentharborfs_fuse(&mount_point_bytes);
            }
        }

        // Create mount request
        let request = AgentHarborFsFuseMountRequest {
            mount_point: mount_point
                .to_str()
                .ok_or_else(|| {
                    AgentHarborFsError::InvalidConfig("mount point must be valid UTF-8".to_string())
                })?
                .as_bytes()
                .to_vec(),
            uid,
            gid,
            allow_other: true,
            allow_root: false,
            auto_unmount: true,
            writeback_cache: false,
            mount_timeout_ms: 15_000,
            backstore: backstore_to_proto(&config.backstore)?,
            materialization_mode:
                ah_fs_snapshots_daemon::types::AgentHarborFsMaterializationMode::lazy(),
        };

        // Create hostfs root if needed
        if let BackstoreSpec::HostFs { root, .. } = &config.backstore {
            if !root.exists() {
                std::fs::create_dir_all(root)?;
            }
        }

        // Mount via daemon
        match client.mount_agentharborfs_fuse(request) {
            Ok(_status) => {
                // Wait for control file to be accessible
                wait_for_control_file(&mount_point, config.timeout).await?;
            }
            Err(e) => {
                // Cleanup mount point on failure
                let _ = std::fs::remove_dir(&mount_point);
                return Err(AgentHarborFsError::MountFailed(format!(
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

        pub async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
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
        ) -> Result<CommandOutput, AgentHarborFsError> {
            // Verify setup was called
            {
                let state_guard = self.state.lock().unwrap();
                if state_guard.is_none() {
                    return Err(AgentHarborFsError::InvalidConfig(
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
            // Take the state out of the mutex
            let state_opt = {
                let mut guard = self.state.lock().unwrap();
                guard.take()
            };

            if let Some(state) = state_opt {
                match state {
                    FuseState::Standalone(mut standalone) => {
                        info!("Stopping standalone agentharborfs-fuse-host");
                        cleanup_standalone_process(&mut standalone.child, &standalone.mount_point)
                            .await;
                    }
                    FuseState::Daemon(daemon) => {
                        info!("Unmounting AgentHarborFS FUSE via daemon");

                        if let Err(e) = daemon.client.unmount_agentharborfs_fuse(
                            daemon.mount_point.to_string_lossy().as_bytes(),
                        ) {
                            warn!("Failed to unmount AgentHarborFS FUSE via daemon: {}", e);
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
        let mount_point = mount_point.to_path_buf();
        if let Err(e) = tokio::task::spawn_blocking(move || {
            force_unmount_blocking(&mount_point);
        })
        .await
        {
            warn!("force-unmount worker failed to join: {}", e);
        }
    }

    async fn cleanup_standalone_process(child: &mut StdChild, mount_point: &Path) {
        // Ask the kernel/FUSE helper to unmount first. On macOS this is the
        // reliable way to unwind the mount_macfuse helper and lets the host
        // exit from its fuser session cleanly.
        force_unmount(mount_point).await;
        match wait_std_child_exit(child, Duration::from_secs(5)).await {
            Ok(Some(status)) => {
                debug!("agentharborfs-fuse-host exited with status: {:?}", status);
            }
            Ok(None) => {
                warn!("agentharborfs-fuse-host did not exit after unmount; killing it");
                if let Err(e) = child.kill() {
                    warn!("Failed to kill agentharborfs-fuse-host: {}", e);
                }
                let _ = wait_std_child_exit(child, Duration::from_secs(5)).await;
            }
            Err(e) => {
                warn!("Error waiting for agentharborfs-fuse-host: {}", e);
            }
        }
    }

    fn cleanup_standalone_process_blocking(child: &mut StdChild, mount_point: &Path) {
        // Drop is the last line of defense for panic, early-return, and
        // nextest-timeout paths where callers never reach async teardown.
        force_unmount_blocking(mount_point);
        match wait_std_child_exit_blocking(child, Duration::from_secs(5)) {
            Ok(Some(status)) => {
                debug!("agentharborfs-fuse-host exited with status: {:?}", status);
            }
            Ok(None) => {
                warn!("agentharborfs-fuse-host did not exit after blocking unmount; killing it");
                if let Err(e) = child.kill() {
                    warn!("Failed to kill agentharborfs-fuse-host from Drop: {}", e);
                }
                let _ = wait_std_child_exit_blocking(child, Duration::from_secs(5));
            }
            Err(e) => {
                warn!("Error waiting for agentharborfs-fuse-host from Drop: {}", e);
            }
        }
    }

    fn force_unmount_blocking(mount_point: &Path) {
        #[cfg(target_os = "macos")]
        {
            let mut umount = StdCommand::new("umount");
            umount.arg("-f").arg(mount_point);
            if !run_unmount_command_blocking(umount, "umount -f") {
                let mut diskutil = StdCommand::new("diskutil");
                diskutil.arg("unmount").arg("force").arg(mount_point);
                let _ = run_unmount_command_blocking(diskutil, "diskutil unmount force");
            }
            kill_macos_mount_helpers_for_blocking(mount_point);
        }
        #[cfg(target_os = "linux")]
        {
            let mut fusermount = StdCommand::new("fusermount");
            fusermount.arg("-uz").arg(mount_point);
            let _ = run_unmount_command_blocking(fusermount, "fusermount -uz");
        }
    }

    fn run_unmount_command_blocking(mut command: StdCommand, label: &str) -> bool {
        let mut child = match command.stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(child) => child,
            Err(e) => {
                warn!("failed to spawn {}: {}", label, e);
                return false;
            }
        };

        match wait_std_child_exit_blocking(&mut child, Duration::from_secs(5)) {
            Ok(Some(status)) => status.success(),
            Ok(None) => {
                warn!("{} timed out; killing unmount helper", label);
                if let Err(e) = child.kill() {
                    warn!("failed to kill timed-out {} helper: {}", label, e);
                }
                let _ = wait_std_child_exit_blocking(&mut child, Duration::from_secs(1));
                false
            }
            Err(e) => {
                warn!("{} wait failed: {}", label, e);
                false
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn kill_macos_mount_helpers_for_blocking(mount_point: &Path) {
        let pids = macos_mount_helper_pids(mount_point);
        if pids.is_empty() {
            return;
        }

        for pid in &pids {
            debug!(
                "terminating orphaned mount_macfuse helper {} for {}",
                pid,
                mount_point.display()
            );
            let _ = StdCommand::new("kill").arg("-TERM").arg(pid.to_string()).status();
        }

        std::thread::sleep(Duration::from_millis(200));

        for pid in macos_mount_helper_pids(mount_point) {
            warn!(
                "mount_macfuse helper {} for {} survived SIGTERM; killing",
                pid,
                mount_point.display()
            );
            let _ = StdCommand::new("kill").arg("-KILL").arg(pid.to_string()).status();
        }
    }

    #[cfg(target_os = "macos")]
    fn macos_mount_helper_pids(mount_point: &Path) -> Vec<u32> {
        use ah_process_output::ReliableOutput;
        let Ok(output) = StdCommand::new("ps").args(["-axo", "pid=,command="]).reliable_output()
        else {
            return Vec::new();
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        macos_mount_helper_pids_from_ps_output(&stdout, mount_point)
    }

    #[cfg(target_os = "macos")]
    fn macos_mount_helper_pids_from_ps_output(output: &str, mount_point: &Path) -> Vec<u32> {
        let mount = mount_point.to_string_lossy();

        output
            .lines()
            .filter_map(|line| {
                let mut parts = line.trim_start().splitn(2, char::is_whitespace);
                let pid = parts.next()?.parse::<u32>().ok()?;
                let command = parts.next().unwrap_or_default().trim_start();

                if command.contains("/mount_macfuse") && command.contains(mount.as_ref()) {
                    Some(pid)
                } else {
                    None
                }
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn process_log_read_does_not_wait_for_inherited_stderr_eof()
        -> Result<(), Box<dyn std::error::Error>> {
            let temp_dir = tempfile::tempdir()?;
            let stderr_path = temp_dir.path().join("stderr.log");
            let pid_path = temp_dir.path().join("descendant.pid");
            let stderr_file = std::fs::File::create(&stderr_path)?;

            let mut child = StdCommand::new("sh")
                .arg("-c")
                .arg(
                    "(sleep 30) & echo $! > \"$PID_FILE\"; \
                     printf 'host-stderr\\n' >&2; exit 42",
                )
                .env("PID_FILE", &pid_path)
                .stdout(Stdio::null())
                .stderr(Stdio::from(stderr_file))
                .spawn()?;

            let status = child.wait()?;
            assert_eq!(status.code(), Some(42));

            let start = Instant::now();
            let stderr = read_process_log(&stderr_path);
            let elapsed = start.elapsed();

            if let Ok(pid) = std::fs::read_to_string(&pid_path) {
                let _ = StdCommand::new("kill").arg(pid.trim()).status();
            }

            assert!(
                elapsed < Duration::from_secs(1),
                "reading process log should not wait for descendant stderr EOF; elapsed={elapsed:?}"
            );
            assert!(stderr.contains("host-stderr"));

            Ok(())
        }

        #[cfg(unix)]
        #[test]
        fn standalone_state_drop_kills_child_when_teardown_is_skipped()
        -> Result<(), Box<dyn std::error::Error>> {
            let temp_dir = tempfile::tempdir()?;
            let mount_point = temp_dir.path().join("mount");
            std::fs::create_dir_all(&mount_point)?;

            let child = StdCommand::new("sleep")
                .arg("30")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            let pid = child.id();

            {
                let _state = StandaloneState {
                    child,
                    mount_point,
                    _temp_dir: temp_dir,
                };
            }

            let alive = StdCommand::new("kill")
                .arg("-0")
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false);

            assert!(
                !alive,
                "standalone FUSE child process {pid} should not survive StandaloneState drop"
            );

            Ok(())
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn macos_mount_helper_pid_detection_requires_exact_mount_path() {
            let mount_point = Path::new("/var/folders/x/T/agentharborfs-fuse-active/mount");
            let ps_output = "\
101 /Library/Filesystems/macfuse.fs/Contents/Resources/mount_macfuse -o fsname=agentharborfs /var/folders/x/T/agentharborfs-fuse-active/mount
202 /Library/Filesystems/macfuse.fs/Contents/Resources/mount_macfuse -o fsname=agentharborfs /var/folders/x/T/agentharborfs-fuse-other/mount
303 /bin/zsh -c rg mount_macfuse /var/folders/x/T/agentharborfs-fuse-active/mount
";

            let pids = macos_mount_helper_pids_from_ps_output(ps_output, mount_point);

            assert_eq!(pids, vec![101]);
        }
    }
}

/// FuseMode mounts a FUSE filesystem to provide AgentHarborFS semantics.
///
/// This mode supports two sub-modes:
///
/// - **Standalone mode** (default): Spawns `agentharborfs-fuse-host` as a child process.
///   No sudo required on macOS with macFUSE.
/// - **Daemon mode**: Connects to an already-running `ah-fs-snapshots-daemon`.
///   Requires sudo for the daemon.
///
/// # Example
///
/// ```ignore
/// use agentharborfs::modes::FuseMode;
/// use agentharborfs::{AgentHarborFsMode, ModeConfig};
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
impl AgentHarborFsMode for FuseMode {
    fn name(&self) -> &'static str {
        "fuse"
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
impl AgentHarborFsMode for FuseMode {
    fn name(&self) -> &'static str {
        "fuse"
    }

    async fn setup(&self, _config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
        Err(AgentHarborFsError::InvalidConfig(
            "FuseMode is only supported on Linux and macOS.".to_string(),
        ))
    }

    async fn execute_command(
        &self,
        _command: &str,
        _args: &[&str],
        _working_dir: &Path,
    ) -> Result<CommandOutput, AgentHarborFsError> {
        Err(AgentHarborFsError::InvalidConfig(
            "FuseMode is only supported on Linux and macOS.".to_string(),
        ))
    }

    async fn teardown(&self) -> Result<(), AgentHarborFsError> {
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
    ///
    /// Gated to linux/macos because FuseMode's `supports(Capability::Ioctl)`
    /// only inspects platform state on those targets; on Windows the FUSE
    /// backend is a stub and the query has no meaningful contract to test.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn test_fuse_mode_ioctl_support() {
        let mode = FuseMode::new();
        // Ioctl support depends on FUSE implementation:
        // - macFUSE: supports ioctl
        // - FUSE-T: does not support ioctl
        // - Linux libfuse: supports ioctl
        //
        // Just verify we can call supports() without panic.
        let _supports_ioctl = mode.supports(Capability::Ioctl);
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

    /// Verifies that the agentharborfs-fuse-host binary path lookup returns an existing file when built.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn test_find_fuse_host_binary() {
        let path = fuse_impl::find_fuse_host_path()
            .expect("the test bootstrap must build an executable FUSE host");
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/agentharborfs");
        std::fs::create_dir_all(&log_dir).expect("create AgentHarborFS test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after Unix epoch")
            .as_nanos();
        let log = log_dir.join(format!(
            "test-find-fuse-host-binary-{}-{nonce}.log",
            std::process::id()
        ));
        std::fs::write(&log, format!("resolved={}\n", path.display()))
            .expect("write FUSE host discovery log");

        assert!(
            path.is_file(),
            "FUSE host path exists: {}; log={}",
            path.display(),
            log.display()
        );
        if let Some(target) = std::env::var_os("CARGO_TARGET_DIR") {
            let workspace = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
            let target = crate::modes::binary_paths::target_root(&workspace, target);
            assert!(
                path.starts_with(&target),
                "FUSE host must come from CARGO_TARGET_DIR when configured; resolved={} target={} log={}",
                path.display(),
                target.display(),
                log.display()
            );
        }
    }

    // =========================================================================
    // Integration tests (actual filesystem operations)
    //
    // These tests require:
    // - macFUSE (macOS) or libfuse (Linux) to be installed
    // - agentharborfs-fuse-host binary to be built: cargo build -p agentharborfs-fuse-host
    //
    // Run with: cargo test -p agentharborfs -- --ignored
    // =========================================================================

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    mod integration {
        use super::*;
        use crate::config::{BackstoreSpec, ModeConfig};
        use ci_skip_tracker::skip_void;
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

        /// Check if the agentharborfs-fuse-host binary is built with FUSE support.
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

        /// Check whether FUSE infrastructure is available.
        ///
        /// Returns `None` if FUSE is ready, or `Some(reason)` explaining why
        /// the test should be skipped.
        fn require_fuse_or_skip() -> Option<String> {
            if !fuse_available() {
                return Some(
                    "FUSE not installed (libfuse on Linux, macFUSE/FUSE-T on macOS)".into(),
                );
            }
            if !fuse_host_available() {
                return Some(
                    "agentharborfs-fuse-host not built. Run: cargo build -p agentharborfs-fuse-host --features fuse".into(),
                );
            }
            #[cfg(target_os = "macos")]
            {
                use ah_process_output::ReliableOutput;
                let kext_check = std::process::Command::new("kextstat")
                    .arg("-l")
                    .arg("-b")
                    .arg("io.macfuse.filesystems.macfuse")
                    .reliable_output();
                if let Ok(output) = kext_check {
                    if !output.status.success() || output.stdout.is_empty() {
                        return Some("macFUSE kernel extension not loaded".into());
                    }
                }
            }
            if !fuse_device_accessible() {
                return Some(
                    "FUSE device not accessible (check /dev/fuse permissions or fuse group membership)".into(),
                );
            }
            // AgentHarborFS mounts with `allow_other`, which on Linux requires root or
            // `user_allow_other` in /etc/fuse.conf. The shared preflight probe
            // (also used by `ah health` and the test runner) is the single
            // source of truth here, and additionally honors the runner-set
            // `AH_TEST_FUSE_UNAVAILABLE` env var so the skip stays tracked and
            // consistent across the suite.
            if let Some(reason) = agentharborfs_proto::fuse_preflight::unavailable_reason() {
                return Some(reason);
            }
            None
        }

        /// Test that FuseMode can set up and tear down in standalone mode.
        ///
        /// This test verifies:
        /// - Spawning agentharborfs-fuse-host as a child process
        /// - Waiting for the control file to be accessible
        /// - Graceful teardown of the FUSE mount
        #[tokio::test]
        async fn test_fuse_mode_standalone_setup_teardown() {
            if let Some(reason) = require_fuse_or_skip() {
                skip_void!(&reason);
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
                    let control_path =
                        setup_result.working_dir.join(".agentharborfs").join("control");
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
                    warn!("  - The agentharborfs-fuse-host binary crashed on startup");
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
            if let Some(reason) = require_fuse_or_skip() {
                skip_void!(&reason);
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
            if let Some(reason) = require_fuse_or_skip() {
                skip_void!(&reason);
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
            if let Some(reason) = require_fuse_or_skip() {
                skip_void!(&reason);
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
