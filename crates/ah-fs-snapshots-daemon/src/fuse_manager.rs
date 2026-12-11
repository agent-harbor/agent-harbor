// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
#[cfg(unix)]
use std::ffi::CString;
use std::fs;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use agentharborfs_core::FsConfig;
use agentharborfs_core::config::BackstoreMode;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::{Duration, Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::containment::{self, ContainedPath, UserRoot};
use crate::helper_bin::{FUSE_HOST, is_terminal_spawn_error};
use crate::supervisor_process::{
    OwnedSupervisor, ProcessGroupGuard, TRANSPORT_TERMINATION_POLICY, configure_owned_process,
    terminate_and_reap,
};
#[cfg(test)]
use crate::types::AgentHarborFsMaterializationMode;
use crate::types::{
    AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsFuseState,
    AgentHarborFsFuseStatusData,
};
use std::ffi::CStr;
use std::os::fd::{AsFd, OwnedFd};

const DEFAULT_MOUNT_TIMEOUT_MS: u32 = 15_000;
const UNMOUNT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
const SUPERVISOR_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(20);
const CLEANUP_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Minimum age before the startup reaper rewrites a non-terminal
/// `status.json` left by a previous daemon instance. Mirrors the "younger than
/// a few minutes ... never touched" guard the ZFS temporary-mount sweep applies
/// (specs/FS-Snapshots/FS-Snapshots-Overview.md). A dead FUSE *mount* needs no
/// such guard — an `ENOTCONN` endpoint with no owning host is unambiguously
/// orphaned — so this bounds only the runtime-state cleanup.
#[cfg(target_os = "linux")]
const STALE_RUNTIME_MIN_AGE: Duration = Duration::from_secs(120);

/// The basename prefix every AgentHarborFS FUSE mount point carries
/// (`agentharborfs-<id>`), used to scope the startup reaper's sweep.
#[cfg(target_os = "linux")]
const AGENTHARBORFS_MOUNT_PREFIX: &str = "agentharborfs-";

/// RAII wrapper for a Linux tmpfs mount.
///
/// When `RamDisk` backstore is requested on Linux, the daemon provisions a tmpfs
/// mount (which requires root privileges) and then hands the resulting directory
/// to `agentharborfs-fuse-host` as a `HostFs` backstore. This mirrors the macOS pattern
/// where `ApfsRamDisk` (in `agentharborfs-backstore-macos`) provisions an APFS ramdisk.
///
/// Normal teardown is explicit and asynchronous. Drop only issues a lazy,
/// non-waiting detach as a final safety net when the Tokio runtime itself is
/// disappearing.
#[cfg(target_os = "linux")]
struct TmpfsMount {
    path: PathBuf,
    mounted: bool,
}

#[cfg(target_os = "linux")]
impl TmpfsMount {
    /// Create and mount a tmpfs at `path` with the given size limit.
    ///
    /// The size is specified in MiB and translates to the `size=` mount option
    /// (see `mount(8)` — tmpfs section). Requires `CAP_SYS_ADMIN` / root.
    fn create(path: &Path, size_mb: u32) -> Result<Self, FuseError> {
        fs::create_dir_all(path)?;

        let size_opt = format!("size={}m", size_mb);
        let output = std::process::Command::new("mount")
            .args(["-t", "tmpfs", "-o", &size_opt, "tmpfs"])
            .arg(path)
            .reliable_output()
            .map_err(|e| FuseError::runtime(format!("failed to run mount for tmpfs: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(FuseError::runtime(format!(
                "mount -t tmpfs failed at {}: {stderr}",
                path.display()
            )));
        }

        info!(
            path = %path.display(),
            size_mb,
            "provisioned tmpfs backstore"
        );

        Ok(Self {
            path: path.to_path_buf(),
            mounted: true,
        })
    }

    /// Tear down the tmpfs with the same bounded command policy as FUSE.
    ///
    /// State is changed only after unmount succeeds, so cancelling this future
    /// or retrying after a command error never loses ownership of a live mount.
    async fn shutdown(&mut self) -> Result<(), FuseError> {
        self.shutdown_with("umount", UNMOUNT_COMMAND_TIMEOUT).await
    }

    async fn shutdown_with(
        &mut self,
        unmount_binary: &str,
        command_timeout: Duration,
    ) -> Result<(), FuseError> {
        if self.mounted {
            run_umount_with_timeout(unmount_binary, &[], &self.path, command_timeout).await?;
            self.mounted = false;
            info!(path = %self.path.display(), "unmounted tmpfs backstore");
        }

        match timeout(command_timeout, tokio::fs::remove_dir(&self.path)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Ok(Err(error)) => Err(FuseError::runtime(format!(
                "failed to remove tmpfs mount directory {}: {error}",
                self.path.display()
            ))),
            Err(_) => Err(FuseError::runtime(format!(
                "removing tmpfs mount directory {} timed out after {:?}",
                self.path.display(),
                command_timeout
            ))),
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for TmpfsMount {
    fn drop(&mut self) {
        if !self.mounted {
            return;
        }

        let Ok(path) = CString::new(self.path.as_os_str().as_bytes()) else {
            warn!(path = %self.path.display(), "tmpfs path contains a null byte; cannot lazily detach");
            return;
        };

        // SAFETY: `path` is a valid C string. `MNT_DETACH` performs a lazy
        // detach and, unlike spawning `umount` and waiting in Drop, cannot
        // strand an async executor thread behind an external process.
        let result = unsafe { libc::umount2(path.as_ptr(), libc::MNT_DETACH) };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            if !matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOENT)) {
                warn!(
                    error = %error,
                    path = %self.path.display(),
                    "failed to lazily detach tmpfs backstore during drop"
                );
            }
        }
    }
}

/// Errors emitted by the AgentHarborFS FUSE manager.
#[derive(Debug, thiserror::Error)]
pub enum FuseError {
    #[error("AgentHarborFS FUSE host already mounted elsewhere ({0})")]
    AlreadyMounted(String),
    #[error("failed to prepare runtime: {0}")]
    Runtime(String),
    #[error("failed to spawn agentharborfs-fuse-host: {0}")]
    Spawn(String),
    /// The resolved host cannot be executed (missing, or its interpreter
    /// missing, or not executable). Terminal: retrying cannot succeed.
    #[error("{0}")]
    HelperUnavailable(String),
    #[error("mount did not become ready within {0:?}")]
    ReadyTimeout(Duration),
    #[error("operation cancelled")]
    Cancelled,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl FuseError {
    fn runtime<E: Into<String>>(msg: E) -> Self {
        Self::Runtime(msg.into())
    }
}

pub struct AgentHarborFsFuseManager {
    state: Mutex<FuseState>,
    /// Log level string (e.g. "debug", "info") propagated to child processes via RUST_LOG.
    log_level: String,
}

struct FuseState {
    /// Live hosts keyed by their mount point (the request's `mount_point`
    /// bytes). One host serves one overlay lower-layer (one workspace), so a
    /// per-user daemon runs several at once — one per workspace a session
    /// branches. Keying by mount point lets concurrent on-demand overlays of
    /// *different* workspaces coexist instead of colliding on a single mount.
    mounts: std::collections::HashMap<Vec<u8>, Arc<ManagedFuseMount>>,
}

impl AgentHarborFsFuseManager {
    pub fn new() -> Self {
        Self::with_log_level("info".to_string())
    }

    /// Create a new manager that propagates the given log level to sub-processes.
    pub fn with_log_level(log_level: String) -> Self {
        debug!(
            operation = "fuse_manager_new",
            log_level = %log_level,
            "Creating new AgentHarborFsFuseManager"
        );
        let manager = Self {
            state: Mutex::new(FuseState {
                mounts: std::collections::HashMap::new(),
            }),
            log_level,
        };
        debug!(
            operation = "fuse_manager_created",
            "AgentHarborFsFuseManager created successfully"
        );
        manager
    }

    /// Mount (or reuse) the host for `request` at `mount_point`, the
    /// request's mount point contained under the caller's per-user root
    /// (`containment`): the supervisor makes it, and gives it to the caller,
    /// only through descriptors opened beneath that root.
    pub async fn mount(
        &self,
        mut request: AgentHarborFsFuseMountRequest,
        mount_point: ContainedPath,
    ) -> Result<AgentHarborFsFuseStatusData, FuseError> {
        debug!(operation = "fuse_mount_start", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Starting FUSE mount operation");

        if request.mount_timeout_ms == 0 {
            debug!(operation = "fuse_mount_timeout_default", original_timeout = %request.mount_timeout_ms, default_timeout = %DEFAULT_MOUNT_TIMEOUT_MS, "Setting default mount timeout");
            request.mount_timeout_ms = DEFAULT_MOUNT_TIMEOUT_MS;
        }

        debug!(
            operation = "fuse_mount_acquire_lock",
            "Acquiring state lock for mount operation"
        );
        let mut guard = self.state.lock().await;
        debug!(
            operation = "fuse_mount_lock_acquired",
            "State lock acquired"
        );

        // Only a host already registered at THIS mount point is relevant: a
        // host at a different mount point serves a different workspace and must
        // not block this one (the single-mount collision this keying fixes).
        if let Some(existing) = guard.mounts.get(&request.mount_point) {
            debug!(operation = "fuse_mount_check_existing", existing_mount_point = %existing.mount_point_string(), "Checking against existing mount at this mount point");
            if existing.is_shutting_down() {
                return Err(FuseError::runtime(
                    "previous FUSE transport cleanup is still in progress",
                ));
            }
            if existing.matches(&request) {
                debug!(operation = "fuse_mount_reuse_existing", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Mount request matches existing AgentHarborFS FUSE mount, reusing");
                return Ok(existing.snapshot().await);
            }

            // Same mount point, different config (a different lower layer at the
            // same path). That is a genuine conflict for this point.
            let existing_mp = existing.mount_point_string();
            debug!(operation = "fuse_mount_conflict", existing_mount_point = %existing_mp, requested_mount_point = ?String::from_utf8_lossy(&request.mount_point), "Mount conflict detected");
            return Err(FuseError::AlreadyMounted(existing_mp));
        }

        debug!(operation = "fuse_mount_no_conflict", mount_point = ?String::from_utf8_lossy(&request.mount_point), "No existing mount conflict, proceeding with new mount");

        // Probe host-binary availability up front, before provisioning any
        // runtime state (runtime dir, tmpfs, mount point). A missing host is a
        // terminal, operator-actionable condition: resolving it here surfaces
        // the real cause to the caller immediately, instead of letting the
        // supervisor's restart-with-backoff loop swallow the spawn `ENOENT`
        // until the 15 s mount-readiness wait fires with a blind "mount did
        // not become ready" (the Linux packaged-daemon defect). The resolved
        // path is handed to the supervisor so it never re-resolves by PATH.
        // The resolution order is shared with the interpose daemon
        // (`helper_bin`).
        let host_bin = FUSE_HOST.locate().map_err(FuseError::runtime)?;
        debug!(operation = "fuse_mount_host_bin_resolved", host_bin = %host_bin.display(), "Resolved AgentHarborFS FUSE host binary");

        // A host that keeps the daemon's identity (macOS) would open a
        // HostFs store as root: refused for any requester but root.
        refuse_hostfs_for_a_host_that_keeps_root(
            &request.backstore,
            host_keeps_daemon_identity(daemon_ids().0, request.uid),
            request.uid,
        )?;

        debug!(operation = "fuse_mount_prepare_runtime", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Preparing FUSE runtime paths");
        let runtime = Arc::new(FuseRuntimePaths::prepare(&request, mount_point.root())?);
        debug!(operation = "fuse_mount_runtime_prepared", mount_point = ?String::from_utf8_lossy(&request.mount_point), "FUSE runtime paths prepared");

        // Build and persist every fallible piece of configuration before
        // provisioning tmpfs. Once that mount exists, the synchronously
        // created supervisor becomes its sole owner without another await.
        #[cfg(target_os = "linux")]
        let tmpfs_path = if matches!(&request.backstore, AgentHarborFsFuseBackstore::RamDisk(_)) {
            Some(runtime.root.join("tmpfs-backstore"))
        } else {
            None
        };

        // Derive the tmpfs root path (if any) for config building.
        #[cfg(target_os = "linux")]
        let tmpfs_root = tmpfs_path.as_deref();
        #[cfg(not(target_os = "linux"))]
        let tmpfs_root: Option<&Path> = None;

        debug!(operation = "fuse_mount_build_config", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Building filesystem configuration");
        let fs_config = Arc::new(build_fs_config(&request, tmpfs_root)?);
        debug!(operation = "fuse_mount_config_built", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Filesystem configuration built");

        debug!(operation = "fuse_mount_persist_config", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Persisting configuration to runtime directory");
        runtime.persist_config(&fs_config)?;
        debug!(operation = "fuse_mount_config_persisted", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Configuration persisted successfully");

        // On Linux, provision a tmpfs mount when a RamDisk backstore is
        // requested. The tmpfs directory becomes a HostFs root, so
        // agentharborfs-core never encounters BackstoreMode::RamDisk.
        #[cfg(target_os = "linux")]
        let tmpfs_mount = if let (Some(tmpfs_path), AgentHarborFsFuseBackstore::RamDisk(opts)) =
            (tmpfs_path.as_deref(), &request.backstore)
        {
            // The tmpfs goes on a directory the daemon makes, or finds as
            // its own, beneath the runtime directory's descriptor and never
            // through a symlink: an entry planted there must not carry the
            // mount elsewhere. No one else may change the runtime directory,
            // so the path the mount command resolves next names this one.
            let (uid, gid) = daemon_ids();
            containment::make_dir_at(runtime.dir.as_fd(), TMPFS_DIR, uid, gid, RUNTIME_DIR_MODE)
                .map_err(|e| {
                    FuseError::runtime(format!(
                        "FUSE tmpfs backstore {} refused: {e}",
                        tmpfs_path.display()
                    ))
                })?;
            let mount = TmpfsMount::create(tmpfs_path, opts.size_mb)?;

            // Chown the tmpfs to the requesting user so the FUSE host (which
            // drops privileges) can read/write the backstore directory.
            if request.uid != 0 {
                chown_path(tmpfs_path, request.uid, request.gid);
            }
            Some(mount)
        } else {
            None
        };

        debug!(operation = "fuse_mount_start_process", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Starting managed FUSE mount process");
        // `start` deliberately has no await point: once the supervisor exists,
        // it is registered in manager state in the same poll. A cancelled client
        // can therefore never detach an unowned transport supervisor.
        let mount = Arc::new(
            ManagedFuseMount::start(
                request.clone(),
                mount_point,
                runtime.clone(),
                fs_config.clone(),
                self.log_level.clone(),
                host_bin,
                #[cfg(target_os = "linux")]
                tmpfs_mount,
            )
            .map_err(FuseError::runtime)?,
        );
        debug!(operation = "fuse_mount_process_started", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Managed FUSE mount process started successfully");

        guard.mounts.insert(request.mount_point.clone(), mount.clone());
        drop(guard);
        debug!(operation = "fuse_mount_state_updated", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Mount state updated in manager");

        let timeout = Duration::from_millis(request.mount_timeout_ms as u64);
        debug!(operation = "fuse_mount_wait_ready", mount_point = ?String::from_utf8_lossy(&request.mount_point), timeout_ms = %request.mount_timeout_ms, "Waiting for mount to become ready");

        match mount.wait_until_ready(timeout).await {
            Ok(status) => {
                debug!(operation = "fuse_mount_ready", mount_point = ?String::from_utf8_lossy(&request.mount_point), "FUSE mount is ready and operational");
                Ok(status)
            }
            Err(err) => {
                warn!(error = %err, operation = "fuse_mount_startup_failed", mount_point = ?String::from_utf8_lossy(&request.mount_point), "AgentHarborFS FUSE mount failed during start-up; shutting down");
                debug!(operation = "fuse_mount_cleanup_failed", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Cleaning up failed mount");
                let cleanup_result = mount.shutdown().await;
                let mut guard = self.state.lock().await;
                if cleanup_result.is_ok()
                    && guard
                        .mounts
                        .get(&request.mount_point)
                        .is_some_and(|current| Arc::ptr_eq(current, &mount))
                {
                    guard.mounts.remove(&request.mount_point);
                }
                debug!(operation = "fuse_mount_state_cleared", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Failed mount cleared from manager state");
                match cleanup_result {
                    Ok(()) => Err(err),
                    Err(cleanup_error) => Err(FuseError::runtime(format!(
                        "{err}; failed to clean up rejected FUSE mount: {cleanup_error}"
                    ))),
                }
            }
        }
    }

    /// Tear down the host at `mount_point`, or every host when `mount_point` is
    /// empty (daemon shutdown and legacy callers that name no mount).
    pub async fn unmount(&self, mount_point: &[u8]) -> Result<(), FuseError> {
        // Keep the state lock until teardown is confirmed. On error the same
        // managed mount remains registered, preventing a second child from
        // starting and making subsequent unmount attempts return the cached
        // failure instead of silently succeeding.
        let mut guard = self.state.lock().await;
        if mount_point.is_empty() {
            let keyed: Vec<(Vec<u8>, Arc<ManagedFuseMount>)> =
                guard.mounts.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            for (key, handle) in keyed {
                handle.shutdown().await?;
                guard.mounts.remove(&key);
            }
            return Ok(());
        }
        if let Some(handle) = guard.mounts.get(mount_point).cloned() {
            handle.shutdown().await?;
            guard.mounts.remove(mount_point);
        }
        Ok(())
    }

    /// Whether any mount host is registered: starting, serving or retiring.
    ///
    /// The idle-exit predicate (specs/Daemon-Hot-Upgrades.md, "Privileged
    /// Snapshot Daemon Replacement") treats any registered host as live work,
    /// because exiting the daemon would orphan the mounts it supervises.
    pub async fn has_live_mount(&self) -> bool {
        !self.state.lock().await.mounts.is_empty()
    }

    /// How many mount hosts [`Self::has_live_mount`] sees, for the reports
    /// that name what holds a replacement.
    pub async fn live_mount_count(&self) -> usize {
        self.state.lock().await.mounts.len()
    }

    /// Status of the host at `mount_point`. An empty `mount_point` (legacy
    /// callers, `ah health`) reports a representative live host if any exists,
    /// else `Unmounted`.
    pub async fn status(&self, mount_point: &[u8]) -> AgentHarborFsFuseStatusData {
        let guard = self.state.lock().await;
        let chosen = if mount_point.is_empty() {
            guard.mounts.values().next().cloned()
        } else {
            guard.mounts.get(mount_point).cloned()
        };
        if let Some(mount) = chosen {
            drop(guard);
            mount.snapshot().await
        } else {
            let runtime_root = runtime_dir_from_env();
            AgentHarborFsFuseStatusData {
                state: AgentHarborFsFuseState::Unmounted.as_code(),
                mount_point: Vec::new(),
                pid: 0,
                restart_count: 0,
                log_path: runtime_root
                    .join("agentharborfs-fuse-host.log")
                    .to_string_lossy()
                    .into_owned()
                    .into_bytes(),
                runtime_dir: runtime_root.to_string_lossy().into_owned().into_bytes(),
                last_error: Vec::new(),
                backstore: AgentHarborFsFuseBackstore::InMemory(Vec::new()),
            }
        }
    }
}

impl Default for AgentHarborFsFuseManager {
    fn default() -> Self {
        Self::new()
    }
}

struct ManagedFuseMount {
    spec: AgentHarborFsFuseMountRequest,
    runtime: Arc<FuseRuntimePaths>,
    mount_point: PathBuf,
    status: Arc<Mutex<FuseSupervisorSnapshot>>,
    shutdown: CancellationToken,
    supervisor: OwnedSupervisor,
}

impl ManagedFuseMount {
    fn start(
        spec: AgentHarborFsFuseMountRequest,
        contained_mount_point: ContainedPath,
        runtime: Arc<FuseRuntimePaths>,
        fs_config: Arc<FsConfig>,
        log_level: String,
        host_bin: PathBuf,
        #[cfg(target_os = "linux")] tmpfs_mount: Option<TmpfsMount>,
    ) -> Result<Self, String> {
        let mount_point = path_from_bytes(&spec.mount_point)?;
        let status = Arc::new(Mutex::new(FuseSupervisorSnapshot::new()));
        let shutdown = CancellationToken::new();
        let context = FuseSupervisorContext {
            request: spec.clone(),
            runtime: runtime.clone(),
            fs_config,
            status: status.clone(),
            shutdown: shutdown.clone(),
            log_level,
            mount_point: mount_point.clone(),
            contained_mount_point,
            host_bin,
            #[cfg(target_os = "linux")]
            tmpfs_mount,
        };
        let supervisor = OwnedSupervisor::new(tokio::spawn(supervisor_loop(context)));

        Ok(Self {
            spec,
            runtime,
            mount_point,
            status,
            shutdown,
            supervisor,
        })
    }

    fn matches(&self, other: &AgentHarborFsFuseMountRequest) -> bool {
        &self.spec == other
    }

    fn mount_point_string(&self) -> String {
        self.mount_point.to_string_lossy().to_string()
    }

    async fn snapshot(&self) -> AgentHarborFsFuseStatusData {
        let snapshot = self.status.lock().await.clone();
        snapshot.to_status(&self.spec, &self.runtime)
    }

    async fn wait_until_ready(
        self: &Arc<Self>,
        timeout: Duration,
    ) -> Result<AgentHarborFsFuseStatusData, FuseError> {
        let start = Instant::now();
        loop {
            let snapshot = self.status.lock().await.clone();
            match snapshot.state {
                AgentHarborFsFuseState::Running => {
                    return Ok(snapshot.to_status(&self.spec, &self.runtime));
                }
                AgentHarborFsFuseState::Failed => {
                    return Err(FuseError::runtime(
                        String::from_utf8_lossy(&snapshot.last_error).to_string(),
                    ));
                }
                _ => {
                    if start.elapsed() >= timeout {
                        return Err(FuseError::ReadyTimeout(timeout));
                    }
                }
            }

            sleep(Duration::from_millis(200)).await;
        }
    }

    async fn shutdown(self: &Arc<Self>) -> Result<(), FuseError> {
        self.shutdown.cancel();
        self.supervisor
            .wait(SUPERVISOR_SHUTDOWN_TIMEOUT, "FUSE")
            .await
            .map_err(FuseError::runtime)
    }

    fn is_shutting_down(&self) -> bool {
        self.shutdown.is_cancelled()
    }
}

impl Drop for ManagedFuseMount {
    fn drop(&mut self) {
        // This covers cancellation between constructing a managed mount and an
        // explicit shutdown call. The normal path still awaits the supervisor.
        self.shutdown.cancel();
    }
}

#[derive(Clone)]
struct FuseSupervisorSnapshot {
    state: AgentHarborFsFuseState,
    pid: u64,
    restart_count: u32,
    last_error: Vec<u8>,
}

impl FuseSupervisorSnapshot {
    fn new() -> Self {
        Self {
            state: AgentHarborFsFuseState::Starting,
            pid: 0,
            restart_count: 0,
            last_error: Vec::new(),
        }
    }

    fn to_status(
        &self,
        spec: &AgentHarborFsFuseMountRequest,
        runtime: &FuseRuntimePaths,
    ) -> AgentHarborFsFuseStatusData {
        AgentHarborFsFuseStatusData {
            state: self.state.as_code(),
            mount_point: spec.mount_point.clone(),
            pid: self.pid,
            restart_count: self.restart_count,
            log_path: runtime.log_path.to_string_lossy().into_owned().into_bytes(),
            runtime_dir: runtime.root.to_string_lossy().into_owned().into_bytes(),
            last_error: self.last_error.clone(),
            backstore: spec.backstore.clone(),
        }
    }
}

/// Mode of a FUSE mount point the supervisor makes for its caller (what
/// `create_dir_all` gave it before, under the usual umask).
const MOUNT_POINT_MODE: libc::mode_t = 0o755;

/// Mode of a FUSE runtime directory and of the tmpfs directory in it: the
/// daemon's, readable and searchable by the host it runs as the requester.
const RUNTIME_DIR_MODE: libc::mode_t = 0o755;
/// Mode of the files the supervisor writes in a FUSE runtime directory.
const RUNTIME_FILE_MODE: libc::mode_t = 0o644;
/// The entries of a FUSE runtime directory.
const CONFIG_FILE: &CStr = c"fs-config.json";
const PID_FILE: &CStr = c"agentharborfs-fuse-host.pid";
const STATUS_FILE: &CStr = c"status.json";
const MOUNTPOINT_FILE: &CStr = c"mountpoint";
const LOG_FILE: &CStr = c"agentharborfs-fuse-host.log";
#[cfg(target_os = "linux")]
const TMPFS_DIR: &CStr = c"tmpfs-backstore";

/// The daemon's effective uid and gid.
fn daemon_ids() -> (u32, u32) {
    // SAFETY: geteuid and getegid have no preconditions.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

/// The runtime directory of a FUSE mount: its path (for the host's
/// arguments and the status) and a descriptor of it, opened without
/// following a symlink and checked to be the daemon's, through which every
/// file is written and the tmpfs directory made (`containment`).
#[derive(Clone)]
struct FuseRuntimePaths {
    root: PathBuf,
    dir: Arc<OwnedFd>,
    config_path: PathBuf,
    pid_path: PathBuf,
    status_path: PathBuf,
    mountpoint_path: PathBuf,
    log_path: PathBuf,
}

impl FuseRuntimePaths {
    /// Prepare the runtime directory of a mount for `request`.
    ///
    /// The directory is the daemon's and never the requester's: the
    /// supervisor writes the host's config, status, PID and log files there
    /// by path, and mounts a RamDisk backstore's tmpfs in it, so a
    /// requester-owned directory let the requester redirect all of that
    /// through a planted symlink. (It used to be chowned to the last
    /// requester; the host needs no write access, since it logs to the
    /// descriptors the supervisor opens for it.) A requester other than the
    /// daemon's own user gets a directory of its own under its per-user
    /// root, unless the daemon's environment names one
    /// (`AGENTHARBORFS_FUSE_RUNTIME_DIR`).
    fn prepare(
        request: &AgentHarborFsFuseMountRequest,
        user_root: &UserRoot,
    ) -> Result<Self, FuseError> {
        let (daemon_uid, _) = daemon_ids();
        let (root, dir) = if std::env::var_os("AGENTHARBORFS_FUSE_RUNTIME_DIR").is_none()
            && request.uid != daemon_uid
        {
            // A name reserved for the daemon in the per-user root: no path a
            // request names lies in it (`containment`, audit-mgr #569).
            let root = user_root.path().join(containment::FUSE_RUNTIME_DIR_NAME);
            let dir = user_root
                .contain_daemon_dir("FUSE runtime directory", containment::FUSE_RUNTIME_DIR_NAME)
                .and_then(|dir| dir.ensure_daemon_dir())
                .map_err(|e| FuseError::runtime(e.to_string()))?;
            (root, dir)
        } else {
            // The directory the daemon's environment names (or the
            // default): made if missing, then opened without following a
            // symlink and kept only if it is the daemon's, made 0755
            // through the descriptor. One a requester owns (an earlier
            // daemon chowned it to its last requester) or one reached
            // through a symlink is refused before anything is written or
            // mounted in it.
            let root = runtime_dir_from_env();
            fs::create_dir_all(&root)?;
            let dir = containment::open_daemon_dir(&root, Some(RUNTIME_DIR_MODE)).map_err(|e| {
                FuseError::runtime(format!(
                    "FUSE runtime directory {} refused: {e}",
                    root.display()
                ))
            })?;
            (root, dir)
        };

        let runtime = Self {
            dir: Arc::new(dir),
            root: root.clone(),
            config_path: root.join("fs-config.json"),
            pid_path: root.join("agentharborfs-fuse-host.pid"),
            status_path: root.join("status.json"),
            mountpoint_path: root.join("mountpoint"),
            log_path: root.join("agentharborfs-fuse-host.log"),
        };

        let mount_path = path_from_bytes(&request.mount_point)
            .map_err(|e| FuseError::runtime(format!("invalid mount path: {e}")))?;
        runtime.persist_mountpoint_path(&mount_path)?;
        Ok(runtime)
    }

    /// Write `bytes` to the file `name` of the runtime directory, through
    /// its descriptor and never through a symlink or a hard link
    /// (`containment::write_file_at`).
    fn write(&self, name: &CStr, bytes: &[u8]) -> std::io::Result<()> {
        let (uid, gid) = daemon_ids();
        containment::write_file_at(self.dir.as_fd(), name, bytes, uid, gid, RUNTIME_FILE_MODE)
    }

    /// Remove the file `name` of the runtime directory (the entry itself,
    /// never what a symlink there names); a missing one is fine.
    fn remove(&self, name: &CStr) -> std::io::Result<()> {
        containment::remove_at(self.dir.as_fd(), name, false)
    }

    /// Open the host's log in the runtime directory for appending, with the
    /// checks of [`Self::write`].
    fn open_log(&self) -> std::io::Result<fs::File> {
        let (uid, gid) = daemon_ids();
        containment::append_file_at(self.dir.as_fd(), LOG_FILE, uid, gid, RUNTIME_FILE_MODE)
    }

    fn persist_config(&self, config: &FsConfig) -> Result<(), FuseError> {
        let buf = serde_json::to_vec_pretty(config)
            .map_err(|e| FuseError::runtime(format!("failed to serialize config: {e}")))?;
        self.write(CONFIG_FILE, &buf).map_err(|e| {
            FuseError::runtime(format!(
                "failed to write FUSE config {}: {e}",
                self.config_path.display()
            ))
        })
    }

    fn persist_status(&self, status: &AgentHarborFsFuseStatusData) {
        #[allow(unused_mut)]
        let mut last_error = None;
        if !status.last_error.is_empty() {
            last_error = Some(String::from_utf8_lossy(&status.last_error).to_string());
        }

        let doc = serde_json::json!({
            "state": fuse_state_label(AgentHarborFsFuseState::from_code(status.state)),
            "mount_point": String::from_utf8_lossy(&status.mount_point),
            "pid": status.pid,
            "restart_count": status.restart_count,
            "log_path": String::from_utf8_lossy(&status.log_path),
            "runtime_dir": String::from_utf8_lossy(&status.runtime_dir),
            "last_error": last_error,
            "backstore": describe_backstore(&status.backstore),
        });

        if let Err(err) = self.write(
            STATUS_FILE,
            serde_json::to_string_pretty(&doc).unwrap().as_bytes(),
        ) {
            warn!(error = %err, path = %self.status_path.display(), "failed to persist status summary");
        }
    }

    fn persist_pid(&self, pid: u32) {
        if let Err(err) = self.write(PID_FILE, pid.to_string().as_bytes()) {
            warn!(error = %err, path = %self.pid_path.display(), "failed to persist PID file");
        }
    }

    fn clear_pid(&self) {
        if let Err(err) = self.remove(PID_FILE) {
            warn!(error = %err, path = %self.pid_path.display(), "failed to remove PID file");
        }
    }

    fn persist_mountpoint_path(&self, mount_point: &Path) -> Result<(), FuseError> {
        self.write(MOUNTPOINT_FILE, mount_point.as_os_str().as_bytes()).map_err(|e| {
            FuseError::runtime(format!(
                "failed to write FUSE mount point record {}: {e}",
                self.mountpoint_path.display()
            ))
        })
    }

    fn clear_mountpoint(&self) {
        if let Err(err) = self.remove(MOUNTPOINT_FILE) {
            warn!(error = %err, path = %self.mountpoint_path.display(), "failed to remove mountpoint metadata");
        }
    }
}

fn runtime_dir_from_env() -> PathBuf {
    std::env::var("AGENTHARBORFS_FUSE_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| ah_domain_types::get_default_fuse_runtime_dir())
}

fn path_from_bytes(bytes: &[u8]) -> Result<PathBuf, String> {
    let s = String::from_utf8(bytes.to_vec()).map_err(|e| format!("invalid UTF-8 path: {e}"))?;
    Ok(PathBuf::from(s))
}

fn fuse_state_label(state: AgentHarborFsFuseState) -> &'static str {
    match state {
        AgentHarborFsFuseState::Starting => "starting",
        AgentHarborFsFuseState::Running => "running",
        AgentHarborFsFuseState::BackingOff => "backing_off",
        AgentHarborFsFuseState::Unmounted => "unmounted",
        AgentHarborFsFuseState::Failed => "failed",
        AgentHarborFsFuseState::Unknown => "unknown",
    }
}

fn describe_backstore(backstore: &AgentHarborFsFuseBackstore) -> String {
    match backstore {
        AgentHarborFsFuseBackstore::InMemory(_) => "InMemory".to_string(),
        AgentHarborFsFuseBackstore::HostFs(opts) => format!(
            "HostFs(root={}, prefer_native_snapshots={})",
            String::from_utf8_lossy(&opts.root),
            opts.prefer_native_snapshots
        ),
        AgentHarborFsFuseBackstore::RamDisk(opts) => format!("RamDisk({}MiB)", opts.size_mb),
        AgentHarborFsFuseBackstore::Overlay(opts) => format!(
            "Overlay(lower_root={})",
            String::from_utf8_lossy(&opts.root)
        ),
    }
}

/// Build the `FsConfig` that will be serialized and passed to `agentharborfs-fuse-host`.
///
/// `tmpfs_root` is set on Linux when a `RamDisk` backstore was requested: the daemon
/// provisions a tmpfs mount and translates the request into a `HostFs` backstore
/// pointing at that mount, so `agentharborfs-core` never sees `BackstoreMode::RamDisk`.
fn build_fs_config(
    request: &AgentHarborFsFuseMountRequest,
    tmpfs_root: Option<&Path>,
) -> Result<FsConfig, FuseError> {
    // An `Overlay` backstore means on-demand branch-create over an arbitrary
    // path: the daemon owns a per-workspace copy-up backstore and overlays the
    // requested path as the read-through lower layer, rather than storing
    // branches in a caller-named backstore with no lower layer
    // (`specs/AgentHarborFS/AgentHarborFS.md:23`). `FsConfig::for_workspace`
    // wires both — `overlay.lower_root = <workspace>` and a backstore under
    // `config::default_backstore_root(<workspace>)`, which is deliberately
    // outside the workspace. Every other backstore keeps the prior
    // no-overlay, backstore-from-request behaviour unchanged.
    let mut config = match &request.backstore {
        AgentHarborFsFuseBackstore::Overlay(opts) => {
            let lower_root = path_from_bytes(&opts.root)
                .map_err(|e| FuseError::runtime(format!("invalid overlay lower root: {e}")))?;
            FsConfig::for_workspace(lower_root)
        }
        _ => FsConfig {
            backstore: backstore_from_request(&request.backstore, tmpfs_root)?,
            ..FsConfig::default()
        },
    };
    config.cache.writeback_cache = request.writeback_cache;
    // Default `direct_io = true` for daemon-managed mounts.  These are
    // always branch-path mounts under `/branches/<id>/...` used by
    // build-style workloads (cargo, ninja, just) where multiple worker
    // processes create and read each other's outputs.  Without
    // `FOPEN_DIRECT_IO` the kernel page-caches reads against the size
    // captured at CREATE time (FUSE protocol doesn't update `inode.size`
    // from the WRITE reply) and reads short-circuit to EOF on
    // freshly-written files — which surfaces as flaky
    // `E0463: can't find crate` in parallel `cargo build`.  The
    // performance trade-off (one FUSE round-trip per `read(2)` instead
    // of being served from page cache) is bounded for build artifacts,
    // and `AGENTHARBORFS_FUSE_DIRECT_IO=0` (or `direct_io: false` in a JSON
    // config) opts out for read-mostly workloads.
    config.cache.direct_io = true;
    // `enable_passthrough` follows the FsConfig default
    // (`default_enable_passthrough = true` since the per-inode
    // BackingId-sharing fix in commit `087411533` closed the
    // cross-process EIO race).  Use `AGENTHARBORFS_FUSE_PASSTHROUGH=0` on
    // the adapter's environment as a kill switch for ad-hoc opt-outs.
    // (`config.backstore` was set above, per backstore variant.)
    // Set default ownership to the requesting user so files are accessible
    config.security.enforce_posix_permissions = true;
    config.security.default_uid = request.uid;
    config.security.default_gid = request.gid;
    config.security.root_bypass_permissions = false;
    Ok(config)
}

/// Whether the FUSE host serving `uid` keeps the identity of the daemon
/// (effective uid `daemon_euid`) instead of running as `uid`: the daemon
/// serves another user and does not drop privileges for the host
/// (`spawn_agentharborfs_host`: never on macOS, whose macFUSE mounts need the
/// session's privileges; on Linux whenever a root daemon serves a non-root
/// requester).
fn host_keeps_daemon_identity(daemon_euid: u32, uid: u32) -> bool {
    let host_drops = cfg!(not(target_os = "macos"))
        && crate::supervisor_process::drops_privileges(daemon_euid, uid);
    daemon_euid != uid && !host_drops
}

/// Refuse a `HostFs` backstore for a non-root requester whose host keeps the
/// daemon's identity (`keeps_daemon_identity`, from
/// [`host_keeps_daemon_identity`]; macOS, whose macFUSE host keeps root).
///
/// Such a host opens the store as root: `Store::open` makes the root and
/// what is missing below it, creates its lock file and opens its database,
/// all by path. Confining the root to the requester's per-user root was not
/// enough: a directory there the requester owns (a former mount point, its
/// interpose runtime directory) can hold the requester's symlinks
/// (`store.lock`, `blobs`, `snapshots/<id>` to `/etc` or
/// `/Library/LaunchDaemons`), which root would follow (audit-mgr #565 on
/// macOS, review). An `Overlay` backstore is refused the same way: such a
/// host would read its lower root as root, past the permissions of every
/// directory above it. A root requester could act as root anyway and is
/// served as before.
fn refuse_hostfs_for_a_host_that_keeps_root(
    backstore: &AgentHarborFsFuseBackstore,
    keeps_daemon_identity: bool,
    uid: u32,
) -> Result<(), FuseError> {
    if matches!(
        backstore,
        AgentHarborFsFuseBackstore::HostFs(_) | AgentHarborFsFuseBackstore::Overlay(_)
    ) && keeps_daemon_identity
        && uid != 0
    {
        return Err(FuseError::runtime(
            "a HostFs or Overlay backstore needs a host that runs as the requester; this \
             platform's FUSE host keeps the daemon's identity, so it is refused for uid other \
             than root"
                .to_string(),
        ));
    }
    Ok(())
}

fn backstore_from_request(
    backstore: &AgentHarborFsFuseBackstore,
    tmpfs_root: Option<&Path>,
) -> Result<BackstoreMode, FuseError> {
    match backstore {
        AgentHarborFsFuseBackstore::InMemory(_) => Ok(BackstoreMode::InMemory),
        AgentHarborFsFuseBackstore::HostFs(opts) => {
            let root = path_from_bytes(&opts.root)
                .map_err(|e| FuseError::runtime(format!("invalid HostFs root: {e}")))?;
            // The daemon never makes the root itself (audit-mgr #565): it
            // used to `create_dir_all` it as root, so any peer had root make
            // 0755 directories wherever it named (under `/etc`, say). The
            // host opens the store and makes what is missing of it
            // (`agentharborfs_core::persist::Store::open`) with the rights
            // it runs with: the requester's where the supervisor drops
            // privileges to it (Linux), and the daemon's where it does not
            // (macOS, whose macFUSE host keeps root), in which case only a
            // root requester gets here
            // (`refuse_hostfs_for_a_host_that_keeps_root`).
            // A disk backstore is a persistent store: a host the supervisor
            // restarts (or the next daemon) reopens every snapshot and branch
            // (AgentHarborFS-Persistence.md). In-memory and tmpfs backstores
            // stay scratch.
            let _ = opts.prefer_native_snapshots;
            Ok(BackstoreMode::Persistent { root })
        }
        AgentHarborFsFuseBackstore::RamDisk(_opts) => {
            // On Linux, the daemon provisions a tmpfs mount and translates RamDisk
            // into a HostFs backstore. On other platforms, the RamDisk mode is
            // passed through for platform-specific handling (e.g. macOS APFS ramdisk).
            if let Some(root) = tmpfs_root {
                Ok(BackstoreMode::HostFs {
                    root: root.to_path_buf(),
                    prefer_native_snapshots: false,
                })
            } else {
                Ok(BackstoreMode::RamDisk {
                    size_mb: _opts.size_mb,
                })
            }
        }
        AgentHarborFsFuseBackstore::Overlay(_) => {
            // `Overlay` is resolved earlier in `build_fs_config` via
            // `FsConfig::for_workspace`, which sets both the overlay lower
            // layer and a separate copy-up backstore. It must never reach the
            // backstore-only resolver.
            Err(FuseError::runtime(
                "Overlay backstore is resolved by build_fs_config, not backstore_from_request"
                    .to_string(),
            ))
        }
    }
}

struct FuseSupervisorContext {
    request: AgentHarborFsFuseMountRequest,
    runtime: Arc<FuseRuntimePaths>,
    fs_config: Arc<FsConfig>,
    status: Arc<Mutex<FuseSupervisorSnapshot>>,
    shutdown: CancellationToken,
    log_level: String,
    mount_point: PathBuf,
    /// `mount_point` under the caller's per-user root, made and given to
    /// the caller through descriptors before each start of the host.
    contained_mount_point: ContainedPath,
    /// The `agentharborfs-fuse-host` binary resolved up front by
    /// [`AgentHarborFsFuseManager::mount`]; the supervisor spawns exactly this
    /// path and never re-resolves by ambient `PATH`.
    host_bin: PathBuf,
    #[cfg(target_os = "linux")]
    tmpfs_mount: Option<TmpfsMount>,
}

async fn supervisor_loop(context: FuseSupervisorContext) {
    let FuseSupervisorContext {
        request,
        runtime,
        fs_config,
        status,
        shutdown,
        log_level,
        mount_point,
        contained_mount_point,
        host_bin,
        #[cfg(target_os = "linux")]
        mut tmpfs_mount,
    } = context;
    let control_path = mount_point.join(".agentharborfs").join("control");
    let mut backoff = BACKOFF_MIN;
    let mut restart_count = 0u32;
    let mut terminal_error = None;

    loop {
        if shutdown.is_cancelled() {
            break;
        }

        update_status(
            &status,
            &request,
            &runtime,
            AgentHarborFsFuseState::Starting,
            0,
            restart_count,
            None,
        )
        .await;

        if let Err(err) = contained_mount_point.ensure_dir(MOUNT_POINT_MODE).map(drop) {
            let error = format!("failed to prepare FUSE mount point: {err}");
            update_status(
                &status,
                &request,
                &runtime,
                AgentHarborFsFuseState::Failed,
                0,
                restart_count,
                Some(error.clone()),
            )
            .await;
            terminal_error = Some(error);
            break;
        }

        runtime
            .persist_config(&fs_config)
            .unwrap_or_else(|e| warn!(error = %e, "failed to rewrite FsConfig before mount"));

        match spawn_agentharborfs_host(&host_bin, &request, &mount_point, &runtime, &log_level)
            .await
        {
            Ok((mut child, mut process_group)) => {
                let pid = u32::try_from(process_group.id()).unwrap_or_default();
                runtime.persist_pid(pid);
                let ready_deadline = Duration::from_millis(if request.mount_timeout_ms == 0 {
                    DEFAULT_MOUNT_TIMEOUT_MS
                } else {
                    request.mount_timeout_ms
                } as u64);

                match wait_for_control(
                    &mount_point,
                    &control_path,
                    request.uid,
                    request.allow_other,
                    request.allow_root,
                    ready_deadline,
                    &shutdown,
                )
                .await
                {
                    Ok(()) => {
                        backoff = BACKOFF_MIN;
                        update_status(
                            &status,
                            &request,
                            &runtime,
                            AgentHarborFsFuseState::Running,
                            pid as u64,
                            restart_count,
                            None,
                        )
                        .await;
                    }
                    Err(err) => {
                        warn!(error = %err, "AgentHarborFS FUSE control plane did not become ready in time");
                        let cleanup_status = FuseCleanupStatus {
                            status: &status,
                            request: &request,
                            runtime: &runtime,
                            restart_count,
                        };
                        terminate_transport_until_reaped(
                            &mut child,
                            &mut process_group,
                            "after readiness failure",
                            pid as u64,
                            &cleanup_status,
                        )
                        .await;
                        runtime.clear_pid();
                        unmount_contained_until_gone(
                            &contained_mount_point,
                            &mount_point,
                            &cleanup_status,
                        )
                        .await;
                        if shutdown.is_cancelled() {
                            break;
                        }
                        restart_count += 1;
                        update_status(
                            &status,
                            &request,
                            &runtime,
                            AgentHarborFsFuseState::BackingOff,
                            0,
                            restart_count,
                            Some(err.to_string()),
                        )
                        .await;
                        if wait_backoff(backoff, &shutdown).await {
                            break;
                        }
                        backoff = (backoff * 2).min(BACKOFF_MAX);
                        continue;
                    }
                }

                let wait_fut = child.wait();
                tokio::select! {
                    status_res = wait_fut => {
                        let exit_msg = match status_res {
                            Ok(exit) => format!("agentharborfs-fuse-host exited: {exit}"),
                            Err(err) => {
                                let error = format!("failed waiting on agentharborfs-fuse-host: {err}");
                                terminal_error = Some(error.clone());
                                error
                            }
                        };

                        restart_count += 1;
                        update_status(
                            &status,
                            &request,
                            &runtime,
                            AgentHarborFsFuseState::BackingOff,
                            0,
                            restart_count,
                            Some(exit_msg.clone()),
                        )
                        .await;
                        let cleanup_status = FuseCleanupStatus {
                            status: &status,
                            request: &request,
                            runtime: &runtime,
                            restart_count,
                        };
                        terminate_transport_until_reaped(
                            &mut child,
                            &mut process_group,
                            "after host exit",
                            pid as u64,
                            &cleanup_status,
                        )
                        .await;
                        runtime.clear_pid();
                        unmount_contained_until_gone(&contained_mount_point, &mount_point, &cleanup_status).await;

                        if shutdown.is_cancelled() || terminal_error.is_some() {
                            break;
                        }

                        warn!(message = %exit_msg, "agentharborfs-fuse-host crashed; restarting with backoff");
                        if wait_backoff(backoff, &shutdown).await {
                            break;
                        }
                        backoff = (backoff * 2).min(BACKOFF_MAX);
                        continue;
                    }
                    _ = shutdown.cancelled() => {
                        let cleanup_status = FuseCleanupStatus {
                            status: &status,
                            request: &request,
                            runtime: &runtime,
                            restart_count,
                        };
                        terminate_transport_until_reaped(
                            &mut child,
                            &mut process_group,
                            "during shutdown",
                            pid as u64,
                            &cleanup_status,
                        )
                        .await;
                        runtime.clear_pid();
                        break;
                    }
                }
            }
            Err(FuseError::HelperUnavailable(error)) => {
                // A host that cannot be executed is reported at once, not
                // retried with backoff until the readiness wait gives up
                // (FS-Snapshots-Overview.md § "How the daemon resolves its
                // helper binaries").
                warn!(error = %error, "agentharborfs-fuse-host cannot be executed; failing the mount");
                update_status(
                    &status,
                    &request,
                    &runtime,
                    AgentHarborFsFuseState::Failed,
                    0,
                    restart_count,
                    Some(error.clone()),
                )
                .await;
                terminal_error = Some(error);
                break;
            }
            Err(err) => {
                restart_count += 1;
                update_status(
                    &status,
                    &request,
                    &runtime,
                    AgentHarborFsFuseState::BackingOff,
                    0,
                    restart_count,
                    Some(err.to_string()),
                )
                .await;

                if wait_backoff(backoff, &shutdown).await {
                    break;
                }
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }

    let cleanup_status = FuseCleanupStatus {
        status: &status,
        request: &request,
        runtime: &runtime,
        restart_count,
    };
    unmount_contained_until_gone(&contained_mount_point, &mount_point, &cleanup_status).await;

    #[cfg(target_os = "linux")]
    if let Some(tmpfs_mount) = tmpfs_mount.as_mut() {
        loop {
            match tmpfs_mount.shutdown().await {
                Ok(()) => break,
                Err(error) => {
                    let message = format!("failed to clean up tmpfs backstore: {error}");
                    warn!(error = %error, path = %tmpfs_mount.path.display(), "tmpfs cleanup remains unresolved; retrying");
                    cleanup_status.report_failure(0, message).await;
                    sleep(CLEANUP_RETRY_DELAY).await;
                }
            }
        }
    }

    runtime.clear_pid();
    runtime.clear_mountpoint();
    let final_state = if terminal_error.is_some() {
        AgentHarborFsFuseState::Failed
    } else {
        AgentHarborFsFuseState::Unmounted
    };
    update_status(
        &status,
        &request,
        &runtime,
        final_state,
        0,
        restart_count,
        terminal_error,
    )
    .await;
}

/// Status context shared by the retrying cleanup phases of one supervisor.
struct FuseCleanupStatus<'a> {
    status: &'a Arc<Mutex<FuseSupervisorSnapshot>>,
    request: &'a AgentHarborFsFuseMountRequest,
    runtime: &'a Arc<FuseRuntimePaths>,
    restart_count: u32,
}

impl FuseCleanupStatus<'_> {
    async fn report_failure(&self, pid: u64, message: String) {
        update_status(
            self.status,
            self.request,
            self.runtime,
            AgentHarborFsFuseState::Failed,
            pid,
            self.restart_count,
            Some(message),
        )
        .await;
    }
}

/// Retain both the child and its process-group identity until the entire tree
/// has disappeared. Each individual attempt is bounded; the supervisor owns
/// and retries the cleanup after a caller's bounded wait has elapsed.
async fn terminate_transport_until_reaped(
    child: &mut Child,
    process_group: &mut ProcessGroupGuard,
    context: &str,
    pid: u64,
    cleanup_status: &FuseCleanupStatus<'_>,
) {
    loop {
        match terminate_and_reap(child, process_group, TRANSPORT_TERMINATION_POLICY).await {
            Ok(()) => return,
            Err(error) => {
                let message =
                    format!("failed to terminate agentharborfs-fuse-host {context}: {error}");
                warn!(
                    error = %error,
                    process_group = process_group.id(),
                    %context,
                    "FUSE transport cleanup remains unresolved; retrying"
                );
                cleanup_status.report_failure(pid, message).await;
                sleep(CLEANUP_RETRY_DELAY).await;
            }
        }
    }
}

/// [`unmount_until_gone`] for a mount point under a per-user root, after the
/// directories above it are checked again (`ContainedPath::check_ancestors`):
/// still the daemon's and on the per-user root's filesystem. The unmount
/// commands resolve the path by name as root, so a mount in one of those
/// directories could otherwise answer for the last component (a symlink to
/// another mount point, which root would unmount). When the check fails,
/// nothing is unmounted by path; the failure is reported instead.
async fn unmount_contained_until_gone(
    contained: &ContainedPath,
    mount_point: &Path,
    cleanup_status: &FuseCleanupStatus<'_>,
) {
    if let Err(error) = contained.check_ancestors() {
        let message = format!("the FUSE mount point is not unmounted by path: {error}");
        warn!(error = %error, path = %mount_point.display(), "refusing to unmount a FUSE mount point whose directories changed");
        cleanup_status.report_failure(0, message).await;
        return;
    }
    unmount_until_gone(mount_point, cleanup_status).await;
}

/// Confirm that the mount is gone before allowing a restart or releasing the
/// manager's ownership. Command failures are retried by this long-lived task,
/// while callers remain bounded by [`SUPERVISOR_SHUTDOWN_TIMEOUT`].
async fn unmount_until_gone(mount_point: &Path, cleanup_status: &FuseCleanupStatus<'_>) {
    loop {
        match try_unmount(mount_point).await {
            Ok(()) => return,
            Err(error) => {
                let message = format!("failed to unmount AgentHarborFS FUSE mount: {error}");
                warn!(error = %error, path = %mount_point.display(), "FUSE unmount remains unresolved; retrying");
                cleanup_status.report_failure(0, message).await;
                sleep(CLEANUP_RETRY_DELAY).await;
            }
        }
    }
}

async fn update_status(
    shared: &Arc<Mutex<FuseSupervisorSnapshot>>,
    req: &AgentHarborFsFuseMountRequest,
    runtime: &Arc<FuseRuntimePaths>,
    state: AgentHarborFsFuseState,
    pid: u64,
    restart_count: u32,
    last_error: Option<String>,
) {
    let mut guard = shared.lock().await;
    guard.state = state;
    guard.pid = pid;
    guard.restart_count = restart_count;
    guard.last_error = last_error.map(|s| s.into_bytes()).unwrap_or_default();
    let snapshot = guard.clone();
    drop(guard);
    runtime.persist_status(&snapshot.to_status(req, runtime));
}

async fn spawn_agentharborfs_host(
    binary: &Path,
    request: &AgentHarborFsFuseMountRequest,
    mount_point: &Path,
    runtime: &FuseRuntimePaths,
    log_level: &str,
) -> Result<(Child, ProcessGroupGuard), FuseError> {
    let mut cmd = Command::new(binary);
    configure_owned_process(&mut cmd);
    // Propagate the daemon's log level so the FUSE host emits debug-level tracing
    // entries into its log file (agentharborfs-fuse-host.log in the runtime directory).
    cmd.env("RUST_LOG", log_level);
    cmd.arg("--config").arg(&runtime.config_path);
    if request.allow_other {
        cmd.arg("--allow-other");
    }
    if request.allow_root {
        cmd.arg("--allow-root");
    }
    if request.auto_unmount {
        cmd.arg("--auto-unmount");
    }
    if request.writeback_cache {
        cmd.arg("--writeback-cache");
    }
    // Add overlay materialization mode
    cmd.arg("--overlay-materialization");
    cmd.arg(request.materialization_mode.to_cli_arg());
    cmd.arg(mount_point);

    let stdout_file = runtime.open_log()?;
    let stderr_file = stdout_file.try_clone()?;
    cmd.stdout(Stdio::from(stdout_file));
    cmd.stderr(Stdio::from(stderr_file));

    // Drop privileges to the requesting user before spawning when the daemon
    // itself is running as root. In user-mode (non-root) we must NOT attempt to
    // manipulate supplemental groups because that requires CAP_SETGID and
    // results in EPERM, preventing the host process from spawning.
    //
    // On macOS, we skip privilege dropping for FUSE mounts because:
    // 1. macFUSE requires privileges that are tied to login sessions, not just groups
    // 2. Even with initgroups(), the subprocess lacks the session-based authorizations
    // 3. The FUSE host runs with the requesting user's uid/gid in its config, so
    //    file ownership is still correct within the mounted filesystem
    #[cfg(unix)]
    {
        let current_euid = unsafe { libc::geteuid() };

        // On macOS, skip privilege dropping - FUSE mounting requires session-based
        // privileges that can't be transferred via setuid/initgroups.
        #[cfg(target_os = "macos")]
        {
            if current_euid == 0 && request.uid != 0 {
                debug!(
                    uid = request.uid,
                    gid = request.gid,
                    "skipping privilege drop on macOS for FUSE mount (requires session privileges)"
                );
            }
        }

        // On Linux, drop privileges as before
        #[cfg(not(target_os = "macos"))]
        if current_euid == 0 && request.uid != 0 {
            // The unsafe block is required by CommandExt but the operations are
            // limited to setting the uid/gid of the child process plus
            // preserving CAP_SYS_ADMIN through setuid + execve via the
            // ambient-capability mechanism.  CAP_SYS_ADMIN is required for the
            // FUSE host to issue `FUSE_DEV_IOC_BACKING_OPEN`, the ioctl that
            // attaches a backing-file fd to a FUSE handle for the
            // FUSE_PASSTHROUGH fast path.
            //
            // TODO(passthrough-eperm): on Linux 6.12 this sequence puts
            // CAP_SYS_ADMIN into the child's permitted, effective, inheritable
            // AND ambient sets (verified by reading `/proc/self/status` from
            // inside the child immediately after exec) — yet
            // `FUSE_DEV_IOC_BACKING_OPEN` still returns EPERM at the kernel's
            // `capable(CAP_SYS_ADMIN)` check in `fuse_backing_open()`.  The
            // exact reason isn't yet understood (file->f_cred captured at
            // open time?  user-namespace mismatch?).  Until that's resolved
            // the actual passthrough hot path needs the FUSE host to keep
            // running as root, which means *not* hitting this branch.  The
            // code below is kept correct so it's a one-line revert at the
            // gate when the EPERM root cause is identified.
            crate::supervisor_process::drop_privileges_before_exec(
                &mut cmd,
                request.uid,
                request.gid,
                crate::supervisor_process::RetainedCapabilities::SysAdmin,
            );
            debug!(
                uid = request.uid,
                gid = request.gid,
                "dropping privileges for FUSE host process"
            );
        } else {
            debug!(
                uid = request.uid,
                gid = request.gid,
                current_euid,
                "running as non-root; skipping privilege drop for FUSE host process"
            );
        }

        // On macOS, also log when running as non-root
        #[cfg(target_os = "macos")]
        if current_euid != 0 {
            debug!(
                uid = request.uid,
                gid = request.gid,
                current_euid,
                "running as non-root on macOS; no privilege adjustment needed"
            );
        }
    }

    info!(
        mount_point = %mount_point.display(),
        binary = %binary.display(),
        uid = request.uid,
        gid = request.gid,
        allow_other = request.allow_other,
        auto_unmount = request.auto_unmount,
        "spawning agentharborfs-fuse-host"
    );

    let child = cmd.spawn().map_err(|err| {
        let message = format!("{}: {err}", binary.display());
        if is_terminal_spawn_error(&err) {
            FuseError::HelperUnavailable(format!(
                "cannot execute agentharborfs-fuse-host at {message}"
            ))
        } else {
            FuseError::Spawn(message)
        }
    })?;
    let process_group = ProcessGroupGuard::for_child(&child).map_err(|error| {
        FuseError::runtime(format!(
            "failed to retain agentharborfs-fuse-host process-group ownership: {error}"
        ))
    })?;
    Ok((child, process_group))
}

/// Best-effort chown of `path` to `uid:gid`. Logs a warning on failure.
///
/// Note: This function is currently unused but kept for potential future use
/// when FUSE mounting requires chown operations.
#[cfg(unix)]
#[allow(dead_code)]
fn chown_path(path: &Path, uid: u32, gid: u32) {
    let path_cstr = match CString::new(path.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => {
            warn!(path = %path.display(), "path contains interior null bytes; skipping chown");
            return;
        }
    };
    unsafe {
        if libc::chown(path_cstr.as_ptr(), uid, gid) != 0 {
            let err = std::io::Error::last_os_error();
            warn!(error = %err, path = %path.display(), uid, gid, "failed to chown path");
        }
    }
}

async fn wait_for_control(
    mount_point: &Path,
    control_path: &Path,
    uid: u32,
    _allow_other: bool,
    allow_root: bool,
    timeout: Duration,
    shutdown: &CancellationToken,
) -> Result<(), FuseError> {
    #[cfg(not(target_os = "linux"))]
    let _ = mount_point;

    let start = Instant::now();
    while start.elapsed() < timeout {
        if std::fs::OpenOptions::new().read(true).open(control_path).is_ok() {
            #[cfg(target_os = "linux")]
            {
                // A stale regular file can exist at `.agentharborfs/control` when the previous mount
                // disappeared unexpectedly. For non-root, non-allow_root mounts, require an
                // actual mount point to avoid false readiness.
                if uid == 0 || allow_root {
                    return Ok(());
                }
                if is_mount_point_mounted(mount_point) {
                    return Ok(());
                }
            }

            #[cfg(not(target_os = "linux"))]
            {
                return Ok(());
            }
        }

        // When the filesystem is mounted by a non-root UID without `allow_root`, the privileged
        // supervisor may be unable to probe `.agentharborfs/control` directly (FUSE can deny requests
        // from root unless explicitly allowed). In that configuration, fall back to verifying
        // that the mount point itself is mounted.
        if uid != 0 && !allow_root {
            #[cfg(target_os = "linux")]
            if is_mount_point_mounted(mount_point) {
                return Ok(());
            }
        }

        if shutdown.is_cancelled() {
            return Err(FuseError::Cancelled);
        }

        sleep(Duration::from_millis(200)).await;
    }

    Err(FuseError::ReadyTimeout(timeout))
}

#[cfg(target_os = "linux")]
fn is_mount_point_mounted(mount_point: &Path) -> bool {
    mount_point_mount_state(mount_point).unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn mount_point_mount_state(mount_point: &Path) -> std::io::Result<bool> {
    // Linux mountinfo escapes whitespace and backslashes with octal sequences;
    // compare in that representation so a path containing spaces cannot be
    // mistaken for an ordinary directory and released while still mounted.
    let mount_point = mount_point
        .to_string_lossy()
        .replace('\\', "\\134")
        .replace(' ', "\\040")
        .replace('\t', "\\011")
        .replace('\n', "\\012");
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")?;

    for line in mountinfo.lines() {
        let mut parts = line.split_whitespace();
        // Fields: id parent major:minor root mount_point ...
        let _id = parts.next();
        let _parent = parts.next();
        let _major_minor = parts.next();
        let _root = parts.next();
        let Some(mount_path) = parts.next() else {
            continue;
        };
        if mount_path == mount_point {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Darwin's answer to the Linux `/proc/self/mountinfo` probe above.
///
/// There is no procfs on Darwin, but `statfs(2)` answers exactly the same
/// question: `f_mntonname` is the mount root of the filesystem currently
/// serving `mount_point`, so `mount_point` is itself a mount point if and only
/// if the two name the same directory.
///
/// The comparison is made on canonicalised paths rather than on the raw
/// strings because Darwin resolves `/tmp`, `/var` and `/etc` through symlinks
/// into `/private`, so a caller-supplied `/tmp/x` and the kernel-reported
/// `/private/tmp` denote one directory under two spellings.
///
/// An error is returned rather than `Ok(false)` whenever the path cannot be
/// inspected — a wedged FUSE mount makes `statfs` fail — so callers fall
/// through to the real unmount commands instead of concluding "already gone".
///
/// <https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/statfs.2.html>
#[cfg(target_os = "macos")]
fn mount_point_mount_state(mount_point: &Path) -> std::io::Result<bool> {
    use std::ffi::{CStr, CString, OsStr};
    use std::os::unix::ffi::OsStrExt as _;

    let raw = CString::new(mount_point.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "mount point contains an interior NUL byte",
        )
    })?;
    // SAFETY: `raw` is a valid NUL-terminated C string that outlives the call,
    // and `buffer` is a correctly sized, zero-initialised `statfs` output.
    let mut buffer: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(raw.as_ptr(), &mut buffer) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the kernel always NUL-terminates `f_mntonname` within its
    // `MAXPATHLEN` buffer.
    let mount_root = unsafe { CStr::from_ptr(buffer.f_mntonname.as_ptr()) };
    let mount_root = Path::new(OsStr::from_bytes(mount_root.to_bytes()));
    Ok(mount_point.canonicalize()? == mount_root.canonicalize()?)
}

async fn try_unmount(path: &Path) -> Result<(), FuseError> {
    // Platform-specific unmount strategies:
    // - Linux: Try fusermount -u first (preferred for FUSE), then umount as fallback
    // - macOS: Use umount directly (fusermount doesn't exist on macOS)
    #[cfg(target_os = "linux")]
    {
        // A successful procfs read is authoritative and avoids invoking
        // privileged helpers for ordinary directories used by tests and by
        // hosts that already auto-unmounted themselves.
        if matches!(mount_point_mount_state(path), Ok(false)) {
            return Ok(());
        }

        let strategies: &[(&str, &[&str])] = &[("fusermount", &["-u"]), ("umount", &[])];
        let result = run_unmount_strategies(path, strategies).await;
        if result.is_err() && matches!(mount_point_mount_state(path), Ok(false)) {
            // The host may have auto-unmounted between the first procfs probe
            // and the command failures.
            return Ok(());
        }
        result
    }

    #[cfg(target_os = "macos")]
    {
        // Same shape as the Linux branch: a successful kernel probe is
        // authoritative, so an ordinary directory that was never mounted (or a
        // host that already unmounted itself) is reported clean without
        // invoking a privileged helper.
        //
        // Without this, `unmount_until_gone` — which retries forever by design
        // and relies on `try_unmount` eventually succeeding — never terminates
        // on Darwin for a path that is not a mount point, because neither
        // `umount` nor `diskutil unmount` can succeed on one. Every caller
        // then burns its whole `SUPERVISOR_SHUTDOWN_TIMEOUT` and reports
        // "FUSE supervisor did not finish cleanup within 20s" even though
        // there was nothing left to clean up.
        if matches!(mount_point_mount_state(path), Ok(false)) {
            return Ok(());
        }

        let strategies: &[(&str, &[&str])] = &[("umount", &[]), ("diskutil", &["unmount"])];
        let result = run_unmount_strategies(path, strategies).await;
        if result.is_err() && matches!(mount_point_mount_state(path), Ok(false)) {
            // The host may have auto-unmounted between the first probe and the
            // command failures.
            return Ok(());
        }
        result
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        run_unmount_strategies(path, &[("umount", &[])]).await
    }
}

async fn run_unmount_strategies(
    mount_point: &Path,
    strategies: &[(&str, &[&str])],
) -> Result<(), FuseError> {
    let mut failures = Vec::with_capacity(strategies.len());
    for (binary, args) in strategies {
        match run_umount(binary, args, mount_point).await {
            Ok(()) => return Ok(()),
            Err(error) => failures.push(error.to_string()),
        }
    }

    Err(FuseError::runtime(format!(
        "all unmount strategies failed for {}: {}",
        mount_point.display(),
        failures.join("; ")
    )))
}

async fn run_umount(binary: &str, base_args: &[&str], mount_point: &Path) -> Result<(), FuseError> {
    run_umount_with_timeout(binary, base_args, mount_point, UNMOUNT_COMMAND_TIMEOUT).await
}

async fn run_umount_with_timeout(
    binary: &str,
    base_args: &[&str],
    mount_point: &Path,
    command_timeout: Duration,
) -> Result<(), FuseError> {
    let mut cmd = Command::new(binary);
    cmd.args(base_args).arg(mount_point);
    cmd.kill_on_drop(true);
    match timeout(command_timeout, cmd.output()).await {
        Ok(Ok(output)) if output.status.success() => Ok(()),
        Ok(Ok(output)) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr_lower = stderr.to_ascii_lowercase();
            if stderr_lower.contains("not mounted")
                || stderr_lower.contains("not currently mounted")
            {
                return Ok(());
            }
            Err(FuseError::runtime(format!(
                "{binary} {} exited with {}: {stderr}",
                mount_point.display(),
                output.status
            )))
        }
        Ok(Err(err)) => Err(FuseError::runtime(format!("failed to run {binary}: {err}"))),
        Err(_) => Err(FuseError::runtime(format!(
            "{binary} {} timed out after {:?}",
            mount_point.display(),
            command_timeout
        ))),
    }
}

/// Reap AgentHarborFS FUSE state left behind when a host died without an
/// orderly teardown — a daemon crash, an idle-exit (`--idle-exit-after`), or an
/// OOM kill. The supervisor's own cleanup retries "until gone", so it cannot run
/// at all once the daemon process is gone; nothing else reaps the residue, and
/// it persists across daemon restarts (issue
/// `2026-11-17-agentharborfs-fuse-leaks-orphaned-mounts-and-stale-runtime-state-...`).
///
/// Called once at daemon startup. Two independent sweeps:
///   1. **Dead mount points.** Every `agentharborfs-*` FUSE mount whose endpoint
///      reports `ENOTCONN` ("transport endpoint is not connected") and which no
///      live process serves is lazily unmounted (`fusermount -u -z`) and its
///      now-empty mount-point directory removed. A mount whose host still
///      answers is never `ENOTCONN`, so a live session's mount is never touched.
///   2. **Stale runtime status.** This daemon's own `status.json`, if a previous
///      instance left it in a non-terminal state (`starting`/`running`/
///      `backing-off`) whose mount is gone and whose pid is dead, is rewritten to
///      a terminal `failed` with `restart_count` reset — so `ah health` and
///      status queries stop reporting a host that is not there. A min-age guard
///      protects a status a concurrent instance may be mid-write on.
#[cfg(target_os = "linux")]
pub async fn reap_stale_agentharborfs_mounts() {
    let runtime_root = runtime_dir_from_env();
    for mount_point in agentharborfs_fuse_mount_points() {
        if !mount_is_dead_endpoint(&mount_point) {
            // Live or responsive mount: not ours to reap.
            continue;
        }
        if mount_point_has_live_host(&mount_point) {
            // A process still references it; leave it to that process's own
            // teardown rather than racing it.
            continue;
        }
        info!(
            operation = "fuse_reap_stale_mount",
            mount_point = %mount_point.display(),
            "Reaping orphaned AgentHarborFS FUSE mount (transport endpoint not connected, no owning host)"
        );
        lazy_unmount_and_remove(&mount_point).await;
    }

    reap_stale_runtime_status(&runtime_root);
}

#[cfg(not(target_os = "linux"))]
pub async fn reap_stale_agentharborfs_mounts() {}

/// Parse `/proc/self/mountinfo` for AgentHarborFS FUSE mount points.
///
/// The `mountinfo` format places the mount point at field index 4 and, after a
/// ` - ` separator, the filesystem type and mount source. An AgentHarborFS FUSE
/// mount has source `agentharborfs` (fstype `fuse.agentharborfs` or a bare
/// `fuse`) and a mount-point basename beginning with `agentharborfs-`. See
/// <https://www.kernel.org/doc/Documentation/filesystems/proc.txt> §3.5.
#[cfg(target_os = "linux")]
fn agentharborfs_fuse_mount_points() -> Vec<PathBuf> {
    let Ok(contents) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return Vec::new();
    };
    let mut points = Vec::new();
    for line in contents.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let left_fields: Vec<&str> = left.split(' ').collect();
        let Some(raw_mount_point) = left_fields.get(4) else {
            continue;
        };
        let mut right_fields = right.split(' ');
        let fstype = right_fields.next().unwrap_or("");
        let source = right_fields.next().unwrap_or("");
        if !fstype.starts_with("fuse") {
            continue;
        }
        if fstype != "fuse.agentharborfs" && source != "agentharborfs" {
            continue;
        }
        let mount_point = PathBuf::from(unescape_mountinfo(raw_mount_point));
        let is_agentharborfs = mount_point
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(AGENTHARBORFS_MOUNT_PREFIX));
        if is_agentharborfs {
            points.push(mount_point);
        }
    }
    points
}

/// Decode the octal escapes `/proc/self/mountinfo` uses for space (`\040`),
/// tab (`\011`), newline (`\012`) and backslash (`\134`).
#[cfg(target_os = "linux")]
fn unescape_mountinfo(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut bytes = raw.bytes().peekable();
    while let Some(b) = bytes.next() {
        if b == b'\\' {
            let d0 = bytes.peek().copied();
            if let Some(d0) = d0 {
                if (b'0'..=b'7').contains(&d0) {
                    // Consume exactly three octal digits.
                    let mut digits = [d0, 0, 0];
                    bytes.next();
                    let mut ok = true;
                    for slot in digits.iter_mut().skip(1) {
                        match bytes.peek().copied() {
                            Some(d) if (b'0'..=b'7').contains(&d) => {
                                *slot = d;
                                bytes.next();
                            }
                            _ => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        let val =
                            (digits[0] - b'0') * 64 + (digits[1] - b'0') * 8 + (digits[2] - b'0');
                        out.push(val as char);
                        continue;
                    }
                }
            }
            out.push('\\');
            continue;
        }
        out.push(b as char);
    }
    out
}

/// Whether accessing `mount_point` fails with `ENOTCONN` — the signature of a
/// FUSE mount whose host has died and severed the `/dev/fuse` connection. A live
/// host answers `statfs`, so this is never true for a healthy mount.
#[cfg(target_os = "linux")]
fn mount_is_dead_endpoint(mount_point: &Path) -> bool {
    match std::fs::metadata(mount_point) {
        Ok(_) => false,
        Err(err) => err.raw_os_error() == Some(libc::ENOTCONN),
    }
}

/// Whether any live process has `mount_point` in its command line — i.e. a host
/// still (or again) owns it. A conservative guard layered on top of the
/// `ENOTCONN` check so the reaper never races a host that is being (re)started.
#[cfg(target_os = "linux")]
fn mount_point_has_live_host(mount_point: &Path) -> bool {
    let needle = mount_point.as_os_str().as_bytes();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let cmdline_path = entry.path().join("cmdline");
        let Ok(cmdline) = std::fs::read(&cmdline_path) else {
            continue;
        };
        // cmdline is NUL-separated argv; a substring match over the raw bytes
        // finds the mount point whichever argument carries it.
        if cmdline.windows(needle.len()).any(|window| window == needle) {
            return true;
        }
    }
    false
}

/// Lazily unmount a dead FUSE mount and remove its now-empty mount-point
/// directory. `fusermount -u -z` detaches the mount immediately and frees the
/// kernel entry once the last reference is dropped, which is the only unmount
/// that reliably clears an `ENOTCONN` endpoint without blocking.
#[cfg(target_os = "linux")]
async fn lazy_unmount_and_remove(mount_point: &Path) {
    match run_umount("fusermount", &["-u", "-z"], mount_point).await {
        Ok(()) => {}
        Err(error) => {
            // `umount -l` is the fallback when fusermount is unavailable.
            if let Err(error2) = run_umount("umount", &["-l"], mount_point).await {
                warn!(
                    mount_point = %mount_point.display(),
                    %error,
                    fallback_error = %error2,
                    "could not unmount orphaned AgentHarborFS FUSE mount; leaving the mount-point directory in place"
                );
                return;
            }
        }
    }
    // Only remove the directory once the mount is gone, and only if empty; a
    // non-empty directory is not ours to delete.
    if let Err(error) = std::fs::remove_dir(mount_point) {
        if error.kind() != std::io::ErrorKind::NotFound {
            debug!(
                mount_point = %mount_point.display(),
                %error,
                "orphaned AgentHarborFS mount unmounted; mount-point directory not removed"
            );
        }
    }
}

/// Rewrite this daemon's own `status.json` to a terminal `failed` state when a
/// previous instance left it non-terminal for a dead host. Best effort: a
/// status that cannot be read or parsed is left untouched.
#[cfg(target_os = "linux")]
fn reap_stale_runtime_status(runtime_root: &Path) {
    // Only a runtime directory that is the daemon's own is touched, and its
    // files only through its descriptor, never through a symlink: one an
    // earlier daemon chowned to a requester may hold an entry its owner
    // planted (`containment`).
    let Ok(dir) = containment::open_daemon_dir(runtime_root, None) else {
        return;
    };
    let status_path = runtime_root.join("status.json");
    let Ok(meta) = containment::stat_entry(dir.as_fd(), STATUS_FILE) else {
        return;
    };
    if meta.st_mode & libc::S_IFMT != libc::S_IFREG {
        return;
    }
    // Min-age guard: do not touch a status a concurrent/just-started instance
    // may be mid-write on.
    let modified = std::time::UNIX_EPOCH + Duration::from_secs(meta.st_mtime.max(0) as u64);
    if let Ok(age) = std::time::SystemTime::now().duration_since(modified) {
        if age < STALE_RUNTIME_MIN_AGE {
            return;
        }
    }
    let Ok(raw) =
        containment::open_beneath(dir.as_fd(), STATUS_FILE, libc::O_RDONLY | libc::O_NONBLOCK)
            .and_then(|fd| std::io::read_to_string(fs::File::from(fd)))
    else {
        return;
    };
    let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    let state = doc.get("state").and_then(|v| v.as_str()).unwrap_or("");
    let is_non_terminal = matches!(
        state,
        "starting" | "running" | "backing-off" | "backing_off"
    );
    if !is_non_terminal {
        return;
    }
    // Only reap when the recorded mount is actually gone and the recorded pid is
    // not a live process — otherwise a live host still owns this status.
    let mount_point = doc.get("mount_point").and_then(|v| v.as_str()).unwrap_or("");
    if !mount_point.is_empty() && mount_is_live(Path::new(mount_point)) {
        return;
    }
    let pid = doc.get("pid").and_then(|v| v.as_u64()).unwrap_or(0);
    if pid != 0 && pid_is_live(pid) {
        return;
    }
    info!(
        operation = "fuse_reap_stale_status",
        status_path = %status_path.display(),
        previous_state = %state,
        "Clearing stale AgentHarborFS runtime status left by a dead host"
    );
    if let Some(obj) = doc.as_object_mut() {
        obj.insert("state".into(), serde_json::json!("failed"));
        obj.insert("pid".into(), serde_json::json!(0));
        obj.insert("restart_count".into(), serde_json::json!(0));
        obj.insert(
            "last_error".into(),
            serde_json::json!("reaped at daemon startup: host died without teardown"),
        );
    }
    if let Ok(serialized) = serde_json::to_string_pretty(&doc) {
        let (uid, gid) = daemon_ids();
        let _ = containment::write_file_at(
            dir.as_fd(),
            STATUS_FILE,
            serialized.as_bytes(),
            uid,
            gid,
            RUNTIME_FILE_MODE,
        );
    }
    // Drop the stale pid file so nothing reads a dead pid as live.
    let _ = containment::remove_at(dir.as_fd(), PID_FILE, false);
}

/// Whether `mount_point` is a live (responsive) mount: it exists and does not
/// report `ENOTCONN`.
#[cfg(target_os = "linux")]
fn mount_is_live(mount_point: &Path) -> bool {
    std::fs::metadata(mount_point).is_ok()
}

/// Whether process `pid` currently exists.
#[cfg(target_os = "linux")]
fn pid_is_live(pid: u64) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

async fn wait_backoff(delay: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        _ = shutdown.cancelled() => true,
        _ = sleep(delay) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use std::ffi::OsString;
    use std::time::{SystemTime, UNIX_EPOCH};

    use tempfile::tempdir;

    use once_cell::sync::Lazy;

    static TEST_GUARD: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

    #[cfg(target_os = "linux")]
    struct ScopedEnv {
        key: &'static str,
        original: Option<OsString>,
    }

    #[cfg(target_os = "linux")]
    impl ScopedEnv {
        fn set(key: &'static str, value: &Path) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for ScopedEnv {
        fn drop(&mut self) {
            match self.original.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn unique_test_log(test_name: &str) -> PathBuf {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("daemon crate must be nested below the workspace root");
        let log_dir = workspace.join("target/test-logs/ah-fs-snapshots-daemon");
        fs::create_dir_all(&log_dir).expect("create FUSE manager test log directory");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX epoch")
            .as_nanos();
        log_dir.join(format!("{test_name}-{}-{nanos}.log", std::process::id()))
    }

    fn make_command_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let script_path = dir.join(name);
        fs::write(&script_path, format!("#!/bin/sh\n{body}\n")).expect("write fake unmount helper");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions =
                fs::metadata(&script_path).expect("stat fake unmount helper").permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&script_path, permissions)
                .expect("make fake unmount helper executable");
        }
        script_path
    }

    fn make_failing_command_script(dir: &Path, name: &str, diagnostic: &str) -> PathBuf {
        make_command_script(
            dir,
            name,
            &format!("printf '%s\\n' '{}' >&2\nexit 23", diagnostic),
        )
    }

    fn make_stub_host_script(dir: &Path) -> PathBuf {
        let script_path = dir.join("stub-agentharborfs-fuse-host.sh");
        let content = r#"#!/usr/bin/env bash
set -euo pipefail
mountpoint="${@: -1}"
mkdir -p "$mountpoint/.agentharborfs"
touch "$mountpoint/.agentharborfs/control"
trap 'rm -f "$mountpoint/.agentharborfs/control"; exit 0' SIGTERM SIGINT
while true; do sleep 1; done
"#;
        fs::write(&script_path, content).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&script_path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&script_path, perms).unwrap();
        }
        script_path
    }

    /// `mount_point` contained under the temporary directory, as the test
    /// process's own user (the manager tests mount in temporary directories).
    fn contained(mount_point: &Path) -> ContainedPath {
        // SAFETY: geteuid and getegid have no preconditions.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        UserRoot::at_unchecked(&std::env::temp_dir(), uid, gid)
            .contain("FUSE mount point", mount_point)
            .expect("a temporary mount point is contained")
    }

    fn sample_request(mount_point: &Path) -> AgentHarborFsFuseMountRequest {
        AgentHarborFsFuseMountRequest {
            mount_point: mount_point.to_string_lossy().into_owned().into_bytes(),
            uid: 0,
            gid: 0,
            allow_other: true,
            allow_root: true,
            auto_unmount: false,
            writeback_cache: false,
            mount_timeout_ms: 10_000,
            backstore: AgentHarborFsFuseBackstore::InMemory(Vec::new()),
            materialization_mode: AgentHarborFsMaterializationMode::default(),
        }
    }

    /// Verifies that FUSE manager can mount and unmount a stub host process.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mount_and_unmount_stub_host() {
        let _guard = TEST_GUARD.lock().await;
        let runtime_dir = tempdir().unwrap();
        let mount_dir = tempdir().unwrap();
        let host_stub_dir = tempdir().unwrap();
        let stub_bin = make_stub_host_script(host_stub_dir.path());
        std::env::set_var("AGENTHARBORFS_FUSE_RUNTIME_DIR", runtime_dir.path());
        std::env::set_var("AGENTHARBORFS_FUSE_HOST_BIN", &stub_bin);

        let manager = AgentHarborFsFuseManager::new();
        let req = sample_request(mount_dir.path());
        let status = manager
            .mount(req.clone(), contained(mount_dir.path()))
            .await
            .expect("mount works");
        assert_eq!(
            AgentHarborFsFuseState::from_code(status.state),
            AgentHarborFsFuseState::Running
        );
        assert!(status.pid > 0);

        manager.unmount(b"").await.expect("unmounted");
        let status = manager.status(b"").await;
        assert_eq!(
            AgentHarborFsFuseState::from_code(status.state),
            AgentHarborFsFuseState::Unmounted
        );
    }

    #[tokio::test]
    async fn unmount_strategies_preserve_every_failure() {
        let _guard = TEST_GUARD.lock().await;
        let log_path = unique_test_log("unmount-strategies-preserve-every-failure");
        let command_dir = tempdir().expect("create fake unmount command directory");
        let mount_dir = tempdir().expect("create fake mount directory");
        let first = make_failing_command_script(command_dir.path(), "first", "first failure");
        let second = make_failing_command_script(command_dir.path(), "second", "second failure");
        let first = first.to_string_lossy().into_owned();
        let second = second.to_string_lossy().into_owned();
        let no_args: &[&str] = &[];

        let result = run_unmount_strategies(
            mount_dir.path(),
            &[(first.as_str(), no_args), (second.as_str(), no_args)],
        )
        .await;
        let diagnostics = format!("result={result:?}\n");
        fs::write(&log_path, diagnostics).expect("write unmount strategy diagnostics");
        let log_size = fs::metadata(&log_path).expect("stat unmount strategy diagnostics").len();
        let failure_context = format!("log={} size={log_size} bytes", log_path.display());

        let error = result.expect_err(&failure_context).to_string();
        assert!(
            error.contains("first failure"),
            "first strategy diagnostic was discarded: {error}; {failure_context}"
        );
        assert!(
            error.contains("second failure"),
            "fallback strategy diagnostic was discarded: {error}; {failure_context}"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn tmpfs_cleanup_timeout_preserves_ownership_for_retry() {
        let _guard = TEST_GUARD.lock().await;
        let log_path = unique_test_log("tmpfs-cleanup-timeout-preserves-ownership-for-retry");
        let command_dir = tempdir().expect("create fake tmpfs command directory");
        let mount_root = tempdir().expect("create fake tmpfs parent");
        let mount_path = mount_root.path().join("tmpfs");
        fs::create_dir(&mount_path).expect("create fake tmpfs mountpoint");
        let slow = make_command_script(
            command_dir.path(),
            "slow-unmount",
            "trap '' TERM\nwhile :; do :; done",
        );
        let successful = make_command_script(command_dir.path(), "successful-unmount", "exit 0");
        let slow = slow.to_string_lossy().into_owned();
        let successful = successful.to_string_lossy().into_owned();
        let mut mount = TmpfsMount {
            path: mount_path.clone(),
            mounted: true,
        };

        let started = Instant::now();
        let first = mount.shutdown_with(&slow, Duration::from_millis(50)).await;
        let first_elapsed = started.elapsed();
        let still_owned = mount.mounted;
        let second = mount.shutdown_with(&successful, Duration::from_secs(1)).await;
        let diagnostics = format!(
            "first={first:?}\nfirst_elapsed={first_elapsed:?}\n\
             still_owned={still_owned}\nsecond={second:?}\n\
             final_mounted={}\npath_exists={}\n",
            mount.mounted,
            mount_path.exists()
        );
        fs::write(&log_path, diagnostics).expect("write tmpfs cleanup diagnostics");
        let log_size = fs::metadata(&log_path).expect("stat tmpfs cleanup diagnostics").len();
        let failure_context = format!("log={} size={log_size} bytes", log_path.display());

        assert!(
            first.is_err(),
            "slow cleanup did not time out; {failure_context}"
        );
        assert!(
            first_elapsed < Duration::from_secs(1),
            "tmpfs cleanup exceeded its bounded wait: {first_elapsed:?}; {failure_context}"
        );
        assert!(
            still_owned,
            "timed-out cleanup disarmed tmpfs ownership; {failure_context}"
        );
        assert!(
            second.is_ok(),
            "retry did not complete cleanup: {second:?}; {failure_context}"
        );
        assert!(
            !mount.mounted && !mount_path.exists(),
            "successful retry left tmpfs state behind; {failure_context}"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn operational_startup_failure_releases_manager_after_cleanup() {
        let _guard = TEST_GUARD.lock().await;
        let log_path =
            unique_test_log("operational-startup-failure-releases-manager-after-cleanup");
        let runtime_dir = tempdir().expect("create FUSE runtime directory");
        let mount_root = tempdir().expect("create rejected mount root");
        let regular_file = mount_root.path().join("not-a-directory");
        fs::write(&regular_file, b"blocks create_dir_all")
            .expect("create regular-file mount ancestor");
        let mount_point = regular_file.join("mount");
        let _runtime = ScopedEnv::set("AGENTHARBORFS_FUSE_RUNTIME_DIR", runtime_dir.path());
        // `mount` resolves the host binary before the supervisor prepares the
        // mount point, so without an executable host this test fails earlier
        // than the failure it is about ("agentharborfs-fuse-host not found"):
        // a target directory where only this package was built has no real
        // host beside the test binary. The stub is never started, because
        // preparing the mount point fails first.
        let host_dir = tempdir().expect("create stub FUSE host directory");
        let host_bin = make_stub_host_script(host_dir.path());
        let _host = ScopedEnv::set("AGENTHARBORFS_FUSE_HOST_BIN", &host_bin);

        let manager = AgentHarborFsFuseManager::new();
        let mount_result =
            manager.mount(sample_request(&mount_point), contained(&mount_point)).await;
        let status = manager.status(b"").await;
        let followup_unmount = manager.unmount(b"").await;
        let diagnostics = format!(
            "mount_result={mount_result:?}\nstatus={status:?}\n\
             followup_unmount={followup_unmount:?}\n"
        );
        fs::write(&log_path, diagnostics).expect("write operational failure diagnostics");
        let log_size = fs::metadata(&log_path).expect("stat operational failure diagnostics").len();
        let failure_context = format!("log={} size={log_size} bytes", log_path.display());

        let mount_error = mount_result.expect_err(&failure_context).to_string();
        assert!(
            mount_error.contains("failed to prepare FUSE mount point"),
            "unexpected mount error: {mount_error}; {failure_context}"
        );
        assert_eq!(
            AgentHarborFsFuseState::from_code(status.state),
            AgentHarborFsFuseState::Unmounted,
            "manager retained an operationally failed but fully cleaned supervisor; {failure_context}"
        );
        assert!(
            followup_unmount.is_ok(),
            "clean manager rejected a follow-up unmount: {followup_unmount:?}; {failure_context}"
        );
    }

    /// A host that resolves but cannot be executed (its interpreter is
    /// missing, so `execve` fails with `ENOENT`) fails the mount at once with
    /// that cause, instead of being retried with backoff until the 15 s
    /// readiness wait expires (FS-Snapshots-Overview.md § "How the daemon
    /// resolves its helper binaries").
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_host_that_cannot_execute_fails_the_mount_at_once() {
        let _guard = TEST_GUARD.lock().await;
        let runtime_dir = tempdir().expect("create FUSE runtime directory");
        let mount_root = tempdir().expect("create mount root");
        let host_dir = tempdir().expect("create broken host directory");
        let broken = host_dir.path().join("agentharborfs-fuse-host");
        fs::write(&broken, "#!/nonexistent/agentharborfs-test-interpreter\n")
            .expect("write broken host");
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&broken, fs::Permissions::from_mode(0o755))
                .expect("make broken host executable");
        }
        let _runtime = ScopedEnv::set("AGENTHARBORFS_FUSE_RUNTIME_DIR", runtime_dir.path());
        let _host = ScopedEnv::set("AGENTHARBORFS_FUSE_HOST_BIN", &broken);

        let manager = AgentHarborFsFuseManager::new();
        let started = Instant::now();
        let mount_point = mount_root.path().join("mnt");
        let result = manager.mount(sample_request(&mount_point), contained(&mount_point)).await;
        let elapsed = started.elapsed();
        let error = result.expect_err("a host that cannot execute must fail the mount").to_string();
        assert!(
            elapsed < Duration::from_secs(5),
            "an unexecutable host must fail at once, took {elapsed:?}: {error}"
        );
        assert!(
            error.contains("cannot execute agentharborfs-fuse-host at")
                && error.contains(&broken.display().to_string()),
            "error must name the cause and the binary: {error}"
        );
        manager.unmount(b"").await.expect("the failed mount must leave a clean manager");
    }

    // Production-mode default-path assertions are platform-specific by
    // design: Linux uses XDG_RUNTIME_DIR (per-user); macOS uses
    // /var/run/agent-harbor (system-wide LaunchDaemon path); Windows
    // uses LOCALAPPDATA. The single-test-fits-all version of this used
    // to assert the Linux shape and fail on macOS — covering each
    // platform's actual contract is the proper fix.

    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn default_runtime_dir_linux_uses_xdg_runtime_dir() {
        let _guard = TEST_GUARD.lock().await;
        let runtime_base = tempdir().unwrap();
        let old_runtime = std::env::var_os("AGENTHARBORFS_FUSE_RUNTIME_DIR");
        let old_xdg = std::env::var_os("XDG_RUNTIME_DIR");
        let old_dev_mode = std::env::var_os("AH_DEV_MODE");

        std::env::remove_var("AGENTHARBORFS_FUSE_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", runtime_base.path());
        std::env::set_var("AH_DEV_MODE", "0");

        assert_eq!(
            runtime_dir_from_env(),
            runtime_base.path().join("agentharborfsd").join("fuse-runtime")
        );

        match old_runtime {
            Some(value) => std::env::set_var("AGENTHARBORFS_FUSE_RUNTIME_DIR", value),
            None => std::env::remove_var("AGENTHARBORFS_FUSE_RUNTIME_DIR"),
        }
        match old_xdg {
            Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
        match old_dev_mode {
            Some(value) => std::env::set_var("AH_DEV_MODE", value),
            None => std::env::remove_var("AH_DEV_MODE"),
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn default_runtime_dir_macos_prod_uses_system_path() {
        let _guard = TEST_GUARD.lock().await;
        let old_runtime = std::env::var_os("AGENTHARBORFS_FUSE_RUNTIME_DIR");
        let old_dev_mode = std::env::var_os("AH_DEV_MODE");

        std::env::remove_var("AGENTHARBORFS_FUSE_RUNTIME_DIR");
        std::env::set_var("AH_DEV_MODE", "0");

        // macOS prod mode = system-wide LaunchDaemon path, which by
        // design is /var/run/agent-harbor (accessible to all users).
        assert_eq!(
            runtime_dir_from_env(),
            std::path::PathBuf::from("/var/run/agent-harbor/fuse-runtime")
        );

        match old_runtime {
            Some(value) => std::env::set_var("AGENTHARBORFS_FUSE_RUNTIME_DIR", value),
            None => std::env::remove_var("AGENTHARBORFS_FUSE_RUNTIME_DIR"),
        }
        match old_dev_mode {
            Some(value) => std::env::set_var("AH_DEV_MODE", value),
            None => std::env::remove_var("AH_DEV_MODE"),
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn default_runtime_dir_macos_dev_uses_user_cache() {
        let _guard = TEST_GUARD.lock().await;
        let old_runtime = std::env::var_os("AGENTHARBORFS_FUSE_RUNTIME_DIR");
        let old_dev_mode = std::env::var_os("AH_DEV_MODE");

        std::env::remove_var("AGENTHARBORFS_FUSE_RUNTIME_DIR");
        std::env::set_var("AH_DEV_MODE", "1");

        let result = runtime_dir_from_env();
        let home = std::path::PathBuf::from(std::env::var("HOME").expect("HOME"));
        // dev mode = per-user path under ~/Library/Caches/agent-harbor/run;
        // worktree-suffix isolation may add a per-tree component but
        // the prefix is invariant.
        assert!(
            result.starts_with(home.join("Library/Caches/agent-harbor/run")),
            "expected dev-mode runtime under ~/Library/Caches/agent-harbor/run, got {result:?}"
        );
        assert!(
            result.ends_with("fuse-runtime"),
            "runtime dir tail must be 'fuse-runtime', got {result:?}"
        );

        match old_runtime {
            Some(value) => std::env::set_var("AGENTHARBORFS_FUSE_RUNTIME_DIR", value),
            None => std::env::remove_var("AGENTHARBORFS_FUSE_RUNTIME_DIR"),
        }
        match old_dev_mode {
            Some(value) => std::env::set_var("AH_DEV_MODE", value),
            None => std::env::remove_var("AH_DEV_MODE"),
        }
    }

    #[test]
    fn host_bin_candidates_search_sibling_then_libexec() {
        let exe_dir = PathBuf::from("/opt/agent-harbor/bin");
        let candidates = FUSE_HOST.candidates(Some(&exe_dir));
        // The daemon's own directory (a dev cargo-target profile dir, or a
        // bundle that ships the host beside the daemon) comes first.
        assert_eq!(candidates[0], exe_dir.join("agentharborfs-fuse-host"));
        // Then the documented install layout: a sibling libexec/, directly and
        // under agent-harbor/.
        assert!(
            candidates.contains(&PathBuf::from(
                "/opt/agent-harbor/libexec/agentharborfs-fuse-host"
            )),
            "libexec sibling missing: {candidates:?}"
        );
        assert!(
            candidates.contains(&PathBuf::from(
                "/opt/agent-harbor/libexec/agent-harbor/agentharborfs-fuse-host"
            )),
            "libexec/agent-harbor sibling missing: {candidates:?}"
        );
        // It never consults the ambient PATH.
        assert!(
            !candidates.iter().any(|c| c == Path::new("agentharborfs-fuse-host")),
            "resolution must not fall back to a bare PATH name: {candidates:?}"
        );
    }

    #[test]
    fn host_bin_candidates_adds_profile_dir_for_test_binary() {
        // A daemon test binary lives in `<profile>/deps/`; the stable sibling
        // copy of the host sits one level up.
        let exe_dir = PathBuf::from("/work/target/debug/deps");
        let candidates = FUSE_HOST.candidates(Some(&exe_dir));
        assert!(
            candidates.contains(&PathBuf::from("/work/target/debug/agentharborfs-fuse-host")),
            "profile-dir fallback missing for a deps/ test binary: {candidates:?}"
        );
    }

    #[test]
    fn host_bin_candidates_empty_without_exe_dir() {
        assert!(FUSE_HOST.candidates(None).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unescape_mountinfo_decodes_octal_escapes() {
        // mountinfo escapes space as \040, tab as \011, backslash as \134.
        assert_eq!(
            unescape_mountinfo("/run/user/1003/agentharborfs-a\\040b"),
            "/run/user/1003/agentharborfs-a b"
        );
        assert_eq!(unescape_mountinfo("/plain/path"), "/plain/path");
        assert_eq!(unescape_mountinfo("a\\134b"), "a\\b");
        // A lone backslash that is not a valid octal escape is preserved.
        assert_eq!(unescape_mountinfo("a\\b"), "a\\b");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reap_stale_runtime_status_rewrites_dead_nonterminal_status() {
        let dir = tempdir().expect("create runtime dir");
        let status_path = dir.path().join("status.json");
        let pid_path = dir.path().join("agentharborfs-fuse-host.pid");
        // A non-terminal status for a mount that does not exist and pid 0 — the
        // exact residue the issue reports (state "starting", pid 0).
        fs::write(
            &status_path,
            serde_json::to_string_pretty(&serde_json::json!({
                "state": "starting",
                "mount_point": "/run/user/1003/agentharborfs-does-not-exist-deadbeef",
                "pid": 0,
                "restart_count": 1,
                "backstore": "Overlay(lower_root=/x)"
            }))
            .unwrap(),
        )
        .expect("write status.json");
        fs::write(&pid_path, "0").expect("write pid file");
        // Backdate past the min-age guard.
        let old = std::time::SystemTime::now() - (STALE_RUNTIME_MIN_AGE + Duration::from_secs(60));
        filetime_set(&status_path, old);

        reap_stale_runtime_status(dir.path());

        let rewritten: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&status_path).unwrap()).unwrap();
        assert_eq!(
            rewritten["state"], "failed",
            "status not transitioned: {rewritten}"
        );
        assert_eq!(
            rewritten["restart_count"], 0,
            "restart_count not reset: {rewritten}"
        );
        // The recorded mount_point is preserved for debugging.
        assert_eq!(
            rewritten["mount_point"],
            "/run/user/1003/agentharborfs-does-not-exist-deadbeef"
        );
        assert!(!pid_path.exists(), "stale pid file not removed");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reap_stale_runtime_status_spares_young_status() {
        let dir = tempdir().expect("create runtime dir");
        let status_path = dir.path().join("status.json");
        fs::write(
            &status_path,
            serde_json::json!({ "state": "starting", "mount_point": "", "pid": 0 }).to_string(),
        )
        .expect("write status.json");
        // Freshly written (within the min-age guard): a concurrent instance may
        // still be mid-write, so the reaper must not touch it.
        reap_stale_runtime_status(dir.path());
        let doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&status_path).unwrap()).unwrap();
        assert_eq!(
            doc["state"], "starting",
            "a young status must be left alone: {doc}"
        );
    }

    #[cfg(target_os = "linux")]
    fn filetime_set(path: &Path, when: std::time::SystemTime) {
        // Set both atime and mtime via libc utimes, so the min-age guard sees
        // the backdated mtime without pulling in an extra dev-dependency.
        use std::os::unix::ffi::OsStrExt;
        let secs = when
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as libc::time_t)
            .unwrap_or(0);
        let tv = libc::timeval {
            tv_sec: secs,
            tv_usec: 0,
        };
        let times = [tv, tv];
        let cpath = CString::new(path.as_os_str().as_bytes()).unwrap();
        unsafe {
            libc::utimes(cpath.as_ptr(), times.as_ptr());
        }
    }

    /// Audit review (#565 on macOS): a host that keeps the daemon's
    /// identity would open a HostFs store as root, following symlinks the
    /// requester planted in it, so a HostFs backstore is refused for a
    /// non-root requester of such a host; a host that runs as the requester
    /// (Linux) is given any root, and a root requester is served as before.
    #[test]
    fn contain_hostfs_backstore_is_refused_when_the_host_keeps_root() {
        let hostfs =
            AgentHarborFsFuseBackstore::HostFs(crate::types::AgentHarborFsHostFsBackstore {
                root: b"/private/var/stand-in/store".to_vec(),
                prefer_native_snapshots: false,
            });
        let refused = refuse_hostfs_for_a_host_that_keeps_root(&hostfs, true, 501);
        assert!(
            refused.as_ref().is_err_and(|e| e.to_string().contains("runs as the requester")),
            "a non-root requester's HostFs store is refused for a root host: {refused:?}"
        );
        assert!(
            refuse_hostfs_for_a_host_that_keeps_root(&hostfs, true, 0).is_ok(),
            "a root requester is served as before"
        );
        let overlay =
            AgentHarborFsFuseBackstore::Overlay(crate::types::AgentHarborFsHostFsBackstore {
                root: b"/Users/someone/private/sub".to_vec(),
                prefer_native_snapshots: false,
            });
        assert!(
            refuse_hostfs_for_a_host_that_keeps_root(&overlay, true, 501).is_err(),
            "a root host would read a non-root requester's overlay lower root as root"
        );
        assert!(
            refuse_hostfs_for_a_host_that_keeps_root(&hostfs, false, 1000).is_ok(),
            "a host that runs as the requester opens its own store"
        );
        assert!(
            refuse_hostfs_for_a_host_that_keeps_root(
                &AgentHarborFsFuseBackstore::InMemory(Vec::new()),
                true,
                501
            )
            .is_ok()
        );

        // Who keeps the daemon's identity: never the requester's own daemon
        // or root serving root; a root daemon serving another user on macOS
        // (macFUSE needs it), never on Linux (the host drops to the user).
        assert!(!host_keeps_daemon_identity(1000, 1000));
        assert!(!host_keeps_daemon_identity(0, 0));
        #[cfg(target_os = "macos")]
        assert!(host_keeps_daemon_identity(0, 501));
        #[cfg(not(target_os = "macos"))]
        assert!(!host_keeps_daemon_identity(0, 1000));
    }
}
