// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
#[cfg(unix)]
use std::ffi::CString;
use std::fs::{self, OpenOptions};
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

use crate::helper_bin::{FUSE_HOST, is_terminal_spawn_error};
use crate::supervisor_process::{
    OwnedSupervisor, ProcessGroupGuard, TRANSPORT_TERMINATION_POLICY, configure_owned_process,
    terminate_and_reap,
};
use crate::teardown_authority::TeardownAuthority;

#[cfg(target_os = "macos")]
mod macos_teardown;
#[cfg(test)]
use crate::types::AgentHarborFsMaterializationMode;
use crate::types::{
    AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsFuseState,
    AgentHarborFsFuseStatusData,
};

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
    /// A teardown request named a mount point this daemon started no host at,
    /// or a host started for a uid the requester may not stop
    /// ([`TeardownAuthority`]). The message says which.
    #[error("{0}")]
    UnmountRefused(String),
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

    pub async fn mount(
        &self,
        mut request: AgentHarborFsFuseMountRequest,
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

        debug!(operation = "fuse_mount_prepare_runtime", mount_point = ?String::from_utf8_lossy(&request.mount_point), "Preparing FUSE runtime paths");
        let runtime = Arc::new(FuseRuntimePaths::prepare(&request)?);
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
    /// empty, as the daemon itself (its shutdown). Requests from peers go
    /// through [`Self::unmount_as`] with the peer's authority instead.
    pub async fn unmount(&self, mount_point: &[u8]) -> Result<(), FuseError> {
        self.unmount_as(mount_point, TeardownAuthority::Any).await
    }

    /// Tear down the host at `mount_point` for a requester holding
    /// `authority`, or, when `mount_point` is empty (an older client's request
    /// that names no mount point), every host `authority` may stop.
    ///
    /// SECURITY: the manager's own records decide, never the path the request
    /// names. A named mount point must be one this daemon started a host at,
    /// and that host must have been started for a uid `authority` may stop
    /// (see [`TeardownAuthority`]); otherwise the request is refused and no
    /// host is touched. An unaddressed request stops only the hosts the
    /// requester may stop.
    pub async fn unmount_as(
        &self,
        mount_point: &[u8],
        authority: TeardownAuthority,
    ) -> Result<(), FuseError> {
        // Keep the state lock until teardown is confirmed. On error the same
        // managed mount remains registered, preventing a second child from
        // starting and making subsequent unmount attempts return the cached
        // failure instead of silently succeeding.
        let mut guard = self.state.lock().await;
        if mount_point.is_empty() {
            let keyed: Vec<(Vec<u8>, Arc<ManagedFuseMount>)> = guard
                .mounts
                .iter()
                .filter(|(_, handle)| authority.may_stop(handle.spec.uid))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (key, handle) in keyed {
                handle.shutdown().await?;
                guard.mounts.remove(&key);
            }
            return Ok(());
        }
        let Some(handle) = guard.mounts.get(mount_point).cloned() else {
            return Err(FuseError::UnmountRefused(format!(
                "unmount refused: no AgentHarborFS FUSE host this daemon started is mounted at {}",
                String::from_utf8_lossy(mount_point)
            )));
        };
        if !authority.may_stop(handle.spec.uid) {
            return Err(FuseError::UnmountRefused(authority.refusal(
                "AgentHarborFS FUSE host",
                &handle.mount_point_string(),
                handle.spec.uid,
            )));
        }
        handle.shutdown().await?;
        guard.mounts.remove(mount_point);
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

#[cfg(test)]
impl AgentHarborFsFuseManager {
    /// Register a host record for `spec`, as [`Self::mount`] does, but under a
    /// supervisor that only waits for its shutdown instead of running a host.
    ///
    /// The tests of who may stop which host use it: they need records owned by
    /// several uids, which a test process cannot start real hosts for. What a
    /// stop does to a real host is covered by the stub-host tests.
    pub(crate) async fn register_idle_host_for_tests(
        &self,
        spec: AgentHarborFsFuseMountRequest,
        runtime_root: &Path,
    ) {
        let mount_point = path_from_bytes(&spec.mount_point).expect("test mount point is UTF-8");
        let runtime = Arc::new(FuseRuntimePaths {
            root: runtime_root.to_path_buf(),
            config_path: runtime_root.join("fs-config.json"),
            pid_path: runtime_root.join("agentharborfs-fuse-host.pid"),
            status_path: runtime_root.join("status.json"),
            mountpoint_path: runtime_root.join("mountpoint"),
            log_path: runtime_root.join("agentharborfs-fuse-host.log"),
        });
        let shutdown = CancellationToken::new();
        let stopped = shutdown.clone();
        let mount = Arc::new(ManagedFuseMount {
            spec: spec.clone(),
            runtime,
            mount_point,
            status: Arc::new(Mutex::new(FuseSupervisorSnapshot::new())),
            shutdown,
            supervisor: OwnedSupervisor::new(tokio::spawn(async move {
                stopped.cancelled().await;
            })),
        });
        self.state.lock().await.mounts.insert(spec.mount_point, mount);
    }

    /// Whether a host is registered at `mount_point`.
    pub(crate) async fn has_host_at_for_tests(&self, mount_point: &[u8]) -> bool {
        self.state.lock().await.mounts.contains_key(mount_point)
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

#[derive(Clone)]
struct FuseRuntimePaths {
    root: PathBuf,
    config_path: PathBuf,
    pid_path: PathBuf,
    status_path: PathBuf,
    mountpoint_path: PathBuf,
    log_path: PathBuf,
}

impl FuseRuntimePaths {
    fn prepare(request: &AgentHarborFsFuseMountRequest) -> Result<Self, FuseError> {
        let root = runtime_dir_from_env();
        fs::create_dir_all(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&root)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&root, perms)?;

            // Chown the runtime directory to the requesting user so the FUSE host
            // process (which runs as that user) can write logs and status files.
            if request.uid != 0 {
                let path_cstr = CString::new(root.as_os_str().as_bytes())
                    .map_err(|_| FuseError::runtime("runtime path contains null bytes"))?;
                unsafe {
                    if libc::chown(path_cstr.as_ptr(), request.uid, request.gid) != 0 {
                        let err = std::io::Error::last_os_error();
                        warn!(error = %err, path = %root.display(), "failed to chown runtime directory");
                    }
                }
            }
        }

        let runtime = Self {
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

    fn persist_config(&self, config: &FsConfig) -> Result<(), FuseError> {
        let buf = serde_json::to_vec_pretty(config)
            .map_err(|e| FuseError::runtime(format!("failed to serialize config: {e}")))?;
        fs::write(&self.config_path, buf)?;
        Ok(())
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

        if let Err(err) = fs::write(
            &self.status_path,
            serde_json::to_string_pretty(&doc).unwrap(),
        ) {
            warn!(error = %err, path = %self.status_path.display(), "failed to persist status summary");
        }
    }

    fn persist_pid(&self, pid: u32) {
        if let Err(err) = fs::write(&self.pid_path, pid.to_string()) {
            warn!(error = %err, path = %self.pid_path.display(), "failed to persist PID file");
        }
    }

    fn clear_pid(&self) {
        if let Err(err) = fs::remove_file(&self.pid_path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                warn!(error = %err, path = %self.pid_path.display(), "failed to remove PID file");
            }
        }
    }

    fn persist_mountpoint_path(&self, mount_point: &Path) -> Result<(), FuseError> {
        fs::write(
            &self.mountpoint_path,
            mount_point.to_string_lossy().into_owned().into_bytes(),
        )?;
        Ok(())
    }

    fn clear_mountpoint(&self) {
        if let Err(err) = fs::remove_file(&self.mountpoint_path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                warn!(error = %err, path = %self.mountpoint_path.display(), "failed to remove mountpoint metadata");
            }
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

fn backstore_from_request(
    backstore: &AgentHarborFsFuseBackstore,
    tmpfs_root: Option<&Path>,
) -> Result<BackstoreMode, FuseError> {
    match backstore {
        AgentHarborFsFuseBackstore::InMemory(_) => Ok(BackstoreMode::InMemory),
        AgentHarborFsFuseBackstore::HostFs(opts) => {
            let root = path_from_bytes(&opts.root)
                .map_err(|e| FuseError::runtime(format!("invalid HostFs root: {e}")))?;
            fs::create_dir_all(&root)?;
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

        if let Err(err) = ensure_mountpoint(&mount_point, request.uid, request.gid) {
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
                        unmount_until_gone(&mount_point, &cleanup_status).await;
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
                        unmount_until_gone(&mount_point, &cleanup_status).await;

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
    unmount_until_gone(&mount_point, &cleanup_status).await;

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

    let stdout_file = OpenOptions::new().create(true).append(true).open(&runtime.log_path)?;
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
            // Look up username from uid for initgroups call. We need the username
            // to properly initialize supplementary groups.
            let username = lookup_username(request.uid);
            let username_for_log = username.as_ref().map(|s| s.to_string_lossy().into_owned());

            debug!(
                uid = request.uid,
                gid = request.gid,
                username = ?username_for_log,
                "looked up username for privilege drop"
            );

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
            unsafe {
                let uid = request.uid;
                let gid = request.gid;
                cmd.pre_exec(move || {
                    // PR_SET_KEEPCAPS keeps the permitted-cap set across setuid;
                    // without it, switching uid→non-zero drops every permitted
                    // capability.
                    if libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }

                    // Initialize supplementary groups from the system user database.
                    if let Some(ref name) = username {
                        let result = libc::initgroups(name.as_ptr(), gid as libc::gid_t);
                        if result != 0 {
                            // initgroups failed, fall back to clearing groups
                            if libc::setgroups(0, std::ptr::null()) != 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                        }
                    } else {
                        // No username found, clear supplementary groups
                        if libc::setgroups(0, std::ptr::null()) != 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    // Set GID before UID (setuid drops privilege to change gid)
                    if libc::setgid(gid) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::setuid(uid) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // After a 0 → non-zero setuid, the kernel marks the
                    // process non-dumpable (SUID_DUMP_DISABLE).  Non-dumpable
                    // processes have their ambient set cleared on execve, so
                    // restore dumpable explicitly before the cap-raise.
                    if libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }

                    // Pin a least-privilege capability set containing only
                    // CAP_SYS_ADMIN, then raise it to ambient so it survives
                    // execve.  Linux capability v3: 64 bits split across two
                    // u32 datas; CAP_SYS_ADMIN = 21 fits in the low word.
                    const CAP_SYS_ADMIN: u32 = 21;
                    const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
                    #[repr(C)]
                    struct CapUserHeader {
                        version: u32,
                        pid: i32,
                    }
                    #[repr(C)]
                    struct CapUserData {
                        effective: u32,
                        permitted: u32,
                        inheritable: u32,
                    }
                    let header = CapUserHeader {
                        version: LINUX_CAPABILITY_VERSION_3,
                        pid: 0,
                    };
                    let bit = 1u32 << CAP_SYS_ADMIN;
                    let data = [
                        CapUserData {
                            effective: bit,
                            permitted: bit,
                            inheritable: bit,
                        },
                        CapUserData {
                            effective: 0,
                            permitted: 0,
                            inheritable: 0,
                        },
                    ];
                    if libc::syscall(
                        libc::SYS_capset,
                        &header as *const CapUserHeader,
                        data.as_ptr(),
                    ) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::prctl(
                        libc::PR_CAP_AMBIENT,
                        libc::PR_CAP_AMBIENT_RAISE,
                        CAP_SYS_ADMIN as libc::c_ulong,
                        0,
                        0,
                    ) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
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

/// Look up the username for a given uid from the system password database.
///
/// This is used on Linux to call `initgroups()` when dropping privileges,
/// which requires the username to properly initialize supplementary groups.
///
/// Returns `None` if the user cannot be found or an error occurs during lookup.
#[cfg(target_os = "linux")]
fn lookup_username(uid: u32) -> Option<CString> {
    use std::ffi::CStr;

    // Buffer size for getpwuid_r. 1024 is typically enough for most systems,
    // but we use a larger buffer to be safe. See sysconf(_SC_GETPW_R_SIZE_MAX).
    let mut buf = vec![0u8; 4096];
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();

    // SAFETY: We're calling getpwuid_r with properly sized buffers and checking
    // the return value. The passwd struct and buffer are valid for the duration
    // of the call.
    let ret = unsafe {
        libc::getpwuid_r(
            uid,
            &mut passwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut result,
        )
    };

    if ret != 0 || result.is_null() {
        return None;
    }

    // SAFETY: We've verified result is not null and getpwuid_r succeeded.
    // The pw_name pointer is valid as long as we don't modify buf.
    let name_ptr = unsafe { (*result).pw_name };
    if name_ptr.is_null() {
        return None;
    }

    // SAFETY: pw_name is a valid null-terminated C string from the passwd database.
    let name_cstr = unsafe { CStr::from_ptr(name_ptr) };
    Some(name_cstr.to_owned())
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

fn ensure_mountpoint(path: &Path, uid: u32, gid: u32) -> Result<(), std::io::Error> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        let bytes = path.as_os_str().as_bytes();
        if let Ok(c_path) = CString::new(bytes) {
            unsafe {
                let res = libc::chown(c_path.as_ptr(), uid, gid);
                if res != 0 {
                    let err = std::io::Error::last_os_error();
                    warn!(error = %err, path = %path.display(), "failed to chown mountpoint");
                }
            }
        } else {
            warn!(path = %path.display(), "mountpoint path contains interior null bytes; skipping chown");
        }
    }
    Ok(())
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
                // disappeared unexpectedly. For non-root, non-allow_root mounts, require the
                // host's AgentHarborFS mount to be on the mount point to avoid false readiness.
                if uid == 0 || allow_root {
                    return Ok(());
                }
                if is_agentharborfs_mounted_at(mount_point) {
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
        // that an AgentHarborFS FUSE mount is on the mount point. SECURITY: any other mount there
        // (one the caller made, or one that was there before the host started) is not this host
        // being ready, and accepting it hands that mount to the teardown below.
        if uid != 0 && !allow_root {
            #[cfg(target_os = "linux")]
            if is_agentharborfs_mounted_at(mount_point) {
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

/// Readiness by mount table: the host's own AgentHarborFS mount is on top of
/// `mount_point`. Any other mount there (one the caller made, or one that was
/// there before the host started) is not this host being ready.
#[cfg(target_os = "linux")]
fn is_agentharborfs_mounted_at(mount_point: &Path) -> bool {
    matches!(mount_at_path(mount_point), Ok(MountAtPath::AgentHarborFs))
}

/// What the kernel reports mounted at a path, as far as the supervisor's
/// readiness and teardown are concerned.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
enum MountAtPath {
    /// Nothing is mounted at the path.
    Nothing,
    /// The topmost mount at the path is an AgentHarborFS FUSE mount.
    AgentHarborFs,
    /// The topmost mount at the path is something else.
    Foreign { fstype: String, source: String },
}

/// Classify the topmost mount at `mount_point` from `/proc/self/mountinfo`.
///
/// Mountinfo lists canonical paths, so a path through a symlink, or with
/// `..` in it, never matches and reads as [`MountAtPath::Nothing`].
#[cfg(target_os = "linux")]
fn mount_at_path(mount_point: &Path) -> std::io::Result<MountAtPath> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")?;
    Ok(classify_mount_at(
        &mountinfo,
        &escape_mountinfo_path(mount_point),
    ))
}

/// Linux mountinfo escapes whitespace and backslashes with octal sequences;
/// compare in that representation so a path containing spaces cannot be
/// mistaken for an ordinary directory and released while still mounted.
#[cfg(target_os = "linux")]
fn escape_mountinfo_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\134")
        .replace(' ', "\\040")
        .replace('\t', "\\011")
        .replace('\n', "\\012")
}

/// The mountinfo half of [`mount_at_path`], separated for unit tests.
///
/// Each line is `id parent major:minor root mount_point options [optional
/// fields] - fstype source super_options`
/// (<https://www.kernel.org/doc/Documentation/filesystems/proc.txt> §3.5).
/// Several mounts can be stacked on one path; the topmost is the one that no
/// other mount at the same path names as its parent, and it is the one a
/// lookup of the path (and an unmount of it) reaches.
#[cfg(target_os = "linux")]
fn classify_mount_at(mountinfo: &str, escaped_mount_point: &str) -> MountAtPath {
    struct Entry<'a> {
        id: &'a str,
        parent: &'a str,
        fstype: &'a str,
        source: &'a str,
    }

    let mut entries = Vec::new();
    for line in mountinfo.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let mut fields = left.split(' ');
        let (Some(id), Some(parent), Some(mount_path)) =
            (fields.next(), fields.next(), fields.nth(2))
        else {
            continue;
        };
        if mount_path != escaped_mount_point {
            continue;
        }
        let mut tail = right.split(' ');
        let fstype = tail.next().unwrap_or("");
        let source = tail.next().unwrap_or("");
        entries.push(Entry {
            id,
            parent,
            fstype,
            source,
        });
    }

    let topmost = entries
        .iter()
        .rev()
        .find(|entry| !entries.iter().any(|other| other.parent == entry.id));
    match topmost.or(entries.last()) {
        None => MountAtPath::Nothing,
        Some(entry) if is_agentharborfs_fuse(entry.fstype, entry.source) => {
            MountAtPath::AgentHarborFs
        }
        Some(entry) => MountAtPath::Foreign {
            fstype: entry.fstype.to_string(),
            source: entry.source.to_string(),
        },
    }
}

/// Whether a mountinfo `fstype`/`source` pair is an AgentHarborFS FUSE mount:
/// the hosts mount with `fsname=agentharborfs,subtype=agentharborfs`, which
/// the kernel reports as `fuse.agentharborfs` from `agentharborfs` (a bare
/// `fuse` when no subtype was applied).
#[cfg(target_os = "linux")]
fn is_agentharborfs_fuse(fstype: &str, source: &str) -> bool {
    fstype.starts_with("fuse") && (fstype == "fuse.agentharborfs" || source == "agentharborfs")
}

/// What [`unmount_agentharborfs_nofollow`] found to do.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NofollowUnmount {
    /// The AgentHarborFS mount at the path was unmounted.
    Unmounted,
    /// Nothing was mounted at the path.
    NothingMounted,
}

/// Unmount the AgentHarborFS FUSE mount at `mount_point`, and nothing else.
///
/// SECURITY: a FUSE mount point is the requesting identity's directory (the
/// daemon chowns it to them), so they can put another mount there, or replace
/// the mount point or an ancestor they own with a symlink, at any moment.
/// `umount(8)` and a bare `umount2(2)` resolve such a symlink, so the root
/// daemon would unmount whatever mount it names. This unmount therefore:
///
/// * acts only when the topmost mount at the path is AgentHarborFS (a
///   foreign mount is refused, an empty path is a no-op);
/// * opens the parent directory once and checks, through
///   `/proc/self/fd/<fd>`, that it is the directory the path names, so a
///   symlinked ancestor cannot redirect the unmount;
/// * unmounts `/proc/self/fd/<fd>/<name>` with `UMOUNT_NOFOLLOW`, so the
///   entry itself is never followed, and anything swapped into that
///   directory after the check is the caller's own mount at worst.
///
/// <https://man7.org/linux/man-pages/man2/umount2.2.html>
#[cfg(target_os = "linux")]
fn unmount_agentharborfs_nofollow(
    mount_point: &Path,
    detach: bool,
) -> std::io::Result<NofollowUnmount> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    match mount_at_path(mount_point)? {
        MountAtPath::Nothing => return Ok(NofollowUnmount::NothingMounted),
        MountAtPath::Foreign { fstype, source } => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to unmount {}: the mount there is {fstype} from {source}, \
                     not AgentHarborFS",
                    mount_point.display()
                ),
            ));
        }
        MountAtPath::AgentHarborFs => {}
    }

    let (Some(parent), Some(name)) = (mount_point.parent(), mount_point.file_name()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} names no directory entry", mount_point.display()),
        ));
    };
    let parent_dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(parent)?;
    let anchor = PathBuf::from(format!("/proc/self/fd/{}", parent_dir.as_raw_fd()));
    let opened = fs::read_link(&anchor)?;
    if opened != parent {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing to unmount {}: its parent directory now resolves to {}",
                mount_point.display(),
                opened.display()
            ),
        ));
    }

    let target = CString::new(anchor.join(name).as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "mount point contains an interior NUL byte",
        )
    })?;
    let flags = libc::UMOUNT_NOFOLLOW | if detach { libc::MNT_DETACH } else { 0 };
    // SAFETY: `target` is a NUL-terminated path that outlives the call, and
    // `parent_dir` keeps the descriptor it names open until after it.
    let unmounted = unsafe { libc::umount2(target.as_ptr(), flags) };
    drop(parent_dir);
    if unmounted == 0 {
        return Ok(NofollowUnmount::Unmounted);
    }
    let error = std::io::Error::last_os_error();
    // EINVAL: the entry is no longer a mount point. The caller unmounted it,
    // or swapped in a symlink, after the check; either way nothing of ours
    // is left there once the mount table agrees.
    if error.raw_os_error() == Some(libc::EINVAL)
        && matches!(mount_at_path(mount_point), Ok(MountAtPath::Nothing))
    {
        return Ok(NofollowUnmount::NothingMounted);
    }
    Err(error)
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
    // - Linux, root daemon: unmount the host's AgentHarborFS mount itself,
    //   never through a symlink (`unmount_agentharborfs_nofollow`)
    // - Linux, unprivileged daemon: fusermount -u, then umount as fallback,
    //   which can do no more than the daemon's own user could
    // - macOS, root daemon: unmount the host's own AgentHarborFS mount through
    //   the parent directory's descriptor, never through a symlink
    //   (`macos_teardown`)
    // - macOS, unprivileged daemon: umount, then diskutil unmount (fusermount
    //   doesn't exist on macOS), which can do no more than the daemon's user
    #[cfg(target_os = "linux")]
    {
        // SECURITY: `path` is the caller's mount point. Only the host's own
        // AgentHarborFS mount is unmounted there: a successful procfs read
        // that finds nothing is authoritative (ordinary directories used by
        // tests, hosts that already auto-unmounted themselves), and a foreign
        // mount on top is refused, never handed to `umount` as root.
        match mount_at_path(path) {
            Ok(MountAtPath::Nothing) => return Ok(()),
            Ok(MountAtPath::Foreign { fstype, source }) => {
                return Err(FuseError::runtime(format!(
                    "refusing to unmount {}: the mount there is {fstype} from {source}, \
                     not AgentHarborFS",
                    path.display()
                )));
            }
            Ok(MountAtPath::AgentHarborFs) => {}
            Err(error) => {
                return Err(FuseError::runtime(format!(
                    "cannot tell what is mounted at {}: {error}",
                    path.display()
                )));
            }
        }

        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return unmount_agentharborfs_nofollow(path, false).map(|_| ()).map_err(|error| {
                FuseError::runtime(format!(
                    "failed to unmount AgentHarborFS at {}: {error}",
                    path.display()
                ))
            });
        }

        let strategies: &[(&str, &[&str])] = &[("fusermount", &["-u"]), ("umount", &[])];
        let result = run_unmount_strategies(path, strategies).await;
        if result.is_err() && matches!(mount_at_path(path), Ok(MountAtPath::Nothing)) {
            // The host may have auto-unmounted between the first procfs probe
            // and the command failures.
            return Ok(());
        }
        result
    }

    #[cfg(target_os = "macos")]
    {
        // SECURITY: as on Linux, `path` is the caller's mount point. A root
        // `umount`/`diskutil unmount` would resolve any symbolic link the
        // caller planted along it and unmount the mount it names, so a root
        // daemon unmounts only the AgentHarborFS mount on the last component
        // of the directory it opened once, never through a symlink.
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return macos_teardown::unmount_agentharborfs_anchored(path)
                .await
                .map_err(FuseError::runtime);
        }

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
    // SECURITY: the orphan's mount point belongs to whoever mounted it, who
    // can swap it for a symlink between the sweep's checks and the unmount.
    // A root daemon therefore detaches it only while it is still an
    // AgentHarborFS mount and never through a symlink; `umount -l` as root
    // would resolve the symlink and detach whatever mount it names.
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        if let Err(error) = unmount_agentharborfs_nofollow(mount_point, true) {
            warn!(
                mount_point = %mount_point.display(),
                %error,
                "could not unmount orphaned AgentHarborFS FUSE mount; leaving the mount-point directory in place"
            );
            return;
        }
    } else {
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
    let status_path = runtime_root.join("status.json");
    let Ok(meta) = std::fs::metadata(&status_path) else {
        return;
    };
    // Min-age guard: do not touch a status a concurrent/just-started instance
    // may be mid-write on.
    if let Ok(modified) = meta.modified() {
        if let Ok(age) = std::time::SystemTime::now().duration_since(modified) {
            if age < STALE_RUNTIME_MIN_AGE {
                return;
            }
        }
    }
    let Ok(raw) = std::fs::read_to_string(&status_path) else {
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
        let _ = std::fs::write(&status_path, serialized);
    }
    // Drop the stale pid file so nothing reads a dead pid as live.
    let pid_path = runtime_root.join("agentharborfs-fuse-host.pid");
    let _ = std::fs::remove_file(pid_path);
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
        let status = manager.mount(req.clone()).await.expect("mount works");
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
        let mount_result = manager.mount(sample_request(&mount_point)).await;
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
        let result = manager.mount(sample_request(&mount_root.path().join("mnt"))).await;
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

    /// Mount a fresh tmpfs at `path` (root only): a mount the supervisor did
    /// not make, standing in for anything a caller can have on its mount point.
    #[cfg(target_os = "linux")]
    fn mount_test_tmpfs(path: &Path) -> std::io::Result<()> {
        let target = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: every pointer is a NUL-terminated string that outlives the
        // call; tmpfs takes no data argument.
        let mounted = unsafe {
            libc::mount(
                c"none".as_ptr(),
                target.as_ptr(),
                c"tmpfs".as_ptr(),
                0,
                std::ptr::null(),
            )
        };
        if mounted == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// Mount an AgentHarborFS FUSE mount at `path` whose connection is
    /// already aborted (root only). The kernel lists it exactly like a host's
    /// mount (`fuse.agentharborfs` from `agentharborfs`), and every access to
    /// it fails at once with ENOTCONN instead of waiting for a server.
    #[cfg(target_os = "linux")]
    fn mount_dead_agentharborfs(path: &Path) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        let device = OpenOptions::new().read(true).write(true).open("/dev/fuse")?;
        let target = CString::new(path.as_os_str().as_bytes())?;
        let options = CString::new(format!(
            "fd={},rootmode=40000,user_id=0,group_id=0",
            device.as_raw_fd()
        ))?;
        // SAFETY: every pointer is a NUL-terminated string that outlives the
        // call, and `device` keeps the descriptor named in `options` open.
        let mounted = unsafe {
            libc::mount(
                c"agentharborfs".as_ptr(),
                target.as_ptr(),
                c"fuse.agentharborfs".as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV,
                options.as_ptr().cast(),
            )
        };
        let result = if mounted == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        };
        // Closing the only descriptor aborts the connection.
        drop(device);
        result
    }

    /// Whether `/proc/self/mountinfo` lists a mount at exactly `path` (a test
    /// path without whitespace, so it needs no mountinfo escaping).
    #[cfg(target_os = "linux")]
    fn listed_as_mount_point(path: &Path) -> bool {
        let wanted = path.to_string_lossy().into_owned();
        fs::read_to_string("/proc/self/mountinfo")
            .expect("read /proc/self/mountinfo")
            .lines()
            .any(|line| line.split(' ').nth(4) == Some(wanted.as_str()))
    }

    /// Detach every mount a test left at `path`.
    #[cfg(target_os = "linux")]
    fn detach_all_at(path: &Path) {
        let target = CString::new(path.as_os_str().as_bytes()).expect("mount point path");
        for _ in 0..8 {
            if !listed_as_mount_point(path) {
                return;
            }
            // SAFETY: `target` is a NUL-terminated path.
            unsafe { libc::umount2(target.as_ptr(), libc::MNT_DETACH) };
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn classify_mount_at_reports_the_topmost_mount() {
        let mountinfo = "\
22 1 0:21 / /tmp rw,nosuid shared:5 - tmpfs tmpfs rw
40 22 0:50 / /tmp/mnt rw - tmpfs none rw
41 40 0:51 / /tmp/mnt rw,nosuid,nodev - fuse.agentharborfs agentharborfs rw,user_id=1000,group_id=1000
50 22 0:52 / /tmp/other\\040dir rw - fuse agentharborfs rw,user_id=0,group_id=0
60 22 0:53 / /tmp/stacked rw - fuse.agentharborfs agentharborfs rw,user_id=0,group_id=0
61 60 0:54 / /tmp/stacked rw - fuse.sshfs host:/srv rw,user_id=1000,group_id=1000
";
        assert_eq!(
            classify_mount_at(mountinfo, "/tmp/mnt"),
            MountAtPath::AgentHarborFs,
            "the AgentHarborFS mount stacked on a tmpfs is the one on top"
        );
        assert_eq!(
            classify_mount_at(
                mountinfo,
                &escape_mountinfo_path(Path::new("/tmp/other dir"))
            ),
            MountAtPath::AgentHarborFs
        );
        assert_eq!(
            classify_mount_at(mountinfo, "/tmp/stacked"),
            MountAtPath::Foreign {
                fstype: "fuse.sshfs".to_string(),
                source: "host:/srv".to_string(),
            },
            "a foreign mount stacked over AgentHarborFS is what a lookup reaches"
        );
        assert_eq!(
            classify_mount_at(mountinfo, "/tmp"),
            MountAtPath::Foreign {
                fstype: "tmpfs".to_string(),
                source: "tmpfs".to_string(),
            }
        );
        assert_eq!(
            classify_mount_at(mountinfo, "/tmp/none"),
            MountAtPath::Nothing
        );
    }

    /// SECURITY regression (tm-ah-sandbox unconfirmed lead "FUSE teardown and
    /// readiness timeouts"): the supervisor's teardown runs as root on the
    /// caller's mount point. It must unmount the host's AgentHarborFS mount
    /// there and nothing else: not a mount the caller (or anyone) has at that
    /// path, and not the mount a symlink at that path names. Needs root.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn teardown_unmounts_only_agentharborfs_at_the_mount_point() {
        let _guard = TEST_GUARD.lock().await;
        let log_path = unique_test_log("teardown-unmounts-only-agentharborfs");
        if !crate::root_only_tests::running_as_root(
            "teardown_unmounts_only_agentharborfs_at_the_mount_point",
        ) {
            fs::write(&log_path, "skipped: mounting needs root\n").expect("write skip log");
            return;
        }
        let temp = tempdir().expect("tempdir");
        let base = temp.path().canonicalize().expect("canonical tempdir");
        let foreign = base.join("foreign");
        let link = base.join("link");
        let own = base.join("own");
        fs::create_dir(&foreign).expect("create foreign mount point");
        fs::create_dir(&own).expect("create own mount point");
        if let Err(error) = mount_test_tmpfs(&foreign) {
            fs::write(
                &log_path,
                format!("skipped: cannot mount a tmpfs: {error}\n"),
            )
            .expect("write skip log");
            return;
        }
        std::os::unix::fs::symlink(&foreign, &link).expect("plant mount point symlink");
        let own_mounted = mount_dead_agentharborfs(&own);

        let foreign_result = try_unmount(&foreign).await;
        let foreign_survived = listed_as_mount_point(&foreign);
        let link_result = try_unmount(&link).await;
        let foreign_survived_link = listed_as_mount_point(&foreign);
        let own_result = try_unmount(&own).await;
        let own_gone = !listed_as_mount_point(&own);

        detach_all_at(&foreign);
        detach_all_at(&own);
        fs::write(
            &log_path,
            format!(
                "foreign_result={foreign_result:?}\nforeign_survived={foreign_survived}\n\
                 link_result={link_result:?}\nforeign_survived_link={foreign_survived_link}\n\
                 own_mounted={own_mounted:?}\nown_result={own_result:?}\nown_gone={own_gone}\n"
            ),
        )
        .expect("write test log");
        let context = format!(
            "log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert!(
            foreign_survived,
            "teardown unmounted a foreign mount at the mount point; {context}"
        );
        assert!(
            foreign_survived_link,
            "teardown unmounted the mount a symlinked mount point names; {context}"
        );
        assert!(
            own_mounted.is_ok(),
            "could not stage an AgentHarborFS mount; {context}"
        );
        assert!(
            own_result.is_ok() && own_gone,
            "teardown left the host's own AgentHarborFS mount behind; {context}"
        );
    }

    /// SECURITY regression (same lead): readiness by mount table, used for an
    /// unprivileged host without `allow_root`, must not take whatever is
    /// mounted at the mount point for the host's mount. Needs root.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn readiness_accepts_only_an_agentharborfs_mount() {
        let _guard = TEST_GUARD.lock().await;
        let log_path = unique_test_log("readiness-accepts-only-an-agentharborfs-mount");
        if !crate::root_only_tests::running_as_root("readiness_accepts_only_an_agentharborfs_mount")
        {
            fs::write(&log_path, "skipped: mounting needs root\n").expect("write skip log");
            return;
        }
        let temp = tempdir().expect("tempdir");
        let base = temp.path().canonicalize().expect("canonical tempdir");
        let foreign = base.join("foreign");
        let own = base.join("own");
        fs::create_dir(&foreign).expect("create foreign mount point");
        fs::create_dir(&own).expect("create own mount point");
        if let Err(error) = mount_test_tmpfs(&foreign) {
            fs::write(
                &log_path,
                format!("skipped: cannot mount a tmpfs: {error}\n"),
            )
            .expect("write skip log");
            return;
        }
        let own_mounted = mount_dead_agentharborfs(&own);
        let shutdown = CancellationToken::new();
        let unprivileged_uid = 65_534;

        let foreign_ready = wait_for_control(
            &foreign,
            &foreign.join(".agentharborfs").join("control"),
            unprivileged_uid,
            false,
            false,
            Duration::from_millis(600),
            &shutdown,
        )
        .await;
        let own_ready = wait_for_control(
            &own,
            &own.join(".agentharborfs").join("control"),
            unprivileged_uid,
            false,
            false,
            Duration::from_secs(5),
            &shutdown,
        )
        .await;

        detach_all_at(&foreign);
        detach_all_at(&own);
        fs::write(
            &log_path,
            format!(
                "foreign_ready={foreign_ready:?}\nown_mounted={own_mounted:?}\n\
                 own_ready={own_ready:?}\n"
            ),
        )
        .expect("write test log");
        let context = format!(
            "log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert!(
            matches!(foreign_ready, Err(FuseError::ReadyTimeout(_))),
            "a foreign mount at the mount point was taken for a ready host; {context}"
        );
        assert!(
            own_mounted.is_ok(),
            "could not stage an AgentHarborFS mount; {context}"
        );
        assert!(
            own_ready.is_ok(),
            "an AgentHarborFS mount at the mount point was not taken for a ready host; {context}"
        );
    }

    /// SECURITY regression (same lead, the start-up sweep of orphaned
    /// mounts): the reaper lazily detaches dead AgentHarborFS mounts as root.
    /// A symlink swapped in at such a mount point must not make it detach the
    /// mount the symlink names, while a dead AgentHarborFS mount is still
    /// detached and its directory removed. Needs root.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn orphan_reaper_never_detaches_through_a_symlink() {
        let _guard = TEST_GUARD.lock().await;
        let log_path = unique_test_log("orphan-reaper-never-detaches-through-a-symlink");
        if !crate::root_only_tests::running_as_root(
            "orphan_reaper_never_detaches_through_a_symlink",
        ) {
            fs::write(&log_path, "skipped: mounting needs root\n").expect("write skip log");
            return;
        }
        let temp = tempdir().expect("tempdir");
        let base = temp.path().canonicalize().expect("canonical tempdir");
        let victim = base.join("victim");
        let link = base.join(format!("{AGENTHARBORFS_MOUNT_PREFIX}swapped"));
        let orphan = base.join(format!("{AGENTHARBORFS_MOUNT_PREFIX}orphan"));
        fs::create_dir(&victim).expect("create victim mount point");
        fs::create_dir(&orphan).expect("create orphan mount point");
        if let Err(error) = mount_test_tmpfs(&victim) {
            fs::write(
                &log_path,
                format!("skipped: cannot mount a tmpfs: {error}\n"),
            )
            .expect("write skip log");
            return;
        }
        std::os::unix::fs::symlink(&victim, &link).expect("plant orphan symlink");
        let orphan_mounted = mount_dead_agentharborfs(&orphan);

        lazy_unmount_and_remove(&link).await;
        let victim_survived = listed_as_mount_point(&victim);
        lazy_unmount_and_remove(&orphan).await;
        let orphan_gone = !listed_as_mount_point(&orphan) && !orphan.exists();

        detach_all_at(&victim);
        detach_all_at(&orphan);
        fs::write(
            &log_path,
            format!(
                "victim_survived={victim_survived}\norphan_mounted={orphan_mounted:?}\n\
                 orphan_gone={orphan_gone}\n"
            ),
        )
        .expect("write test log");
        let context = format!(
            "log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert!(
            victim_survived,
            "the orphan reaper detached the mount a symlink names; {context}"
        );
        assert!(
            orphan_mounted.is_ok(),
            "could not stage an orphaned mount; {context}"
        );
        assert!(
            orphan_gone,
            "the orphan reaper left a dead AgentHarborFS mount behind; {context}"
        );
    }
}
