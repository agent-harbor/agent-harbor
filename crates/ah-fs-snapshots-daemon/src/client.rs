// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client library for communicating with the AH filesystem snapshots daemon.

use crate::types::{Request, Response};
use ssz::{Decode, Encode};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

pub use crate::types::{
    AgentfsFuseBackstore, AgentfsFuseMountRequest, AgentfsFuseState, AgentfsFuseStatusData,
    AgentfsHostFsBackstore, AgentfsInterposeMountHints, AgentfsInterposeMountRequest,
    AgentfsInterposeStatusData, AgentfsMaterializationMode, AgentfsRamDiskBackstore,
    MacosLaunchRequest, MacosLaunchResult,
};
use tracing::warn;

// Re-export workspace path utilities from the centralized location
pub use ah_domain_types::workspace::{
    DaemonPaths, detect_workspace_root, get_default_socket_paths, get_worktree_suffix, is_dev_mode,
    path_hash, workspace_identifier,
};

/// Default path to the daemon socket on Linux.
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

/// Get the platform-specific default mount point for AgentFS FUSE.
///
/// This is a convenience function that delegates to `DaemonPaths::default().mount_point()`.
///
/// In production mode, returns a well-known system path shared across all workspaces.
/// In dev mode (`AH_DEV_MODE=1`), returns a worktree-isolated path to prevent conflicts.
///
/// The path can be overridden via the `AGENTFS_FUSE_MOUNT_POINT` environment variable.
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
/// The path can be overridden via the `AGENTFS_FUSE_RUNTIME_DIR` environment variable.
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
    fallback_socket_paths: Vec<String>,
}

impl DaemonClient {
    /// Create a new daemon client with the default socket path.
    ///
    /// In dev mode, the preferred socket remains worktree-isolated. If that daemon is not
    /// reachable, requests fall back to the shared machine-wide daemon socket when present.
    pub fn new() -> Self {
        let mut socket_paths = get_default_socket_paths()
            .into_iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        let socket_path = socket_paths.first().cloned().unwrap_or_else(get_default_socket_path);
        let fallback_socket_paths = if socket_paths.len() > 1 {
            socket_paths.split_off(1)
        } else {
            Vec::new()
        };

        Self {
            socket_path,
            fallback_socket_paths,
        }
    }

    /// Create a new daemon client with a custom socket path.
    pub fn with_socket_path<P: AsRef<Path>>(socket_path: P) -> Self {
        Self {
            socket_path: socket_path.as_ref().to_string_lossy().to_string(),
            fallback_socket_paths: Vec::new(),
        }
    }

    fn candidate_socket_paths(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.socket_path.as_str())
            .chain(self.fallback_socket_paths.iter().map(std::string::String::as_str))
    }

    /// Check if the daemon socket exists.
    pub fn socket_exists(&self) -> bool {
        self.candidate_socket_paths().any(|socket_path| Path::new(socket_path).exists())
    }

    /// Send a request to the daemon and wait for a response.
    pub fn send_request(&self, request: Request) -> Result<Response, DaemonError> {
        self.send_request_with_fds(request, &[])
    }

    /// Send a request to the daemon, optionally attaching file descriptors via SCM_RIGHTS.
    pub fn send_request_with_fds(
        &self,
        request: Request,
        fds: &[std::os::unix::io::RawFd],
    ) -> Result<Response, DaemonError> {
        let mut last_connection_error = None;

        for (index, socket_path) in self.candidate_socket_paths().enumerate() {
            match self.send_request_to_socket_path(socket_path, &request, fds) {
                Ok(response) => {
                    if index > 0 {
                        warn!(
                            primary_socket = %self.socket_path,
                            fallback_socket = %socket_path,
                            "Primary daemon socket unavailable, using fallback socket"
                        );
                    }
                    return Ok(response);
                }
                Err(DaemonError::ConnectionError(err)) => {
                    last_connection_error = Some(err);
                }
                Err(err) => return Err(err),
            }
        }

        Err(DaemonError::ConnectionError(
            last_connection_error.unwrap_or_else(|| {
                format!("Failed to connect to daemon socket {}", self.socket_path)
            }),
        ))
    }

    fn send_request_to_socket_path(
        &self,
        socket_path: &str,
        request: &Request,
        fds: &[std::os::unix::io::RawFd],
    ) -> Result<Response, DaemonError> {
        use nix::sys::socket::{ControlMessage, MsgFlags, sendmsg};
        use std::io::IoSlice;
        use std::os::unix::io::AsRawFd;

        let stream = UnixStream::connect(socket_path).map_err(|e| {
            DaemonError::ConnectionError(format!(
                "Failed to connect to daemon socket {}: {}",
                socket_path, e
            ))
        })?;
        let mut stream = stream;

        // Encode request as SSZ bytes and hex
        let request_bytes = request.as_ssz_bytes();
        let request_hex = hex::encode(&request_bytes);

        // Send request
        if fds.is_empty() {
            stream.write_all(format!("{}\n", request_hex).as_bytes()).map_err(|e| {
                DaemonError::CommunicationError(format!("Failed to send request: {}", e))
            })?;
        } else {
            let wire = format!("{}\n", request_hex);
            let iov = [IoSlice::new(wire.as_bytes())];
            let cmsg = ControlMessage::ScmRights(fds);
            sendmsg::<()>(stream.as_raw_fd(), &iov, &[cmsg], MsgFlags::empty(), None).map_err(
                |e| DaemonError::CommunicationError(format!("Failed to send request: {}", e)),
            )?;
        }

        // Read response
        let mut reader = BufReader::new(stream);
        let mut response_line = String::new();

        reader.read_line(&mut response_line).map_err(|e| {
            DaemonError::CommunicationError(format!("Failed to read response: {}", e))
        })?;

        let response_hex = response_line.trim();

        // Decode hex to bytes, then SSZ to Response
        let response_bytes = hex::decode(response_hex).map_err(|e| {
            DaemonError::ProtocolError(format!("Failed to decode hex response: {}", e))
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

    /// Create a ZFS snapshot.
    pub fn snapshot_zfs(&self, source: &str, snapshot: &str) -> Result<(), DaemonError> {
        let response = self.send_request(Request::snapshot_zfs(
            source.to_string(),
            snapshot.to_string(),
        ))?;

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

    /// Clone a ZFS snapshot.
    pub fn clone_zfs(&self, snapshot: &str, clone: &str) -> Result<Option<String>, DaemonError> {
        let response =
            self.send_request(Request::clone_zfs(snapshot.to_string(), clone.to_string()))?;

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

    /// Delete a ZFS dataset.
    pub fn delete_zfs(&self, target: &str) -> Result<(), DaemonError> {
        let response = self.send_request(Request::delete_zfs(target.to_string()))?;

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

    /// Set the mountpoint on a ZFS dataset and mount it.
    ///
    /// This handles the case where a ZFS clone inherits `mountpoint=legacy` from its
    /// parent dataset. The daemon will:
    /// 1. Create the mount directory if it doesn't exist
    /// 2. Set the mountpoint property on the dataset
    /// 3. Mount the dataset if it's not already mounted
    ///
    /// Returns the mountpoint path on success.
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

    /// Unmount a ZFS dataset.
    ///
    /// This is used during cleanup to unmount clones before destroying them.
    /// If the dataset is not mounted, this succeeds silently.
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

    pub fn mount_agentfs_fuse(
        &self,
        request: AgentfsFuseMountRequest,
    ) -> Result<AgentfsFuseStatusData, DaemonError> {
        match self.send_request(Request::mount_agentfs_fuse(request))? {
            Response::AgentfsFuseStatus(status) => Ok(status),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentFS FUSE mount".to_string(),
            )),
        }
    }

    pub fn unmount_agentfs_fuse(&self) -> Result<(), DaemonError> {
        match self.send_request(Request::unmount_agentfs_fuse())? {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentFS FUSE unmount".to_string(),
            )),
        }
    }

    pub fn status_agentfs_fuse(&self) -> Result<AgentfsFuseStatusData, DaemonError> {
        match self.send_request(Request::status_agentfs_fuse())? {
            Response::AgentfsFuseStatus(status) => Ok(status),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentFS FUSE status".to_string(),
            )),
        }
    }

    pub fn mount_agentfs_interpose(
        &self,
        request: AgentfsInterposeMountRequest,
    ) -> Result<AgentfsInterposeStatusData, DaemonError> {
        self.mount_agentfs_interpose_internal(request, None)
    }

    pub fn mount_agentfs_interpose_with_hints(
        &self,
        request: AgentfsInterposeMountRequest,
        hints: AgentfsInterposeMountHints,
    ) -> Result<AgentfsInterposeStatusData, DaemonError> {
        self.mount_agentfs_interpose_internal(request, Some(hints))
    }

    fn mount_agentfs_interpose_internal(
        &self,
        request: AgentfsInterposeMountRequest,
        hints: Option<AgentfsInterposeMountHints>,
    ) -> Result<AgentfsInterposeStatusData, DaemonError> {
        if let Some(hints) = hints {
            match self.send_request(Request::mount_agentfs_interpose_with_hints(
                request.clone(),
                hints,
            )) {
                Ok(Response::AgentfsInterposeStatus(status)) => return Ok(status),
                Ok(Response::Error(msg)) => {
                    return Err(DaemonError::DaemonError(
                        String::from_utf8_lossy(&msg).to_string(),
                    ));
                }
                Ok(_) => {
                    return Err(DaemonError::ProtocolError(
                        "Unexpected response to AgentFS interpose mount".to_string(),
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

        match self.send_request(Request::mount_agentfs_interpose(request))? {
            Response::AgentfsInterposeStatus(status) => Ok(status),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentFS interpose mount".to_string(),
            )),
        }
    }

    pub fn unmount_agentfs_interpose(&self) -> Result<(), DaemonError> {
        match self.send_request(Request::unmount_agentfs_interpose())? {
            Response::Success(_) => Ok(()),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentFS interpose unmount".to_string(),
            )),
        }
    }

    pub fn status_agentfs_interpose(&self) -> Result<AgentfsInterposeStatusData, DaemonError> {
        match self.send_request(Request::status_agentfs_interpose())? {
            Response::AgentfsInterposeStatus(status) => Ok(status),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentFS interpose status".to_string(),
            )),
        }
    }

    /// macOS-only: request the daemon to launch a sandboxed process on our behalf.
    pub fn launch_agentfs_sandbox(
        &self,
        request: MacosLaunchRequest,
    ) -> Result<MacosLaunchResult, DaemonError> {
        match self.send_request(Request::LaunchAgentfsSandbox(request))? {
            Response::AgentfsLaunchResult(result) => Ok(result),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentFS macOS launch".to_string(),
            )),
        }
    }

    /// macOS-only: request the daemon to launch a sandboxed process on our behalf, passing FDs.
    pub fn launch_agentfs_sandbox_with_fds(
        &self,
        request: MacosLaunchRequest,
        fds: &[std::os::unix::io::RawFd],
    ) -> Result<MacosLaunchResult, DaemonError> {
        match self.send_request_with_fds(Request::LaunchAgentfsSandbox(request), fds)? {
            Response::AgentfsLaunchResult(result) => Ok(result),
            Response::Error(msg) => Err(DaemonError::DaemonError(
                String::from_utf8_lossy(&msg).to_string(),
            )),
            _ => Err(DaemonError::ProtocolError(
                "Unexpected response to AgentFS macOS launch".to_string(),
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
    #[error("Failed to connect to daemon: {0}")]
    ConnectionError(String),

    #[error("Communication error: {0}")]
    CommunicationError(String),

    #[error("Protocol error: {0}")]
    ProtocolError(String),

    #[error("Daemon error: {0}")]
    DaemonError(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use once_cell::sync::Lazy;
    use std::ffi::OsString;
    use std::os::unix::net::UnixListener;
    use std::sync::Mutex;
    use tempfile::tempdir;

    static ENV_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

    struct EnvGuard {
        vars: Vec<(&'static str, Option<OsString>)>,
    }

    impl EnvGuard {
        fn capture(keys: &[&'static str]) -> Self {
            Self {
                vars: keys.iter().map(|key| (*key, std::env::var_os(key))).collect(),
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.vars {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn spawn_ping_server(socket_path: &Path) -> std::thread::JoinHandle<()> {
        let socket_path = socket_path.to_path_buf();
        std::thread::spawn(move || {
            let listener = UnixListener::bind(&socket_path).expect("bind fallback socket");
            let (mut stream, _) = listener.accept().expect("accept client connection");
            let mut reader =
                BufReader::new(stream.try_clone().expect("clone accepted stream for reading"));
            let mut request_line = String::new();
            reader.read_line(&mut request_line).expect("read ping request");

            let request_bytes = hex::decode(request_line.trim()).expect("decode request hex");
            let request = Request::from_ssz_bytes(&request_bytes).expect("decode SSZ request");
            assert!(matches!(request, Request::Ping(_)));

            let response_hex = hex::encode(Response::success().as_ssz_bytes());
            stream
                .write_all(format!("{}\n", response_hex).as_bytes())
                .expect("write ping response");
        })
    }

    /// Verifies that DaemonClient uses default and overridden socket paths correctly.
    #[test]
    fn test_client_creation() {
        let _env_lock = ENV_LOCK.lock().expect("lock env");
        let _env_guard = EnvGuard::capture(&[
            "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
            "AH_DEV_MODE",
            "XDG_RUNTIME_DIR",
        ]);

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
        assert!(override_client.fallback_socket_paths.is_empty());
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
        assert!(
            dev_client.fallback_socket_paths.len() <= 1,
            "expected at most one shared fallback socket, got: {:?}",
            dev_client.fallback_socket_paths
        );
        std::env::remove_var("AH_DEV_MODE");
    }

    /// Verifies that the client falls back to the shared daemon socket when the
    /// preferred dev-mode worktree socket is unavailable.
    #[test]
    fn test_client_ping_falls_back_to_shared_socket_when_dev_socket_missing() {
        let _env_lock = ENV_LOCK.lock().expect("lock env");
        let _env_guard = EnvGuard::capture(&[
            "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
            "AH_DEV_MODE",
            "XDG_RUNTIME_DIR",
        ]);

        let runtime_dir = tempdir().expect("temp runtime dir");
        std::env::remove_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET");
        std::env::set_var("AH_DEV_MODE", "1");
        std::env::set_var("XDG_RUNTIME_DIR", runtime_dir.path());

        let socket_paths = get_default_socket_paths();
        if socket_paths.len() < 2 {
            return;
        }

        let preferred_socket = &socket_paths[0];
        let fallback_socket = &socket_paths[1];
        std::fs::create_dir_all(
            fallback_socket.parent().expect("fallback socket parent directory"),
        )
        .expect("create fallback socket directory");

        let server = spawn_ping_server(fallback_socket);
        let client = DaemonClient::new();

        assert_eq!(client.socket_path, preferred_socket.to_string_lossy());
        assert_eq!(
            client.fallback_socket_paths,
            vec![fallback_socket.to_string_lossy().to_string()]
        );
        assert!(
            !preferred_socket.exists(),
            "test expects the preferred dev socket to be absent"
        );
        assert!(
            client.socket_exists(),
            "fallback socket should make the daemon appear available"
        );
        client.ping().expect("client should fall back to the shared socket");

        server.join().expect("join ping server");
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
    }
}
