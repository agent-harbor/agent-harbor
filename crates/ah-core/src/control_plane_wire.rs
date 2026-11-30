// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire protocol for the unified daemon's control socket.
//!
//! Sibling of `task_manager_wire.rs`. The control socket carries
//! CLI ↔ daemon RPC traffic (TaskManager calls, event subscriptions),
//! while `task_manager_wire.rs` continues to carry recorder ↔ task-manager
//! traffic. Keeping the two enums separate avoids muddying the contract:
//! the recorder's vocabulary is unchanged by M4.
//!
//! Each `ControlRequest` carries a monotonic `request_id`; each
//! `ControlResponse` echoes it. Server-pushed events use the
//! `subscription_id` returned by the matching `SubscribeTaskEventsAck`.
//!
//! Rich payloads (`TaskLaunchParams`, `TaskLaunchResult`, `TaskInfo`,
//! `TaskExecution`, `SaveDraftResult`, `TaskStopResult`, `SessionEvent`,
//! …) are JSON-encoded into `Vec<u8>` payload fields rather than re-derived
//! as SSZ — avoiding a sweep of `Encode`/`Decode` derives across dozens of
//! pre-existing types while keeping the outer envelope SSZ-framed and
//! length-prefixed identically to `TaskManagerMessage`.

use ssz::{Decode, Encode};
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LaunchTaskRequest {
    pub request_id: u64,
    pub params_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LaunchTaskResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetInitialTasksRequest {
    pub request_id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetInitialTasksResponse {
    pub request_id: u64,
    pub drafts_json: Vec<u8>,
    pub executions_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SaveDraftRequest {
    pub request_id: u64,
    pub draft_id: Vec<u8>,
    pub description: Vec<u8>,
    pub repository: Vec<u8>,
    pub branch: Vec<u8>,
    pub models_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SaveDraftResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct StopTaskRequest {
    pub request_id: u64,
    pub task_id: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct StopTaskResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ClearTaskRequest {
    pub request_id: u64,
    pub task_id: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ClearTaskResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SetMcpConfigPathRequest {
    pub request_id: u64,
    /// Empty bytes mean `None`; any other value is a UTF-8 path.
    pub mcp_config_path: Vec<u8>,
    pub is_some: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SetMcpConfigPathResponse {
    pub request_id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SubscribeTaskEventsRequest {
    pub request_id: u64,
    pub task_id: Vec<u8>,
}

/// Register a session that the caller spawned externally. M13c (N3a):
/// the TUI's multiplexer driver creates the pane and spawns the agent,
/// then notifies the daemon's headless `LocalTaskManager` so it can
/// track the session, set up event channels, and surface it in the
/// dashboard.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RegisterExternalSessionRequest {
    pub request_id: u64,
    pub session_id: Vec<u8>,
    pub agent_pid: u32,
    /// Multiplexer kind tag (e.g. "tmux", "zellij", "screen", "noop").
    pub mux_kind: Vec<u8>,
    /// Multiplexer-specific window reference (opaque diagnostic string).
    pub window_ref: Vec<u8>,
    /// Multiplexer-specific pane reference (opaque diagnostic string).
    pub pane_ref: Vec<u8>,
    /// JSON-encoded `AgentChoice`.
    pub agent_choice_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RegisterExternalSessionResponse {
    pub request_id: u64,
    /// Empty on success; non-empty UTF-8 error message on failure.
    pub error: Vec<u8>,
}

/// Prepare a session without spawning the agent. M13c (N3e):
/// the TUI calls this to pre-allocate a session id and obtain the
/// agent argv + env it needs to spawn the agent locally in a
/// multiplexer pane.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct PrepareSessionRequest {
    pub request_id: u64,
    /// JSON-encoded `TaskLaunchParams`.
    pub params_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct PrepareSessionResponse {
    pub request_id: u64,
    /// JSON-encoded `Result<PreparedSession, String>`.
    pub result_json: Vec<u8>,
}

/// Clean up an arena workspace for the given session. M13c (N3e).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct CleanupArenaWorkspaceRequest {
    pub request_id: u64,
    pub session_id: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct CleanupArenaWorkspaceResponse {
    pub request_id: u64,
    /// JSON-encoded `Result<(), String>`.
    pub result_json: Vec<u8>,
}

/// Compute the launch command lines for the provided params. M13c (N3e).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LaunchCommandsRequest {
    pub request_id: u64,
    /// JSON-encoded `TaskLaunchParams`.
    pub params_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LaunchCommandsResponse {
    pub request_id: u64,
    /// JSON-encoded `Vec<TaskLaunchCommand>`.
    pub commands_json: Vec<u8>,
}

/// M13d (N4a): prepare a writable workspace via the daemon. The daemon
/// dispatches to `prepare_workspace_with_fallback` (local mode) or
/// proxies to the configured remote `ah serve` (remote mode).
///
/// Rich payloads are JSON-in-SSZ (`ah-core::workspace_prep::PrepareWorkspaceRequestPayload`
/// / `PreparedWorkspace`) per the M4 wire convention.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct PrepareWorkspaceRequest {
    pub request_id: u64,
    /// JSON-encoded `ah-core::workspace_prep::PrepareWorkspaceRequestPayload`.
    /// Carries the repo path, starting point, working-copy mode, and the
    /// optional fs-snapshots provider hint.
    pub payload_json: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct PrepareWorkspaceResponse {
    pub request_id: u64,
    /// JSON-encoded `Result<ah-core::workspace_prep::PreparedWorkspace, String>`.
    pub result_json: Vec<u8>,
}

/// M13d (N4d): clean up a workspace previously returned by `PrepareWorkspace`.
/// The daemon uses the `cleanup_token`'s prefix to dispatch to the correct
/// snapshot provider. In remote mode this is forwarded to the remote server.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct CleanupWorkspaceRequest {
    pub request_id: u64,
    /// Cleanup token returned by `PrepareWorkspace`.
    pub cleanup_token: Vec<u8>,
    /// Workspace exec_path (used for fallback provider auto-detection
    /// when the cleanup-token prefix doesn't match a known provider).
    pub exec_path: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct CleanupWorkspaceResponse {
    pub request_id: u64,
    /// JSON-encoded `Result<(), String>`.
    pub result_json: Vec<u8>,
}

/// M13e2 (N6a): request the daemon open a bidirectional byte tunnel to the
/// session-socket UDS for the given `(session_id, execution_id)`. After the
/// daemon replies with `OpenSessionSocketTunnel(... ok=true)`, the
/// control-plane UDS stream that carried this request transitions out of
/// the SSZ-framed `ControlRequest`/`ControlResponse` protocol and into
/// raw byte mode: every subsequent byte the client writes is forwarded
/// verbatim to the executor's session-socket, and every byte received from
/// the session-socket is written back to the client.
///
/// Because the connection mode flips after the response, a client that
/// wants to issue further `ControlRequest`s must open a fresh control
/// stream — the tunnel "consumes" this one. This matches HTTP CONNECT
/// semantics over a single TCP connection.
///
/// Local-mode resolution uses an injected resolver that maps
/// `(session_id, execution_id)` to a local UDS path. Remote-mode (where
/// the executor lives behind a remote `ah serve`) is served by the same RPC
/// via the richer `SessionTunnelResolver` (M13e2 / WS16): the daemon opens a
/// bidirectional stream over the executor's enrollment QUIC connection
/// (`ah_connectivity::session_tunnel::open_session_socket_tunnel`), the remote
/// executor resolves ITS local session socket and bridges, and bytes pipe
/// end-to-end. When no executor route exists the daemon returns the genuine
/// `ok=false` no-route error (not a blanket "unimplemented" stub).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct OpenSessionSocketTunnelRequest {
    pub request_id: u64,
    pub session_id: Vec<u8>,
    pub execution_id: Vec<u8>,
}

/// Response to [`OpenSessionSocketTunnelRequest`]. When `ok` is true,
/// the control stream becomes a raw byte tunnel immediately after the
/// response is fully written/read; the client must not send any further
/// `ControlRequest`s on the same stream. When `ok` is false, `error`
/// carries a UTF-8 reason and the stream remains in SSZ framing mode.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct OpenSessionSocketTunnelResponse {
    pub request_id: u64,
    pub ok: bool,
    pub error: Vec<u8>,
}

/// Send a follow-up prompt to a running session. The daemon dispatches
/// to the underlying `TaskManager::send_prompt`.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SendPromptRequest {
    pub request_id: u64,
    pub task_id: Vec<u8>,
    /// UTF-8 prompt text.
    pub text: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SendPromptResponse {
    pub request_id: u64,
    /// JSON-encoded `Result<(), String>`.
    pub result_json: Vec<u8>,
}

/// Fleet Connect M2: ask the per-user daemon to run a fleet-reconciliation
/// pass right now.
///
/// `ah login` and `ah logout` send this so a membership change takes effect
/// immediately instead of waiting for the next daemon start
/// (`Auto-Daemonization.md` §_Automatic fleet enrollment_ step 2). The request
/// carries no parameters: the daemon's inputs are the platform session store
/// and `enrollments.toml`, both of which the CLI has already written by the
/// time it pokes. Making the RPC parameterless is deliberate — a daemon that
/// accepted "reconcile *this* server" from a client would be taking the
/// client's word for which rows it owns, and §2.4.4 puts that authority in
/// exactly one place.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ReconcileFleetRequest {
    pub request_id: u64,
}

/// Reply to [`ReconcileFleetRequest`].
///
/// `result_json` is a JSON-encoded `Result<ReconcileFleetSummary, String>`
/// (the summary type lives in `ah-cli`, which owns the reconciler). A daemon
/// build with no reconciler wired in answers `Err(...)` rather than silently
/// reporting success, so a caller can tell "nothing to do" from "this daemon
/// cannot do it".
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ReconcileFleetResponse {
    pub request_id: u64,
    /// JSON-encoded `Result<serde_json::Value, String>`.
    pub result_json: Vec<u8>,
}

/// Federated-Remote-Daemon M1: ask the daemon for the state of its persistent
/// upstream connections, one per enabled `[servers.<name>]` entry
/// (`specs/Remote-Mode.md` §3.1).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetServerConnectionsRequest {
    pub request_id: u64,
}

/// Reply to [`GetServerConnectionsRequest`].
///
/// `result_json` is a JSON-encoded `Result<Vec<ServerConnectionStatus>, String>`
/// (the row type lives in `ah-server`, which owns the pool). A daemon with no
/// connection pool answers `Err(...)`, so a caller can tell "no servers
/// configured" (an empty list) from "this daemon keeps no upstream
/// connections". Rows never carry a credential.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetServerConnectionsResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

/// Self-Hosted-Fleet M14: the daemon's connected servers and each one's
/// executors, for the TUI's Fleet picker (`ah_core::fleet_target`). Any local
/// peer may ask; the reply carries names and ids, never a credential.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetFleetTargetsRequest {
    pub request_id: u64,
}

/// Reply to [`GetFleetTargetsRequest`]: `result_json` is a JSON
/// `Result<Vec<ah_server::fleet_tasks::FleetTargetServer>, String>`.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetFleetTargetsResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

/// Login-First-Onboarding M6: the daemon's own fleet enrollments, for
/// `ah login status` (`specs/Fleet-Observability.md` §4.2: "Automatic
/// enrollments are answered by the daemon that owns them").
///
/// The per-user daemon runs the connection loop of every `source = "auto"`
/// enrollment row (Executor-Enrollment.md §2.4.4), so it is the only process
/// that can say which address such a row dials, how long it has been
/// connecting and on which attempt. Any local peer may ask; the reply carries
/// names, addresses, states and certificate validity, never a credential.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetFleetEnrollmentsRequest {
    pub request_id: u64,
}

/// Reply to [`GetFleetEnrollmentsRequest`]: `result_json` is a JSON
/// `Result<Vec<EnrollmentStatus>, String>`, where the row type is
/// `ah_cli::enroll::control_protocol::EnrollmentStatus` (it lives in `ah-cli`,
/// which owns the enrollment pool). A daemon with no fleet pool answers
/// `Err(...)`.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetFleetEnrollmentsResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

/// Daemon-as-single-writer: a viewer asks the daemon to perform one write of the
/// agent notification channel (`specs/Agent-Notification-Channel.md` § "The
/// daemon is the single writer").
///
/// `payload_json` is a JSON `ah_notification_routing::QueueWriteRequest`. It is
/// opaque here because the contract lives with the queue, which this crate does
/// not depend on, and because the framing must stay stable while the operations
/// grow. Only a peer the kernel attests runs outside every sandbox may send it
/// (`ah-server`'s steering gate): the write names a session and an
/// organization, and a sandboxed agent must not append to another session's
/// queue.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct QueueWriteWireRequest {
    pub request_id: u64,
    pub payload_json: Vec<u8>,
}

/// Reply to [`QueueWriteWireRequest`]: `result_json` is a JSON
/// `Result<ah_notification_routing::QueueWriteReply, String>`. The `Err` side
/// is a daemon that could not even look at the request (no queue wired in).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct QueueWriteWireResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

/// RA-M1b S2 (`specs/Auto-Daemonization.md` § "Work that runs once per host"):
/// a wrapper's write to the session registry (`daemon.sqlite`), performed by
/// the daemon, which is that file's only writer.
///
/// `payload_json` is an `ah-cli` `SessionWriteRequest`. It is opaque here for
/// the reason [`QueueWriteWireRequest`]'s is: the contract lives with the
/// registry code in `ah-cli`, and the framing must stay stable while the
/// operations grow. Only a peer the kernel attests runs outside every sandbox
/// may send it (`ah-server`'s steering gate).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SessionWriteWireRequest {
    pub request_id: u64,
    pub payload_json: Vec<u8>,
}

/// Reply to [`SessionWriteWireRequest`]: `result_json` is a JSON
/// `Result<ah-cli SessionWriteReply, String>`. The `Err` side is a daemon that
/// could not even look at the request (no session writer wired in).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SessionWriteWireResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

/// Federated-Remote-Daemon M2: subscribe to a remote session's fine-grained
/// event and PTY streams (`specs/Remote-Mode.md` §3.2, "Granular Telemetry
/// Elevation").
///
/// The daemon elevates its upstream subscription for the session while at
/// least one local subscriber holds one, fans the frames out to every
/// subscriber, and closes the upstream streams as soon as the last one
/// unsubscribes or its control connection closes. Frames arrive as
/// [`SessionStreamFramePush`]es carrying the acknowledged `subscription_id`.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SubscribeSessionEventsRequest {
    pub request_id: u64,
    /// The remote session's id, UTF-8.
    pub session_id: Vec<u8>,
    /// The catalog name of its server, UTF-8; empty: the daemon looks it up
    /// in its index of remote sessions.
    pub server: Vec<u8>,
}

/// Reply to [`SubscribeSessionEventsRequest`]: the subscription and the
/// server it was resolved to when `ok`, the refusal in `error` otherwise.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SubscribeSessionEventsResponse {
    pub request_id: u64,
    pub ok: bool,
    pub subscription_id: u64,
    pub server: Vec<u8>,
    pub error: Vec<u8>,
}

/// Server-pushed: one frame of an elevated session subscription.
/// `frame_json` is a JSON-encoded `ElevatedFrame` (the type lives in
/// `ah-server`, which owns the elevation).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SessionStreamFramePush {
    pub subscription_id: u64,
    pub frame_json: Vec<u8>,
}

/// End an elevated session subscription of this connection.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct UnsubscribeSessionEventsRequest {
    pub request_id: u64,
    pub subscription_id: u64,
}

/// Reply to [`UnsubscribeSessionEventsRequest`]; `ok` is `false` for a
/// subscription this connection does not hold.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct UnsubscribeSessionEventsResponse {
    pub request_id: u64,
    pub ok: bool,
}

/// Federated-Remote-Daemon M2: ask for the daemon's index of remote sessions.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetRemoteSessionsRequest {
    pub request_id: u64,
}

/// Reply to [`GetRemoteSessionsRequest`]. `result_json` is a JSON-encoded
/// `Result<RemoteSessionsSnapshot, String>` (the type lives in `ah-server`);
/// a daemon with no connection pool answers `Err(...)`.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetRemoteSessionsResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

/// Federated-Remote-Daemon M3: read one session wherever it runs
/// (`specs/Remote-Mode.md` §3.5, "Transparent CLI Brokering").
///
/// This and the four requests after it share the daemon's session routing
/// table: a session this daemon holds answers `local` (the caller uses its
/// local path), one on a connected server is proxied over that server's pooled
/// connection, and the reply is a [`SessionRouteResponse`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetSessionRequest {
    pub request_id: u64,
    /// The session's id, UTF-8.
    pub session_id: Vec<u8>,
    /// The catalog name of its server, UTF-8; empty: the routing table
    /// decides (local, the index of remote sessions, else a lookup on every
    /// online server).
    pub server: Vec<u8>,
}

/// Federated-Remote-Daemon M3: gracefully stop a session wherever it runs
/// (`POST /api/v1/sessions/{id}/stop` on its server).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct StopSessionRequest {
    pub request_id: u64,
    pub session_id: Vec<u8>,
    /// See [`GetSessionRequest::server`].
    pub server: Vec<u8>,
    /// The stop reason, UTF-8; empty: none.
    pub reason: Vec<u8>,
}

/// Federated-Remote-Daemon M3: deliver a prompt to a session wherever it runs
/// (`POST /api/v1/sessions/{id}/prompt`). Named `SendSessionPrompt` on the
/// wire because `SendPrompt` is the task manager's follow-up prompt, which
/// keeps its meaning.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SendSessionPromptRequest {
    pub request_id: u64,
    pub session_id: Vec<u8>,
    /// See [`GetSessionRequest::server`].
    pub server: Vec<u8>,
    /// JSON-encoded `SessionPromptRequest` (`ah-rest-api-contract`).
    pub prompt_json: Vec<u8>,
}

/// Federated-Remote-Daemon M3: a session's whole diff, or one file's diff,
/// wherever it runs (`GET /api/v1/sessions/{id}/diff[/{path}]`).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetSessionDiffRequest {
    pub request_id: u64,
    pub session_id: Vec<u8>,
    /// See [`GetSessionRequest::server`].
    pub server: Vec<u8>,
    /// The file to diff, UTF-8; empty: the whole session.
    pub path: Vec<u8>,
    /// JSON-encoded `SessionFileDiffQuery` for a file diff; empty: none.
    pub query_json: Vec<u8>,
}

/// Federated-Remote-Daemon M3: a session's timeline wherever it runs
/// (`GET /api/v1/sessions/{id}/timeline`).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct GetSessionTimelineRequest {
    pub request_id: u64,
    pub session_id: Vec<u8>,
    /// See [`GetSessionRequest::server`].
    pub server: Vec<u8>,
}

/// Self-Hosted-Fleet M13: attach a session's terminal wherever it runs
/// (`specs/Remote-Mode.md` §3.5, `ah session attach` without `--server`).
///
/// Routed like the five requests above and answered with a
/// [`SessionRouteResponse`]. A `remote` reply means the daemon opened the
/// session's terminal on its server (`GET /api/v1/sessions/{id}/terminal`,
/// with the server's credential, which never leaves the daemon) and, exactly
/// as after a successful [`OpenSessionSocketTunnelRequest`], the stream that
/// carried this request becomes a raw byte tunnel carrying the session-socket
/// protocol right after the reply: the client reads and writes the attached
/// terminal on it and sends no further requests. Every other reply leaves
/// the stream in SSZ framing mode (`local`: attach this daemon's session
/// locally; `server_offline`, `not_found`, `remote_failed`).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct AttachSessionTerminalRequest {
    pub request_id: u64,
    pub session_id: Vec<u8>,
    /// See [`GetSessionRequest::server`].
    pub server: Vec<u8>,
    /// JSON-encoded `TerminalAttachOptions` (`ah-server`): read-only,
    /// backlog, viewport.
    pub options_json: Vec<u8>,
}

/// Reply to the routed session requests above.
///
/// `result_json` is a JSON-encoded `Result<SessionRouteReply, String>` (the
/// type lives in `ah-server`, which owns the routing table): `local`,
/// `remote` with the server's JSON answer, `remote_failed` with its error,
/// `server_offline` with the server's `GetServerConnections` row, or
/// `not_found` with the servers that were asked. A daemon with no connection
/// pool answers `Err(...)`.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SessionRouteResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

/// [`MintUiCredentialRequest::kind`]: a single-use WebUI login code.
pub const UI_CREDENTIAL_LOGIN_CODE: u8 = 1;
/// [`MintUiCredentialRequest::kind`]: the Electron GUI's bearer token. It
/// outlives the connection that minted it (12 hours), because the GUI obtains
/// it through a short-lived `ah webui --gui-token` child.
pub const UI_CREDENTIAL_GUI_TOKEN: u8 = 2;
/// [`MintUiCredentialRequest::kind`]: a GUI token bound to the control-socket
/// connection that minted it. The daemon revokes it when that connection
/// closes, however the client ends (exit, error, Ctrl-C, a kill), so a
/// short-lived CLI reader (`ah credentials status`) leaves no live token
/// behind. A daemon that predates it refuses it as an unknown kind.
pub const UI_CREDENTIAL_CONNECTION_GUI_TOKEN: u8 = 3;

/// SDS5: ask the daemon for a UI credential (`specs/Sensitive-Data-Sources.md`
/// § "Daemon authentication as implemented"). Loopback HTTP has no route that
/// mints one; only this request does, and the daemon answers it only for a
/// peer it attests as unsandboxed (and, on macOS, signed like the daemon).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct MintUiCredentialRequest {
    pub request_id: u64,
    /// [`UI_CREDENTIAL_LOGIN_CODE`], [`UI_CREDENTIAL_GUI_TOKEN`] or
    /// [`UI_CREDENTIAL_CONNECTION_GUI_TOKEN`].
    pub kind: u8,
}

/// Reply to [`MintUiCredentialRequest`]: the secret when `ok`, the refusal
/// reason in `error` otherwise.
#[derive(Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct MintUiCredentialResponse {
    pub request_id: u64,
    pub ok: bool,
    /// The credential. Never rendered by `Debug`.
    pub secret: Vec<u8>,
    pub error: Vec<u8>,
}

// Manual `Debug`: `ControlResponse` derives it and replies are logged on
// unexpected-reply paths, so the secret must not be part of the rendering.
impl std::fmt::Debug for MintUiCredentialResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MintUiCredentialResponse")
            .field("request_id", &self.request_id)
            .field("ok", &self.ok)
            .field(
                "secret",
                &format_args!("[REDACTED; {} bytes]", self.secret.len()),
            )
            .field("error", &String::from_utf8_lossy(&self.error))
            .finish()
    }
}

/// Account Limits Dashboard AL2c: ask the daemon for the limit-ingest
/// capability of a session's capture wrapper
/// (`specs/Account-Limits-Dashboard.md` § "Rank 1: passive recording in the
/// proxy", sink (b)). The answer is a session capability token that grants no
/// data source and names `limit_accounts`, the accounts whose limit
/// observations the wrapper may post to
/// `POST /api/v1/account-limits/observations:batch`, and the URL of the
/// daemon's token-only session listener. Like [`MintUiCredentialRequest`],
/// only this request mints one, and the daemon answers it only for a peer it
/// attests as unsandboxed: a sandboxed agent cannot mint a token for an
/// account its launcher did not name.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct MintSessionCapabilityRequest {
    pub request_id: u64,
    /// The session's id (`AH_SESSION_ID`).
    pub session_id: Vec<u8>,
    /// The accounts (`<agent>:<name>`), each UTF-8.
    pub limit_accounts: Vec<Vec<u8>>,
    /// `true`: the token lives only while this control connection is open
    /// (the daemon revokes it when the connection closes), for a launcher
    /// that waits for its sandboxed agent and holds the connection until
    /// then. `false`: the token expires a day after minting, for a launcher
    /// that replaces itself with the sandbox (macOS) and so cannot hold one.
    pub bind_to_connection: bool,
}

/// Reply to [`MintSessionCapabilityRequest`]: the token and the session
/// listener's URL (`http://127.0.0.1:<port>/api/v1`) when `ok`, the refusal
/// reason in `error` otherwise.
#[derive(Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct MintSessionCapabilityResponse {
    pub request_id: u64,
    pub ok: bool,
    /// The token. Never rendered by `Debug`.
    pub token: Vec<u8>,
    pub session_url: Vec<u8>,
    pub error: Vec<u8>,
}

/// A sandboxed agent launch that grants a browser profile
/// (`--data-source browser-profile:<name>`) asks the daemon for its session
/// capability (`specs/Browser-Automation/Browser-Command.md` § "From inside a
/// sandbox"): a launch the daemon's executor did not start has no token, so
/// its `ah browser` could not reach the daemon's browser host. The daemon
/// records the launch as a live session of its own, for as long as this
/// control connection stays open (the launcher holds it until its agent
/// exits), and answers the environment the agent needs: the token, which
/// lists only the granted `browser-profile:` sources the configuration
/// offers to agents, the session listener's URL, the grant and the session
/// id. Only a peer the daemon attests as unsandboxed is answered, as for
/// [`MintSessionCapabilityRequest`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct MintBrowserSessionRequest {
    pub request_id: u64,
    /// The launch's session id (`AH_SESSION_ID`), or empty for the daemon to
    /// choose one. An id the daemon already knows is refused.
    pub session_id: Vec<u8>,
    /// The granted `browser-profile:<name>` sources, each UTF-8.
    pub browser_profiles: Vec<Vec<u8>>,
    /// The launch's `--allow-network`: the session's browser gets no network
    /// without it.
    pub allow_network: bool,
}

/// Reply to [`MintBrowserSessionRequest`]: when `ok`, the session's id and
/// the agent's environment entries as a JSON array of `[name, value]` pairs
/// (`env_json`, which carries the token); the refusal in `error` otherwise.
#[derive(Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct MintBrowserSessionResponse {
    pub request_id: u64,
    pub ok: bool,
    pub session_id: Vec<u8>,
    /// Never rendered by `Debug`: it holds the token.
    pub env_json: Vec<u8>,
    pub error: Vec<u8>,
}

impl std::fmt::Debug for MintBrowserSessionResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MintBrowserSessionResponse")
            .field("request_id", &self.request_id)
            .field("ok", &self.ok)
            .field("session_id", &String::from_utf8_lossy(&self.session_id))
            .field(
                "env_json",
                &format_args!("[REDACTED; {} bytes]", self.env_json.len()),
            )
            .field("error", &String::from_utf8_lossy(&self.error))
            .finish()
    }
}

// Manual `Debug`, for the reason given at `MintUiCredentialResponse`.
impl std::fmt::Debug for MintSessionCapabilityResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MintSessionCapabilityResponse")
            .field("request_id", &self.request_id)
            .field("ok", &self.ok)
            .field(
                "token",
                &format_args!("[REDACTED; {} bytes]", self.token.len()),
            )
            .field("session_url", &String::from_utf8_lossy(&self.session_url))
            .field("error", &String::from_utf8_lossy(&self.error))
            .finish()
    }
}

/// GA7 / DMI-AREQ1: one desktop input or kill-switch request
/// (`specs/Computer-Use/Computer-Use.md` § "Daemon-mediated desktop input").
/// The daemon performs it under its own grant, for a caller it can place: the
/// user's own attested client, or a sandboxed caller that presents
/// `capability` (a token from [`MintDesktopCapabilityRequest`]) for
/// `session_id`. `op_json` is a `desktop_input::DesktopOp`.
#[derive(Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct DesktopRequest {
    pub request_id: u64,
    /// The session the request acts for (`AH_SESSION_ID`, or the user's own
    /// session name). UTF-8.
    pub session_id: Vec<u8>,
    /// A desktop capability token, or empty for the user's own client. Never
    /// rendered by `Debug`.
    pub capability: Vec<u8>,
    /// JSON of a `desktop_input::DesktopOp`.
    pub op_json: Vec<u8>,
}

// Manual `Debug`: the capability is a bearer token.
impl std::fmt::Debug for DesktopRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopRequest")
            .field("request_id", &self.request_id)
            .field("session_id", &String::from_utf8_lossy(&self.session_id))
            .field(
                "capability",
                &format_args!("[REDACTED; {} bytes]", self.capability.len()),
            )
            // A `type` operation carries the typed text, so the operation is
            // rendered by its size only (DMI-AREQ1: no typed text in logs).
            .field(
                "op_json",
                &format_args!("[REDACTED; {} bytes]", self.op_json.len()),
            )
            .finish()
    }
}

/// Reply to [`DesktopRequest`]. `ok` carries `message` (and `result_json`
/// when the verb returns data). A refusal carries a stable `code`
/// (`desktop_input::CODE_*`), the grant it is about in `grant` (empty unless
/// the code is `grant-missing`) and a human `message`.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct DesktopResponse {
    pub request_id: u64,
    pub ok: bool,
    pub code: Vec<u8>,
    pub grant: Vec<u8>,
    pub message: Vec<u8>,
    pub result_json: Vec<u8>,
}

/// GA7 / DMI-AREQ1: the grant status query the health check reads (GA8).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct DesktopGrantsRequest {
    pub request_id: u64,
}

/// Reply to [`DesktopGrantsRequest`]: a JSON `desktop_input::GrantSnapshot`
/// when `ok`, the refusal in `error` otherwise.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct DesktopGrantsResponse {
    pub request_id: u64,
    pub ok: bool,
    pub grants_json: Vec<u8>,
    pub error: Vec<u8>,
}

/// GA8 / DMI-AREQ1: ask the daemon to raise the OS prompt for one grant, so the
/// OS attributes the grant to the daemon's identity (Agent Harbor), whatever
/// process ran `ah health fix-accessibility`. Only the user's own attested
/// client may send it.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct DesktopRequestGrantRequest {
    pub request_id: u64,
    /// The grant's name, [`crate::desktop_input::Grant::as_str`]. UTF-8.
    pub grant: Vec<u8>,
}

/// Reply to [`DesktopRequestGrantRequest`]: the outcome's name (a
/// [`crate::desktop_input::RequestOutcome`]) when `ok`, the refusal in `error`
/// otherwise.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct DesktopRequestGrantResponse {
    pub request_id: u64,
    pub ok: bool,
    pub outcome: Vec<u8>,
    pub error: Vec<u8>,
}

/// GA7 / DMI-AREQ1: mint a desktop capability for a sandboxed caller, the
/// `MintSessionCapability` pattern. Only the user's own attested client may
/// send it. The capability is bound to `session_id`, allows `verbs`
/// (`desktop_input::CAPABILITY_READ` or `CAPABILITY_INPUT`) on `apps` (an
/// empty list means any application), and expires after `ttl_secs`.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct MintDesktopCapabilityRequest {
    pub request_id: u64,
    pub session_id: Vec<u8>,
    /// The agent the consent prompt names. UTF-8.
    pub agent: Vec<u8>,
    pub verbs: Vec<Vec<u8>>,
    pub apps: Vec<Vec<u8>>,
    pub ttl_secs: u64,
}

/// Reply to [`MintDesktopCapabilityRequest`]: the token when `ok`, the
/// refusal in `error` otherwise. The token is a bearer secret and is never
/// rendered by `Debug`.
#[derive(Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct MintDesktopCapabilityResponse {
    pub request_id: u64,
    pub ok: bool,
    pub token: Vec<u8>,
    pub error: Vec<u8>,
}

// Manual `Debug`, for the reason given at `MintSessionCapabilityResponse`.
impl std::fmt::Debug for MintDesktopCapabilityResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MintDesktopCapabilityResponse")
            .field("request_id", &self.request_id)
            .field("ok", &self.ok)
            .field(
                "token",
                &format_args!("[REDACTED; {} bytes]", self.token.len()),
            )
            .field("error", &String::from_utf8_lossy(&self.error))
            .finish()
    }
}

/// M11 (AUL-AREQ2): a request about the primary TUI dashboard
/// (`specs/Handling-AH-URL-Scheme.md` § "The primary dashboard"). `op_json` is
/// a JSON [`crate::dashboard_wire::DashboardOp`]. A dashboard registers on a
/// connection of its own and keeps it open: the daemon takes the dashboard's
/// pid from that connection's kernel peer credentials, and drops the
/// registration when the connection closes.
#[derive(Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct DashboardRequest {
    pub request_id: u64,
    pub op_json: Vec<u8>,
}

// Manual `Debug`: an `open` operation for a shared session carries its share
// token, so the operation is rendered by its size only.
impl std::fmt::Debug for DashboardRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DashboardRequest")
            .field("request_id", &self.request_id)
            .field(
                "op_json",
                &format_args!("[REDACTED; {} bytes]", self.op_json.len()),
            )
            .finish()
    }
}

/// Reply to [`DashboardRequest`]. `ok` carries the operation's JSON result in
/// `result_json` (empty for an operation without one). A refusal carries a
/// stable `code` (`dashboard_wire::CODE_*`) and a human `message`.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct DashboardResponse {
    pub request_id: u64,
    pub ok: bool,
    pub code: Vec<u8>,
    pub message: Vec<u8>,
    pub result_json: Vec<u8>,
}

/// Agent Session Supervision §3.2 (operator decision 2026-11-26): ask the
/// daemon to launch a supervised session. The daemon commits the launch
/// obligation, starts and owns the runner, and answers once the agent has a
/// verified process identity. `control_command_id` is the caller's stable id of
/// this launch across retries and reconnects, `payload_hash` is
/// [`crate::supervised_launch_wire::payload_hash`] of `request_json`, a JSON
/// [`crate::supervised_launch_wire::SupervisedLaunchRequest`]
/// (Daemon-Hot-Upgrades.md § Control RPC). An older daemon cannot decode it and
/// answers [`ERROR_KIND_DECODE`].
///
/// `Debug` is manual: the request holds the task's prompt.
#[derive(Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LaunchSupervisedSessionRequest {
    pub request_id: u64,
    pub control_command_id: Vec<u8>,
    pub payload_hash: Vec<u8>,
    pub request_json: Vec<u8>,
}

impl std::fmt::Debug for LaunchSupervisedSessionRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchSupervisedSessionRequest")
            .field("request_id", &self.request_id)
            .field(
                "control_command_id",
                &String::from_utf8_lossy(&self.control_command_id),
            )
            .field("payload_hash", &String::from_utf8_lossy(&self.payload_hash))
            .field(
                "request_json",
                &format_args!("[REDACTED; {} bytes]", self.request_json.len()),
            )
            .finish()
    }
}

/// Reply to [`LaunchSupervisedSessionRequest`]: `result_json` is a JSON
/// [`crate::supervised_launch_wire::SupervisedLaunchResult`].
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LaunchSupervisedSessionResponse {
    pub request_id: u64,
    pub result_json: Vec<u8>,
}

/// M11 (AUL-AREQ2) and M9e: server-pushed on a registration's connection:
/// show `target_json`, already validated by the daemon. For a dashboard it is
/// a JSON [`crate::dashboard_wire::OpenTarget`]; for a session viewer it is a
/// JSON [`crate::dashboard_wire::ViewerIntent`]. `dashboard_id` names the
/// registration (dashboard or viewer) it is for,
/// so a dashboard that registered again after a daemon restart can tell a
/// stale push from a current one. Not a reply to any request.
///
/// `Debug` is manual: a shared target carries a share token, which is never
/// rendered in a log.
#[derive(Clone, PartialEq, Eq, SszEncode, SszDecode)]
pub struct DashboardPush {
    pub dashboard_id: Vec<u8>,
    pub target_json: Vec<u8>,
}

impl std::fmt::Debug for DashboardPush {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DashboardPush")
            .field("dashboard_id", &String::from_utf8_lossy(&self.dashboard_id))
            .field(
                "target_json",
                &format_args!("[REDACTED; {} bytes]", self.target_json.len()),
            )
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SubscribeAckResponse {
    pub request_id: u64,
    pub subscription_id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct TaskEventPush {
    pub subscription_id: u64,
    pub event_json: Vec<u8>,
}

/// Numeric tag identifying the kind of `ErrorResponse`.
pub const ERROR_KIND_UNIMPLEMENTED: u8 = 1;
pub const ERROR_KIND_INTERNAL: u8 = 2;
pub const ERROR_KIND_LAGGED: u8 = 3;
pub const ERROR_KIND_DECODE: u8 = 4;
/// The daemon refused the request to this peer (a control-socket gate in
/// `ah_server::rpc::server`), for a request whose own response carries no
/// failure (`SetMcpConfigPath`). The message says why.
pub const ERROR_KIND_REFUSED: u8 = 5;

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ErrorResponse {
    pub request_id: u64,
    pub kind: u8,
    pub message: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum ControlRequest {
    LaunchTask(LaunchTaskRequest),
    GetInitialTasks(GetInitialTasksRequest),
    SaveDraftTask(SaveDraftRequest),
    StopTask(StopTaskRequest),
    ClearTask(ClearTaskRequest),
    SetMcpConfigPath(SetMcpConfigPathRequest),
    SubscribeTaskEvents(SubscribeTaskEventsRequest),
    Ping(u64),
    RegisterExternalSession(RegisterExternalSessionRequest),
    PrepareSession(PrepareSessionRequest),
    CleanupArenaWorkspace(CleanupArenaWorkspaceRequest),
    LaunchCommands(LaunchCommandsRequest),
    PrepareWorkspace(PrepareWorkspaceRequest),
    CleanupWorkspace(CleanupWorkspaceRequest),
    OpenSessionSocketTunnel(OpenSessionSocketTunnelRequest),
    SendPrompt(SendPromptRequest),
    ReconcileFleet(ReconcileFleetRequest),
    MintUiCredential(MintUiCredentialRequest),
    MintSessionCapability(MintSessionCapabilityRequest),
    GetServerConnections(GetServerConnectionsRequest),
    SubscribeSessionEvents(SubscribeSessionEventsRequest),
    UnsubscribeSessionEvents(UnsubscribeSessionEventsRequest),
    GetRemoteSessions(GetRemoteSessionsRequest),
    // Federated-Remote-Daemon M3: routed session operations. Appended, so
    // every earlier variant keeps its union tag.
    GetSession(GetSessionRequest),
    StopSession(StopSessionRequest),
    SendSessionPrompt(SendSessionPromptRequest),
    GetSessionDiff(GetSessionDiffRequest),
    GetSessionTimeline(GetSessionTimelineRequest),
    // Self-Hosted-Fleet M13: the routed terminal attach. Appended.
    AttachSessionTerminal(AttachSessionTerminalRequest),
    // Self-Hosted-Fleet M14: the TUI's Fleet picker. Appended.
    GetFleetTargets(GetFleetTargetsRequest),
    // GA7 / DMI-AREQ1: daemon-mediated desktop input. Appended.
    Desktop(DesktopRequest),
    DesktopGrants(DesktopGrantsRequest),
    MintDesktopCapability(MintDesktopCapabilityRequest),
    // GA8 / DMI-AREQ1: the grant prompt the health fix raises. Appended.
    DesktopRequestGrant(DesktopRequestGrantRequest),
    // Login-First-Onboarding M6: `ah login status`. Appended.
    GetFleetEnrollments(GetFleetEnrollmentsRequest),
    // Daemon-as-single-writer: a viewer's queue write. Appended.
    QueueWrite(QueueWriteWireRequest),
    // AQ6: a directly launched sandboxed agent's browser session. Appended.
    MintBrowserSession(MintBrowserSessionRequest),
    // M11 (AUL-AREQ2): the primary dashboard registry. Appended.
    Dashboard(DashboardRequest),
    // RA-M1b S2: a wrapper's session-registry write. Appended.
    SessionWrite(SessionWriteWireRequest),
    // Agent Session Supervision §3.2: a supervised launch. Appended.
    LaunchSupervisedSession(LaunchSupervisedSessionRequest),
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum ControlResponse {
    LaunchTask(LaunchTaskResponse),
    GetInitialTasks(GetInitialTasksResponse),
    SaveDraftTask(SaveDraftResponse),
    StopTask(StopTaskResponse),
    ClearTask(ClearTaskResponse),
    SetMcpConfigPath(SetMcpConfigPathResponse),
    SubscribeTaskEventsAck(SubscribeAckResponse),
    Pong(u64),
    Error(ErrorResponse),
    /// Server-pushed: a SessionEvent for a subscribed task_id.
    /// Not a reply to a specific request; the request_id field on the
    /// nested struct is the subscription id returned by
    /// `SubscribeTaskEventsAck`.
    TaskEvent(TaskEventPush),
    RegisterExternalSession(RegisterExternalSessionResponse),
    PrepareSession(PrepareSessionResponse),
    CleanupArenaWorkspace(CleanupArenaWorkspaceResponse),
    LaunchCommands(LaunchCommandsResponse),
    PrepareWorkspace(PrepareWorkspaceResponse),
    CleanupWorkspace(CleanupWorkspaceResponse),
    OpenSessionSocketTunnel(OpenSessionSocketTunnelResponse),
    SendPrompt(SendPromptResponse),
    ReconcileFleet(ReconcileFleetResponse),
    MintUiCredential(MintUiCredentialResponse),
    MintSessionCapability(MintSessionCapabilityResponse),
    GetServerConnections(GetServerConnectionsResponse),
    SubscribeSessionEvents(SubscribeSessionEventsResponse),
    /// Server-pushed: a frame of the subscription acknowledged by
    /// `SubscribeSessionEvents`.
    SessionStreamFrame(SessionStreamFramePush),
    UnsubscribeSessionEvents(UnsubscribeSessionEventsResponse),
    GetRemoteSessions(GetRemoteSessionsResponse),
    // Federated-Remote-Daemon M3: one reply per routed session request, in
    // the same order as the requests.
    GetSession(SessionRouteResponse),
    StopSession(SessionRouteResponse),
    SendSessionPrompt(SessionRouteResponse),
    GetSessionDiff(SessionRouteResponse),
    GetSessionTimeline(SessionRouteResponse),
    // Self-Hosted-Fleet M13: the reply to `AttachSessionTerminal`.
    AttachSessionTerminal(SessionRouteResponse),
    // Self-Hosted-Fleet M14: the reply to `GetFleetTargets`.
    GetFleetTargets(GetFleetTargetsResponse),
    // GA7 / DMI-AREQ1: the replies to the three requests above. Appended.
    Desktop(DesktopResponse),
    DesktopGrants(DesktopGrantsResponse),
    MintDesktopCapability(MintDesktopCapabilityResponse),
    // GA8 / DMI-AREQ1: the reply to `DesktopRequestGrant`. Appended.
    DesktopRequestGrant(DesktopRequestGrantResponse),
    // Login-First-Onboarding M6: the reply to `GetFleetEnrollments`. Appended.
    GetFleetEnrollments(GetFleetEnrollmentsResponse),
    // Daemon-as-single-writer: the reply to `QueueWrite`. Appended.
    QueueWrite(QueueWriteWireResponse),
    // AQ6: the reply to `MintBrowserSession`. Appended.
    MintBrowserSession(MintBrowserSessionResponse),
    // M11 (AUL-AREQ2): the reply to `Dashboard`. Appended.
    Dashboard(DashboardResponse),
    /// Server-pushed: a target for the dashboard registered on this
    /// connection (M11). Appended.
    DashboardPush(DashboardPush),
    /// RA-M1b S2: the reply to `SessionWrite`. Appended.
    SessionWrite(SessionWriteWireResponse),
    // Agent Session Supervision §3.2: the reply to `LaunchSupervisedSession`.
    // Appended.
    LaunchSupervisedSession(LaunchSupervisedSessionResponse),
}

impl ControlRequest {
    pub fn request_id(&self) -> u64 {
        match self {
            ControlRequest::LaunchTask(r) => r.request_id,
            ControlRequest::GetInitialTasks(r) => r.request_id,
            ControlRequest::SaveDraftTask(r) => r.request_id,
            ControlRequest::StopTask(r) => r.request_id,
            ControlRequest::ClearTask(r) => r.request_id,
            ControlRequest::SetMcpConfigPath(r) => r.request_id,
            ControlRequest::SubscribeTaskEvents(r) => r.request_id,
            ControlRequest::Ping(id) => *id,
            ControlRequest::RegisterExternalSession(r) => r.request_id,
            ControlRequest::PrepareSession(r) => r.request_id,
            ControlRequest::CleanupArenaWorkspace(r) => r.request_id,
            ControlRequest::LaunchCommands(r) => r.request_id,
            ControlRequest::PrepareWorkspace(r) => r.request_id,
            ControlRequest::CleanupWorkspace(r) => r.request_id,
            ControlRequest::OpenSessionSocketTunnel(r) => r.request_id,
            ControlRequest::SendPrompt(r) => r.request_id,
            ControlRequest::ReconcileFleet(r) => r.request_id,
            ControlRequest::MintUiCredential(r) => r.request_id,
            ControlRequest::MintSessionCapability(r) => r.request_id,
            ControlRequest::GetServerConnections(r) => r.request_id,
            ControlRequest::SubscribeSessionEvents(r) => r.request_id,
            ControlRequest::UnsubscribeSessionEvents(r) => r.request_id,
            ControlRequest::GetRemoteSessions(r) => r.request_id,
            ControlRequest::GetSession(r) => r.request_id,
            ControlRequest::StopSession(r) => r.request_id,
            ControlRequest::SendSessionPrompt(r) => r.request_id,
            ControlRequest::GetSessionDiff(r) => r.request_id,
            ControlRequest::GetSessionTimeline(r) => r.request_id,
            ControlRequest::AttachSessionTerminal(r) => r.request_id,
            ControlRequest::GetFleetTargets(r) => r.request_id,
            ControlRequest::Desktop(r) => r.request_id,
            ControlRequest::DesktopGrants(r) => r.request_id,
            ControlRequest::MintDesktopCapability(r) => r.request_id,
            ControlRequest::DesktopRequestGrant(r) => r.request_id,
            ControlRequest::GetFleetEnrollments(r) => r.request_id,
            ControlRequest::QueueWrite(r) => r.request_id,
            ControlRequest::MintBrowserSession(r) => r.request_id,
            ControlRequest::Dashboard(r) => r.request_id,
            ControlRequest::SessionWrite(r) => r.request_id,
            ControlRequest::LaunchSupervisedSession(r) => r.request_id,
        }
    }

    pub fn to_length_prefixed_bytes(&self) -> Vec<u8> {
        let payload = self.as_ssz_bytes();
        let mut framed = (payload.len() as u32).to_le_bytes().to_vec();
        framed.extend_from_slice(&payload);
        framed
    }

    pub async fn read_from<R>(reader: &mut R) -> std::io::Result<Self>
    where
        R: AsyncReadExt + Unpin,
    {
        let mut len_buf = [0u8; 4];
        reader.read_exact(&mut len_buf).await?;
        let len = u32::from_le_bytes(len_buf) as usize;

        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).await?;

        <ControlRequest as Decode>::from_ssz_bytes(&buf)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{:?}", e)))
    }

    pub async fn write_to<W>(&self, writer: &mut W) -> std::io::Result<()>
    where
        W: AsyncWriteExt + Unpin,
    {
        let framed = self.to_length_prefixed_bytes();
        writer.write_all(&framed).await
    }
}

impl ControlResponse {
    pub fn to_length_prefixed_bytes(&self) -> Vec<u8> {
        let payload = self.as_ssz_bytes();
        let mut framed = (payload.len() as u32).to_le_bytes().to_vec();
        framed.extend_from_slice(&payload);
        framed
    }

    pub async fn read_from<R>(reader: &mut R) -> std::io::Result<Self>
    where
        R: AsyncReadExt + Unpin,
    {
        let mut len_buf = [0u8; 4];
        reader.read_exact(&mut len_buf).await?;
        let len = u32::from_le_bytes(len_buf) as usize;

        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).await?;

        <ControlResponse as Decode>::from_ssz_bytes(&buf)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{:?}", e)))
    }

    pub async fn write_to<W>(&self, writer: &mut W) -> std::io::Result<()>
    where
        W: AsyncWriteExt + Unpin,
    {
        let framed = self.to_length_prefixed_bytes();
        writer.write_all(&framed).await
    }

    pub fn unimplemented(request_id: u64, what: &str) -> Self {
        ControlResponse::Error(ErrorResponse {
            request_id,
            kind: ERROR_KIND_UNIMPLEMENTED,
            message: what.as_bytes().to_vec(),
        })
    }

    pub fn internal(request_id: u64, msg: &str) -> Self {
        ControlResponse::Error(ErrorResponse {
            request_id,
            kind: ERROR_KIND_INTERNAL,
            message: msg.as_bytes().to_vec(),
        })
    }

    pub fn lagged(subscription_id: u64) -> Self {
        ControlResponse::Error(ErrorResponse {
            request_id: subscription_id,
            kind: ERROR_KIND_LAGGED,
            message: Vec::new(),
        })
    }

    pub fn decode_error(request_id: u64, what: &str) -> Self {
        ControlResponse::Error(ErrorResponse {
            request_id,
            kind: ERROR_KIND_DECODE,
            message: what.as_bytes().to_vec(),
        })
    }

    /// The request was refused to this peer ([`ERROR_KIND_REFUSED`]).
    pub fn refused(request_id: u64, why: &str) -> Self {
        ControlResponse::Error(ErrorResponse {
            request_id,
            kind: ERROR_KIND_REFUSED,
            message: why.as_bytes().to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    async fn round_trip_request(req: ControlRequest) {
        let (mut a, mut b) = duplex(4096);
        req.write_to(&mut a).await.expect("write");
        let decoded = ControlRequest::read_from(&mut b).await.expect("read");
        assert_eq!(decoded, req);
    }

    async fn round_trip_response(resp: ControlResponse) {
        let (mut a, mut b) = duplex(4096);
        resp.write_to(&mut a).await.expect("write");
        let decoded = ControlResponse::read_from(&mut b).await.expect("read");
        assert_eq!(decoded, resp);
    }

    /// SDS5: the UI-credential exchange round-trips, and a reply's `Debug`
    /// rendering (used on unexpected-reply paths) never carries the secret.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn mint_ui_credential_round_trips_and_debug_redacts_the_secret() {
        round_trip_request(ControlRequest::MintUiCredential(MintUiCredentialRequest {
            request_id: 9,
            kind: UI_CREDENTIAL_GUI_TOKEN,
        }))
        .await;
        let reply = MintUiCredentialResponse {
            request_id: 9,
            ok: true,
            secret: b"invented-ui-secret".to_vec(),
            error: Vec::new(),
        };
        round_trip_response(ControlResponse::MintUiCredential(reply.clone())).await;
        let rendered = format!("{:?}", ControlResponse::MintUiCredential(reply));
        assert!(!rendered.contains("invented-ui-secret"), "{rendered}");
        assert!(rendered.contains("REDACTED"), "{rendered}");
    }

    /// Account Limits AL2c: the limit-ingest capability exchange round-trips,
    /// it is a new variant after every existing one (an older peer decodes
    /// every earlier request unchanged), and a reply's `Debug` rendering never
    /// carries the token.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn mint_session_capability_round_trips_and_debug_redacts_the_token() {
        round_trip_request(ControlRequest::MintSessionCapability(
            MintSessionCapabilityRequest {
                request_id: 11,
                session_id: b"session-fixture".to_vec(),
                limit_accounts: vec![b"claude:work-fixture".to_vec()],
                bind_to_connection: true,
            },
        ))
        .await;
        let reply = MintSessionCapabilityResponse {
            request_id: 11,
            ok: true,
            token: b"invented-ingest-token".to_vec(),
            session_url: b"http://127.0.0.1:40000/api/v1".to_vec(),
            error: Vec::new(),
        };
        round_trip_response(ControlResponse::MintSessionCapability(reply.clone())).await;
        let rendered = format!("{:?}", ControlResponse::MintSessionCapability(reply));
        assert!(!rendered.contains("invented-ingest-token"), "{rendered}");
        assert!(rendered.contains("REDACTED"), "{rendered}");
        assert!(rendered.contains("127.0.0.1:40000"), "{rendered}");
        // The union tag of the existing variants is unchanged: the new
        // variant is appended after `MintUiCredential`.
        let ui = ControlRequest::MintUiCredential(MintUiCredentialRequest {
            request_id: 1,
            kind: UI_CREDENTIAL_GUI_TOKEN,
        })
        .as_ssz_bytes();
        let ingest = ControlRequest::MintSessionCapability(MintSessionCapabilityRequest {
            request_id: 1,
            session_id: Vec::new(),
            limit_accounts: Vec::new(),
            bind_to_connection: false,
        })
        .as_ssz_bytes();
        assert_eq!(ingest[0], ui[0] + 1);
    }

    /// AQ6: a direct launch's browser session request round-trips, is
    /// appended after every earlier variant, and its reply never renders the
    /// environment that carries the token.
    #[tokio::test]
    async fn a_dashboard_push_round_trips_and_hides_its_target_in_debug() {
        let push = DashboardPush {
            dashboard_id: b"d1".to_vec(),
            target_json: br#"{"kind":"shared","session_id":"s","share_token":"secret-token"}"#
                .to_vec(),
        };
        round_trip_response(ControlResponse::DashboardPush(push.clone())).await;
        let rendered = format!("{push:?}");
        assert!(!rendered.contains("secret-token"), "{rendered}");
        assert!(rendered.contains("d1"), "{rendered}");
    }

    /// §3.2: the supervised launch round-trips, is appended after every
    /// earlier variant (so an older daemon cannot mistake it for another
    /// request), and its `Debug` never renders the task (its prompt).
    #[tokio::test]
    async fn launch_supervised_session_round_trips_appended_and_redacted() {
        let request = ControlRequest::LaunchSupervisedSession(LaunchSupervisedSessionRequest {
            request_id: 61,
            control_command_id: b"cli:abc".to_vec(),
            payload_hash: b"sha256:00".to_vec(),
            request_json: br#"{"task":{"prompt":"secret prompt"}}"#.to_vec(),
        });
        round_trip_request(request.clone()).await;
        // The variant appended just before it: RA-M1b S2's session write.
        let previous = ControlRequest::SessionWrite(SessionWriteWireRequest {
            request_id: 1,
            payload_json: Vec::new(),
        })
        .as_ssz_bytes();
        assert_eq!(request.as_ssz_bytes()[0], previous[0] + 1);
        let rendered = format!("{request:?}");
        assert!(!rendered.contains("secret prompt"), "{rendered}");
        assert!(rendered.contains("cli:abc"), "{rendered}");
        let reply = ControlResponse::LaunchSupervisedSession(LaunchSupervisedSessionResponse {
            request_id: 61,
            result_json: br#"{"Ok":{}}"#.to_vec(),
        });
        round_trip_response(reply.clone()).await;
        let previous = ControlResponse::SessionWrite(SessionWriteWireResponse {
            request_id: 1,
            result_json: Vec::new(),
        })
        .as_ssz_bytes();
        assert_eq!(reply.as_ssz_bytes()[0], previous[0] + 1);
    }

    #[tokio::test]
    async fn dashboard_request_and_response_round_trip() {
        round_trip_request(ControlRequest::Dashboard(DashboardRequest {
            request_id: 41,
            op_json: br#"{"op":"primary"}"#.to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::Dashboard(DashboardResponse {
            request_id: 41,
            ok: false,
            code: b"not-live".to_vec(),
            message: b"that dashboard is gone".to_vec(),
            result_json: Vec::new(),
        }))
        .await;
    }

    #[tokio::test]
    async fn mint_browser_session_round_trips_and_debug_redacts_the_env() {
        let request = ControlRequest::MintBrowserSession(MintBrowserSessionRequest {
            request_id: 51,
            session_id: b"session-fixture".to_vec(),
            browser_profiles: vec![b"browser-profile:shop".to_vec()],
            allow_network: true,
        });
        round_trip_request(request.clone()).await;
        let previous = ControlRequest::QueueWrite(QueueWriteWireRequest {
            request_id: 1,
            payload_json: Vec::new(),
        })
        .as_ssz_bytes();
        assert_eq!(request.as_ssz_bytes()[0], previous[0] + 1);
        let reply = MintBrowserSessionResponse {
            request_id: 51,
            ok: true,
            session_id: b"session-fixture".to_vec(),
            env_json: br#"[["AH_SESSION_TOKEN","invented-session-token"]]"#.to_vec(),
            error: Vec::new(),
        };
        round_trip_response(ControlResponse::MintBrowserSession(reply.clone())).await;
        let rendered = format!("{:?}", ControlResponse::MintBrowserSession(reply));
        assert!(!rendered.contains("invented-session-token"), "{rendered}");
        assert!(rendered.contains("session-fixture"), "{rendered}");
    }

    /// GA7 / DMI-AREQ1: the desktop requests round-trip, and the capability
    /// token is never rendered. The three request variants and their replies
    /// are appended, so every earlier union tag is unchanged.
    #[tokio::test]
    async fn desktop_requests_round_trip_and_keep_the_capability_out_of_debug() {
        round_trip_request(ControlRequest::Desktop(DesktopRequest {
            request_id: 21,
            session_id: b"ses-fixture".to_vec(),
            capability: b"invented-capability-token".to_vec(),
            op_json: br#"{"verb":"click","x":1.0,"y":2.0,"button":"left"}"#.to_vec(),
        }))
        .await;
        round_trip_request(ControlRequest::DesktopGrants(DesktopGrantsRequest {
            request_id: 22,
        }))
        .await;
        round_trip_request(ControlRequest::MintDesktopCapability(
            MintDesktopCapabilityRequest {
                request_id: 23,
                session_id: b"ses-fixture".to_vec(),
                agent: b"invented-agent".to_vec(),
                verbs: vec![b"input".to_vec()],
                apps: Vec::new(),
                ttl_secs: 60,
            },
        ))
        .await;

        let reply = DesktopResponse {
            request_id: 21,
            ok: false,
            code: b"grant-missing".to_vec(),
            grant: b"accessibility".to_vec(),
            message: b"Grant Agent Harbor in System Settings".to_vec(),
            result_json: Vec::new(),
        };
        round_trip_response(ControlResponse::Desktop(reply)).await;
        round_trip_response(ControlResponse::DesktopGrants(DesktopGrantsResponse {
            request_id: 22,
            ok: true,
            grants_json: br#"{"accessibility":"granted"}"#.to_vec(),
            error: Vec::new(),
        }))
        .await;
        // GA8: the health fix raises a grant prompt through the daemon.
        round_trip_request(ControlRequest::DesktopRequestGrant(
            DesktopRequestGrantRequest {
                request_id: 24,
                grant: b"screen-recording".to_vec(),
            },
        ))
        .await;
        round_trip_response(ControlResponse::DesktopRequestGrant(
            DesktopRequestGrantResponse {
                request_id: 24,
                ok: true,
                outcome: b"prompt-raised".to_vec(),
                error: Vec::new(),
            },
        ))
        .await;
        let minted = MintDesktopCapabilityResponse {
            request_id: 23,
            ok: true,
            token: b"invented-capability-token".to_vec(),
            error: Vec::new(),
        };
        round_trip_response(ControlResponse::MintDesktopCapability(minted.clone())).await;

        let request = ControlRequest::Desktop(DesktopRequest {
            request_id: 21,
            session_id: b"ses-fixture".to_vec(),
            capability: b"invented-capability-token".to_vec(),
            op_json: Vec::new(),
        });
        let rendered = format!("{request:?}");
        assert!(
            !rendered.contains("invented-capability-token"),
            "{rendered}"
        );
        assert!(rendered.contains("REDACTED"), "{rendered}");
        let rendered = format!("{:?}", ControlResponse::MintDesktopCapability(minted));
        assert!(
            !rendered.contains("invented-capability-token"),
            "{rendered}"
        );

        // Appended after the last existing variant, `GetFleetTargets`.
        let fleet = ControlRequest::GetFleetTargets(GetFleetTargetsRequest { request_id: 1 })
            .as_ssz_bytes();
        let desktop = ControlRequest::Desktop(DesktopRequest {
            request_id: 1,
            session_id: Vec::new(),
            capability: Vec::new(),
            op_json: Vec::new(),
        })
        .as_ssz_bytes();
        assert_eq!(desktop[0], fleet[0] + 1);
    }

    /// Login-First-Onboarding M6: `GetFleetEnrollments` round-trips and is
    /// appended after `DesktopRequestGrant`, so every earlier union tag (and
    /// so every older peer's decoding of them) is unchanged.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_fleet_enrollments_round_trips_as_the_last_variant() {
        let previous = ControlRequest::DesktopRequestGrant(DesktopRequestGrantRequest {
            request_id: 1,
            grant: Vec::new(),
        })
        .as_ssz_bytes()[0];
        let request =
            ControlRequest::GetFleetEnrollments(GetFleetEnrollmentsRequest { request_id: 41 });
        assert_eq!(request.request_id(), 41);
        assert_eq!(request.as_ssz_bytes()[0], previous + 1);
        round_trip_request(request).await;

        let previous = ControlResponse::DesktopRequestGrant(DesktopRequestGrantResponse {
            request_id: 1,
            ok: false,
            outcome: Vec::new(),
            error: Vec::new(),
        })
        .as_ssz_bytes()[0];
        let reply = ControlResponse::GetFleetEnrollments(GetFleetEnrollmentsResponse {
            request_id: 41,
            result_json: br#"{"Ok":[]}"#.to_vec(),
        });
        assert_eq!(reply.as_ssz_bytes()[0], previous + 1);
        round_trip_response(reply).await;
    }

    /// Daemon-as-single-writer: `QueueWrite` round-trips and is appended after
    /// `GetFleetEnrollments`, so every earlier union tag is unchanged and an
    /// older daemon, which does not know this tag, closes the connection on it
    /// (the viewer then writes directly).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn queue_write_round_trips_as_the_last_variant() {
        let previous =
            ControlRequest::GetFleetEnrollments(GetFleetEnrollmentsRequest { request_id: 1 })
                .as_ssz_bytes()[0];
        let request = ControlRequest::QueueWrite(QueueWriteWireRequest {
            request_id: 52,
            payload_json: br#"{"version":1}"#.to_vec(),
        });
        assert_eq!(request.request_id(), 52);
        assert_eq!(request.as_ssz_bytes()[0], previous + 1);
        round_trip_request(request).await;

        let previous = ControlResponse::GetFleetEnrollments(GetFleetEnrollmentsResponse {
            request_id: 1,
            result_json: Vec::new(),
        })
        .as_ssz_bytes()[0];
        let reply = ControlResponse::QueueWrite(QueueWriteWireResponse {
            request_id: 52,
            result_json: br#"{"Ok":{"outcome":"mirrored"}}"#.to_vec(),
        });
        assert_eq!(reply.as_ssz_bytes()[0], previous + 1);
        round_trip_response(reply).await;
    }

    /// RA-M1b S2: `SessionWrite` round-trips and is appended after `Dashboard`
    /// (requests) and `DashboardPush` (replies), so every earlier union tag is
    /// unchanged and an older daemon, which does not know this tag, closes the
    /// connection on it (the wrapper then writes the registry itself).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_write_round_trips_as_the_last_variant() {
        let previous = ControlRequest::Dashboard(DashboardRequest {
            request_id: 1,
            op_json: Vec::new(),
        })
        .as_ssz_bytes()[0];
        let request = ControlRequest::SessionWrite(SessionWriteWireRequest {
            request_id: 53,
            payload_json: br#"{"version":1}"#.to_vec(),
        });
        assert_eq!(request.request_id(), 53);
        assert_eq!(request.as_ssz_bytes()[0], previous + 1);
        round_trip_request(request).await;

        let reply = ControlResponse::SessionWrite(SessionWriteWireResponse {
            request_id: 53,
            result_json: br#"{"Ok":"done"}"#.to_vec(),
        });
        round_trip_response(reply).await;
    }

    /// Federated-Remote-Daemon M1: the upstream-connection status exchange
    /// round-trips and is appended after every existing variant, so an older
    /// peer decodes every earlier request and reply unchanged.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_server_connections_round_trips_as_the_last_variant() {
        let request =
            ControlRequest::GetServerConnections(GetServerConnectionsRequest { request_id: 12 });
        assert_eq!(request.request_id(), 12);
        round_trip_request(request.clone()).await;
        let reply = GetServerConnectionsResponse {
            request_id: 12,
            result_json: br#"{"Ok":[]}"#.to_vec(),
        };
        round_trip_response(ControlResponse::GetServerConnections(reply.clone())).await;

        let previous_request =
            ControlRequest::MintSessionCapability(MintSessionCapabilityRequest {
                request_id: 1,
                session_id: Vec::new(),
                limit_accounts: Vec::new(),
                bind_to_connection: false,
            })
            .as_ssz_bytes();
        assert_eq!(request.as_ssz_bytes()[0], previous_request[0] + 1);
        let previous_reply =
            ControlResponse::MintSessionCapability(MintSessionCapabilityResponse {
                request_id: 1,
                ok: false,
                token: Vec::new(),
                session_url: Vec::new(),
                error: Vec::new(),
            })
            .as_ssz_bytes();
        assert_eq!(
            ControlResponse::GetServerConnections(reply).as_ssz_bytes()[0],
            previous_reply[0] + 1
        );
    }

    /// Federated-Remote-Daemon M2: the elevated-subscription and remote-index
    /// exchanges round-trip and are appended after `GetServerConnections`,
    /// so every earlier variant keeps its union tag.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_subscription_variants_round_trip_after_get_server_connections() {
        let subscribe = ControlRequest::SubscribeSessionEvents(SubscribeSessionEventsRequest {
            request_id: 13,
            session_id: b"s-1".to_vec(),
            server: b"hub".to_vec(),
        });
        let unsubscribe =
            ControlRequest::UnsubscribeSessionEvents(UnsubscribeSessionEventsRequest {
                request_id: 14,
                subscription_id: 7,
            });
        let remote = ControlRequest::GetRemoteSessions(GetRemoteSessionsRequest { request_id: 15 });
        for (request, id) in [(&subscribe, 13), (&unsubscribe, 14), (&remote, 15)] {
            assert_eq!(request.request_id(), id);
            round_trip_request(request.clone()).await;
        }
        let previous =
            ControlRequest::GetServerConnections(GetServerConnectionsRequest { request_id: 1 })
                .as_ssz_bytes()[0];
        assert_eq!(subscribe.as_ssz_bytes()[0], previous + 1);
        assert_eq!(unsubscribe.as_ssz_bytes()[0], previous + 2);
        assert_eq!(remote.as_ssz_bytes()[0], previous + 3);

        let replies = [
            ControlResponse::SubscribeSessionEvents(SubscribeSessionEventsResponse {
                request_id: 13,
                ok: true,
                subscription_id: 7,
                server: b"hub".to_vec(),
                error: Vec::new(),
            }),
            ControlResponse::SessionStreamFrame(SessionStreamFramePush {
                subscription_id: 7,
                frame_json: br#"{"kind":"ended"}"#.to_vec(),
            }),
            ControlResponse::UnsubscribeSessionEvents(UnsubscribeSessionEventsResponse {
                request_id: 14,
                ok: true,
            }),
            ControlResponse::GetRemoteSessions(GetRemoteSessionsResponse {
                request_id: 15,
                result_json: br#"{"Ok":{}}"#.to_vec(),
            }),
        ];
        let previous = ControlResponse::GetServerConnections(GetServerConnectionsResponse {
            request_id: 1,
            result_json: Vec::new(),
        })
        .as_ssz_bytes()[0];
        for (offset, reply) in replies.into_iter().enumerate() {
            assert_eq!(reply.as_ssz_bytes()[0], previous + 1 + offset as u8);
            round_trip_response(reply).await;
        }
    }

    /// Federated-Remote-Daemon M3: the routed session requests and their
    /// replies round-trip and are appended after `GetRemoteSessions`, so every
    /// earlier variant keeps its union tag.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn routed_session_variants_round_trip_after_get_remote_sessions() {
        let requests = [
            ControlRequest::GetSession(GetSessionRequest {
                request_id: 21,
                session_id: b"s-1".to_vec(),
                server: Vec::new(),
            }),
            ControlRequest::StopSession(StopSessionRequest {
                request_id: 22,
                session_id: b"s-1".to_vec(),
                server: b"hub".to_vec(),
                reason: b"done".to_vec(),
            }),
            ControlRequest::SendSessionPrompt(SendSessionPromptRequest {
                request_id: 23,
                session_id: b"s-1".to_vec(),
                server: Vec::new(),
                prompt_json: br#"{"prompt":"hi"}"#.to_vec(),
            }),
            ControlRequest::GetSessionDiff(GetSessionDiffRequest {
                request_id: 24,
                session_id: b"s-1".to_vec(),
                server: Vec::new(),
                path: b"src/a.rs".to_vec(),
                query_json: br#"{"context":3}"#.to_vec(),
            }),
            ControlRequest::GetSessionTimeline(GetSessionTimelineRequest {
                request_id: 25,
                session_id: b"s-1".to_vec(),
                server: Vec::new(),
            }),
        ];
        let previous =
            ControlRequest::GetRemoteSessions(GetRemoteSessionsRequest { request_id: 1 })
                .as_ssz_bytes()[0];
        for (offset, request) in requests.into_iter().enumerate() {
            assert_eq!(request.request_id(), 21 + offset as u64);
            assert_eq!(request.as_ssz_bytes()[0], previous + 1 + offset as u8);
            round_trip_request(request).await;
        }

        let reply = |request_id| SessionRouteResponse {
            request_id,
            result_json: br#"{"Ok":{"route":"local"}}"#.to_vec(),
        };
        let replies = [
            ControlResponse::GetSession(reply(21)),
            ControlResponse::StopSession(reply(22)),
            ControlResponse::SendSessionPrompt(reply(23)),
            ControlResponse::GetSessionDiff(reply(24)),
            ControlResponse::GetSessionTimeline(reply(25)),
        ];
        let previous = ControlResponse::GetRemoteSessions(GetRemoteSessionsResponse {
            request_id: 1,
            result_json: Vec::new(),
        })
        .as_ssz_bytes()[0];
        for (offset, reply) in replies.into_iter().enumerate() {
            assert_eq!(reply.as_ssz_bytes()[0], previous + 1 + offset as u8);
            round_trip_response(reply).await;
        }
    }

    /// Self-Hosted-Fleet M13: the routed terminal attach and its reply
    /// round-trip and are appended after `GetSessionTimeline`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn attach_session_terminal_round_trips_after_get_session_timeline() {
        let previous = ControlRequest::GetSessionTimeline(GetSessionTimelineRequest {
            request_id: 1,
            session_id: Vec::new(),
            server: Vec::new(),
        })
        .as_ssz_bytes()[0];
        let request = ControlRequest::AttachSessionTerminal(AttachSessionTerminalRequest {
            request_id: 31,
            session_id: b"s-1".to_vec(),
            server: Vec::new(),
            options_json: br#"{"read_only":false,"cols":80,"rows":24}"#.to_vec(),
        });
        assert_eq!(request.request_id(), 31);
        assert_eq!(request.as_ssz_bytes()[0], previous + 1);
        round_trip_request(request).await;

        let previous = ControlResponse::GetSessionTimeline(SessionRouteResponse {
            request_id: 1,
            result_json: Vec::new(),
        })
        .as_ssz_bytes()[0];
        let reply = ControlResponse::AttachSessionTerminal(SessionRouteResponse {
            request_id: 31,
            result_json: br#"{"Ok":{"route":"remote","server":"hub","body":null}}"#.to_vec(),
        });
        assert_eq!(reply.as_ssz_bytes()[0], previous + 1);
        round_trip_response(reply).await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_fleet_targets_round_trips_after_attach_session_terminal() {
        let previous = ControlRequest::AttachSessionTerminal(AttachSessionTerminalRequest {
            request_id: 1,
            session_id: Vec::new(),
            server: Vec::new(),
            options_json: Vec::new(),
        })
        .as_ssz_bytes()[0];
        let request = ControlRequest::GetFleetTargets(GetFleetTargetsRequest { request_id: 32 });
        assert_eq!(request.request_id(), 32);
        assert_eq!(request.as_ssz_bytes()[0], previous + 1);
        round_trip_request(request).await;

        let previous = ControlResponse::AttachSessionTerminal(SessionRouteResponse {
            request_id: 1,
            result_json: Vec::new(),
        })
        .as_ssz_bytes()[0];
        let reply = ControlResponse::GetFleetTargets(GetFleetTargetsResponse {
            request_id: 32,
            result_json: br#"{"Ok":[]}"#.to_vec(),
        });
        assert_eq!(reply.as_ssz_bytes()[0], previous + 1);
        round_trip_response(reply).await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn launch_task_request_round_trip() {
        round_trip_request(ControlRequest::LaunchTask(LaunchTaskRequest {
            request_id: 42,
            params_json: b"{\"hello\":\"world\"}".to_vec(),
        }))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn launch_task_response_round_trip() {
        round_trip_response(ControlResponse::LaunchTask(LaunchTaskResponse {
            request_id: 42,
            result_json: b"{\"session_ids\":[\"s1\"]}".to_vec(),
        }))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_initial_tasks_round_trip() {
        round_trip_request(ControlRequest::GetInitialTasks(GetInitialTasksRequest {
            request_id: 1,
        }))
        .await;
        round_trip_response(ControlResponse::GetInitialTasks(GetInitialTasksResponse {
            request_id: 1,
            drafts_json: b"[]".to_vec(),
            executions_json: b"[]".to_vec(),
        }))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn save_draft_round_trip() {
        round_trip_request(ControlRequest::SaveDraftTask(SaveDraftRequest {
            request_id: 7,
            draft_id: b"draft-1".to_vec(),
            description: b"do the thing".to_vec(),
            repository: b"repo".to_vec(),
            branch: b"main".to_vec(),
            models_json: b"[]".to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::SaveDraftTask(SaveDraftResponse {
            request_id: 7,
            result_json: b"\"Success\"".to_vec(),
        }))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn stop_clear_round_trip() {
        round_trip_request(ControlRequest::StopTask(StopTaskRequest {
            request_id: 11,
            task_id: b"t-1".to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::StopTask(StopTaskResponse {
            request_id: 11,
            result_json: b"\"Success\"".to_vec(),
        }))
        .await;
        round_trip_request(ControlRequest::ClearTask(ClearTaskRequest {
            request_id: 12,
            task_id: b"t-1".to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::ClearTask(ClearTaskResponse {
            request_id: 12,
            result_json: b"\"Success\"".to_vec(),
        }))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn set_mcp_config_path_round_trip() {
        round_trip_request(ControlRequest::SetMcpConfigPath(SetMcpConfigPathRequest {
            request_id: 3,
            mcp_config_path: b"/tmp/mcp.json".to_vec(),
            is_some: true,
        }))
        .await;
        round_trip_request(ControlRequest::SetMcpConfigPath(SetMcpConfigPathRequest {
            request_id: 4,
            mcp_config_path: Vec::new(),
            is_some: false,
        }))
        .await;
        round_trip_response(ControlResponse::SetMcpConfigPath(
            SetMcpConfigPathResponse { request_id: 3 },
        ))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn subscribe_and_event_round_trip() {
        round_trip_request(ControlRequest::SubscribeTaskEvents(
            SubscribeTaskEventsRequest {
                request_id: 99,
                task_id: b"task-x".to_vec(),
            },
        ))
        .await;
        round_trip_response(ControlResponse::SubscribeTaskEventsAck(
            SubscribeAckResponse {
                request_id: 99,
                subscription_id: 1,
            },
        ))
        .await;
        round_trip_response(ControlResponse::TaskEvent(TaskEventPush {
            subscription_id: 1,
            event_json: b"{\"type\":\"status\"}".to_vec(),
        }))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn ping_pong_round_trip() {
        round_trip_request(ControlRequest::Ping(123)).await;
        round_trip_response(ControlResponse::Pong(123)).await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn send_prompt_round_trip() {
        round_trip_request(ControlRequest::SendPrompt(SendPromptRequest {
            request_id: 7,
            task_id: b"task-7".to_vec(),
            text: b"hello world".to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::SendPrompt(SendPromptResponse {
            request_id: 7,
            result_json: b"null".to_vec(),
        }))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn register_external_session_round_trip() {
        round_trip_request(ControlRequest::RegisterExternalSession(
            RegisterExternalSessionRequest {
                request_id: 555,
                session_id: b"sess-1".to_vec(),
                agent_pid: 42,
                mux_kind: b"tmux".to_vec(),
                window_ref: b"@1".to_vec(),
                pane_ref: b"%2".to_vec(),
                agent_choice_json: b"{\"agent\":{\"software\":\"codex\",\"version\":\"latest\"},\"model\":\"gpt-test\"}"
                    .to_vec(),
            },
        ))
        .await;
        round_trip_response(ControlResponse::RegisterExternalSession(
            RegisterExternalSessionResponse {
                request_id: 555,
                error: Vec::new(),
            },
        ))
        .await;
        round_trip_response(ControlResponse::RegisterExternalSession(
            RegisterExternalSessionResponse {
                request_id: 556,
                error: b"agent_pid is zero".to_vec(),
            },
        ))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prepare_session_round_trip() {
        round_trip_request(ControlRequest::PrepareSession(PrepareSessionRequest {
            request_id: 401,
            params_json: b"{\"task_id\":\"x\"}".to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::PrepareSession(PrepareSessionResponse {
            request_id: 401,
            result_json: b"{\"Ok\":{\"session_id\":\"x\"}}".to_vec(),
        }))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_arena_workspace_round_trip() {
        round_trip_request(ControlRequest::CleanupArenaWorkspace(
            CleanupArenaWorkspaceRequest {
                request_id: 402,
                session_id: b"sess-arena".to_vec(),
            },
        ))
        .await;
        round_trip_response(ControlResponse::CleanupArenaWorkspace(
            CleanupArenaWorkspaceResponse {
                request_id: 402,
                result_json: b"{\"Ok\":null}".to_vec(),
            },
        ))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn launch_commands_round_trip() {
        round_trip_request(ControlRequest::LaunchCommands(LaunchCommandsRequest {
            request_id: 403,
            params_json: b"{\"task_id\":\"y\"}".to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::LaunchCommands(LaunchCommandsResponse {
            request_id: 403,
            commands_json: b"[]".to_vec(),
        }))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prepare_workspace_round_trip() {
        round_trip_request(ControlRequest::PrepareWorkspace(PrepareWorkspaceRequest {
            request_id: 501,
            payload_json:
                b"{\"repo_path\":\"/tmp/r\",\"starting_point\":{\"RepositoryBranch\":{\"repository\":\"/tmp/r\",\"branch\":\"main\"}},\"working_copy_mode\":\"InPlace\"}"
                    .to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::PrepareWorkspace(
            PrepareWorkspaceResponse {
                request_id: 501,
                result_json:
                    b"{\"Ok\":{\"path\":\"/tmp/r\",\"snapshot_ref\":null,\"cleanup_token\":null,\"host_handle\":\"Local\"}}"
                        .to_vec(),
            },
        ))
        .await;
        round_trip_response(ControlResponse::PrepareWorkspace(
            PrepareWorkspaceResponse {
                request_id: 502,
                result_json: b"{\"Err\":\"boom\"}".to_vec(),
            },
        ))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_workspace_round_trip() {
        round_trip_request(ControlRequest::CleanupWorkspace(CleanupWorkspaceRequest {
            request_id: 601,
            cleanup_token: b"git:abc".to_vec(),
            exec_path: b"/tmp/r".to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::CleanupWorkspace(
            CleanupWorkspaceResponse {
                request_id: 601,
                result_json: b"{\"Ok\":null}".to_vec(),
            },
        ))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn open_session_socket_tunnel_round_trip() {
        round_trip_request(ControlRequest::OpenSessionSocketTunnel(
            OpenSessionSocketTunnelRequest {
                request_id: 701,
                session_id: b"sess-tunnel".to_vec(),
                execution_id: b"exec-tunnel".to_vec(),
            },
        ))
        .await;
        round_trip_response(ControlResponse::OpenSessionSocketTunnel(
            OpenSessionSocketTunnelResponse {
                request_id: 701,
                ok: true,
                error: Vec::new(),
            },
        ))
        .await;
        round_trip_response(ControlResponse::OpenSessionSocketTunnel(
            OpenSessionSocketTunnelResponse {
                request_id: 702,
                ok: false,
                error: b"remote tunnel not yet implemented".to_vec(),
            },
        ))
        .await;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn error_round_trip() {
        round_trip_response(ControlResponse::Error(ErrorResponse {
            request_id: 5,
            kind: ERROR_KIND_UNIMPLEMENTED,
            message: b"task_status_watcher not supported over RPC".to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::Error(ErrorResponse {
            request_id: 6,
            kind: ERROR_KIND_INTERNAL,
            message: b"boom".to_vec(),
        }))
        .await;
        round_trip_response(ControlResponse::Error(ErrorResponse {
            request_id: 7,
            kind: ERROR_KIND_LAGGED,
            message: Vec::new(),
        }))
        .await;
    }
}
