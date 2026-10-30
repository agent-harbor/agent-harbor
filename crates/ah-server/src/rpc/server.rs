// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server side of the TaskManager RPC over the control socket.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_core::control_plane_wire::{
    CleanupArenaWorkspaceResponse, CleanupWorkspaceResponse, ClearTaskResponse, ControlRequest,
    ControlResponse, GetInitialTasksResponse, GetRemoteSessionsResponse,
    GetServerConnectionsResponse, LaunchCommandsResponse, LaunchTaskResponse,
    MintSessionCapabilityRequest, MintSessionCapabilityResponse, MintUiCredentialRequest,
    MintUiCredentialResponse, OpenSessionSocketTunnelResponse, PrepareSessionResponse,
    PrepareWorkspaceResponse, ReconcileFleetResponse, RegisterExternalSessionResponse,
    SaveDraftResponse, SendPromptResponse, SessionRouteResponse, SessionStreamFramePush,
    SetMcpConfigPathResponse, StopTaskResponse, SubscribeAckResponse,
    SubscribeSessionEventsRequest, SubscribeSessionEventsResponse, TaskEventPush,
    UI_CREDENTIAL_CONNECTION_GUI_TOKEN, UI_CREDENTIAL_GUI_TOKEN, UI_CREDENTIAL_LOGIN_CODE,
    UnsubscribeSessionEventsResponse,
};
use ah_core::task_manager::{
    PreparedSession, SaveDraftResult, TaskLaunchParams, TaskLaunchResult, TaskManager,
    TaskStopResult,
};
use ah_core::workspace_prep::{
    CleanupWorkspaceRequestPayload, HostHandle, PrepareWorkspaceRequestPayload, PreparedWorkspace,
    cleanup_workspace_local, prepare_workspace_local,
};
use ah_domain_types::AgentChoice;
use ah_ipc::{BoxedIpcStream, IpcStream};
use ah_rest_client::{RestClient, auth::AuthConfig};

use crate::adaptive_stream::ElevatedFrame;
use crate::server_pool::ServerConnectionStatus;
use crate::session_router::{SessionOperation, SessionRequest, SessionRouteReply};
use crate::upstream::{RemoteSessionsSnapshot, UpstreamBroker};
use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, warn};

/// Owned write half of a control-plane IPC stream.
type ControlWriter = tokio::io::WriteHalf<BoxedIpcStream>;

/// M13e2 (N6a): callable injected at daemon startup that resolves a
/// `(session_id, execution_id)` pair to the executor's local session-socket
/// UDS path, or returns an error string if the executor lives behind a
/// remote `ah serve` (in which case the daemon would need to open an HTTP
/// CONNECT tunnel — stubbed today). The resolver is kept generic so tests
/// can inject an in-memory map without depending on a full
/// `LocalTaskManager`.
pub type SessionSocketResolver = Arc<
    dyn Fn(
            &str,
            &str,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<PathBuf, String>> + Send>>
        + Send
        + Sync
        + 'static,
>;

/// M13e2 (WS16): where a session's executor lives, as resolved for an
/// `OpenSessionSocketTunnel` request. The daemon bridges the follower to
/// either a **local** session-socket UDS (same-host executor, the original
/// N6a path) or a **remote** pre-connected byte stream (the executor lives
/// behind another `ah serve`, reached over the enrollment QUIC connection —
/// see [`ah_connectivity::session_tunnel::open_session_socket_tunnel`]).
pub enum TunnelEndpoint {
    /// Same-host executor: connect this UDS and bridge.
    Local(PathBuf),
    /// Cross-machine executor: an already-connected duplex byte stream to the
    /// remote session socket (typically a QUIC bidi stream). Bridged verbatim.
    Remote(BoxedIpcStream),
}

/// M13e2 (WS16): the richer resolver the daemon consults for an
/// `OpenSessionSocketTunnel` request. Unlike [`SessionSocketResolver`] (which
/// can only name a local UDS path), this returns a [`TunnelEndpoint`], so the
/// remote/cross-machine leg can hand back a live QUIC-backed byte stream.
///
/// A `SessionSocketResolver` is adapted into this shape (always yielding
/// [`TunnelEndpoint::Local`]) by [`serve_control_socket_with_tunnel`], so the
/// existing same-host callers and tests keep working unchanged.
pub type SessionTunnelResolver = Arc<
    dyn Fn(&str, &str) -> Pin<Box<dyn Future<Output = Result<TunnelEndpoint, String>> + Send>>
        + Send
        + Sync
        + 'static,
>;

/// Adapt a local-only [`SessionSocketResolver`] into a [`SessionTunnelResolver`]
/// that always yields [`TunnelEndpoint::Local`]. Keeps the same-host tunnel
/// callers (`serve_control_socket_with_tunnel`, the daemon runtime resolver)
/// working verbatim while the bridge itself is now remote-capable.
fn path_resolver_as_tunnel(resolver: SessionSocketResolver) -> SessionTunnelResolver {
    Arc::new(move |session_id: &str, execution_id: &str| {
        let resolver = resolver.clone();
        let session_id = session_id.to_string();
        let execution_id = execution_id.to_string();
        Box::pin(
            async move { resolver(&session_id, &execution_id).await.map(TunnelEndpoint::Local) },
        )
    })
}

/// Fleet Connect M2: the daemon-side callable that runs a fleet-reconciliation
/// pass for the `ReconcileFleet` control RPC.
///
/// Injected the same way [`SessionTunnelResolver`] is, and for the same reason:
/// the reconciler lives in `ah-cli` (it needs the enrollment registry, the
/// login session store and the enrollment pool), and `ah-cli` depends on
/// `ah-daemon`, not the other way round. Returning `Result<String, String>`
/// keeps this crate free of the reconciler's own types — the `Ok` payload is
/// the JSON summary the CLI renders.
pub type FleetReconciler = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync
        + 'static,
>;

/// What a daemon with no reconciler wired in answers.
///
/// Deliberately an error rather than an empty success: a caller must be able to
/// tell "this daemon reconciled and there was nothing to do" from "this daemon
/// does not do fleet reconciliation at all".
pub const FLEET_RECONCILER_UNCONFIGURED: &str = "fleet reconciler not configured in this daemon";

/// What a daemon with no upstream connection pool answers to
/// `GetServerConnections` (an error, not an empty list, for the same reason as
/// [`FLEET_RECONCILER_UNCONFIGURED`]).
pub const SERVER_POOL_UNCONFIGURED: &str =
    "upstream server connection pool not configured in this daemon";

const REMOTE_WORKSPACE_PREPARE_PATH: &str = "/api/v1/workspaces/prepare";
const REMOTE_WORKSPACE_CLEANUP_PATH: &str = "/api/v1/workspaces/cleanup";

/// Remote `ah serve` workspace-prep proxy used when the daemon runs with
/// `--remote-server <http(s)://...>`.
#[derive(Clone)]
pub struct RemoteWorkspaceProxy {
    client: RestClient,
}

impl RemoteWorkspaceProxy {
    pub fn from_url(remote_url: &str) -> Result<Self, String> {
        let client = RestClient::from_url(remote_url, rest_auth_from_env())
            .map_err(|err| format!("construct remote workspace REST client: {err}"))?;
        Ok(Self { client })
    }

    async fn prepare_workspace(
        &self,
        payload: &PrepareWorkspaceRequestPayload,
    ) -> Result<PreparedWorkspace, String> {
        let prepared: PreparedWorkspace = self
            .client
            .post_json(REMOTE_WORKSPACE_PREPARE_PATH, payload)
            .await
            .map_err(|err| {
                format!(
                    "remote prepare_workspace POST {REMOTE_WORKSPACE_PREPARE_PATH} failed: {err}"
                )
            })?;

        validate_remote_prepared_workspace(prepared)
    }

    async fn cleanup_workspace(
        &self,
        cleanup_token: &str,
        exec_path: &std::path::Path,
    ) -> Result<(), String> {
        let payload = CleanupWorkspaceRequestPayload {
            cleanup_token: cleanup_token.to_string(),
            exec_path: exec_path.to_path_buf(),
        };
        self.client
            .post_json::<(), _>(REMOTE_WORKSPACE_CLEANUP_PATH, &payload)
            .await
            .map_err(|err| {
                format!(
                    "remote cleanup_workspace POST {REMOTE_WORKSPACE_CLEANUP_PATH} failed: {err}"
                )
            })
    }
}

fn rest_auth_from_env() -> AuthConfig {
    if let Ok(token) = std::env::var("AH_REST_TOKEN") {
        if !token.is_empty() {
            return AuthConfig::with_api_key(token);
        }
    }
    if let Ok(token) = std::env::var("AH_REST_BEARER") {
        if !token.is_empty() {
            return AuthConfig::with_bearer(token);
        }
    }
    AuthConfig::default()
}

fn validate_remote_prepared_workspace(
    prepared: PreparedWorkspace,
) -> Result<PreparedWorkspace, String> {
    if prepared.path.as_os_str().is_empty() {
        return Err("remote prepare_workspace returned an empty path".to_string());
    }

    match &prepared.host_handle {
        HostHandle::Remote {
            executor_id,
            session_socket_path,
        } => {
            if executor_id.trim().is_empty() {
                return Err("remote prepare_workspace returned an empty executor_id".to_string());
            }
            if session_socket_path.as_os_str().is_empty() {
                return Err(
                    "remote prepare_workspace returned an empty session_socket_path".to_string(),
                );
            }
            Ok(prepared)
        }
        HostHandle::Local => {
            Err("remote prepare_workspace returned HostHandle::Local; expected Remote".to_string())
        }
    }
}

pub async fn serve_control_socket<TM: TaskManager + ?Sized + 'static>(
    task_manager: Arc<TM>,
    stream: impl IpcStream + 'static,
) -> Result<()> {
    serve_control_socket_inner(
        task_manager,
        Box::new(stream),
        None,
        None,
        None,
        ControlPeer::anonymous(),
        None,
    )
    .await
}

pub async fn serve_control_socket_with_remote<TM: TaskManager + ?Sized + 'static>(
    task_manager: Arc<TM>,
    stream: impl IpcStream + 'static,
    remote_workspace: Option<RemoteWorkspaceProxy>,
) -> Result<()> {
    serve_control_socket_inner(
        task_manager,
        Box::new(stream),
        None,
        remote_workspace,
        None,
        ControlPeer::anonymous(),
        None,
    )
    .await
}

/// M13e2 (N6a): same as [`serve_control_socket`] but with an optional
/// `SessionSocketResolver` injected. When the resolver is `None`, an
/// `OpenSessionSocketTunnel` request is rejected with
/// `"session-socket tunnel resolver not configured"`. When present, the
/// daemon resolves the session-socket UDS path, sends the OK response,
/// reassembles the original stream, and bridges bytes between the
/// (now-raw) control stream and the resolved UDS until either side closes.
///
/// **Connection-per-tunnel.** A tunnel hijacks the entire UDS stream that
/// carried the request — once the OK response is on the wire, the framing
/// flips to raw bytes and no further `ControlRequest`s are accepted. Clients
/// that want a tunnel MUST open a fresh control-plane connection for it
/// (the client side does this in
/// [`crate::rpc::client::open_session_socket_tunnel_via_daemon`]).
pub async fn serve_control_socket_with_tunnel<TM: TaskManager + ?Sized + 'static>(
    task_manager: Arc<TM>,
    stream: impl IpcStream + 'static,
    resolver: Option<SessionSocketResolver>,
) -> Result<()> {
    serve_control_socket_inner(
        task_manager,
        Box::new(stream),
        resolver.map(path_resolver_as_tunnel),
        None,
        None,
        ControlPeer::anonymous(),
        None,
    )
    .await
}

/// M13e2 (WS16): same as [`serve_control_socket_with_tunnel`] but takes the
/// remote-capable [`SessionTunnelResolver`], so an `OpenSessionSocketTunnel`
/// request can be bridged to a **cross-machine** executor (over the enrollment
/// QUIC connection) as well as a same-host UDS.
pub async fn serve_control_socket_with_tunnel_resolver<TM: TaskManager + ?Sized + 'static>(
    task_manager: Arc<TM>,
    stream: impl IpcStream + 'static,
    resolver: Option<SessionTunnelResolver>,
) -> Result<()> {
    serve_control_socket_inner(
        task_manager,
        Box::new(stream),
        resolver,
        None,
        None,
        ControlPeer::anonymous(),
        None,
    )
    .await
}

/// Same as [`serve_control_socket_with_remote`] but additionally injects an
/// optional [`SessionSocketResolver`] so the production daemon serves BOTH the
/// remote workspace-prep proxy AND the M13e2 `OpenSessionSocketTunnel` RPC on
/// the same control socket (Session-Sharing M12 — `ah session view
/// --remote-via-daemon`).
pub async fn serve_control_socket_with_remote_and_tunnel<TM: TaskManager + ?Sized + 'static>(
    task_manager: Arc<TM>,
    stream: impl IpcStream + 'static,
    remote_workspace: Option<RemoteWorkspaceProxy>,
    resolver: Option<SessionSocketResolver>,
) -> Result<()> {
    serve_control_socket_inner(
        task_manager,
        Box::new(stream),
        resolver.map(path_resolver_as_tunnel),
        remote_workspace,
        None,
        ControlPeer::anonymous(),
        None,
    )
    .await
}

/// M13e2 (WS16): same as [`serve_control_socket_with_remote_and_tunnel`] but
/// takes the remote-capable [`SessionTunnelResolver`] so the production daemon
/// can bridge `OpenSessionSocketTunnel` to a cross-machine executor.
pub async fn serve_control_socket_with_remote_and_tunnel_resolver<
    TM: TaskManager + ?Sized + 'static,
>(
    task_manager: Arc<TM>,
    stream: impl IpcStream + 'static,
    remote_workspace: Option<RemoteWorkspaceProxy>,
    resolver: Option<SessionTunnelResolver>,
) -> Result<()> {
    serve_control_socket_inner(
        task_manager,
        Box::new(stream),
        resolver,
        remote_workspace,
        None,
        ControlPeer::anonymous(),
        None,
    )
    .await
}

/// Fleet Connect M2: the production daemon's full control-socket surface —
/// remote workspace proxy, session tunnel, **and** the `ReconcileFleet` RPC
/// `ah login` / `ah logout` poke.
pub async fn serve_control_socket_with_remote_tunnel_and_fleet<
    TM: TaskManager + ?Sized + 'static,
>(
    task_manager: Arc<TM>,
    stream: impl IpcStream + 'static,
    remote_workspace: Option<RemoteWorkspaceProxy>,
    resolver: Option<SessionSocketResolver>,
    fleet_reconciler: Option<FleetReconciler>,
) -> Result<()> {
    serve_control_socket_inner(
        task_manager,
        Box::new(stream),
        resolver.map(path_resolver_as_tunnel),
        remote_workspace,
        fleet_reconciler,
        ControlPeer::anonymous(),
        None,
    )
    .await
}

/// SDS5: the daemon's UI credential store as the control socket uses it.
/// Injected by the daemon, which owns the REST server's store
/// ([`ah_rest_server::data_auth::UiAuth`]).
///
/// `mint` is given [`UI_CREDENTIAL_LOGIN_CODE`] or [`UI_CREDENTIAL_GUI_TOKEN`]
/// and is called only after [`authorize_ui_credential_peer`] accepted the
/// peer; a [`UI_CREDENTIAL_CONNECTION_GUI_TOKEN`] is minted as a GUI token.
/// `revoke` forgets a secret and returns how many remain outstanding; the
/// connection loop calls it for each connection-bound token when the
/// connection closes.
#[derive(Clone)]
pub struct UiCredentialMinter {
    mint: Arc<MintFn>,
    revoke: Arc<RevokeFn>,
}

/// [`UiCredentialMinter`]'s mint: wire kind to secret, or the refusal.
type MintFn = dyn Fn(u8) -> Result<String, String> + Send + Sync + 'static;
/// [`UiCredentialMinter`]'s revoke: secret id to the remaining count.
type RevokeFn =
    dyn Fn(&ah_rest_server::data_auth::UiSecretId) -> Result<usize, String> + Send + Sync + 'static;

impl UiCredentialMinter {
    /// A minter over `mint` and `revoke` (see the type's documentation).
    pub fn new(
        mint: impl Fn(u8) -> Result<String, String> + Send + Sync + 'static,
        revoke: impl Fn(&ah_rest_server::data_auth::UiSecretId) -> Result<usize, String>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            mint: Arc::new(mint),
            revoke: Arc::new(revoke),
        }
    }
}

/// Mints the limit-ingest capability of a session's capture wrapper (Account
/// Limits Dashboard AL2c, `MintSessionCapability`): `(session_id,
/// limit_accounts, binding)` to the token, the session listener's URL and,
/// for a connection-bound token, its lease; or the refusal. `release` ends a
/// connection-bound token and returns how many remain live; the connection
/// loop calls it for each lease when the connection closes. `mint` is called
/// only after [`authorize_ui_credential_peer`] accepted the peer.
#[derive(Clone)]
pub struct SessionCapabilityMinter {
    mint: Arc<SessionMintFn>,
    release: Arc<SessionReleaseFn>,
}

/// What [`SessionCapabilityMinter`]'s mint returns: the token, the session
/// listener's URL, and the lease of a connection-bound token.
pub struct MintedSessionCapability {
    /// The token. Never logged.
    pub token: String,
    /// `http://127.0.0.1:<port>/api/v1`.
    pub session_url: String,
    /// `Some` for a connection-bound token.
    pub lease: Option<ah_rest_server::sdk_auth::LimitIngestLease>,
}

/// [`SessionCapabilityMinter`]'s mint.
type SessionMintFn = dyn Fn(
        &str,
        &[String],
        ah_rest_server::sdk_auth::LimitIngestBinding,
    ) -> Result<MintedSessionCapability, String>
    + Send
    + Sync
    + 'static;
/// [`SessionCapabilityMinter`]'s release: lease to the remaining count.
type SessionReleaseFn =
    dyn Fn(&ah_rest_server::sdk_auth::LimitIngestLease) -> usize + Send + Sync + 'static;

impl SessionCapabilityMinter {
    /// A minter over `mint` and `release` (see the type's documentation).
    pub fn new(
        mint: impl Fn(
            &str,
            &[String],
            ah_rest_server::sdk_auth::LimitIngestBinding,
        ) -> Result<MintedSessionCapability, String>
        + Send
        + Sync
        + 'static,
        release: impl Fn(&ah_rest_server::sdk_auth::LimitIngestLease) -> usize + Send + Sync + 'static,
    ) -> Self {
        Self {
            mint: Arc::new(mint),
            release: Arc::new(release),
        }
    }
}

/// The connection-bound credentials minted on one control-socket connection:
/// GUI tokens and limit-ingest leases. Dropping it revokes them: the
/// connection loop owns it, so they are revoked however the loop ends (the
/// peer closed or died, a read failed, a tunnel took the stream over, or the
/// task was cancelled). Only the tokens' digests and the leases' ids are
/// kept, never a token.
struct ConnectionBoundCredentials {
    minter: Option<UiCredentialMinter>,
    ids: Vec<ah_rest_server::data_auth::UiSecretId>,
    session_minter: Option<SessionCapabilityMinter>,
    ingest_leases: Vec<ah_rest_server::sdk_auth::LimitIngestLease>,
}

impl ConnectionBoundCredentials {
    fn new(
        minter: Option<UiCredentialMinter>,
        session_minter: Option<SessionCapabilityMinter>,
    ) -> Self {
        Self {
            minter,
            ids: Vec::new(),
            session_minter,
            ingest_leases: Vec::new(),
        }
    }
}

impl Drop for ConnectionBoundCredentials {
    fn drop(&mut self) {
        if let Some(minter) = self.session_minter.as_ref() {
            for lease in self.ingest_leases.drain(..) {
                let live = (minter.release)(&lease);
                tracing::info!(
                    target: "ah_audit",
                    event = "session_capability_released",
                    live,
                    "released a session limit-ingest capability as its control connection closed"
                );
            }
        }
        let Some(minter) = self.minter.as_ref() else {
            return;
        };
        for id in self.ids.drain(..) {
            match (minter.revoke)(&id) {
                Ok(outstanding) => tracing::info!(
                    target: "ah_audit",
                    event = "ui_credential_revoked",
                    kind = UI_CREDENTIAL_CONNECTION_GUI_TOKEN,
                    outstanding,
                    "revoked a connection-bound UI credential as its control connection closed"
                ),
                Err(reason) => warn!(
                    target: "ah_audit",
                    event = "ui_credential_revoke_failed",
                    kind = UI_CREDENTIAL_CONNECTION_GUI_TOKEN,
                    reason = %reason,
                    "could not revoke a connection-bound UI credential"
                ),
            }
        }
    }
}

/// Who is on the other end of a control-socket connection, and whether the
/// daemon mints UI credentials on it. Connections served without it (the
/// test and embedder entry points) answer every `MintUiCredential` with a
/// refusal.
pub struct ControlPeer {
    peer: ah_ipc::PeerProcess,
    ui_minter: Option<UiCredentialMinter>,
    session_minter: Option<SessionCapabilityMinter>,
}

impl ControlPeer {
    /// A connection whose peer is unknown and which mints nothing.
    pub fn anonymous() -> Self {
        Self {
            peer: ah_ipc::PeerProcess::unknown(),
            ui_minter: None,
            session_minter: None,
        }
    }

    /// A connection from `peer`, minting UI credentials with `ui_minter` for
    /// a peer that [`authorize_ui_credential_peer`] accepts.
    pub fn new(peer: ah_ipc::PeerProcess, ui_minter: Option<UiCredentialMinter>) -> Self {
        Self {
            peer,
            ui_minter,
            session_minter: None,
        }
    }

    /// Also mint the limit-ingest capability of a session's capture wrapper
    /// (`MintSessionCapability`, Account Limits Dashboard AL2c) with
    /// `minter`, for a peer that [`authorize_ui_credential_peer`] accepts.
    pub fn with_session_capability_minter(
        mut self,
        minter: Option<SessionCapabilityMinter>,
    ) -> Self {
        self.session_minter = minter;
        self
    }
}

/// Whether `peer` may obtain a UI credential (`specs/Sensitive-Data-Sources.md`
/// § "Daemon authentication as implemented (SDS5)").
///
/// The peer must attest unsandboxed: sandboxed agents can reach the control
/// socket, and a UI credential would give them the user's view of every data
/// source. On macOS it must also be signed like the daemon
/// ([`ah_ipc::PeerProcess::code_signature_attestation`]). Windows cannot attest
/// a named-pipe peer yet
/// (`issues/2026-10-13-windows-cannot-attest-a-recorder-control-peer.org`);
/// there the pipe's owner-only access is the boundary.
pub fn authorize_ui_credential_peer(peer: &ah_ipc::PeerProcess) -> Result<(), String> {
    if cfg!(windows) {
        return Ok(());
    }
    match peer.sandbox_attestation() {
        ah_ipc::SandboxAttestation::Unsandboxed => {}
        ah_ipc::SandboxAttestation::Sandboxed(reason) => {
            return Err(format!(
                "a sandboxed process gets no UI credential: {reason}"
            ));
        }
        ah_ipc::SandboxAttestation::Unknown(reason) => {
            return Err(format!(
                "the peer could not be attested as unsandboxed: {reason}"
            ));
        }
    }
    match peer.code_signature_attestation() {
        ah_ipc::CodeSignatureAttestation::SameSigner
        | ah_ipc::CodeSignatureAttestation::NotApplicable => Ok(()),
        ah_ipc::CodeSignatureAttestation::Mismatch(reason) => Err(format!(
            "the peer is not an Agent Harbor binary signed like the daemon: {reason}"
        )),
        ah_ipc::CodeSignatureAttestation::Unknown(reason) => Err(format!(
            "the peer's code signature could not be checked: {reason}"
        )),
    }
}

/// The most accounts one `MintSessionCapability` may name: a session's
/// launch account and its permitted alternates, never a registry dump.
const MAX_SESSION_CAPABILITY_ACCOUNTS: usize = 64;

/// Answer a `MintSessionCapability` for `control_peer` (Account Limits
/// Dashboard AL2c). The peer must attest unsandboxed, exactly as for a UI
/// credential: a sandboxed agent reaches the control socket, and a token
/// naming accounts of its choosing would let it write their limits. A
/// connection-bound token's lease is recorded in `bound`, which releases it
/// when the connection ends.
fn mint_session_capability(
    request: &MintSessionCapabilityRequest,
    control_peer: &ControlPeer,
    bound: &mut ConnectionBoundCredentials,
) -> MintSessionCapabilityResponse {
    let refuse = |reason: String| {
        warn!(
            target: "ah_audit",
            event = "session_capability_refused",
            reason = %reason,
            "refused a session limit-ingest capability on the control socket"
        );
        MintSessionCapabilityResponse {
            request_id: request.request_id,
            ok: false,
            token: Vec::new(),
            session_url: Vec::new(),
            error: reason.into_bytes(),
        }
    };
    let Ok(session_id) = std::str::from_utf8(&request.session_id) else {
        return refuse("the session id is not UTF-8".to_string());
    };
    if request.limit_accounts.is_empty()
        || request.limit_accounts.len() > MAX_SESSION_CAPABILITY_ACCOUNTS
    {
        return refuse(format!(
            "a session capability names 1 to {MAX_SESSION_CAPABILITY_ACCOUNTS} accounts"
        ));
    }
    let mut accounts = Vec::with_capacity(request.limit_accounts.len());
    for account in &request.limit_accounts {
        match std::str::from_utf8(account) {
            Ok(account) if !account.trim().is_empty() => accounts.push(account.trim().to_string()),
            _ => return refuse("an account is empty or not UTF-8".to_string()),
        }
    }
    if let Err(reason) = authorize_ui_credential_peer(&control_peer.peer) {
        return refuse(reason);
    }
    let Some(minter) = control_peer.session_minter.as_ref() else {
        return refuse(
            "this daemon mints no session capabilities (it has no session listener)".to_string(),
        );
    };
    let binding = if request.bind_to_connection {
        ah_rest_server::sdk_auth::LimitIngestBinding::Connection
    } else {
        ah_rest_server::sdk_auth::LimitIngestBinding::Detached
    };
    match (minter.mint)(session_id, &accounts, binding) {
        Ok(minted) => {
            if let Some(lease) = minted.lease {
                bound.ingest_leases.push(lease);
            }
            tracing::info!(
                target: "ah_audit",
                event = "session_capability_minted",
                session_id,
                accounts = ?accounts,
                bound_to_connection = request.bind_to_connection,
                peer_pid = ?control_peer.peer.pid(),
                "minted a session limit-ingest capability on the control socket"
            );
            MintSessionCapabilityResponse {
                request_id: request.request_id,
                ok: true,
                token: minted.token.into_bytes(),
                session_url: minted.session_url.into_bytes(),
                error: Vec::new(),
            }
        }
        Err(reason) => refuse(reason),
    }
}

/// Answer `request` for `control_peer`. A connection-bound GUI token is
/// recorded in `bound`, which revokes it when the connection ends.
fn mint_ui_credential(
    request: &MintUiCredentialRequest,
    control_peer: &ControlPeer,
    bound: &mut ConnectionBoundCredentials,
) -> MintUiCredentialResponse {
    let refuse = |reason: String| {
        warn!(
            target: "ah_audit",
            event = "ui_credential_refused",
            kind = request.kind,
            reason = %reason,
            "refused a UI credential on the control socket"
        );
        MintUiCredentialResponse {
            request_id: request.request_id,
            ok: false,
            secret: Vec::new(),
            error: reason.into_bytes(),
        }
    };
    // The store knows no connection-bound kind: binding the token to this
    // connection is the loop's job (`bound`), the token itself is a GUI token.
    let store_kind = match request.kind {
        UI_CREDENTIAL_LOGIN_CODE | UI_CREDENTIAL_GUI_TOKEN => request.kind,
        UI_CREDENTIAL_CONNECTION_GUI_TOKEN => UI_CREDENTIAL_GUI_TOKEN,
        other => return refuse(format!("unknown UI credential kind {other}")),
    };
    if let Err(reason) = authorize_ui_credential_peer(&control_peer.peer) {
        return refuse(reason);
    }
    let Some(minter) = control_peer.ui_minter.as_ref() else {
        return refuse(
            "this daemon mints no UI credentials (its REST server is disabled)".to_string(),
        );
    };
    match (minter.mint)(store_kind) {
        Ok(secret) => {
            if request.kind == UI_CREDENTIAL_CONNECTION_GUI_TOKEN {
                bound.ids.push(ah_rest_server::data_auth::UiSecretId::of(&secret));
            }
            tracing::info!(
                target: "ah_audit",
                event = "ui_credential_minted",
                kind = request.kind,
                peer_pid = ?control_peer.peer.pid(),
                "minted a UI credential on the control socket"
            );
            MintUiCredentialResponse {
                request_id: request.request_id,
                ok: true,
                secret: secret.into_bytes(),
                error: Vec::new(),
            }
        }
        Err(reason) => refuse(reason),
    }
}

/// The production daemon's control-socket surface: everything
/// [`serve_control_socket_with_remote_tunnel_and_fleet`] serves, plus SDS5's
/// `MintUiCredential` for the attested `control_peer`, plus
/// Federated-Remote-Daemon M1's `GetServerConnections`, M2's
/// `SubscribeSessionEvents` / `UnsubscribeSessionEvents` / `GetRemoteSessions`
/// and M3's routed `GetSession` / `StopSession` / `SendSessionPrompt` /
/// `GetSessionDiff` / `GetSessionTimeline` from `upstream`.
pub async fn serve_daemon_control_socket<TM: TaskManager + ?Sized + 'static>(
    task_manager: Arc<TM>,
    stream: impl IpcStream + 'static,
    remote_workspace: Option<RemoteWorkspaceProxy>,
    resolver: Option<SessionSocketResolver>,
    fleet_reconciler: Option<FleetReconciler>,
    control_peer: ControlPeer,
    upstream: Option<UpstreamBroker>,
) -> Result<()> {
    serve_control_socket_inner(
        task_manager,
        Box::new(stream),
        resolver.map(path_resolver_as_tunnel),
        remote_workspace,
        fleet_reconciler,
        control_peer,
        upstream,
    )
    .await
}

async fn serve_control_socket_inner<TM: TaskManager + ?Sized + 'static>(
    task_manager: Arc<TM>,
    stream: BoxedIpcStream,
    resolver: Option<SessionTunnelResolver>,
    remote_workspace: Option<RemoteWorkspaceProxy>,
    fleet_reconciler: Option<FleetReconciler>,
    control_peer: ControlPeer,
    upstream: Option<UpstreamBroker>,
) -> Result<()> {
    let (mut reader, writer) = tokio::io::split(stream);
    let writer = Arc::new(Mutex::new(writer));
    let next_subscription_id = Arc::new(AtomicU64::new(1));
    // Revokes this connection's connection-bound UI tokens when the loop
    // ends, by any path (it is dropped with this function's frame).
    let mut bound_credentials = ConnectionBoundCredentials::new(
        control_peer.ui_minter.clone(),
        control_peer.session_minter.clone(),
    );
    // Federated-Remote-Daemon M2: this connection's elevated session
    // subscriptions. Dropped with this frame however the loop ends, which
    // aborts their forwarding tasks and so releases every elevation lease
    // the peer held: a peer that crashes counts down like one that
    // unsubscribes.
    let mut session_subscriptions = SessionSubscriptions::default();

    loop {
        let req = match read_request(&mut reader).await {
            Ok(req) => req,
            Err(err) if matches!(err.kind(), std::io::ErrorKind::UnexpectedEof) => {
                debug!("control socket peer closed");
                return Ok(());
            }
            Err(err) => {
                warn!(?err, "control socket read failed; closing");
                return Ok(());
            }
        };

        // SDS5: a UI credential is minted here, where the peer is known, and
        // only for a peer `authorize_ui_credential_peer` accepts.
        if let ControlRequest::MintUiCredential(r) = &req {
            let response = mint_ui_credential(r, &control_peer, &mut bound_credentials);
            send(&writer, ControlResponse::MintUiCredential(response)).await;
            continue;
        }
        // Account Limits AL2c: likewise for a capture wrapper's limit-ingest
        // capability, which only an attested unsandboxed launcher obtains.
        if let ControlRequest::MintSessionCapability(r) = &req {
            let response = mint_session_capability(r, &control_peer, &mut bound_credentials);
            send(&writer, ControlResponse::MintSessionCapability(response)).await;
            continue;
        }
        // Federated-Remote-Daemon M2: elevated subscriptions belong to this
        // connection, so they are handled here, next to its state.
        if let ControlRequest::SubscribeSessionEvents(r) = &req {
            let response = subscribe_session_events(
                r,
                upstream.as_ref(),
                &writer,
                &next_subscription_id,
                &mut session_subscriptions,
            );
            send(&writer, ControlResponse::SubscribeSessionEvents(response)).await;
            continue;
        }
        if let ControlRequest::UnsubscribeSessionEvents(r) = &req {
            let ok = session_subscriptions.remove(r.subscription_id);
            send(
                &writer,
                ControlResponse::UnsubscribeSessionEvents(UnsubscribeSessionEventsResponse {
                    request_id: r.request_id,
                    ok,
                }),
            )
            .await;
            continue;
        }

        // M13e2 (N6a): tunnel requests hijack the stream. After the response
        // is written, we reunite reader+writer and bridge raw bytes against
        // the resolved session-socket UDS until either side closes. The
        // outer `loop` exits because no further `ControlRequest`s are
        // expected on this connection.
        if let ControlRequest::OpenSessionSocketTunnel(r) = req {
            let id = r.request_id;
            let session_id = String::from_utf8_lossy(&r.session_id).to_string();
            let execution_id = String::from_utf8_lossy(&r.execution_id).to_string();

            // M13e2 (WS16): resolve the session's executor location, then turn
            // it into a connected byte stream *before* we ack. Doing the
            // connect/open first means a local-UDS connect failure OR a remote
            // QUIC-tunnel open failure both surface as `ok=false` (a clean
            // error the follower sees) rather than a half-open, silently-dead
            // tunnel.
            let endpoint_result: Result<TunnelEndpoint, String> = match &resolver {
                Some(resolve) => resolve(&session_id, &execution_id).await,
                None => Err("session-socket tunnel resolver not configured".to_string()),
            };
            let target: Result<BoxedIpcStream, String> = match endpoint_result {
                Ok(TunnelEndpoint::Local(uds_path)) => {
                    ah_ipc::connect(&uds_path).await.map_err(|err| {
                        format!(
                            "connect executor session socket {}: {err}",
                            uds_path.display()
                        )
                    })
                }
                Ok(TunnelEndpoint::Remote(stream)) => Ok(stream),
                Err(err) => Err(err),
            };

            match target {
                Ok(target) => {
                    // Tell the client we're switching to tunnel mode. We
                    // must finish writing this response *before* releasing
                    // the writer and reuniting the stream halves.
                    send(
                        &writer,
                        ControlResponse::OpenSessionSocketTunnel(OpenSessionSocketTunnelResponse {
                            request_id: id,
                            ok: true,
                            error: Vec::new(),
                        }),
                    )
                    .await;

                    bridge_control_stream(reader, writer, target, "session-socket tunnel").await;
                    return Ok(());
                }
                Err(err) => {
                    send(
                        &writer,
                        ControlResponse::OpenSessionSocketTunnel(OpenSessionSocketTunnelResponse {
                            request_id: id,
                            ok: false,
                            error: err.into_bytes(),
                        }),
                    )
                    .await;
                    // On failure the connection stays in SSZ mode; loop.
                    continue;
                }
            }
        }

        // Self-Hosted-Fleet M13: a routed terminal attach. On a `remote`
        // reply the connection becomes the attached terminal, exactly like a
        // session-socket tunnel; any other reply keeps it in request mode.
        if let ControlRequest::AttachSessionTerminal(r) = &req {
            let request_id = r.request_id;
            // The tunnel takes the connection's writer for itself, which it
            // cannot while an elevated subscription's forwarder shares it.
            let (result, target) = if Arc::strong_count(&writer) > 1 {
                (
                    Err("attach on a control connection of its own (this one has \
                         subscriptions)"
                        .to_string()),
                    None,
                )
            } else {
                attach_session_terminal(r, upstream.as_ref()).await
            };
            send(
                &writer,
                ControlResponse::AttachSessionTerminal(SessionRouteResponse {
                    request_id,
                    result_json: encode_route_result(result),
                }),
            )
            .await;
            if let Some(target) = target {
                bridge_control_stream(reader, writer, target, "remote terminal attach").await;
                return Ok(());
            }
            continue;
        }

        dispatch(
            req,
            task_manager.clone(),
            writer.clone(),
            next_subscription_id.clone(),
            remote_workspace.clone(),
            fleet_reconciler.clone(),
            upstream.as_ref(),
        )
        .await;
    }
}

/// Hand the control connection over to a raw byte tunnel to `target`: once
/// the reply that announced it is written, every byte the peer sends goes to
/// `target` and every byte `target` produces goes to the peer, until either
/// side closes. Shared by `OpenSessionSocketTunnel` (a local or executor
/// session socket) and Self-Hosted-Fleet M13's `AttachSessionTerminal` (a
/// remote session's terminal on its server).
async fn bridge_control_stream(
    reader: tokio::io::ReadHalf<BoxedIpcStream>,
    writer: Arc<Mutex<ControlWriter>>,
    target: BoxedIpcStream,
    what: &str,
) {
    // Unwrap the shared writer to reunite it with the reader. Both callers
    // run inline in the connection loop and check that no subscription
    // forwarder holds a clone, so this succeeds; if it ever did not, the
    // tunnel is abandoned rather than interleaved with pushes.
    let writer = match Arc::try_unwrap(writer) {
        Ok(mu) => mu.into_inner(),
        Err(_arc) => {
            warn!("{what}: the connection's writer is shared; aborting the handoff");
            return;
        }
    };
    let control_stream: BoxedIpcStream = reader.unsplit(writer);

    // Either direction closing tears the tunnel down.
    let (mut ctrl_r, mut ctrl_w) = tokio::io::split(control_stream);
    let (mut target_r, mut target_w) = tokio::io::split(target);
    let peer_to_target = async move {
        let _ = tokio::io::copy(&mut ctrl_r, &mut target_w).await;
        let _ = target_w.shutdown().await;
    };
    let target_to_peer = async move {
        let _ = tokio::io::copy(&mut target_r, &mut ctrl_w).await;
        let _ = ctrl_w.shutdown().await;
    };
    tokio::join!(peer_to_target, target_to_peer);
    debug!("{what} ended");
}

/// Self-Hosted-Fleet M13: resolve and open the terminal an
/// `AttachSessionTerminal` asks for. The stream is `Some` exactly when the
/// reply is `remote`.
async fn attach_session_terminal(
    request: &ah_core::control_plane_wire::AttachSessionTerminalRequest,
    upstream: Option<&UpstreamBroker>,
) -> (Result<SessionRouteReply, String>, Option<BoxedIpcStream>) {
    let Some(upstream) = upstream else {
        return (Err(SERVER_POOL_UNCONFIGURED.to_string()), None);
    };
    let options: crate::upstream::TerminalAttachOptions =
        match serde_json::from_slice(&request.options_json) {
            Ok(options) => options,
            Err(error) => return (Err(format!("decode the attach options: {error}")), None),
        };
    let session_id = String::from_utf8_lossy(&request.session_id).to_string();
    let server = String::from_utf8_lossy(&request.server).to_string();
    let server = (!server.is_empty()).then_some(server);
    match upstream.open_terminal(&session_id, server.as_deref(), options).await {
        Ok((reply, stream)) => (Ok(reply), stream),
        Err(error) => (Err(error), None),
    }
}

async fn read_request<R>(reader: &mut R) -> std::io::Result<ControlRequest>
where
    R: AsyncReadExt + Unpin,
{
    ControlRequest::read_from(reader).await
}

async fn dispatch<TM: TaskManager + ?Sized + 'static>(
    req: ControlRequest,
    tm: Arc<TM>,
    writer: Arc<Mutex<ControlWriter>>,
    next_subscription_id: Arc<AtomicU64>,
    remote_workspace: Option<RemoteWorkspaceProxy>,
    fleet_reconciler: Option<FleetReconciler>,
    upstream: Option<&UpstreamBroker>,
) {
    match req {
        ControlRequest::Ping(id) => {
            send(&writer, ControlResponse::Pong(id)).await;
        }
        ControlRequest::LaunchTask(r) => {
            let id = r.request_id;
            let params: TaskLaunchParams = match serde_json::from_slice(&r.params_json) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode TaskLaunchParams: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let result: TaskLaunchResult = tm.launch_task(params).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode TaskLaunchResult: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::LaunchTask(LaunchTaskResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::GetInitialTasks(r) => {
            let id = r.request_id;
            let (drafts, executions) = tm.get_initial_tasks().await;
            let drafts_json = match serde_json::to_vec(&drafts) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode drafts: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let executions_json = match serde_json::to_vec(&executions) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode executions: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::GetInitialTasks(GetInitialTasksResponse {
                    request_id: id,
                    drafts_json,
                    executions_json,
                }),
            )
            .await;
        }
        ControlRequest::SaveDraftTask(r) => {
            let id = r.request_id;
            let draft_id = match std::str::from_utf8(&r.draft_id) {
                Ok(s) => s.to_string(),
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode draft_id: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let description = String::from_utf8_lossy(&r.description).to_string();
            let repository = String::from_utf8_lossy(&r.repository).to_string();
            let branch = String::from_utf8_lossy(&r.branch).to_string();
            let models: Vec<AgentChoice> = match serde_json::from_slice(&r.models_json) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode models: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let result: SaveDraftResult =
                tm.save_draft_task(&draft_id, &description, &repository, &branch, &models).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode SaveDraftResult: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::SaveDraftTask(SaveDraftResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::StopTask(r) => {
            let id = r.request_id;
            let task_id = String::from_utf8_lossy(&r.task_id).to_string();
            let result: TaskStopResult = tm.stop_task(&task_id).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode TaskStopResult: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::StopTask(StopTaskResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::SendPrompt(r) => {
            let id = r.request_id;
            let task_id = String::from_utf8_lossy(&r.task_id).to_string();
            let text = String::from_utf8_lossy(&r.text).to_string();
            let result: Result<(), String> = tm.send_prompt(&task_id, text).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode SendPrompt result: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::SendPrompt(SendPromptResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::ClearTask(r) => {
            let id = r.request_id;
            let task_id = String::from_utf8_lossy(&r.task_id).to_string();
            let result: TaskStopResult = tm.clear_task(&task_id).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode TaskStopResult: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::ClearTask(ClearTaskResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::SetMcpConfigPath(r) => {
            let id = r.request_id;
            let mcp = if r.is_some {
                Some(String::from_utf8_lossy(&r.mcp_config_path).to_string())
            } else {
                None
            };
            tm.set_mcp_config_path(mcp);
            send(
                &writer,
                ControlResponse::SetMcpConfigPath(SetMcpConfigPathResponse { request_id: id }),
            )
            .await;
        }
        ControlRequest::SubscribeTaskEvents(r) => {
            let id = r.request_id;
            let task_id = String::from_utf8_lossy(&r.task_id).to_string();
            let subscription_id = next_subscription_id.fetch_add(1, Ordering::SeqCst);
            let mut rx = tm.task_events_receiver(&task_id);
            send(
                &writer,
                ControlResponse::SubscribeTaskEventsAck(SubscribeAckResponse {
                    request_id: id,
                    subscription_id,
                }),
            )
            .await;
            let writer_for_task = writer.clone();
            tokio::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(event) => {
                            let event_json = match serde_json::to_vec(&event) {
                                Ok(v) => v,
                                Err(e) => {
                                    warn!(?e, "encode SessionEvent for push failed");
                                    continue;
                                }
                            };
                            if !try_send(
                                &writer_for_task,
                                ControlResponse::TaskEvent(TaskEventPush {
                                    subscription_id,
                                    event_json,
                                }),
                            )
                            .await
                            {
                                break;
                            }
                        }
                        Err(RecvError::Lagged(_)) => {
                            if !try_send(&writer_for_task, ControlResponse::lagged(subscription_id))
                                .await
                            {
                                break;
                            }
                        }
                        Err(RecvError::Closed) => break,
                    }
                }
            });
        }
        ControlRequest::RegisterExternalSession(r) => {
            let id = r.request_id;
            let session_id = String::from_utf8_lossy(&r.session_id).to_string();
            let mux_kind = String::from_utf8_lossy(&r.mux_kind).to_string();
            let window_ref = String::from_utf8_lossy(&r.window_ref).to_string();
            let pane_ref = String::from_utf8_lossy(&r.pane_ref).to_string();
            let agent_choice: AgentChoice = match serde_json::from_slice(&r.agent_choice_json) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode AgentChoice: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let result = tm
                .register_external_session(
                    session_id,
                    r.agent_pid,
                    mux_kind,
                    window_ref,
                    pane_ref,
                    agent_choice,
                )
                .await;
            let error_bytes = match result {
                Ok(()) => Vec::new(),
                Err(e) => e.into_bytes(),
            };
            send(
                &writer,
                ControlResponse::RegisterExternalSession(RegisterExternalSessionResponse {
                    request_id: id,
                    error: error_bytes,
                }),
            )
            .await;
        }
        ControlRequest::PrepareSession(r) => {
            let id = r.request_id;
            let params: TaskLaunchParams = match serde_json::from_slice(&r.params_json) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode TaskLaunchParams: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let result: Result<PreparedSession, String> = tm.prepare_session(params).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode PreparedSession result: {e}"),
                        ),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::PrepareSession(PrepareSessionResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::CleanupArenaWorkspace(r) => {
            let id = r.request_id;
            let session_id = String::from_utf8_lossy(&r.session_id).to_string();
            let result: Result<(), String> = tm.cleanup_arena_workspace(&session_id).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode cleanup_arena_workspace result: {e}"),
                        ),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::CleanupArenaWorkspace(CleanupArenaWorkspaceResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::LaunchCommands(r) => {
            let id = r.request_id;
            let params: TaskLaunchParams = match serde_json::from_slice(&r.params_json) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode TaskLaunchParams: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let commands = tm.launch_commands(&params);
            let commands_json = match serde_json::to_vec(&commands) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode launch commands: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::LaunchCommands(LaunchCommandsResponse {
                    request_id: id,
                    commands_json,
                }),
            )
            .await;
        }
        ControlRequest::PrepareWorkspace(r) => {
            // M13d (N4a/N4b/N4c): local mode shells out through the
            // existing `ah agent workspace prepare` flow; remote mode
            // proxies the same JSON payload to the configured REST
            // `ah serve` and requires a remote host handle in return.
            let id = r.request_id;
            let payload: PrepareWorkspaceRequestPayload =
                match serde_json::from_slice(&r.payload_json) {
                    Ok(v) => v,
                    Err(e) => {
                        send(
                            &writer,
                            ControlResponse::decode_error(
                                id,
                                &format!("decode PrepareWorkspaceRequestPayload: {e}"),
                            ),
                        )
                        .await;
                        return;
                    }
                };
            let result: Result<PreparedWorkspace, String> = match remote_workspace.as_ref() {
                Some(remote) => remote.prepare_workspace(&payload).await,
                None => prepare_workspace_local(&payload).await,
            };
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode PreparedWorkspace result: {e}"),
                        ),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::PrepareWorkspace(PrepareWorkspaceResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::CleanupWorkspace(r) => {
            let id = r.request_id;
            let cleanup_token = String::from_utf8_lossy(&r.cleanup_token).to_string();
            let exec_path =
                std::path::PathBuf::from(String::from_utf8_lossy(&r.exec_path).to_string());
            let result: Result<(), String> = match remote_workspace.as_ref() {
                Some(remote) => remote.cleanup_workspace(&cleanup_token, &exec_path).await,
                None => cleanup_workspace_local(&cleanup_token, &exec_path).await,
            };
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode CleanupWorkspace result: {e}"),
                        ),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::CleanupWorkspace(CleanupWorkspaceResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::OpenSessionSocketTunnel(r) => {
            // M13e2 (N6a): handled inline by `serve_control_socket_with_tunnel`
            // before dispatch. Reaching here means the caller used the
            // tunnel-less wrapper (`serve_control_socket`) — return a clear
            // unimplemented error so the client sees a typed response.
            let id = r.request_id;
            send(
                &writer,
                ControlResponse::OpenSessionSocketTunnel(OpenSessionSocketTunnelResponse {
                    request_id: id,
                    ok: false,
                    error: b"session-socket tunnel resolver not configured".to_vec(),
                }),
            )
            .await;
        }
        ControlRequest::MintUiCredential(r) => {
            // Answered by the connection loop, which knows the peer; a
            // request that reaches the dispatcher is refused.
            send(
                &writer,
                ControlResponse::MintUiCredential(MintUiCredentialResponse {
                    request_id: r.request_id,
                    ok: false,
                    secret: Vec::new(),
                    error: b"UI credentials are minted only by the connection loop".to_vec(),
                }),
            )
            .await;
        }
        ControlRequest::MintSessionCapability(r) => {
            // Answered by the connection loop, which knows the peer.
            send(
                &writer,
                ControlResponse::MintSessionCapability(MintSessionCapabilityResponse {
                    request_id: r.request_id,
                    ok: false,
                    token: Vec::new(),
                    session_url: Vec::new(),
                    error: b"session capabilities are minted only by the connection loop".to_vec(),
                }),
            )
            .await;
        }
        ControlRequest::ReconcileFleet(r) => {
            // Fleet Connect M2 (Auto-Daemonization.md §_Automatic fleet
            // enrollment_ step 2). The reconciler itself lives in `ah-cli`;
            // this arm only carries its answer, and answers honestly when no
            // reconciler was injected.
            let id = r.request_id;
            let result: Result<String, String> = match fleet_reconciler.as_ref() {
                Some(reconcile) => reconcile().await,
                None => Err(FLEET_RECONCILER_UNCONFIGURED.to_string()),
            };
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode ReconcileFleet result: {e}"),
                        ),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::ReconcileFleet(ReconcileFleetResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::GetServerConnections(r) => {
            // Federated-Remote-Daemon M1: the pool's rows carry no credential
            // (`ServerConnectionStatus`), so any local peer may read them.
            let id = r.request_id;
            let result: Result<Vec<ServerConnectionStatus>, String> = match upstream {
                Some(upstream) => Ok(upstream.pool().status()),
                None => Err(SERVER_POOL_UNCONFIGURED.to_string()),
            };
            match serde_json::to_vec(&result) {
                Ok(result_json) => {
                    send(
                        &writer,
                        ControlResponse::GetServerConnections(GetServerConnectionsResponse {
                            request_id: id,
                            result_json,
                        }),
                    )
                    .await;
                }
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode GetServerConnections result: {e}"),
                        ),
                    )
                    .await;
                }
            }
        }
        ControlRequest::GetRemoteSessions(r) => {
            // Federated-Remote-Daemon M2: the index carries session ids,
            // statuses, agents and credential-free repository URLs only.
            let id = r.request_id;
            let result: Result<RemoteSessionsSnapshot, String> = match upstream {
                Some(upstream) => Ok(upstream.snapshot()),
                None => Err(SERVER_POOL_UNCONFIGURED.to_string()),
            };
            match serde_json::to_vec(&result) {
                Ok(result_json) => {
                    send(
                        &writer,
                        ControlResponse::GetRemoteSessions(GetRemoteSessionsResponse {
                            request_id: id,
                            result_json,
                        }),
                    )
                    .await;
                }
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode GetRemoteSessions result: {e}"),
                        ),
                    )
                    .await;
                }
            }
        }
        // Federated-Remote-Daemon M3: routed session operations.
        ControlRequest::GetSession(r) => {
            let id = r.request_id;
            let request = routed_request(&r.session_id, &r.server, Ok(SessionOperation::Get));
            let result_json = route_session(upstream, request).await;
            send(
                &writer,
                ControlResponse::GetSession(SessionRouteResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::StopSession(r) => {
            let id = r.request_id;
            let reason = String::from_utf8_lossy(&r.reason).to_string();
            let operation = SessionOperation::Stop {
                reason: (!reason.is_empty()).then_some(reason),
            };
            let request = routed_request(&r.session_id, &r.server, Ok(operation));
            let result_json = route_session(upstream, request).await;
            send(
                &writer,
                ControlResponse::StopSession(SessionRouteResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::SendSessionPrompt(r) => {
            let id = r.request_id;
            let operation = serde_json::from_slice(&r.prompt_json)
                .map(SessionOperation::Prompt)
                .map_err(|e| format!("decode the SessionPromptRequest: {e}"));
            let request = routed_request(&r.session_id, &r.server, operation);
            let result_json = route_session(upstream, request).await;
            send(
                &writer,
                ControlResponse::SendSessionPrompt(SessionRouteResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::GetSessionDiff(r) => {
            let id = r.request_id;
            let path = String::from_utf8_lossy(&r.path).to_string();
            let query = if r.query_json.is_empty() {
                Ok(Default::default())
            } else {
                serde_json::from_slice(&r.query_json)
                    .map_err(|e| format!("decode the SessionFileDiffQuery: {e}"))
            };
            let operation = query.map(|query| SessionOperation::Diff {
                path: (!path.is_empty()).then_some(path),
                query,
            });
            let request = routed_request(&r.session_id, &r.server, operation);
            let result_json = route_session(upstream, request).await;
            send(
                &writer,
                ControlResponse::GetSessionDiff(SessionRouteResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::GetSessionTimeline(r) => {
            let id = r.request_id;
            let request = routed_request(&r.session_id, &r.server, Ok(SessionOperation::Timeline));
            let result_json = route_session(upstream, request).await;
            send(
                &writer,
                ControlResponse::GetSessionTimeline(SessionRouteResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        // Answered by the connection loop, which holds the state they need;
        // they never reach here.
        ControlRequest::AttachSessionTerminal(r) => {
            send(
                &writer,
                ControlResponse::internal(r.request_id, "AttachSessionTerminal is per connection"),
            )
            .await;
        }
        ControlRequest::SubscribeSessionEvents(r) => {
            send(
                &writer,
                ControlResponse::internal(r.request_id, "SubscribeSessionEvents is per connection"),
            )
            .await;
        }
        ControlRequest::UnsubscribeSessionEvents(r) => {
            send(
                &writer,
                ControlResponse::internal(
                    r.request_id,
                    "UnsubscribeSessionEvents is per connection",
                ),
            )
            .await;
        }
    }
}

/// A [`SessionRequest`] from a routed request's wire fields; `Err` when the
/// operation's payload did not decode.
fn routed_request(
    session_id: &[u8],
    server: &[u8],
    operation: Result<SessionOperation, String>,
) -> Result<SessionRequest, String> {
    let server = String::from_utf8_lossy(server).to_string();
    Ok(SessionRequest {
        session_id: String::from_utf8_lossy(session_id).to_string(),
        server: (!server.is_empty()).then_some(server),
        operation: operation?,
    })
}

/// Federated-Remote-Daemon M3: run `request` through the routing table and
/// encode the `Result<SessionRouteReply, String>` the reply carries. A daemon
/// without an upstream broker answers `Err`, so the caller keeps its local
/// path.
async fn route_session(
    upstream: Option<&UpstreamBroker>,
    request: Result<SessionRequest, String>,
) -> Vec<u8> {
    let result: Result<SessionRouteReply, String> = match (upstream, request) {
        (None, _) => Err(SERVER_POOL_UNCONFIGURED.to_string()),
        (Some(_), Err(error)) => Err(error),
        (Some(upstream), Ok(request)) => upstream.router().route(&request).await,
    };
    encode_route_result(result)
}

/// The `result_json` of a [`SessionRouteResponse`].
fn encode_route_result(result: Result<SessionRouteReply, String>) -> Vec<u8> {
    serde_json::to_vec(&result).unwrap_or_else(|e| {
        // A reply is plain data; this cannot fail, but never leave the
        // caller without an answer.
        serde_json::to_vec(&Err::<SessionRouteReply, String>(format!(
            "encode the routed session reply: {e}"
        )))
        .unwrap_or_default()
    })
}

/// One connection's elevated session subscriptions, by subscription id. Each
/// forwarding task owns its [`crate::adaptive_stream::ElevatedSubscription`];
/// aborting the task drops it, which counts the elevation down.
#[derive(Default)]
struct SessionSubscriptions {
    tasks: std::collections::HashMap<u64, tokio::task::JoinHandle<()>>,
}

impl SessionSubscriptions {
    fn insert(&mut self, subscription_id: u64, task: tokio::task::JoinHandle<()>) {
        // Forget tasks that ended on their own (their peer stopped reading).
        self.tasks.retain(|_, task| !task.is_finished());
        self.tasks.insert(subscription_id, task);
    }

    /// End subscription `subscription_id`; `false` when this connection does
    /// not hold it.
    fn remove(&mut self, subscription_id: u64) -> bool {
        match self.tasks.remove(&subscription_id) {
            Some(task) => {
                task.abort();
                true
            }
            None => false,
        }
    }
}

impl Drop for SessionSubscriptions {
    fn drop(&mut self) {
        for (_, task) in self.tasks.drain() {
            task.abort();
        }
    }
}

/// Answer a `SubscribeSessionEvents`: elevate the session and forward its
/// frames to this connection until it unsubscribes or closes.
fn subscribe_session_events(
    request: &SubscribeSessionEventsRequest,
    upstream: Option<&UpstreamBroker>,
    writer: &Arc<Mutex<ControlWriter>>,
    next_subscription_id: &AtomicU64,
    subscriptions: &mut SessionSubscriptions,
) -> SubscribeSessionEventsResponse {
    let refuse = |error: String| SubscribeSessionEventsResponse {
        request_id: request.request_id,
        ok: false,
        subscription_id: 0,
        server: Vec::new(),
        error: error.into_bytes(),
    };
    let Some(upstream) = upstream else {
        return refuse(SERVER_POOL_UNCONFIGURED.to_string());
    };
    let session_id = String::from_utf8_lossy(&request.session_id).to_string();
    let server = String::from_utf8_lossy(&request.server).to_string();
    let subscribed = if server.is_empty() {
        upstream.streams().subscribe(&session_id)
    } else {
        upstream.streams().subscribe_on(&server, &session_id)
    };
    let mut subscription = match subscribed {
        Ok(subscription) => subscription,
        Err(error) => return refuse(error.to_string()),
    };
    let subscription_id = next_subscription_id.fetch_add(1, Ordering::SeqCst);
    let server = subscription.server().to_string();
    let writer = Arc::clone(writer);
    let task = tokio::spawn(async move {
        loop {
            let frame = match subscription.recv().await {
                Ok(frame) => frame,
                Err(RecvError::Lagged(_)) => {
                    if !try_send(&writer, ControlResponse::lagged(subscription_id)).await {
                        return;
                    }
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            let ended = matches!(frame, ElevatedFrame::Ended { .. });
            let frame_json = match serde_json::to_vec(&frame) {
                Ok(json) => json,
                Err(error) => {
                    warn!(?error, "encode an elevated session frame failed");
                    continue;
                }
            };
            if !try_send(
                &writer,
                ControlResponse::SessionStreamFrame(SessionStreamFramePush {
                    subscription_id,
                    frame_json,
                }),
            )
            .await
                || ended
            {
                // The peer stopped reading, or the session's streams are
                // over: dropping the subscription counts the elevation down.
                return;
            }
        }
    });
    subscriptions.insert(subscription_id, task);
    SubscribeSessionEventsResponse {
        request_id: request.request_id,
        ok: true,
        subscription_id,
        server: server.into_bytes(),
        error: Vec::new(),
    }
}

async fn send(writer: &Arc<Mutex<ControlWriter>>, response: ControlResponse) {
    let mut guard = writer.lock().await;
    if let Err(err) = response.write_to(&mut *guard).await {
        warn!(?err, "control socket write failed");
    }
}

async fn try_send(writer: &Arc<Mutex<ControlWriter>>, response: ControlResponse) -> bool {
    let mut guard = writer.lock().await;
    response.write_to(&mut *guard).await.is_ok()
}

#[cfg(all(test, unix))]
mod ui_credential_tests {
    //! SDS5: the control socket mints a UI credential only for an attested
    //! peer, only with a minter, and only of a known kind, and revokes a
    //! connection-bound GUI token when its connection closes.
    //!
    //! The gate tests use a minter closure returning a fixed invented string,
    //! because what is under test is the gate in front of it. The
    //! connection-binding tests use the real store
    //! (`ah_rest_server::data_auth::UiAuth`) behind the real connection loop
    //! over a real Unix socket, so what they count is what the daemon counts.
    //! Their task manager answers nothing: a `MintUiCredential` never reaches
    //! it. The real daemon's refusal of a sandboxed peer is tested in
    //! `crates/ah-cli/tests/daemon_rest.rs`.
    use super::*;
    // Every user of these is a `cfg(target_os = "linux")` test below, so on
    // any other target they are unused and the workspace's `-D warnings`
    // clippy hook refuses the build. The gate matches its users'.
    #[cfg(target_os = "linux")]
    use ah_rest_server::data_auth::{
        MAX_OUTSTANDING_UI_SECRETS, UiAuth, UiCredentialKind, UiSecretId,
    };

    fn minter() -> UiCredentialMinter {
        UiCredentialMinter::new(|kind| Ok(format!("invented-credential-{kind}")), |_| Ok(0))
    }

    /// The daemon's own wiring of the store (`ah-cli`'s
    /// `ui_credential_minter_for`), repeated here because `ah-server` cannot
    /// depend on `ah-cli`.
    #[cfg(target_os = "linux")]
    fn store_minter(auth: Arc<UiAuth>) -> UiCredentialMinter {
        let revoker = Arc::clone(&auth);
        UiCredentialMinter::new(
            move |kind| {
                let kind = match kind {
                    UI_CREDENTIAL_LOGIN_CODE => UiCredentialKind::LoginCode,
                    UI_CREDENTIAL_GUI_TOKEN => UiCredentialKind::GuiToken,
                    other => return Err(format!("unknown UI credential kind {other}")),
                };
                auth.mint(kind).map_err(|error| error.to_string())
            },
            move |id| revoker.revoke(id).map_err(|error| error.to_string()),
        )
    }

    fn request(kind: u8) -> MintUiCredentialRequest {
        MintUiCredentialRequest {
            request_id: 3,
            kind,
        }
    }

    fn no_bound() -> ConnectionBoundCredentials {
        ConnectionBoundCredentials::new(None, None)
    }

    #[cfg(target_os = "linux")]
    async fn own_process_peer() -> (ah_ipc::PeerProcess, tokio::net::UnixStream) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");
        let client = tokio::net::UnixStream::connect(&path).await.expect("connect");
        let (server, _) = listener.accept().await.expect("accept");
        (ah_ipc::PeerProcess::of_unix_stream(&server), client)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_attested_peer_gets_a_credential_of_a_known_kind_only() {
        let (peer, _client) = own_process_peer().await;
        let control_peer = ControlPeer::new(peer, Some(minter()));
        let minted = mint_ui_credential(
            &request(UI_CREDENTIAL_LOGIN_CODE),
            &control_peer,
            &mut no_bound(),
        );
        assert!(minted.ok);
        assert_eq!(minted.request_id, 3);
        assert_eq!(minted.secret, b"invented-credential-1".to_vec());

        // A connection-bound token is a GUI token in the store, and is
        // recorded for revocation; a plain GUI token is not.
        let mut bound = no_bound();
        let connection_bound = mint_ui_credential(
            &request(UI_CREDENTIAL_CONNECTION_GUI_TOKEN),
            &control_peer,
            &mut bound,
        );
        assert!(connection_bound.ok);
        assert_eq!(connection_bound.secret, b"invented-credential-2".to_vec());
        assert_eq!(
            bound.ids,
            vec![UiSecretId::of("invented-credential-2")],
            "the connection-bound token is recorded by its digest"
        );
        let mut unbound = no_bound();
        assert!(
            mint_ui_credential(
                &request(UI_CREDENTIAL_GUI_TOKEN),
                &control_peer,
                &mut unbound
            )
            .ok
        );
        assert!(
            unbound.ids.is_empty(),
            "a GUI token outlives its connection"
        );

        let unknown_kind = mint_ui_credential(&request(99), &control_peer, &mut no_bound());
        assert!(!unknown_kind.ok);
        assert!(unknown_kind.secret.is_empty());

        let (peer, _client) = own_process_peer().await;
        let without_minter = mint_ui_credential(
            &request(UI_CREDENTIAL_GUI_TOKEN),
            &ControlPeer::new(peer, None),
            &mut no_bound(),
        );
        assert!(!without_minter.ok);
        assert!(without_minter.secret.is_empty());
    }

    /// A connection whose peer the kernel did not describe is refused even
    /// with a minter (off Windows, where named pipes cannot be attested yet).
    #[cfg(unix)]
    #[tokio::test]
    async fn an_unattested_peer_gets_nothing() {
        let control_peer = ControlPeer::new(ah_ipc::PeerProcess::unknown(), Some(minter()));
        let mut bound = no_bound();
        let refused = mint_ui_credential(
            &request(UI_CREDENTIAL_CONNECTION_GUI_TOKEN),
            &control_peer,
            &mut bound,
        );
        assert!(!refused.ok);
        assert!(refused.secret.is_empty());
        assert!(bound.ids.is_empty());
        let reason = String::from_utf8_lossy(&refused.error);
        assert!(reason.contains("could not be attested"), "{reason}");
        assert!(
            !mint_ui_credential(
                &request(UI_CREDENTIAL_GUI_TOKEN),
                &ControlPeer::anonymous(),
                &mut no_bound()
            )
            .ok
        );
    }

    /// One control-socket connection, served by the real connection loop
    /// with the real store, from a peer the kernel attests (this process).
    #[cfg(target_os = "linux")]
    struct ServedConnection {
        client: BoxedIpcStream,
        served: tokio::task::JoinHandle<Result<()>>,
    }

    #[cfg(target_os = "linux")]
    async fn serve_one(
        listener: &tokio::net::UnixListener,
        path: &std::path::Path,
        auth: &Arc<UiAuth>,
    ) -> ServedConnection {
        let client = tokio::net::UnixStream::connect(path).await.expect("connect");
        let (server, _) = listener.accept().await.expect("accept");
        let peer = ah_ipc::PeerProcess::of_unix_stream(&server);
        let control_peer = ControlPeer::new(peer, Some(store_minter(Arc::clone(auth))));
        let served = tokio::spawn(serve_daemon_control_socket(
            Arc::new(NoTaskManager),
            server,
            None,
            None,
            None,
            control_peer,
            None,
        ));
        ServedConnection {
            client: Box::new(client),
            served,
        }
    }

    #[cfg(target_os = "linux")]
    impl ServedConnection {
        async fn mint(&mut self, kind: u8) -> String {
            crate::rpc::client::request_ui_credential_on_stream(&mut self.client, kind)
                .await
                .expect("the daemon mints for this process")
        }

        /// Close the client end and wait until the loop has ended.
        async fn close(self) {
            drop(self.client);
            tokio::time::timeout(std::time::Duration::from_secs(10), self.served)
                .await
                .expect("the loop ends when the peer closes")
                .expect("join")
                .expect("the loop ends cleanly");
        }
    }

    /// A connection-bound GUI token works while its connection is open and is
    /// refused once it closes; a plain GUI token minted on the same
    /// connection keeps working (the Electron GUI depends on that).
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connection_bound_token_dies_with_its_connection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");
        let auth = Arc::new(UiAuth::new());

        let mut connection = serve_one(&listener, &path, &auth).await;
        let bound = connection.mint(UI_CREDENTIAL_CONNECTION_GUI_TOKEN).await;
        let gui = connection.mint(UI_CREDENTIAL_GUI_TOKEN).await;
        assert!(
            auth.authenticate(&bound),
            "live while the connection is open"
        );
        assert!(auth.authenticate(&gui));
        assert_eq!(auth.outstanding().expect("count"), 2);

        connection.close().await;
        assert!(
            !auth.authenticate(&bound),
            "revoked when the connection closed"
        );
        assert!(
            auth.authenticate(&gui),
            "a GUI token outlives its connection"
        );
        assert_eq!(auth.outstanding().expect("count"), 1);
    }

    /// A client that runs again and again, each run minting a
    /// connection-bound token and exiting (`ah credentials status` in a status
    /// bar), never accumulates outstanding secrets: more runs than the cap all
    /// succeed and leave nothing behind.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn repeated_short_lived_clients_never_accumulate_ui_secrets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");
        let auth = Arc::new(UiAuth::new());

        for run in 0..MAX_OUTSTANDING_UI_SECRETS + 4 {
            let mut connection = serve_one(&listener, &path, &auth).await;
            let token = connection.mint(UI_CREDENTIAL_CONNECTION_GUI_TOKEN).await;
            assert!(auth.authenticate(&token), "run {run}");
            assert_eq!(auth.outstanding().expect("count"), 1, "run {run}");
            connection.close().await;
        }
        assert_eq!(auth.outstanding().expect("count"), 0);
    }

    /// The task manager of the connection-binding tests. A `MintUiCredential`
    /// is answered by the connection loop and never reaches it.
    #[cfg(target_os = "linux")]
    pub(super) use crate::test_support::NullTaskManager as NoTaskManager;
}

#[cfg(all(test, unix))]
mod session_capability_tests {
    //! Account Limits Dashboard AL2c: the control socket mints a capture
    //! wrapper's limit-ingest capability only for an attested unsandboxed
    //! peer, only with a minter, and only for one to 64 named accounts; a
    //! connection-bound one dies with the connection that minted it. The
    //! minter is the daemon's wiring (`ah-cli`'s
    //! `session_capability_minter_for`) over a real issuer, repeated because
    //! `ah-server` cannot depend on `ah-cli`, so the minted token is checked
    //! as the session listener checks it. The real daemon end to end is
    //! `crates/ah-cli/tests/account_limits_capture_launch.rs`.
    use super::*;
    use ah_rest_server::sdk_auth::SdkTokenIssuer;

    const SESSION_URL: &str = "http://127.0.0.1:41733/api/v1";

    fn minter(issuer: Arc<SdkTokenIssuer>) -> SessionCapabilityMinter {
        let releaser = Arc::clone(&issuer);
        SessionCapabilityMinter::new(
            move |session_id, accounts, binding| {
                let grant = issuer
                    .mint_limit_ingest_token(session_id, accounts, binding)
                    .map_err(|error| error.to_string())?;
                Ok(MintedSessionCapability {
                    token: grant.token,
                    session_url: SESSION_URL.to_string(),
                    lease: grant.lease,
                })
            },
            move |lease| releaser.release_limit_ingest_lease(lease),
        )
    }

    fn request(accounts: &[&str], bind_to_connection: bool) -> MintSessionCapabilityRequest {
        MintSessionCapabilityRequest {
            request_id: 5,
            session_id: b"agent-start-al2c-fixture".to_vec(),
            limit_accounts: accounts.iter().map(|account| account.as_bytes().to_vec()).collect(),
            bind_to_connection,
        }
    }

    fn no_bound() -> ConnectionBoundCredentials {
        ConnectionBoundCredentials::new(None, None)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_attested_peer_gets_a_token_naming_only_its_accounts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");
        let _client = tokio::net::UnixStream::connect(&path).await.expect("connect");
        let (server, _) = listener.accept().await.expect("accept");
        let issuer = Arc::new(SdkTokenIssuer::new_ephemeral());
        let control_peer = ControlPeer::new(ah_ipc::PeerProcess::of_unix_stream(&server), None)
            .with_session_capability_minter(Some(minter(Arc::clone(&issuer))));

        let mut bound = no_bound();
        let minted = mint_session_capability(
            &request(&["claude:work-fixture"], false),
            &control_peer,
            &mut bound,
        );
        assert!(minted.ok, "{minted:?}");
        assert_eq!(minted.request_id, 5);
        assert_eq!(minted.session_url, SESSION_URL.as_bytes().to_vec());
        assert!(
            bound.ingest_leases.is_empty(),
            "a detached token has no lease to release"
        );
        let claims = issuer
            .validate_session_capability(std::str::from_utf8(&minted.token).expect("utf-8"))
            .expect("the session listener accepts it");
        assert_eq!(claims.sid, "agent-start-al2c-fixture");
        assert_eq!(
            claims.limit_accounts,
            vec!["claude:work-fixture".to_string()]
        );
        assert!(claims.sources.is_empty(), "it grants no data source");
        assert!(claims.jti.is_none());

        for refused in [
            request(&[], false),
            request(&["  "], true),
            request(
                &vec!["claude:work-fixture"; MAX_SESSION_CAPABILITY_ACCOUNTS + 1],
                true,
            ),
        ] {
            let reply = mint_session_capability(&refused, &control_peer, &mut bound);
            assert!(!reply.ok && reply.token.is_empty(), "{reply:?}");
        }
        assert!(bound.ingest_leases.is_empty(), "a refusal leases nothing");

        let without_minter = ControlPeer::new(ah_ipc::PeerProcess::of_unix_stream(&server), None);
        let reply = mint_session_capability(
            &request(&["claude:work-fixture"], true),
            &without_minter,
            &mut bound,
        );
        assert!(!reply.ok && reply.token.is_empty());
    }

    /// A peer the kernel did not describe gets nothing, even with a minter,
    /// and leases nothing.
    #[tokio::test]
    async fn an_unattested_peer_gets_no_session_capability() {
        let issuer = Arc::new(SdkTokenIssuer::new_ephemeral());
        let control_peer = ControlPeer::new(ah_ipc::PeerProcess::unknown(), None)
            .with_session_capability_minter(Some(minter(issuer)));
        let mut bound = no_bound();
        let reply = mint_session_capability(
            &request(&["claude:work-fixture"], true),
            &control_peer,
            &mut bound,
        );
        assert!(!reply.ok, "{reply:?}");
        assert!(reply.token.is_empty());
        assert!(bound.ingest_leases.is_empty());
    }

    /// The launcher's lifetime is the token's: a connection-bound
    /// limit-ingest token minted through the real connection loop validates
    /// while the connection is open and nowhere once it closes (the launcher
    /// exited or died), while a detached one minted on the same connection
    /// keeps working until it expires.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connection_bound_ingest_token_dies_with_its_connection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&path).expect("bind");
        let issuer = Arc::new(SdkTokenIssuer::new_ephemeral());

        let client = tokio::net::UnixStream::connect(&path).await.expect("connect");
        let (server, _) = listener.accept().await.expect("accept");
        let control_peer = ControlPeer::new(ah_ipc::PeerProcess::of_unix_stream(&server), None)
            .with_session_capability_minter(Some(minter(Arc::clone(&issuer))));
        let served = tokio::spawn(serve_daemon_control_socket(
            Arc::new(super::ui_credential_tests::NoTaskManager),
            server,
            None,
            None,
            None,
            control_peer,
            None,
        ));
        let mut client: BoxedIpcStream = Box::new(client);
        let accounts = ["claude:work-fixture".to_string()];
        let bound = crate::rpc::client::request_session_capability_on_stream(
            &mut client,
            "agent-start-al2c-fixture",
            &accounts,
            true,
        )
        .await
        .expect("the daemon mints for this process");
        let detached = crate::rpc::client::request_session_capability_on_stream(
            &mut client,
            "agent-start-al2c-fixture",
            &accounts,
            false,
        )
        .await
        .expect("the daemon mints for this process");
        assert_eq!(bound.session_url, SESSION_URL);
        assert!(
            issuer.validate_session_capability(&bound.token).is_ok(),
            "live while the connection is open"
        );

        drop(client);
        tokio::time::timeout(std::time::Duration::from_secs(10), served)
            .await
            .expect("the loop ends when the peer closes")
            .expect("join")
            .expect("the loop ends cleanly");
        let refusal = issuer
            .validate_session_capability(&bound.token)
            .expect_err("revoked when the connection closed");
        assert!(
            refusal.to_string().contains("launch has ended"),
            "{refusal}"
        );
        let claims = issuer
            .validate_session_capability(&detached.token)
            .expect("a detached token outlives the connection");
        let lifetime = claims.exp as i64 - chrono::Utc::now().timestamp();
        assert!(
            lifetime <= ah_rest_server::sdk_auth::LIMIT_INGEST_DETACHED_TTL_SECS,
            "a detached token expires within a day: {lifetime} s"
        );
    }
}
