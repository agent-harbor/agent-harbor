// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client library for communicating with the AH filesystem snapshots daemon.

use crate::types::{Request, Response};
use ssz::{Decode, Encode};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use crate::types::{
    AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsFuseState,
    AgentHarborFsFuseStatusData, AgentHarborFsHostFsBackstore, AgentHarborFsInterposeMountHints,
    AgentHarborFsInterposeMountRequest, AgentHarborFsInterposeStatusData,
    AgentHarborFsMaterializationMode, AgentHarborFsRamDiskBackstore, DecisionTokenRegistration,
    ElevatedResult, MacosLaunchRequest, MacosLaunchResult, RunElevatedRequest,
};
use tracing::{debug, warn};

/// Renders an error with its whole cause chain (`{:#}`) for the `error` field,
/// as `specs/Logging-Guidelines.md` requires: plain `Display` on a wrapped
/// error drops every cause beneath the outermost layer.
struct ErrorChain<'a, E: ?Sized>(&'a E);

impl<E: std::fmt::Display + ?Sized> std::fmt::Display for ErrorChain<'_, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

// Re-export workspace path utilities from the centralized location
pub use ah_domain_types::workspace::{
    DaemonPaths, detect_workspace_root, get_worktree_suffix, is_dev_mode, path_hash,
    workspace_identifier,
};

/// How a [`DaemonError::ConnectionError`] renders. Provider errors carry the
/// daemon error only as text, so this prefix is how a caller tells "no daemon
/// to talk to" (where starting or enabling one is the remedy) from a daemon
/// that answered and refused (where it is not).
pub const CONNECTION_ERROR_PREFIX: &str = "Failed to connect to daemon:";

/// Historical fixed socket path. Nothing resolves to it any more: socket
/// discovery goes through [`get_default_socket_path`]. Kept only so external
/// code that named the constant still compiles.
pub const DEFAULT_SOCKET_PATH: &str = "/tmp/agent-harbor/ah-fs-snapshots-daemon";

/// Get the platform-specific default socket path for the daemon.
///
/// This is a convenience function that delegates to `DaemonPaths::default().socket_path()`.
///
/// In production mode, returns a well-known system path shared across all workspaces.
/// In dev mode (`AH_DEV_MODE=1`), returns a worktree-isolated path to prevent conflicts.
///
/// The path can be overridden via the `AH_FS_SNAPSHOTS_DAEMON_SOCKET` environment variable.
pub fn get_default_socket_path() -> String {
    ah_domain_types::get_default_socket_path().to_string_lossy().to_string()
}

#[cfg(target_os = "linux")]
fn legacy_linux_socket_path_in(runtime_dir: &Path, worktree_suffix: Option<&str>) -> PathBuf {
    let base = match worktree_suffix {
        Some(suffix) => runtime_dir.join("agentfsd").join(suffix),
        None => runtime_dir.join("agentfsd"),
    };
    base.join("ah-fs-snapshots-daemon")
}

#[cfg(target_os = "linux")]
fn legacy_linux_socket_path() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));
    let suffix = get_worktree_suffix();
    legacy_linux_socket_path_in(&runtime_dir, suffix.as_deref())
}

#[cfg(not(target_os = "linux"))]
fn legacy_linux_socket_path() -> Option<PathBuf> {
    None
}

fn validate_trusted_unix_socket(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};

    let expected_uid = unsafe { libc::getuid() };
    let owner_is_trusted = |uid| uid == expected_uid || uid == 0;
    let socket = std::fs::symlink_metadata(path)
        .map_err(|error| format!("daemon socket {path:?} cannot be inspected: {error}"))?;
    if !socket.file_type().is_socket() {
        return Err(format!(
            "daemon socket {path:?} is not a directly referenced Unix socket"
        ));
    }
    if !owner_is_trusted(socket.uid()) {
        return Err(format!(
            "daemon socket {path:?} is owned by untrusted uid {}",
            socket.uid()
        ));
    }
    if socket.permissions().mode() & 0o002 != 0 {
        return Err(format!("daemon socket {path:?} is writable by other users"));
    }

    // The pathname check is meaningful only when another local user cannot
    // replace the socket after discovery. The daemon intentionally chowns its
    // socket to the served user, while installed daemons may retain root
    // ownership, so both owners are accepted under a non-writable directory.
    let parent_path = path
        .parent()
        .ok_or_else(|| format!("daemon socket {path:?} has no parent directory"))?;
    let parent = std::fs::symlink_metadata(parent_path).map_err(|error| {
        format!("daemon socket directory {parent_path:?} cannot be inspected: {error}")
    })?;
    if !parent.is_dir() {
        return Err(format!(
            "daemon socket directory {parent_path:?} is not a directly referenced directory"
        ));
    }
    if !owner_is_trusted(parent.uid()) {
        return Err(format!(
            "daemon socket directory {parent_path:?} is owned by untrusted uid {}",
            parent.uid()
        ));
    }
    if parent.permissions().mode() & 0o022 != 0 {
        return Err(format!(
            "daemon socket directory {parent_path:?} is replaceable by another local identity"
        ));
    }
    Ok(())
}

fn path_entry_may_exist(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

fn resolve_default_socket_path(current: PathBuf, legacy: Option<PathBuf>) -> PathBuf {
    // A stale or untrusted entry at the current exact path is an error, not
    // authority to silently connect to a different daemon. Only genuine
    // absence enables the one bounded compatibility path.
    if path_entry_may_exist(&current) {
        return current;
    }

    legacy.filter(|path| path_entry_may_exist(path)).unwrap_or(current)
}

/// Get the platform-specific default mount point for AgentHarborFS FUSE.
///
/// This is a convenience function that delegates to `DaemonPaths::default().mount_point()`.
///
/// In production mode, returns a well-known system path shared across all workspaces.
/// In dev mode (`AH_DEV_MODE=1`), returns a worktree-isolated path to prevent conflicts.
///
/// The path can be overridden via the `AGENTHARBORFS_FUSE_MOUNT_POINT` environment variable.
pub fn get_default_mount_point() -> String {
    ah_domain_types::get_default_mount_point().to_string_lossy().to_string()
}

/// Get the platform-specific default FUSE runtime directory.
///
/// This is a convenience function that delegates to `DaemonPaths::default().fuse_runtime_dir()`.
///
/// The FUSE runtime directory stores daemon state files (config, logs, pid, status)
/// and must be separate from the FUSE mount point to avoid being shadowed.
///
/// In production mode, returns a well-known system path shared across all workspaces.
/// In dev mode (`AH_DEV_MODE=1`), returns a worktree-isolated path to prevent conflicts.
///
/// The path can be overridden via the `AGENTHARBORFS_FUSE_RUNTIME_DIR` environment variable.
pub fn get_default_fuse_runtime_dir() -> String {
    ah_domain_types::get_default_fuse_runtime_dir().to_string_lossy().to_string()
}

/// Get the platform-specific default log directory for daemon logs.
///
/// This is a convenience function that delegates to `DaemonPaths::default().log_dir()`.
///
/// In production mode, returns a well-known system path shared across all workspaces.
/// In dev mode (`AH_DEV_MODE=1`), returns a worktree-isolated path to prevent conflicts.
///
/// The path can be overridden via the `AH_FS_SNAPSHOTS_LOG_DIR` environment variable.
pub fn get_default_log_dir() -> String {
    ah_domain_types::get_default_log_dir().to_string_lossy().to_string()
}

/// Client for communicating with the filesystem snapshots daemon.
#[derive(Clone, Debug)]
pub struct DaemonClient {
    socket_path: String,
    io_timeout: Duration,
    /// Set only by [`Self::for_fake_daemon`]: the daemon is a unit test's
    /// in-process double, so dataset names outside the test pool are fine.
    fake_daemon: bool,
}

const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(120);

impl DaemonClient {
    /// Environment variable that overrides the default socket-path
    /// resolution.  Set by the bench framework / explicit test harnesses to
    /// point at the running daemon's socket when the caller's worktree-hash
    /// doesn't match the daemon's registered worktree.
    pub const SOCKET_ENV_VAR: &'static str = "AH_FS_SNAPSHOTS_DAEMON_SOCKET";

    /// Create a new daemon client with the default socket path.
    ///
    /// Resolution order:
    /// 1. ``AH_FS_SNAPSHOTS_DAEMON_SOCKET`` env var, if set and non-empty.
    /// 2. ``get_default_socket_path()``: in dev mode the worktree-isolated
    ///    socket; in production on Linux the machine-wide
    ///    ``/run/agentharborfsd/ah-fs-snapshots-daemon`` whenever a system service
    ///    has installed anything there, else the per-user socket.
    /// 3. On Linux, the exact pre-AgentHarborFS-rename path for the same
    ///    worktree, but only while nothing exists at the path from step 2.
    pub fn new() -> Self {
        let socket_path = std::env::var(Self::SOCKET_ENV_VAR)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                let current = PathBuf::from(get_default_socket_path());
                #[cfg(target_os = "linux")]
                let legacy = Some(legacy_linux_socket_path());
                #[cfg(not(target_os = "linux"))]
                let legacy = legacy_linux_socket_path();
                resolve_default_socket_path(current, legacy).to_string_lossy().to_string()
            });
        Self {
            socket_path,
            io_timeout: DEFAULT_IO_TIMEOUT,
            fake_daemon: false,
        }
    }

    /// The socket this client connects to.
    pub fn socket_path(&self) -> &str {
        &self.socket_path
    }

    /// Create a new daemon client with a custom socket path.
    pub fn with_socket_path<P: AsRef<Path>>(socket_path: P) -> Self {
        Self {
            socket_path: socket_path.as_ref().to_string_lossy().to_string(),
            io_timeout: DEFAULT_IO_TIMEOUT,
            fake_daemon: false,
        }
    }

    /// A client of a unit test's **in-process fake daemon** at `socket_path`.
    ///
    /// Under the test harness a ZFS mutation is refused unless it names a
    /// dataset of the ZFS test pool (`ah_domain_types::test_harness`). A fake
    /// daemon touches no dataset, so its tests may use any names; the
    /// machine-wide socket is still refused. Never use this outside tests.
    pub fn for_fake_daemon<P: AsRef<Path>>(socket_path: P) -> Self {
        Self {
            fake_daemon: true,
            ..Self::with_socket_path(socket_path)
        }
    }

    /// Override the read/write timeout used for daemon requests.
    ///
    /// The default remains 120 seconds for normal daemon operations. Test
    /// harness cleanup uses a shorter timeout so an unresponsive control
    /// socket cannot postpone process-group teardown for several minutes.
    pub fn with_io_timeout(mut self, timeout: Duration) -> Self {
        self.io_timeout = timeout;
        self
    }

    /// Check if the daemon socket exists.
    pub fn socket_exists(&self) -> bool {
        validate_trusted_unix_socket(Path::new(&self.socket_path)).is_ok()
    }

    /// Send a request to the daemon and wait for a response.
    pub fn send_request(&self, request: Request) -> Result<Response, DaemonError> {
        self.send_request_with_fds(request, &[])
    }

    /// Send a request to the daemon, optionally attaching file descriptors via SCM_RIGHTS.
    ///
    /// Every privileged filesystem operation a session performs crosses this
    /// function, so it is where the *client-observed* cost of that operation is
    /// timed and reported at `debug` (`duration_ms`). It includes the socket
    /// round trip, which the daemon's own duration for the same request does
    /// not; the difference between the two is the transport overhead.
    ///
    /// The timing only wraps the call: the returned value, its error variant,
    /// and the ordering of everything inside are unchanged, and a failed
    /// request is reported with its duration too — a slow failure is the most
    /// interesting kind.
    pub fn send_request_with_fds(
        &self,
        request: Request,
        fds: &[std::os::unix::io::RawFd],
    ) -> Result<Response, DaemonError> {
        // Captured before the payload moves into the transport, and payload-free
        // so no dataset name or launch argument is disclosed by this line.
        let kind = request.kind();
        // A test must never reach a real dataset: refuse a ZFS mutation of a
        // dataset outside the test pool, or through the machine-wide daemon,
        // before connecting (`specs/FS-Snapshots/FS-Snapshots-Overview.md`
        // § "Tests never reach a real dataset").
        if let Some(targets) = request.zfs_mutation_targets() {
            let targets: Vec<&str> = targets.iter().map(String::as_str).collect();
            ah_domain_types::test_harness::check_zfs_mutation_under_test(
                kind,
                if self.fake_daemon { &[] } else { &targets },
                Some(Path::new(&self.socket_path)),
            )
            .map_err(DaemonError::RefusedUnderTest)?;
        }
        let started = std::time::Instant::now();
        let result = self.send_request_with_fds_inner(request, fds);
        let duration_ms = started.elapsed().as_millis() as u64;
        match &result {
            Ok(response) => debug!(
                component = "ah-fs-snapshots-daemon",
                operation = "daemon_request",
                request = kind,
                duration_ms,
                outcome = if matches!(response, Response::Error(_)) {
                    "daemon_error"
                } else {
                    "ok"
                },
                "Daemon request round trip completed"
            ),
            Err(error) => debug!(
                component = "ah-fs-snapshots-daemon",
                operation = "daemon_request",
                request = kind,
                duration_ms,
                outcome = "transport_error",
                error = %ErrorChain(error),
                "Daemon request round trip failed"
            ),
        }
        result
    }

    fn send_request_with_fds_inner(
        &self,
        request: Request,
        fds: &[std::os::unix::io::RawFd],
    ) -> Result<Response, DaemonError> {
        use nix::sys::socket::{ControlMessage, MsgFlags, sendmsg};
        use std::io::IoSlice;
        use std::os::unix::io::AsRawFd;

        validate_trusted_unix_socket(Path::new(&self.socket_path))
            .map_err(DaemonError::ConnectionError)?;
        let stream = UnixStream::connect(&self.socket_path).map_err(|e| {
            DaemonError::ConnectionError(format!(
                "Failed to connect to daemon socket {}: {}",
                self.socket_path, e
            ))
        })?;
        let mut stream = stream;

        // Set timeouts to avoid hanging indefinitely on unresponsive daemons
        let timeout = Some(self.io_timeout);
        stream.set_read_timeout(timeout).map_err(|e| {
            DaemonError::ConnectionError(format!("Failed to set read timeout: {}", e))
        })?;
        stream.set_write_timeout(timeout).map_err(|e| {
            DaemonError::ConnectionError(format!("Failed to set write timeout: {}", e))
        })?;

        // Encode request as SSZ bytes with 4-byte length prefix (binary, no hex).
        let request_bytes = request.as_ssz_bytes();
        let len_bytes = (request_bytes.len() as u32).to_be_bytes();

        // Send request: [4-byte length][SSZ bytes]
        if fds.is_empty() {
            stream.write_all(&len_bytes).map_err(|e| {
                DaemonError::CommunicationError(format!("Failed to send request length: {}", e))
            })?;
            stream.write_all(&request_bytes).map_err(|e| {
                DaemonError::CommunicationError(format!("Failed to send request body: {}", e))
            })?;
        } else {
            let mut wire = Vec::with_capacity(4 + request_bytes.len());
            wire.extend_from_slice(&len_bytes);
            wire.extend_from_slice(&request_bytes);
            let iov = [IoSlice::new(&wire)];
            let cmsg = ControlMessage::ScmRights(fds);
            sendmsg::<()>(stream.as_raw_fd(), &iov, &[cmsg], MsgFlags::empty(), None).map_err(
                |e| DaemonError::CommunicationError(format!("Failed to send request: {}", e)),
            )?;
        }

        // Read response: [4-byte length][SSZ bytes]
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).map_err(|e| {
            DaemonError::CommunicationError(format!("Failed to read response length: {}", e))
        })?;
        let response_len = u32::from_be_bytes(len_buf) as usize;

        let mut response_bytes = vec![0u8; response_len];
        stream.read_exact(&mut response_bytes).map_err(|e| {
            DaemonError::CommunicationError(format!("Failed to read response body: {}", e))
        })?;

        let response = Response::from_ssz_bytes(&response_bytes).map_err(|e| {
            DaemonError::ProtocolError(format!("Failed to decode SSZ response: {:?}", e))
        })?;

        Ok(response)
    }

    /// Ping the daemon to check if it's alive and responsive.
    pub fn ping(&self) -> Result<(), DaemonError> {
        let response = self.send_request(Request::ping())?;

        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to ping".to_string(),
            )),
        }
    }

    /// List all snapshots for a ZFS dataset.
    pub fn list_zfs_snapshots(&self, dataset: &str) -> Result<Vec<String>, DaemonError> {
        let response = self.send_request(Request::list_zfs_snapshots(dataset.to_string()))?;

        match response {
            Response::SuccessWithList(data) => {
                let json_str = String::from_utf8_lossy(&data);
                serde_json::from_str(&json_str).map_err(|e| {
                    DaemonError::CommunicationError(format!(
                        "Failed to parse snapshot list JSON: {}",
                        e
                    ))
                })
            }
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to list_zfs_snapshots".to_string(),
            )),
        }
    }

    /// Send the legacy unowned snapshot selector.
    ///
    /// Retained for wire-compatibility tests. Current daemons reject this
    /// request; production callers must use [`Self::snapshot_zfs_owned`].
    pub fn snapshot_zfs(&self, source: &str, snapshot: &str) -> Result<(), DaemonError> {
        self.snapshot_zfs_request(Request::snapshot_zfs(
            source.to_string(),
            snapshot.to_string(),
        ))
    }

    /// Create a ZFS snapshot with ownership/lease properties in the creation
    /// command, closing the create-before-metadata crash window.
    pub fn snapshot_zfs_owned(
        &self,
        source: &str,
        snapshot: &str,
        identity: crate::types::ZfsResourceIdentity,
    ) -> Result<(), DaemonError> {
        self.snapshot_zfs_request(Request::snapshot_zfs_owned(
            source.to_string(),
            snapshot.to_string(),
            identity,
        ))
    }

    fn snapshot_zfs_request(&self, request: Request) -> Result<(), DaemonError> {
        let response = self.send_request(request)?;

        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to ZFS snapshot".to_string(),
            )),
        }
    }

    /// Send the legacy unowned clone selector.
    ///
    /// Retained for wire-compatibility tests. Current daemons reject this
    /// request; production callers must use [`Self::clone_zfs_owned`].
    pub fn clone_zfs(&self, snapshot: &str, clone: &str) -> Result<Option<String>, DaemonError> {
        self.clone_zfs_request(Request::clone_zfs(snapshot.to_string(), clone.to_string()))
    }

    /// Create a ZFS clone with ownership/lease properties in the creation
    /// command, closing the create-before-metadata crash window.
    pub fn clone_zfs_owned(
        &self,
        snapshot: &str,
        clone: &str,
        identity: crate::types::ZfsResourceIdentity,
    ) -> Result<Option<String>, DaemonError> {
        self.clone_zfs_request(Request::clone_zfs_owned(
            snapshot.to_string(),
            clone.to_string(),
            identity,
        ))
    }

    /// Create and mount an owned ZFS child filesystem.
    ///
    /// The daemon applies the complete identity in the allocating `zfs create`
    /// command, validates the target against its child-dataset allowlist, and
    /// returns the resulting mountpoint.
    pub fn create_zfs_owned(
        &self,
        dataset: &str,
        identity: crate::types::ZfsResourceIdentity,
    ) -> Result<String, DaemonError> {
        let response =
            self.send_request(Request::create_zfs_owned(dataset.to_string(), identity))?;
        match response {
            Response::SuccessWithMountpoint(mountpoint) => {
                Ok(String::from_utf8_lossy(&mountpoint).to_string())
            }
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to owned ZFS create".to_string(),
            )),
        }
    }

    /// Validate that the daemon supports owned child-dataset creation and
    /// authorizes the supplied parent dataset.
    ///
    /// This probe is newer than [`Self::validate_zfs_owned_protocol`], so it
    /// rejects daemons that can service owned snapshots and clones but cannot
    /// decode [`crate::types::Request::CreateZfsOwned`].
    pub fn validate_zfs_owned_create_protocol(&self, dataset: &str) -> Result<(), DaemonError> {
        let response = self.send_request(Request::validate_zfs_owned_create_protocol(
            dataset.to_string(),
        ))?;
        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to validate_zfs_owned_create_protocol".to_string(),
            )),
        }
    }

    fn clone_zfs_request(&self, request: Request) -> Result<Option<String>, DaemonError> {
        let response = self.send_request(request)?;

        match response {
            Response::Success(_) => Ok(None),
            Response::SuccessWithMountpoint(mountpoint) => {
                Ok(Some(String::from_utf8_lossy(&mountpoint).to_string()))
            }
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to ZFS clone".to_string(),
            )),
        }
    }

    /// Send the legacy unowned delete selector.
    ///
    /// Retained for wire-compatibility tests. Current daemons reject this
    /// request; production callers must use [`Self::delete_zfs_owned`].
    pub fn delete_zfs(&self, target: &str) -> Result<(), DaemonError> {
        let response = self.send_request(Request::delete_zfs(target.to_string()))?;

        self.zfs_delete_response(response)
    }

    /// Delete a ZFS resource only when its complete local AH identity matches
    /// the expected owner and lifecycle.
    pub fn delete_zfs_owned(
        &self,
        target: &str,
        policy: crate::types::ZfsResourcePolicy,
    ) -> Result<(), DaemonError> {
        let response = self.send_request(Request::delete_zfs_owned(target.to_string(), policy))?;
        self.zfs_delete_response(response)
    }

    /// Delete a production workspace target only when its full stable intent
    /// identity still matches.
    pub fn delete_zfs_exact(
        &self,
        target: &str,
        policy: crate::types::ZfsExactResourcePolicy,
    ) -> Result<(), DaemonError> {
        let response = self.send_request(Request::delete_zfs_exact(target.to_string(), policy))?;
        self.zfs_delete_response(response)
    }

    /// Make the exact workspace clone `clone` deletable without touching a
    /// branch that depends on it, promoting the dependent clone of its
    /// newest depended-on snapshot (`Request::PrepareZfsCloneTeardownExact`).
    /// Returns what the teardown must delete besides the token's closure.
    pub fn prepare_zfs_clone_teardown_exact(
        &self,
        clone: &str,
        policy: crate::types::ZfsExactResourcePolicy,
    ) -> Result<crate::types::ZfsCloneTeardownPlan, DaemonError> {
        let response = self.send_request(Request::prepare_zfs_clone_teardown_exact(
            clone.to_string(),
            policy,
        ))?;
        match response {
            Response::SuccessWithList(data) => serde_json::from_slice(&data).map_err(|e| {
                DaemonError::CommunicationError(format!("Failed to parse the teardown plan: {e}"))
            }),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to prepare_zfs_clone_teardown_exact".to_string(),
            )),
        }
    }

    /// Require an exact production target to be authoritatively absent. The
    /// daemon performs this probe under the same mutation fence as renewal and
    /// deletion; a present target or a control-plane error is an error.
    pub fn confirm_zfs_absent_exact(
        &self,
        target: &str,
        policy: crate::types::ZfsExactResourcePolicy,
    ) -> Result<(), DaemonError> {
        let response = self.send_request(Request::confirm_zfs_absent_exact(
            target.to_string(),
            policy,
        ))?;
        self.zfs_delete_response(response)
    }

    /// Whether an exact, policy-owned ZFS target exists: `Ok(false)` when the
    /// daemon confirms it absent, `Ok(true)` when it reports the target
    /// present and owned under `policy`, and an error for anything else
    /// (unreachable daemon, ownership mismatch), which proves neither.
    pub fn zfs_exact_target_present(
        &self,
        target: &str,
        policy: crate::types::ZfsExactResourcePolicy,
    ) -> Result<bool, DaemonError> {
        match self.confirm_zfs_absent_exact(target, policy) {
            Ok(()) => Ok(false),
            Err(DaemonError::DaemonError(message))
                if message.contains(crate::types::ZFS_TARGET_REMAINS_PRESENT) =>
            {
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }

    fn zfs_delete_response(&self, response: Response) -> Result<(), DaemonError> {
        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to ZFS delete".to_string(),
            )),
        }
    }

    /// Unmount a ZFS resource only when its complete local AH identity matches
    /// the expected owner and lifecycle.
    pub fn unmount_zfs_owned(
        &self,
        target: &str,
        policy: crate::types::ZfsResourcePolicy,
    ) -> Result<(), DaemonError> {
        let response = self.send_request(Request::unmount_zfs_owned(target.to_string(), policy))?;
        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to owned ZFS unmount".to_string(),
            )),
        }
    }

    /// Unmount a production workspace target under exact stable identity.
    pub fn unmount_zfs_exact(
        &self,
        target: &str,
        policy: crate::types::ZfsExactResourcePolicy,
    ) -> Result<(), DaemonError> {
        let response = self.send_request(Request::unmount_zfs_exact(target.to_string(), policy))?;
        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to exact ZFS unmount".to_string(),
            )),
        }
    }

    /// Renew an exact ephemeral clone or snapshot/clone closure. Stable
    /// identity validation and serialization with teardown happen in the
    /// privileged daemon.
    pub fn renew_zfs_lease(
        &self,
        targets: Vec<String>,
        identity: crate::types::ZfsResourceIdentity,
    ) -> Result<(), DaemonError> {
        let response = self.send_request(Request::renew_zfs_lease(targets, identity))?;
        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to ZFS lease renewal".to_string(),
            )),
        }
    }

    /// Send the legacy unowned mountpoint selector.
    ///
    /// Retained for wire-compatibility tests. Current daemons reject this
    /// request; owned clone creation handles legacy mountpoints internally.
    pub fn set_mountpoint_zfs(
        &self,
        dataset: &str,
        mountpoint: &str,
    ) -> Result<String, DaemonError> {
        let response = self.send_request(Request::set_mountpoint_zfs(
            dataset.to_string(),
            mountpoint.to_string(),
        ))?;

        match response {
            Response::SuccessWithMountpoint(path) => Ok(String::from_utf8_lossy(&path).to_string()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to ZFS set_mountpoint".to_string(),
            )),
        }
    }

    /// Send the legacy unowned unmount selector.
    ///
    /// Retained for wire-compatibility tests. Current daemons reject this
    /// request; production callers must use [`Self::unmount_zfs_owned`].
    pub fn unmount_zfs(&self, dataset: &str) -> Result<(), DaemonError> {
        let response = self.send_request(Request::unmount_zfs(dataset.to_string()))?;

        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to ZFS unmount".to_string(),
            )),
        }
    }

    /// Create a Btrfs snapshot.
    ///
    /// Returns the path of the created snapshot on success.
    pub fn snapshot_btrfs(&self, source: &str, destination: &str) -> Result<String, DaemonError> {
        let response = self.send_request(Request::snapshot_btrfs(
            source.to_string(),
            destination.to_string(),
        ))?;

        match response {
            Response::Success(_) => Ok(destination.to_string()),
            Response::SuccessWithPath(path) => Ok(String::from_utf8_lossy(&path).to_string()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to Btrfs snapshot".to_string(),
            )),
        }
    }

    /// Clone a Btrfs subvolume.
    pub fn clone_btrfs(
        &self,
        source: &str,
        destination: &str,
    ) -> Result<Option<String>, DaemonError> {
        let response = self.send_request(Request::clone_btrfs(
            source.to_string(),
            destination.to_string(),
        ))?;

        match response {
            Response::Success(_) => Ok(None),
            Response::SuccessWithPath(path) => Ok(Some(String::from_utf8_lossy(&path).to_string())),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to Btrfs clone".to_string(),
            )),
        }
    }

    /// Delete a Btrfs subvolume.
    pub fn delete_btrfs(&self, target: &str) -> Result<(), DaemonError> {
        let response = self.send_request(Request::delete_btrfs(target.to_string()))?;

        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to Btrfs delete".to_string(),
            )),
        }
    }

    /// Query btrfs qgroup usage for a subvolume path.
    ///
    /// Returns:
    /// - `Ok(Some((excl, referenced)))` on success — the unique-to-subvol
    ///   and total-content byte counts.
    /// - `Ok(None)` when qgroups aren't enabled on the parent filesystem.
    ///   `AgentHarborFsProvider::snapshot_usage` translates this to the
    ///   "captures_content=true, used=None, referenced=None, notes=..."
    ///   graceful-degrade shape.
    /// - `Err(_)` for other failures (btrfs not on PATH, parser shape
    ///   mismatch, daemon transport error).
    pub fn qgroup_show_btrfs(&self, path: &str) -> Result<Option<(u64, u64)>, DaemonError> {
        // Stable marker the daemon emits when qgroups aren't enabled. Kept
        // in lockstep with `operations::BTRFS_QGROUP_DISABLED_MARKER` —
        // when changing either, change both.
        const DISABLED_MARKER: &str = "btrfs_qgroup_disabled";

        let response = self.send_request(Request::qgroup_show_btrfs(path.to_string()))?;
        match response {
            Response::BtrfsQgroupUsage((excl, referenced)) => Ok(Some((excl, referenced))),
            Response::Error(msg) => {
                let msg_str = String::from_utf8_lossy(&msg).to_string();
                if msg_str.contains(DISABLED_MARKER) {
                    Ok(None)
                } else {
                    Err(DaemonError::DaemonError(msg_str))
                }
            }
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to Btrfs qgroup show".to_string(),
            )),
        }
    }

    /// Query ZFS snapshot disk usage via the privileged daemon.
    ///
    /// Returns `(used, referenced)` byte counts from
    /// `zfs list -t snapshot <snapshot_id> -H -p -o used,referenced`,
    /// or `Err(_)` if the snapshot doesn't exist / `zfs list` fails /
    /// the daemon's dataset restriction blocks the query. Used by
    /// `ZfsProvider::snapshot_usage` as the in-sandbox fallback for
    /// when the direct shell-out can't see the dataset due to ZFS
    /// delegation perms.
    ///
    /// Added 2026-06-02 (Issue 3 of bench-followup-bugs) — same shape
    /// as `qgroup_show_btrfs`.
    pub fn zfs_list_snapshot(&self, snapshot_id: &str) -> Result<(u64, u64), DaemonError> {
        let response = self.send_request(Request::zfs_list_snapshot(snapshot_id.to_string()))?;
        match response {
            Response::ZfsSnapshotUsage((used, referenced)) => Ok((used, referenced)),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to ZFS list snapshot".to_string(),
            )),
        }
    }

    /// Validate that the daemon policy allows privileged ZFS operations on a dataset.
    ///
    /// This request is intentionally non-mutating. Providers use it during
    /// capability detection so Auto mode does not select ZFS when the daemon is
    /// reachable but configured to reject the repository's dataset.
    pub fn validate_zfs_dataset(&self, dataset: &str) -> Result<(), DaemonError> {
        let response = self.send_request(Request::validate_zfs_dataset(dataset.to_string()))?;

        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to validate_zfs_dataset".to_string(),
            )),
        }
    }

    /// Validate that the daemon supports the owned-ZFS request selectors and
    /// authorizes the supplied dataset.
    ///
    /// Unlike [`Self::validate_zfs_dataset`], this request was introduced with
    /// the owned mutation protocol. A transport error therefore identifies a
    /// stale daemon that can answer legacy probes but cannot safely service
    /// current snapshot lifecycle requests.
    pub fn validate_zfs_owned_protocol(&self, dataset: &str) -> Result<(), DaemonError> {
        let response =
            self.send_request(Request::validate_zfs_owned_protocol(dataset.to_string()))?;

        match response {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to validate_zfs_owned_protocol".to_string(),
            )),
        }
    }

    /// The daemon's per-user root for this process's effective identity:
    /// `<base>/<euid>`, the directory every mount point, interpose runtime
    /// directory and interpose socket this process names must lie strictly
    /// beneath (`containment`). The daemon makes it when missing; it is the
    /// daemon's (mode 0755), so the caller creates nothing in it itself and
    /// names paths there for the daemon to make.
    pub fn resolve_user_root(&self) -> Result<PathBuf, DaemonError> {
        // SAFETY: geteuid and getegid have no preconditions and cannot fail.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        self.resolve_user_root_for(uid, gid)
    }

    /// The daemon's per-user root for `uid` (see [`Self::resolve_user_root`]):
    /// the identity a mount request will name. A non-root caller may name
    /// only itself; a root caller that mounts for a workspace owner names
    /// that owner.
    pub fn resolve_user_root_for(&self, uid: u32, gid: u32) -> Result<PathBuf, DaemonError> {
        match self.send_request(Request::resolve_user_root(uid, gid))? {
            Response::SuccessWithPath(path) => {
                Ok(PathBuf::from(String::from_utf8_lossy(&path).into_owned()))
            }
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to ResolveUserRoot".to_string(),
            )),
        }
    }

    /// [`Self::resolve_user_root_for`], or `None` when the daemon predates the
    /// request. Such a daemon cannot decode it and closes the connection
    /// without an answer (a [`DaemonError::CommunicationError`]); it also
    /// predates path containment, so the caller keeps its pre-containment
    /// paths. Any other failure (no daemon, a refusal) is returned.
    pub fn user_root_if_supported(
        &self,
        uid: u32,
        gid: u32,
    ) -> Result<Option<PathBuf>, DaemonError> {
        match self.resolve_user_root_for(uid, gid) {
            Ok(root) => Ok(Some(root)),
            Err(err @ DaemonError::CommunicationError(_))
            | Err(err @ DaemonError::ProtocolError(_)) => {
                warn!(
                    target: "ah_fs_snapshots_daemon::client",
                    "daemon does not answer ResolveUserRoot; keeping pre-containment paths: {}",
                    err
                );
                Ok(None)
            }
            Err(other) => Err(other),
        }
    }

    pub fn mount_agentharborfs_fuse(
        &self,
        request: AgentHarborFsFuseMountRequest,
    ) -> Result<AgentHarborFsFuseStatusData, DaemonError> {
        match self.send_request(Request::mount_agentharborfs_fuse(request))? {
            Response::AgentHarborFsFuseStatus(status) => Ok(status),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentHarborFS FUSE mount".to_string(),
            )),
        }
    }

    pub fn unmount_agentharborfs_fuse(&self, mount_point: &[u8]) -> Result<(), DaemonError> {
        match self.send_request(Request::unmount_agentharborfs_fuse(mount_point.to_vec()))? {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentHarborFS FUSE unmount".to_string(),
            )),
        }
    }

    pub fn status_agentharborfs_fuse(
        &self,
        mount_point: &[u8],
    ) -> Result<AgentHarborFsFuseStatusData, DaemonError> {
        match self.send_request(Request::status_agentharborfs_fuse(mount_point.to_vec()))? {
            Response::AgentHarborFsFuseStatus(status) => Ok(status),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentHarborFS FUSE status".to_string(),
            )),
        }
    }

    pub fn mount_agentharborfs_interpose(
        &self,
        request: AgentHarborFsInterposeMountRequest,
    ) -> Result<AgentHarborFsInterposeStatusData, DaemonError> {
        self.mount_agentharborfs_interpose_internal(request, None)
    }

    pub fn mount_agentharborfs_interpose_with_hints(
        &self,
        request: AgentHarborFsInterposeMountRequest,
        hints: AgentHarborFsInterposeMountHints,
    ) -> Result<AgentHarborFsInterposeStatusData, DaemonError> {
        self.mount_agentharborfs_interpose_internal(request, Some(hints))
    }

    fn mount_agentharborfs_interpose_internal(
        &self,
        request: AgentHarborFsInterposeMountRequest,
        hints: Option<AgentHarborFsInterposeMountHints>,
    ) -> Result<AgentHarborFsInterposeStatusData, DaemonError> {
        if let Some(hints) = hints {
            match self.send_request(Request::mount_agentharborfs_interpose_with_hints(
                request.clone(),
                hints,
            )) {
                Ok(Response::AgentHarborFsInterposeStatus(status)) => return Ok(status),
                Ok(Response::Error(msg)) => {
                    return Err(DaemonError::DaemonError(
                        String::from_utf8_lossy(&msg).to_string(),
                    ));
                }
                Ok(_) => {
                    return Err(DaemonError::ProtocolError(
                        "Unexpected response to AgentHarborFS interpose mount".to_string(),
                    ));
                }
                Err(err @ DaemonError::ProtocolError(_))
                | Err(err @ DaemonError::CommunicationError(_))
                | Err(err @ DaemonError::ConnectionError(_)) => {
                    warn!(
                        target: "ah_fs_snapshots_daemon::client",
                        "interpose hints unsupported by daemon, falling back: {}",
                        err
                    );
                }
                Err(other) => return Err(other),
            }
        }

        match self.send_request(Request::mount_agentharborfs_interpose(request))? {
            Response::AgentHarborFsInterposeStatus(status) => Ok(status),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentHarborFS interpose mount".to_string(),
            )),
        }
    }

    pub fn unmount_agentharborfs_interpose(&self) -> Result<(), DaemonError> {
        match self.send_request(Request::unmount_agentharborfs_interpose())? {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentHarborFS interpose unmount".to_string(),
            )),
        }
    }

    /// Unmount only the interpose session whose socket is `socket`.
    pub fn unmount_agentharborfs_interpose_at(
        &self,
        socket: &std::path::Path,
    ) -> Result<(), DaemonError> {
        match self.send_request(Request::unmount_agentharborfs_interpose_at(socket))? {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentHarborFS interpose unmount".to_string(),
            )),
        }
    }

    /// The status of the interpose session whose socket is `socket`
    /// (`Unmounted` when none runs there).
    pub fn status_agentharborfs_interpose_at(
        &self,
        socket: &std::path::Path,
    ) -> Result<AgentHarborFsInterposeStatusData, DaemonError> {
        match self.send_request(Request::status_agentharborfs_interpose_at(socket))? {
            Response::AgentHarborFsInterposeStatus(status) => Ok(status),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentHarborFS interpose status".to_string(),
            )),
        }
    }

    pub fn status_agentharborfs_interpose(
        &self,
    ) -> Result<AgentHarborFsInterposeStatusData, DaemonError> {
        match self.send_request(Request::status_agentharborfs_interpose())? {
            Response::AgentHarborFsInterposeStatus(status) => Ok(status),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentHarborFS interpose status".to_string(),
            )),
        }
    }

    /// macOS-only: request the daemon to launch a sandboxed process on our behalf.
    pub fn launch_agentharborfs_sandbox(
        &self,
        request: MacosLaunchRequest,
    ) -> Result<MacosLaunchResult, DaemonError> {
        match self.send_request(Request::LaunchAgentHarborFsSandbox(request))? {
            Response::AgentHarborFsLaunchResult(result) => Ok(result),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentHarborFS macOS launch".to_string(),
            )),
        }
    }

    /// macOS-only: request the daemon to launch a sandboxed process on our behalf, passing FDs.
    pub fn launch_agentharborfs_sandbox_with_fds(
        &self,
        request: MacosLaunchRequest,
        fds: &[std::os::unix::io::RawFd],
    ) -> Result<MacosLaunchResult, DaemonError> {
        match self.send_request_with_fds(Request::LaunchAgentHarborFsSandbox(request), fds)? {
            Response::AgentHarborFsLaunchResult(result) => Ok(result),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentHarborFS macOS launch".to_string(),
            )),
        }
    }

    /// Sudo-Broker M7: register a single-use `decision_token` in the daemon's
    /// capability table, binding it to a canonical command + target identity.
    /// The broker calls this after policy + approval; a later `RunElevated`
    /// presenting the same token is validated against this binding and consumes
    /// it.
    pub fn register_decision_token(
        &self,
        registration: DecisionTokenRegistration,
    ) -> Result<(), DaemonError> {
        match self.send_request(Request::RegisterDecisionToken(registration))? {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to RegisterDecisionToken".to_string(),
            )),
        }
    }

    /// Sudo-Broker M7: run an approved privileged command via the daemon,
    /// passing the requester's stdio FDs (or PTY slave) via `SCM_RIGHTS`. The
    /// daemon validates the `decision_token`, runs the command as the requested
    /// identity, and relays stdio/exit over the request's `session_socket`.
    pub fn run_elevated_with_fds(
        &self,
        request: RunElevatedRequest,
        fds: &[std::os::unix::io::RawFd],
    ) -> Result<ElevatedResult, DaemonError> {
        match self.send_request_with_fds(Request::RunElevated(request), fds)? {
            Response::ElevatedResult(result) => Ok(result),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to RunElevated".to_string(),
            )),
        }
    }

    /// Request the privileged daemon perform the reboot-free `fskitd` reset
    /// (Task-Resource-Management M0). macOS-only.
    ///
    /// Returns the daemon's human-readable status message on success — this
    /// includes the *no-op* case (nothing warranted a reset). Returns
    /// `Err(DaemonError::DaemonError)` when the reset is refused (e.g. a live
    /// `AgentHarborFS` mount is present) or fails. When `force` is set the reset
    /// runs even without detected phantoms/exhaustion, but the live-mount safety
    /// gate still applies.
    pub fn reset_fskitd(&self, force: bool) -> Result<String, DaemonError> {
        match self.send_request(Request::reset_fskit(force))? {
            Response::Success(msg) => Ok(String::from_utf8_lossy(&msg).to_string()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to ResetFskit".to_string(),
            )),
        }
    }

    /// Request the privileged daemon recover a WEDGED AgentHarborFS FSKit stack:
    /// `killall AgentHarborFSKitExtension`, force-unmount live `AgentHarborFS` mounts
    /// and detach devices, then reset `fskitd`. macOS-only. This is the escalation
    /// for the deadlock case `reset_fskitd` refuses (a live — actually wedged —
    /// mount is present). Returns the daemon's human-readable step summary.
    pub fn recover_agentharborfs_wedge(&self) -> Result<String, DaemonError> {
        match self.send_request(Request::recover_agentharborfs_wedge())? {
            Response::Success(msg) => Ok(String::from_utf8_lossy(&msg).to_string()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to RecoverAgentHarborFsWedge".to_string(),
            )),
        }
    }
}

impl Default for DaemonClient {
    fn default() -> Self {
        Self::new()
    }
}

/// Errors that can occur when communicating with the daemon.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// Rendered with [`CONNECTION_ERROR_PREFIX`]; callers that only see the
    /// flattened message detect "the daemon is not reachable" by it.
    #[error("Failed to connect to daemon: {0}")]
    ConnectionError(String),

    #[error("Communication error: {0}")]
    CommunicationError(String),

    #[error("Protocol error: {0}")]
    ProtocolError(String),

    #[error("Daemon error: {0}")]
    DaemonError(String),

    /// A ZFS mutation a process under the test harness must not perform
    /// (`ah_domain_types::test_harness`). Decided before anything is sent.
    #[error("{0}")]
    RefusedUnderTest(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_errors_render_with_the_exported_prefix() {
        let rendered = DaemonError::ConnectionError("no such file".to_string()).to_string();
        assert!(rendered.starts_with(CONNECTION_ERROR_PREFIX), "{rendered}");
        let refused = DaemonError::DaemonError("out of space".to_string()).to_string();
        assert!(!refused.contains(CONNECTION_ERROR_PREFIX), "{refused}");
    }

    struct FailureLog(std::path::PathBuf);

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    fn client_test_log(name: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/daemon-client");
        std::fs::create_dir_all(&dir).expect("create daemon client log directory");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!("{name}-{}-{}.log", std::process::id(), nanos));
        std::fs::write(&path, format!("test={name}\n")).expect("create daemon client log");
        path
    }

    /// Covers the bounded Linux migration from the pre-AgentHarborFS runtime
    /// directory without permitting directory scans or non-socket fallbacks.
    #[cfg(target_os = "linux")]
    #[test]
    fn default_socket_resolution_accepts_only_exact_legacy_socket() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::os::unix::net::UnixListener;

        let log = client_test_log("default-socket-resolution-exact-legacy-socket");
        let _failure_log = FailureLog(log.clone());
        let temp = tempfile::tempdir().expect("create socket resolution tempdir");
        let current = temp.path().join("agentharborfsd/worktree/ah-fs-snapshots-daemon");
        let legacy = legacy_linux_socket_path_in(temp.path(), Some("worktree"));
        assert_eq!(
            legacy,
            temp.path().join("agentfsd/worktree/ah-fs-snapshots-daemon")
        );
        std::fs::create_dir_all(legacy.parent().expect("legacy socket parent"))
            .expect("create legacy socket parent");
        std::fs::set_permissions(
            legacy.parent().expect("legacy socket parent"),
            std::fs::Permissions::from_mode(0o700),
        )
        .expect("protect legacy socket parent");
        let legacy_listener = UnixListener::bind(&legacy).expect("bind exact legacy socket");

        let legacy_selected = resolve_default_socket_path(current.clone(), Some(legacy.clone()));
        assert_eq!(legacy_selected, legacy);
        validate_trusted_unix_socket(&legacy).expect("exact legacy socket must be trusted");

        std::fs::create_dir_all(current.parent().expect("current socket parent"))
            .expect("create current socket parent");
        std::fs::set_permissions(
            current.parent().expect("current socket parent"),
            std::fs::Permissions::from_mode(0o700),
        )
        .expect("protect current socket parent");
        let current_listener = UnixListener::bind(&current).expect("bind current socket");
        let current_selected = resolve_default_socket_path(current.clone(), Some(legacy.clone()));
        assert_eq!(current_selected, current);

        drop(current_listener);
        drop(legacy_listener);
        std::fs::remove_file(&current).expect("remove current socket node");
        std::fs::remove_file(&legacy).expect("remove legacy socket node");
        std::fs::write(&legacy, b"not a socket").expect("create legacy regular file");
        let non_socket_selected =
            resolve_default_socket_path(current.clone(), Some(legacy.clone()));
        assert_eq!(non_socket_selected, legacy);
        let non_socket_error = validate_trusted_unix_socket(&non_socket_selected)
            .expect_err("legacy regular file must fail closed");

        std::fs::remove_file(&legacy).expect("remove legacy regular file");
        let redirect = temp.path().join("redirect.sock");
        let redirect_listener = UnixListener::bind(&redirect).expect("bind redirect socket");
        symlink(&redirect, &legacy).expect("plant socket symlink");
        assert_eq!(
            resolve_default_socket_path(current.clone(), Some(legacy.clone())),
            legacy,
            "an exact legacy entry is selected for validation, never skipped"
        );
        let symlink_error =
            validate_trusted_unix_socket(&legacy).expect_err("socket symlinks must fail closed");
        std::fs::remove_file(&legacy).expect("remove socket symlink");
        drop(redirect_listener);

        let insecure_listener = UnixListener::bind(&legacy).expect("rebind legacy socket");
        std::fs::set_permissions(
            legacy.parent().expect("legacy socket parent"),
            std::fs::Permissions::from_mode(0o777),
        )
        .expect("make legacy socket parent writable");
        assert_eq!(
            resolve_default_socket_path(current.clone(), Some(legacy.clone())),
            legacy,
            "an exact legacy entry is selected for validation, never skipped"
        );
        let writable_parent_error = validate_trusted_unix_socket(&legacy)
            .expect_err("socket in replaceable directory must fail closed");
        drop(insecure_listener);

        std::fs::set_permissions(
            legacy.parent().expect("legacy socket parent"),
            std::fs::Permissions::from_mode(0o700),
        )
        .expect("restore legacy socket parent permissions");
        std::fs::remove_file(&legacy).expect("remove insecure legacy socket");
        let legacy_listener = UnixListener::bind(&legacy).expect("bind trusted legacy socket");
        std::fs::write(&current, b"stale current entry").expect("plant stale current entry");
        let stale_current_selected =
            resolve_default_socket_path(current.clone(), Some(legacy.clone()));
        assert_eq!(
            stale_current_selected, current,
            "a stale current entry must block silent legacy fallback"
        );
        let stale_current_error = validate_trusted_unix_socket(&stale_current_selected)
            .expect_err("stale current entry must fail closed");
        drop(legacy_listener);

        std::fs::write(
            &log,
            format!(
                "test=default-socket-resolution-exact-legacy-socket\n\
                 current={}\nlegacy={}\n\
                 legacy_selected={}\ncurrent_selected={}\n\
                 non_socket_selected={}\nstale_current_selected={}\n\
                 non_socket_error={non_socket_error}\nsymlink_error={symlink_error}\n\
                 writable_parent_error={writable_parent_error}\n\
                 stale_current_error={stale_current_error}\n",
                current.display(),
                legacy.display(),
                legacy_selected.display(),
                current_selected.display(),
                non_socket_selected.display(),
                stale_current_selected.display()
            ),
        )
        .expect("write socket resolution test log");
    }

    /// Verifies that DaemonClient uses default and overridden socket paths correctly.
    #[test]
    fn test_client_creation() {
        std::env::remove_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET");
        std::env::remove_var("AH_DEV_MODE");

        // In production mode (AH_DEV_MODE not set), the socket path should be a
        // well-known system path ending with /ah-fs-snapshots-daemon
        let client = DaemonClient::new();
        assert!(
            client.socket_path.ends_with("ah-fs-snapshots-daemon"),
            "socket path should end with ah-fs-snapshots-daemon, got: {}",
            client.socket_path
        );

        // Test environment variable override
        std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", "/tmp/custom.sock");
        let override_client = DaemonClient::new();
        assert_eq!(override_client.socket_path, "/tmp/custom.sock");
        std::env::remove_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET");

        // Test custom path via constructor
        let custom_path = "/tmp/custom/socket";
        let custom_client = DaemonClient::with_socket_path(custom_path);
        assert_eq!(custom_client.socket_path, custom_path);

        // In dev mode (AH_DEV_MODE=1), the socket path should include workspace identifier
        std::env::set_var("AH_DEV_MODE", "1");
        let dev_client = DaemonClient::new();
        // In dev mode, when in a git worktree, path includes workspace identifier
        // (e.g., release-management-583df8bb)
        assert!(
            dev_client.socket_path.ends_with("ah-fs-snapshots-daemon"),
            "dev socket path should end with ah-fs-snapshots-daemon, got: {}",
            dev_client.socket_path
        );
        std::env::remove_var("AH_DEV_MODE");
    }

    /// Verifies that Request constructors create correct variant types.
    #[test]
    fn test_request_construction() {
        let ping_req = Request::ping();
        assert!(matches!(ping_req, Request::Ping(_)));

        let snap_req = Request::snapshot_zfs("source".to_string(), "snapshot".to_string());
        assert!(matches!(snap_req, Request::SnapshotZfs(_)));

        let clone_req = Request::clone_zfs("snapshot".to_string(), "clone".to_string());
        assert!(matches!(clone_req, Request::CloneZfs(_)));

        let delete_req = Request::delete_zfs("target".to_string());
        assert!(matches!(delete_req, Request::DeleteZfs(_)));

        let validate_req = Request::validate_zfs_dataset("pool/work".to_string());
        assert!(matches!(validate_req, Request::ValidateZfsDataset(_)));

        let validate_create_req =
            Request::validate_zfs_owned_create_protocol("pool/work".to_string());
        assert!(matches!(
            validate_create_req,
            Request::ValidateZfsOwnedCreateProtocol(_)
        ));

        let recover_req = Request::recover_agentharborfs_wedge();
        assert!(matches!(recover_req, Request::RecoverAgentHarborFsWedge(_)));
    }

    #[test]
    fn exact_zfs_client_methods_send_complete_wire_requests() {
        use crate::types::{
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZfsExactResourcePolicy, ZfsResourceIdentity,
        };
        use std::io::{Read as _, Write as _};
        use std::os::unix::net::UnixListener;

        let log = client_test_log("exact-zfs-client-methods-send-complete-wire-requests");
        let _failure_log = FailureLog(log.clone());
        let temp = tempfile::tempdir().expect("create client socket tempdir");
        let socket = temp.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).expect("bind fake daemon socket");
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().expect("accept client request");
                let mut length = [0_u8; 4];
                stream.read_exact(&mut length).expect("read request length");
                let mut bytes = vec![0_u8; u32::from_be_bytes(length) as usize];
                stream.read_exact(&mut bytes).expect("read request body");
                requests.push(Request::from_ssz_bytes(&bytes).expect("decode client request"));

                let response = Response::success().as_ssz_bytes();
                stream
                    .write_all(&(response.len() as u32).to_be_bytes())
                    .expect("write response length");
                stream.write_all(&response).expect("write response body");
            }
            requests
        });

        let identity = ZfsResourceIdentity {
            owner: b"deployment-a".to_vec(),
            branch: b"branch-a".to_vec(),
            lease_id: b"zfs-workspace:branch-a".to_vec(),
            lease_expires_epoch: 4_000_000_000,
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let policy = ZfsExactResourcePolicy {
            owner: identity.owner.clone(),
            branch: identity.branch.clone(),
            lease_id: identity.lease_id.clone(),
            lifecycle: identity.lifecycle.clone(),
        };
        let targets = vec![
            "pool/work-ah_branch_branch-a".to_string(),
            "pool/work@ah_snapshot_branch-a".to_string(),
        ];
        let client = DaemonClient::for_fake_daemon(&socket)
            .with_io_timeout(std::time::Duration::from_secs(2));
        client
            .renew_zfs_lease(targets.clone(), identity.clone())
            .expect("renew client call");
        client
            .unmount_zfs_exact(&targets[0], policy.clone())
            .expect("unmount client call");
        client
            .delete_zfs_exact(&targets[0], policy.clone())
            .expect("delete client call");
        client
            .confirm_zfs_absent_exact(&targets[0], policy.clone())
            .expect("confirm-absent client call");

        let requests = server.join().expect("join fake daemon");
        writeln!(
            std::fs::OpenOptions::new().append(true).open(&log).expect("open client log"),
            "requests={requests:?}"
        )
        .expect("append client log");
        assert_eq!(
            requests,
            vec![
                Request::renew_zfs_lease(targets.clone(), identity),
                Request::unmount_zfs_exact(targets[0].clone(), policy.clone()),
                Request::delete_zfs_exact(targets[0].clone(), policy.clone()),
                Request::confirm_zfs_absent_exact(targets[0].clone(), policy),
            ],
            "public client methods changed the exact wire contract; log={}",
            log.display()
        );
    }

    /// `ResolveUserRoot` names the identity, a daemon that answers gives its
    /// path, and a daemon that predates the request (it cannot decode it and
    /// closes the connection unanswered) reads as `None`, so callers keep
    /// their pre-containment paths for it.
    #[test]
    fn user_root_is_the_daemons_answer_or_none_for_an_older_daemon() {
        use std::io::{Read as _, Write as _};
        use std::os::unix::net::UnixListener;

        let log = client_test_log("user-root-is-the-daemons-answer-or-none-for-an-older-daemon");
        let _failure_log = FailureLog(log.clone());
        let temp = tempfile::tempdir().expect("create client socket tempdir");
        let socket = temp.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).expect("bind fake daemon socket");
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for answer in [
                None,
                Some(Response::success_with_path("/run/x/1000".into())),
            ] {
                let (mut stream, _) = listener.accept().expect("accept client request");
                let mut length = [0_u8; 4];
                stream.read_exact(&mut length).expect("read request length");
                let mut bytes = vec![0_u8; u32::from_be_bytes(length) as usize];
                stream.read_exact(&mut bytes).expect("read request body");
                requests.push(Request::from_ssz_bytes(&bytes).expect("decode client request"));
                // `None`: an older daemon fails to decode and drops the stream.
                if let Some(response) = answer {
                    let response = response.as_ssz_bytes();
                    stream
                        .write_all(&(response.len() as u32).to_be_bytes())
                        .expect("write response length");
                    stream.write_all(&response).expect("write response body");
                }
            }
            requests
        });

        let client =
            DaemonClient::with_socket_path(&socket).with_io_timeout(Duration::from_secs(2));
        let older = client.user_root_if_supported(1000, 1001);
        let current = client.user_root_if_supported(1000, 1001);
        let requests = server.join().expect("join fake daemon");
        writeln!(
            std::fs::OpenOptions::new().append(true).open(&log).expect("open client log"),
            "older={older:?}\ncurrent={current:?}\nrequests={requests:?}"
        )
        .expect("append client log");
        assert!(
            matches!(older, Ok(None)),
            "an older daemon reads as None: {older:?}; log={}",
            log.display()
        );
        assert_eq!(
            current.ok().flatten(),
            Some(PathBuf::from("/run/x/1000")),
            "the daemon's answer is the root; log={}",
            log.display()
        );
        assert_eq!(
            requests,
            vec![Request::resolve_user_root(1000, 1001); 2],
            "the request names the identity; log={}",
            log.display()
        );
    }

    /// The client-observed cost of every privileged filesystem operation: one
    /// `duration_ms` line per round trip, at `debug`, whether the daemon
    /// answered, refused, or could not be reached at all.
    #[test]
    fn daemon_round_trips_report_their_duration_at_debug() {
        use crate::operations::cost_log_capture::{capture_at, capture_debug, completions};
        use std::io::{Read as _, Write as _};
        use std::os::unix::net::UnixListener;
        use tracing::Level;

        let log = client_test_log("daemon-round-trips-report-their-duration");
        let _failure_log = FailureLog(log.clone());
        let temp = tempfile::tempdir().expect("create client socket tempdir");
        let socket = temp.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).expect("bind fake daemon socket");
        let server = std::thread::spawn(move || {
            for reply in [Response::success(), Response::error("refused".to_string())] {
                let (mut stream, _) = listener.accept().expect("accept client request");
                let mut length = [0_u8; 4];
                stream.read_exact(&mut length).expect("read request length");
                let mut bytes = vec![0_u8; u32::from_be_bytes(length) as usize];
                stream.read_exact(&mut bytes).expect("read request body");
                let response = reply.as_ssz_bytes();
                stream
                    .write_all(&(response.len() as u32).to_be_bytes())
                    .expect("write response length");
                stream.write_all(&response).expect("write response body");
            }
        });

        let client = DaemonClient::for_fake_daemon(&socket)
            .with_io_timeout(std::time::Duration::from_secs(5));
        let (answered, answered_events) = capture_debug(|| client.send_request(Request::ping()));
        let (refused, refused_events) =
            capture_debug(|| client.send_request(Request::delete_zfs("pool/work".to_string())));
        server.join().expect("join fake daemon");

        let unreachable_client =
            DaemonClient::with_socket_path(temp.path().join("absent-daemon.sock"));
        let (unreachable, unreachable_events) =
            capture_debug(|| unreachable_client.send_request(Request::ping()));

        let (quiet, quiet_events) = capture_at(Level::INFO, || {
            unreachable_client.send_request(Request::ping())
        });

        std::fs::write(
            &log,
            format!(
                "answered={answered:?}\nanswered_events={answered_events:#?}\n\
                 refused={refused:?}\nrefused_events={refused_events:#?}\n\
                 unreachable={unreachable:?}\nunreachable_events={unreachable_events:#?}\n\
                 quiet={quiet:?}\nquiet_events={quiet_events:#?}\n"
            ),
        )
        .expect("write cost logging test log");

        assert!(
            matches!(answered, Ok(Response::Success(_))),
            "timing must not change the transport result; log={}",
            log.display()
        );
        assert!(
            matches!(refused, Ok(Response::Error(_))),
            "a daemon refusal must still reach the caller; log={}",
            log.display()
        );
        assert!(
            unreachable.is_err(),
            "an unreachable daemon must still be an error; log={}",
            log.display()
        );

        let answered_line = completions(&answered_events, "daemon_request");
        assert_eq!(answered_line.len(), 1, "log={}", log.display());
        assert_eq!(
            answered_line[0].level,
            Level::DEBUG,
            "log={}",
            log.display()
        );
        assert_eq!(
            answered_line[0].field("component"),
            Some("ah-fs-snapshots-daemon"),
            "log={}",
            log.display()
        );
        assert_eq!(
            answered_line[0].field("request"),
            Some("Ping"),
            "the line must name the operation without formatting its payload; log={}",
            log.display()
        );
        assert_eq!(
            answered_line[0].field("outcome"),
            Some("ok"),
            "log={}",
            log.display()
        );
        assert!(
            answered_line[0].duration_ms() < 60_000,
            "log={}",
            log.display()
        );

        let refused_line = completions(&refused_events, "daemon_request");
        assert_eq!(refused_line.len(), 1, "log={}", log.display());
        assert_eq!(
            refused_line[0].field("request"),
            Some("DeleteZfs"),
            "log={}",
            log.display()
        );
        assert_eq!(
            refused_line[0].field("outcome"),
            Some("daemon_error"),
            "a refusal is a completed round trip, reported as such; log={}",
            log.display()
        );
        refused_line[0].duration_ms();

        let unreachable_line = completions(&unreachable_events, "daemon_request");
        assert_eq!(unreachable_line.len(), 1, "log={}", log.display());
        assert_eq!(
            unreachable_line[0].field("outcome"),
            Some("transport_error"),
            "log={}",
            log.display()
        );
        assert!(
            !unreachable_line[0].require("error").is_empty(),
            "a transport failure must carry its cause; log={}",
            log.display()
        );
        unreachable_line[0].duration_ms();

        assert!(
            quiet_events.is_empty(),
            "per-request cost diagnostics must stay at debug; log={}",
            log.display()
        );
        assert!(quiet.is_err(), "log={}", log.display());
    }
}
