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

/// How long the server waits for a direct session's origin to answer a
/// relayed prompt before it answers the caller `202 relayed` and goes on
/// waiting in the background (`specs/REST-Service/API.md` § Send Prompt to
/// Existing Session, "A direct session", approved 2026-12-09). A healthy
/// origin answers in milliseconds; a busy one is not a `503`.
pub const PROMPT_RELAY_WAIT: Duration = Duration::from_secs(5);

/// How long a request the server stopped waiting for is remembered: a reply
/// within it is logged and counted as late (`daemon_channel_late_reply`), and
/// a relayed prompt's answer within it is kept and published. Past it, the
/// origin's journal still answers a retry.
pub const LATE_REPLY_WINDOW: Duration = Duration::from_secs(15 * 60);

/// The most timed-out requests remembered for their late reply, and the most
/// relayed prompts' answers kept, so a flood of unanswered requests cannot
/// grow the hub without bound. The oldest go first.
const LATE_ENTRIES_KEPT: usize = 4096;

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
        DaemonChannelRequest::ClaimItem { .. }
        | DaemonChannelRequest::ReleaseClaim { .. }
        | DaemonChannelRequest::StopManager { .. }
        | DaemonChannelRequest::GateDecision { .. }
        | DaemonChannelRequest::QuestionAnswer { .. } => DAEMON_CLAIM_ANSWER_TIMEOUT,
        _ => DAEMON_ANSWER_TIMEOUT,
    }
}

/// A relayed gate decision ([`DaemonChannelRequest::GateDecision`]): the
/// fields of [`ah_core::task_manager_wire::GateDecisionPayload`], which the
/// origin sends down. Its `Debug` never shows the credential.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateDecisionRelay {
    /// `sudo` or `egress`.
    pub gate: String,
    /// The broker's request id.
    pub request_id: u64,
    /// 0 allow, 1 deny, 2 allow and persist, 3 deny and persist.
    pub verdict: u8,
    /// For a persisting verdict: 0 session, 1 user, 2 project, 3 organization.
    pub scope: u8,
    /// The fallback backend's transient credential, with an approval only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

impl std::fmt::Debug for GateDecisionRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GateDecisionRelay")
            .field("gate", &self.gate)
            .field("request_id", &self.request_id)
            .field("verdict", &self.verdict)
            .field("scope", &self.scope)
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl From<&ah_core::task_manager_wire::GateDecisionPayload> for GateDecisionRelay {
    fn from(payload: &ah_core::task_manager_wire::GateDecisionPayload) -> Self {
        Self {
            gate: String::from_utf8_lossy(&payload.gate).into_owned(),
            request_id: payload.request_id,
            verdict: payload.verdict,
            scope: payload.scope,
            credential: payload
                .has_credential
                .then(|| String::from_utf8_lossy(&payload.credential).into_owned()),
        }
    }
}

impl From<GateDecisionRelay> for ah_core::task_manager_wire::GateDecisionPayload {
    fn from(relay: GateDecisionRelay) -> Self {
        Self {
            gate: relay.gate.into_bytes(),
            request_id: relay.request_id,
            verdict: relay.verdict,
            scope: relay.scope,
            has_credential: relay.credential.is_some(),
            credential: relay.credential.unwrap_or_default().into_bytes(),
        }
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
        /// When this server sent the request, in its wall-clock milliseconds
        /// (G1 f4): the origin logs it beside its own receive time, so the
        /// reverse stream's carry time shows (including the two hosts' clock
        /// skew). Absent from a server that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sent_at_ms: Option<u64>,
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
    /// A person's decision on a sudo or egress request the session's
    /// launcher parked (`specs/Sandboxing/Sudo-Broker.md` § Approval
    /// transport), for the origin to send down to the session's recorder as
    /// its own decision route does. The origin answers that route's status:
    /// `200 {"id", "resolved"}`, `404` when the request is not parked there,
    /// `503` when its recorder cannot be reached. Never relayed further.
    GateDecision {
        id: String,
        session_id: String,
        decision: GateDecisionRelay,
    },
    /// A person's answer to the question the session's recorder holds under
    /// `request_id` (`POST /api/v1/sessions/{id}/feedback/{request}/respond`
    /// on a hub, for a session a daemon runs), for the origin to type into
    /// the agent's terminal as its own answer route does. The origin answers
    /// that route's body: `{"accepted": true}`, or `{"accepted": false,
    /// "reason", "message"}` when the question is no longer held there or its
    /// recorder cannot take it. Never relayed further.
    QuestionAnswer {
        id: String,
        session_id: String,
        request_id: String,
        response: serde_json::Value,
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
    /// The condition of a responsibility's one standing entry in the queue of
    /// the session holding it, "N unacknowledged digests for `<label>`"
    /// (`specs/Agent-Notification-Channel.md` ANC-AREQ3; Notification-Routing.md
    /// § Publish from outside the substrate, "How it reaches the session"). The
    /// origin writes, replaces or retracts the entry itself, composing its text
    /// from the checked fields ([`ah_notification_routing::apply_standing_digest`]),
    /// only for a session it sends this server, and answers `200` with what it
    /// did. The server sends it whenever the condition may have changed and on
    /// every new stream, so a line that is lost or late is restated.
    StandingDigest {
        id: String,
        session_id: String,
        digest: ah_notification_routing::StandingDigest,
    },
    /// The user stops the Manager's activity on the item `item_id` of the
    /// session, answered by its origin as its own `POST
    /// /api/v1/inbox/items/{itemId}/stop-manager` answers a local caller
    /// (specs/REST-Service/API.md § Stop the Manager's activity on an
    /// item): the origin, which holds the item's claims, ends the Manager's
    /// claim and keeps the item for the operator, and never relays it
    /// further. It gets the short [`DAEMON_CLAIM_ANSWER_TIMEOUT`].
    StopManager {
        id: String,
        session_id: String,
        item_id: String,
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
            | Self::GateDecision { id, .. }
            | Self::QuestionAnswer { id, .. }
            | Self::ViewerIntent { id, .. }
            | Self::ClaimItem { id, .. }
            | Self::ReleaseClaim { id, .. }
            | Self::StandingDigest { id, .. }
            | Self::StopManager { id, .. } => *id = new_id,
        }
    }

    /// The request's kind, as its wire tag spells it: the `kind` label of
    /// `ah_hub_daemon_channel_late_replies_total` and of the log lines.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Attach { .. } => "attach",
            Self::AttachInput { .. } => "attachInput",
            Self::AttachClose { .. } => "attachClose",
            Self::Diff { .. } => "diff",
            Self::Logs { .. } => "logs",
            Self::Participants { .. } => "participants",
            Self::FsSnapshots { .. } => "fsSnapshots",
            Self::Files { .. } => "files",
            Self::FileMetadata { .. } => "fileMetadata",
            Self::FileContent { .. } => "fileContent",
            Self::FileDiff { .. } => "fileDiff",
            Self::SessionDeleted { .. } => "sessionDeleted",
            Self::Prompt { .. } => "prompt",
            Self::ManagerDecision { .. } => "managerDecision",
            Self::GateDecision { .. } => "gateDecision",
            Self::QuestionAnswer { .. } => "questionAnswer",
            Self::ViewerIntent { .. } => "viewerIntent",
            Self::ClaimItem { .. } => "claimItem",
            Self::ReleaseClaim { .. } => "releaseClaim",
            Self::StandingDigest { .. } => "standingDigest",
            Self::StopManager { .. } => "stopManager",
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
            | Self::GateDecision { session_id, .. }
            | Self::QuestionAnswer { session_id, .. }
            | Self::ViewerIntent { session_id, .. }
            | Self::ClaimItem { session_id, .. }
            | Self::ReleaseClaim { session_id, .. }
            | Self::StandingDigest { session_id, .. }
            | Self::StopManager { session_id, .. } => Some(session_id),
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

/// Log an attach that failed to reach the daemon or got no well-formed answer;
/// the daemon's own refusal is its answer and is not logged.
fn log_attach_failed(
    device_id: &str,
    session_id: &str,
    outcome: &Result<DirectAttachment, AttachRefusal>,
) {
    if let Err(AttachRefusal::Channel(error)) = outcome {
        log_request_failed(
            device_id,
            &FailedRequest {
                error: error.clone(),
                session_id: session_id.to_string(),
                // The attach names its request inside the exchange.
                request_id: "not reported".to_string(),
                kind: "attach",
            },
        );
    }
}

/// Log a relayed request the hub answers `503` (`daemon_channel_request_failed`,
/// specs/Fleet-Observability.md § 3.3). The error's own text is not logged:
/// a malformed answer quotes the daemon's bytes, and the reason names the case.
fn log_request_failed(device_id: &str, failed: &FailedRequest) {
    let FailedRequest {
        error,
        session_id,
        request_id,
        kind,
    } = failed;
    warn!(
        component = "daemon-channel",
        event = "daemon_channel_request_failed",
        origin_device_id = %device_id,
        session_id = %session_id,
        request_id = %request_id,
        kind = *kind,
        reason = error.log_reason(),
        "a request relayed to a local daemon failed; answering 503"
    );
}

/// Log and count a reply that came after the server stopped waiting for it
/// (`daemon_channel_late_reply`, `ah_hub_daemon_channel_late_replies_total`):
/// the evidence that an origin answers, only too slowly.
fn log_late_reply(
    device_id: &str,
    request_id: &str,
    facts: &RequestFacts,
    status: u16,
    operation_id: Option<&str>,
) {
    let late_ms = u64::try_from(facts.sent_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    info!(
        component = "daemon-channel",
        event = "daemon_channel_late_reply",
        origin_device_id = %device_id,
        request_id = %request_id,
        session_id = %facts.session_id,
        kind = facts.kind,
        operation_id = operation_id.unwrap_or_default(),
        status,
        timed_out = true,
        late_ms,
        "a daemon answered a request after this server stopped waiting for it"
    );
    ah_hub_metrics::hub()
        .daemon_channel_late_replies_total
        .with(&[facts.kind])
        .inc();
}

/// How far a `promptStatus` says a prompt got: a kept answer only moves
/// forward.
fn prompt_status_rank(status: Option<&str>) -> u8 {
    match status {
        Some("processed") => 3,
        Some("delivered") => 2,
        Some("accepted") => 1,
        _ => 0,
    }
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

/// A request that failed, with what its log line names.
struct FailedRequest {
    error: ChannelError,
    session_id: String,
    request_id: String,
    kind: &'static str,
}

/// What a JSON request is, kept with it so a late reply can be named.
#[derive(Clone)]
struct RequestFacts {
    kind: &'static str,
    session_id: String,
    sent_at: tokio::time::Instant,
    /// The stream it was sent on: when that stream drops, nothing can answer.
    generation: u64,
}

enum Pending {
    /// A diff, logs or file request: one JSON answer.
    Json {
        origin: OriginKey,
        facts: RequestFacts,
        reply: oneshot::Sender<DaemonDiffAnswer>,
    },
    /// A JSON request the server stopped waiting for: remembered for
    /// [`LATE_REPLY_WINDOW`] so its reply is logged and counted as late.
    Expired {
        origin: OriginKey,
        facts: RequestFacts,
        expired_at: tokio::time::Instant,
    },
    /// A prompt answered `202 relayed`: its answer is still wanted, kept and
    /// published when it comes.
    Relayed {
        origin: OriginKey,
        facts: RequestFacts,
        operation_id: String,
        expired_at: tokio::time::Instant,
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
            | Pending::Expired { origin, .. }
            | Pending::Relayed { origin, .. }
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
    /// Ids of `Expired` and `Relayed` entries, oldest first, to bound them.
    lingering: std::collections::VecDeque<String>,
    /// Relayed prompts' answers: (org, session, operation) → answer, with
    /// their insertion order to bound them.
    relayed_answers: HashMap<(String, String, String), DaemonDiffAnswer>,
    relayed_order: std::collections::VecDeque<(String, String, String)>,
}

impl Inner {
    /// Remember `id` as lingering, dropping the oldest lingering entries past
    /// the bound and any past [`LATE_REPLY_WINDOW`].
    fn linger(&mut self, id: String, now: tokio::time::Instant) -> Vec<PublishedPromptDelivery> {
        self.lingering.push_back(id);
        let mut unanswered = Vec::new();
        while let Some(oldest) = self.lingering.front().cloned() {
            let expired_long_ago = match self.pending.get(&oldest) {
                Some(Pending::Expired { expired_at, .. } | Pending::Relayed { expired_at, .. }) => {
                    now.saturating_duration_since(*expired_at) > LATE_REPLY_WINDOW
                }
                // Answered meanwhile, or no longer lingering.
                _ => true,
            };
            if !expired_long_ago && self.lingering.len() <= LATE_ENTRIES_KEPT {
                break;
            }
            self.lingering.pop_front();
            // Only a lingering entry is dropped here; an id answered
            // meanwhile has none left.
            match self.pending.remove(&oldest) {
                Some(Pending::Relayed {
                    origin,
                    facts,
                    operation_id,
                    ..
                }) => unanswered.push(PublishedPromptDelivery::unanswered(
                    &origin,
                    &facts,
                    operation_id,
                )),
                Some(Pending::Expired { .. }) | None => {}
                Some(other) => {
                    self.pending.insert(oldest, other);
                }
            }
        }
        unanswered
    }

    fn keep_relayed_answer(&mut self, key: (String, String, String), answer: DaemonDiffAnswer) {
        if self.relayed_answers.insert(key.clone(), answer).is_none() {
            self.relayed_order.push_back(key);
        }
        while self.relayed_order.len() > LATE_ENTRIES_KEPT {
            if let Some(oldest) = self.relayed_order.pop_front() {
                self.relayed_answers.remove(&oldest);
            }
        }
    }
}

/// A [`ah_rest_api_contract::PromptDeliveryEvent`] with the organization it
/// belongs to, as [`DaemonChannels::subscribe_prompt_deliveries`] hands it
/// to the session event streams.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedPromptDelivery {
    pub org_id: String,
    pub delivery: ah_rest_api_contract::PromptDeliveryEvent,
}

impl PublishedPromptDelivery {
    fn unanswered(origin: &OriginKey, facts: &RequestFacts, operation_id: String) -> Self {
        Self {
            org_id: origin.0.clone(),
            delivery: ah_rest_api_contract::PromptDeliveryEvent {
                session_id: facts.session_id.clone(),
                operation_id,
                status: 503,
                answer: None,
                code: Some("origin_no_answer".to_string()),
                prompt_status: None,
            },
        }
    }
}

/// How a relayed prompt was answered within [`PROMPT_RELAY_WAIT`].
#[derive(Debug, Clone, PartialEq)]
pub enum PromptRelay {
    /// The origin answered in time.
    Answered(DaemonDiffAnswer),
    /// The origin has not answered yet; its answer will be kept and
    /// published ([`DaemonChannels::subscribe_prompt_deliveries`]).
    Relayed,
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
    /// Relay `request` to `session_id` through the replica holding
    /// `device_id`'s stream. That replica applies its own relay window and
    /// keeps the late answer ([`DaemonChannels::request_prompt_relayed_here`]),
    /// so the caller here is answered as a caller there would be:
    /// [`PromptRelay::Relayed`] past the window, the answer within it.
    async fn forward_prompt_relayed(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        request: SessionPromptRequest,
    ) -> Result<PromptRelay, ChannelError>;
    /// Send a `prompt_delivery` this replica published to every peer whose
    /// node lease is live. It returns at once: the sends run in the
    /// background, each bounded, none retried, so no answer and no local
    /// publication waits for a peer.
    fn fan_out_prompt_delivery(&self, delivery: &PublishedPromptDelivery);
    /// A stream opened here: record this replica as holding it.
    fn stream_opened(&self, org_id: &str, device_id: &str, generation: u64);
    /// A stream that was still the newest of its daemon here ended.
    fn stream_closed(&self, org_id: &str, device_id: &str, generation: u64);
}

/// The registry of live reverse streams and of the requests awaiting answers.
pub struct DaemonChannels {
    inner: Mutex<Inner>,
    next_generation: AtomicU64,
    /// Relayed prompts' outcomes, for the sessions' event streams.
    prompt_deliveries: tokio::sync::broadcast::Sender<PublishedPromptDelivery>,
    /// Set on a hub replica of several (FHA-M9 G2).
    peers: std::sync::OnceLock<std::sync::Arc<dyn PeerChannels>>,
    /// The input of each attachment a peer opened through this replica's
    /// stream, by the daemon's attach id, with the device it belongs to.
    forwarded_inputs: Mutex<HashMap<String, (OriginKey, AttachInput)>>,
}

impl Default for DaemonChannels {
    fn default() -> Self {
        Self {
            inner: Mutex::default(),
            next_generation: AtomicU64::default(),
            prompt_deliveries: tokio::sync::broadcast::channel(256).0,
            peers: std::sync::OnceLock::new(),
            forwarded_inputs: Mutex::default(),
        }
    }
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
            let mut unanswered = Vec::new();
            let mut closed = false;
            {
                let mut inner = channels.lock();
                if inner
                    .streams
                    .get(&self.origin)
                    .is_some_and(|slot| slot.generation == self.generation)
                {
                    inner.streams.remove(&self.origin);
                    closed = true;
                }
                // Nothing sent on this stream can be answered any more: a
                // waiting request is failed now (dropping its reply sender),
                // and a relayed prompt is published as unanswered.
                let sent_here: Vec<String> = inner
                    .pending
                    .iter()
                    .filter(|(_, pending)| match pending {
                        Pending::Json { origin, facts, .. }
                        | Pending::Relayed { origin, facts, .. } => {
                            *origin == self.origin && facts.generation == self.generation
                        }
                        _ => false,
                    })
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in sent_here {
                    if let Some(Pending::Relayed {
                        origin,
                        facts,
                        operation_id,
                        ..
                    }) = inner.pending.remove(&id)
                    {
                        unanswered.push(PublishedPromptDelivery::unanswered(
                            &origin,
                            &facts,
                            operation_id,
                        ));
                    }
                }
            }
            for delivery in unanswered {
                channels.publish_prompt_delivery(delivery);
            }
            // FHA-M9 (G2): after the registry's lock is released.
            if closed {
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
        self.send_on(origin, request).is_some()
    }

    /// [`Self::send_to`], returning the generation of the stream it was sent
    /// on.
    fn send_on(&self, origin: &OriginKey, request: DaemonChannelRequest) -> Option<u64> {
        let mut inner = self.lock();
        let slot = inner.streams.get(origin)?;
        match slot.tx.try_send(request) {
            Ok(()) => Some(slot.generation),
            Err(mpsc::error::TrySendError::Closed(_)) => None,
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
                None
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
        self.request_json_waiting(
            org_id,
            device_id,
            |id| {
                let mut request = request;
                request.set_id(id);
                request
            },
            None,
            false,
        )
        .await
        .map(|answer| answer.expect("a request without a relay window waits for its answer"))
        .map_err(|failed| {
            log_request_failed(device_id, &failed);
            failed.error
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
            sent_at_ms: u64::try_from(chrono::Utc::now().timestamp_millis()).ok(),
        })
        .await
    }

    /// Ask `device_id` to deliver `request` to `session_id`, and wait for its
    /// answer at most [`PROMPT_RELAY_WAIT`]. Past that the prompt is
    /// [`PromptRelay::Relayed`]: the origin's answer, whenever it comes within
    /// [`LATE_REPLY_WINDOW`], is kept against `request.operation_id`
    /// ([`Self::recorded_prompt_answer`]) and published
    /// ([`Self::subscribe_prompt_deliveries`]); a stream that drops first is
    /// published as `origin_no_answer`. The caller sets
    /// `request.operation_id`; without one the prompt is waited for as
    /// [`Self::request_prompt`] waits.
    ///
    /// On a replica of several, a prompt for a daemon whose stream another
    /// replica holds is relayed by that replica, under its own relay window
    /// ([`PeerChannels::forward_prompt_relayed`]): a caller is answered alike
    /// on every replica (FHA-M9 G2).
    pub async fn request_prompt_relayed(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        request: SessionPromptRequest,
    ) -> Result<PromptRelay, ChannelError> {
        self.request_prompt_relayed_inner(org_id, device_id, session_id, request, true)
            .await
    }

    /// A peer's forwarded relayed prompt, served on this replica's own stream
    /// only and never forwarded again: a retry of a prompt whose late answer
    /// this replica keeps is answered with it, as the session's own prompt
    /// route answers a local retry; otherwise the prompt is relayed under this
    /// replica's relay window.
    pub async fn request_prompt_relayed_here(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        request: SessionPromptRequest,
    ) -> Result<PromptRelay, ChannelError> {
        if let Some(operation_id) = request.operation_id.as_deref() {
            if let Some(answer) = self.recorded_prompt_answer(org_id, session_id, operation_id) {
                return Ok(PromptRelay::Answered(answer));
            }
        }
        self.request_prompt_relayed_inner(org_id, device_id, session_id, request, false)
            .await
    }

    async fn request_prompt_relayed_inner(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        request: SessionPromptRequest,
        may_forward: bool,
    ) -> Result<PromptRelay, ChannelError> {
        let Some(operation_id) = request.operation_id.clone() else {
            let build = |id| DaemonChannelRequest::Prompt {
                id,
                session_id: session_id.to_string(),
                request,
                sent_at_ms: u64::try_from(chrono::Utc::now().timestamp_millis()).ok(),
            };
            return match self
                .request_json_waiting(org_id, device_id, build, None, may_forward)
                .await
            {
                Ok(answer) => Ok(PromptRelay::Answered(
                    answer.expect("a request without a relay window waits for its answer"),
                )),
                Err(failed) => {
                    log_request_failed(device_id, &failed);
                    Err(failed.error)
                }
            };
        };
        // Forwarded whole, so the holder relays it under its own window and
        // keeps its late answer; never through `request_json_waiting`'s
        // forward, which waits for the answer.
        let forwardable = may_forward
            .then(|| self.peers.get().cloned())
            .flatten()
            .map(|peers| (peers, request.clone()));
        let outcome = self
            .request_json_waiting(
                org_id,
                device_id,
                |id| DaemonChannelRequest::Prompt {
                    id,
                    session_id: session_id.to_string(),
                    request,
                    sent_at_ms: u64::try_from(chrono::Utc::now().timestamp_millis()).ok(),
                },
                Some((PROMPT_RELAY_WAIT, operation_id)),
                false,
            )
            .await;
        match outcome {
            Ok(Some(answer)) => Ok(PromptRelay::Answered(answer)),
            Ok(None) => Ok(PromptRelay::Relayed),
            Err(failed) => match (failed.error.clone(), forwardable) {
                (ChannelError::OriginUnreachable, Some((peers, request))) => {
                    let forwarded =
                        peers.forward_prompt_relayed(org_id, device_id, session_id, request).await;
                    if let Err(error) = &forwarded {
                        log_request_failed(
                            device_id,
                            &FailedRequest {
                                error: error.clone(),
                                ..failed
                            },
                        );
                    }
                    forwarded
                }
                _ => {
                    log_request_failed(device_id, &failed);
                    Err(failed.error)
                }
            },
        }
    }

    /// The answer the origin gave a relayed prompt after its caller was
    /// answered `202 relayed`, if it has come: what a retry with the same
    /// operation id is answered.
    pub fn recorded_prompt_answer(
        &self,
        org_id: &str,
        session_id: &str,
        operation_id: &str,
    ) -> Option<DaemonDiffAnswer> {
        self.lock()
            .relayed_answers
            .get(&(
                org_id.to_string(),
                session_id.to_string(),
                operation_id.to_string(),
            ))
            .cloned()
    }

    /// A relayed prompt got further into its agent at the origin `org_id`'s
    /// session: `prompt_status` (`delivered` or `processed`), as the origin
    /// pushed it ([`ah_rest_api_contract::PromptStatusPush`]). Published as a
    /// `prompt_delivery` carrying only the status, and written into the
    /// answer kept for a retry when that answer says less, so a retry
    /// reports how far it got. The caller checked that the pushing origin
    /// registered the session.
    pub fn publish_prompt_status(
        &self,
        org_id: &str,
        session_id: &str,
        operation_id: &str,
        prompt_status: &str,
    ) {
        {
            let mut inner = self.lock();
            let key = (
                org_id.to_string(),
                session_id.to_string(),
                operation_id.to_string(),
            );
            if let Some(answer) = inner.relayed_answers.get_mut(&key) {
                let kept = answer.body.get("promptStatus").and_then(serde_json::Value::as_str);
                if prompt_status_rank(kept) < prompt_status_rank(Some(prompt_status)) {
                    if let Some(body) = answer.body.as_object_mut() {
                        body.insert(
                            "promptStatus".to_string(),
                            serde_json::Value::String(prompt_status.to_string()),
                        );
                    }
                }
            }
        }
        self.publish_prompt_delivery(PublishedPromptDelivery {
            org_id: org_id.to_string(),
            delivery: ah_rest_api_contract::PromptDeliveryEvent {
                session_id: session_id.to_string(),
                operation_id: operation_id.to_string(),
                status: 200,
                answer: None,
                code: None,
                prompt_status: Some(prompt_status.to_string()),
            },
        });
    }

    /// Publish a relayed prompt's outcome on this replica's session event
    /// streams and, on a replica of several, to its live peers, which publish
    /// it on theirs (FHA-M9 G2): a client follows a session on whichever
    /// replica it reached. The peers' copies are best-effort, as the frame is
    /// (it is never replayed; a retry under the same operation id recovers).
    fn publish_prompt_delivery(&self, published: PublishedPromptDelivery) {
        let _ = self.prompt_deliveries.send(published.clone());
        if let Some(peers) = self.peers.get() {
            peers.fan_out_prompt_delivery(&published);
        }
    }

    /// A peer's `prompt_delivery`, sent by the replica that relayed the
    /// prompt: published on this replica's session event streams only and
    /// never sent on, so two replicas can never pass a frame back and forth.
    pub fn publish_peer_prompt_delivery(&self, published: PublishedPromptDelivery) {
        let _ = self.prompt_deliveries.send(published);
    }

    /// Relayed prompts' outcomes as they come, for the sessions' event
    /// streams (`prompt_delivery`).
    pub fn subscribe_prompt_deliveries(
        &self,
    ) -> tokio::sync::broadcast::Receiver<PublishedPromptDelivery> {
        self.prompt_deliveries.subscribe()
    }

    /// Relay a person's gate decision to the session's daemon
    /// ([`DaemonChannelRequest::GateDecision`]) and wait for its answer.
    pub async fn request_gate_decision(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        decision: GateDecisionRelay,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::GateDecision {
            id,
            session_id: session_id.to_string(),
            decision,
        })
        .await
    }

    /// Relay a person's answer to the question `session_id` holds under
    /// `request_id` to the session's daemon
    /// ([`DaemonChannelRequest::QuestionAnswer`]) and wait for its answer.
    pub async fn request_question_answer(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        request_id: &str,
        response: serde_json::Value,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| {
            DaemonChannelRequest::QuestionAnswer {
                id,
                session_id: session_id.to_string(),
                request_id: request_id.to_string(),
                response,
            }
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

    /// Ask `device_id` to stop the Manager's activity on the item `item_id`
    /// of its session `session_id`, as its own `POST
    /// /api/v1/inbox/items/{itemId}/stop-manager` would.
    pub async fn request_stop_manager(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        item_id: &str,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json(org_id, device_id, |id| DaemonChannelRequest::StopManager {
            id,
            session_id: session_id.to_string(),
            item_id: item_id.to_string(),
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

    /// Send `device_id` the standing entry `digest` for its session
    /// `session_id` ([`DaemonChannelRequest::StandingDigest`]) and wait for
    /// its answer. A failure is not logged here: the caller logs what it
    /// means for the digest (it stays pending until the next stream).
    pub async fn request_standing_digest(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        digest: &ah_notification_routing::StandingDigest,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        self.request_json_unlogged(org_id, device_id, |id| {
            DaemonChannelRequest::StandingDigest {
                id,
                session_id: session_id.to_string(),
                digest: digest.clone(),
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
        self.request_json_waiting(org_id, device_id, build, None, true)
            .await
            .map(|answer| answer.expect("a request without a relay window waits for its answer"))
            .map_err(|failed| {
                log_request_failed(device_id, &failed);
                failed.error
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
        self.request_json_waiting(org_id, device_id, build, None, true)
            .await
            .map(|answer| answer.expect("a request without a relay window waits for its answer"))
            .map_err(|failed| (failed.error, failed.session_id))
    }

    /// Send a JSON request and wait for its answer. With `relay`, wait at most
    /// its duration and then, rather than failing, leave the request
    /// [`Pending::Relayed`] under its operation id and return `Ok(None)`.
    /// Without, wait the request's own timeout and fail with `NoAnswer`,
    /// leaving it [`Pending::Expired`] so a late reply is recognised.
    ///
    /// With `may_forward`, a request for a daemon whose stream is not here
    /// goes to the replica that holds it (FHA-M9 G2) and waits for its answer
    /// there; the relay window applies to this replica's own streams only, so
    /// a forwarded relayed request is answered or fails, never left relayed.
    async fn request_json_waiting(
        &self,
        org_id: &str,
        device_id: &str,
        build: impl FnOnce(String) -> DaemonChannelRequest,
        relay: Option<(Duration, String)>,
        may_forward: bool,
    ) -> Result<Option<DaemonDiffAnswer>, FailedRequest> {
        let origin = (org_id.to_string(), device_id.to_string());
        let id = self.new_request_id();
        let request = build(id.clone());
        let kind = request.kind();
        let wait = relay.as_ref().map_or_else(|| answer_timeout(&request), |(wait, _)| *wait);
        let session_id = request.session_id().unwrap_or("not reported").to_string();
        let failed = |error| FailedRequest {
            error,
            session_id: session_id.clone(),
            request_id: id.clone(),
            kind,
        };
        let (reply, mut answer) = oneshot::channel();
        // Registered before it is sent, so an answer that beats the send's
        // return finds it; the generation is set once the send says which
        // stream carried it.
        let mut facts = RequestFacts {
            kind,
            session_id: session_id.clone(),
            sent_at: tokio::time::Instant::now(),
            generation: 0,
        };
        self.lock().pending.insert(
            id.clone(),
            Pending::Json {
                origin: origin.clone(),
                facts: facts.clone(),
                reply,
            },
        );
        let forwardable = may_forward
            .then(|| self.peers.get().cloned())
            .flatten()
            .map(|peers| (peers, request.clone()));
        let Some(generation) = self.send_on(&origin, request) else {
            self.lock().pending.remove(&id);
            return match forwardable {
                Some((peers, request)) => {
                    peers.forward_json(org_id, device_id, request).await.map(Some).map_err(failed)
                }
                None => Err(failed(ChannelError::OriginUnreachable)),
            };
        };
        facts.generation = generation;
        {
            let mut inner = self.lock();
            if let Some(Pending::Json { facts: kept, .. }) = inner.pending.get_mut(&id) {
                kept.generation = generation;
            }
            // The stream may have dropped between the send and now.
            let stream_gone =
                inner.streams.get(&origin).is_none_or(|slot| slot.generation != generation);
            if stream_gone && matches!(inner.pending.get(&id), Some(Pending::Json { .. })) {
                inner.pending.remove(&id);
            }
        }
        match tokio::time::timeout(wait, &mut answer).await {
            Ok(Ok(answer)) => return Ok(Some(answer)),
            // The stream dropped: nothing can answer.
            Ok(Err(_)) => return Err(failed(ChannelError::NoAnswer)),
            Err(_) => {}
        }
        let now = tokio::time::Instant::now();
        let mut inner = self.lock();
        match inner.pending.remove(&id) {
            Some(Pending::Json { origin, facts, .. }) => {
                let lingering = match relay {
                    Some((_, operation_id)) => Pending::Relayed {
                        origin,
                        facts,
                        operation_id,
                        expired_at: now,
                    },
                    None => Pending::Expired {
                        origin,
                        facts,
                        expired_at: now,
                    },
                };
                let relayed = matches!(lingering, Pending::Relayed { .. });
                inner.pending.insert(id.clone(), lingering);
                let unanswered = inner.linger(id.clone(), now);
                drop(inner);
                for delivery in unanswered {
                    self.publish_prompt_delivery(delivery);
                }
                if relayed {
                    Ok(None)
                } else {
                    Err(failed(ChannelError::NoAnswer))
                }
            }
            other => {
                // Answered (or failed) as the wait ran out.
                if let Some(other) = other {
                    inner.pending.insert(id.clone(), other);
                }
                drop(inner);
                match answer.try_recv() {
                    Ok(answer) => Ok(Some(answer)),
                    Err(_) => Err(failed(ChannelError::NoAnswer)),
                }
            }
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
        log_attach_failed(device_id, session_id, &outcome);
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
        log_attach_failed(device_id, session_id, &outcome);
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
        let ours = inner.pending.get(id).is_some_and(|pending| {
            pending.origin() == &origin
                && matches!(
                    pending,
                    Pending::Json { .. } | Pending::Expired { .. } | Pending::Relayed { .. }
                )
        });
        if !ours {
            return false;
        }
        match inner.pending.remove(id) {
            Some(Pending::Json { reply, .. }) => reply.send(answer).is_ok(),
            Some(Pending::Expired { facts, .. }) => {
                drop(inner);
                log_late_reply(device_id, id, &facts, answer.status, None);
                false
            }
            Some(Pending::Relayed {
                facts,
                operation_id,
                ..
            }) => {
                inner.keep_relayed_answer(
                    (
                        org_id.to_string(),
                        facts.session_id.clone(),
                        operation_id.clone(),
                    ),
                    answer.clone(),
                );
                drop(inner);
                log_late_reply(device_id, id, &facts, answer.status, Some(&operation_id));
                self.publish_prompt_delivery(PublishedPromptDelivery {
                    org_id: org_id.to_string(),
                    delivery: ah_rest_api_contract::PromptDeliveryEvent {
                        session_id: facts.session_id,
                        operation_id,
                        status: answer.status,
                        answer: Some(answer.body),
                        code: None,
                        prompt_status: None,
                    },
                });
                true
            }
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
    fn a_gate_decision_request_round_trips_with_the_spec_field_names() {
        let request = DaemonChannelRequest::GateDecision {
            id: "r-1".to_string(),
            session_id: "s-1".to_string(),
            decision: GateDecisionRelay {
                gate: "sudo".to_string(),
                request_id: 7,
                verdict: 2,
                scope: 2,
                credential: Some("hunter2".to_string()),
            },
        };
        let json = serde_json::to_value(&request).expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({
                "kind": "gateDecision",
                "id": "r-1",
                "sessionId": "s-1",
                "decision": {
                    "gate": "sudo",
                    "requestId": 7,
                    "verdict": 2,
                    "scope": 2,
                    "credential": "hunter2"
                }
            })
        );
        assert_eq!(
            serde_json::from_value::<DaemonChannelRequest>(json).expect("parse"),
            request
        );
        assert!(
            !format!("{request:?}").contains("hunter2"),
            "Debug never shows it"
        );
        let refusal = GateDecisionRelay {
            credential: None,
            verdict: 1,
            scope: 0,
            ..match request {
                DaemonChannelRequest::GateDecision { decision, .. } => decision,
                _ => unreachable!(),
            }
        };
        let json = serde_json::to_value(&refusal).expect("serialize");
        assert!(
            json.get("credential").is_none(),
            "omitted when there is none: {json}"
        );
        let payload = ah_core::task_manager_wire::GateDecisionPayload::from(refusal.clone());
        assert!(!payload.has_credential && payload.credential.is_empty());
        assert_eq!(GateDecisionRelay::from(&payload), refusal);
    }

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

    /// FM25 S7: the `stopManager` request kind carries the session and the
    /// item under the spec's field names, round-trips and gets the short
    /// claim answer timeout.
    #[test]
    fn the_stop_manager_request_round_trips_with_the_spec_field_names() {
        let request = DaemonChannelRequest::StopManager {
            id: "r".into(),
            session_id: "s".into(),
            item_id: "s@1793826000000".into(),
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"kind": "stopManager", "id": "r", "sessionId": "s",
                "itemId": "s@1793826000000"})
        );
        assert_eq!(request.session_id(), Some("s"));
        assert_eq!(answer_timeout(&request), DAEMON_CLAIM_ANSWER_TIMEOUT);
        assert_eq!(
            serde_json::from_value::<DaemonChannelRequest>(json).unwrap(),
            request
        );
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

    /// `ah_hub_daemon_channel_late_replies_total{kind}`, read from the hub's
    /// registry: process-wide, so tests compare before and after.
    fn late_replies(kind: &str) -> u64 {
        ah_hub_metrics::hub()
            .daemon_channel_late_replies_total
            .get(&[kind])
            .map_or(0, |counter| counter.get())
    }

    /// The request the origin was sent, with its id.
    async fn next_request(opened: &mut OpenedChannel) -> DaemonChannelRequest {
        tokio::time::timeout(Duration::from_secs(10), opened.requests.recv())
            .await
            .expect("the hub asks the origin")
            .expect("the stream stays open")
    }

    /// hub-perf-ingest's issue (2026-12-08): an origin's answer that came
    /// after the hub stopped waiting vanished. It is now logged at INFO as
    /// `daemon_channel_late_reply`, with the request id, the origin device,
    /// the request's kind and session, the answer's status and how late it
    /// was, and counted by kind; the give-up line names the request id too.
    /// Real time: about 5 s, the panel read's wait.
    #[tokio::test(flavor = "current_thread")]
    async fn a_reply_after_the_give_up_is_logged_and_counted() {
        let log = TestLog::new("late-reply");
        let channels = Arc::new(DaemonChannels::default());
        let mut opened = channels.open("org", "device-a");
        let before = late_replies("files");
        let asking = {
            let channels = Arc::clone(&channels);
            tokio::spawn(async move {
                channels
                    .request_files(
                        "org",
                        "device-a",
                        "sess-1",
                        &ListSessionFilesQuery::default(),
                    )
                    .await
            })
        };
        let DaemonChannelRequest::Files { id, .. } = next_request(&mut opened).await else {
            panic!("expected the files request");
        };
        assert_eq!(asking.await.unwrap(), Err(ChannelError::NoAnswer));
        let gave_up = log.lines("WARN", "daemon_channel_request_failed");
        assert_eq!(gave_up.len(), 1, "{gave_up:#?}");
        assert!(
            gave_up[0].contains(&format!("request_id={id}")),
            "{}",
            gave_up[0]
        );

        // The origin answers anyway.
        let used = channels.answer_json(
            "org",
            "device-a",
            &id,
            DaemonDiffAnswer {
                status: 200,
                body: serde_json::json!({}),
            },
        );
        assert!(!used, "nobody waits for it any more");
        assert_eq!(late_replies("files"), before + 1);
        let late = log.lines("INFO", "daemon_channel_late_reply");
        assert_eq!(late.len(), 1, "{late:#?}");
        for field in [
            format!("request_id={id}"),
            "origin_device_id=device-a".to_string(),
            "session_id=sess-1".to_string(),
            "kind=\"files\"".to_string(),
            "status=200".to_string(),
            "late_ms=".to_string(),
        ] {
            assert!(late[0].contains(&field), "{field} missing: {}", late[0]);
        }

        // Another origin cannot pass off an answer as this one's late reply.
        assert!(!channels.answer_json(
            "org",
            "device-b",
            &id,
            DaemonDiffAnswer {
                status: 200,
                body: serde_json::json!({}),
            },
        ));
        assert_eq!(late_replies("files"), before + 1);
    }

    /// A request whose origin's stream drops is answered at once, not when
    /// its wait runs out: nothing can answer it any more.
    #[tokio::test]
    async fn a_dropped_stream_fails_the_requests_it_was_sent() {
        let channels = Arc::new(DaemonChannels::default());
        let mut opened = channels.open("org", "dev");
        let started = tokio::time::Instant::now();
        let asking = {
            let channels = Arc::clone(&channels);
            tokio::spawn(async move {
                channels
                    .request_logs(
                        "org",
                        "dev",
                        "s",
                        &LogQuery {
                            tail: None,
                            level: None,
                            since: None,
                        },
                    )
                    .await
            })
        };
        let _request = next_request(&mut opened).await;
        drop(opened);
        assert_eq!(asking.await.unwrap(), Err(ChannelError::NoAnswer));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "waited {:?} for a stream that was gone",
            started.elapsed()
        );
    }

    fn prompt_request(operation_id: &str) -> SessionPromptRequest {
        SessionPromptRequest {
            prompt: "hello".to_string(),
            from: None,
            operation_id: Some(operation_id.to_string()),
        }
    }

    /// The async prompt route (API.md § Send Prompt, "A direct session",
    /// approved 2026-12-09): a prompt its origin has not answered within
    /// [`PROMPT_RELAY_WAIT`] is relayed; the origin's answer, whenever it
    /// comes, is kept against the operation and published as a
    /// `prompt_delivery`, and counted as a late reply. Real time: about 5 s.
    #[tokio::test]
    async fn an_unanswered_prompt_is_relayed_and_its_late_answer_kept_and_published() {
        let channels = Arc::new(DaemonChannels::default());
        let mut opened = channels.open("org", "dev");
        let mut deliveries = channels.subscribe_prompt_deliveries();
        let before = late_replies("prompt");
        let started = tokio::time::Instant::now();
        let asking = {
            let channels = Arc::clone(&channels);
            tokio::spawn(async move {
                channels
                    .request_prompt_relayed("org", "dev", "sess-1", prompt_request("op-1"))
                    .await
            })
        };
        let DaemonChannelRequest::Prompt { id, .. } = next_request(&mut opened).await else {
            panic!("expected the prompt request");
        };
        let outcome = asking.await.unwrap();
        assert_eq!(outcome, Ok(PromptRelay::Relayed));
        let waited = started.elapsed();
        assert!(
            waited >= PROMPT_RELAY_WAIT && waited < PROMPT_RELAY_WAIT + Duration::from_secs(3),
            "relayed after {waited:?}"
        );
        assert_eq!(
            channels.recorded_prompt_answer("org", "sess-1", "op-1"),
            None
        );

        let answer = DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({"sessionId": "sess-1", "accepted": true, "operationId": "op-1"}),
        };
        assert!(
            channels.answer_json("org", "dev", &id, answer.clone()),
            "a relayed prompt's late answer is used"
        );
        assert_eq!(late_replies("prompt"), before + 1);
        assert_eq!(
            channels.recorded_prompt_answer("org", "sess-1", "op-1"),
            Some(answer.clone())
        );
        assert_eq!(
            channels.recorded_prompt_answer("other-org", "sess-1", "op-1"),
            None,
            "kept per organization"
        );
        let published = tokio::time::timeout(Duration::from_secs(2), deliveries.recv())
            .await
            .expect("published")
            .expect("a delivery");
        assert_eq!(published.org_id, "org");
        assert_eq!(published.delivery.session_id, "sess-1");
        assert_eq!(published.delivery.operation_id, "op-1");
        assert_eq!(published.delivery.status, 200);
        assert_eq!(published.delivery.answer, Some(answer.body));
        assert_eq!(published.delivery.code, None);
    }

    /// A prompt answered within the window is answered, as before; one whose
    /// stream drops within it is `NoAnswer` at once; one whose stream drops
    /// after it was relayed is published as `origin_no_answer`, so a client
    /// following the session learns it will hear nothing more.
    #[tokio::test]
    async fn a_relayed_prompt_whose_stream_drops_is_published_as_unanswered() {
        let channels = Arc::new(DaemonChannels::default());

        // Answered in time.
        let mut opened = channels.open("org", "dev");
        let asking = {
            let channels = Arc::clone(&channels);
            tokio::spawn(async move {
                channels
                    .request_prompt_relayed("org", "dev", "s", prompt_request("op-fast"))
                    .await
            })
        };
        let DaemonChannelRequest::Prompt { id, .. } = next_request(&mut opened).await else {
            panic!("expected the prompt request");
        };
        let answer = DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({"accepted": true}),
        };
        assert!(channels.answer_json("org", "dev", &id, answer.clone()));
        assert_eq!(asking.await.unwrap(), Ok(PromptRelay::Answered(answer)));

        // Dropped within the window.
        let started = tokio::time::Instant::now();
        let asking = {
            let channels = Arc::clone(&channels);
            tokio::spawn(async move {
                channels
                    .request_prompt_relayed("org", "dev", "s", prompt_request("op-dropped"))
                    .await
            })
        };
        let _ = next_request(&mut opened).await;
        drop(opened);
        assert_eq!(asking.await.unwrap(), Err(ChannelError::NoAnswer));
        assert!(started.elapsed() < Duration::from_secs(3));

        // Dropped after the relay.
        let mut opened = channels.open("org", "dev");
        let mut deliveries = channels.subscribe_prompt_deliveries();
        let asking = {
            let channels = Arc::clone(&channels);
            tokio::spawn(async move {
                channels
                    .request_prompt_relayed("org", "dev", "s", prompt_request("op-relayed"))
                    .await
            })
        };
        let _ = next_request(&mut opened).await;
        assert_eq!(asking.await.unwrap(), Ok(PromptRelay::Relayed));
        drop(opened);
        let published = tokio::time::timeout(Duration::from_secs(2), deliveries.recv())
            .await
            .expect("published")
            .expect("a delivery");
        assert_eq!(published.delivery.operation_id, "op-relayed");
        assert_eq!(published.delivery.code.as_deref(), Some("origin_no_answer"));
        assert_eq!(published.delivery.answer, None);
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
