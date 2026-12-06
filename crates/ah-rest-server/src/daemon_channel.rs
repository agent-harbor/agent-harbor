// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reverse streams of the local daemons connected to this server
//! (`specs/Auto-Daemonization.md` § Daemon as local proxy, item 6;
//! `specs/REST-Service/API.md` `GET /api/v1/daemon-channel` and
//! `POST /api/v1/daemon-channel/{requestId}`; AD-AREQ1).
//!
//! A machine's local daemon registers the sessions that run on it with this
//! server (`PUT /api/v1/sessions/{id}/direct`) and holds one Server-Sent Events
//! stream open on its outbound connection: `GET /api/v1/daemon-channel`, named
//! by its device id. That stream is the only way this server can reach such a
//! session — the machine holds no inbound port — so attaching to a direct
//! session, diffing it, reading its logs and reading its files (the list, one
//! file's metadata, raw content or diff) travel down it as
//! [`DaemonChannelRequest`]s, and the daemon answers each on
//! `POST /api/v1/daemon-channel/{requestId}`:
//!
//! * a **diff**, **logs** or **file** request with one JSON body
//!   ([`DaemonDiffAnswer`]; raw content base64-encoded in a
//!   [`ah_rest_api_contract::DaemonFileContent`]);
//! * an **attach** with a streamed body: one length-prefixed JSON
//!   `AttachOk`/`AttachErr` (the enrollment channel's answers), then the
//!   session's follower-protocol frames, for as long as the attachment lasts.
//!   The attached client's input goes down the reverse stream as
//!   [`DaemonChannelRequest::AttachInput`].
//!
//! One stream per `(organization, device)` is live; a newer one replaces the
//! older. A request whose daemon has no live stream fails at once as
//! [`ChannelError::OriginUnreachable`], which the handlers answer `503
//! origin_unreachable`: nothing waits for a daemon to come back.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_connectivity::control_messages::{
    AttachErr, AttachOk, AttachSessionTerminal, ControlMessage,
};
use ah_core::dashboard_wire::ViewerIntent;
use ah_rest_api_contract::{
    DaemonDiffAnswer, ListSessionFilesQuery, ListSessionFsSnapshotsQuery, LogQuery,
    ManagerDecisionDelivery, SessionFileDiffQuery, SessionFileQuery, SessionPromptRequest,
};
use axum::body::Bytes;
use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

/// How long the server waits for a daemon to answer a request.
pub const DAEMON_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the server waits for a daemon to answer a panel read: the diff,
/// participants, file list, file metadata, per-file diff and snapshot list the
/// task page shows beside its activity. The page does not hold anything for
/// them (specs/WebUI-Task-Page-Load-Budget.md, PLB-AREQ7), so a machine that
/// does not answer within this window is reported at once as
/// `origin_no_answer` and the panel says to retry. A healthy daemon answers in
/// milliseconds; a slow first capture is the case this bounds.
pub const DAEMON_PANEL_ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the server waits for a daemon to answer a relayed claim or
/// release (`claimItem`, `releaseClaim`). The origin answers one from memory
/// in milliseconds; this is shorter than the 5 s a scheduler gives a claim
/// on another server (`crate::inbox::FLEET_INBOX_TIMEOUT`), so a scheduler
/// whose claim the hub relays is answered `503 origin_no_answer` rather
/// than running out of its own time first.
pub const DAEMON_CLAIM_ANSWER_TIMEOUT: Duration = Duration::from_secs(4);

/// The answer timeout for one request. Panel reads get the short
/// [`DAEMON_PANEL_ANSWER_TIMEOUT`]; logs and file content, whose bodies can be
/// large, keep the full [`DAEMON_ANSWER_TIMEOUT`].
pub(crate) fn answer_timeout(request: &DaemonChannelRequest) -> Duration {
    match request {
        DaemonChannelRequest::Diff { .. }
        | DaemonChannelRequest::Participants { .. }
        | DaemonChannelRequest::FsSnapshots { .. }
        | DaemonChannelRequest::Files { .. }
        | DaemonChannelRequest::FileMetadata { .. }
        | DaemonChannelRequest::FileDiff { .. } => DAEMON_PANEL_ANSWER_TIMEOUT,
        DaemonChannelRequest::ClaimItem { .. } | DaemonChannelRequest::ReleaseClaim { .. } => {
            DAEMON_CLAIM_ANSWER_TIMEOUT
        }
        _ => DAEMON_ANSWER_TIMEOUT,
    }
}

/// The largest attach answer (the JSON `AttachOk`/`AttachErr`) accepted.
const MAX_ATTACH_ANSWER_BYTES: usize = 64 * 1024;

/// One request sent down a daemon's reverse stream, as the JSON data of an
/// SSE event named [`ah_rest_api_contract::DAEMON_CHANNEL_REQUEST_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum DaemonChannelRequest {
    /// Attach to a session's live terminal.
    Attach {
        id: String,
        session_id: String,
        attach: AttachSessionTerminal,
    },
    /// Follower-protocol bytes (base64) from the client attached as `id`.
    AttachInput { id: String, data: String },
    /// The client attached as `id` went away.
    AttachClose { id: String },
    /// The session's diff.
    Diff { id: String, session_id: String },
    /// The session's logs, as its origin's own
    /// `GET /api/v1/sessions/{id}/logs` answers them for `query`.
    Logs {
        id: String,
        session_id: String,
        query: LogQuery,
    },
    /// The session's roster and live attachments, as its origin's own
    /// `GET /api/v1/sessions/{id}/participants` answers them: the origin
    /// serves every attachment, the relayed ones included.
    Participants { id: String, session_id: String },
    /// The session's filesystem snapshots, as its origin's own
    /// `GET /api/v1/sessions/{id}/fs-snapshots` answers them for `query`.
    FsSnapshots {
        id: String,
        session_id: String,
        query: ListSessionFsSnapshotsQuery,
    },
    /// The session's changed files, as its origin's own
    /// `GET /api/v1/sessions/{id}/files` answers them for `query`.
    Files {
        id: String,
        session_id: String,
        query: ListSessionFilesQuery,
    },
    /// One changed file's metadata (`GET /api/v1/sessions/{id}/files/{path}`).
    FileMetadata {
        id: String,
        session_id: String,
        path: String,
        query: SessionFileQuery,
    },
    /// One file's raw content
    /// (`GET /api/v1/sessions/{id}/files/content/{path}`), answered as a
    /// base64 [`ah_rest_api_contract::DaemonFileContent`].
    FileContent {
        id: String,
        session_id: String,
        path: String,
        query: SessionFileQuery,
    },
    /// One file's diff (`GET /api/v1/sessions/{id}/diff/{path}`).
    FileDiff {
        id: String,
        session_id: String,
        path: String,
        query: SessionFileDiffQuery,
    },
    /// This server deleted the session; the origin deletes its own copy and
    /// answers `{"status": 204}` once it holds none (operator decision,
    /// 2026-11-12, `specs/Session-Activity-States.md` § How an execution
    /// ends, decision 6). Any other answer, or none, leaves the deletion
    /// unacknowledged, and the server sends it again on the origin's next
    /// stream ([`crate::session_deletion::tell_the_origin`]).
    SessionDeleted { id: String, session_id: String },
    /// A message for the session, delivered by its origin as its own
    /// `POST /api/v1/sessions/{id}/prompt` delivers `request` for a local
    /// caller without a credential (specs/REST-Service/API.md § Send Prompt to
    /// Existing Session, "A direct session"). The server always sets
    /// `request.operation_id`, so a retry after no answer names the same
    /// operation and the origin's journal delivers it at most once. It gets
    /// the full [`DAEMON_ANSWER_TIMEOUT`]: a delivery may resume a dormant
    /// session.
    Prompt {
        id: String,
        session_id: String,
        request: SessionPromptRequest,
    },
    /// A Manager decision for the session, answered by its origin as its own
    /// `POST /api/v1/sessions/{id}/manager-decision` answers `request` for a
    /// local caller without a credential (specs/REST-Service/API.md
    /// § Deliver a Manager decision, "A direct session"): the origin makes
    /// the claim, wait and consent checks itself and never relays it
    /// further. The server always sets `request.operation_id`, so a retry
    /// after no answer is delivered at most once. It gets the full
    /// [`DAEMON_ANSWER_TIMEOUT`], as a prompt does.
    ManagerDecision {
        id: String,
        session_id: String,
        request: ManagerDecisionDelivery,
    },
    /// A decided intent for the session, which the origin's daemon delivers to
    /// the live viewers of the session through its viewer registry (the `any`
    /// path, `specs/Intents.md` § Where the layer runs). The origin answers
    /// `{"outcome": "delivered"}` or `{"outcome": "no-viewer"}`.
    ViewerIntent {
        id: String,
        session_id: String,
        intent: ViewerIntent,
    },
    /// Claim, or renew, the item `item_id` of the session for `claimant`,
    /// answered by its origin as its own `POST
    /// /api/v1/inbox/items/{itemId}/claim` answers it for a local caller
    /// without a credential (specs/REST-Service/API.md § Claim an inbox
    /// item, the relay to a direct session's origin): the claim is the
    /// origin's ordinary lease, and the origin never relays it further. It
    /// gets the short [`DAEMON_CLAIM_ANSWER_TIMEOUT`].
    ClaimItem {
        id: String,
        session_id: String,
        item_id: String,
        claimant: String,
    },
    /// Release `claimant`'s claim on the item `item_id` of the session,
    /// answered by its origin as its own `DELETE
    /// /api/v1/inbox/items/{itemId}/claim?claimant=` answers it (`204`,
    /// another claimant's claim left alone).
    ReleaseClaim {
        id: String,
        session_id: String,
        item_id: String,
        claimant: String,
    },
}

impl DaemonChannelRequest {
    /// Re-issue the request under `new_id`: a replica serving a peer's
    /// forwarded request awaits the daemon's answer under an id of its own
    /// (FHA-M9 G2).
    pub fn set_id(&mut self, new_id: String) {
        match self {
            Self::Attach { id, .. }
            | Self::AttachInput { id, .. }
            | Self::AttachClose { id }
            | Self::Diff { id, .. }
            | Self::Logs { id, .. }
            | Self::Participants { id, .. }
            | Self::FsSnapshots { id, .. }
            | Self::Files { id, .. }
            | Self::FileMetadata { id, .. }
            | Self::FileContent { id, .. }
            | Self::FileDiff { id, .. }
            | Self::SessionDeleted { id, .. }
            | Self::Prompt { id, .. }
            | Self::ManagerDecision { id, .. }
            | Self::ViewerIntent { id, .. }
            | Self::ClaimItem { id, .. }
            | Self::ReleaseClaim { id, .. } => *id = new_id,
        }
    }

    /// The session a request is about; an attachment's input and close name
    /// only their attachment.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Attach { session_id, .. }
            | Self::Diff { session_id, .. }
            | Self::Logs { session_id, .. }
            | Self::Participants { session_id, .. }
            | Self::FsSnapshots { session_id, .. }
            | Self::Files { session_id, .. }
            | Self::FileMetadata { session_id, .. }
            | Self::FileContent { session_id, .. }
            | Self::FileDiff { session_id, .. }
            | Self::SessionDeleted { session_id, .. }
            | Self::Prompt { session_id, .. }
            | Self::ManagerDecision { session_id, .. }
            | Self::ViewerIntent { session_id, .. }
            | Self::ClaimItem { session_id, .. }
            | Self::ReleaseClaim { session_id, .. } => Some(session_id),
            Self::AttachInput { .. } | Self::AttachClose { .. } => None,
        }
    }
}

/// Why a request could not reach its daemon or got no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChannelError {
    /// The session's origin has no live reverse stream.
    #[error("the machine running this session is not connected to this server")]
    OriginUnreachable,
    /// The daemon did not answer in time.
    #[error("the machine running this session did not answer")]
    NoAnswer,
    /// The daemon's answer was not well formed.
    #[error("the machine running this session sent a malformed answer: {0}")]
    Malformed(String),
}

impl ChannelError {
    /// The `reason` of `daemon_channel_request_failed`
    /// (specs/Fleet-Observability.md § 3.3).
    fn log_reason(&self) -> &'static str {
        match self {
            Self::OriginUnreachable => "origin_unreachable",
            Self::NoAnswer => "no_answer",
            Self::Malformed(_) => "malformed_answer",
        }
    }
}

/// Log a relayed request the hub answers `503` (`daemon_channel_request_failed`,
/// specs/Fleet-Observability.md § 3.3). The error's own text is not logged:
/// a malformed answer quotes the daemon's bytes, and the reason names the case.
fn log_request_failed(device_id: &str, session_id: &str, error: &ChannelError) {
    warn!(
        component = "daemon-channel",
        event = "daemon_channel_request_failed",
        origin_device_id = %device_id,
        session_id = %session_id,
        reason = error.log_reason(),
        "a request relayed to a local daemon failed; answering 503"
    );
}

/// `(organization, device id)`.
type OriginKey = (String, String);

/// The body of a daemon's attach answer, as the POST handler hands it over.
pub type AttachBody = std::pin::Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

/// A daemon's attach answer in flight: its body, and the signal that ends the
/// POST that carries it once the relay is done with it.
pub struct AttachDelivery {
    pub body: AttachBody,
    pub done: oneshot::Sender<()>,
}

enum Pending {
    /// A diff, logs or file request: one JSON answer.
    Json {
        origin: OriginKey,
        reply: oneshot::Sender<DaemonDiffAnswer>,
    },
    Attach {
        origin: OriginKey,
        reply: oneshot::Sender<AttachDelivery>,
    },
    /// An attachment in progress: its answer was delivered and its input
    /// flows down the stream; kept so the POST stays matched to its origin.
    Attached { origin: OriginKey },
}

impl Pending {
    fn origin(&self) -> &OriginKey {
        match self {
            Pending::Json { origin, .. }
            | Pending::Attach { origin, .. }
            | Pending::Attached { origin } => origin,
        }
    }
}

struct Slot {
    generation: u64,
    tx: mpsc::Sender<DaemonChannelRequest>,
}

/// The most requests a reverse stream queues for its daemon (HHP-M4 D1).
/// A daemon that stops reading its stream fills it; the hub then drops that
/// stream (its SSE body ends and the daemon reconnects) instead of buffering
/// without bound, and the request is answered as unreachable.
pub const DAEMON_CHANNEL_QUEUE: usize = 256;

#[derive(Default)]
struct Inner {
    streams: HashMap<OriginKey, Slot>,
    pending: HashMap<String, Pending>,
}

/// This hub process's id, sent first on every reverse stream
/// ([`ah_rest_api_contract::DaemonChannelHello`]). Random, made once per
/// process: a daemon only compares the ids its own streams see, so it need not
/// outlive a restart, and it reveals nothing about the host.
pub fn hub_instance_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

/// What a hub replica does for a daemon whose reverse stream is not here
/// (`specs/Durable-Execution-State-and-HA.md` § 4, "Requests for a connection
/// another hub replica holds"; FHA-M9 G2). Installed only on a replica of
/// several ([`DaemonChannels::install_peers`]); a single node has none and
/// answers such a request unreachable, as it always did.
#[async_trait::async_trait]
pub trait PeerChannels: Send + Sync {
    /// This replica's node id, which every request id it issues names.
    fn node_id(&self) -> &str;
    /// Ask the replica holding `device_id`'s stream to serve `request` and
    /// return the daemon's answer.
    async fn forward_json(
        &self,
        org_id: &str,
        device_id: &str,
        request: DaemonChannelRequest,
    ) -> Result<DaemonDiffAnswer, ChannelError>;
    /// Hand a daemon's answer to `node`, the replica awaiting `request_id`.
    /// `Ok(false)`: that replica awaits no such request from this device.
    async fn forward_answer(
        &self,
        node: &str,
        org_id: &str,
        device_id: &str,
        request_id: &str,
        answer: DaemonDiffAnswer,
    ) -> Result<bool, ChannelError>;
    /// Attach to `session_id` through the replica holding `device_id`'s
    /// stream.
    async fn forward_attach(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        attach: AttachSessionTerminal,
    ) -> Result<DirectAttachment, AttachRefusal>;
    /// Hand a daemon's streamed attach answer to `node`, the replica awaiting
    /// `request_id`, for as long as the attachment lasts. `Ok(false)`: that
    /// replica awaits no such attachment from this device.
    async fn forward_attach_answer(
        &self,
        node: &str,
        org_id: &str,
        device_id: &str,
        request_id: &str,
        body: AttachBody,
    ) -> Result<bool, ChannelError>;
    /// A stream opened here: record this replica as holding it.
    fn stream_opened(&self, org_id: &str, device_id: &str, generation: u64);
    /// A stream that was still the newest of its daemon here ended.
    fn stream_closed(&self, org_id: &str, device_id: &str, generation: u64);
}

/// The registry of live reverse streams and of the requests awaiting answers.
#[derive(Default)]
pub struct DaemonChannels {
    inner: Mutex<Inner>,
    next_generation: AtomicU64,
    /// Set on a hub replica of several (FHA-M9 G2).
    peers: std::sync::OnceLock<std::sync::Arc<dyn PeerChannels>>,
    /// The input of each attachment a peer opened through this replica's
    /// stream, by the daemon's attach id, with the device it belongs to.
    forwarded_inputs: Mutex<HashMap<String, (OriginKey, AttachInput)>>,
}

/// The separator between a request id's random part and the hex of the node
/// that issued it: `<32 hex>.<hex node id>`. The random part is what makes it
/// unguessable; the node part only routes an answer, and grants nothing.
const REQUEST_NODE_SEPARATOR: char = '.';

/// The node a request id names, if it names one (an id from a replica of
/// several does; a single node's does not).
pub fn request_node(request_id: &str) -> Option<String> {
    let (_, node_hex) = request_id.split_once(REQUEST_NODE_SEPARATOR)?;
    let bytes = hex::decode(node_hex).ok()?;
    String::from_utf8(bytes).ok().filter(|node| !node.is_empty())
}

impl std::fmt::Debug for DaemonChannels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonChannels").finish_non_exhaustive()
    }
}

/// The live half of a reverse stream: the requests to send, and the guard
/// that removes the stream from the registry when the SSE response is dropped.
pub struct OpenedChannel {
    pub requests: mpsc::Receiver<DaemonChannelRequest>,
    pub guard: ChannelGuard,
}

/// Removes its stream from the registry on drop, unless a newer stream of the
/// same origin replaced it.
pub struct ChannelGuard {
    channels: std::sync::Weak<DaemonChannels>,
    origin: OriginKey,
    generation: u64,
}

impl ChannelGuard {
    /// Which of its origin's streams this is: a newer stream of the same
    /// origin has a larger one, so a log can tell a replaced stream from a
    /// daemon that went away.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl Drop for ChannelGuard {
    fn drop(&mut self) {
        if let Some(channels) = self.channels.upgrade() {
            let mut inner = channels.lock();
            if inner
                .streams
                .get(&self.origin)
                .is_some_and(|slot| slot.generation == self.generation)
            {
                inner.streams.remove(&self.origin);
                drop(inner);
                if let Some(peers) = channels.peers.get() {
                    peers.stream_closed(&self.origin.0, &self.origin.1, self.generation);
                }
            }
        }
    }
}

/// A direct attachment, answered `AttachOk`, ready to relay.
pub struct DirectAttachment {
    pub ok: AttachOk,
    /// Session bytes that arrived with the answer: the front of the stream.
    pub leading: Vec<u8>,
    pub body: AttachBody,
    /// Ends the daemon's POST when dropped or sent.
    pub done: oneshot::Sender<()>,
    pub input: AttachInput,
}

/// Sends the attached client's input down the reverse stream; tells the
/// daemon the client is gone when dropped.
pub struct AttachInput {
    route: InputRoute,
}

/// Where an attachment's input goes.
enum InputRoute {
    /// Down this replica's own reverse stream of the daemon.
    Local {
        channels: std::sync::Weak<DaemonChannels>,
        origin: OriginKey,
        id: String,
    },
    /// To the replica holding the daemon's stream (FHA-M9 G2), in order, by
    /// the task that forwards them; the attachment there ends when this
    /// replica drops the attachment's body.
    Forwarded { tx: mpsc::UnboundedSender<Vec<u8>> },
}

impl AttachInput {
    /// An attachment's input forwarded to the replica holding the stream.
    pub(crate) fn forwarded(tx: mpsc::UnboundedSender<Vec<u8>>) -> Self {
        Self {
            route: InputRoute::Forwarded { tx },
        }
    }

    /// The request id the daemon knows this attachment by, for one held on
    /// this replica's own stream.
    pub fn attach_id(&self) -> Option<&str> {
        match &self.route {
            InputRoute::Local { id, .. } => Some(id),
            InputRoute::Forwarded { .. } => None,
        }
    }

    /// Forward follower-protocol bytes to the daemon. `false` when the reverse
    /// stream is gone.
    pub fn send(&self, bytes: &[u8]) -> bool {
        use base64::Engine as _;
        match &self.route {
            InputRoute::Local {
                channels,
                origin,
                id,
            } => {
                let Some(channels) = channels.upgrade() else {
                    return false;
                };
                channels.send_to(
                    origin,
                    DaemonChannelRequest::AttachInput {
                        id: id.clone(),
                        data: base64::engine::general_purpose::STANDARD.encode(bytes),
                    },
                )
            }
            InputRoute::Forwarded { tx } => tx.send(bytes.to_vec()).is_ok(),
        }
    }
}

impl Drop for AttachInput {
    fn drop(&mut self) {
        if let InputRoute::Local {
            channels,
            origin,
            id,
        } = &self.route
        {
            if let Some(channels) = channels.upgrade() {
                channels.lock().pending.remove(id);
                channels.send_to(origin, DaemonChannelRequest::AttachClose { id: id.clone() });
            }
        }
    }
}

/// Keeps a peer's forwarded attachment's input reachable while the
/// attachment's stream lasts; dropping it ends the attachment (the input's
/// own drop tells the daemon).
pub struct ForwardedInputGuard {
    channels: std::sync::Weak<DaemonChannels>,
    id: String,
}

impl Drop for ForwardedInputGuard {
    fn drop(&mut self) {
        if let Some(channels) = self.channels.upgrade() {
            let removed = channels
                .forwarded_inputs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.id);
            drop(removed);
        }
    }
}

/// Why an attach was refused.
pub enum AttachRefusal {
    Channel(ChannelError),
    /// The daemon answered `AttachErr`.
    Refused(AttachErr),
}

impl DaemonChannels {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn send_to(&self, origin: &OriginKey, request: DaemonChannelRequest) -> bool {
        let mut inner = self.lock();
        let Some(slot) = inner.streams.get(origin) else {
            return false;
        };
        match slot.tx.try_send(request) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Closed(_)) => false,
            Err(mpsc::error::TrySendError::Full(_)) => {
                // The daemon is not reading its stream: drop it, which ends
                // its SSE body; the daemon reconnects and is sent afresh.
                let generation = slot.generation;
                inner.streams.remove(origin);
                warn!(
                    component = "daemon-channel",
                    event = "daemon_channel_full",
                    origin_device_id = %origin.1,
                    generation,
                    queue = DAEMON_CHANNEL_QUEUE,
                    "a daemon's reverse stream stopped reading; dropped it"
                );
                false
            }
        }
    }

    /// The generation of `device_id`'s live reverse stream, if it has one: a
    /// newer stream of the same origin has a larger one.
    pub fn generation_of(&self, org_id: &str, device_id: &str) -> Option<u64> {
        self.lock()
            .streams
            .get(&(org_id.to_string(), device_id.to_string()))
            .map(|slot| slot.generation)
    }

    /// Make this registry one replica's of several: requests for a daemon whose
    /// stream is elsewhere are forwarded, and streams opened here are recorded
    /// (FHA-M9 G2). Installed once, at start; a second call is ignored.
    pub fn install_peers(&self, peers: std::sync::Arc<dyn PeerChannels>) {
        let _ = self.peers.set(peers);
    }

    /// Every stream this replica holds: `(org_id, device_id, generation)`,
    /// for renewing their presence rows.
    pub fn live_streams(&self) -> Vec<(String, String, u64)> {
        self.lock()
            .streams
            .iter()
            .map(|((org, device), slot)| (org.clone(), device.clone(), slot.generation))
            .collect()
    }

    /// Whether `device_id` of `org_id` has a live reverse stream.
    pub fn is_connected(&self, org_id: &str, device_id: &str) -> bool {
        self.lock().streams.contains_key(&(org_id.to_string(), device_id.to_string()))
    }

    /// Open the reverse stream of `device_id`, replacing an older one.
    pub fn open(self: &std::sync::Arc<Self>, org_id: &str, device_id: &str) -> OpenedChannel {
        let (tx, requests) = mpsc::channel(DAEMON_CHANNEL_QUEUE);
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let origin = (org_id.to_string(), device_id.to_string());
        // The replaced stream's sender drops here, which ends its SSE body.
        let replaced = self.lock().streams.insert(origin.clone(), Slot { generation, tx });
        if let Some(older) = replaced {
            info!(
                component = "daemon-channel",
                event = "daemon_channel_replaced",
                origin_device_id = %device_id,
                generation,
                replaced_generation = older.generation,
                "a newer reverse stream of this daemon replaced the older one"
            );
        }
        if let Some(peers) = self.peers.get() {
            peers.stream_opened(org_id, device_id, generation);
        }
        OpenedChannel {
            requests,
            guard: ChannelGuard {
                channels: std::sync::Arc::downgrade(self),
                origin,
                generation,
            },
        }
    }

    /// A fresh, unguessable request id. On a replica of several it also names
    /// this replica, so an answer posted to a peer is forwarded here
    /// ([`request_node`]).
    fn new_request_id(&self) -> String {
        let random = uuid::Uuid::new_v4().simple().to_string();
        match self.peers.get() {
            Some(peers) => format!(
                "{random}{REQUEST_NODE_SEPARATOR}{}",
                hex::encode(peers.node_id())
            ),
            None => random,
        }
    }

    /// The replica a daemon's answer to `request_id` must go to, when it is
    /// another one than this.
    pub fn answer_belongs_to_peer(&self, request_id: &str) -> Option<String> {
        let peers = self.peers.get()?;
        request_node(request_id).filter(|node| node != peers.node_id())
    }

    /// Forward a daemon's answer to the replica awaiting it ([`PeerChannels`]).
    pub async fn forward_answer(
        &self,
        node: &str,
        org_id: &str,
        device_id: &str,
        request_id: &str,
        answer: DaemonDiffAnswer,
    ) -> Result<bool, ChannelError> {
        match self.peers.get() {
            Some(peers) => peers.forward_answer(node, org_id, device_id, request_id, answer).await,
            None => Ok(false),
        }
    }

    /// Serve a peer's forwarded request on this replica's own stream only:
    /// the request is re-issued under an id of this replica, and it is never
    /// forwarded again, so two replicas can never bounce a request between
    /// them.
    pub async fn request_json_here(
        &self,
        org_id: &str,
        device_id: &str,
        request: DaemonChannelRequest,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json_inner(
            org_id,
            device_id,
            |id| {
                let mut request = request;
                request.set_id(id);
                request
            },
            false,
        )
        .await
        .map_err(|(error, session_id)| {
            log_request_failed(device_id, &session_id, &error);
            error
        })
    }

    /// Ask `device_id` for the diff of `session_id`.
    pub async fn request_diff(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::Diff {
            id,
            session_id: session_id.to_string(),
        })
        .await
    }

    /// Ask `device_id` for the logs of `session_id`, filtered by `query`.
    pub async fn request_logs(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        query: &LogQuery,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::Logs {
            id,
            session_id: session_id.to_string(),
            query: query.clone(),
        })
        .await
    }

    /// Ask `device_id` for the roster and live attachments of `session_id`.
    pub async fn request_participants(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::Participants {
            id,
            session_id: session_id.to_string(),
        })
        .await
    }

    /// Ask `device_id` to deliver `request` to `session_id`, as its own
    /// `POST /api/v1/sessions/{id}/prompt` would. The caller sets
    /// `request.operation_id`.
    pub async fn request_prompt(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        request: SessionPromptRequest,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::Prompt {
            id,
            session_id: session_id.to_string(),
            request,
        })
        .await
    }

    /// Ask `device_id` to deliver the Manager decision `request` to
    /// `session_id`, as its own `POST /api/v1/sessions/{id}/manager-decision`
    /// would. The caller sets `request.operation_id`.
    pub async fn request_manager_decision(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        request: ManagerDecisionDelivery,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| {
            DaemonChannelRequest::ManagerDecision {
                id,
                session_id: session_id.to_string(),
                request,
            }
        })
        .await
    }

    /// Ask `device_id` to deliver the decided `intent` to the live viewers of
    /// `session_id`, through the viewer registry of that machine's daemon.
    pub async fn request_viewer_intent(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        intent: ViewerIntent,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::ViewerIntent {
            id,
            session_id: session_id.to_string(),
            intent,
        })
        .await
    }

    /// Ask `device_id` to claim, or renew, the item `item_id` of its session
    /// `session_id` for `claimant`, as its own `POST
    /// /api/v1/inbox/items/{itemId}/claim` would.
    pub async fn request_claim_item(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::ClaimItem {
            id,
            session_id: session_id.to_string(),
            item_id: item_id.to_string(),
            claimant: claimant.to_string(),
        })
        .await
    }

    /// Ask `device_id` to release `claimant`'s claim on the item `item_id`
    /// of its session `session_id`, as its own `DELETE
    /// /api/v1/inbox/items/{itemId}/claim` would.
    pub async fn request_release_claim(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::ReleaseClaim {
            id,
            session_id: session_id.to_string(),
            item_id: item_id.to_string(),
            claimant: claimant.to_string(),
        })
        .await
    }

    /// Ask `device_id` for the filesystem snapshots of `session_id`.
    pub async fn request_fs_snapshots(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        query: &ListSessionFsSnapshotsQuery,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::FsSnapshots {
            id,
            session_id: session_id.to_string(),
            query: query.clone(),
        })
        .await
    }

    /// Ask `device_id` for the changed files of `session_id`, filtered and
    /// paged by `query`.
    pub async fn request_files(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        query: &ListSessionFilesQuery,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::Files {
            id,
            session_id: session_id.to_string(),
            query: query.clone(),
        })
        .await
    }

    /// Ask `device_id` for the metadata of `path` in `session_id`.
    pub async fn request_file_metadata(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        path: &str,
        query: &SessionFileQuery,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::FileMetadata {
            id,
            session_id: session_id.to_string(),
            path: path.to_string(),
            query: query.clone(),
        })
        .await
    }

    /// Ask `device_id` for the raw content of `path` in `session_id`.
    pub async fn request_file_content(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        path: &str,
        query: &SessionFileQuery,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::FileContent {
            id,
            session_id: session_id.to_string(),
            path: path.to_string(),
            query: query.clone(),
        })
        .await
    }

    /// Ask `device_id` for the diff of `path` in `session_id`.
    pub async fn request_file_diff(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        path: &str,
        query: &SessionFileDiffQuery,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::FileDiff {
            id,
            session_id: session_id.to_string(),
            path: path.to_string(),
            query: query.clone(),
        })
        .await
    }

    /// Tell `device_id` that this server deleted its session `session_id`,
    /// and wait for its answer: `{"status": 204}` is the acknowledgement
    /// (`specs/REST-Service/API.md`, request kind `sessionDeleted`). Unlike
    /// the relayed reads, a failure is not logged here: nothing answers
    /// `503` for it, and the caller logs what it does about it.
    pub async fn request_session_deleted(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json_unlogged(org_id, device_id, |id| {
            DaemonChannelRequest::SessionDeleted {
                id,
                session_id: session_id.to_string(),
            }
        })
        .await
        .map_err(|(error, _)| error)
    }

    /// Send the request `build` makes for a fresh request id down the stream
    /// of `device_id`, and wait for its one JSON answer. A failure is logged
    /// as `daemon_channel_request_failed`: the handler answers it `503`.
    async fn request_json(
        &self,
        org_id: &str,
        device_id: &str,
        build: impl FnOnce(String) -> DaemonChannelRequest,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json_unlogged(org_id, device_id, build)
            .await
            .map_err(|(error, session_id)| {
                log_request_failed(device_id, &session_id, &error);
                error
            })
    }

    /// [`Self::request_json`] without the log: a failure comes back with the
    /// session the request was about.
    async fn request_json_unlogged(
        &self,
        org_id: &str,
        device_id: &str,
        build: impl FnOnce(String) -> DaemonChannelRequest,
    ) -> Result<DaemonDiffAnswer, (ChannelError, String)> {
        self.request_json_inner(org_id, device_id, build, true).await
    }

    /// [`Self::request_json_unlogged`]; with `may_forward`, a request for a
    /// daemon whose stream is not here goes to the replica that holds it.
    async fn request_json_inner(
        &self,
        org_id: &str,
        device_id: &str,
        build: impl FnOnce(String) -> DaemonChannelRequest,
        may_forward: bool,
    ) -> Result<DaemonDiffAnswer, (ChannelError, String)> {
        let origin = (org_id.to_string(), device_id.to_string());
        let id = self.new_request_id();
        let (reply, answer) = oneshot::channel();
        self.lock().pending.insert(
            id.clone(),
            Pending::Json {
                origin: origin.clone(),
                reply,
            },
        );
        let request = build(id.clone());
        let timeout = answer_timeout(&request);
        let session_id = request.session_id().unwrap_or("not reported").to_string();
        let forwardable = may_forward
            .then(|| self.peers.get().cloned())
            .flatten()
            .map(|peers| (peers, request.clone()));
        let sent = self.send_to(&origin, request);
        if !sent {
            self.lock().pending.remove(&id);
            return match forwardable {
                Some((peers, request)) => peers
                    .forward_json(org_id, device_id, request)
                    .await
                    .map_err(|error| (error, session_id)),
                None => Err((ChannelError::OriginUnreachable, session_id)),
            };
        }
        let outcome = tokio::time::timeout(timeout, answer).await;
        self.lock().pending.remove(&id);
        match outcome {
            Ok(Ok(answer)) => Ok(answer),
            _ => Err((ChannelError::NoAnswer, session_id)),
        }
    }

    /// Attach to `session_id` on `device_id`. A failure to reach the daemon,
    /// or a missing or malformed answer, is logged as
    /// `daemon_channel_request_failed`; the daemon's own refusal is its answer.
    pub async fn open_attach(
        self: &std::sync::Arc<Self>,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        attach: AttachSessionTerminal,
    ) -> Result<DirectAttachment, AttachRefusal> {
        let outcome = self.open_attach_unlogged(org_id, device_id, session_id, attach, true).await;
        if let Err(AttachRefusal::Channel(error)) = &outcome {
            log_request_failed(device_id, session_id, error);
        }
        outcome
    }

    /// Serve a peer's forwarded attach on this replica's own stream only: it
    /// is never forwarded again.
    pub async fn open_attach_here(
        self: &std::sync::Arc<Self>,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        attach: AttachSessionTerminal,
    ) -> Result<DirectAttachment, AttachRefusal> {
        let outcome = self.open_attach_unlogged(org_id, device_id, session_id, attach, false).await;
        if let Err(AttachRefusal::Channel(error)) = &outcome {
            log_request_failed(device_id, session_id, error);
        }
        outcome
    }

    /// Hold a peer's forwarded attachment's input, so the peer's input for it
    /// reaches the daemon ([`Self::send_forwarded_input`]).
    pub fn hold_forwarded_input(
        self: &std::sync::Arc<Self>,
        org_id: &str,
        device_id: &str,
        id: String,
        input: AttachInput,
    ) -> ForwardedInputGuard {
        self.forwarded_inputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                id.clone(),
                ((org_id.to_string(), device_id.to_string()), input),
            );
        ForwardedInputGuard {
            channels: std::sync::Arc::downgrade(self),
            id,
        }
    }

    /// Send a peer's forwarded input to its attachment, only when the
    /// attachment is that `(org_id, device_id)`'s.
    pub fn send_forwarded_input(
        &self,
        org_id: &str,
        device_id: &str,
        id: &str,
        bytes: &[u8],
    ) -> bool {
        let inputs =
            self.forwarded_inputs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match inputs.get(id) {
            Some(((org, device), input)) if org == org_id && device == device_id => {
                input.send(bytes)
            }
            _ => false,
        }
    }

    /// Forward a daemon's streamed attach answer to the replica awaiting it.
    pub async fn forward_attach_answer(
        &self,
        node: &str,
        org_id: &str,
        device_id: &str,
        request_id: &str,
        body: AttachBody,
    ) -> Result<bool, ChannelError> {
        match self.peers.get() {
            Some(peers) => {
                peers.forward_attach_answer(node, org_id, device_id, request_id, body).await
            }
            None => Ok(false),
        }
    }

    async fn open_attach_unlogged(
        self: &std::sync::Arc<Self>,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        attach: AttachSessionTerminal,
        may_forward: bool,
    ) -> Result<DirectAttachment, AttachRefusal> {
        let forwardable = may_forward
            .then(|| self.peers.get().cloned())
            .flatten()
            .map(|peers| (peers, attach.clone()));
        let origin = (org_id.to_string(), device_id.to_string());
        let id = self.new_request_id();
        let (reply, answer) = oneshot::channel();
        self.lock().pending.insert(
            id.clone(),
            Pending::Attach {
                origin: origin.clone(),
                reply,
            },
        );
        // From here the input handle owns the request: dropping it (on any
        // failure below) removes the pending entry and tells the daemon.
        let input = AttachInput {
            route: InputRoute::Local {
                channels: std::sync::Arc::downgrade(self),
                origin: origin.clone(),
                id: id.clone(),
            },
        };
        let sent = self.send_to(
            &origin,
            DaemonChannelRequest::Attach {
                id: id.clone(),
                session_id: session_id.to_string(),
                attach,
            },
        );
        if !sent {
            // FHA-M9 (G2): the stream is on another replica; attach there.
            if let Some((peers, attach)) = forwardable {
                drop(input);
                return peers.forward_attach(org_id, device_id, session_id, attach).await;
            }
            return Err(AttachRefusal::Channel(ChannelError::OriginUnreachable));
        }
        let delivery = match tokio::time::timeout(DAEMON_ANSWER_TIMEOUT, answer).await {
            Ok(Ok(delivery)) => delivery,
            _ => return Err(AttachRefusal::Channel(ChannelError::NoAnswer)),
        };
        let AttachDelivery { mut body, done } = delivery;
        let (message, leading) = read_attach_answer(&mut body)
            .await
            .map_err(|err| AttachRefusal::Channel(ChannelError::Malformed(err)))?;
        match message {
            ControlMessage::AttachOk(ok) => Ok(DirectAttachment {
                ok,
                leading,
                body,
                done,
                input,
            }),
            ControlMessage::AttachErr(err) => Err(AttachRefusal::Refused(err)),
            _ => Err(AttachRefusal::Channel(ChannelError::Malformed(
                "the answer is neither AttachOk nor AttachErr".to_string(),
            ))),
        }
    }

    /// Deliver a daemon's diff, logs or file answer to request `id`. `false`
    /// when no request of that origin awaits it.
    pub fn answer_json(
        &self,
        org_id: &str,
        device_id: &str,
        id: &str,
        answer: DaemonDiffAnswer,
    ) -> bool {
        let origin = (org_id.to_string(), device_id.to_string());
        let mut inner = self.lock();
        if !inner.pending.get(id).is_some_and(|pending| {
            pending.origin() == &origin && matches!(pending, Pending::Json { .. })
        }) {
            return false;
        }
        match inner.pending.remove(id) {
            Some(Pending::Json { reply, .. }) => reply.send(answer).is_ok(),
            _ => false,
        }
    }

    /// Deliver a daemon's attach answer to request `id`. Returns the delivery
    /// back when no request of that origin awaits it.
    pub fn answer_attach(
        &self,
        org_id: &str,
        device_id: &str,
        id: &str,
        delivery: AttachDelivery,
    ) -> Result<(), AttachDelivery> {
        let origin = (org_id.to_string(), device_id.to_string());
        let mut inner = self.lock();
        if !inner.pending.get(id).is_some_and(|pending| {
            pending.origin() == &origin && matches!(pending, Pending::Attach { .. })
        }) {
            return Err(delivery);
        }
        match inner.pending.insert(id.to_string(), Pending::Attached { origin }) {
            Some(Pending::Attach { reply, .. }) => reply.send(delivery),
            _ => Err(delivery),
        }
    }
}

/// Read the length-prefixed JSON answer off the front of an attach body;
/// returns it and whatever session bytes followed it in the same chunks.
pub(crate) async fn read_attach_answer(
    body: &mut AttachBody,
) -> Result<(ControlMessage, Vec<u8>), String> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        if buf.len() >= 4 {
            let len = u32::from_le_bytes(buf[0..4].try_into().expect("four bytes")) as usize;
            if len > MAX_ATTACH_ANSWER_BYTES {
                return Err(format!("an answer of {len} bytes"));
            }
            if buf.len() >= 4 + len {
                let message: ControlMessage = serde_json::from_slice(&buf[4..4 + len])
                    .map_err(|err| format!("decode the answer: {err}"))?;
                return Ok((message, buf.split_off(4 + len)));
            }
        }
        match tokio::time::timeout(DAEMON_ANSWER_TIMEOUT, body.next()).await {
            Ok(Some(Ok(chunk))) => buf.extend_from_slice(&chunk),
            Ok(Some(Err(err))) => return Err(err),
            Ok(None) => return Err("the stream ended before the answer".to_string()),
            Err(_) => return Err("no answer in time".to_string()),
        }
    }
}

/// Frame an attach answer the way [`read_attach_answer`] reads it.
pub fn frame_attach_answer(message: &ControlMessage) -> Vec<u8> {
    let json = serde_json::to_vec(message).unwrap_or_default();
    let mut framed = Vec::with_capacity(4 + json.len());
    framed.extend_from_slice(&(json.len() as u32).to_le_bytes());
    framed.extend_from_slice(&json);
    framed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn attach_request() -> AttachSessionTerminal {
        AttachSessionTerminal {
            session_id: "s-1".into(),
            execution_id: None,
            mode: "rw".into(),
            backlog: None,
            cols: 80,
            rows: 24,
            connection_epoch: None,
        }
    }

    /// HHP-M4 D1: a daemon that does not read its reverse stream fills a
    /// bounded queue; the next request is refused and the stream dropped,
    /// instead of the hub buffering without bound.
    #[tokio::test]
    async fn a_daemon_that_stops_reading_is_dropped_at_the_queue_bound() {
        let channels = Arc::new(DaemonChannels::default());
        let opened = channels.open("org", "dev");
        let origin = ("org".to_string(), "dev".to_string());
        let request = |n: usize| DaemonChannelRequest::Diff {
            id: format!("r{n}"),
            session_id: "s".into(),
        };
        for n in 0..DAEMON_CHANNEL_QUEUE {
            assert!(
                channels.send_to(&origin, request(n)),
                "request {n} is queued"
            );
        }
        assert!(
            !channels.send_to(&origin, request(DAEMON_CHANNEL_QUEUE)),
            "the full queue refuses"
        );
        assert!(
            !channels.is_connected("org", "dev"),
            "the stalled stream is dropped"
        );
        drop(opened);
    }

    /// HHP-M4 2c (D1): a daemon that reads, but slower than requests
    /// arrive, cannot grow its queue past the bound: it is dropped there.
    #[tokio::test]
    async fn a_slow_daemon_cannot_grow_its_queue_beyond_the_bound() {
        let channels = Arc::new(DaemonChannels::default());
        let mut opened = channels.open("org", "dev");
        let origin = ("org".to_string(), "dev".to_string());
        let request = |n: usize| DaemonChannelRequest::Diff {
            id: format!("r{n}"),
            session_id: "s".into(),
        };
        let mut sent = 0;
        while channels.send_to(&origin, request(sent)) {
            sent += 1;
            assert!(opened.requests.len() <= DAEMON_CHANNEL_QUEUE);
            // One read for every two requests.
            if sent % 2 == 0 {
                assert!(opened.requests.recv().await.is_some());
            }
            assert!(sent < 4 * DAEMON_CHANNEL_QUEUE, "the queue never fills");
        }
        assert_eq!(opened.requests.len(), DAEMON_CHANNEL_QUEUE);
        assert!(
            !channels.is_connected("org", "dev"),
            "the slow stream is dropped"
        );
    }

    #[test]
    fn requests_round_trip_with_the_spec_field_names() {
        let request = DaemonChannelRequest::Diff {
            id: "r".into(),
            session_id: "s".into(),
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"kind": "diff", "id": "r", "sessionId": "s"})
        );
        let input = DaemonChannelRequest::AttachInput {
            id: "r".into(),
            data: "AA==".into(),
        };
        assert_eq!(serde_json::to_value(&input).unwrap()["kind"], "attachInput");
        let logs = DaemonChannelRequest::Logs {
            id: "r".into(),
            session_id: "s".into(),
            query: LogQuery {
                tail: Some(5),
                level: None,
                since: None,
            },
        };
        assert_eq!(
            serde_json::to_value(&logs).unwrap(),
            serde_json::json!({"kind": "logs", "id": "r", "sessionId": "s", "query": {"tail": 5}})
        );
        let files = DaemonChannelRequest::Files {
            id: "r".into(),
            session_id: "s".into(),
            query: ListSessionFilesQuery {
                status: Some("modified".into()),
                path: Some("src/*".into()),
                snapshot_id: None,
                page: Some(2),
                per_page: Some(10),
            },
        };
        assert_eq!(
            serde_json::to_value(&files).unwrap(),
            serde_json::json!({"kind": "files", "id": "r", "sessionId": "s", "query":
                {"status": "modified", "path": "src/*", "page": 2, "perPage": 10}})
        );
        let content = DaemonChannelRequest::FileContent {
            id: "r".into(),
            session_id: "s".into(),
            path: "a/b.txt".into(),
            query: SessionFileQuery {
                snapshot_id: Some("snap".into()),
            },
        };
        assert_eq!(
            serde_json::to_value(&content).unwrap(),
            serde_json::json!({"kind": "fileContent", "id": "r", "sessionId": "s",
                "path": "a/b.txt", "query": {"snapshotId": "snap"}})
        );
        let file_diff = DaemonChannelRequest::FileDiff {
            id: "r".into(),
            session_id: "s".into(),
            path: "a/b.txt".into(),
            query: SessionFileDiffQuery {
                snapshot_id: None,
                context: Some(5),
            },
        };
        assert_eq!(
            serde_json::to_value(&file_diff).unwrap()["kind"],
            "fileDiff"
        );
        let metadata = DaemonChannelRequest::FileMetadata {
            id: "r".into(),
            session_id: "s".into(),
            path: "a/b.txt".into(),
            query: SessionFileQuery::default(),
        };
        assert_eq!(
            serde_json::to_value(&metadata).unwrap(),
            serde_json::json!({"kind": "fileMetadata", "id": "r", "sessionId": "s",
                "path": "a/b.txt", "query": {}})
        );
        for request in [files, content, file_diff, metadata] {
            let json = serde_json::to_value(&request).unwrap();
            assert_eq!(
                serde_json::from_value::<DaemonChannelRequest>(json).unwrap(),
                request
            );
        }
        let back: DaemonChannelRequest = serde_json::from_value(json).unwrap();
        assert_eq!(back, request);
    }

    /// FM25 S3: the `managerDecision` request kind carries the delivery body
    /// of `POST /api/v1/sessions/{id}/manager-decision` unchanged, under the
    /// spec's field names (specs/REST-Service/API.md, daemon-channel kind
    /// `managerDecision`).
    #[test]
    fn a_manager_decision_request_round_trips_with_the_spec_field_names() {
        let request = DaemonChannelRequest::ManagerDecision {
            id: "r".into(),
            session_id: "s".into(),
            request: ah_rest_api_contract::ManagerDecisionDelivery {
                item_id: "s@1793826000000".into(),
                request_id: Some("toolu_1".into()),
                kind: ah_rest_api_contract::InboxItemKind::BlockedQuestion,
                action: ah_rest_api_contract::ManagerDecisionAction {
                    action: ah_rest_api_contract::ManagerDecisionActionKind::AnswerBlockingQuestion,
                    message: None,
                    feedback_question: None,
                    answer: Some("JWT (Recommended)".into()),
                    decision: None,
                    rationale: None,
                },
                claimant: "evaluation-scheduler:abc".into(),
                operation_id: Some("sdo-1".into()),
            },
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"kind": "managerDecision", "id": "r", "sessionId": "s",
                "request": {"itemId": "s@1793826000000", "requestId": "toolu_1",
                    "kind": "blocked_question",
                    "action": {"action": "answer_blocking_question", "answer": "JWT (Recommended)"},
                    "claimant": "evaluation-scheduler:abc", "operationId": "sdo-1"}})
        );
        assert_eq!(request.session_id(), Some("s"));
        assert_eq!(
            serde_json::from_value::<DaemonChannelRequest>(json).unwrap(),
            request
        );
    }

    /// FM25 S3b: the `claimItem` and `releaseClaim` request kinds carry the
    /// session, the item and the relayed claimant under the spec's field
    /// names (specs/REST-Service/API.md, daemon-channel kinds `claimItem`
    /// and `releaseClaim`), and get the short claim answer timeout.
    #[test]
    fn the_claim_requests_round_trip_with_the_spec_field_names() {
        for (request, kind) in [
            (
                DaemonChannelRequest::ClaimItem {
                    id: "r".into(),
                    session_id: "s".into(),
                    item_id: "s@1793826000000".into(),
                    claimant: "evaluation-scheduler:abc".into(),
                },
                "claimItem",
            ),
            (
                DaemonChannelRequest::ReleaseClaim {
                    id: "r".into(),
                    session_id: "s".into(),
                    item_id: "s@1793826000000".into(),
                    claimant: "evaluation-scheduler:abc".into(),
                },
                "releaseClaim",
            ),
        ] {
            let json = serde_json::to_value(&request).unwrap();
            assert_eq!(
                json,
                serde_json::json!({"kind": kind, "id": "r", "sessionId": "s",
                    "itemId": "s@1793826000000", "claimant": "evaluation-scheduler:abc"})
            );
            assert_eq!(request.session_id(), Some("s"));
            assert_eq!(answer_timeout(&request), DAEMON_CLAIM_ANSWER_TIMEOUT);
            assert_eq!(
                serde_json::from_value::<DaemonChannelRequest>(json).unwrap(),
                request
            );
        }
    }

    #[tokio::test]
    async fn file_requests_carry_their_path_and_query_and_get_their_answer() {
        let channels = Arc::new(DaemonChannels::default());
        let query = SessionFileDiffQuery {
            snapshot_id: Some("snap".into()),
            context: Some(7),
        };
        assert_eq!(
            channels.request_file_diff("org", "dev", "s", "a.txt", &query).await,
            Err(ChannelError::OriginUnreachable)
        );
        let mut opened = channels.open("org", "dev");
        let asker = {
            let channels = channels.clone();
            let query = query.clone();
            tokio::spawn(async move {
                channels.request_file_diff("org", "dev", "s", "a.txt", &query).await
            })
        };
        let Some(DaemonChannelRequest::FileDiff {
            id,
            session_id,
            path,
            query: sent,
        }) = opened.requests.recv().await
        else {
            panic!("expected a fileDiff request");
        };
        assert_eq!(
            (session_id.as_str(), path.as_str(), &sent),
            ("s", "a.txt", &query)
        );
        let answer = DaemonDiffAnswer {
            status: 404,
            body: serde_json::json!({"detail": "not modified"}),
        };
        assert!(!channels.answer_json("org", "other", &id, answer.clone()));
        assert!(channels.answer_json("org", "dev", &id, answer.clone()));
        assert_eq!(asker.await.unwrap(), Ok(answer));

        let files_query = ListSessionFilesQuery {
            page: Some(3),
            ..Default::default()
        };
        let asker = {
            let channels = channels.clone();
            let files_query = files_query.clone();
            tokio::spawn(
                async move { channels.request_files("org", "dev", "s", &files_query).await },
            )
        };
        let Some(DaemonChannelRequest::Files {
            id, query: sent, ..
        }) = opened.requests.recv().await
        else {
            panic!("expected a files request");
        };
        assert_eq!(sent, files_query);
        let answer = DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({"items": []}),
        };
        assert!(channels.answer_json("org", "dev", &id, answer.clone()));
        assert_eq!(asker.await.unwrap(), Ok(answer));
    }

    #[tokio::test]
    async fn a_request_for_an_origin_without_a_stream_fails_at_once() {
        let channels = Arc::new(DaemonChannels::default());
        let started = std::time::Instant::now();
        assert_eq!(
            channels.request_diff("org", "dev", "s").await,
            Err(ChannelError::OriginUnreachable)
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(matches!(
            channels.open_attach("org", "dev", "s", attach_request()).await,
            Err(AttachRefusal::Channel(ChannelError::OriginUnreachable))
        ));
    }

    #[tokio::test]
    async fn only_the_requests_origin_may_answer_it() {
        let channels = Arc::new(DaemonChannels::default());
        let mut opened = channels.open("org", "dev-a");
        let asker = {
            let channels = channels.clone();
            tokio::spawn(async move { channels.request_diff("org", "dev-a", "s").await })
        };
        let Some(DaemonChannelRequest::Diff { id, session_id }) = opened.requests.recv().await
        else {
            panic!("expected a diff request");
        };
        assert_eq!(session_id, "s");
        let answer = DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({}),
        };
        assert!(!channels.answer_json("org", "dev-b", &id, answer.clone()));
        assert!(channels.answer_json("org", "dev-a", &id, answer.clone()));
        assert_eq!(asker.await.unwrap(), Ok(answer));
    }

    #[tokio::test]
    async fn a_logs_request_carries_its_query_and_gets_its_answer() {
        let channels = Arc::new(DaemonChannels::default());
        let query = LogQuery {
            tail: Some(3),
            level: None,
            since: None,
        };
        assert_eq!(
            channels.request_logs("org", "dev", "s", &query).await,
            Err(ChannelError::OriginUnreachable)
        );
        let mut opened = channels.open("org", "dev");
        let asker = {
            let channels = channels.clone();
            let query = query.clone();
            tokio::spawn(async move { channels.request_logs("org", "dev", "s", &query).await })
        };
        let Some(DaemonChannelRequest::Logs {
            id,
            session_id,
            query: sent,
        }) = opened.requests.recv().await
        else {
            panic!("expected a logs request");
        };
        assert_eq!((session_id.as_str(), &sent), ("s", &query));
        let answer = DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({"items": []}),
        };
        assert!(channels.answer_json("org", "dev", &id, answer.clone()));
        assert_eq!(asker.await.unwrap(), Ok(answer));
    }

    #[tokio::test]
    async fn participants_and_snapshot_requests_name_their_session_and_get_their_answer() {
        let channels = Arc::new(DaemonChannels::default());
        let query = ListSessionFsSnapshotsQuery {
            branchable: Some(true),
            limit: None,
        };
        assert_eq!(
            channels.request_participants("org", "dev", "s").await,
            Err(ChannelError::OriginUnreachable)
        );
        assert_eq!(
            channels.request_fs_snapshots("org", "dev", "s", &query).await,
            Err(ChannelError::OriginUnreachable)
        );
        let mut opened = channels.open("org", "dev");
        let roster = {
            let channels = channels.clone();
            tokio::spawn(async move { channels.request_participants("org", "dev", "s").await })
        };
        let Some(request) = opened.requests.recv().await else {
            panic!("expected a participants request");
        };
        let DaemonChannelRequest::Participants { id, session_id } = request.clone() else {
            panic!("expected a participants request, got {request:?}");
        };
        assert_eq!(session_id, "s");
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({"kind": "participants", "id": id, "sessionId": "s"})
        );
        let answer = DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({"session_id": "s", "participants": []}),
        };
        assert!(channels.answer_json("org", "dev", &id, answer.clone()));
        assert_eq!(roster.await.unwrap(), Ok(answer));

        let snapshots = {
            let channels = channels.clone();
            let query = query.clone();
            tokio::spawn(
                async move { channels.request_fs_snapshots("org", "dev", "s", &query).await },
            )
        };
        let Some(request) = opened.requests.recv().await else {
            panic!("expected a snapshots request");
        };
        let DaemonChannelRequest::FsSnapshots { id, .. } = request.clone() else {
            panic!("expected a snapshots request, got {request:?}");
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "kind": "fsSnapshots", "id": id, "sessionId": "s", "query": {"branchable": true}
            })
        );
        let answer = DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({"snapshots": [], "total": 0, "snapshotsDisabled": true}),
        };
        assert!(channels.answer_json("org", "dev", &id, answer.clone()));
        assert_eq!(snapshots.await.unwrap(), Ok(answer));
    }

    #[tokio::test]
    async fn a_newer_stream_replaces_the_older_and_the_old_guard_leaves_it() {
        let channels = Arc::new(DaemonChannels::default());
        let old = channels.open("org", "dev");
        let new = channels.open("org", "dev");
        drop(old);
        assert!(channels.is_connected("org", "dev"));
        drop(new);
        assert!(!channels.is_connected("org", "dev"));
    }

    #[tokio::test]
    async fn an_attach_answer_is_split_from_the_session_bytes_that_follow_it() {
        let channels = Arc::new(DaemonChannels::default());
        let mut opened = channels.open("org", "dev");
        let opener = {
            let channels = channels.clone();
            tokio::spawn(async move {
                channels
                    .open_attach("org", "dev", "s-1", attach_request())
                    .await
                    .map(|a| a.leading)
            })
        };
        let Some(DaemonChannelRequest::Attach { id, .. }) = opened.requests.recv().await else {
            panic!("expected an attach request");
        };
        let mut first = frame_attach_answer(&ControlMessage::AttachOk(AttachOk {
            execution_id: "s-1".into(),
            cols: 80,
            rows: 24,
            connection_epoch: None,
        }));
        first.extend_from_slice(b"front");
        let body: AttachBody = Box::pin(futures::stream::iter(vec![Ok(Bytes::from(first))]));
        let (done, _done_rx) = oneshot::channel();
        assert!(channels.answer_attach("org", "dev", &id, AttachDelivery { body, done }).is_ok());
        let leading = opener.await.unwrap().ok().expect("attached");
        assert_eq!(leading, b"front");
    }

    /// PLB-AREQ7: a panel read whose origin never answers fails at the short panel
    /// timeout, not the 30 s one, so the page can show "machine not answering" at once.
    /// Real time: the crate's tokio build has no paused clock, so this takes about 5 s.
    #[tokio::test]
    async fn plb_areq7_silent_origin_fails_a_panel_read_in_five_seconds() {
        let channels = Arc::new(DaemonChannels::default());
        let _opened = channels.open("org", "dev");
        let started = tokio::time::Instant::now();
        let outcome = channels
            .request_files("org", "dev", "s", &ListSessionFilesQuery::default())
            .await;
        let elapsed = started.elapsed();

        assert_eq!(outcome, Err(ChannelError::NoAnswer));
        assert!(
            elapsed >= DAEMON_PANEL_ANSWER_TIMEOUT,
            "answered before the panel timeout: {elapsed:?}"
        );
        assert!(
            elapsed < DAEMON_PANEL_ANSWER_TIMEOUT + Duration::from_secs(3),
            "took {elapsed:?}, not the {DAEMON_PANEL_ANSWER_TIMEOUT:?} panel timeout"
        );
    }

    /// PLB-AREQ7: logs keep the full answer timeout, so a slow log read is not cut short.
    #[test]
    fn plb_areq7_logs_keep_the_full_answer_timeout() {
        let logs = DaemonChannelRequest::Logs {
            id: "r".into(),
            session_id: "s".into(),
            query: LogQuery {
                tail: None,
                level: None,
                since: None,
            },
        };
        assert_eq!(answer_timeout(&logs), DAEMON_ANSWER_TIMEOUT);
        let files = DaemonChannelRequest::Files {
            id: "r".into(),
            session_id: "s".into(),
            query: ListSessionFilesQuery::default(),
        };
        assert_eq!(answer_timeout(&files), DAEMON_PANEL_ANSWER_TIMEOUT);
    }

    /// What one test logs, captured on its own thread (current-thread
    /// runtime) and written to a file named on failure.
    #[derive(Clone, Default)]
    struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("captured logs").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    struct TestLog {
        path: std::path::PathBuf,
        captured: Captured,
        _guard: tracing::subscriber::DefaultGuard,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-rest-server-daemon-channel-{name}-{}.log",
                std::process::id()
            ));
            let captured = Captured::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(captured.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .finish();
            let guard = tracing::subscriber::set_default(subscriber);
            Self {
                path,
                captured,
                _guard: guard,
            }
        }

        fn lines(&self, level: &str, event: &str) -> Vec<String> {
            let level = format!(" {level} ");
            let event = format!("event=\"{event}\"");
            String::from_utf8_lossy(&self.captured.0.lock().expect("captured logs"))
                .lines()
                .filter(|line| line.contains(&level) && line.contains(&event))
                .map(str::to_string)
                .collect()
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let text = self.captured.0.lock().map(|b| b.clone()).unwrap_or_default();
            let _ = std::fs::write(&self.path, &text);
            if std::thread::panicking() {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    text.len()
                );
            }
        }
    }

    /// A newer stream of one origin replacing the older is logged once, at
    /// INFO, as `daemon_channel_replaced` (Fleet-Observability.md § 3.3); a
    /// first open replaces nothing and another origin's stream is not touched.
    #[tokio::test(flavor = "current_thread")]
    async fn a_replaced_stream_is_logged_once() {
        let log = TestLog::new("replaced");
        let channels = Arc::new(DaemonChannels::default());
        let _first = channels.open("org", "device-a");
        let _other = channels.open("org", "device-b");
        let _second = channels.open("org", "device-a");
        let replaced = log.lines("INFO", "daemon_channel_replaced");
        assert_eq!(replaced.len(), 1, "{replaced:#?}");
        assert!(
            replaced[0].contains("origin_device_id=device-a"),
            "{}",
            replaced[0]
        );
    }

    /// A relayed request the hub must answer `503` is logged at WARN as
    /// `daemon_channel_request_failed` with the origin, the session and why.
    #[tokio::test(flavor = "current_thread")]
    async fn a_request_to_an_unconnected_origin_is_logged() {
        let log = TestLog::new("request-failed");
        let channels = Arc::new(DaemonChannels::default());
        let outcome = channels.request_diff("org", "device-a", "sess-1").await;
        assert!(matches!(outcome, Err(ChannelError::OriginUnreachable)));
        let failed = log.lines("WARN", "daemon_channel_request_failed");
        assert_eq!(failed.len(), 1, "{failed:#?}");
        for field in [
            "origin_device_id=device-a",
            "session_id=sess-1",
            "reason=\"origin_unreachable\"",
        ] {
            assert!(failed[0].contains(field), "{field} missing: {}", failed[0]);
        }
    }
}

#[cfg(test)]
mod viewer_intent_wire_tests {
    use super::*;
    use ah_core::dashboard_wire::ViewerPopup;

    /// The `any` path's request is the daemon-channel kind `viewerIntent`
    /// (specs/REST-Service/API.md), carrying its session and its intent.
    #[test]
    fn a_viewer_intent_request_is_the_viewer_intent_kind_for_its_session() {
        let request = DaemonChannelRequest::ViewerIntent {
            id: "r1".to_string(),
            session_id: "s1".to_string(),
            intent: ViewerIntent::Popup {
                popup: ViewerPopup::Cost,
            },
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["kind"], "viewerIntent");
        assert_eq!(json["sessionId"], "s1");
        let back: DaemonChannelRequest = serde_json::from_value(json).unwrap();
        assert_eq!(back, request);
        assert_eq!(back.session_id(), Some("s1"));
    }
}
