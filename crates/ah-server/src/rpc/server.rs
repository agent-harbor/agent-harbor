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
    ControlResponse, DesktopGrantsRequest, DesktopGrantsResponse, DesktopRequest,
    DesktopRequestGrantRequest, DesktopRequestGrantResponse, DesktopResponse,
    GetFleetEnrollmentsResponse, GetFleetTargetsResponse, GetInitialTasksResponse,
    GetRemoteSessionsResponse, GetServerConnectionsResponse, LaunchCommandsResponse,
    LaunchTaskResponse, MintBrowserSessionRequest, MintBrowserSessionResponse,
    MintDesktopCapabilityRequest, MintDesktopCapabilityResponse, MintSessionCapabilityRequest,
    MintSessionCapabilityResponse, MintUiCredentialRequest, MintUiCredentialResponse,
    OpenSessionSocketTunnelResponse, PrepareSessionResponse, PrepareWorkspaceResponse,
    QueueWriteWireResponse, ReconcileFleetResponse, RegisterExternalSessionResponse,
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

/// Login-First-Onboarding M6: the daemon-side callable that answers the
/// `GetFleetEnrollments` control RPC with this daemon's own fleet enrollments.
///
/// Injected for the same reason as [`FleetReconciler`]: the enrollment pool and
/// its status row type live in `ah-cli`. The `Ok` payload is the JSON array of
/// rows `ah login status` renders
/// (`ah_cli::enroll::control_protocol::EnrollmentStatus`). It is a pure read:
/// rows carry names, addresses, states and certificate validity, never a
/// credential (specs/Fleet-Observability.md FOBS-AREQ4).
pub type FleetStatusReporter = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync
        + 'static,
>;

/// What a daemon with no fleet status reporter wired in answers
/// `GetFleetEnrollments` with: an error, so a caller can tell "this daemon runs
/// no enrollments" (an empty list) from "this daemon cannot say".
pub const FLEET_STATUS_UNCONFIGURED: &str = "fleet enrollment status not configured in this daemon";

/// Daemon-as-single-writer: the daemon-side callable that performs the viewer
/// queue write a `QueueWrite` control request carries
/// (`specs/Agent-Notification-Channel.md` § "The daemon is the single writer").
///
/// Injected for the same reason as [`FleetStatusReporter`]: the daemon's queue,
/// its allowlist and the workspace feed live in `ah-cli` and below, none of
/// which this crate depends on. The first argument is the request's JSON
/// payload and the `Ok` value the JSON reply; both are defined by
/// `ah_notification_routing::queue_forward`. The second is the peer's process
/// id as the kernel reports it, `None` where it cannot: the writer bounds how
/// many forwarded-read waits one peer process holds at once
/// (`ah_notification_routing::READ_MAX_WAITS_PER_PEER`).
pub type QueueWriter = Arc<
    dyn Fn(Vec<u8>, Option<i32>) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>>
        + Send
        + Sync
        + 'static,
>;

/// What a daemon with no queue writer wired in answers `QueueWrite` with. The
/// viewer reads it as "write the file yourself".
pub const QUEUE_WRITER_UNCONFIGURED: &str = "queue writer not configured in this daemon";

/// RA-M1b S2: the daemon-side callable that performs a wrapper's write to the
/// session registry (`daemon.sqlite`) that a `SessionWrite` control request
/// carries. Injected for the reason [`QueueWriter`] is (the registry code
/// lives in `ah-cli`); the argument is the request's JSON payload and the `Ok`
/// value the JSON reply, both defined by `ah-cli`'s `session_write`.
pub type SessionWriter = Arc<
    dyn Fn(Vec<u8>) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>>
        + Send
        + Sync
        + 'static,
>;

/// What a daemon with no session writer wired in answers `SessionWrite` with.
/// The wrapper reads it as "write the registry yourself".
pub const SESSION_WRITER_UNCONFIGURED: &str = "session writer not configured in this daemon";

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
    if let Ok(token) = ah_proc_contain::server_secrets::var("AH_REST_TOKEN") {
        if !token.is_empty() {
            return AuthConfig::with_api_key(token);
        }
    }
    if let Ok(token) = ah_proc_contain::server_secrets::var("AH_REST_BEARER") {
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

/// Mints the browser session of a directly launched sandboxed agent (AQ6,
/// `MintBrowserSession`; `specs/Browser-Automation/Browser-Command.md` §
/// "From inside a sandbox"): `(requested session id or "", granted
/// browser-profile sources, allow_network)` to the session's id, the agent's
/// environment and the session's lease, or the refusal. The session lives
/// while the lease does: the connection loop holds it in
/// [`ConnectionBoundCredentials`], so the session ends when the launcher's
/// control connection closes, however that happens. Called only for a peer
/// [`authorize_ui_credential_peer`] accepted.
#[derive(Clone)]
pub struct BrowserSessionMinter {
    mint: Arc<BrowserSessionMintFn>,
}

/// What [`BrowserSessionMinter`]'s mint returns.
pub struct MintedBrowserSession {
    pub session_id: String,
    /// The agent's environment entries; they carry the token. Never logged.
    pub env: Vec<(String, String)>,
    /// Ends the session when dropped.
    pub lease: Box<dyn Send + Sync>,
}

/// [`BrowserSessionMinter`]'s mint.
type BrowserSessionMintFn = dyn Fn(
        String,
        Vec<String>,
        bool,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<MintedBrowserSession, String>> + Send>,
    > + Send
    + Sync
    + 'static;

impl BrowserSessionMinter {
    /// A minter over `mint` (see the type's documentation).
    pub fn new<F, Fut>(mint: F) -> Self
    where
        F: Fn(String, Vec<String>, bool) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<MintedBrowserSession, String>> + Send + 'static,
    {
        Self {
            mint: Arc::new(move |id, sources, network| Box::pin(mint(id, sources, network))),
        }
    }
}

/// The most browser profiles one `MintBrowserSession` may name.
const MAX_BROWSER_SESSION_PROFILES: usize = 16;

/// Answer a `MintBrowserSession` for `control_peer` (AQ6). The peer must
/// attest unsandboxed, as for a UI credential: a sandboxed agent reaches the
/// control socket, and a session of its own choosing would carry a grant its
/// launcher did not give. The session's lease is recorded in `bound`, which
/// ends the session when the connection ends.
async fn mint_browser_session(
    request: &MintBrowserSessionRequest,
    control_peer: &ControlPeer,
    bound: &mut ConnectionBoundCredentials,
) -> MintBrowserSessionResponse {
    let refuse = |reason: String| {
        warn!(
            target: "ah_audit",
            event = "browser_session_refused",
            reason = %reason,
            "refused a direct launch's browser session on the control socket"
        );
        MintBrowserSessionResponse {
            request_id: request.request_id,
            ok: false,
            session_id: Vec::new(),
            env_json: Vec::new(),
            error: reason.into_bytes(),
        }
    };
    let Ok(session_id) = std::str::from_utf8(&request.session_id) else {
        return refuse("the session id is not UTF-8".to_string());
    };
    if request.browser_profiles.is_empty()
        || request.browser_profiles.len() > MAX_BROWSER_SESSION_PROFILES
    {
        return refuse(format!(
            "a browser session names 1 to {MAX_BROWSER_SESSION_PROFILES} browser profiles"
        ));
    }
    let mut sources = Vec::with_capacity(request.browser_profiles.len());
    for source in &request.browser_profiles {
        match std::str::from_utf8(source) {
            Ok(source) if !source.trim().is_empty() => sources.push(source.trim().to_string()),
            _ => return refuse("a browser profile source is empty or not UTF-8".to_string()),
        }
    }
    if let Err(reason) = authorize_ui_credential_peer(&control_peer.peer) {
        return refuse(reason);
    }
    let Some(minter) = control_peer.browser_session_minter.as_ref() else {
        return refuse(
            "this daemon starts no browser sessions (it has no session listener)".to_string(),
        );
    };
    match (minter.mint)(
        session_id.to_string(),
        sources.clone(),
        request.allow_network,
    )
    .await
    {
        Ok(minted) => {
            let env_json = match serde_json::to_vec(&minted.env) {
                Ok(json) => json,
                Err(error) => return refuse(format!("encode the session's environment: {error}")),
            };
            tracing::info!(
                target: "ah_audit",
                event = "browser_session_started",
                session_id = %minted.session_id,
                sources = ?sources,
                allow_network = request.allow_network,
                peer_pid = ?control_peer.peer.pid(),
                "started a direct launch's browser session on the control socket"
            );
            bound.browser_session_leases.push(minted.lease);
            MintBrowserSessionResponse {
                request_id: request.request_id,
                ok: true,
                session_id: minted.session_id.into_bytes(),
                env_json,
                error: Vec::new(),
            }
        }
        Err(reason) => refuse(reason),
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
    /// AQ6: the leases of the browser sessions this connection started;
    /// dropping one ends its session.
    browser_session_leases: Vec<Box<dyn Send + Sync>>,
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
            browser_session_leases: Vec::new(),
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
    /// Whether the caller read the connection's kernel peer credentials at
    /// all. `false` for [`Self::anonymous`], the entry point that serves a
    /// connection without looking at who is on it; see
    /// [`authorize_session_steering`].
    attested: bool,
    ui_minter: Option<UiCredentialMinter>,
    session_minter: Option<SessionCapabilityMinter>,
    /// AQ6: starts a direct launch's browser session (`MintBrowserSession`).
    browser_session_minter: Option<BrowserSessionMinter>,
    /// The desktop input service (GA7, DMI-AREQ1). `None` on a daemon with no
    /// desktop backend, which answers desktop requests `backend-unavailable`.
    desktop: Option<Arc<crate::desktop_input::DesktopService>>,
    /// Answers `GetFleetEnrollments` (Login-First-Onboarding M6). `None` on a
    /// daemon with no fleet enrollment pool, which answers it with
    /// [`FLEET_STATUS_UNCONFIGURED`].
    fleet_status: Option<FleetStatusReporter>,
    /// Performs `QueueWrite` requests. `None` on a daemon with no notification
    /// queue, which answers them with [`QUEUE_WRITER_UNCONFIGURED`].
    queue_writer: Option<QueueWriter>,
    /// Performs `SessionWrite` requests (RA-M1b S2). `None` on a daemon with no
    /// session registry writer, which answers them with
    /// [`SESSION_WRITER_UNCONFIGURED`].
    session_writer: Option<SessionWriter>,
    /// The primary-dashboard registry (M11, AUL-AREQ2). `None` on a daemon
    /// that keeps none, which answers `Dashboard` requests `unconfigured`.
    dashboards: Option<Arc<crate::dashboards::DashboardService>>,
    /// The daemon's supervised launch (Agent Session Supervision §3.2), one
    /// gate shared by every connection so its idempotency spans them. `None`
    /// on a daemon without one, which answers `LaunchSupervisedSession`
    /// `unconfigured`.
    supervised_launch: Option<Arc<crate::supervised_launch::SupervisedLaunchGate>>,
}

impl ControlPeer {
    /// A connection whose peer is unknown and which mints nothing.
    pub fn anonymous() -> Self {
        Self {
            peer: ah_ipc::PeerProcess::unknown(),
            attested: false,
            ui_minter: None,
            session_minter: None,
            browser_session_minter: None,
            desktop: None,
            fleet_status: None,
            queue_writer: None,
            session_writer: None,
            dashboards: None,
            supervised_launch: None,
        }
    }

    /// A connection from `peer`, minting UI credentials with `ui_minter` for
    /// a peer that [`authorize_ui_credential_peer`] accepts.
    pub fn new(peer: ah_ipc::PeerProcess, ui_minter: Option<UiCredentialMinter>) -> Self {
        Self {
            peer,
            attested: true,
            ui_minter,
            session_minter: None,
            browser_session_minter: None,
            desktop: None,
            fleet_status: None,
            queue_writer: None,
            session_writer: None,
            dashboards: None,
            supervised_launch: None,
        }
    }

    /// Whether this connection may act on a session that already exists.
    ///
    /// `steering_request` holds the closed set and the reason each request
    /// is in or out of it; it is wider than typing into a session (it also
    /// covers the socket tunnel, the routed operations and the three
    /// session-id-keyed lifecycle requests). See
    /// [`authorize_session_steering`] for the attestation itself.
    ///
    /// # Errors
    ///
    /// Carries why, for the refusal the client is sent.
    pub fn may_steer_sessions(&self) -> Result<(), String> {
        match self.attested {
            true => authorize_session_steering(&self.peer),
            // A connection served without reading its peer credentials.
            // Only the embedder and test entry points
            // ([`serve_control_socket`] and friends) make one; the daemon
            // builds every peer with [`Self::new`]. Refusing here would
            // refuse every such caller without refusing a single sandboxed
            // one, because nothing sandboxed reaches those listeners.
            false => Ok(()),
        }
    }

    /// Whether this connection may start or reconfigure work: the launch
    /// boundary (`LaunchTask`, `SetMcpConfigPath`, `SaveDraftTask`,
    /// `PrepareWorkspace`; see
    /// `steering_request` for each verdict and [`authorize_work_start`] for
    /// the attestation, which is the steering gate's).
    ///
    /// # Errors
    ///
    /// Carries why, for the refusal the client is sent.
    pub fn may_start_work(&self) -> Result<(), String> {
        match self.attested {
            true => authorize_work_start(&self.peer),
            // Unattested connections, as in [`Self::may_steer_sessions`].
            false => Ok(()),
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

    /// Also start a direct launch's browser session (`MintBrowserSession`,
    /// AQ6) with `minter`, for a peer [`authorize_ui_credential_peer`]
    /// accepts.
    pub fn with_browser_session_minter(mut self, minter: Option<BrowserSessionMinter>) -> Self {
        self.browser_session_minter = minter;
        self
    }

    /// Serve GA7's desktop requests (`ControlRequest::Desktop`,
    /// `DesktopGrants`, `MintDesktopCapability`) from `desktop`. A connection
    /// without one answers them `backend-unavailable`.
    pub fn with_desktop_service(
        mut self,
        desktop: Option<Arc<crate::desktop_input::DesktopService>>,
    ) -> Self {
        self.desktop = desktop;
        self
    }

    /// Answer `GetFleetEnrollments` from `reporter` (Login-First-Onboarding
    /// M6, `ah login status`). A connection without one answers it with
    /// [`FLEET_STATUS_UNCONFIGURED`].
    ///
    /// Carried on the connection rather than threaded through the dispatcher
    /// beside [`FleetReconciler`] because the request is answered in the
    /// connection loop, as the other per-daemon reads that need an injected
    /// service (the desktop requests) are.
    pub fn with_fleet_status(mut self, reporter: Option<FleetStatusReporter>) -> Self {
        self.fleet_status = reporter;
        self
    }

    /// Perform `QueueWrite` requests with `writer` (daemon-as-single-writer).
    /// A connection without one answers them [`QUEUE_WRITER_UNCONFIGURED`].
    pub fn with_queue_writer(mut self, writer: Option<QueueWriter>) -> Self {
        self.queue_writer = writer;
        self
    }

    /// Perform `SessionWrite` requests with `writer` (RA-M1b S2: the daemon is
    /// the registry's only writer). A connection without one answers them
    /// [`SESSION_WRITER_UNCONFIGURED`].
    pub fn with_session_writer(mut self, writer: Option<SessionWriter>) -> Self {
        self.session_writer = writer;
        self
    }

    /// Serve `LaunchSupervisedSession` requests through `gate`, the daemon's
    /// one supervised-launch gate (Agent Session Supervision §3.2). A
    /// connection without one answers them `unconfigured`.
    pub fn with_supervised_launch(
        mut self,
        gate: Option<Arc<crate::supervised_launch::SupervisedLaunchGate>>,
    ) -> Self {
        self.supervised_launch = gate;
        self
    }

    /// Serve `Dashboard` requests from `dashboards`, the daemon's one shared
    /// registry (M11). A connection without one answers them `unconfigured`.
    pub fn with_dashboards(
        mut self,
        dashboards: Option<Arc<crate::dashboards::DashboardService>>,
    ) -> Self {
        self.dashboards = dashboards;
        self
    }
}

/// Perform a viewer's queue write and wrap the answer. The reply's
/// `result_json` is a JSON `Result<serde_json::Value, String>`: the writer's
/// JSON reply on `Ok`, and on `Err` why the daemon could not even attempt it.
async fn answer_queue_write(
    request: &ah_core::control_plane_wire::QueueWriteWireRequest,
    control_peer: &ControlPeer,
) -> ControlResponse {
    let result: Result<serde_json::Value, String> =
        match control_peer.queue_writer.as_ref() {
            Some(write) => write(request.payload_json.clone(), control_peer.peer.pid())
                .await
                .and_then(|raw| {
                    serde_json::from_slice(&raw)
                        .map_err(|e| format!("decode the queue write reply: {e}"))
                }),
            None => Err(QUEUE_WRITER_UNCONFIGURED.to_string()),
        };
    match serde_json::to_vec(&result) {
        Ok(result_json) => ControlResponse::QueueWrite(QueueWriteWireResponse {
            request_id: request.request_id,
            result_json,
        }),
        Err(e) => ControlResponse::internal(
            request.request_id,
            &format!("encode QueueWrite result: {e}"),
        ),
    }
}

/// Perform a wrapper's session-registry write and wrap the answer. The reply's
/// `result_json` is a JSON `Result<serde_json::Value, String>`: the writer's
/// JSON reply on `Ok`, and on `Err` why the daemon could not even attempt it.
async fn answer_session_write(
    request: &ah_core::control_plane_wire::SessionWriteWireRequest,
    control_peer: &ControlPeer,
) -> ControlResponse {
    let result: Result<serde_json::Value, String> = match control_peer.session_writer.as_ref() {
        Some(write) => write(request.payload_json.clone()).await.and_then(|raw| {
            serde_json::from_slice(&raw).map_err(|e| format!("decode the session write reply: {e}"))
        }),
        None => Err(SESSION_WRITER_UNCONFIGURED.to_string()),
    };
    match serde_json::to_vec(&result) {
        Ok(result_json) => {
            ControlResponse::SessionWrite(ah_core::control_plane_wire::SessionWriteWireResponse {
                request_id: request.request_id,
                result_json,
            })
        }
        Err(e) => ControlResponse::internal(
            request.request_id,
            &format!("encode SessionWrite result: {e}"),
        ),
    }
}

/// Answer `GetFleetEnrollments` with the reporter's rows, or with an `Err`
/// naming why there are none to give. The reply's `result_json` is a JSON
/// `Result<serde_json::Value, String>` whose `Ok` is the reporter's array.
async fn answer_fleet_enrollments(request_id: u64, control_peer: &ControlPeer) -> ControlResponse {
    let result: Result<serde_json::Value, String> = match control_peer.fleet_status.as_ref() {
        Some(report) => report().await.and_then(|raw| {
            serde_json::from_str(&raw).map_err(|e| format!("decode fleet enrollment rows: {e}"))
        }),
        None => Err(FLEET_STATUS_UNCONFIGURED.to_string()),
    };
    match serde_json::to_vec(&result) {
        Ok(result_json) => ControlResponse::GetFleetEnrollments(GetFleetEnrollmentsResponse {
            request_id,
            result_json,
        }),
        Err(e) => ControlResponse::internal(
            request_id,
            &format!("encode GetFleetEnrollments result: {e}"),
        ),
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

/// Whether `peer` may **steer** a session over the control socket:
/// `StopTask`, `ClearTask` and `SendPrompt`.
///
/// The same rule, and the same kernel attestation, as the recorder's own
/// steering socket (`ah_core::recorder_control::authorize_steering`) and the
/// UI-credential mint above: a process the kernel places inside a sandbox is
/// refused, whatever it names and whatever it presents.
///
/// # Why these three
///
/// Sandboxed agents can reach the control socket — they are handed its path
/// so they can report their own events and subscribe to prompts — and these
/// three are the operations that act on a session rather than describing
/// one. `SendPrompt` types into it, `StopTask` ends its run and `ClearTask`
/// discards it. Listing sessions, reading drafts and fetching an execution
/// are reads, and an agent that may see them is not thereby able to change
/// anything.
///
/// Without this, "the investigator … cannot send input to the stalled
/// session, resume it or end it"
/// (`specs/Halt-Discovery.md` § "Investigation of silent sessions") was true
/// of the recorder's follower socket and false of the daemon's control
/// plane, which is the route a sandboxed agent actually has. The investigating
/// session Halt-Discovery H4 launches is the first Agent Harbor process that
/// runs as this user and must *not* hold the user's own authority, so the
/// rule that was adequate while every peer was the user is no longer.
///
/// Windows cannot attest a named-pipe peer
/// (`issues/2026-10-13-windows-cannot-attest-a-recorder-control-peer.org`);
/// there the pipe's owner-only access is the boundary, exactly as it is for
/// [`authorize_ui_credential_peer`].
/// `Unknown` is refused, which is deliberate and bounded: the supported
/// platform set is Linux, macOS and Windows. Linux attests through the PID
/// namespace and macOS through `LOCAL_PEERPID`, and Windows is exempt below.
/// On any other Unix `sandbox_attestation` returns `Unknown` and every
/// steering call is refused — failing closed on a platform Agent Harbor does
/// not ship rather than failing open on one it does.
pub fn authorize_session_steering(peer: &ah_ipc::PeerProcess) -> Result<(), String> {
    authorize_unsandboxed(peer, "steer a session")
}

/// Whether `peer` may start or reconfigure work through the daemon: ask it to
/// launch (`LaunchTask`, locally or on a connected server), point the MCP
/// configuration of every session it prepares next at a path
/// (`SetMcpConfigPath`), write a draft (`SaveDraftTask`), or prepare a
/// workspace at a path of its choosing (`PrepareWorkspace`).
///
/// The same attestation as [`authorize_session_steering`], with its own
/// wording: a sandboxed process that may not steer a session may not conjure
/// one or reconfigure the next one either, since the daemon launches it
/// outside that sandbox's policy (`specs/Halt-Discovery.md` § "Investigation
/// of silent sessions", the launch boundary decided on 2026-11-25).
pub fn authorize_work_start(peer: &ah_ipc::PeerProcess) -> Result<(), String> {
    authorize_unsandboxed(peer, "start or reconfigure work through the daemon")
}

/// The attestation both control-socket gates share: `Ok` for a peer the
/// kernel attests runs outside every sandbox (and on Windows, see
/// [`authorize_session_steering`]); otherwise why `peer` cannot `what`.
fn authorize_unsandboxed(peer: &ah_ipc::PeerProcess, what: &str) -> Result<(), String> {
    if cfg!(windows) {
        return Ok(());
    }
    match peer.sandbox_attestation() {
        ah_ipc::SandboxAttestation::Unsandboxed => Ok(()),
        ah_ipc::SandboxAttestation::Sandboxed(reason) => {
            Err(format!("a sandboxed process cannot {what}: {reason}"))
        }
        ah_ipc::SandboxAttestation::Unknown(reason) => Err(format!(
            "the connecting process could not be attested to run outside every sandbox, so it \
             cannot {what}: {reason}"
        )),
    }
}

/// The most accounts one `MintSessionCapability` may name: a session's
/// launch account and its permitted alternates, never a registry dump.
const MAX_SESSION_CAPABILITY_ACCOUNTS: usize = 64;

/// GA7 / DMI-AREQ1: answer one desktop request for `control_peer`.
async fn answer_desktop(request: &DesktopRequest, control_peer: &ControlPeer) -> DesktopResponse {
    let refused = |request_id: u64, code: &str, grant: Vec<u8>, message: String| DesktopResponse {
        request_id,
        ok: false,
        code: code.as_bytes().to_vec(),
        grant,
        message: message.into_bytes(),
        result_json: Vec::new(),
    };
    let Some(service) = control_peer.desktop.as_ref() else {
        let refusal = crate::desktop_input::backend_unavailable();
        return refused(
            request.request_id,
            refusal.code,
            Vec::new(),
            refusal.message,
        );
    };
    let decoded = (|| -> Result<(String, String, ah_core::desktop_input::DesktopOp), String> {
        let session = std::str::from_utf8(&request.session_id)
            .map_err(|_| "the session id is not UTF-8".to_string())?;
        let capability = std::str::from_utf8(&request.capability)
            .map_err(|_| "the capability is not UTF-8".to_string())?;
        let op = ah_core::desktop_input::DesktopOp::from_json(&request.op_json)
            .map_err(|error| format!("the desktop operation does not decode: {error}"))?;
        Ok((session.to_string(), capability.to_string(), op))
    })();
    let (session, capability, op) = match decoded {
        Ok(decoded) => decoded,
        Err(reason) => {
            let refusal = crate::desktop_input::bad_request(reason);
            return refused(
                request.request_id,
                refusal.code,
                Vec::new(),
                refusal.message,
            );
        }
    };
    let facts = crate::desktop_input::PeerFacts::of_peer(&control_peer.peer, control_peer.attested);
    match service.handle(&facts, &session, &capability, op).await {
        Ok(output) => DesktopResponse {
            request_id: request.request_id,
            ok: true,
            code: Vec::new(),
            grant: Vec::new(),
            message: output.message.into_bytes(),
            // The data of a read travels as JSON in its own field. An encoding
            // failure of a value that was decoded from JSON cannot happen, and
            // an empty field is what a verb without data sends anyway.
            result_json: output
                .data
                .map(|data| serde_json::to_vec(&data).unwrap_or_default())
                .unwrap_or_default(),
        },
        Err(refusal) => {
            let grant = refusal
                .grant
                .map(|grant| grant.as_str().as_bytes().to_vec())
                .unwrap_or_default();
            refused(request.request_id, refusal.code, grant, refusal.message)
        }
    }
}

/// M11 (AUL-AREQ2): one operation on the primary-dashboard registry, for the
/// peer of this connection. Admission (attested, unsandboxed, same uid) and
/// the binding of a registration to this connection are the service's.
fn answer_dashboard(
    request: &ah_core::control_plane_wire::DashboardRequest,
    control_peer: &ControlPeer,
    connection: &mut crate::dashboards::ConnectionDashboards,
    writer: &Arc<Mutex<ControlWriter>>,
) -> ah_core::control_plane_wire::DashboardResponse {
    let refused = |refusal: crate::dashboards::DashboardRefusal| {
        ah_core::control_plane_wire::DashboardResponse {
            request_id: request.request_id,
            ok: false,
            code: refusal.code.as_bytes().to_vec(),
            message: refusal.message.into_bytes(),
            result_json: Vec::new(),
        }
    };
    let Some(service) = connection.service() else {
        return refused(crate::dashboards::DashboardRefusal {
            code: ah_core::dashboard_wire::CODE_UNCONFIGURED,
            message: "this daemon keeps no dashboard registry".to_string(),
        });
    };
    let op = match ah_core::dashboard_wire::DashboardOp::from_json(&request.op_json) {
        Ok(op) => op,
        Err(error) => {
            return refused(crate::dashboards::DashboardRefusal::bad_request(format!(
                "the dashboard operation does not decode: {error}"
            )));
        }
    };
    let peer = crate::dashboards::caller_of(&control_peer.peer, control_peer.attested);
    let handled = service.handle(&peer, connection, op);
    // The first registration on this connection made its outbox: from now on
    // the targets of its dashboards and the intents of its session viewers are
    // written onto this socket as pushes, between the replies, until the
    // connection closes.
    if let Some(mut outbox) = connection.take_outbox_receiver() {
        let writer = Arc::clone(writer);
        connection.set_forwarder(tokio::spawn(async move {
            while let Some((registration_id, payload)) = outbox.recv().await {
                let push = ah_core::control_plane_wire::DashboardPush {
                    dashboard_id: registration_id.into_bytes(),
                    target_json: payload,
                };
                if !try_send(&writer, ControlResponse::DashboardPush(push)).await {
                    return;
                }
            }
        }));
    }
    match handled {
        Ok(result) => ah_core::control_plane_wire::DashboardResponse {
            request_id: request.request_id,
            ok: true,
            code: Vec::new(),
            message: Vec::new(),
            result_json: result
                .map(|value| serde_json::to_vec(&value).unwrap_or_default())
                .unwrap_or_default(),
        },
        Err(refusal) => refused(refusal),
    }
}

/// GA7 / DMI-AREQ1: the grant status, for the user's own client only.
fn answer_desktop_grants(
    request: &DesktopGrantsRequest,
    control_peer: &ControlPeer,
) -> DesktopGrantsResponse {
    let refuse = |error: String| DesktopGrantsResponse {
        request_id: request.request_id,
        ok: false,
        grants_json: Vec::new(),
        error: error.into_bytes(),
    };
    let facts = crate::desktop_input::PeerFacts::of_peer(&control_peer.peer, control_peer.attested);
    match crate::desktop_input::classify(&facts) {
        Ok(crate::desktop_input::Caller::User) => {}
        Ok(crate::desktop_input::Caller::Agent) => {
            return refuse("the grant status is for the user's own client".to_string());
        }
        Err(refusal) => return refuse(refusal.message),
    }
    let Some(service) = control_peer.desktop.as_ref() else {
        return refuse(crate::desktop_input::backend_unavailable().message);
    };
    match serde_json::to_vec(&service.grants()) {
        Ok(grants_json) => DesktopGrantsResponse {
            request_id: request.request_id,
            ok: true,
            grants_json,
            error: Vec::new(),
        },
        Err(error) => refuse(format!("the grant status does not encode: {error}")),
    }
}

/// GA8 / DMI-AREQ1: raise the OS prompt for one grant, for the user's own
/// client only. The daemon makes the request, so the OS attributes the grant to
/// the daemon's identity whatever process asked.
fn answer_desktop_request_grant(
    request: &DesktopRequestGrantRequest,
    control_peer: &ControlPeer,
) -> DesktopRequestGrantResponse {
    let refuse = |error: String| DesktopRequestGrantResponse {
        request_id: request.request_id,
        ok: false,
        outcome: Vec::new(),
        error: error.into_bytes(),
    };
    let facts = crate::desktop_input::PeerFacts::of_peer(&control_peer.peer, control_peer.attested);
    match crate::desktop_input::classify(&facts) {
        Ok(crate::desktop_input::Caller::User) => {}
        Ok(crate::desktop_input::Caller::Agent) => {
            return refuse("the grant prompt is for the user's own client".to_string());
        }
        Err(refusal) => return refuse(refusal.message),
    }
    let Some(grant) = std::str::from_utf8(&request.grant)
        .ok()
        .and_then(ah_core::desktop_input::Grant::parse)
    else {
        return refuse("the grant is not one of accessibility or screen-recording".to_string());
    };
    let Some(service) = control_peer.desktop.as_ref() else {
        return refuse(crate::desktop_input::backend_unavailable().message);
    };
    // The prompt attaches to the process that asks, so a daemon launchd did
    // not start hands over first (DMI-AREQ1 decision D6). The refusal starts
    // with its code, which the client reads as the retry hint.
    if let Err(refusal) = service.launch_ready() {
        return refuse(format!("{}: {}", refusal.code, refusal.message));
    }
    let outcome = service.request_grant(grant);
    tracing::info!(
        grant = grant.as_str(),
        outcome = outcome.as_str(),
        "desktop grant prompt requested by the user's client"
    );
    DesktopRequestGrantResponse {
        request_id: request.request_id,
        ok: true,
        outcome: outcome.as_str().as_bytes().to_vec(),
        error: Vec::new(),
    }
}

/// GA7 / DMI-AREQ1: mint a desktop capability for a sandboxed caller, for the
/// user's own client only (the `MintSessionCapability` pattern).
fn mint_desktop_capability(
    request: &MintDesktopCapabilityRequest,
    control_peer: &ControlPeer,
) -> MintDesktopCapabilityResponse {
    let refuse = |error: String| MintDesktopCapabilityResponse {
        request_id: request.request_id,
        ok: false,
        token: Vec::new(),
        error: error.into_bytes(),
    };
    let facts = crate::desktop_input::PeerFacts::of_peer(&control_peer.peer, control_peer.attested);
    match crate::desktop_input::classify(&facts) {
        Ok(crate::desktop_input::Caller::User) => {}
        Ok(crate::desktop_input::Caller::Agent) => {
            warn!(
                target: "ah_audit",
                event = "desktop_capability_refused",
                "refused a desktop capability to a sandboxed caller"
            );
            return refuse("a sandboxed caller cannot mint a desktop capability".to_string());
        }
        Err(refusal) => return refuse(refusal.message),
    }
    let Some(service) = control_peer.desktop.as_ref() else {
        return refuse(crate::desktop_input::backend_unavailable().message);
    };
    let text = |bytes: &[u8], what: &str| {
        std::str::from_utf8(bytes)
            .map(str::to_string)
            .map_err(|_| format!("{what} is not UTF-8"))
    };
    let spec = (|| -> Result<crate::desktop_input::CapabilitySpec, String> {
        Ok(crate::desktop_input::CapabilitySpec {
            session_id: text(&request.session_id, "the session id")?,
            agent: text(&request.agent, "the agent label")?,
            verbs: request
                .verbs
                .iter()
                .map(|verb| text(verb, "a capability verb"))
                .collect::<Result<_, _>>()?,
            apps: request
                .apps
                .iter()
                .map(|app| text(app, "an application name"))
                .collect::<Result<_, _>>()?,
            ttl: std::time::Duration::from_secs(request.ttl_secs),
        })
    })();
    let spec = match spec {
        Ok(spec) => spec,
        Err(error) => return refuse(error),
    };
    match service.mint_capability(spec) {
        Ok(token) => MintDesktopCapabilityResponse {
            request_id: request.request_id,
            ok: true,
            token: token.into_bytes(),
            error: Vec::new(),
        },
        Err(error) => refuse(error),
    }
}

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
    // M11: the dashboards this connection registered. Dropped with this frame
    // however the loop ends, which deregisters them: a dashboard that exits or
    // crashes stops being primary at once, not when its lease runs out.
    let mut connection_dashboards =
        crate::dashboards::ConnectionDashboards::new(control_peer.dashboards.clone());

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

        // The steering gate, first in the loop and therefore before every
        // handler: a request that can reach a running session (`StopTask`,
        // `ClearTask`, `SendPrompt`, the session-socket tunnel, the routed
        // attach and M3's routed stop and prompt) is refused to a peer that
        // does not attest unsandboxed ([`authorize_session_steering`]), and
        // so is a request that starts or reconfigures work (`LaunchTask`,
        // `SetMcpConfigPath`, `SaveDraftTask`, `PrepareWorkspace`: the launch boundary,
        // [`authorize_work_start`]).
        //
        // Its position is load-bearing, not tidiness. The handlers below
        // `continue` or hijack the stream, so a gate placed after any of
        // them does not run for that request: the session-socket tunnel used
        // to be handled above the gate and was reachable by a sandboxed
        // peer, which is how the investigating agent could have typed into
        // the session it was investigating. Keep this block first.
        //
        // Refused in the shape the client already decodes, so it reads the
        // reason rather than a timeout.
        if let Some(response) = refuse_steering(&req, &control_peer) {
            send(&writer, response).await;
            continue;
        }

        // SDS5: a UI credential is minted here, where the peer is known, and
        // only for a peer `authorize_ui_credential_peer` accepts.
        if let ControlRequest::MintUiCredential(r) = &req {
            let response = mint_ui_credential(r, &control_peer, &mut bound_credentials);
            send(&writer, ControlResponse::MintUiCredential(response)).await;
            continue;
        }
        // GA7 / DMI-AREQ1: desktop input is answered here, where the peer's
        // kernel facts are known. The service classifies the caller and
        // applies the capability, consent, kill switch and rate limit.
        if let ControlRequest::Desktop(r) = &req {
            let response = answer_desktop(r, &control_peer).await;
            send(&writer, ControlResponse::Desktop(response)).await;
            continue;
        }
        if let ControlRequest::DesktopGrants(r) = &req {
            let response = answer_desktop_grants(r, &control_peer);
            send(&writer, ControlResponse::DesktopGrants(response)).await;
            continue;
        }
        if let ControlRequest::DesktopRequestGrant(r) = &req {
            let response = answer_desktop_request_grant(r, &control_peer);
            send(&writer, ControlResponse::DesktopRequestGrant(response)).await;
            continue;
        }
        if let ControlRequest::MintDesktopCapability(r) = &req {
            let response = mint_desktop_capability(r, &control_peer);
            send(&writer, ControlResponse::MintDesktopCapability(response)).await;
            continue;
        }
        // M11 (AUL-AREQ2): the primary-dashboard registry, answered here
        // because a registration is bound to this connection and to the
        // peer's kernel pid.
        if let ControlRequest::Dashboard(r) = &req {
            let response = answer_dashboard(r, &control_peer, &mut connection_dashboards, &writer);
            send(&writer, ControlResponse::Dashboard(response)).await;
            continue;
        }
        // Agent Session Supervision §3.2: a supervised launch, answered here
        // because who may launch, and under whose authority, is read from
        // this connection's peer credentials. The launch waits for the agent
        // to be live, so it runs on a task of its own and the connection
        // keeps serving; its answer is written when it comes.
        if let ControlRequest::LaunchSupervisedSession(r) = &req {
            match control_peer.supervised_launch.clone() {
                Some(gate) => {
                    let request = r.clone();
                    // Read now: the peer's credentials belong to this
                    // connection, and the launch outlives this iteration.
                    let caller = crate::supervised_launch::classify_caller(
                        &control_peer.peer,
                        control_peer.attested,
                    );
                    let writer = writer.clone();
                    tokio::spawn(async move {
                        let response = gate.answer(&request, caller).await;
                        send(&writer, ControlResponse::LaunchSupervisedSession(response)).await;
                    });
                }
                None => send(&writer, crate::supervised_launch::unconfigured_answer(r)).await,
            }
            continue;
        }
        // Login-First-Onboarding M6: this daemon's own fleet enrollments, from
        // the reporter the connection carries.
        if let ControlRequest::GetFleetEnrollments(r) = &req {
            let response = answer_fleet_enrollments(r.request_id, &control_peer).await;
            send(&writer, response).await;
            continue;
        }
        // Daemon-as-single-writer: a viewer's queue write, performed by the
        // writer the connection carries. Past the steering gate above, which
        // refuses it to a peer that is not attested unsandboxed.
        if let ControlRequest::QueueWrite(r) = &req {
            let response = answer_queue_write(r, &control_peer).await;
            send(&writer, response).await;
            continue;
        }
        // RA-M1b S2: a wrapper's session-registry write, likewise past the
        // steering gate: the write names a session, and a sandboxed agent
        // must not edit another session's row.
        if let ControlRequest::SessionWrite(r) = &req {
            let response = answer_session_write(r, &control_peer).await;
            send(&writer, response).await;
            continue;
        }
        // Account Limits AL2c: likewise for a capture wrapper's limit-ingest
        // capability, which only an attested unsandboxed launcher obtains.
        if let ControlRequest::MintSessionCapability(r) = &req {
            let response = mint_session_capability(r, &control_peer, &mut bound_credentials);
            send(&writer, ControlResponse::MintSessionCapability(response)).await;
            continue;
        }
        // AQ6: likewise for a direct launch's browser session, which lives
        // as long as this connection.
        if let ControlRequest::MintBrowserSession(r) = &req {
            let response = mint_browser_session(r, &control_peer, &mut bound_credentials).await;
            send(&writer, ControlResponse::MintBrowserSession(response)).await;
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

/// Create a launch whose Fleet choice names a connected server on that
/// server (Self-Hosted-Fleet M14): the request a REST launch would send
/// ([`ah_core::rest_task_manager::create_task_request_for_launch`]), with the
/// target's executor placement label, over the daemon's pooled connection.
async fn launch_on_fleet(
    upstream: Option<&UpstreamBroker>,
    target: &ah_core::fleet_target::FleetTarget,
    params: &TaskLaunchParams,
) -> TaskLaunchResult {
    let Some(upstream) = upstream else {
        return TaskLaunchResult::Failure {
            error: format!(
                "the launch names the connected server '{}', but this daemon keeps no \
                 connections to servers",
                target.server
            ),
        };
    };
    let mut request = ah_core::rest_task_manager::create_task_request_for_launch(params);
    target.apply_placement_labels(&mut request.labels);
    match upstream.create_fleet_task(&target.server, &request).await {
        Ok(response) => TaskLaunchResult::Success {
            session_ids: response.session_ids,
            working_dirs: Vec::new(),
        },
        Err(error) => TaskLaunchResult::Failure {
            error: ah_rest_server::error::ServerError::from(error).to_string(),
        },
    }
}

async fn read_request<R>(reader: &mut R) -> std::io::Result<ControlRequest>
where
    R: AsyncReadExt + Unpin,
{
    ControlRequest::read_from(reader).await
}

/// The refusal a steering request from a sandboxed peer gets, or `None`
/// when the request is not steering or the peer may steer.
///
/// The refusal is encoded as the request's **own** response type, carrying
/// the failure the client already knows how to read, rather than a generic
/// error: a client that asked to stop a session and is refused should see
/// why, and so should its log.
///
/// See [`SteeringKind::refusal`] for the shapes, one per request.
fn refuse_steering(req: &ControlRequest, control_peer: &ControlPeer) -> Option<ControlResponse> {
    let (request_id, kind) = steering_request(req)?;
    let verdict = if kind.starts_work() {
        control_peer.may_start_work()
    } else {
        control_peer.may_steer_sessions()
    };
    let Err(reason) = verdict else {
        return None;
    };
    if kind.starts_work() {
        tracing::warn!(
            target: "ah_audit",
            event = "work_start_refused",
            peer_pid = ?control_peer.peer.pid(),
            request = kind.name(),
            reason = %reason,
            "refusing a request that starts or reconfigures work from a peer that is not \
             attested unsandboxed"
        );
    } else {
        tracing::warn!(
            target: "ah_audit",
            event = "session_steering_refused",
            peer_pid = ?control_peer.peer.pid(),
            request = kind.name(),
            reason = %reason,
            "refusing a session-steering request from a peer that is not attested unsandboxed"
        );
    }
    Some(kind.refusal(request_id, reason))
}

/// Which request this is, when it can reach a running session, and the
/// request id its refusal must echo.
///
/// The match is **exhaustive over every `ControlRequest` variant** rather
/// than ending in a wildcard. That is the whole protection: a request type
/// added upstream that can reach a session does not silently default to
/// ungated — it fails to compile here until someone classifies it. The
/// review that produced this shape found two such variants
/// (`OpenSessionSocketTunnel`, and M3's `StopSession`/`SendSessionPrompt`)
/// that a wildcard had swallowed.
fn steering_request(req: &ControlRequest) -> Option<(u64, SteeringKind)> {
    match req {
        ControlRequest::StopTask(r) => Some((r.request_id, SteeringKind::Stop)),
        ControlRequest::ClearTask(r) => Some((r.request_id, SteeringKind::Clear)),
        ControlRequest::SendPrompt(r) => Some((r.request_id, SteeringKind::Prompt)),
        // M13e2's session-socket tunnel is the most powerful of the lot: the
        // *daemon* connects to the stalled session's recorder follower
        // socket and bridges raw bytes, so the recorder attests the daemon
        // and not the caller. Whoever holds the tunnel can write a
        // `TaskManagerMessage::InjectInput` down it and has typed into the
        // session — through a path that also survives the sandbox's remapped
        // `XDG_RUNTIME_DIR`, because the daemon resolves the socket with its
        // own environment. Gated here, before the handler that hijacks the
        // stream.
        ControlRequest::OpenSessionSocketTunnel(r) => Some((r.request_id, SteeringKind::Tunnel)),
        // Self-Hosted-Fleet M13's routed attach hands the caller the
        // session's terminal, which is a way to type into the session and so
        // is steering by any reading of it. It is gated here rather than in
        // its own handler so one predicate owns the whole boundary.
        ControlRequest::AttachSessionTerminal(r) => Some((r.request_id, SteeringKind::Attach)),
        // Federated-Remote-Daemon M3's routed siblings of that attach, which
        // mean "end it" and "type into it" by exactly the reading applied to
        // the attach. Only reachable with an upstream configured, but the
        // gate's contract is that one predicate owns the boundary.
        ControlRequest::StopSession(r) => Some((r.request_id, SteeringKind::RoutedStop)),
        ControlRequest::SendSessionPrompt(r) => Some((r.request_id, SteeringKind::RoutedPrompt)),
        // Three requests that are keyed by a **caller-chosen session id**
        // and mutate state belonging to a session that already exists. They
        // do not type into it, which is why a first reading put them with
        // the launches; what they do instead is worse in two of the three
        // cases:
        //
        // - `CleanupArenaWorkspace` looks the id up in `arena_workspaces`
        //   and runs the real `ah agent workspace cleanup` against it, then
        //   drops the map entry. Against a running session that is its ZFS
        //   clone, overlay or worktree torn down underneath the agent, and
        //   the cleanup record lost so the genuine teardown never happens.
        // - `PrepareSession` inserts into `arena_workspaces` under
        //   `params.task_id()`, overwriting a live session's entry.
        // - `RegisterExternalSession` overwrites the victim's record with a
        //   caller-chosen `agent_pid`/`pane_ref` and then publishes
        //   `SessionEvent::Status { Running }` on that session's own event
        //   channel — a forged status to every subscriber, including the
        //   readers silence detection and the incident view consume.
        //
        // Gated rather than authorized per session, because there is no
        // legitimate sandboxed caller to preserve. In this tree all three
        // are sent only by `RpcTaskManager`, whose production callers are
        // `ah_tui_multiplexer::session_launcher` and the CLI/TUI — the
        // processes that *create* sandboxes and so cannot be inside one.
        // The recorder already states the intended invariant: the agent
        // shares this socket "but cannot register on it: the task manager
        // only accepts a process the kernel attests runs outside every
        // sandbox" (`ah-tui/src/record.rs`). Keying authorization to the
        // peer's own session would be the alternative, and it is a redesign
        // rather than a gate: `ControlPeer` is not threaded into `dispatch`,
        // and nothing tells the daemon which session a peer belongs to.
        ControlRequest::RegisterExternalSession(r) => {
            Some((r.request_id, SteeringKind::RegisterExternal))
        }
        ControlRequest::PrepareSession(r) => Some((r.request_id, SteeringKind::Prepare)),
        ControlRequest::CleanupArenaWorkspace(r) => {
            Some((r.request_id, SteeringKind::CleanupArena))
        }
        // `CleanupWorkspace` performs the same teardown as
        // `CleanupArenaWorkspace` and reaches it through a different key, so
        // gating one and not the other gated nothing.
        //
        // Its key is a `cleanup_token`, and the token is neither verified
        // nor private. `cleanup_workspace_local`
        // (`ah-core/src/workspace_prep.rs`) checks only `is_empty()` and
        // then shells out `ah agent workspace cleanup --cleanup-token
        // <caller bytes> --exec-path <caller bytes>`; there is no minted-token
        // registry to look it up in. And a ZFS token is *derivable*: it is a
        // deterministic function of the base dataset and the branch id
        // (`ah-fs-snapshots/src/zfs_tokens.rs`,
        // `resource_provider/zfs_identity.rs`), both of which a sandboxed
        // peer can read off this same socket — the branch from
        // `GetInitialTasks`, the dataset from `SubscribeTaskEvents`'
        // `WorkspacePrepared`. The git leg's token is enumerable rather than
        // derivable, which is a smaller window onto the same destruction
        // (`git worktree remove --force` plus `remove_dir_all`).
        //
        // The damage does not need the destroy to succeed:
        // `store.mark_terminating` runs *before* `cleanup()`
        // (`ah-fs-snapshots/src/lib.rs`), and `terminating` is read elsewhere
        // as "deletion already requested, a later worker must finish it", so
        // a live session's workspace is condemned even when the unmount
        // fails on a busy mount.
        //
        // No sandboxed caller needs it: the one production client caller is
        // the dashboard TUI rolling back a workspace it prepared itself
        // (`ah-tui/src/view_model/agents_selector_model.rs`), which is the
        // process that launches sandboxes.
        ControlRequest::CleanupWorkspace(r) => Some((r.request_id, SteeringKind::CleanupWorkspace)),
        // Daemon-as-single-writer: a queue write names a session and an
        // organization and appends to, supersedes or retracts that session's
        // queue, which an agent reads as instructions from Agent Harbor. A
        // sandboxed peer that could send it could put text in another session's
        // input, or retract a stall notice the supervisor needs. The legitimate
        // callers are the viewers (`ah` launchers, recorders, reviewers), which
        // create sandboxes and so are not inside one; a viewer that is inside
        // one is refused with a typed failure (RA-M1b S4), which no client answers
        // by writing the file itself.
        ControlRequest::QueueWrite(r) => Some((r.request_id, SteeringKind::QueueWrite)),
        // RA-M1b S2: a wrapper's session-registry write names a session and
        // changes its row; the legitimate callers are the launchers, which
        // create sandboxes and so are not inside one. A wrapper that is inside
        // one is refused with a typed failure, not a fallback to the direct write.
        ControlRequest::SessionWrite(r) => Some((r.request_id, SteeringKind::SessionWrite)),
        // ── Outside the gate, one stated verdict each ───────────────────
        //
        // Every variant below carries its own reason, not a position in a
        // list. Three review rounds each found one misclassification here,
        // and all three were made the same way: by reading the request's
        // *name* instead of following its handler into the `TaskManager`
        // implementation and asking what it does with a caller-chosen key.
        // The exhaustive match guarantees each variant is classified; only
        // these sentences make a classification checkable. A variant whose
        // verdict is not written here has not been audited, whatever the
        // compiler says.

        // ── The launch boundary ─────────────────────────────────────────
        //
        // Requests that start or reconfigure work rather than act on a
        // session that exists. Decided on 2026-11-25 (manager ruling on the
        // launch-boundary issue 2026-10-31 and on the visible-`AH_HOME`
        // issue of 2026-11-25; `specs/Halt-Discovery.md` § "Investigation of
        // silent sessions"): a peer that may not steer a session may not
        // conjure one or reconfigure the next one, because the daemon
        // launches it outside the asking sandbox's policy. Same attestation
        // ([`authorize_work_start`]), its own refusal wording and audit
        // event ([`SteeringKind::starts_work`]). No sandboxed caller is lost:
        // the senders are `RpcTaskManager`'s production callers, the
        // dashboard, the TUI and the CLI, which create sandboxes.

        // Starts work. `LocalTaskManager::launch_task` is a hard failure
        // today ("launch_task moved to ah-tui-multiplexer's
        // SessionLauncher"), but since Self-Hosted-Fleet M14 a launch whose
        // `fleet` names a connected server is created on that server through
        // the daemon's pooled, credentialed connection (`launch_on_fleet`),
        // before the task manager is consulted.
        ControlRequest::LaunchTask(r) => Some((r.request_id, SteeringKind::Launch)),
        // Daemon-wide: `get_agent_command` appends the path as
        // `--mcp-config <path>` to every session the daemon prepares
        // afterwards, and an MCP configuration names programs the next agent
        // starts. Carries no session id, which is why the steering reading
        // missed it.
        ControlRequest::SetMcpConfigPath(r) => Some((r.request_id, SteeringKind::McpConfig)),
        // Upserts a draft — a dashboard composition nobody has launched —
        // under a caller-chosen `draft_id` (`LocalTaskManager::save_draft_task`
        // → `db_manager.save_draft`). A collision defaces someone's unsent
        // draft; it reaches no session and spawns nothing, but it is
        // persisted state no sandboxed caller has a reason to write.
        ControlRequest::SaveDraftTask(r) => Some((r.request_id, SteeringKind::SaveDraft)),
        // Creates a workspace at a caller-chosen path: the daemon serves it
        // itself (`prepare_workspace_local` runs `ah branch create` there, or
        // the remote proxy forwards it), and the daemon is unsandboxed, so it
        // would let a sandboxed workload create files outside its sandbox
        // (manager ruling of 2026-11-26). That a name collision fails at
        // allocation, and that the rollback verifies the caller's own branch
        // and lease ids, keeps it from overwriting a workspace; it does not
        // keep it inside the asking sandbox. Its one production sender,
        // `RpcTaskManager::prepare_workspace`, is the TUI's launch path,
        // which also sends the already-gated `PrepareSession`.
        ControlRequest::PrepareWorkspace(r) => Some((r.request_id, SteeringKind::PrepareWorkspace)),
        // Of the same boundary, but answered, for a stated reason: a pure
        // function. `TaskManager::launch_commands` computes the argv a launch
        // would use from the caller's own params and mutates nothing. It
        // discloses the daemon's MCP configuration path, if one is set,
        // which the caller cannot change.
        ControlRequest::LaunchCommands(_) => None,
        // Takes no caller-chosen field at all (`ReconcileFleetRequest` is a
        // bare `request_id`) and runs an injected closure with no arguments
        // that enrols *this* host. There is no key with which to name
        // anything else.
        ControlRequest::ReconcileFleet(_) => None,
        // Their own, stricter check: both arms call
        // `authorize_ui_credential_peer` on the same peer credentials and
        // refuse anything that does not attest unsandboxed, so passing this
        // gate would gain a sandboxed peer nothing.
        ControlRequest::MintUiCredential(_)
        | ControlRequest::MintSessionCapability(_)
        | ControlRequest::MintBrowserSession(_) => None,
        // GA7: desktop requests are gated by `crate::desktop_input`, not by the
        // session-steering rule; the three are answered before the dispatcher.
        ControlRequest::Desktop(_)
        | ControlRequest::DesktopGrants(_)
        | ControlRequest::DesktopRequestGrant(_)
        | ControlRequest::MintDesktopCapability(_) => None,
        // M11: the dashboard registry admits only an attested unsandboxed
        // client of the daemon's uid ([`crate::dashboards::caller_of`]), a
        // stricter rule than this gate's, and it is answered before the
        // dispatcher.
        ControlRequest::Dashboard(_) => None,
        // Starts work rather than touching existing work, and is answered
        // before the dispatcher under its own rule
        // (`crate::supervised_launch`): a sandboxed peer may launch only a
        // sub-session under the authority of the session whose runner it
        // descends from, which inherits that session's sandbox and may widen
        // nothing; a peer that cannot be attested is refused.
        ControlRequest::LaunchSupervisedSession(_) => None,
        // Per-connection state: the subscription ids live in this
        // connection's own `SessionSubscriptions`, so a peer can only cancel
        // a subscription it holds, and dropping the connection releases
        // them.
        ControlRequest::UnsubscribeSessionEvents(_) => None,
        // A **read**, but not a keyless one — and the verdict that used to
        // sit here described only its `Unsubscribe` sibling, which is the
        // same name-not-handler mistake that produced three earlier
        // misclassifications. So what it does is written out.
        //
        // Both its fields are caller-chosen. `subscribe_session_events`
        // passes them to `AdaptiveStreamManager::subscribe_on`, which
        // inserts into the process-wide `elevations` map and spawns
        // `run_elevation`; that splices the session id into the configured
        // event and PTY paths (`events_path.replace("{id}", …)`) and opens
        // them with `RestClient::open_event_stream`, which joins without
        // `confined_url`. A non-empty `server` also skips the index lookup
        // entirely. So the peer can read an unrelated session's event and
        // PTY frames, and a malformed id would retarget a credentialed GET
        // on an upstream origin in a retry loop that reports status and
        // problem detail back as `ElevatedFrame::Interrupted`.
        //
        // It stays outside the gate because it is a read: it sends no input,
        // resumes nothing and ends nothing, so the promise this gate
        // enforces (`specs/Halt-Discovery.md`: "cannot send input to the
        // stalled session, resume it or end it") still holds — and every
        // sandboxed agent needs this request for its own prompt
        // subscription, so refusing it would break what the socket is for.
        //
        // The id's *shape* is no longer left to chance:
        // `subscribe_session_events` runs the same
        // `session_router::validate_session_id` the routed reads use, ahead
        // of the pool lookup, so an id cannot leave its URL segment. The
        // residue — the unbounded retry, the cross-session frames, and
        // `open_event_stream`'s missing `confined_url` — is filed as
        // `issues/2026-11-01-a-routed-session-read-amplifies-into-credentialed-upstream-requests.org`.
        ControlRequest::SubscribeSessionEvents(_) => None,
        // Reads, deliberately answered: every agent is handed this socket
        // for its own events and its prompt subscription, and the
        // investigating session of `specs/Halt-Discovery.md` is *supposed*
        // to read a stalled session's state.
        //
        // `Ping`, `GetInitialTasks`, `GetServerConnections` and
        // `GetRemoteSessions` carry no caller-chosen field at all beyond the
        // correlation id, so they have no hostile-value surface: they
        // `SELECT` or clone an in-memory snapshot and serialise it.
        //
        // `SubscribeTaskEvents` takes a caller-chosen `task_id` and so is a
        // **cross-session** read — it attaches a receiver to another
        // session's broadcast. That is disclosure, not mutation, and it is
        // the disclosure this socket exists to provide; it is also how the
        // `CleanupWorkspace` token above was derivable, which is an argument
        // for gating the write rather than for blinding the read.
        //
        // `GetFleetTargets` (Self-Hosted-Fleet M14) also carries only the
        // correlation id. It is not a pure snapshot: it asks each connected
        // server for its executor list over the daemon's pooled connection.
        // But it names no session, writes nothing, and answers server names,
        // states, URLs and executor ids, never a credential.
        ControlRequest::Ping(_)
        | ControlRequest::SubscribeTaskEvents(_)
        | ControlRequest::GetInitialTasks(_)
        | ControlRequest::GetServerConnections(_)
        | ControlRequest::GetRemoteSessions(_)
        | ControlRequest::GetFleetTargets(_) => None,
        // Login-First-Onboarding M6: a snapshot of this daemon's own fleet
        // enrollments. It carries only the correlation id, names no session,
        // writes nothing, and answers names, addresses, states and certificate
        // validity, never a credential.
        ControlRequest::GetFleetEnrollments(_) => None,
        // The three routed reads are **not** pure reads, and saying so is the
        // point of this comment. With `server` empty they go through
        // `SessionRoutingTable::resolve`, which on an index miss fans an
        // authenticated `get_session` out to every online upstream, and on a
        // hit writes the discovered entry into the shared
        // `RemoteSessionIndex` and publishes an `IndexChange`; the local
        // lookup in front of it can refresh the REST session cache and
        // advance the lifecycle journal.
        //
        // They stay outside this gate anyway, deliberately. What they change
        // is *discovery and cache* state, not a session's own state: the
        // wire method is GET throughout, `insert_discovered` keeps an entry
        // the index already holds ("the feed is the authority"), so it fills
        // a gap rather than overwriting, and the lifecycle publish reports a
        // drift the durable row already had rather than fabricating one —
        // which is exactly what separates these from
        // `RegisterExternalSession`, whose forged `Status { Running }` is
        // why that one is gated. Refusing them would blind the reader this
        // socket exists to serve and would fix none of it.
        //
        // What is worth fixing lives below these handlers, not in this gate,
        // and is filed as
        // `issues/2026-11-01-a-routed-session-read-amplifies-into-credentialed-upstream-requests.org`:
        // the per-miss fan-out is unbounded and repeatable, and
        // `GetSessionDiff`'s caller-chosen `path` reaches
        // `ah_rest_client::encode_file_path`, which leaves `/` and `.`
        // unescaped, so `../`-laden input retargets the daemon's credentialed
        // GET at another endpoint on the upstream's origin.
        ControlRequest::GetSession(_)
        | ControlRequest::GetSessionDiff(_)
        | ControlRequest::GetSessionTimeline(_) => None,
    }
}

/// Which steering request is being refused, and therefore which response
/// shape the caller is already decoding.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SteeringKind {
    Stop,
    Clear,
    Prompt,
    Tunnel,
    Attach,
    RoutedStop,
    RoutedPrompt,
    RegisterExternal,
    Prepare,
    CleanupArena,
    CleanupWorkspace,
    QueueWrite,
    // The launch boundary: requests that start or reconfigure work.
    Launch,
    McpConfig,
    SaveDraft,
    PrepareWorkspace,
    SessionWrite,
}

impl SteeringKind {
    /// Whether this request starts or reconfigures work (the launch
    /// boundary) rather than acting on a session that exists. Both are
    /// refused to the same peers; the refusal says which boundary.
    fn starts_work(self) -> bool {
        matches!(
            self,
            Self::Launch | Self::McpConfig | Self::SaveDraft | Self::PrepareWorkspace
        )
    }

    /// The request's wire name, for the audit record.
    fn name(self) -> &'static str {
        match self {
            Self::Stop => "StopTask",
            Self::Clear => "ClearTask",
            Self::Prompt => "SendPrompt",
            Self::Tunnel => "OpenSessionSocketTunnel",
            Self::Attach => "AttachSessionTerminal",
            Self::RoutedStop => "StopSession",
            Self::RoutedPrompt => "SendSessionPrompt",
            Self::RegisterExternal => "RegisterExternalSession",
            Self::Prepare => "PrepareSession",
            Self::CleanupArena => "CleanupArenaWorkspace",
            Self::CleanupWorkspace => "CleanupWorkspace",
            Self::QueueWrite => "QueueWrite",
            Self::Launch => "LaunchTask",
            Self::McpConfig => "SetMcpConfigPath",
            Self::SaveDraft => "SaveDraftTask",
            Self::PrepareWorkspace => "PrepareWorkspace",
            Self::SessionWrite => "SessionWrite",
        }
    }

    /// The refusal, in the response shape this request's caller already
    /// decodes, so it reads the reason rather than waiting for a timeout —
    /// or, for the tunnel, rather than being handed the stream.
    ///
    /// Serializing cannot fail for these shapes (a unit-ish enum and a
    /// `Result<(), String>`); an encoder error is reported as the refusal's
    /// own message, which still refuses.
    fn refusal(self, request_id: u64, reason: String) -> ControlResponse {
        match self {
            // The launch reply carries a `TaskLaunchResult`, whose failure
            // the client already surfaces.
            Self::Launch => {
                let result = TaskLaunchResult::Failure { error: reason };
                ControlResponse::LaunchTask(LaunchTaskResponse {
                    request_id,
                    result_json: serde_json::to_vec(&result)
                        .unwrap_or_else(|error| error.to_string().into_bytes()),
                })
            }
            // So does the draft reply, with a `SaveDraftResult`.
            Self::SaveDraft => {
                let result = SaveDraftResult::Failure { error: reason };
                ControlResponse::SaveDraftTask(SaveDraftResponse {
                    request_id,
                    result_json: serde_json::to_vec(&result)
                        .unwrap_or_else(|error| error.to_string().into_bytes()),
                })
            }
            // The workspace reply carries a JSON `Result`, the same shape its
            // handler sends; `RpcTaskManager::prepare_workspace` surfaces the
            // `Err` as the launch's error.
            Self::PrepareWorkspace => {
                let result: Result<PreparedWorkspace, String> = Err(reason);
                ControlResponse::PrepareWorkspace(PrepareWorkspaceResponse {
                    request_id,
                    result_json: serde_json::to_vec(&result)
                        .unwrap_or_else(|error| error.to_string().into_bytes()),
                })
            }
            // `SetMcpConfigPath`'s acknowledgement carries no result at all,
            // so it is refused as a control-plane error of its own kind
            // rather than acknowledged: an acknowledgement would read as
            // "applied".
            Self::McpConfig => ControlResponse::refused(request_id, &reason),
            Self::Prompt => {
                let result: Result<(), String> = Err(reason);
                ControlResponse::SendPrompt(SendPromptResponse {
                    request_id,
                    result_json: serde_json::to_vec(&result)
                        .unwrap_or_else(|error| error.to_string().into_bytes()),
                })
            }
            // `ok: false` with the reason in `error` is exactly what the
            // tunnel handler sends when it cannot reach the session, so the
            // follower's existing error path reports the refusal.
            Self::Tunnel => {
                ControlResponse::OpenSessionSocketTunnel(OpenSessionSocketTunnelResponse {
                    request_id,
                    ok: false,
                    error: reason.into_bytes(),
                })
            }
            // The routed replies carry a route result, the same shape their
            // own handlers send.
            Self::Attach => ControlResponse::AttachSessionTerminal(SessionRouteResponse {
                request_id,
                result_json: encode_route_result(Err(reason)),
            }),
            Self::RoutedStop => ControlResponse::StopSession(SessionRouteResponse {
                request_id,
                result_json: encode_route_result(Err(reason)),
            }),
            Self::RoutedPrompt => ControlResponse::SendSessionPrompt(SessionRouteResponse {
                request_id,
                result_json: encode_route_result(Err(reason)),
            }),
            // `RegisterExternalSession` reports failure as the error bytes
            // of its own response, which is what its client decodes.
            Self::RegisterExternal => {
                ControlResponse::RegisterExternalSession(RegisterExternalSessionResponse {
                    request_id,
                    error: reason.into_bytes(),
                })
            }
            // Both lifecycle replies carry a JSON `Result`, the same shape
            // their handlers send; only the `Ok` type differs, and neither
            // is constructed on this path.
            Self::Prepare => {
                let result: Result<PreparedSession, String> = Err(reason);
                ControlResponse::PrepareSession(PrepareSessionResponse {
                    request_id,
                    result_json: serde_json::to_vec(&result)
                        .unwrap_or_else(|error| error.to_string().into_bytes()),
                })
            }
            Self::CleanupArena => {
                let result: Result<(), String> = Err(reason);
                ControlResponse::CleanupArenaWorkspace(CleanupArenaWorkspaceResponse {
                    request_id,
                    result_json: serde_json::to_vec(&result)
                        .unwrap_or_else(|error| error.to_string().into_bytes()),
                })
            }
            Self::QueueWrite => {
                // RA-M1b S4: a typed refusal that is not "write it yourself".
                // As an `Err(string)` the client read the gate as a daemon that
                // is down and wrote the file itself, so the gate held only as
                // far as the sandbox hid the file. `Failed` is the daemon's
                // answer for a write it will not perform and the caller must
                // not retry directly (`RefusalKind::falls_back_to_direct_write`).
                let reply = ah_notification_routing::queue_forward::QueueWriteReply::Refused {
                    kind: ah_notification_routing::queue_forward::RefusalKind::Failed,
                    replaces: None,
                    message: format!("denied by the control socket's gate: {reason}"),
                };
                let result: Result<serde_json::Value, String> =
                    serde_json::to_value(&reply).map_err(|error| error.to_string());
                ControlResponse::QueueWrite(QueueWriteWireResponse {
                    request_id,
                    result_json: serde_json::to_vec(&result)
                        .unwrap_or_else(|error| error.to_string().into_bytes()),
                })
            }
            Self::SessionWrite => {
                // RA-M1b S4, as for `QueueWrite`: the registry write and the
                // proxy ledger's writes (the same request) both read
                // `{"Failed":{"message":..}}` as a failure of the operation,
                // not as a daemon to bypass.
                let result: Result<serde_json::Value, String> = Ok(serde_json::json!({
                    "Failed": {
                        "message": format!("denied by the control socket's gate: {reason}")
                    }
                }));
                ControlResponse::SessionWrite(
                    ah_core::control_plane_wire::SessionWriteWireResponse {
                        request_id,
                        result_json: serde_json::to_vec(&result)
                            .unwrap_or_else(|error| error.to_string().into_bytes()),
                    },
                )
            }
            Self::CleanupWorkspace => {
                let result: Result<(), String> = Err(reason);
                ControlResponse::CleanupWorkspace(CleanupWorkspaceResponse {
                    request_id,
                    result_json: serde_json::to_vec(&result)
                        .unwrap_or_else(|error| error.to_string().into_bytes()),
                })
            }
            Self::Stop | Self::Clear => {
                let result = TaskStopResult::Failure { error: reason };
                let result_json = serde_json::to_vec(&result)
                    .unwrap_or_else(|error| error.to_string().into_bytes());
                match self {
                    Self::Clear => ControlResponse::ClearTask(ClearTaskResponse {
                        request_id,
                        result_json,
                    }),
                    _ => ControlResponse::StopTask(StopTaskResponse {
                        request_id,
                        result_json,
                    }),
                }
            }
        }
    }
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
            // Self-Hosted-Fleet M14: a launch whose Fleet choice names a
            // connected server is created there, through the daemon's pooled
            // connection, and placed by that server; every other launch runs
            // here as before.
            let result: TaskLaunchResult =
                match params.fleet().and_then(ah_core::fleet_target::FleetTarget::parse) {
                    Some(target) => launch_on_fleet(upstream, &target, &params).await,
                    None => tm.launch_task(params).await,
                };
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
        ControlRequest::Desktop(r) => {
            // Answered by the connection loop, which knows the peer.
            send(
                &writer,
                ControlResponse::Desktop(DesktopResponse {
                    request_id: r.request_id,
                    ok: false,
                    code: ah_core::desktop_input::CODE_BACKEND_UNAVAILABLE.as_bytes().to_vec(),
                    grant: Vec::new(),
                    message: b"desktop requests are answered by the connection loop".to_vec(),
                    result_json: Vec::new(),
                }),
            )
            .await;
        }
        ControlRequest::DesktopGrants(r) => {
            send(
                &writer,
                ControlResponse::DesktopGrants(DesktopGrantsResponse {
                    request_id: r.request_id,
                    ok: false,
                    grants_json: Vec::new(),
                    error: b"the grant status is answered by the connection loop".to_vec(),
                }),
            )
            .await;
        }
        ControlRequest::DesktopRequestGrant(r) => {
            send(
                &writer,
                ControlResponse::DesktopRequestGrant(DesktopRequestGrantResponse {
                    request_id: r.request_id,
                    ok: false,
                    outcome: Vec::new(),
                    error: b"grant prompts are raised by the connection loop".to_vec(),
                }),
            )
            .await;
        }
        ControlRequest::MintDesktopCapability(r) => {
            send(
                &writer,
                ControlResponse::MintDesktopCapability(MintDesktopCapabilityResponse {
                    request_id: r.request_id,
                    ok: false,
                    token: Vec::new(),
                    error: b"desktop capabilities are minted by the connection loop".to_vec(),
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
        ControlRequest::MintBrowserSession(r) => {
            // Answered by the connection loop, which knows the peer.
            send(
                &writer,
                ControlResponse::MintBrowserSession(MintBrowserSessionResponse {
                    request_id: r.request_id,
                    ok: false,
                    session_id: Vec::new(),
                    env_json: Vec::new(),
                    error: b"browser sessions are started only by the connection loop".to_vec(),
                }),
            )
            .await;
        }
        ControlRequest::LaunchSupervisedSession(r) => {
            // Answered by the connection loop, which knows the peer.
            send(&writer, crate::supervised_launch::unconfigured_answer(&r)).await;
        }
        ControlRequest::Dashboard(r) => {
            // Answered by the connection loop, which knows the peer.
            send(
                &writer,
                ControlResponse::Dashboard(ah_core::control_plane_wire::DashboardResponse {
                    request_id: r.request_id,
                    ok: false,
                    code: ah_core::dashboard_wire::CODE_UNCONFIGURED.as_bytes().to_vec(),
                    message: b"dashboard requests are answered only by the connection loop"
                        .to_vec(),
                    result_json: Vec::new(),
                }),
            )
            .await;
        }
        ControlRequest::QueueWrite(r) => {
            // Answered by the connection loop, which carries the writer.
            send(
                &writer,
                ControlResponse::internal(
                    r.request_id,
                    "queue writes are answered only by the connection loop",
                ),
            )
            .await;
        }
        ControlRequest::SessionWrite(r) => {
            // Answered by the connection loop, which carries the writer.
            send(
                &writer,
                ControlResponse::internal(
                    r.request_id,
                    "session writes are answered only by the connection loop",
                ),
            )
            .await;
        }
        ControlRequest::GetFleetEnrollments(r) => {
            // Answered by the connection loop, which carries the reporter.
            send(
                &writer,
                ControlResponse::internal(
                    r.request_id,
                    "fleet enrollments are answered only by the connection loop",
                ),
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
        ControlRequest::GetFleetTargets(r) => {
            // Self-Hosted-Fleet M14: server names, states, URLs and executor
            // ids only; never a credential.
            let id = r.request_id;
            let result: Result<Vec<crate::fleet_tasks::FleetTargetServer>, String> = match upstream
            {
                Some(upstream) => Ok(upstream.fleet_targets().await),
                None => Err(SERVER_POOL_UNCONFIGURED.to_string()),
            };
            match serde_json::to_vec(&result) {
                Ok(result_json) => {
                    send(
                        &writer,
                        ControlResponse::GetFleetTargets(GetFleetTargetsResponse {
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
                            &format!("encode GetFleetTargets result: {e}"),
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
    let session_id = String::from_utf8_lossy(&request.session_id).to_string();
    let server = String::from_utf8_lossy(&request.server).to_string();
    // The id is spliced raw into the elevation's event and PTY URL paths
    // (`AdaptiveStreamManager::subscribe_on` → `config.events_path.replace("{id}",
    // …)` → `RestClient::open_event_stream`, which joins without
    // `confined_url`), so it is held to the same shape the routed reads hold
    // it to. `validate_session_id` rejects anything outside
    // `[A-Za-z0-9-_.:~]`, plus `.`, `..` and the empty string, which is what
    // keeps `../`-laden input from leaving its path segment.
    //
    // Checked **before** the upstream lookup on purpose: a malformed request
    // is malformed whether or not this daemon is federated, and answering
    // "no server pool" to a hostile id would hide the refusal on exactly the
    // deployments where the path is unreachable anyway.
    if let Err(error) = crate::session_router::validate_session_id(&session_id) {
        return refuse(error);
    }
    let Some(upstream) = upstream else {
        return refuse(SERVER_POOL_UNCONFIGURED.to_string());
    };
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

#[cfg(test)]
mod session_subscription_tests {
    //! `SubscribeSessionEvents` holds its caller-chosen session id to the
    //! same shape the routed reads hold it to.
    //!
    //! The id is not merely a lookup key on this path: it is spliced into the
    //! elevation's event and PTY URL paths, and the client joins those
    //! without the dot-segment guard, so an id that leaves its segment
    //! retargets a credentialed GET on an upstream origin. These cells need
    //! no upstream, because the validation runs ahead of the pool lookup —
    //! which is itself the behaviour being pinned, since a malformed request
    //! is malformed whether or not this daemon is federated.

    use super::*;
    use ah_core::control_plane_wire::SubscribeSessionEventsRequest;

    /// Answer one `SubscribeSessionEvents` with no upstream configured.
    ///
    /// The writer is the real `ControlWriter` type — a split half of a boxed
    /// IPC stream — because that is what the production signature takes. The
    /// stream is an in-memory duplex pipe rather than a Unix socket pair, so
    /// these cells also run on Windows, where the daemon's control channel is
    /// a named pipe behind the same `BoxedIpcStream`. Nothing is ever written
    /// to it here: both cells end in a refusal, and only the success path
    /// spawns the task that owns it.
    fn subscribe(session_id: &str) -> SubscribeSessionEventsResponse {
        let (stream, _peer) = tokio::io::duplex(64);
        let boxed: BoxedIpcStream = Box::new(stream);
        let (_reader, writer) = tokio::io::split(boxed);
        let writer = Arc::new(Mutex::new(writer));
        let request = SubscribeSessionEventsRequest {
            request_id: 1,
            session_id: session_id.as_bytes().to_vec(),
            server: Vec::new(),
        };
        let next = AtomicU64::new(1);
        let mut subscriptions = SessionSubscriptions::default();
        subscribe_session_events(&request, None, &writer, &next, &mut subscriptions)
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_session_id_that_would_leave_its_url_segment_is_refused() {
        for hostile in [
            "../../api/v1/admin",
            "..",
            ".",
            "",
            "a/b",
            "a%2Fb",
            "a?b",
            "a#b",
            "a b",
        ] {
            let response = subscribe(hostile);
            assert!(!response.ok, "{hostile:?} must not subscribe");
            let error = String::from_utf8_lossy(&response.error).to_string();
            assert!(
                error.contains("is not a session id the daemon routes"),
                "{hostile:?} must be refused on its shape, got {error:?}"
            );
        }
    }

    /// The control that keeps the cell above from passing for the wrong
    /// reason: a well-formed id gets *past* the shape check and is refused
    /// only because this daemon has no upstream. Without the guard both
    /// halves report this same message, and the cell above fails.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_well_formed_session_id_reaches_the_upstream_lookup() {
        for good in [
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f",
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f.2",
            "d-0193f0c21b7a",
            "ses-victim",
        ] {
            let response = subscribe(good);
            assert!(!response.ok, "there is no upstream to subscribe on");
            let error = String::from_utf8_lossy(&response.error).to_string();
            assert_eq!(
                error, SERVER_POOL_UNCONFIGURED,
                "{good:?} is a session id and must pass the shape check"
            );
        }
    }
}
