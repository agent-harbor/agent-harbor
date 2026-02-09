// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client library for communicating with the AH filesystem snapshots daemon.

use crate::types::{Request, Response};
use ssz::{Decode, Encode};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

pub use crate::types::{
    AgentfsFuseBackstore, AgentfsFuseMountRequest, AgentfsFuseState, AgentfsFuseStatusData,
    AgentfsHostFsBackstore, AgentfsInterposeMountHints, AgentfsInterposeMountRequest,
    AgentfsInterposeStatusData, AgentfsMaterializationMode, AgentfsRamDiskBackstore,
    MacosLaunchRequest, MacosLaunchResult,
};
use tracing::warn;

/// Default path to the daemon socket on Linux.
pub const DEFAULT_SOCKET_PATH: &str = "/tmp/agent-harbor/ah-fs-snapshots-daemon";

/// Detect the current git worktree root, if any.
///
/// Returns the absolute path to the git worktree root directory,
/// or None if not in a git repository.
fn detect_git_worktree_root() -> Option<PathBuf> {
    std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok().map(|s| PathBuf::from(s.trim())))
}

/// Generate a short hash from a path for use in directory names.
///
/// Uses a simple hash to create a compact, filesystem-safe identifier.
fn path_hash(path: &Path) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    let hash = hasher.finish();
    // Use first 8 hex chars for a reasonably unique but compact identifier
    format!("{:08x}", hash as u32)
}

/// Get the worktree-specific socket directory name, if running inside a git worktree.
///
/// Returns the worktree-specific suffix (e.g., "worktree-abcd1234") or None if not in a worktree.
fn get_worktree_suffix() -> Option<String> {
    detect_git_worktree_root().map(|root| format!("worktree-{}", path_hash(&root)))
}

/// Get the platform-specific default socket path for the daemon.
///
/// On macOS, the socket is located in the user's cache directory to avoid conflicts
/// with sandboxed processes. On Linux, it uses a traditional /tmp location or XDG runtime dir.
///
/// When running inside a git worktree, appends a worktree-specific suffix to ensure
/// socket isolation between worktrees. This prevents daemon conflicts when multiple
/// worktrees have their own daemon instances running.
///
/// The path can be overridden via the `AH_FS_SNAPSHOTS_DAEMON_SOCKET` environment variable.
pub fn get_default_socket_path() -> String {
    // Check for explicit override first - if set, use it directly without worktree isolation
    // (assumes the user knows what they're doing with explicit configuration)
    if let Ok(socket_path) = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET") {
        return socket_path;
    }

    // Get the worktree suffix if applicable
    let worktree_suffix = get_worktree_suffix();

    #[cfg(target_os = "macos")]
    {
        // On macOS, use ~/Library/Caches/agent-harbor/run/agentfsd/ah-fs-snapshots-daemon
        // This matches the path used by scripts/start-ah-fs-snapshots-daemon.sh
        if let Ok(home) = std::env::var("HOME") {
            let base = format!("{}/Library/Caches/agent-harbor/run/agentfsd", home);
            return if let Some(suffix) = worktree_suffix {
                format!("{}/{}/ah-fs-snapshots-daemon", base, suffix)
            } else {
                format!("{}/ah-fs-snapshots-daemon", base)
            };
        }
    }

    #[cfg(target_os = "linux")]
    {
        // On Linux, prefer XDG_RUNTIME_DIR if available
        if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
            let base = format!("{}/agentfsd", runtime_dir);
            return if let Some(suffix) = worktree_suffix {
                format!("{}/{}/ah-fs-snapshots-daemon", base, suffix)
            } else {
                format!("{}/ah-fs-snapshots-daemon", base)
            };
        }
    }

    // Fallback to hardcoded default (with worktree suffix if applicable)
    if let Some(suffix) = worktree_suffix {
        format!("/tmp/agent-harbor/{}/ah-fs-snapshots-daemon", suffix)
    } else {
        DEFAULT_SOCKET_PATH.to_string()
    }
}

/// Get the platform-specific default mount point for AgentFS FUSE.
///
/// On Linux, defaults to XDG_RUNTIME_DIR/agentfs (or /run/user/<uid>/agentfs).
/// On macOS, defaults to /tmp/agentfs-fuse.
///
/// When running inside a git worktree, appends a worktree-specific suffix to ensure
/// mount point isolation between worktrees. This prevents conflicts when multiple
/// worktrees have their own daemon instances running with separate FUSE mounts.
///
/// The path can be overridden via the `AGENTFS_FUSE_MOUNT_POINT` environment variable.
pub fn get_default_mount_point() -> String {
    // Check for explicit override first - if set, use it directly without worktree isolation
    if let Ok(mount_point) = std::env::var("AGENTFS_FUSE_MOUNT_POINT") {
        return mount_point;
    }

    // Get the worktree suffix if applicable
    let worktree_suffix = get_worktree_suffix();

    #[cfg(target_os = "macos")]
    {
        // On macOS, use /tmp/agentfs-fuse as the default mount point
        let base = "/tmp/agentfs-fuse";
        return if let Some(suffix) = worktree_suffix {
            format!("{}-{}", base, suffix)
        } else {
            base.to_string()
        };
    }

    #[cfg(target_os = "linux")]
    {
        // On Linux, prefer XDG_RUNTIME_DIR if available
        if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
            return if let Some(suffix) = worktree_suffix {
                format!("{}/agentfs-{}", runtime_dir, suffix)
            } else {
                format!("{}/agentfs", runtime_dir)
            };
        }

        // Fall back to /run/user/<uid>/agentfs
        let uid = unsafe { libc::geteuid() };
        return if let Some(suffix) = worktree_suffix {
            format!("/run/user/{}/agentfs-{}", uid, suffix)
        } else {
            format!("/run/user/{}/agentfs", uid)
        };
    }

    // Unreachable on supported platforms, but needed for compilation
    #[allow(unreachable_code)]
    {
        if let Some(suffix) = worktree_suffix {
            format!("/tmp/agentfs-{}", suffix)
        } else {
            "/tmp/agentfs".to_string()
        }
    }
}

/// Client for communicating with the filesystem snapshots daemon.
#[derive(Clone, Debug)]
pub struct DaemonClient {
    socket_path: String,
}

impl DaemonClient {
    /// Create a new daemon client with the default socket path.
    pub fn new() -> Self {
        Self {
            socket_path: get_default_socket_path(),
        }
    }

    /// Create a new daemon client with a custom socket path.
    pub fn with_socket_path<P: AsRef<Path>>(socket_path: P) -> Self {
        Self {
            socket_path: socket_path.as_ref().to_string_lossy().to_string(),
        }
    }

    /// Check if the daemon socket exists.
    pub fn socket_exists(&self) -> bool {
        Path::new(&self.socket_path).exists()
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
        use nix::sys::socket::{ControlMessage, MsgFlags, sendmsg};
        use std::io::IoSlice;
        use std::os::unix::io::AsRawFd;

        let stream = UnixStream::connect(&self.socket_path).map_err(|e| {
            DaemonError::ConnectionError(format!(
                "Failed to connect to daemon socket {}: {}",
                self.socket_path, e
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
    pub fn snapshot_btrfs(&self, source: &str, destination: &str) -> Result<(), DaemonError> {
        let response = self.send_request(Request::snapshot_btrfs(
            source.to_string(),
            destination.to_string(),
        ))?;

        match response {
            Response::Success(_) => Ok(()),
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

    /// Verifies that DaemonClient uses default and overridden socket paths correctly.
    #[test]
    fn test_client_creation() {
        std::env::remove_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET");
        std::env::remove_var("XDG_RUNTIME_DIR");
        std::env::remove_var("HOME");

        let client = DaemonClient::new();
        // When running in a git worktree (like during tests), the socket path includes
        // a worktree-specific suffix. Otherwise, it falls back to DEFAULT_SOCKET_PATH.
        // The path should always start with /tmp/agent-harbor/ and end with
        // /ah-fs-snapshots-daemon
        assert!(
            client.socket_path.starts_with("/tmp/agent-harbor/"),
            "socket path should start with /tmp/agent-harbor/, got: {}",
            client.socket_path
        );
        assert!(
            client.socket_path.ends_with("/ah-fs-snapshots-daemon")
                || client.socket_path == DEFAULT_SOCKET_PATH,
            "socket path should end with /ah-fs-snapshots-daemon, got: {}",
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
