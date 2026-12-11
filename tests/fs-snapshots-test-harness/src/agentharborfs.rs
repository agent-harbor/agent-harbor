// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS harness helpers shared by the driver, tests, and scenarios.
//!
//! This module re-exports transport types from the `agentharborfs` crate and provides
//! additional test harness functionality for FUSE mode testing.

// Re-export transport types from the agentharborfs crate
pub use agentharborfs::{ENV_TRANSPORT, Transport, requested_transport};
#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;

// Re-export mode types from the agentharborfs crate for use in tests
pub use agentharborfs::modes::{FSKitMode, FuseMode, InterposeMode, is_fskit_extension_active};
pub use agentharborfs::{
    AgentHarborFsError, AgentHarborFsMode, Capability, CommandOutput, ModeConfig, SetupResult,
};
// Note: BackstoreSpec is defined locally in this module with additional methods
// for converting to daemon protocol types. Use agentharborfs::BackstoreSpec for the
// crate-level BackstoreSpec type, or the local one for test harness use.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use tracing::info;

// FUSE support is available on both Linux (libfuse) and macOS (macFUSE)
#[cfg(any(target_os = "linux", target_os = "macos"))]
use anyhow::{Context, Result, anyhow};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use fs2::FileExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::fs::{File, OpenOptions};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::unix::process::CommandExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process::{Child, Command, Stdio};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use ah_fs_snapshots_daemon::client::{
    AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsFuseState,
    AgentHarborFsFuseStatusData, AgentHarborFsHostFsBackstore, AgentHarborFsRamDiskBackstore,
    DaemonClient, get_default_mount_point, get_default_socket_path,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use uuid::Uuid;

#[cfg(any(target_os = "linux", target_os = "macos"))]
const ENV_SOCKET_PATH: &str = "AH_FS_SNAPSHOTS_DAEMON_SOCKET";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const ENV_BACKSTORE_MATRIX: &str = "AGENTHARBORFS_BACKSTORE_MATRIX";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const ENV_HOSTFS_ROOT: &str = "AGENTHARBORFS_HOSTFS_ROOT";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const ENV_RAMDISK_SIZE_MB: &str = "AGENTHARBORFS_RAMDISK_SIZE_MB";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const ENV_REPO_PARENT: &str = "AGENTHARBORFS_FUSE_REPO_ROOT";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const ENV_MOUNT_POINT: &str = "AGENTHARBORFS_FUSE_MOUNT_POINT";

#[cfg(any(target_os = "linux", target_os = "macos"))]
const DEFAULT_RAMDISK_MB: u32 = 1024;

/// Grace period for best-effort unmount RPCs during harness teardown.
///
/// Normal daemon requests retain their 120-second timeout. Cleanup must move
/// promptly to process-group signals when a test-owned daemon stops replying.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const CLEANUP_RPC_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(any(target_os = "linux", target_os = "macos"))]
const PROCESS_GROUP_TERM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(any(target_os = "linux", target_os = "macos"))]
const PROCESS_GROUP_KILL_REAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone)]
pub enum BackstoreSpec {
    InMemory,
    HostFs { root: PathBuf, prefer_native: bool },
    RamDisk { size_mb: u32 },
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl BackstoreSpec {
    pub fn label(&self) -> &'static str {
        match self {
            BackstoreSpec::InMemory => "inmemory",
            BackstoreSpec::HostFs { .. } => "hostfs",
            BackstoreSpec::RamDisk { .. } => "ramdisk",
        }
    }

    fn to_proto(&self) -> Result<AgentHarborFsFuseBackstore> {
        Ok(match self {
            BackstoreSpec::InMemory => AgentHarborFsFuseBackstore::InMemory(Vec::new()),
            BackstoreSpec::HostFs {
                root,
                prefer_native,
            } => AgentHarborFsFuseBackstore::HostFs(AgentHarborFsHostFsBackstore {
                root: root
                    .to_str()
                    .ok_or_else(|| anyhow!("hostfs root must be valid UTF-8"))?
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
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn parse_backstore_matrix() -> Vec<BackstoreSpec> {
    let raw =
        std::env::var(ENV_BACKSTORE_MATRIX).unwrap_or_else(|_| "inmemory,hostfs,ramdisk".into());
    raw.split(',')
        .filter_map(|entry| {
            let trimmed = entry.trim().to_lowercase();
            if trimmed.is_empty() {
                return None;
            }
            Some(match trimmed.as_str() {
                "inmemory" | "in-memory" => BackstoreSpec::InMemory,
                "hostfs" | "host" => BackstoreSpec::HostFs {
                    root: hostfs_root_path(),
                    prefer_native: false,
                },
                "ramdisk" | "ram" => BackstoreSpec::RamDisk {
                    size_mb: ramdisk_size(),
                },
                other => {
                    info!(
                        backstore = other,
                        "unknown AgentHarborFS backstore entry, skipping"
                    );
                    return None;
                }
            })
        })
        .collect()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hostfs_root_path() -> PathBuf {
    std::env::var_os(ENV_HOSTFS_ROOT)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("agentharborfs-hostfs"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ramdisk_size() -> u32 {
    std::env::var(ENV_RAMDISK_SIZE_MB)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|size| *size > 0)
        .unwrap_or(DEFAULT_RAMDISK_MB)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub struct FuseHarness {
    client: DaemonClient,
    socket_path: PathBuf,
    mount_point: PathBuf,
    repo_root: PathBuf,
    env_socket_override: bool,
    /// The base of the per-user roots of a daemon this harness starts
    /// (`AGENTHARBORFSD_USER_ROOT`): the daemon serves a mount point only
    /// strictly beneath `<base>/<uid>/`, which it makes itself.
    user_root_base: PathBuf,
    /// Whether the daemon makes the mount point (it lies under a per-user
    /// root, whose directories the daemon owns) rather than the harness.
    daemon_makes_mount_point: bool,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug)]
pub struct FuseDaemonGuard {
    child: Option<Child>,
    socket_path: PathBuf,
    log_path: PathBuf,
    runtime_dir: Option<PathBuf>,
    log_dir: Option<PathBuf>,
    /// The base of the per-user roots this guard's daemon was given; its
    /// empty directories are removed once the daemon is gone.
    user_root_base: Option<PathBuf>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl FuseDaemonGuard {
    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    fn preserve_logs_on_drop(&mut self) {
        // Startup errors include `log_path` in their diagnostic. Keep the
        // owning directory so that path remains actionable after RAII tears
        // down the child process and runtime state.
        self.log_dir.take();
    }

    /// Stop every process owned by this harness and remove its runtime state.
    ///
    /// The control daemon and the transport it launches share a dedicated
    /// process group. The RPC unmounts provide graceful cleanup; group signals
    /// are the bounded fallback when the control socket or a supervisor is
    /// unhealthy. Callers that need cleanup failures to fail a test should use
    /// this method explicitly. [`Drop`] retains a best-effort fallback.
    pub fn shutdown(&mut self) -> Result<()> {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };

        let mut errors = Vec::new();
        let client = DaemonClient::with_socket_path(&self.socket_path)
            .with_io_timeout(CLEANUP_RPC_IO_TIMEOUT);
        if let Err(error) = client.unmount_agentharborfs_interpose() {
            errors.push(format!(
                "failed to unmount AgentHarborFS interpose: {error}"
            ));
        }
        if let Err(error) = client.unmount_agentharborfs_fuse(b"") {
            errors.push(format!("failed to unmount AgentHarborFS FUSE: {error}"));
        }

        let process_group = child.id() as libc::pid_t;
        if let Err(error) = signal_process_group(process_group, libc::SIGTERM) {
            errors.push(format!(
                "failed to terminate AgentHarborFS daemon process group {process_group}: {error}"
            ));
        }

        let exited = match wait_for_child_exit(&mut child, PROCESS_GROUP_TERM_TIMEOUT) {
            Ok(exited) => exited,
            Err(error) => {
                errors.push(format!(
                    "failed to poll AgentHarborFS snapshots daemon: {error}"
                ));
                false
            }
        };

        if !exited {
            if let Err(error) = signal_process_group(process_group, libc::SIGKILL) {
                errors.push(format!(
                    "failed to kill AgentHarborFS daemon process group {process_group}: {error}"
                ));
            }
            match wait_for_child_exit(&mut child, PROCESS_GROUP_KILL_REAP_TIMEOUT) {
                Ok(true) => {}
                Ok(false) => errors.push(format!(
                    "AgentHarborFS snapshots daemon {process_group} was not reaped within {:?} after SIGKILL",
                    PROCESS_GROUP_KILL_REAP_TIMEOUT
                )),
                Err(error) => {
                    errors.push(format!("failed to reap AgentHarborFS snapshots daemon: {error}"));
                }
            }
        } else {
            // The control daemon may exit before an unhealthy transport child.
            // A final group kill is harmless when the group is already empty and
            // guarantees no pipe/socket-holding descendant survives the guard.
            if let Err(error) = signal_process_group(process_group, libc::SIGKILL) {
                errors.push(format!(
                    "failed to kill residual AgentHarborFS daemon process group {process_group}: {error}"
                ));
            }
        }

        remove_file_if_present(&self.socket_path, &mut errors);
        remove_file_if_present(&self.socket_path.with_extension("pid"), &mut errors);
        remove_file_if_present(&self.socket_path.with_extension("unit"), &mut errors);
        // Best-effort removal of the private socket directory `new_isolated`
        // creates. Only directories in the harness-owned
        // `ah-agentharborfs-<uuid>` namespace are touched, and only when
        // empty (`remove_dir`, never recursive): anything else in there is
        // not ours to delete.
        if let Some(parent) = self.socket_path.parent() {
            let owned = parent
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("ah-agentharborfs-"));
            if owned {
                let _ = std::fs::remove_dir(parent);
            }
        }
        // Best-effort: only empty directories, never across a mount (a mount
        // point the daemon could not unmount stays, with what is above it).
        if let Some(base) = self.user_root_base.take() {
            remove_empty_dirs(&base, 3);
        }
        if let Some(runtime_dir) = self.runtime_dir.take() {
            if let Err(error) = std::fs::remove_dir_all(&runtime_dir) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    errors.push(format!(
                        "failed to remove AgentHarborFS runtime directory {}: {error}",
                        runtime_dir.display()
                    ));
                }
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(errors.join("; ")))
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn wait_for_child_exit(child: &mut Child, timeout: std::time::Duration) -> std::io::Result<bool> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            return Ok(true);
        }

        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(false);
        }
        std::thread::sleep(
            std::time::Duration::from_millis(50).min(deadline.saturating_duration_since(now)),
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn signal_process_group(process_group: libc::pid_t, signal: libc::c_int) -> std::io::Result<()> {
    let result = unsafe { libc::kill(-process_group, signal) };
    if result == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

/// Remove `dir` and the empty directories beneath it, `depth` levels deep,
/// without descending into another filesystem (a mount point) and without
/// removing anything but empty directories.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remove_empty_dirs(dir: &Path, depth: usize) {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    if depth > 0 {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let child = entry.path();
                let same_fs = std::fs::symlink_metadata(&child)
                    .is_ok_and(|child_meta| child_meta.is_dir() && child_meta.dev() == meta.dev());
                if same_fs {
                    remove_empty_dirs(&child, depth - 1);
                }
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remove_file_if_present(path: &Path, errors: &mut Vec<String>) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            errors.push(format!("failed to remove {}: {error}", path.display()));
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for FuseDaemonGuard {
    fn drop(&mut self) {
        let _ = self.shutdown();
        if let Some(log_dir) = self.log_dir.take() {
            let _ = std::fs::remove_dir_all(log_dir);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl FuseHarness {
    pub fn new() -> Result<Self> {
        let env_socket_override = std::env::var_os(ENV_SOCKET_PATH).is_some();
        let harness_id = Uuid::new_v4();
        let socket_path = std::env::var_os(ENV_SOCKET_PATH)
            .map(PathBuf::from)
            .unwrap_or_else(|| default_test_socket_path(&harness_id));
        let client = DaemonClient::with_socket_path(&socket_path);
        let user_root_base = harness_user_root_base(&harness_id);
        let leaf = format!("agentharborfs-test-{harness_id}");
        let (mount_point, daemon_makes_mount_point) = match std::env::var_os(ENV_MOUNT_POINT) {
            // An explicit mount point is used verbatim (a contained daemon
            // refuses it unless it lies beneath the caller's per-user root).
            Some(explicit) => (PathBuf::from(explicit), false),
            // A daemon the caller named, already running, is reused
            // (`ensure_daemon_running`): it names its own per-user root, or
            // predates per-user roots and serves the former location.
            None if env_socket_override && client.ping().is_ok() => {
                let (uid, gid) = current_ids();
                match client
                    .clone()
                    .with_io_timeout(std::time::Duration::from_secs(5))
                    .user_root_if_supported(uid, gid)
                {
                    Ok(Some(root)) => (root.join(leaf), true),
                    _ => (default_test_mount_point(&harness_id), false),
                }
            }
            // Otherwise the harness starts the daemon, with its own base.
            None => (own_user_root(&user_root_base).join(leaf), true),
        };
        let repo_root = std::env::var_os(ENV_REPO_PARENT)
            .map(PathBuf::from)
            .unwrap_or_else(|| mount_point.join("fs-snapshots"));
        Ok(Self {
            client,
            socket_path,
            mount_point,
            repo_root,
            env_socket_override,
            user_root_base,
            daemon_makes_mount_point,
        })
    }

    /// Construct a daemon harness that never reuses an ambient production or
    /// developer socket. Hermetic integration tests use this to prove they can
    /// provision their own unprivileged daemon.
    pub fn new_isolated() -> Result<Self> {
        let harness_id = Uuid::new_v4();
        // Do not consult the production socket resolver here: on non-dev macOS
        // it points under /var/run, and environment overrides would violate the
        // promise that this harness is isolated. Unix-domain socket paths are
        // limited to roughly 104–108 bytes, so prefer the runner's temp root but
        // fall back to the universally user-writable `/tmp` when its absolute
        // path would exceed a conservative cross-platform bound.
        //
        // The socket lives in a private 0700 subdirectory, never directly in
        // the shared temp root: the daemon client refuses socket directories
        // that another local identity could write to.
        let socket_dir_name = format!("ah-agentharborfs-{harness_id}");
        let socket_dir = {
            let preferred = std::env::temp_dir().join(&socket_dir_name);
            if preferred.join("daemon.sock").as_os_str().as_encoded_bytes().len() < 90 {
                preferred
            } else {
                Path::new("/tmp").join(socket_dir_name)
            }
        };
        std::fs::create_dir_all(&socket_dir)
            .with_context(|| format!("creating socket dir {}", socket_dir.display()))?;
        #[cfg(unix)]
        std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("securing socket dir {}", socket_dir.display()))?;
        let socket_path = socket_dir.join("daemon.sock");
        // The harness always starts this daemon, with its own base of the
        // per-user roots; the mount point lies beneath this user's root.
        let user_root_base = harness_user_root_base(&harness_id);
        let mount_point =
            own_user_root(&user_root_base).join(format!("isolated-mount-{harness_id}"));
        let repo_root = mount_point.join("fs-snapshots");
        Ok(Self {
            client: DaemonClient::with_socket_path(&socket_path),
            socket_path,
            mount_point,
            repo_root,
            env_socket_override: false,
            user_root_base,
            daemon_makes_mount_point: true,
        })
    }

    /// Return true when the AgentHarborFS snapshots daemon responds to a ping.
    pub fn daemon_socket_exists(&self) -> bool {
        self.client.ping().is_ok()
    }

    pub fn ensure_daemon_running(&self) -> Result<FuseDaemonGuard> {
        self.ensure_daemon_running_for_transport(true)
    }

    /// Start a daemon for user-mode AgentHarborFS interpose without requiring FUSE
    /// host artifacts or a machine-global privileged service.
    pub fn ensure_interpose_daemon_running(&self) -> Result<FuseDaemonGuard> {
        self.ensure_daemon_running_for_transport(false)
    }

    fn ensure_daemon_running_for_transport(
        &self,
        require_fuse_host: bool,
    ) -> Result<FuseDaemonGuard> {
        if self.env_socket_override && self.daemon_socket_exists() {
            return Ok(FuseDaemonGuard {
                child: None,
                socket_path: self.socket_path.clone(),
                log_path: PathBuf::new(),
                runtime_dir: None,
                log_dir: None,
                user_root_base: None,
            });
        }

        // Resolve required executables before creating per-run directories so a
        // missing build artifact cannot leave test-owned runtime state behind.
        let daemon_bin = workspace_target_binary("ah-fs-snapshots-daemon");
        if !daemon_bin.exists() {
            anyhow::bail!(
                "AgentHarborFS snapshots daemon binary not found at {}. Run `cargo build --package ah-fs-snapshots-daemon --bin ah-fs-snapshots-daemon` first.",
                daemon_bin.display()
            );
        }
        let host_bin = std::env::var_os("AGENTHARBORFS_FUSE_HOST_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_target_binary("agentharborfs-fuse-host"));
        if require_fuse_host && !host_bin.exists() {
            anyhow::bail!(
                "AgentHarborFS FUSE host binary not found at {}. Run `./scripts/build-fuse-test-binaries.sh` first.",
                host_bin.display()
            );
        }
        let interpose_daemon_bin = workspace_target_binary("agentharborfs-daemon");
        if !require_fuse_host && !interpose_daemon_bin.exists() {
            anyhow::bail!(
                "AgentHarborFS interpose daemon binary not found at {}. Run `just build-rust-test-binaries` first.",
                interpose_daemon_bin.display()
            );
        }

        if self.socket_path.exists() {
            let _ = std::fs::remove_file(&self.socket_path);
        }
        for sidecar in [
            self.socket_path.with_extension("pid"),
            self.socket_path.with_extension("unit"),
        ] {
            if sidecar.exists() {
                let _ = std::fs::remove_file(sidecar);
            }
        }

        let socket_dir = self
            .socket_path
            .parent()
            .ok_or_else(|| anyhow!("daemon socket path has no parent"))?;
        create_dir_resilient(socket_dir).with_context(|| {
            format!(
                "failed to create AgentHarborFS daemon socket dir {}",
                socket_dir.display()
            )
        })?;

        // The daemon contains every mount point and interpose socket under
        // `<base>/<uid>/`; the base must be its user's and written by no one
        // else.
        create_dir_resilient(&self.user_root_base).with_context(|| {
            format!(
                "failed to create the per-user root base {}",
                self.user_root_base.display()
            )
        })?;
        std::fs::set_permissions(&self.user_root_base, std::fs::Permissions::from_mode(0o755))
            .with_context(|| {
                format!(
                    "failed to secure the per-user root base {}",
                    self.user_root_base.display()
                )
            })?;

        let base_runtime_dir = std::env::var_os("AGENTHARBORFS_FUSE_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| test_agentharborfs_base_dir().join("runtime"));
        let runtime_dir =
            base_runtime_dir.join(format!("agentharborfs-fuse-runtime-{}", Uuid::new_v4()));
        create_dir_resilient(&runtime_dir).with_context(|| {
            format!(
                "failed to create AgentHarborFS FUSE runtime dir {}",
                runtime_dir.display()
            )
        })?;

        let base_log_dir = std::env::var_os("AH_FS_SNAPSHOTS_LOG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| test_agentharborfs_base_dir().join("logs"));
        let log_dir = base_log_dir.join(format!("agentharborfs-fuse-daemon-{}", Uuid::new_v4()));
        create_dir_resilient(&log_dir).with_context(|| {
            format!(
                "failed to create AgentHarborFS daemon log dir {}",
                log_dir.display()
            )
        })?;
        let output_log_path = log_dir.join("stdout-stderr.log");
        let log_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&output_log_path)
            .with_context(|| {
                format!(
                    "failed to create daemon output log {}",
                    output_log_path.display()
                )
            })?;
        let log_file_for_stderr = log_file.try_clone().with_context(|| {
            format!(
                "failed to duplicate daemon output log {}",
                output_log_path.display()
            )
        })?;
        // `--log-dir` enables the daemon's structured file logger. This is the
        // diagnostic callers need; stdout/stderr above is only a fallback for
        // failures that occur before tracing initializes.
        let log_path = log_dir.join("ah-fs-snapshots-daemon.log");

        let mut command = Command::new(&daemon_bin);
        command
            .arg("--socket-path")
            .arg(&self.socket_path)
            .arg("--log-dir")
            .arg(&log_dir)
            .arg("--log-level")
            .arg("debug")
            .env("AGENTHARBORFS_FUSE_RUNTIME_DIR", &runtime_dir)
            .env("AGENTHARBORFSD_USER_ROOT", &self.user_root_base)
            .env("AGENTHARBORFS_FUSE_HOST_BIN", &host_bin)
            .env("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &interpose_daemon_bin)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_file_for_stderr));
        // The daemon's normal `setsid` call deliberately fails with EPERM for a
        // process-group leader. Its transport descendants therefore remain in
        // this harness-owned group and can be terminated without process scans.
        command.process_group(0);
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&runtime_dir);
                let _ = std::fs::remove_dir_all(&log_dir);
                return Err(error).with_context(|| {
                    format!(
                        "failed to spawn AgentHarborFS snapshots daemon {}",
                        daemon_bin.display()
                    )
                });
            }
        };
        // Take ownership immediately: every startup polling error and early
        // exit below now runs the same bounded process-tree cleanup as callers.
        let mut guard = FuseDaemonGuard {
            child: Some(child),
            socket_path: self.socket_path.clone(),
            log_path,
            runtime_dir: Some(runtime_dir),
            log_dir: Some(log_dir),
            user_root_base: Some(self.user_root_base.clone()),
        };

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let mut last_error = None;
        while std::time::Instant::now() < deadline {
            let poll = guard.child.as_mut().expect("owned daemon child").try_wait();
            let poll = match poll {
                Ok(status) => status,
                Err(error) => {
                    guard.preserve_logs_on_drop();
                    return Err(error).with_context(|| {
                        format!(
                            "failed to poll AgentHarborFS snapshots daemon {}; log: {}",
                            daemon_bin.display(),
                            guard.log_path.display()
                        )
                    });
                }
            };
            if let Some(status) = poll {
                guard.preserve_logs_on_drop();
                anyhow::bail!(
                    "AgentHarborFS snapshots daemon exited during startup with status {:?}; log: {}",
                    status.code(),
                    guard.log_path.display()
                );
            }

            match self.client.ping() {
                Ok(()) => return Ok(guard),
                Err(err) => {
                    last_error = Some(err.to_string());
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        }

        guard.preserve_logs_on_drop();
        anyhow::bail!(
            "AgentHarborFS snapshots daemon did not become responsive at {} within 15s; last error: {}; log: {}",
            self.socket_path.display(),
            last_error.unwrap_or_else(|| "no ping attempted".to_string()),
            guard.log_path.display()
        );
    }

    pub fn mount_point(&self) -> &Path {
        &self.mount_point
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    pub fn ensure_mounted(&self, spec: &BackstoreSpec) -> Result<AgentHarborFsFuseStatusData> {
        let _mount_lock = acquire_mount_lock_for_path(&self.mount_point)?;

        let mount_point_bytes = self.mount_point.to_string_lossy().into_owned().into_bytes();
        if self.client.socket_exists() {
            if let Ok(status) = self.client.status_agentharborfs_fuse(&mount_point_bytes) {
                if AgentHarborFsFuseState::from_code(status.state)
                    == AgentHarborFsFuseState::Running
                {
                    info!("Unmounting existing AgentHarborFS FUSE mount before reconfiguration");
                    let _ = self.client.unmount_agentharborfs_fuse(&mount_point_bytes);
                }
            }
        }
        unmount_exact_stale_mount_point(&self.mount_point)?;

        // `allow_other` requires `user_allow_other` to be set in `/etc/fuse.conf`.
        // Keep the default single-user so ordinary developer machines and CI runners
        // do not fail only because that host-level option is unavailable.
        let default_allow_other = false;
        let allow_other = std::env::var("AGENTHARBORFS_FUSE_ALLOW_OTHER")
            .ok()
            .map(|value| {
                let value = value.trim().to_ascii_lowercase();
                !(value.is_empty() || value == "0" || value == "false" || value == "no")
            })
            .unwrap_or(default_allow_other);

        // On many systems, `fusermount3` rejects `allow_root` unless `user_allow_other` is
        // enabled in `/etc/fuse.conf` (same restriction as `allow_other`). To keep the
        // harness portable, default to single-user mounts without allow_other/allow_root.
        //
        // Note: this also means auto-unmount cannot be used by default, because it requires
        // allow_other/allow_root on those runners.
        let allow_root = false;
        let auto_unmount = allow_other || allow_root;

        let request = AgentHarborFsFuseMountRequest {
            mount_point: self
                .mount_point
                .to_str()
                .ok_or_else(|| anyhow!("mount point must be valid UTF-8"))?
                .as_bytes()
                .to_vec(),
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
            allow_other,
            allow_root,
            auto_unmount,
            writeback_cache: false,
            mount_timeout_ms: 15_000,
            backstore: spec.to_proto()?,
            materialization_mode:
                ah_fs_snapshots_daemon::types::AgentHarborFsMaterializationMode::lazy(),
        };

        // Under a per-user root the daemon makes the mount point (every
        // directory above it is the daemon's); elsewhere the harness does.
        if !self.daemon_makes_mount_point && !self.mount_point.exists() {
            create_dir_resilient(&self.mount_point).with_context(|| {
                format!(
                    "failed to create mount point {}",
                    self.mount_point.display()
                )
            })?;
        }

        if let BackstoreSpec::HostFs { root, .. } = spec {
            if !root.exists() {
                create_dir_resilient(root)
                    .with_context(|| format!("failed to create hostfs root {}", root.display()))?;
            }
        }

        match self.client.mount_agentharborfs_fuse(request) {
            Ok(status) => {
                // Wait for the FUSE mount to be fully operational by verifying
                // the control file is accessible. This addresses race conditions
                // where the daemon reports success before the mount is usable.
                let control_path = self.mount_point.join(".agentharborfs").join("control");
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                let mut last_error = None;
                while std::time::Instant::now() < deadline {
                    match std::fs::OpenOptions::new().read(true).write(true).open(&control_path) {
                        Ok(_) => return Ok(status),
                        Err(e) => {
                            last_error = Some(e);
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                    }
                }
                // If we get here, the control file never became accessible
                Err(anyhow!(
                    "FUSE mount reported success but control file {} is not accessible: {}",
                    control_path.display(),
                    last_error.map_or_else(|| "timeout".to_string(), |e| e.to_string())
                ))
            }
            Err(mount_err) => {
                // Collect diagnostic information to help debug the failure
                let diagnostics = self.collect_mount_failure_diagnostics();
                Err(anyhow!(
                    "failed to mount AgentHarborFS FUSE via {}\n\
                     Mount error: {:#}\n\
                     Diagnostics:\n{}",
                    self.socket_path.display(),
                    mount_err,
                    diagnostics
                ))
            }
        }
    }

    /// Collect diagnostic information when a mount operation fails.
    /// This helps identify the root cause by gathering daemon status, socket state, etc.
    fn collect_mount_failure_diagnostics(&self) -> String {
        let mut diag = String::new();

        // Check socket existence
        diag.push_str(&format!("  Socket path: {}\n", self.socket_path.display()));
        diag.push_str(&format!(
            "  Socket exists: {}\n",
            self.client.socket_exists()
        ));

        // Try to get daemon status
        match self
            .client
            .status_agentharborfs_fuse(self.mount_point.to_string_lossy().as_bytes())
        {
            Ok(status) => {
                let state = AgentHarborFsFuseState::from_code(status.state);
                diag.push_str(&format!("  Daemon FUSE state: {:?}\n", state));
                diag.push_str(&format!("  Daemon PID: {}\n", status.pid));
                diag.push_str(&format!("  Restart count: {}\n", status.restart_count));

                let mount_point = String::from_utf8_lossy(&status.mount_point);
                if !mount_point.is_empty() {
                    diag.push_str(&format!("  Current mount point: {}\n", mount_point));
                }

                let log_path = String::from_utf8_lossy(&status.log_path);
                if !log_path.is_empty() {
                    diag.push_str(&format!("  Daemon log path: {}\n", log_path));
                }

                let last_error = String::from_utf8_lossy(&status.last_error);
                if !last_error.is_empty() {
                    diag.push_str(&format!("  Last daemon error: {}\n", last_error));
                }
            }
            Err(status_err) => {
                diag.push_str(&format!(
                    "  Failed to query daemon status: {:#}\n",
                    status_err
                ));
            }
        }

        // Check mount point state
        diag.push_str(&format!(
            "  Mount point path: {}\n",
            self.mount_point.display()
        ));
        diag.push_str(&format!(
            "  Mount point exists: {}\n",
            self.mount_point.exists()
        ));
        if self.mount_point.exists() {
            match std::fs::metadata(&self.mount_point) {
                Ok(meta) => {
                    diag.push_str(&format!("  Mount point is dir: {}\n", meta.is_dir()));
                }
                Err(e) => {
                    diag.push_str(&format!("  Mount point metadata error: {}\n", e));
                }
            }
        }

        diag
    }

    pub fn prepare_repo(&self, label: &str) -> Result<FuseRepoGuard> {
        let mount_lock = acquire_mount_lock_for_path(&self.mount_point)?;

        if !self.repo_root.exists() {
            create_dir_resilient(&self.repo_root).with_context(|| {
                format!(
                    "failed to create AgentHarborFS repo root {}",
                    self.repo_root.display()
                )
            })?;
        }
        let slug = label.replace(' ', "-");
        let dir = self.repo_root.join(format!("{}-{}", slug, Uuid::new_v4()));
        create_dir_resilient(&dir).with_context(|| {
            format!("failed to create AgentHarborFS workspace {}", dir.display())
        })?;
        Ok(FuseRepoGuard {
            path: dir,
            mount_point: self.mount_point.clone(),
            _mount_lock: mount_lock,
        })
    }
}

/// The effective uid and gid this process names in its mount requests.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn current_ids() -> (u32, u32) {
    // SAFETY: geteuid and getegid have no preconditions and cannot fail.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

/// The base of the per-user roots a daemon this harness starts gets
/// (`AGENTHARBORFSD_USER_ROOT`). Short, because an interpose session's socket
/// lies four levels below it and must fit a Unix socket path (`unix(7)`): the
/// runner's temp root when that is short, else `/tmp`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn harness_user_root_base(harness_id: &Uuid) -> PathBuf {
    let id = harness_id.to_string();
    let name = format!("ahfs-{}", &id[..8]);
    let preferred = std::env::temp_dir().join(&name);
    if preferred.as_os_str().as_encoded_bytes().len() <= 32 {
        preferred
    } else {
        Path::new("/tmp").join(name)
    }
}

/// This user's per-user root under `base` (`<base>/<euid>`), as a daemon this
/// harness starts makes it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn own_user_root(base: &Path) -> PathBuf {
    base.join(current_ids().0.to_string())
}

/// Returns a test-owned mount point for AgentHarborFS FUSE beside the
/// production default: for a reused daemon that predates per-user roots.
///
/// The production default mount point is worktree-scoped, which is useful for
/// a live user daemon but still collides when multiple test processes run the
/// same worktree concurrently or when a stale path remains from an interrupted
/// run. The harness therefore creates a unique child under the production
/// parent unless `AGENTHARBORFS_FUSE_MOUNT_POINT` explicitly asks to reuse a path.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn default_test_mount_point(harness_id: &Uuid) -> PathBuf {
    let production_default = PathBuf::from(get_default_mount_point());
    production_default
        .parent()
        .map(|parent| parent.join(format!("agentharborfs-test-{harness_id}")))
        .unwrap_or_else(|| {
            production_default.with_file_name(format!("agentharborfs-test-{harness_id}"))
        })
}

/// Returns a test-owned daemon socket path unless the caller explicitly set
/// `AH_FS_SNAPSHOTS_DAEMON_SOCKET`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn default_test_socket_path(harness_id: &Uuid) -> PathBuf {
    let production_default = PathBuf::from(get_default_socket_path());
    production_default
        .parent()
        .and_then(Path::parent)
        .map(|parent| parent.join(format!("test-{harness_id}/daemon.sock")))
        .unwrap_or_else(|| {
            production_default.with_file_name(format!("daemon-test-{harness_id}.sock"))
        })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn test_agentharborfs_base_dir() -> PathBuf {
    let workspace =
        std::env::var_os("AH_TEST_WORKTREE_ROOT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        });
    workspace.join("target").join("agentharborfs-test-runtime")
}

#[cfg(target_os = "linux")]
fn unmount_exact_stale_mount_point(mount_point: &Path) -> Result<()> {
    if !is_exact_mount_point(mount_point) {
        return Ok(());
    }

    for (program, args) in [
        ("fusermount3", &["-u"][..]),
        ("fusermount", &["-u"][..]),
        ("umount", &[][..]),
    ] {
        match Command::new(program).args(args).arg(mount_point).reliable_output() {
            Ok(output) if output.status.success() => {
                if !is_exact_mount_point(mount_point) {
                    return Ok(());
                }
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                if stderr.contains("not mounted") && !is_exact_mount_point(mount_point) {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "failed to run {program} for stale AgentHarborFS mount {}",
                        mount_point.display()
                    )
                });
            }
        }
    }

    anyhow::bail!(
        "failed to unmount stale AgentHarborFS mount point {}",
        mount_point.display()
    )
}

// The only caller lives inside `#[cfg(any(target_os = "linux", target_os = "macos"))]`
// code, so the non-Linux stub is only reachable on macOS.
#[cfg(target_os = "macos")]
fn unmount_exact_stale_mount_point(_mount_point: &std::path::Path) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn is_exact_mount_point(mount_point: &Path) -> bool {
    let Ok(mountinfo) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    let target = mount_point.to_string_lossy();
    mountinfo.lines().any(|line| {
        line.split_whitespace()
            .nth(4)
            .map(unescape_mountinfo_path)
            .is_some_and(|candidate| candidate == target)
    })
}

#[cfg(target_os = "linux")]
fn unescape_mountinfo_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'\\'
            && idx + 3 < bytes.len()
            && bytes[idx + 1].is_ascii_digit()
            && bytes[idx + 2].is_ascii_digit()
            && bytes[idx + 3].is_ascii_digit()
        {
            if let Ok(value) = u8::from_str_radix(&raw[idx + 1..idx + 4], 8) {
                out.push(value as char);
                idx += 4;
                continue;
            }
        }
        out.push(bytes[idx] as char);
        idx += 1;
    }
    out
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn workspace_target_binary(name: &str) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for candidate in [
                exe_dir.join(name),
                exe_dir
                    .parent()
                    .map(|profile_dir| profile_dir.join(name))
                    .unwrap_or_else(|| exe_dir.join(name)),
            ] {
                if candidate.exists() {
                    return candidate;
                }
            }
        }
    }

    PathBuf::from("target").join("debug").join(name)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn create_dir_resilient(path: &Path) -> Result<()> {
    match std::fs::create_dir_all(path) {
        Ok(_) => Ok(()),
        Err(err) => Err(anyhow!(err)),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn acquire_mount_lock_for_path(mount_point: &Path) -> Result<File> {
    let lock_dir = std::env::temp_dir().join("agent-harbor-agentharborfs-fuse-locks");
    create_dir_resilient(&lock_dir).with_context(|| {
        format!(
            "failed to create AgentHarborFS lock dir {}",
            lock_dir.display()
        )
    })?;
    let lock_path = lock_dir.join(format!(
        "{}.lock",
        hex_encode(mount_point.as_os_str().as_encoded_bytes())
    ));
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("failed to open AgentHarborFS lock {}", lock_path.display()))?;
    lock_file.lock_exclusive().with_context(|| {
        format!(
            "failed to lock AgentHarborFS mount {}",
            mount_point.display()
        )
    })?;
    Ok(lock_file)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub struct FuseRepoGuard {
    path: PathBuf,
    mount_point: PathBuf,
    _mount_lock: File,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl FuseRepoGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for FuseRepoGuard {
    fn drop(&mut self) {
        if self.path.starts_with(&self.mount_point) {
            if let Err(err) = std::fs::remove_dir_all(&self.path) {
                tracing::warn!(path = %self.path.display(), error = %err, "failed to cleanup AgentHarborFS repo");
            }
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn create_agentharborfs_test_log(test_name: &str) -> PathBuf {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("test harness must be nested below the workspace root");
        let log_dir = workspace.join("target/test-logs/fs-snapshots-test-harness");
        std::fs::create_dir_all(&log_dir).expect("create AgentHarborFS test log directory");
        let path = log_dir.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::write(
            &path,
            "starting bounded AgentHarborFS daemon cleanup regression\n",
        )
        .expect("initialize AgentHarborFS test log");
        path
    }

    #[test]
    fn mount_lock_is_exclusive_for_same_mount_point() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let mount_point = temp_dir.path().join("agentharborfs-mount");
        let first_lock = acquire_mount_lock_for_path(&mount_point).expect("first mount lock");

        let (started_tx, started_rx) = mpsc::channel();
        let (acquired_tx, acquired_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mount_point_for_thread = mount_point.clone();
        let handle = std::thread::spawn(move || {
            started_tx.send(()).expect("started signal");
            let second_lock =
                acquire_mount_lock_for_path(&mount_point_for_thread).expect("second mount lock");
            acquired_tx.send(()).expect("acquired signal");
            release_rx.recv().expect("release signal");
            drop(second_lock);
        });

        started_rx.recv_timeout(Duration::from_secs(1)).expect("lock contender started");
        assert!(
            acquired_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "second lock acquisition must block while the first lock is held"
        );

        drop(first_lock);
        acquired_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("second lock acquired after first lock was released");
        release_tx.send(()).expect("release second lock");
        handle.join().expect("lock contender thread");
    }

    #[test]
    fn daemon_cleanup_is_bounded_when_control_socket_never_replies() {
        let log_path = create_agentharborfs_test_log(
            "daemon-cleanup-is-bounded-when-control-socket-never-replies",
        );
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let socket_path = temp_dir.path().join("unresponsive-daemon.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind fake daemon socket");
        listener.set_nonblocking(true).expect("make fake daemon nonblocking");

        // Keep every accepted connection open without reading or replying. This
        // reproduces a daemon whose socket remains reachable while its request
        // handler is wedged.
        let (stop_tx, stop_rx) = mpsc::channel();
        let fake_daemon = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut connections = Vec::new();
            let mut stopping = false;
            while Instant::now() < deadline {
                if stop_rx.try_recv().is_ok() {
                    stopping = true;
                }
                match listener.accept() {
                    Ok((stream, _)) => connections.push(stream),
                    Err(error) if error.kind() == ErrorKind::WouldBlock && stopping => break,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fake daemon accept failed: {error}"),
                }
            }
            connections.len()
        });

        let runtime_dir = temp_dir.path().join("runtime");
        std::fs::create_dir(&runtime_dir).expect("create fake runtime directory");
        let mut child_command = Command::new("sh");
        child_command
            .arg("-c")
            .arg("trap '' TERM; while :; do sleep 1; done")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        child_command.process_group(0);
        let child = child_command.spawn().expect("spawn test-owned daemon process");
        let child_pid = child.id() as libc::pid_t;

        let mut guard = FuseDaemonGuard {
            child: Some(child),
            socket_path: socket_path.clone(),
            log_path: log_path.clone(),
            runtime_dir: Some(runtime_dir.clone()),
            log_dir: None,
            user_root_base: None,
        };

        let started = Instant::now();
        let shutdown_result = guard.shutdown();
        let elapsed = started.elapsed();
        let second_shutdown_result = guard.shutdown();

        let _ = stop_tx.send(());
        let accepted_connections = fake_daemon.join().expect("join fake daemon");

        // SAFETY: signal 0 does not deliver a signal; it only checks whether the
        // captured child PID still refers to a live process.
        let child_probe = unsafe { libc::kill(child_pid, 0) };
        let child_probe_error = std::io::Error::last_os_error();
        let shutdown_error = shutdown_result.as_ref().err().map_or_else(
            || "<cleanup unexpectedly succeeded>".to_owned(),
            ToString::to_string,
        );
        let diagnostics = format!(
            "elapsed={elapsed:?}\naccepted_connections={accepted_connections}\n\
             shutdown_error={shutdown_error}\nsecond_shutdown={second_shutdown_result:?}\n\
             child_probe={child_probe}\nchild_probe_error={child_probe_error}\n\
             socket_exists={}\nruntime_exists={}\n",
            socket_path.exists(),
            runtime_dir.exists()
        );
        std::fs::write(&log_path, diagnostics).expect("write AgentHarborFS cleanup diagnostics");
        let log_size = std::fs::metadata(&log_path).expect("stat AgentHarborFS test log").len();
        let failure_context = format!("log={} size={} bytes", log_path.display(), log_size);

        assert!(
            elapsed < Duration::from_secs(12),
            "cleanup took {elapsed:?}; {failure_context}"
        );
        assert!(
            shutdown_result.is_err(),
            "unresponsive cleanup RPCs must be reported; {failure_context}"
        );
        assert_eq!(
            accepted_connections, 2,
            "both graceful unmount attempts must reach the fake daemon; {failure_context}"
        );
        assert!(
            shutdown_error.contains("failed to unmount AgentHarborFS interpose"),
            "interpose timeout missing from cleanup error; {failure_context}"
        );
        assert!(
            shutdown_error.contains("failed to unmount AgentHarborFS FUSE"),
            "FUSE timeout missing from cleanup error; {failure_context}"
        );
        assert!(
            second_shutdown_result.is_ok(),
            "shutdown must be idempotent; {failure_context}"
        );
        assert_eq!(
            child_probe, -1,
            "daemon child survived cleanup; {failure_context}"
        );
        assert_eq!(
            child_probe_error.raw_os_error(),
            Some(libc::ESRCH),
            "daemon child was not reaped; {failure_context}"
        );
        assert!(
            !socket_path.exists(),
            "socket survived cleanup; {failure_context}"
        );
        assert!(
            !runtime_dir.exists(),
            "runtime state survived cleanup; {failure_context}"
        );
    }
}
