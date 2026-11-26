// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! High-level client for interacting with the AgentHarborFS daemon.
//!
//! This crate wraps the low-level SSZ-based RPC protocol exposed by the
//! AgentHarborFS daemon and provides a convenient API for other components (such as
//! the interpose shim or filesystem snapshot providers) to establish a
//! handshake and issue requests.

use agentharborfs_daemon::{
    AllowlistInfo, HandshakeData, HandshakeMessage, ProcessInfo, ShimInfo, decode_ssz_message,
    encode_ssz_message,
};
use agentharborfs_proto::{
    BranchCreateResponse, BranchGenesisInfo, BranchInfo as ProtoBranchInfo, BranchListResponse,
    BranchListWithGenesisResponse, CloseSessionResponse, Request, Response, SnapshotCreateResponse,
    SnapshotExportReleaseResponse, SnapshotExportResponse, SnapshotGenesisInfo,
    SnapshotInfo as ProtoSnapshotInfo, SnapshotInfoResponse, SnapshotListResponse,
    SnapshotListWithGenesisResponse,
};
use anyhow::{Context, Result, anyhow};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tracing::debug;

#[cfg(windows)]
use agentharborfs_daemon::named_pipe::SyncNamedPipeStream;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(not(any(unix, windows)))]
type UnixStream = std::net::TcpStream;

/// Configuration describing how a client should identify itself to the daemon.
#[derive(Clone, Debug)]
pub struct ClientConfig {
    handshake_version: String,
    shim_name: String,
    crate_version: String,
    features: Vec<String>,
    process: ProcessConfig,
    allowlist: Option<AllowlistConfig>,
    session_id: String,
    // Timeouts are consulted only in the Unix connect path; the Windows
    // SyncNamedPipeStream implementation does not surface per-op timeouts yet.
    #[cfg_attr(not(unix), allow(dead_code))]
    read_timeout: Option<Duration>,
    #[cfg_attr(not(unix), allow(dead_code))]
    write_timeout: Option<Duration>,
}

impl ClientConfig {
    /// Start building configuration for a client.
    pub fn builder(
        shim_name: impl Into<String>,
        crate_version: impl Into<String>,
    ) -> ClientConfigBuilder {
        ClientConfigBuilder {
            handshake_version: Some("1".to_string()),
            shim_name: Some(shim_name.into()),
            crate_version: Some(crate_version.into()),
            features: Vec::new(),
            process: None,
            allowlist: None,
            session_id: None,
            read_timeout: None,
            write_timeout: None,
        }
    }
}

/// Builder for [`ClientConfig`].
pub struct ClientConfigBuilder {
    handshake_version: Option<String>,
    shim_name: Option<String>,
    crate_version: Option<String>,
    features: Vec<String>,
    process: Option<ProcessConfig>,
    allowlist: Option<AllowlistConfig>,
    session_id: Option<String>,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
}

impl ClientConfigBuilder {
    /// Override the handshake protocol version (defaults to `1`).
    pub fn handshake_version(mut self, version: impl Into<String>) -> Self {
        self.handshake_version = Some(version.into());
        self
    }

    /// Add a single feature string advertised in the handshake.
    pub fn feature(mut self, feature: impl Into<String>) -> Self {
        self.features.push(feature.into());
        self
    }

    /// Replace the feature list with the provided entries.
    pub fn features<I, S>(mut self, features: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.features = features.into_iter().map(Into::into).collect();
        self
    }

    /// Provide explicit process metadata used during the handshake.
    pub fn process(mut self, process: ProcessConfig) -> Self {
        self.process = Some(process);
        self
    }

    /// Provide allowlist metadata used during the handshake.
    pub fn allowlist(mut self, allowlist: AllowlistConfig) -> Self {
        self.allowlist = Some(allowlist);
        self
    }

    /// Set the read timeout applied to the underlying socket.
    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = Some(timeout);
        self
    }

    /// Set the write timeout applied to the underlying socket.
    pub fn write_timeout(mut self, timeout: Duration) -> Self {
        self.write_timeout = Some(timeout);
        self
    }

    /// Finalise the configuration.
    pub fn build(self) -> Result<ClientConfig> {
        let handshake_version =
            self.handshake_version.ok_or_else(|| anyhow!("handshake version missing"))?;
        let shim_name = self.shim_name.ok_or_else(|| anyhow!("shim name missing"))?;
        let crate_version = self.crate_version.ok_or_else(|| anyhow!("crate version missing"))?;

        let process = match self.process {
            Some(process) => process,
            None => ProcessConfig::current_process()
                .context("failed to gather current process metadata")?,
        };

        let session_id = self.session_id.unwrap_or_else(ah_logging::correlation_id);

        Ok(ClientConfig {
            handshake_version,
            shim_name,
            crate_version,
            features: self.features,
            process,
            allowlist: self.allowlist,
            session_id,
            read_timeout: self.read_timeout,
            write_timeout: self.write_timeout,
        })
    }
}

/// Allowlist metadata advertised during handshake.
#[derive(Clone, Debug)]
pub struct AllowlistConfig {
    pub matched_entry: Option<String>,
    pub configured_entries: Option<Vec<String>>,
}

impl AllowlistConfig {
    pub fn new(matched_entry: Option<String>, configured_entries: Option<Vec<String>>) -> Self {
        Self {
            matched_entry,
            configured_entries,
        }
    }
}

/// Process metadata used during handshake.
#[derive(Clone, Debug)]
pub struct ProcessConfig {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub gid: u32,
    pub exe_path: String,
    pub exe_name: String,
}

impl ProcessConfig {
    pub fn new(
        pid: u32,
        ppid: u32,
        uid: u32,
        gid: u32,
        exe_path: impl Into<String>,
        exe_name: impl Into<String>,
    ) -> Self {
        Self {
            pid,
            ppid,
            uid,
            gid,
            exe_path: exe_path.into(),
            exe_name: exe_name.into(),
        }
    }

    pub fn current_process() -> Result<Self> {
        let pid = std::process::id();
        #[cfg(unix)]
        let ppid = unsafe { libc::getppid() as u32 };
        #[cfg(not(unix))]
        let ppid = 0;
        #[cfg(unix)]
        let uid = unsafe { libc::geteuid() as u32 };
        #[cfg(not(unix))]
        let uid = 0;
        #[cfg(unix)]
        let gid = unsafe { libc::getegid() as u32 };
        #[cfg(not(unix))]
        let gid = 0;

        let exe_path = std::env::current_exe()
            .or_else(|_| {
                // Fallback to /proc/self/exe if available.
                let fallback = PathBuf::from("/proc/self/exe");
                if fallback.exists() {
                    fs::read_link(&fallback)
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "unable to determine current executable",
                    ))
                }
            })
            .context("failed to resolve current executable path")?;

        let exe_name = exe_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow!("current executable name not valid UTF-8"))?
            .to_string();

        Ok(Self {
            pid,
            ppid,
            uid,
            gid,
            exe_path: exe_path.display().to_string(),
            exe_name,
        })
    }
}

/// Handshake connection to the AgentHarborFS daemon.
pub struct AgentHarborFsClient {
    #[cfg(unix)]
    stream: UnixStream,
    #[cfg(windows)]
    stream: SyncNamedPipeStream,
    #[cfg(not(any(unix, windows)))]
    stream: UnixStream,
    handshake_ack: Vec<u8>,
}

impl AgentHarborFsClient {
    /// Establish a handshake and return a ready-to-use client.
    pub fn connect(socket_path: &Path, config: &ClientConfig) -> Result<Self> {
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (socket_path, config);
            return Err(anyhow!(
                "AgentHarborFsClient::connect is not implemented on this platform yet"
            ));
        }

        #[cfg(unix)]
        let mut stream = {
            let socket_display = socket_path.display();
            let stream = UnixStream::connect(socket_path)
                .with_context(|| format!("failed to connect to {}", socket_display))?;

            if let Some(timeout) = config.read_timeout {
                stream
                    .set_read_timeout(Some(timeout))
                    .with_context(|| format!("failed to set read timeout on {}", socket_display))?;
            }
            if let Some(timeout) = config.write_timeout {
                stream.set_write_timeout(Some(timeout)).with_context(|| {
                    format!("failed to set write timeout on {}", socket_display)
                })?;
            }
            stream
        };

        #[cfg(windows)]
        let mut stream = {
            let pipe_name = ah_ipc::to_pipe_name(socket_path);
            SyncNamedPipeStream::connect(&pipe_name)
                .with_context(|| format!("failed to connect to named pipe {}", pipe_name))?
        };

        let socket_display = socket_path.display();
        let handshake = build_handshake(config)?;
        let handshake_bytes = encode_ssz_message(&handshake);
        let handshake_len = handshake_bytes.len() as u32;

        stream
            .write_all(&handshake_len.to_le_bytes())
            .and_then(|_| stream.write_all(&handshake_bytes))
            .with_context(|| format!("failed to send handshake to {}", socket_display))?;

        let mut ack_buf = vec![0u8; 1024];
        let ack_len = stream.read(&mut ack_buf).with_context(|| {
            format!(
                "failed to read handshake acknowledgement from {}",
                socket_display
            )
        })?;
        ack_buf.truncate(ack_len);

        Ok(Self {
            stream,
            handshake_ack: ack_buf,
        })
    }

    /// Raw access to the underlying socket (consumes the client).
    #[cfg(unix)]
    pub fn into_stream(self) -> UnixStream {
        self.stream
    }

    /// Raw access to the underlying pipe stream (consumes the client).
    #[cfg(windows)]
    pub fn into_stream(self) -> SyncNamedPipeStream {
        self.stream
    }

    /// Returns the raw acknowledgement bytes received after the handshake.
    pub fn handshake_ack(&self) -> &[u8] {
        &self.handshake_ack
    }

    /// Send a raw request and decode the corresponding response.
    pub fn send_request(&mut self, request: Request) -> Result<Response> {
        let request_bytes = encode_ssz_message(&request);
        let request_len = request_bytes.len() as u32;

        let debug = std::env::var("AGENTHARBORFS_CLIENT_DEBUG").is_ok();
        if debug {
            debug!(
                ?request,
                bytes = request_bytes.len(),
                "AgentHarborFsClient: sending request"
            );
        }

        self.stream
            .write_all(&request_len.to_le_bytes())
            .and_then(|_| self.stream.write_all(&request_bytes))
            .context("failed to send AgentHarborFS request")?;

        if debug {
            debug!("AgentHarborFsClient: request dispatched, waiting for response len");
        }

        let mut len_buf = [0u8; 4];
        self.stream
            .read_exact(&mut len_buf)
            .context("failed to read AgentHarborFS response length")?;
        if debug {
            debug!(
                len = u32::from_le_bytes(len_buf),
                "AgentHarborFsClient: response length header ok"
            );
        }
        let response_len = u32::from_le_bytes(len_buf) as usize;
        let mut response_buf = vec![0u8; response_len];
        self.stream
            .read_exact(&mut response_buf)
            .context("failed to read AgentHarborFS response payload")?;
        if debug {
            debug!(
                bytes = response_len,
                "AgentHarborFsClient: response payload read"
            );
        }

        decode_ssz_message(&response_buf)
            .map_err(|err| anyhow!("failed to decode AgentHarborFS response: {:?}", err))
    }

    /// Create a snapshot via the daemon.
    ///
    /// When `branch_id` is `Some`, the snapshot captures the state of that
    /// specific branch. When `None`, the daemon snapshots the caller's own
    /// branch: the branch this process is bound to under interpose, or the
    /// default branch when it is not bound. A process bound to a branch may
    /// name only a branch in its own scope (`outside_branch_scope`
    /// otherwise).
    pub fn snapshot_create(
        &mut self,
        name: Option<String>,
        branch_id: Option<String>,
    ) -> Result<SnapshotRecord> {
        let response = self.send_request(Request::snapshot_create(name, branch_id))?;
        match response {
            Response::SnapshotCreate(SnapshotCreateResponse { snapshot }) => {
                Ok(SnapshotRecord::from_proto(snapshot))
            }
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS snapshot_create failed: {}",
                String::from_utf8_lossy(&err.error)
            )),
            other => Err(anyhow!(
                "unexpected response for snapshot_create: {:?}",
                other
            )),
        }
    }

    /// List snapshots from the daemon, each with the branch it was taken of
    /// and its orphan flag.
    ///
    /// It asks at version 2 (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`
    /// § Versioning). A daemon that predates version 2 answers the version-1
    /// list, whose records carry no genesis facts
    /// ([`SnapshotRecord::genesis_reported`] is `false`).
    pub fn snapshot_list(&mut self) -> Result<Vec<SnapshotRecord>> {
        let response = self.send_request(Request::snapshot_list_with_genesis())?;
        match response {
            Response::SnapshotListWithGenesis(SnapshotListWithGenesisResponse { snapshots }) => {
                Ok(snapshots.into_iter().map(SnapshotRecord::from_genesis).collect())
            }
            Response::SnapshotList(SnapshotListResponse { snapshots }) => {
                Ok(snapshots.into_iter().map(SnapshotRecord::from_proto).collect())
            }
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS snapshot_list failed: {}",
                String::from_utf8_lossy(&err.error)
            )),
            other => Err(anyhow!(
                "unexpected response for snapshot_list: {:?}",
                other
            )),
        }
    }

    /// Export an existing snapshot as a read-only filesystem view that the caller can mount.
    ///
    /// The AgentHarborFS daemon materialises the snapshot into a temporary directory and returns both
    /// the export path and an opaque cleanup token. Call [`snapshot_export_release`] once the
    /// caller is finished with the exported view so the daemon can tear it down promptly.
    ///
    /// # Arguments
    /// * `snapshot_id` - The snapshot ID to export
    /// * `export_path` - Optional subtree path to export. If Some, only exports the contents
    ///   under that path. If None, exports the entire snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if the daemon rejects the request or if the response cannot be decoded.
    pub fn snapshot_export(
        &mut self,
        snapshot_id: &str,
        export_path: Option<&str>,
    ) -> Result<SnapshotExportRecord> {
        let response = self.send_request(Request::snapshot_export(
            snapshot_id.to_string(),
            export_path.map(|p| p.to_string()),
        ))?;
        match response {
            Response::SnapshotExport(SnapshotExportResponse {
                path,
                cleanup_token,
            }) => {
                let path_str = String::from_utf8(path)
                    .map_err(|err| anyhow!("invalid UTF-8 path from snapshot_export: {:?}", err))?;
                let token_str = String::from_utf8(cleanup_token).map_err(|err| {
                    anyhow!(
                        "invalid UTF-8 cleanup token from snapshot_export: {:?}",
                        err
                    )
                })?;
                Ok(SnapshotExportRecord {
                    path: PathBuf::from(path_str),
                    cleanup_token: token_str,
                })
            }
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS snapshot_export failed: {}",
                String::from_utf8_lossy(&err.error)
            )),
            other => Err(anyhow!(
                "unexpected response for snapshot_export: {:?}",
                other
            )),
        }
    }

    /// Release a previously exported snapshot view.
    ///
    /// Passing the cleanup token returned by [`snapshot_export`] allows the daemon to delete the
    /// temporary export directory and associated resources. Calling this method more than once
    /// with the same token is harmless; the daemon returns an error if the token is unknown.
    ///
    /// # Errors
    ///
    /// Returns an error if the daemon reports a failure or if the returned token mismatches the
    /// provided one.
    pub fn snapshot_export_release(&mut self, cleanup_token: &str) -> Result<()> {
        let response =
            self.send_request(Request::snapshot_export_release(cleanup_token.to_string()))?;
        validate_snapshot_export_release_response(response, cleanup_token)
    }

    /// Create a branch from an existing snapshot.
    pub fn branch_create(
        &mut self,
        from_snapshot: &str,
        name: Option<String>,
    ) -> Result<BranchRecord> {
        let response =
            self.send_request(Request::branch_create(from_snapshot.to_string(), name))?;
        match response {
            Response::BranchCreate(BranchCreateResponse {
                branch,
                cleanup_token,
            }) => Ok(BranchRecord::from_proto(branch, cleanup_token)),
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS branch_create failed: {}",
                String::from_utf8_lossy(&err.error)
            )),
            other => Err(anyhow!(
                "unexpected response for branch_create: {:?}",
                other
            )),
        }
    }

    /// Create a branch with a fresh empty upper-VFS root.
    ///
    /// Unlike `branch_create`, this does not clone any state from an
    /// existing snapshot. Reads from the new branch fall through to the
    /// overlay's `lower_root`; writes accumulate in the branch's own
    /// upper. This is the right primitive for interpose-mode workspace
    /// preparation — it guarantees the new session can't inherit ghost
    /// upper-VFS entries from a previously-polluted default branch.
    pub fn branch_create_blank(&mut self, name: Option<String>) -> Result<BranchRecord> {
        self.branch_create_blank_with_policy_json(name, None)
    }

    /// Create a fresh blank branch and attach serialized per-branch path policy.
    pub fn branch_create_blank_with_policy_json(
        &mut self,
        name: Option<String>,
        path_policy_json: Option<Vec<u8>>,
    ) -> Result<BranchRecord> {
        let response = self.send_request(Request::branch_create_with_prefix_and_policy(
            String::new(),
            name,
            None,
            path_policy_json,
        ))?;
        match response {
            Response::BranchCreate(BranchCreateResponse {
                branch,
                cleanup_token,
            }) => Ok(BranchRecord::from_proto(branch, cleanup_token)),
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS branch_create_blank failed: {}",
                String::from_utf8_lossy(&err.error)
            )),
            other => Err(anyhow!(
                "unexpected response for branch_create_blank: {:?}",
                other
            )),
        }
    }

    /// List branches from the daemon, each with its genesis parent.
    ///
    /// It asks at version 2, as [`Self::snapshot_list`] does; from a daemon
    /// that predates it every record's `parent_branch` is `None` and
    /// [`BranchRecord::genesis_reported`] is `false`.
    pub fn branch_list(&mut self) -> Result<Vec<BranchRecord>> {
        let response = self.send_request(Request::branch_list_with_genesis())?;
        match response {
            Response::BranchListWithGenesis(BranchListWithGenesisResponse { branches }) => {
                Ok(branches.into_iter().map(BranchRecord::from_genesis).collect())
            }
            Response::BranchList(BranchListResponse { branches }) => Ok(branches
                .into_iter()
                .map(|branch| BranchRecord::from_proto(branch, None))
                .collect()),
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS branch_list failed: {}",
                String::from_utf8_lossy(&err.error)
            )),
            other => Err(anyhow!("unexpected response for branch_list: {:?}", other)),
        }
    }

    /// Bind a process to a branch (interpose mode only).
    pub fn branch_bind(&mut self, branch: &str, pid: Option<u32>) -> Result<()> {
        let response = self.send_request(Request::branch_bind(branch.to_string(), pid))?;
        match response {
            Response::BranchBind(_) => Ok(()),
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS branch_bind failed: {}",
                String::from_utf8_lossy(&err.error)
            )),
            other => Err(anyhow!("unexpected response for branch_bind: {:?}", other)),
        }
    }

    /// Delete `branch` (`branch.delete`), returning the bytes reclaimed.
    ///
    /// Only that branch is deleted: branches made from its snapshots stay
    /// (`specs/CLI/snapshot.md` § `delete`). Without `force` the daemon
    /// refuses (`EBUSY`) while a live process is bound to it. On a bound
    /// connection only a strict descendant of the caller's branch may be
    /// deleted (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`
    /// § Bound control channels).
    pub fn branch_delete(&mut self, branch: &str, force: bool) -> Result<u64> {
        let response = self.send_request(Request::branch_delete(branch.to_string(), force))?;
        match response {
            Response::BranchDelete(reply) => Ok(reply.bytes_reclaimed),
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS branch_delete failed: {}{}",
                String::from_utf8_lossy(&err.error),
                err.code.map(|code| format!(" (code {code})")).unwrap_or_default()
            )),
            other => Err(anyhow!(
                "unexpected response for branch_delete: {:?}",
                other
            )),
        }
    }

    /// Delete `snapshot` (`snapshot.delete`), returning the bytes reclaimed.
    ///
    /// The server refuses with `EBUSY` (16) while a live branch was made from
    /// the snapshot; the error then names the code, so a caller can tell
    /// "still in use" from any other failure. A snapshot the server does not
    /// hold is deleted already: the reply succeeds with nothing reclaimed. A
    /// server that predates the request answers it as unsupported.
    pub fn snapshot_delete(&mut self, snapshot: &str) -> Result<u64> {
        let response = self.send_request(Request::snapshot_delete(snapshot.to_string()))?;
        match response {
            Response::SnapshotDelete(reply) => Ok(reply.bytes_reclaimed),
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS snapshot_delete failed: {}{}",
                String::from_utf8_lossy(&err.error),
                err.code.map(|code| format!(" (code {code})")).unwrap_or_default()
            )),
            other => Err(anyhow!(
                "unexpected response for snapshot_delete: {:?}",
                other
            )),
        }
    }

    /// The scoped endpoint of `branch` (`branch.endpoint`): a socket on
    /// which every connection is bound to `branch`'s scope. A launcher asks
    /// for it before it starts a hosted session and gives the session that
    /// path as its daemon socket.
    pub fn branch_endpoint(&mut self, branch: &str) -> Result<PathBuf> {
        let response = self.send_request(Request::branch_endpoint(branch.to_string()))?;
        match response {
            Response::BranchEndpoint(reply) => Ok(PathBuf::from(
                String::from_utf8_lossy(&reply.path).into_owned(),
            )),
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS branch_endpoint failed: {}",
                String::from_utf8_lossy(&err.error)
            )),
            other => Err(anyhow!(
                "unexpected response for branch_endpoint: {:?}",
                other
            )),
        }
    }

    /// Close a sandbox session — tell the daemon to drop the
    /// session's branch and any per-session resources before the
    /// launcher unmounts the workspace (Milestone 1 — Stage-A
    /// close-session, 2026-06-01).
    ///
    /// The `cleanup_token` is the daemon-recognized opaque session
    /// identifier.  In Stage A it MUST be the session's branch ID
    /// encoded as 16 hex characters (see `BranchId::Display` in
    /// `agentharborfs-core`); the daemon parses the bytes as a `BranchId`
    /// and drops the branch via `FsCore::drop_branch_with_hook`.
    ///
    /// The call is idempotent — re-issuing it with the same token,
    /// or with a token the daemon has never seen, returns success.
    /// This makes the teardown survive daemon restarts and partial-
    /// failure retries from the launcher side.
    /// Query per-snapshot byte counters from the daemon (Milestone 3
    /// — AgentHarborFS-FUSE per-snapshot byte counter, 2026-06-01).
    ///
    /// Returns `(used_bytes, referenced_bytes)`:
    ///   * `used_bytes` — bytes that would be reclaimed if this
    ///     snapshot were destroyed (this snapshot is the sole
    ///     referrer for its content).
    ///   * `referenced_bytes` — total content reachable from the
    ///     snapshot root (regardless of sharing).
    ///
    /// The `snapshot_id` is the snapshot's hex-encoded ID (the
    /// 32-character form returned by `snapshot_create`).  Used by
    /// `ah-fs-snapshots::AgentHarborFsProvider::snapshot_usage` for
    /// FUSE-backed sessions; interpose-mode sessions are
    /// metadata-only and never invoke this RPC.
    pub fn snapshot_info(&mut self, snapshot_id: &str) -> Result<SnapshotInfo> {
        let response = self.send_request(Request::snapshot_info(snapshot_id.to_string()))?;
        match response {
            Response::SnapshotInfo(SnapshotInfoResponse {
                used_bytes,
                referenced_bytes,
            }) => Ok(SnapshotInfo {
                used_bytes,
                referenced_bytes,
            }),
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS snapshot_info failed: {}",
                String::from_utf8_lossy(&err.error)
            )),
            other => Err(anyhow!(
                "unexpected response for snapshot_info: {:?}",
                other
            )),
        }
    }

    pub fn close_session(&mut self, cleanup_token: &str) -> Result<()> {
        let response = self.send_request(Request::close_session(cleanup_token.to_string()))?;
        match response {
            Response::CloseSession(CloseSessionResponse {
                cleanup_token: returned,
            }) => {
                if let Ok(token) = String::from_utf8(returned.clone()) {
                    if token != cleanup_token {
                        return Err(anyhow!(
                            "AgentHarborFS close_session returned mismatched token (expected {}, got {})",
                            cleanup_token,
                            token
                        ));
                    }
                }
                Ok(())
            }
            Response::Error(err) => Err(anyhow!(
                "AgentHarborFS close_session failed: {}",
                String::from_utf8_lossy(&err.error)
            )),
            other => Err(anyhow!(
                "unexpected response for close_session: {:?}",
                other
            )),
        }
    }
}

/// Snapshot metadata returned by the client.
#[derive(Clone, Debug)]
pub struct SnapshotRecord {
    pub id: String,
    pub name: Option<String>,
    /// The branch the snapshot was taken of; `None` for the lower layer, or
    /// when the daemon did not report it.
    pub source_branch: Option<String>,
    /// The source branch was deleted and the snapshot remains as an orphan.
    pub orphaned: bool,
    /// Whether the daemon reported the genesis facts above (a daemon that
    /// predates version 2 of `snapshot.list` does not).
    pub genesis_reported: bool,
}

/// Per-snapshot disk-cost figures returned by
/// [`AgentHarborFsClient::snapshot_info`] (Milestone 3 — AgentHarborFS-FUSE
/// per-snapshot byte counter, 2026-06-01).
///
/// `used_bytes` is the unique-to-this-snapshot delta (what would
/// be reclaimed if this snapshot were destroyed).
/// `referenced_bytes` is the total content reachable through the
/// snapshot root.  See the doc-comment on
/// `agentharborfs_proto::Response::SnapshotInfo` for the precise
/// computation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub used_bytes: u64,
    pub referenced_bytes: u64,
}

/// Information about an exported snapshot mount.
///
/// Instances of this type are produced by [`AgentHarborFsClient::snapshot_export`]. Use the
/// `cleanup_token` with [`AgentHarborFsClient::snapshot_export_release`] when the read-only export is no
/// longer needed.
pub struct SnapshotExportRecord {
    /// Filesystem path containing the exported read-only snapshot view.
    pub path: PathBuf,
    /// Token that must be supplied to release the exported resources.
    pub cleanup_token: String,
}

impl SnapshotRecord {
    fn from_proto(proto: ProtoSnapshotInfo) -> Self {
        Self {
            id: bytes_to_string(proto.id),
            name: proto.name.map(bytes_to_string),
            source_branch: None,
            orphaned: false,
            genesis_reported: false,
        }
    }

    fn from_genesis(proto: SnapshotGenesisInfo) -> Self {
        Self {
            id: bytes_to_string(proto.id),
            name: proto.name.map(bytes_to_string),
            source_branch: Some(bytes_to_string(proto.source_branch)).filter(|s| !s.is_empty()),
            orphaned: proto.orphaned,
            genesis_reported: true,
        }
    }
}

/// Branch metadata returned by the client.
#[derive(Clone, Debug)]
pub struct BranchRecord {
    pub id: String,
    pub parent: Option<String>,
    /// The branch's genesis parent, when it has one; it may be deleted.
    /// `None` also when the daemon did not report it.
    pub parent_branch: Option<String>,
    pub name: Option<String>,
    pub cleanup_token: Option<String>,
    /// Whether the daemon reported `parent_branch` (`branch.list` at
    /// version 2; neither `branch.create` nor an older daemon does).
    pub genesis_reported: bool,
}

impl BranchRecord {
    fn from_proto(proto: ProtoBranchInfo, cleanup_token: Option<Vec<u8>>) -> Self {
        Self {
            id: bytes_to_string(proto.id),
            parent: Some(bytes_to_string(proto.parent)).filter(|s| !s.is_empty()),
            parent_branch: None,
            name: proto.name.map(bytes_to_string),
            cleanup_token: cleanup_token.map(bytes_to_string),
            genesis_reported: false,
        }
    }

    fn from_genesis(proto: BranchGenesisInfo) -> Self {
        Self {
            id: bytes_to_string(proto.id),
            parent: Some(bytes_to_string(proto.parent)).filter(|s| !s.is_empty()),
            parent_branch: Some(bytes_to_string(proto.parent_branch)).filter(|s| !s.is_empty()),
            name: proto.name.map(bytes_to_string),
            cleanup_token: None,
            genesis_reported: true,
        }
    }
}

fn build_handshake(config: &ClientConfig) -> Result<HandshakeMessage> {
    let allowlist = config
        .allowlist
        .as_ref()
        .map(|allow| AllowlistInfo {
            matched_entry: allow.matched_entry.clone().map(|s| s.into_bytes()),
            configured_entries: allow
                .configured_entries
                .clone()
                .map(|entries| entries.into_iter().map(|entry| entry.into_bytes()).collect()),
        })
        .unwrap_or_default();

    let timestamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        .to_string()
        .into_bytes();

    Ok(HandshakeMessage::Handshake(HandshakeData {
        version: config.handshake_version.as_bytes().to_vec(),
        shim: ShimInfo {
            name: config.shim_name.as_bytes().to_vec(),
            crate_version: config.crate_version.as_bytes().to_vec(),
            features: config.features.iter().map(|feature| feature.as_bytes().to_vec()).collect(),
        },
        process: ProcessInfo {
            pid: config.process.pid,
            ppid: config.process.ppid,
            uid: config.process.uid,
            gid: config.process.gid,
            exe_path: config.process.exe_path.as_bytes().to_vec(),
            exe_name: config.process.exe_name.as_bytes().to_vec(),
        },
        allowlist,
        timestamp,
        session_id: config.session_id.as_bytes().to_vec(),
    }))
}

fn bytes_to_string(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes.clone())
        .unwrap_or_else(|_| bytes.into_iter().map(|b| format!("{:02x}", b)).collect::<String>())
}

fn validate_snapshot_export_release_response(
    response: Response,
    cleanup_token: &str,
) -> Result<()> {
    match response {
        Response::SnapshotExportRelease(SnapshotExportReleaseResponse {
            cleanup_token: returned,
        }) => {
            if let Ok(token) = String::from_utf8(returned.clone()) {
                if token != cleanup_token {
                    return Err(anyhow!(
                        "AgentHarborFS snapshot_export_release returned mismatched cleanup token"
                    ));
                }
            }
            Ok(())
        }
        Response::Error(err) => Err(anyhow!(
            "AgentHarborFS snapshot_export_release failed: {}",
            String::from_utf8_lossy(&err.error)
        )),
        other => Err(anyhow!(
            "unexpected response for snapshot_export_release: {:?}",
            other
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn snapshot_export_release_mismatched_response_redacts_tokens() {
        let log_path = create_test_log("snapshot-export-release-mismatch-redacts-tokens");
        let expected = "agentharborfs-export-expected-secret-token";
        let returned = "agentharborfs-export-returned-secret-token";

        let err = validate_snapshot_export_release_response(
            Response::snapshot_export_release(returned.to_string()),
            expected,
        )
        .expect_err("mismatched cleanup token should fail");

        fs::write(&log_path, format!("error={err}\n"))
            .expect("write agentharborfs-client test log");
        let log_size = fs::metadata(&log_path).map(|meta| meta.len()).unwrap_or(0);

        assert!(
            !err.to_string().contains(expected),
            "client mismatch errors must not expose expected cleanup token; log={} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(
            !err.to_string().contains(returned),
            "client mismatch errors must not expose returned cleanup token; log={} ({} bytes)",
            log_path.display(),
            log_size
        );
    }

    fn create_test_log(name: &str) -> PathBuf {
        let dir = PathBuf::from("target/test-logs/agentharborfs-client");
        fs::create_dir_all(&dir).expect("create agentharborfs-client test log dir");
        dir.join(format!(
            "{}-{}-{}.log",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ))
    }
}
