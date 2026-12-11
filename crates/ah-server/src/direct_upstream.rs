// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local daemon's sessions, registered with and streamed to every
//! connected server over the daemon's one connection per server
//! (`specs/Auto-Daemonization.md` § Authoritative Requirements AD-AREQ1 to
//! AD-AREQ5, § Daemon as local proxy items 1, 5 and 6, § AHR streaming
//! upstream; milestone M20 of the Self-Hosted-Fleet milestones).
//!
//! Every session that registers on the daemon's `task_manager_sock` — a
//! direct launch such as `ah claude …` included — becomes **owed** to each
//! enabled `[servers.<name>]` entry of the daemon's upstream connection pool
//! ([`crate::server_pool`]), an entry added while the session runs included.
//! For each server a worker pays what is owed, over that server's pooled
//! connection, whenever the connection is live:
//!
//! 1. it registers the session (`PUT /api/v1/sessions/{id}/direct`, naming
//!    this machine's device id) once per connection and again whenever its
//!    status changes — the agent, the times and the status, nothing else;
//! 2. it uploads the session's local `events.ahr`, record by record, from the
//!    server's last acknowledged record (`recording/append`): the record's
//!    ordinal is its sequence number, so the server keeps every record exactly
//!    once and in order however often a batch is resent;
//! 3. once the session has ended and every record is acknowledged, it
//!    finalizes the recording.
//!
//! What is owed is persisted beside the recording
//! (`<recordings>/<id>/upstream/<server>.json`: the acknowledged record count
//! and whether the recording was finalized or given up), so a daemon restart
//! resumes where it stopped, and a session that started or ended while a
//! server was down is paid when it is back (AD-AREQ2, AD-AREQ3).
//!
//! The local write never waits for any of this: the aggregator only marks a
//! session as owed and wakes the workers (AD-AREQ4). Each server has its own
//! worker, so one server's outage delays nothing that goes to another
//! (AD-AREQ5).
//!
//! An append's or a finalize's `404` means the server does not know the
//! session (it lost the registration, or a cutover has not brought it over;
//! FHA-M5): it re-registers the session and re-uploads from the first record,
//! spaced by a backoff of the session's own, for as long as the run of losses
//! lasts no longer than the cutover window
//! ([`DirectUpstreamConfig::cutover_buffer`], `[hub] cutover-buffer`). A run
//! that outlasts it stops the session's upload to that server visibly: an
//! error log and the `<events.ahr>.upload-stopped` marker; the records stay in
//! `events.ahr`. The stop lasts until the daemon starts again, which tries the
//! session again from the outbox's acknowledged record and removes the marker
//! once the server accepts it. A `401` is this device's own credential: it is
//! retried without a limit, logged at WARN at most every ten minutes. Every
//! other refusal (`4xx`) is one of the classes of `refusal_of`: permanent
//! (a `403`, a registration's `409` or rule `400`), transient (`408`, `425`,
//! `429`, `413`) or bounded (anything else, 3 times per connection).
//! An answer that
//! the server **deleted** the session (`410 Gone`, code `session_deleted`, to
//! a registration, an append or a finalize) ends that session's replication
//! to that server for good: it is never registered there again, since that is
//! what would bring a deleted session back (`specs/Session-Activity-States.md`
//! § Abandoning a session is deleting it). The local copy is kept.
//! Transport failures, `5xx` and a credential that cannot be had are retried
//! without a limit.
//!
//! The same workers also hold each server's **reverse stream**
//! (`GET /api/v1/daemon-channel`): the server sends attach, diff, logs and
//! file requests for this machine's sessions down it, and the daemon serves
//! them from its own copy of the session ([`LocalSessions`]), enforcing
//! read-only itself.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_connectivity::control_messages::{AttachErr, AttachOk, ControlMessage};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_recorder::format::Record;

use crate::dashboards::DashboardRefusal;
use crate::recording_tail::RecordingTail;
use crate::session_adoption::RecordedLifecycle;
use ah_core::dashboard_wire::{DeliverOutcome, ViewerIntent};
use ah_domain_types::session_handle::SessionName;
use ah_rest_api_contract::{
    DAEMON_ATTACH_STREAM_CONTENT_TYPE, DAEMON_CHANNEL_HELLO_EVENT, DAEMON_CHANNEL_PATH,
    DAEMON_CHANNEL_REQUEST_EVENT, DAEMON_FILE_CONTENT_MAX_BYTES, DIRECT_SESSION_ORIGIN_HEADER,
    DaemonChannelHello, DaemonDiffAnswer, DaemonFileContent, DirectSessionRegistration,
    ListSessionFilesQuery, ListSessionFsSnapshotsQuery, LogQuery, RecordingAppendRequest,
    RecordingFinalizeRequest, SessionFileDiffQuery, SessionFileQuery, SessionPromptRequest,
    SessionStatus,
};
use ah_rest_client::event_stream::SseItem;
use ah_rest_client::{RestClient, RestClientError};
use ah_rest_server::daemon_channel::{DaemonChannelRequest, frame_attach_answer};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};

use crate::open_streams::{OpenStreams, UpstreamStreamKind};
use crate::server_pool::{ConnectionState, ServerConnectionPool};
use crate::upload_refusal::{Failure, RefusalStreak, Refused, UploadStopped, classify_failure};

/// What the daemon knows about one of its sessions, and how it reaches the
/// session's terminal and workspace. Implemented over the daemon's own REST
/// state ([`AppStateLocalSessions`]); tests substitute their own.
#[async_trait::async_trait]
pub trait LocalSessions: Send + Sync {
    /// The session's identity (agent, version, model, this machine's name,
    /// description), status and times, as this machine sees them. `None` when
    /// the daemon does not know the session. What is sent is this through
    /// [`DirectSessionRegistration::sanitized`].
    async fn describe(&self, session_id: &str) -> Option<DirectSessionRegistration>;

    /// The session's diff: the status and body this machine's own
    /// `GET /api/v1/sessions/{id}/diff` answers.
    async fn diff(&self, session_id: &str) -> DaemonDiffAnswer;

    /// The session's logs for `query`: the status and body this machine's own
    /// `GET /api/v1/sessions/{id}/logs` answers — its terminal output, for an
    /// interactive agent. Asked for, never uploaded.
    async fn logs(&self, session_id: &str, query: &LogQuery) -> DaemonDiffAnswer;

    /// The session's roster and live attachments: the status and body this
    /// machine's own `GET /api/v1/sessions/{id}/participants` answers. The
    /// default serves none.
    async fn participants(&self, _session_id: &str) -> DaemonDiffAnswer {
        not_served()
    }

    /// The session's filesystem snapshots for `query`: the status and body this
    /// machine's own `GET /api/v1/sessions/{id}/fs-snapshots` answers. The
    /// default serves none.
    async fn fs_snapshots(
        &self,
        _session_id: &str,
        _query: &ListSessionFsSnapshotsQuery,
    ) -> DaemonDiffAnswer {
        not_served()
    }

    /// This machine's prompt status changes as they happen
    /// (`SessionStore::subscribe_prompt_status_changes`), so a server that
    /// relayed a prompt here learns when it was delivered or processed after
    /// it was answered. `None` (the default) tells nothing.
    fn prompt_status_changes(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<ah_rest_server::models::PromptStatusChange>> {
        None
    }

    /// Deliver `request` to the session, a message a server relays: the
    /// status and body this machine's own `POST /api/v1/sessions/{id}/prompt`
    /// answers it with for a local caller that presents no credential. The
    /// default serves none.
    async fn prompt(&self, _session_id: &str, _request: SessionPromptRequest) -> DaemonDiffAnswer {
        not_served()
    }

    /// Deliver the Manager decision `request` to the session, a decision a
    /// server relays: the status and body this machine's own
    /// `POST /api/v1/sessions/{id}/manager-decision` answers it with for a
    /// local caller that presents no credential, which makes the claim, wait
    /// and consent checks here and never relays it further. The default
    /// serves none.
    async fn manager_decision(
        &self,
        _session_id: &str,
        _request: ah_rest_api_contract::ManagerDecisionDelivery,
    ) -> DaemonDiffAnswer {
        not_served()
    }

    /// Send a person's decision on a sudo or egress request the session's
    /// launcher parked down to its recorder, as this machine's own decision
    /// route does (the `gateDecision` request). The default serves none.
    async fn gate_decision(
        &self,
        _session_id: &str,
        _decision: ah_rest_server::daemon_channel::GateDecisionRelay,
    ) -> DaemonDiffAnswer {
        not_served()
    }

    /// Deliver the decided `intent` to the live viewers of the session through
    /// this machine's viewer registry, a delivery a server relays (the
    /// `viewerIntent` request). The default serves none.
    async fn viewer_intent(&self, _session_id: &str, _intent: ViewerIntent) -> DaemonDiffAnswer {
        not_served()
    }

    /// Claim, or renew, the item `item_id` of the session for `claimant`, a
    /// claim a server relays: the status and body this machine's own
    /// `POST /api/v1/inbox/items/{itemId}/claim` answers it with for a local
    /// caller that presents no credential, taken in this machine's own
    /// claims and never relayed further. The default serves none.
    async fn claim_item(
        &self,
        _session_id: &str,
        _item_id: &str,
        _claimant: &str,
    ) -> DaemonDiffAnswer {
        not_served()
    }

    /// Release `claimant`'s claim on the item `item_id` of the session, a
    /// release a server relays, answered as this machine's own
    /// `DELETE /api/v1/inbox/items/{itemId}/claim` answers it. The default
    /// serves none.
    async fn release_claim(
        &self,
        _session_id: &str,
        _item_id: &str,
        _claimant: &str,
    ) -> DaemonDiffAnswer {
        not_served()
    }

    /// Stop the Manager's activity on the item `item_id` of the session, a
    /// stop a server relays for the user: the status and body this machine's
    /// own `POST /api/v1/inbox/items/{itemId}/stop-manager` answers it with
    /// for a local caller that presents no credential, in this machine's own
    /// claims, never relayed further. The default serves none.
    async fn stop_manager(&self, _session_id: &str, _item_id: &str) -> DaemonDiffAnswer {
        not_served()
    }

    /// List an attachment a server relays among the session's attachments,
    /// for as long as the returned guard lives. The default lists nothing.
    fn relayed_attachment(
        &self,
        _session_id: &str,
        _read_write: bool,
    ) -> Option<ah_rest_server::session_presence::AttachmentGuard> {
        None
    }

    /// The session's changed files for `query`: the status and body this
    /// machine's own `GET /api/v1/sessions/{id}/files` answers. Like the diff,
    /// measured from the launch baseline only this machine holds.
    async fn files(&self, session_id: &str, query: &ListSessionFilesQuery) -> DaemonDiffAnswer;

    /// One changed file's metadata: what `GET /api/v1/sessions/{id}/files/{path}`
    /// answers here.
    async fn file_metadata(
        &self,
        session_id: &str,
        path: &str,
        query: &SessionFileQuery,
    ) -> DaemonDiffAnswer;

    /// One file's raw content: what `GET
    /// /api/v1/sessions/{id}/files/content/{path}` serves here, as a
    /// [`DaemonFileContent`] (base64) when it succeeds.
    async fn file_content(
        &self,
        session_id: &str,
        path: &str,
        query: &SessionFileQuery,
    ) -> DaemonDiffAnswer;

    /// One file's diff: what `GET /api/v1/sessions/{id}/diff/{path}` answers
    /// here.
    async fn file_diff(
        &self,
        session_id: &str,
        path: &str,
        query: &SessionFileDiffQuery,
    ) -> DaemonDiffAnswer;

    /// The session's terminal: its backlog and its live frames.
    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    >;

    /// [`Self::subscribe_pty`], with the backlog replaced by a screen snapshot
    /// of the session (`specs/REST-Service/API.md` § "Attach Session
    /// Terminal", backlog `screen`), and the count of `PtyData` bytes at the
    /// front of the live stream the snapshot already holds (output a
    /// reconnecting recorder is resending). The default has no terminal
    /// model and serves the retained frames.
    async fn subscribe_screen(
        &self,
        session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
            u64,
        ),
        String,
    > {
        self.subscribe_pty(session_id).await.map(|(backlog, live)| (backlog, live, 0))
    }

    /// Type into the session's terminal.
    async fn inject_bytes(&self, session_id: &str, bytes: &[u8]);

    /// Delete this machine's copy of the session, as its own
    /// `DELETE /api/v1/sessions/{id}` does but without telling a parent
    /// again: a server it uploads the session to deleted it (operator
    /// decision, 2026-11-12, `specs/Session-Activity-States.md` § How an
    /// execution ends, decision 6). `Ok` once this machine holds no copy,
    /// also when it held none. The default deletes nothing and fails, so the
    /// server's request stays unacknowledged and is asked again later.
    async fn delete_session(&self, _session_id: &str) -> Result<(), String> {
        Err("this daemon does not delete sessions".to_string())
    }

    /// Resize the session's terminal.
    async fn inject_resize(&self, session_id: &str, cols: u16, rows: u16);

    /// Take `name`, the name a server gave the session when it registered,
    /// as the session's name here (`specs/Session-Handles.md` SH-AREQ3), at
    /// most once per session: `Ok(true)` when the session now holds it,
    /// `Ok(false)` when it keeps its name by that rule (it has changed its
    /// name before) or this machine keeps no names. `Err` says why the name
    /// could not be taken (a live session here holds it, or the store
    /// failed); the caller logs it and the session keeps its name. The
    /// default keeps every name.
    async fn adopt_name(&self, _session_id: &str, _name: &SessionName) -> Result<bool, String> {
        Ok(false)
    }

    /// Write `digest`, a responsibility's standing entry a server sends, into
    /// the session's queue (`specs/Agent-Notification-Channel.md` ANC-AREQ3):
    /// the status and body of [`standing_digest_answer`] over this machine's
    /// notification store. Asked only for a session this machine sends that
    /// server. The default serves none.
    async fn standing_digest(
        &self,
        _session_id: &str,
        _digest: &ah_notification_routing::StandingDigest,
    ) -> DaemonDiffAnswer {
        not_served()
    }
}

/// Write a responsibility's standing entry a server sent
/// ([`DaemonChannelRequest::StandingDigest`]) into `session_id`'s queue in
/// `store`, this machine's notification store (the file the session's readers
/// drain), composing its text from the line's checked fields
/// ([`ah_notification_routing::apply_standing_digest`]). `200` with the
/// `outcome` (`appended`, `replaced`, `unchanged`, `retracted`,
/// `nothing_standing`) and the entry's `eventId`; `422` for a line whose
/// fields fail their checks; `500` when the queue fails. Nothing is reported
/// as delivered to the server: the digest stays pending there until the
/// holder acknowledges it.
pub async fn standing_digest_answer(
    store: &ah_notification_routing::NotificationStore,
    session_id: &str,
    digest: &ah_notification_routing::StandingDigest,
) -> DaemonDiffAnswer {
    use ah_notification_routing::{DutyError, StandingOutcome};
    let queue = ah_notification_routing::responsibility_duty_queue(store);
    let org_id = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let loggable = ah_rest_server::handlers::direct_sessions::loggable_id(session_id);
    match ah_notification_routing::apply_standing_digest(&queue, &org_id, session_id, digest).await
    {
        Ok(outcome) => {
            let (outcome, event_id) = match outcome {
                StandingOutcome::Appended(event) => ("appended", Some(event.id)),
                StandingOutcome::Replaced(event) => ("replaced", Some(event.id)),
                StandingOutcome::Unchanged(id) => ("unchanged", Some(id)),
                StandingOutcome::Retracted(id) => ("retracted", Some(id)),
                StandingOutcome::NothingStanding => ("nothing_standing", None),
            };
            info!(
                event = "standing_digest_applied",
                session_id = %loggable,
                outcome,
                unacknowledged = digest.unacknowledged,
                "a server's standing digest was written into the session's queue"
            );
            DaemonDiffAnswer {
                status: 200,
                body: serde_json::json!({ "outcome": outcome, "eventId": event_id }),
            }
        }
        Err(DutyError::Invalid(reason)) => {
            warn!(
                event = "standing_digest_refused",
                session_id = %loggable,
                reason = %reason,
                "refused a server's standing digest"
            );
            DaemonDiffAnswer {
                status: 422,
                body: serde_json::json!({ "code": "standing_digest_invalid", "message": reason }),
            }
        }
        Err(DutyError::Queue(error)) => {
            let reason = scrubbed(&error.to_string());
            warn!(
                event = "standing_digest_not_written",
                session_id = %loggable,
                reason = %reason,
                "a server's standing digest could not be written into the session's queue"
            );
            DaemonDiffAnswer {
                status: 500,
                body: serde_json::json!({ "code": "standing_digest_not_written", "message": reason }),
            }
        }
    }
}

/// Environment variable that makes a daemon of a `test-support` build hold
/// its machine's reverse stream even though its state and ACP socket are its
/// own (`specs/Auto-Daemonization.md` § Daemon as local proxy, "Only the
/// primary daemon holds it").
///
/// A test that stands up several machines on one host gives each its own
/// `AH_HOME` and `AH_SOCKET_DIR`, and each has its own device id; by the
/// production rule none of them is a primary daemon, so no server could reach
/// their sessions. This marks such a daemon primary on purpose. Any non-empty
/// value but `0` turns it on. Only a build with the
/// `test-daemon-primary-switch` feature reads it, and only `ah-cli`'s
/// dev-dependencies enable that feature, so a `cargo build` of the workspace,
/// a release and every package ignore it: the production rule is unchanged.
pub const TEST_DAEMON_IS_PRIMARY_ENV: &str = "AH_TEST_DAEMON_IS_PRIMARY";

/// Whether [`TEST_DAEMON_IS_PRIMARY_ENV`] marks this daemon primary: only in a
/// `test-daemon-primary-switch` build, and only when it is set to a value that
/// turns it on.
pub fn test_daemon_is_primary() -> bool {
    #[cfg(feature = "test-daemon-primary-switch")]
    {
        switch_is_on(std::env::var(TEST_DAEMON_IS_PRIMARY_ENV).ok().as_deref())
    }
    #[cfg(not(feature = "test-daemon-primary-switch"))]
    {
        false
    }
}

/// Whether a test switch's value turns it on: set, non-empty and not `0`.
#[cfg_attr(
    not(any(test, feature = "test-daemon-primary-switch")),
    allow(dead_code)
)]
fn switch_is_on(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.is_empty() && value != "0")
}

/// The answer of a [`LocalSessions`] that does not serve a request.
fn not_served() -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 404,
        body: serde_json::Value::Null,
    }
}

/// [`DirectUpstreamConfig::adoption_window`] in production. A live recorder's
/// control link is back within seconds of a daemon restart, before the start
/// stops anything; this is for an idle session whose event producer is the
/// only link back (it reconnects with its next event), and it bounds how long
/// a session whose recorder died with the previous daemon waits for its
/// recording to be finalized.
pub const DEFAULT_ADOPTION_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Tuning; [`Default`] is the production setting.
#[derive(Debug, Clone)]
pub struct DirectUpstreamConfig {
    /// How often a worker looks for owed work when nothing woke it.
    pub poll_interval: Duration,
    /// The most records one append carries.
    pub batch_records: usize,
    /// The most appends one pass sends for one session before it turns to
    /// the next (G1 f2). A session's whole backlog was once sent in one go,
    /// so a pass, and every session waiting behind it, lasted as long as the
    /// largest backlog: about 196 appends for 50,000 records, over an hour
    /// at a slow hub's 24 s per request. A capped session goes on in the
    /// next pass, which then starts without waiting for the poll.
    pub upload_batches_per_pass: usize,
    /// The longest a prompt relayed down the reverse stream waits for its
    /// delivery before its answer goes back (G1 f4): past it, the server is
    /// told the prompt is still being delivered (`delivery_uncertain`,
    /// `originQueued`), and the delivery goes on. Under the server's own
    /// 30 s wait for an answer, with room to spare.
    pub relayed_prompt_answer_budget: Duration,
    /// The most relayed prompts this daemon delivers at once (G1 f4); one
    /// more is refused `429 origin_busy` with nothing started.
    pub relayed_prompts_max_in_flight: usize,
    /// How long a run of `404` answers to a session's appends and finalizes
    /// (the server lost it) is retried, re-registering the session each time,
    /// before its upload to the server stops (`[hub] cutover-buffer`,
    /// [`crate::upload_refusal::DEFAULT_CUTOVER_BUFFER`]).
    pub cutover_buffer: Duration,
    /// The first wait before a session the server lost (an append's or a
    /// finalize's `404`) is registered and resent again; each further loss
    /// doubles it, up to [`Self::max_reregistration_backoff`]. Each
    /// re-registration resends the whole recording, so it is spaced apart
    /// from the ordinary retry backoff: a cutover's many daemons resending
    /// every recording every few seconds would load the new hub
    /// (observability-mgr, FHA-M5).
    pub reregistration_backoff: Duration,
    /// The longest wait between re-registrations of one session.
    pub max_reregistration_backoff: Duration,
    /// The longest one request to a server may take.
    pub request_timeout: Duration,
    /// The longest the reverse stream may stay silent (the server sends a
    /// keep-alive every 15 s) before it is reopened.
    pub channel_idle_timeout: Duration,
    /// The longest the delay between failed passes grows to.
    pub max_backoff: Duration,
    /// Whether this daemon holds the machine's reverse stream on each server.
    /// A server keeps one reverse stream per device, a newer one replacing the
    /// older, so only the machine's primary daemon may hold it (see the
    /// runtime's `holds_reverse_stream`).
    pub reverse_stream: bool,
    /// How long after a daemon's start stopped a session its recorder had not
    /// reconnected to (`crate::session_adoption`) the recording stays
    /// unfinalized, so the recorder can still return and the session run
    /// again on the server. A finalized recording is complete
    /// (`recording/finalize`): the server takes no more of it.
    pub adoption_window: Duration,
    /// The daemon every registration names (`specs/Fleet-Observability.md`
    /// D6): its version, commit and instance. The runtime fills it in;
    /// [`Default`] names nothing.
    pub daemon: ah_rest_api_contract::DirectSessionDaemon,
}

impl Default for DirectUpstreamConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_millis(500),
            batch_records: 256,
            upload_batches_per_pass: 4,
            relayed_prompt_answer_budget: Duration::from_secs(10),
            relayed_prompts_max_in_flight: 64,
            cutover_buffer: crate::upload_refusal::DEFAULT_CUTOVER_BUFFER,
            reregistration_backoff: Duration::from_secs(1),
            max_reregistration_backoff: Duration::from_secs(5 * 60),
            request_timeout: Duration::from_secs(30),
            channel_idle_timeout: Duration::from_secs(45),
            max_backoff: Duration::from_secs(30),
            reverse_stream: true,
            adoption_window: DEFAULT_ADOPTION_WINDOW,
            daemon: ah_rest_api_contract::DirectSessionDaemon::default(),
        }
    }
}

/// What one session owes one server, as persisted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxState {
    /// Records of the local `events.ahr` the server has acknowledged.
    pub acked: u64,
    /// The recording is finalized on the server: nothing more is owed.
    pub finalized: bool,
    /// Why the upload to this server was given up, if it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abandoned: Option<String>,
    /// How many times the session was registered again after the server
    /// answered that it did not know it.
    #[serde(default)]
    pub reregistrations: u32,
    /// The server has accepted the session's registration at least once.
    /// Until then the session is unknown there: a reference to it on that
    /// server answers `404`, so the daemon reports it as unregistered there.
    /// An outbox written before this field existed reads as `false`; one with
    /// an acknowledged record was registered all the same
    /// ([`OutboxState::is_registered`]).
    #[serde(default)]
    pub registered: bool,
    /// An upload given up because the server's acknowledged number did not
    /// match the finalize's ([`FINALIZE_SEQ_MISMATCH`]) was taken up again
    /// once, at a daemon start ((b) B4): it is never taken up again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rearmed: bool,
}

/// The reason a finalize is refused when the server holds another number of
/// records than the daemon's finalize names (the `409` body's `error`).
const FINALIZE_SEQ_MISMATCH: &str = "final_event_seq does not match server acknowledged_seq";

impl OutboxState {
    fn settled(&self) -> bool {
        self.finalized || self.abandoned.is_some()
    }

    /// The server has accepted the session's registration: this outbox says
    /// so, or the server acknowledged a record of it, which it does only for
    /// a session it knows (an outbox from before [`OutboxState::registered`]).
    pub fn is_registered(&self) -> bool {
        self.registered || self.acked > 0
    }
}

fn encode_server_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn decode_server_name(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = encoded.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The persisted outbox of one session for one server.
pub fn outbox_path(recordings_dir: &Path, session_id: &str, server: &str) -> PathBuf {
    recordings_dir
        .join(session_id)
        .join("upstream")
        .join(format!("{}.json", encode_server_name(server)))
}

/// Read a session's outbox for `server`; `None` when nothing is owed to it.
pub fn read_outbox(recordings_dir: &Path, session_id: &str, server: &str) -> Option<OutboxState> {
    let raw = std::fs::read(outbox_path(recordings_dir, session_id, server)).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// The servers (catalog names) that **hold** `session_id`: those its outbox
/// says acknowledged at least one of its records and did not give it up (a
/// refused or deleted session is not held). Read from the outboxes the
/// upload already keeps, so it survives a restart. The periodic badge
/// detector delivers a request's merge observation only to these
/// (`specs/Public-Telemetry-Badges.md` §2 item 2, D6). Sorted; empty when
/// the session was streamed nowhere or its id is not a safe path component.
pub fn servers_holding(recordings_dir: &Path, session_id: &str) -> Vec<String> {
    if !ah_rest_server::ahr_events::is_safe_session_id_component(session_id) {
        return Vec::new();
    }
    let Ok(outboxes) = std::fs::read_dir(recordings_dir.join(session_id).join("upstream")) else {
        return Vec::new();
    };
    let mut servers: Vec<String> = outboxes
        .flatten()
        .filter_map(|outbox| {
            let name = outbox.file_name();
            let server = decode_server_name(name.to_str()?.strip_suffix(".json")?)?;
            read_outbox(recordings_dir, session_id, &server)
                .filter(|state| state.acked >= 1 && state.abandoned.is_none())
                .map(|_| server)
        })
        .collect();
    servers.sort();
    servers.dedup();
    servers
}

/// The servers (catalog names) that still owe `session_id` its registration:
/// those whose outbox for it is neither settled nor registered
/// ([`OutboxState::is_registered`]). A reference to the session on one of
/// them answers `404` until the daemon's next pass registers it there. Read
/// from the outboxes, so it survives a restart. Sorted; empty when the id is
/// not a safe path component or nothing is owed.
pub fn servers_not_registered(recordings_dir: &Path, session_id: &str) -> Vec<String> {
    if !ah_rest_server::ahr_events::is_safe_session_id_component(session_id) {
        return Vec::new();
    }
    let Ok(outboxes) = std::fs::read_dir(recordings_dir.join(session_id).join("upstream")) else {
        return Vec::new();
    };
    let mut servers: Vec<String> = outboxes
        .flatten()
        .filter_map(|outbox| {
            let name = outbox.file_name();
            let server = decode_server_name(name.to_str()?.strip_suffix(".json")?)?;
            read_outbox(recordings_dir, session_id, &server)
                .filter(|state| !state.settled() && !state.is_registered())
                .map(|_| server)
        })
        .collect();
    servers.sort();
    servers.dedup();
    servers
}

fn write_outbox(
    recordings_dir: &Path,
    session_id: &str,
    server: &str,
    state: &OutboxState,
) -> std::io::Result<()> {
    let path = outbox_path(recordings_dir, session_id, server);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        serde_json::to_vec(state).map_err(std::io::Error::other)?,
    )?;
    std::fs::rename(&tmp, &path)
}

/// Create an empty outbox unless one exists. Returns whether one was created.
fn ensure_outbox(recordings_dir: &Path, session_id: &str, server: &str) -> std::io::Result<bool> {
    if outbox_path(recordings_dir, session_id, server).exists() {
        return Ok(false);
    }
    write_outbox(recordings_dir, session_id, server, &OutboxState::default())?;
    Ok(true)
}

/// Take up again, once, an upload given up because the server refused its
/// finalize for holding another number of records ([`FINALIZE_SEQ_MISMATCH`]):
/// before (b) B4 no finalize recovered from it. Whether `state` was changed.
fn rearm_finalize_mismatch(state: &mut OutboxState) -> bool {
    let given_up_on_mismatch = state.abandoned.as_deref().is_some_and(|reason| {
        reason.starts_with("finalize refused") && reason.contains(FINALIZE_SEQ_MISMATCH)
    });
    if !given_up_on_mismatch || state.rearmed || state.finalized {
        return false;
    }
    state.abandoned = None;
    state.rearmed = true;
    true
}

/// Every `(session, server)` with an outbox under `recordings_dir` that still
/// owes something; an upload given up on a finalize's count mismatch is
/// taken up again once ([`rearm_finalize_mismatch`]).
fn scan_owed(recordings_dir: &Path) -> Vec<(String, String)> {
    let mut owed = Vec::new();
    let Ok(sessions) = std::fs::read_dir(recordings_dir) else {
        return owed;
    };
    for session in sessions.flatten() {
        let Some(session_id) = session.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(outboxes) = std::fs::read_dir(session.path().join("upstream")) else {
            continue;
        };
        for outbox in outboxes.flatten() {
            let name = outbox.file_name();
            let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            let Some(server) = decode_server_name(stem) else {
                continue;
            };
            let Some(mut state) = read_outbox(recordings_dir, &session_id, &server) else {
                continue;
            };
            if rearm_finalize_mismatch(&mut state) {
                // Taken up again once ((b) B4): the finalize recovers from
                // the server's number now.
                match write_outbox(recordings_dir, &session_id, &server, &state) {
                    Ok(()) => info!(
                        event = "upstream_session_rearmed",
                        session_id = %session_id,
                        server = %server,
                        acked = state.acked,
                        "an upload given up on a finalize the server's count refused is taken up again once"
                    ),
                    Err(error) => {
                        warn!(session_id = %session_id, server = %server, error = %error, "cannot persist the upload state");
                        continue;
                    }
                }
            }
            if !state.settled() {
                owed.push((session_id.clone(), server));
            }
        }
    }
    owed
}

struct Inner {
    pool: ServerConnectionPool,
    recordings_dir: PathBuf,
    /// This machine's device id, the origin of its sessions; set once
    /// resolved. Nothing is sent before it is.
    device_id: std::sync::OnceLock<String>,
    local: Arc<dyn LocalSessions>,
    config: DirectUpstreamConfig,
    /// Wakes the upload workers ([`Inner::wake_workers`]), with `wakes`.
    wake: Notify,
    /// How many times the workers were woken. [`Notify::notify_waiters`]
    /// stores no permit, so a wake while a worker is in its upload pass would
    /// otherwise reach it only at its next poll; the worker compares this
    /// count before it waits instead (HHP-M5).
    wakes: std::sync::atomic::AtomicU64,
    /// How many times a session became owed ([`DirectUpstream::session_started`]).
    /// Unlike `wakes`, which every recorded event bumps, this changes only
    /// when a session is newly owed: an upload checks it between its
    /// appends and gives way, so the new session is registered before the
    /// rest of the backlog (G1 f2).
    owed: std::sync::atomic::AtomicU64,
    /// When each (session, server) pair became owed and the server has not
    /// accepted the session's registration yet: the first accepted one logs
    /// the wait (`upstream_session_owed_registered`).
    owed_at: Mutex<HashMap<(String, String), Instant>>,
    /// The prompts relayed down the reverse streams still being delivered
    /// (G1 f4).
    relayed_prompts: Arc<RelayedPrompts>,
    /// Sessions that may owe something to some server.
    tracked: Mutex<BTreeSet<String>>,
    /// Sessions whose recorder is connected now.
    live: Mutex<HashSet<String>>,
    /// One upload worker per catalog name.
    workers: Mutex<BTreeMap<String, JoinHandle<()>>>,
    /// One reverse-stream worker per server, held by the server's first name
    /// (see [`reverse_stream_names`]).
    channels: Mutex<BTreeMap<String, JoinHandle<()>>>,
    /// Which catalog entry holds the reverse stream to each hub ([`HubsHeld`]).
    hubs_held: HubsHeld,
    supervisor: Mutex<Option<JoinHandle<()>>>,
    /// Per server name, its current run of `401` answers.
    unauthorized: Mutex<BTreeMap<String, UnauthorizedRun>>,
}

impl Inner {
    /// Wake every server's upload worker: one waiting now at once, one in
    /// its upload pass when that pass ends ([`run_upload_worker`]). One
    /// `Notify` serves all the workers, so `notify_one` (which keeps a
    /// permit) would wake only one of them.
    fn wake_workers(&self) {
        self.wakes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.wake.notify_waiters();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let workers = self.workers.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, handle) in std::mem::take(workers) {
            handle.abort();
        }
        let channels = self.channels.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, handle) in std::mem::take(channels) {
            handle.abort();
        }
        if let Some(handle) = self
            .supervisor
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            handle.abort();
        }
    }
}

/// The daemon's sessions upstream (see the module docs). Cheap to clone.
#[derive(Clone)]
pub struct DirectUpstream {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for DirectUpstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectUpstream").finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl DirectUpstream {
    /// Start paying what the daemon's sessions owe every server of `pool`,
    /// beginning with what a previous daemon left owed under `recordings_dir`.
    ///
    /// Must be called within a Tokio runtime.
    pub fn start(
        pool: ServerConnectionPool,
        recordings_dir: PathBuf,
        device_id: String,
        local: Arc<dyn LocalSessions>,
        config: DirectUpstreamConfig,
    ) -> Self {
        let this = Self::new(pool, recordings_dir, local, config);
        let _ = this.inner.device_id.set(device_id);
        this
    }

    /// [`Self::start`] with the device id resolved by `resolve` on a blocking
    /// thread, so resolving it (it reads the configuration and the host's
    /// device identity) never delays the daemon's start. Until it is resolved
    /// nothing is sent; a resolution that fails is logged and nothing is ever
    /// sent.
    pub fn start_resolving_device_id(
        pool: ServerConnectionPool,
        recordings_dir: PathBuf,
        resolve: impl FnOnce() -> Result<String, String> + Send + 'static,
        local: Arc<dyn LocalSessions>,
        config: DirectUpstreamConfig,
    ) -> Self {
        let this = Self::new(pool, recordings_dir, local, config);
        let weak = Arc::downgrade(&this.inner);
        tokio::spawn(async move {
            match tokio::task::spawn_blocking(resolve).await {
                Ok(Ok(device_id)) => {
                    if let Some(inner) = weak.upgrade() {
                        let _ = inner.device_id.set(device_id);
                        inner.wake_workers();
                    }
                }
                Ok(Err(err)) => warn!(
                    error = %err,
                    "no device id for this machine; its sessions are not registered with connected servers"
                ),
                Err(err) => warn!(error = %err, "resolving this machine's device id failed"),
            }
        });
        this
    }

    fn new(
        pool: ServerConnectionPool,
        recordings_dir: PathBuf,
        local: Arc<dyn LocalSessions>,
        config: DirectUpstreamConfig,
    ) -> Self {
        let relayed_prompts = Arc::new(RelayedPrompts::new(
            config.relayed_prompt_answer_budget,
            config.relayed_prompts_max_in_flight,
        ));
        // A relayed prompt's later progress goes to the server that relayed
        // it; the forwarder ends with this upstream.
        if let Some(changes) = local.prompt_status_changes() {
            tokio::spawn(forward_prompt_status(
                Arc::downgrade(&relayed_prompts),
                changes,
            ));
        }
        let this = Self {
            inner: Arc::new(Inner {
                pool,
                recordings_dir,
                device_id: std::sync::OnceLock::new(),
                local,
                config,
                wake: Notify::new(),
                wakes: std::sync::atomic::AtomicU64::new(0),
                owed: std::sync::atomic::AtomicU64::new(0),
                owed_at: Mutex::new(HashMap::new()),
                relayed_prompts,
                tracked: Mutex::new(BTreeSet::new()),
                live: Mutex::new(HashSet::new()),
                workers: Mutex::new(BTreeMap::new()),
                channels: Mutex::new(BTreeMap::new()),
                hubs_held: HubsHeld::default(),
                supervisor: Mutex::new(None),
                unauthorized: Mutex::new(BTreeMap::new()),
            }),
        };
        // What a previous daemon left owed, read off the startup path.
        let weak = Arc::downgrade(&this.inner);
        let recordings_dir = this.inner.recordings_dir.clone();
        tokio::spawn(async move {
            let Ok(owed) = tokio::task::spawn_blocking(move || scan_owed(&recordings_dir)).await
            else {
                return;
            };
            if let Some(inner) = weak.upgrade() {
                lock(&inner.tracked).extend(owed.into_iter().map(|(session_id, _)| session_id));
                inner.wake_workers();
            }
        });
        let weak = Arc::downgrade(&this.inner);
        let supervisor = tokio::spawn(supervise(weak));
        *lock(&this.inner.supervisor) = Some(supervisor);
        this
    }

    /// A session registered on the daemon: it is owed to every server the
    /// pool holds (connected or not). Never blocks on a server.
    pub fn session_started(&self, session_id: &str) {
        let servers = self.owe(session_id, true);
        // Where this session will be sent, as the pool stands now. A server
        // that joins while the session runs is owed it too, from then on: its
        // worker logs `upstream_session_owed_late`.
        match servers {
            None => info!(
                event = "upstream_session_owed",
                session_id = %session_id,
                servers = %"",
                "the session stays on this machine: no server is configured"
            ),
            Some(servers) => info!(
                event = "upstream_session_owed",
                session_id = %session_id,
                servers = %servers.join(","),
                "the session is owed to these servers"
            ),
        }
        self.inner.owed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.wake_workers();
    }

    /// The sessions the daemon's start-up reconciliation left running
    /// (G1 f1): owed to every server now, not only once each recorder
    /// registers again, which an idle session does with its next event. They
    /// are tracked but not live (no recorder is connected yet), so the upload
    /// worker registers them in its pass; a recorder that registers later
    /// makes the session live as [`Self::session_started`] does. Never blocks
    /// on a server.
    pub fn sessions_owed_at_start(&self, session_ids: &[String]) {
        if session_ids.is_empty() {
            return;
        }
        for session_id in session_ids {
            let servers = self.owe(session_id, false).unwrap_or_default();
            info!(
                event = "upstream_session_owed",
                session_id = %session_id,
                servers = %servers.join(","),
                reason = "start",
                "the session the daemon's start left running is owed to these servers"
            );
        }
        // One count per session, as `session_started` makes.
        self.inner.owed.fetch_add(
            session_ids.len() as u64,
            std::sync::atomic::Ordering::SeqCst,
        );
        self.inner.wake_workers();
    }

    /// Owe `session_id` to every server the pool holds: write its outboxes,
    /// track it, and note when each server became owed it. With `live`, the
    /// session also becomes live, under the same hold of `live` as the
    /// outboxes are written, so a server's worker never sees it live without
    /// the outbox (see `owed_outbox`). `None` when no server is configured;
    /// otherwise the servers whose outbox was written.
    fn owe(&self, session_id: &str, live: bool) -> Option<Vec<String>> {
        let mut servers: Vec<String> =
            self.inner.pool.status().into_iter().map(|status| status.name).collect();
        servers.sort();
        let configured = !servers.is_empty();
        let mut live_sessions = lock(&self.inner.live);
        if live {
            live_sessions.insert(session_id.to_string());
        }
        // Only a server whose outbox was written is owed the session.
        servers.retain(|server| {
            match ensure_outbox(&self.inner.recordings_dir, session_id, server) {
                Ok(_) => true,
                Err(err) => {
                    warn!(
                        event = "upstream_session_outbox_unwritable",
                        session_id = %session_id,
                        server = %server,
                        error = %err,
                        "cannot record that the session is owed to the server, so it is not sent there"
                    );
                    false
                }
            }
        });
        drop(live_sessions);
        {
            let now = Instant::now();
            let mut owed_at = lock(&self.inner.owed_at);
            for server in &servers {
                owed_at.entry((session_id.to_string(), server.clone())).or_insert(now);
            }
        }
        lock(&self.inner.tracked).insert(session_id.to_string());
        configured.then_some(servers)
    }

    /// How many times a session became owed since the start
    /// ([`Self::session_started`], [`Self::sessions_owed_at_start`]).
    pub fn sessions_owed(&self) -> u64 {
        self.inner.owed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many relayed prompts are being delivered now (G1 f4).
    pub fn relayed_prompts_in_flight(&self) -> usize {
        self.inner.relayed_prompts.len()
    }

    /// The session's recording grew.
    pub fn events_written(&self, _session_id: &str) {
        self.inner.wake_workers();
    }

    /// The session's recorder disconnected.
    pub fn session_disconnected(&self, session_id: &str) {
        lock(&self.inner.live).remove(session_id);
        self.inner.wake_workers();
    }

    /// Stop every worker.
    pub fn shutdown(&self) {
        for (_, handle) in std::mem::take(&mut *lock(&self.inner.workers)) {
            handle.abort();
        }
        for (_, handle) in std::mem::take(&mut *lock(&self.inner.channels)) {
            handle.abort();
        }
        if let Some(handle) = lock(&self.inner.supervisor).take() {
            handle.abort();
        }
    }
}

/// Keep one upload worker per catalog name, and one reverse-stream worker per
/// distinct server, of the pool, in step with its catalog.
async fn supervise(weak: std::sync::Weak<Inner>) {
    loop {
        let Some(inner) = weak.upgrade() else { return };
        let mut statuses = inner.pool.status();
        statuses.sort_by(|a, b| a.name.cmp(&b.name));
        let names: BTreeSet<String> = statuses.iter().map(|status| status.name.clone()).collect();
        let channel_names = if inner.config.reverse_stream {
            reverse_stream_names(
                statuses.iter().map(|status| (status.name.as_str(), status.url.as_str())),
            )
        } else {
            BTreeSet::new()
        };
        {
            let mut workers = lock(&inner.workers);
            workers.retain(|name, handle| {
                let keep = names.contains(name);
                if !keep {
                    handle.abort();
                }
                keep
            });
            for name in &names {
                // A worker that ended while its server is still in the pool
                // is started again, and said so: a finished handle kept here
                // would otherwise leave the server's sessions unsent for the
                // daemon's life, with nothing logged.
                if workers.get(name).is_some_and(JoinHandle::is_finished) {
                    warn!(
                        event = "upstream_worker_restarted",
                        server = %name,
                        "the server's upload worker had ended; starting it again"
                    );
                    workers.remove(name);
                }
                if !workers.contains_key(name) {
                    let upload =
                        tokio::spawn(run_upload_worker(Arc::downgrade(&inner), name.clone()));
                    workers.insert(name.clone(), upload);
                }
            }
        }
        {
            let mut channels = lock(&inner.channels);
            channels.retain(|name, handle| {
                let keep = channel_names.contains(name);
                if !keep {
                    handle.abort();
                }
                keep
            });
            for name in &channel_names {
                if !channels.contains_key(name) {
                    let channel =
                        tokio::spawn(run_channel_worker(Arc::downgrade(&inner), name.clone()));
                    channels.insert(name.clone(), channel);
                }
            }
        }
        let interval = inner.config.poll_interval.max(Duration::from_millis(100)) * 2;
        drop(inner);
        tokio::time::sleep(interval).await;
    }
}

/// The catalog names that hold a reverse stream: the first name of each
/// distinct server. Two entries that name one server share its single stream;
/// were both to hold one, each would replace the other's.
///
/// `servers` are the `(name, url)` pairs of the catalog, in name order.
fn reverse_stream_names<'a>(
    servers: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> BTreeSet<String> {
    let mut first_name_of_server = BTreeMap::new();
    for (name, url) in servers {
        first_name_of_server
            .entry(canonical_server_url(url))
            .or_insert_with(|| name.to_string());
    }
    first_name_of_server.into_values().collect()
}

/// The key two catalog URLs share when they name the same server: the parsed
/// form, with the scheme and host lower-cased, the default port dropped and
/// `/` for an empty path. A URL that does not parse is its own key.
///
/// Two URLs that reach one server by different addresses (a LAN and a VPN name,
/// say) have different keys; the hub id of each stream's `hello` tells the
/// workers apart ([`HubsHeld`]).
fn canonical_server_url(url: &str) -> String {
    url::Url::parse(url).map_or_else(|_| url.to_string(), |parsed| parsed.to_string())
}

/// The wait after the next failed or rapidly ended reverse stream: the poll
/// interval (at least 100 ms) at first, doubling, up to `max_backoff`.
fn next_channel_backoff(current: Duration, config: &DirectUpstreamConfig) -> Duration {
    let first = config.poll_interval.max(Duration::from_millis(100));
    (current * 2).max(first).min(config.max_backoff)
}

/// How one pass of a worker for one session ended.
enum Pass {
    /// Nothing more to do now.
    Done,
    /// The server could not be reached: try later. Every other session would
    /// fail the same way, so the pass stops here.
    Retry,
    /// The server answered this session `5xx`: try it later, but go on to the
    /// next session. The server is up, and an answer about one session says
    /// nothing about the others; a pass that stopped at it kept every session
    /// sorted after it from the server for as long as it lasted (issue
    /// `2026-11-17-one-session-the-hub-keeps-answering-500-holds-back-every-session-after-it`).
    RetrySession,
    /// A request of this session took longer than the request timeout ((b)
    /// B1): retried as [`Pass::RetrySession`], so a slow answer about one
    /// session holds no other back; but a second one in a row in the same
    /// pass means the server is slow for everyone, and the pass stops.
    TimedOut,
    /// The session's upload stopped with records still owed: it sent
    /// [`DirectUpstreamConfig::upload_batches_per_pass`] appends, or another
    /// session became owed meanwhile ([`Inner::owed`]). It goes on in the
    /// next pass, which starts at once (G1 f2).
    MoreOwed {
        /// Another session became owed: the pass ends here so the next one
        /// registers it first.
        newly_owed: bool,
    },
}

/// How to retry a request that failed with `err`. A request that timed out is
/// [`Pass::TimedOut`] ((b) B1). A `5xx` answer the server
/// itself gave about this session is [`Pass::RetrySession`]. Anything else is
/// about the server ([`Pass::Retry`]): a connection that failed or timed out,
/// an answer this daemon could not read, and `502`, `503` and `504`, which a
/// server or the proxy in front of it gives for every request alike.
fn retry_after(err: &RestClientError) -> Pass {
    if timed_out(err) {
        return Pass::TimedOut;
    }
    match status_of(err) {
        Some(
            reqwest::StatusCode::BAD_GATEWAY
            | reqwest::StatusCode::SERVICE_UNAVAILABLE
            | reqwest::StatusCode::GATEWAY_TIMEOUT,
        ) => Pass::Retry,
        Some(status) if status.is_server_error() => Pass::RetrySession,
        _ => Pass::Retry,
    }
}

/// What the worker remembers of a session within one connection.
#[derive(Default)]
struct Sent {
    /// What the registration last accepted on this connection said: its
    /// status, whether it was ended, the session's identity, and its upgrade
    /// marks.
    registration: Option<RegistrationKey>,
    /// How far the session's local `events.ahr` has been read, and what it
    /// said: each pass reads only what the recording gained since
    /// (`specs/Process-Memory-Bounds.md` PMB-AREQ1). It describes the file,
    /// not the connection, so a new connection keeps it.
    tail: RecordingTail,
    /// A registration of this session failed and is being retried: the
    /// first failure of the streak was logged at WARN, the repeats are DEBUG,
    /// and the next success says it recovered (`specs/Fleet-Observability.md`
    /// § 3.1).
    registration_failing: bool,
    /// The same for its appends and its finalize, a streak of its own: a
    /// registration that succeeds does not end it, the next accepted append
    /// does.
    upload_failing: bool,
    /// What the recording said of the session when it was last read.
    recorded: Option<RecordedLifecycle>,
    /// The server answered this session `5xx` ([`Pass::RetrySession`]): it
    /// is not sent again before this, so a server that refuses many sessions
    /// is not asked about each of them on every pass, while the other
    /// sessions go on.
    retry_at: Option<Instant>,
    /// The wait before [`Self::retry_at`], doubling with each answer of the
    /// streak up to the configured `max_backoff`.
    retry_backoff: Duration,
    /// Refusals of the bounded class ([`Refusal::Bounded`]) this session got
    /// on this connection ((b) B3): it is given up at
    /// [`BOUNDED_REFUSALS`].
    bounded_refusals: u32,
    /// A finalize of this session was refused for the server's count on
    /// this connection, and the upload resumed from the server's number
    /// ((b) B4): a second such refusal gives it up.
    finalize_resynced: bool,
    /// A server-asked wait before the next request of this session (a
    /// `429`'s `retryAfterSeconds`), used for [`Self::retry_at`] once.
    asked_wait: Option<Duration>,
    /// The run of `404` answers to the session's appends and finalizes (the
    /// server lost it) the session is in: timed against the cutover window, and
    /// ended by an accepted append or finalize, or by an accepted
    /// registration when nothing is left to upload. It describes the session
    /// on the server, so a new connection keeps it.
    refusal: RefusalStreak,
    /// The session's upload to the server stopped after a refusal
    /// ([`stop_refused`]): this worker sends it nothing more. It is kept in
    /// memory only, with the `<events.ahr>.upload-stopped` marker, and not
    /// in the outbox, so the next daemon start tries the session again: once
    /// the hub is right again the upload resumes from the outbox's
    /// acknowledged record, and the marker is removed.
    stopped: bool,
    /// The wait before the next re-registration of this session after the
    /// server lost it ([`DirectUpstreamConfig::reregistration_backoff`]):
    /// zero until it is first lost, then doubled by each further loss. It is
    /// not reset by the appends accepted between two losses (a hub that loses
    /// the session at every finalize accepts every resend first), so a
    /// session a server keeps losing is resent ever less often; but a loss
    /// more than the cutover window after the last one starts again from
    /// [`DirectUpstreamConfig::reregistration_backoff`], so a later cutover
    /// does not inherit an earlier one's hold-off.
    reregistration_backoff: Duration,
    /// When the server last lost this session.
    last_loss_at: Option<Instant>,
    /// A wait the next retry of this session must at least last: set by a
    /// re-registration, taken by the worker's retry.
    hold_off: Duration,
}

/// How often a server whose answers to this device are `401` is logged at
/// WARN; the repeats in between are DEBUG. A `401` is the device's
/// credential, so it is counted per server, not per session.
const UNAUTHORIZED_WARN_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// A run of `401` answers from one server ([`Inner::unauthorized`]).
#[derive(Default)]
struct UnauthorizedRun {
    /// When the run was last logged at WARN.
    warned_at: Option<Instant>,
    /// The sessions the server is answering `401` now.
    sessions: BTreeSet<String>,
}

/// Wait before this session's next request: the wait the server asked for,
/// else its own backoff, doubling up to `max_backoff`, and at least a
/// re-registration's hold-off when one is due ([`Pass::RetrySession`],
/// [`Pass::TimedOut`]). The other sessions, and the server's next pass, do
/// not wait for it.
fn defer_session(entry: &mut Sent, config: &DirectUpstreamConfig) {
    entry.retry_backoff = (entry.retry_backoff * 2)
        .max(Duration::from_millis(500))
        .min(config.max_backoff);
    let wait = entry
        .asked_wait
        .take()
        .unwrap_or(entry.retry_backoff)
        .max(std::mem::take(&mut entry.hold_off));
    entry.retry_at = Some(Instant::now() + wait);
}

/// Forget what was sent on a connection that ended or was replaced, so
/// every session is registered again on the next one; but keep each
/// session's failure streaks, so the request that finally succeeds after an
/// outage still says it recovered.
fn forget_connection(sent: &mut HashMap<String, Sent>) {
    for entry in sent.values_mut() {
        entry.registration = None;
        entry.bounded_refusals = 0;
        entry.finalize_resynced = false;
    }
}

/// How a value the daemon does not know is logged
/// (`specs/Fleet-Observability.md` § 3.1, AD-AREQ6).
const NOT_REPORTED: &str = "not reported";

/// `err` as it may be logged or persisted: an error a server answered may
/// echo whatever it was sent, so its text passes the shared secret scrubber
/// (`specs/Logging-Guidelines.md` § Sensitive Data Handling).
fn scrubbed(err: &impl std::fmt::Display) -> String {
    ah_rest_api_contract::redaction::redact_secrets(&format!("{err:#}"))
}

/// [`scrubbed`] for an error with causes: its whole `source()` chain
/// (`specs/Logging-Guidelines.md` § Error Logging; `{:#}` renders the chain
/// only for `anyhow`, not for a `thiserror` type such as
/// [`RestClientError`], whose `Http` variant would otherwise drop the
/// `connection refused` beneath it). A cause whose text an outer message
/// already contains is not repeated.
fn scrubbed_error(err: &(dyn std::error::Error + 'static)) -> String {
    let mut text = err.to_string();
    let mut cause = err.source();
    while let Some(inner) = cause {
        let inner_text = inner.to_string();
        if !inner_text.is_empty() && !text.contains(&inner_text) {
            text.push_str(": ");
            text.push_str(&inner_text);
        }
        cause = inner.source();
    }
    scrubbed(&text)
}

/// Log a failure that will be retried: WARN on the first of a streak, DEBUG
/// on every repeat, so a server that stays down for an hour costs one
/// warning per session, not one per pass.
fn retried_failure(
    streak: &mut bool,
    event: &'static str,
    session_id: &str,
    server: &str,
    acked: u64,
    err: &RestClientError,
) {
    let error = scrubbed_error(err);
    if std::mem::replace(streak, true) {
        debug!(
            event,
            session_id = %session_id,
            server = %server,
            acked,
            error = %error,
            "a request to the server failed again; retrying"
        );
    } else {
        warn!(
            event,
            session_id = %session_id,
            server = %server,
            acked,
            error = %error,
            "a request to the server failed; retrying"
        );
    }
}

/// An append or finalize the server accepted: if it ends an upload failure
/// streak, say the upload recovered.
fn end_upload_streak(sent: &mut Sent, session_id: &str, server: &str, acked: u64) {
    if std::mem::take(&mut sent.upload_failing) {
        info!(
            event = "upstream_session_upload_recovered",
            session_id = %session_id,
            server = %server,
            acked,
            "the session's upload to the server works again"
        );
    }
}

/// Log a registration the server accepted, with what it was told. A session
/// the daemon has no record of (`local_record == false`) was registered with
/// no host, agent or description, which leaves it unidentifiable on the
/// server: that loss is a WARN.
fn log_registered(
    session_id: &str,
    server: &str,
    registration: &DirectSessionRegistration,
    local_record: bool,
    recovered: bool,
) {
    let host = registration.host.as_deref().unwrap_or(NOT_REPORTED);
    let agent = registration.agent.as_deref().unwrap_or(NOT_REPORTED);
    // Free text a machine reported (printable ASCII): scrubbed like any other.
    let agent_version = registration
        .agent_version
        .as_deref()
        .map_or_else(|| NOT_REPORTED.to_string(), |version| scrubbed(&version));
    // Validated by `sanitized` (ASCII letters, digits and `.`, `+`, `-` or
    // `_`; a commit only hexadecimal digits), so none forges a field.
    let daemon = &registration.daemon;
    let daemon_version = daemon.version.as_deref().unwrap_or(NOT_REPORTED);
    let daemon_commit = daemon.commit.as_deref().unwrap_or(NOT_REPORTED);
    let daemon_instance = daemon.instance.as_deref().unwrap_or(NOT_REPORTED);
    let status = &registration.status;
    let ended = registration.ended_at.is_some();
    if local_record {
        info!(
            event = "upstream_session_registered",
            session_id = %session_id,
            server = %server,
            status = %status,
            ended,
            host = %host,
            agent = %agent,
            agent_version = %agent_version,
            daemon_version = %daemon_version,
            daemon_commit = %daemon_commit,
            daemon_instance = %daemon_instance,
            local_record,
            recovered,
            "the server accepted the session's registration"
        );
    } else {
        warn!(
            event = "upstream_session_registered",
            session_id = %session_id,
            server = %server,
            status = %status,
            ended,
            host = %host,
            agent = %agent,
            agent_version = %agent_version,
            daemon_version = %daemon_version,
            daemon_commit = %daemon_commit,
            daemon_instance = %daemon_instance,
            local_record,
            recovered,
            "the server accepted the session's registration, but this daemon has no record of \
             the session, so it was registered without its host, agent or description"
        );
    }
}

/// What a registration is compared by: a session is registered again when its
/// status, its having ended, or its identity changes — a model the agent
/// selected after launch, or a version the recorder reported after the first
/// registration (`specs/Auto-Daemonization.md` § AHR streaming upstream,
/// step 0) — or when its upgrade marks do (`specs/Live-Upgrades.md`
/// § Display). The times are not part of it: an ended session's end time is
/// filled in on every pass until its machine records one.
type RegistrationKey = (
    SessionStatus,
    bool,
    ah_rest_api_contract::DirectSessionIdentity,
    (bool, bool),
);

fn registration_key(registration: &DirectSessionRegistration) -> RegistrationKey {
    (
        registration.status.clone(),
        registration.ended_at.is_some(),
        registration.identity(),
        (
            registration.runner_behind,
            registration.agent_upgrade_pending,
        ),
    )
}

fn origin_headers(device_id: &str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Ok(value) = reqwest::header::HeaderValue::from_str(device_id) {
        headers.insert(DIRECT_SESSION_ORIGIN_HEADER, value);
    }
    headers
}

fn status_of(err: &RestClientError) -> Option<reqwest::StatusCode> {
    match err {
        RestClientError::ServerError { status, .. } => Some(*status),
        _ => None,
    }
}

/// Whether `err` is the request's timeout: this daemon's own
/// ([`with_timeout`]) or the HTTP client's.
fn timed_out(err: &RestClientError) -> bool {
    match err {
        RestClientError::Timeout => true,
        RestClientError::Http(err) => err.is_timeout(),
        _ => false,
    }
}

/// What kind of request was refused ([`refusal_of`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Registration,
    Append,
    Finalize,
}

/// How a client error (`4xx`, not `401`) is answered ((b) B3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// Retrying cannot change it: the upload to this server is given up.
    Permanent,
    /// The server is busy or the request too large for now (`408`, `425`,
    /// `429`, `413`): retried for this session after a wait, never given up.
    Transient,
    /// Anything else (an unknown `400`, a proxy's or an extractor's
    /// rejection, a server of another version): retried up to
    /// [`BOUNDED_REFUSALS`] times per connection, then given up.
    Bounded,
}

/// How many refusals of the bounded class a session gets per connection
/// before its upload to that server is given up ((b) B3).
const BOUNDED_REFUSALS: u32 = 3;

/// How `err`, the answer to a `kind` request, is treated; `None` when it is
/// no refusal (a `5xx`, a timeout, a transport error, a `401`).
///
/// Permanent: a `403` to any request (the server does not take this machine's
/// upload of the session), a registration's `409` (the session is another
/// device's), and a registration's `400` whose problem detail is one of the
/// server's own validation rules
/// ([`ah_rest_api_contract::direct_sessions::DIRECT_REGISTRATION_REFUSALS`]):
/// this daemon sends only what passes them, so such a refusal is a rule this
/// daemon and that server disagree on, and retrying cannot change it. A
/// `400` with any other detail (a JSON or middleware rejection, an older
/// server's wording) is bounded: version skew lands there, which is safe.
fn refusal_of(err: &RestClientError, kind: RequestKind) -> Option<Refusal> {
    let RestClientError::ServerError { status, details } = err else {
        return None;
    };
    if !status.is_client_error() || *status == reqwest::StatusCode::UNAUTHORIZED {
        return None;
    }
    Some(match *status {
        reqwest::StatusCode::REQUEST_TIMEOUT
        | reqwest::StatusCode::TOO_EARLY
        | reqwest::StatusCode::TOO_MANY_REQUESTS
        | reqwest::StatusCode::PAYLOAD_TOO_LARGE => Refusal::Transient,
        // Not allowed: the server does not take this machine's upload of
        // the session, whatever the request (an authorization answer).
        reqwest::StatusCode::FORBIDDEN => Refusal::Permanent,
        reqwest::StatusCode::CONFLICT if kind == RequestKind::Registration => Refusal::Permanent,
        reqwest::StatusCode::BAD_REQUEST
            if kind == RequestKind::Registration
                && ah_rest_api_contract::direct_sessions::is_direct_registration_refusal(
                    &details.detail,
                ) =>
        {
            Refusal::Permanent
        }
        _ => Refusal::Bounded,
    })
}

/// A wait the server asked for in a `429`'s body (`retryAfterSeconds`).
fn asked_wait(err: &RestClientError) -> Option<Duration> {
    let RestClientError::ServerError { details, .. } = err else {
        return None;
    };
    let body: serde_json::Value = serde_json::from_str(&details.detail).ok()?;
    body.get("retryAfterSeconds")?.as_u64().map(Duration::from_secs)
}

/// The server's acknowledged number when it refused a finalize for holding
/// another number of records ([`FINALIZE_SEQ_MISMATCH`], `409`, its body
/// `{"error", "acknowledged_seq", "received_final_event_seq"}`).
fn finalize_count_mismatch(err: &RestClientError) -> Option<u64> {
    let RestClientError::ServerError { status, details } = err else {
        return None;
    };
    if *status != reqwest::StatusCode::CONFLICT {
        return None;
    }
    let body: serde_json::Value = serde_json::from_str(&details.detail).ok()?;
    (body.get("error")?.as_str()? == FINALIZE_SEQ_MISMATCH)
        .then(|| body.get("acknowledged_seq")?.as_u64())
        .flatten()
}

/// What a pass does with a refusal of class `refusal` of this session's
/// `kind` request ((b) B3): `None` when the upload is given up (the caller
/// gives it up with its reason), else how the pass goes on.
fn after_refusal(
    refusal: Refusal,
    sent: &mut Sent,
    err: &RestClientError,
    session_id: &str,
    server: &str,
    what: &'static str,
) -> Option<Pass> {
    match refusal {
        Refusal::Permanent => None,
        Refusal::Transient => {
            sent.asked_wait = asked_wait(err);
            debug!(
                event = "upstream_request_deferred",
                session_id = %session_id,
                server = %server,
                request = what,
                error = %scrubbed_error(err),
                "the server is busy for this session's request; retrying it later"
            );
            Some(Pass::RetrySession)
        }
        Refusal::Bounded => {
            sent.bounded_refusals += 1;
            if sent.bounded_refusals >= BOUNDED_REFUSALS {
                return None;
            }
            warn!(
                event = "upstream_request_refused",
                session_id = %session_id,
                server = %server,
                request = what,
                refusals = sent.bounded_refusals,
                error = %scrubbed_error(err),
                "the server refused this session's request; retrying it a bounded number of times"
            );
            Some(Pass::RetrySession)
        }
    }
}

/// Why a tracked session has no readable outbox for a server.
enum Unowed {
    /// The outbox exists and cannot be read.
    Unreadable,
    /// The session is not live: it ended before this server joined the pool.
    Ended,
    /// The session is live, but its outbox for this server cannot be written.
    Unwritable(std::io::Error),
}

/// The outbox of `session_id` for `server`, created when the session is live
/// and has none: a server that joined the pool while the session runs is owed
/// it from then on, as one listed at [`DirectUpstream::session_started`] is
/// (issues/2026-11-03-a-server-added-while-a-session-runs-is-never-sent-that-session.org).
/// The second value says whether this call created it.
///
/// Whether a session that ended before the server joined is owed to it is
/// not decided yet (the same issue); it is not.
fn owed_outbox(
    inner: &Inner,
    session_id: &str,
    server: &str,
) -> Result<(OutboxState, bool), Unowed> {
    if let Some(outbox) = read_outbox(&inner.recordings_dir, session_id, server) {
        return Ok((outbox, false));
    }
    // Held while deciding and writing: `session_disconnected` cannot end the
    // session in between (an outbox is never created for an ended session),
    // and `session_started` writes its outboxes under the same hold.
    let live = lock(&inner.live);
    // `session_started` may have written it since the read above.
    if let Some(outbox) = read_outbox(&inner.recordings_dir, session_id, server) {
        return Ok((outbox, false));
    }
    // Never replaced: one that exists, settled or not, is this server's.
    if outbox_path(&inner.recordings_dir, session_id, server).exists() {
        return Err(Unowed::Unreadable);
    }
    if !live.contains(session_id) {
        return Err(Unowed::Ended);
    }
    let outbox = OutboxState::default();
    match write_outbox(&inner.recordings_dir, session_id, server, &outbox) {
        Ok(()) => Ok((outbox, true)),
        Err(err) => Err(Unowed::Unwritable(err)),
    }
}

/// [`owed_outbox`], logged: a server's claim on a live session once, as
/// `upstream_session_owed_late`, and why a tracked session is not sent to the
/// server once per session and server (`reported` holds those already
/// reported). `None` when nothing is sent.
fn outbox_of(
    inner: &Inner,
    session_id: &str,
    server: &str,
    reported: &mut HashSet<String>,
) -> Option<OutboxState> {
    let unowed = match owed_outbox(inner, session_id, server) {
        Ok((outbox, false)) => return Some(outbox),
        Ok((outbox, true)) => {
            // Logged once: from now on the outbox exists.
            info!(
                event = "upstream_session_owed_late",
                session_id = %session_id,
                server = %server,
                "the session is owed to this server from now on: the server joined, or the outbox became writable, while the session runs"
            );
            return Some(outbox);
        }
        Err(unowed) => unowed,
    };
    if !reported.insert(session_id.to_string()) {
        return None;
    }
    match unowed {
        Unowed::Unreadable => warn!(
            event = "upstream_session_outbox_unreadable",
            session_id = %session_id,
            server = %server,
            "the session is not sent to this server: its upload state cannot be read"
        ),
        Unowed::Ended => warn!(
            event = "upstream_session_not_owed",
            session_id = %session_id,
            server = %server,
            "the session is not sent to this server: it had ended when the server joined"
        ),
        Unowed::Unwritable(err) => warn!(
            event = "upstream_session_outbox_unwritable",
            session_id = %session_id,
            server = %server,
            error = %err,
            "cannot record that the session is owed to the server, so it is not sent there"
        ),
    }
    None
}

async fn run_upload_worker(weak: std::sync::Weak<Inner>, server: String) {
    let mut connects_seen: Option<u64> = None;
    let mut sent: HashMap<String, Sent> = HashMap::new();
    // Tracked sessions this server holds no readable outbox for, already
    // reported (once each).
    let mut reported_not_owed: HashSet<String> = HashSet::new();
    let mut backoff = Duration::ZERO;
    // What this connection knows of the server's bulk registration route.
    let mut bulk = BulkRoute::Untried;
    // The session the last pass stopped at, if it stopped: the next pass
    // starts after it ([`pass_order`]).
    let mut stopped_at: Option<String> = None;
    // The wakes this worker has answered: a pass that starts after reading
    // the count sees what every wake counted in it announced.
    let mut answered = weak.upgrade().map_or(0, |inner| {
        inner.wakes.load(std::sync::atomic::Ordering::SeqCst)
    });
    // The last pass left a session's upload unfinished on purpose
    // ([`Pass::MoreOwed`]): the next pass starts without waiting.
    let mut more_owed = false;
    loop {
        let Some(inner) = weak.upgrade() else { return };
        let wait = inner.config.poll_interval + backoff;
        if !std::mem::take(&mut more_owed) {
            // Armed before the count is read: a wake after the read is caught
            // by the waiter, one before it (during the last pass, say) by the
            // count, so the worker never waits out the poll for it (HHP-M5).
            let notified = inner.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if inner.wakes.load(std::sync::atomic::Ordering::SeqCst) == answered {
                tokio::select! {
                    _ = notified => {}
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        }
        answered = inner.wakes.load(std::sync::atomic::Ordering::SeqCst);
        // Read before this pass looks at the sessions: one owed after it
        // makes an upload give way ([`Pass::MoreOwed`]).
        let owed_seen = inner.owed.load(std::sync::atomic::Ordering::SeqCst);
        let status = inner.pool.status_of(&server);
        let Some(status) = status else { return };
        let tracked: BTreeSet<String> = lock(&inner.tracked).clone();
        reported_not_owed.retain(|session_id| tracked.contains(session_id));
        // Every live session is claimed for this server first, on every pass:
        // a server that joined while a session runs is owed it from then on,
        // whether the server is down (AD-AREQ2: the session is sent when it
        // is back, though it may have ended by then) or a pass below stops at
        // an earlier session's retried upload before reaching it.
        let live = lock(&inner.live).clone();
        for session_id in tracked.iter().filter(|session_id| live.contains(*session_id)) {
            outbox_of(&inner, session_id, &server, &mut reported_not_owed);
        }
        if status.state != ConnectionState::Online {
            forget_connection(&mut sent);
            continue;
        }
        // A new connection: the server may have restarted, so every session
        // is registered again on it before it uploads more.
        if connects_seen != Some(status.connects) {
            connects_seen = Some(status.connects);
            forget_connection(&mut sent);
            bulk = BulkRoute::Untried;
        }
        let Some(client) = inner.pool.client(&server) else {
            continue;
        };
        let mut failed = false;
        // First every live session's registration, then every upload: a
        // registration is one small request, an upload may be a long backlog,
        // and a live session the server does not know is invisible there
        // (AD-AREQ2). Each part goes in the order of [`pass_order`].
        let order = pass_order(&tracked, stopped_at.as_deref());
        let registrations = order
            .iter()
            .filter(|session_id| live.contains(*session_id))
            .map(|session_id| (session_id, Step::RegisterOnly));
        let uploads = order.iter().map(|session_id| (session_id, Step::Everything));
        stopped_at = None;
        // The registrations a reconnect owes go first, in bulk where the
        // server has the route (OBS-M16 (l)): about one request per
        // connection instead of one per live session.
        if matches!(
            register_in_bulk(
                &inner,
                &client,
                &server,
                &order,
                &live,
                &mut sent,
                &mut reported_not_owed,
                &mut bulk,
            )
            .await,
            Pass::Retry
        ) {
            failed = true;
        }
        // Forbidden for this connection: no registration, upload or finalize
        // would be accepted either, so the pass sends nothing (the next
        // connection asks again).
        if bulk == BulkRoute::Forbidden {
            continue;
        }
        // A failure of the whole bulk request ends the pass, as a failed
        // registration does: the backoff below waits before the next.
        let stop = failed;
        // Sessions in a row whose request timed out ((b) B1): one is that
        // session's, a second means the server is slow for every session.
        let mut timed_out_in_a_row = 0_u32;
        for (session_id, step) in registrations.chain(uploads).filter(move |_| !stop) {
            let Some(outbox) = outbox_of(&inner, session_id, &server, &mut reported_not_owed)
            else {
                continue;
            };
            if outbox.settled() {
                continue;
            }
            let entry = sent.entry(session_id.clone()).or_default();
            if entry.stopped || entry.retry_at.is_some_and(|retry_at| Instant::now() < retry_at) {
                continue;
            }
            match pay_session(
                &inner, &client, &server, session_id, outbox, entry, step, owed_seen,
            )
            .await
            {
                Pass::Done => {
                    timed_out_in_a_row = 0;
                    entry.retry_at = None;
                    entry.retry_backoff = Duration::ZERO;
                }
                Pass::MoreOwed { newly_owed } => {
                    timed_out_in_a_row = 0;
                    entry.retry_at = None;
                    entry.retry_backoff = Duration::ZERO;
                    more_owed = true;
                    if newly_owed {
                        // The next pass registers the new session first, and
                        // starts after this one: a stream of new sessions
                        // cannot hold one backlog at the head of every pass.
                        stopped_at = Some(session_id.clone());
                        break;
                    }
                }
                Pass::Retry => {
                    failed = true;
                    stopped_at = Some(session_id.clone());
                    break;
                }
                Pass::RetrySession => {
                    timed_out_in_a_row = 0;
                    defer_session(entry, &inner.config);
                }
                Pass::TimedOut => {
                    defer_session(entry, &inner.config);
                    timed_out_in_a_row += 1;
                    if timed_out_in_a_row >= 2 {
                        // Slow for everyone: stop, as an unreachable server
                        // does, and wait out the pass backoff.
                        failed = true;
                        stopped_at = Some(session_id.clone());
                        break;
                    }
                }
            }
        }
        backoff = if failed {
            (backoff * 2).max(Duration::from_millis(500)).min(inner.config.max_backoff)
        } else {
            Duration::ZERO
        };
        untrack_settled(&inner);
    }
}

/// The order a pass takes `tracked` in: session-id order, starting after
/// `stopped_at`, the session the previous pass stopped at, and wrapping
/// around, so that session comes last.
///
/// A pass stops at the first request that fails as if the server were
/// unreachable ([`Pass::Retry`]), since then every session would fail alike.
/// A server that is up but overloaded fails that way too, yet only for some
/// requests: a long upload times out while a registration goes through. Were
/// every pass to start again at the first session, the sessions sorted after
/// the first that timed out would never be reached for as long as the server
/// stayed slow (issue
/// `2026-11-26-live-sessions-sorted-after-a-timed-out-upload-are-never-registered-with-the-hub`).
/// Starting after it, each pass gets one session further, and every session
/// is tried in turn.
fn pass_order(tracked: &BTreeSet<String>, stopped_at: Option<&str>) -> Vec<String> {
    let Some(stopped_at) = stopped_at else {
        return tracked.iter().cloned().collect();
    };
    let after = tracked.range::<str, _>((
        std::ops::Bound::Excluded(stopped_at),
        std::ops::Bound::Unbounded,
    ));
    let up_to = tracked.range::<str, _>((
        std::ops::Bound::Unbounded,
        std::ops::Bound::Included(stopped_at),
    ));
    after.chain(up_to).cloned().collect()
}

/// How much of what a session owes a pass pays now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Only the registration, if this connection has not accepted the
    /// current one yet.
    RegisterOnly,
    /// The registration, the records past the server's acknowledgement and
    /// the finalize.
    Everything,
}

/// Forget sessions that owe nothing to any server any more.
fn untrack_settled(inner: &Inner) {
    let names: Vec<String> = inner.pool.status().into_iter().map(|status| status.name).collect();
    let live = lock(&inner.live).clone();
    lock(&inner.tracked).retain(|session_id| {
        live.contains(session_id)
            || names.iter().any(|server| {
                read_outbox(&inner.recordings_dir, session_id, server).is_some_and(|s| !s.settled())
            })
    });
    // A session no longer tracked waits for no registration.
    let tracked = lock(&inner.tracked).clone();
    lock(&inner.owed_at).retain(|(session_id, _), _| tracked.contains(session_id));
}

/// The daemon's start stopped the session less than `window` ago and its
/// recorder may still return: its recording is not finalized yet.
fn awaits_adoption(recorded: &RecordedLifecycle, window: Duration) -> bool {
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    recorded
        .stopped_by_startup_reconciliation_at
        .is_some_and(|stopped_at| now_ms < stopped_at.saturating_add(window.as_millis() as u64))
}

/// Run `fut`, one local step of `session_id`'s upload to `server` (`step`
/// names it: its description, the adoption of a name, its deletion), for at
/// most the request timeout. `None` when it took longer, logged at WARN with
/// the step and the session.
///
/// The worker's hub requests were always bounded ([`with_timeout`]); its
/// local steps were not, and a description that never ended held every
/// other session's registration back without a log line: bare-002 on
/// 2026-12-08 registered 2 of 52 owed sessions after one start and none
/// after the next (issue
/// `2026-12-08-the-daemons-upload-worker-stops-registering-owed-sessions-without-a-log-line`).
/// A step that runs out is dropped, and the session waits its turn again
/// ([`Pass::RetrySession`]) while the others go on.
async fn local_step<T>(
    inner: &Inner,
    step: &'static str,
    session_id: &str,
    server: &str,
    fut: impl std::future::Future<Output = T>,
) -> Option<T> {
    match tokio::time::timeout(inner.config.request_timeout, fut).await {
        Ok(value) => Some(value),
        Err(_) => {
            warn!(
                event = "upstream_local_step_stalled",
                session_id = %session_id,
                server = %server,
                step,
                timeout_ms = inner.config.request_timeout.as_millis() as u64,
                "a local step of the session's upload did not finish in time; the other sessions \
                 go on and this one is retried later"
            );
            None
        }
    }
}

async fn with_timeout<T>(
    inner: &Inner,
    fut: impl std::future::Future<Output = Result<T, RestClientError>>,
) -> Result<T, RestClientError> {
    match tokio::time::timeout(inner.config.request_timeout, fut).await {
        Ok(result) => result,
        Err(_) => Err(RestClientError::Timeout),
    }
}

/// Adopt the name `server` gave the session in its registration `answer`
/// (`specs/Session-Handles.md` SH-AREQ3, `specs/REST-Service/API.md`
/// `PUT /api/v1/sessions/{id}/direct`): when `registration` sent a name, the
/// answer's handle names another one, and that handle is in the host scope
/// the registration named (its qualifier folds to the same one as the
/// registration's `host`; a handle in another scope, such as the server's
/// own for a registration with no host, is never this machine's). The
/// session keeps its name when [`LocalSessions::adopt_name`] declines or
/// fails, which is logged and never fails the upload. Returns whether the
/// session took the name.
///
/// An answer that is not a [`DirectSessionRegistered`] or has no handle (a
/// server that claims none) changes nothing.
///
/// [`DirectSessionRegistered`]: ah_rest_api_contract::DirectSessionRegistered
async fn adopt_registered_handle(
    local: &dyn LocalSessions,
    session_id: &str,
    server: &str,
    registration: &DirectSessionRegistration,
    answer: &serde_json::Value,
) -> bool {
    use ah_domain_types::session_handle::qualifier_from_device_name;
    let (Some(sent), Some(host)) = (registration.name.as_deref(), registration.host.as_deref())
    else {
        return false;
    };
    let Some(handle) =
        serde_json::from_value::<ah_rest_api_contract::DirectSessionRegistered>(answer.clone())
            .ok()
            .and_then(|registered| registered.handle)
    else {
        return false;
    };
    if handle.name == sent
        || qualifier_from_device_name(&handle.qualifier) != qualifier_from_device_name(host)
    {
        return false;
    }
    let Ok(name) = SessionName::parse(&handle.name) else {
        warn!(
            event = "upstream_session_name_not_adopted",
            session_id = %session_id,
            server = %server,
            reason = "invalid",
            "the server gave the session a name this machine cannot take; it keeps its own"
        );
        return false;
    };
    match local.adopt_name(session_id, &name).await {
        Ok(true) => {
            info!(
                event = "upstream_session_name_adopted",
                session_id = %session_id,
                server = %server,
                sent = %sent,
                adopted = %name,
                "the server gave the session another name, which it now holds here"
            );
            true
        }
        Ok(false) => {
            debug!(
                session_id = %session_id,
                server = %server,
                answered = %name,
                "the session has changed its name before, so it keeps it"
            );
            false
        }
        Err(reason) => {
            warn!(
                event = "upstream_session_name_not_adopted",
                session_id = %session_id,
                server = %server,
                answered = %name,
                reason = %scrubbed(&reason),
                "the server gave the session another name, which it cannot take here; it keeps \
                 its own"
            );
            false
        }
    }
}

/// Whether `err` is the server's answer that it deleted the session: `410
/// Gone` with the code `session_deleted` (`specs/REST-Service/API.md`,
/// `PUT /api/v1/sessions/{id}/direct`). The session is not sent there again,
/// and this machine deletes its copy, so a bare `410` (a proxy's, or a server
/// that is not an Agent Harbor one) is not read as one: it is a refusal like
/// any other client error, which ends the upload and deletes nothing.
fn deleted_on_server(err: &RestClientError) -> bool {
    let RestClientError::ServerError { status, details } = err else {
        return false;
    };
    // The server's body is not a problem document, so the client keeps it
    // whole as the detail.
    *status == reqwest::StatusCode::GONE
        && serde_json::from_str::<serde_json::Value>(&details.detail)
            .ok()
            .and_then(|body| body.get("code")?.as_str().map(|code| code == "session_deleted"))
            .unwrap_or(false)
}

/// The server deleted `session_id` (it answered `what` with `410 Gone`): stop
/// replicating it there for good, and delete this machine's copy (operator
/// decision, 2026-11-12, `specs/Session-Activity-States.md` § How an
/// execution ends, decision 6). The outbox is settled as abandoned, so no
/// later pass, connection or daemon start registers it again; the copy's
/// deletion stops its upload to every other server ([`pay_session`]).
async fn deleted_by_server(
    inner: &Inner,
    server: &str,
    session_id: &str,
    outbox: OutboxState,
    what: &str,
) -> Pass {
    info!(
        event = "upstream_session_deleted_on_server",
        session_id = %session_id,
        server = %server,
        "the server deleted the session; it is no longer replicated there"
    );
    give_up(
        inner,
        server,
        session_id,
        outbox,
        format!("the server deleted the session (410 Gone to the {what})"),
    );
    let deleted = local_step(
        inner,
        "delete",
        session_id,
        server,
        inner.local.delete_session(session_id),
    )
    .await;
    if let Some(Err(reason)) = deleted {
        warn!(
            event = "upstream_session_not_deleted_here",
            session_id = %session_id,
            server = %server,
            reason = %scrubbed(&reason),
            "the server deleted the session, but this machine could not delete its copy"
        );
    }
    Pass::Done
}

fn give_up(inner: &Inner, server: &str, session_id: &str, mut outbox: OutboxState, reason: String) {
    warn!(
        event = "upstream_session_abandoned",
        session_id = %session_id,
        server = %server,
        reason = %reason,
        "this session's upload to the server was given up"
    );
    outbox.abandoned = Some(reason);
    if let Err(err) = write_outbox(&inner.recordings_dir, session_id, server, &outbox) {
        warn!(session_id = %session_id, server = %server, error = %err, "cannot persist the upload state");
    }
}

/// Stop the session's upload to `server` after a refusal: an error log and
/// the `<events.ahr>.upload-stopped` marker ([`crate::upload_refusal`]); this
/// worker sends the session nothing more ([`Sent::stopped`]). The records stay
/// in `events.ahr`, and the outbox keeps what the server acknowledged, so the
/// next daemon start tries the session again.
fn stop_refused(
    inner: &Inner,
    server: &str,
    session_id: &str,
    outbox: &OutboxState,
    sent: &mut Sent,
    status: Option<u16>,
    reason: String,
) {
    tracing::error!(
        event = "upstream_session_upload_stopped",
        session_id = %session_id,
        server = %server,
        status,
        acked = outbox.acked,
        reason = %reason,
        "the server refused the session's upload; it has stopped until the daemon starts again, and its records stay in events.ahr"
    );
    let mut marker = UploadStopped::now(status, reason, outbox.acked);
    marker.server = Some(server.to_string());
    if let Err(err) =
        crate::upload_refusal::write_upload_stopped(&inner.recordings_dir, session_id, &marker)
    {
        warn!(session_id = %session_id, server = %server, error = %err, "cannot write the upload-stopped marker");
    }
    sent.stopped = true;
    inner.pool.note_upload_stopped(server, session_id);
}

/// The server accepted a request about the session: end its refusal streak,
/// and remove an upload-stopped marker an earlier daemon left for this
/// server, since the upload has resumed.
fn accepted(inner: &Inner, server: &str, session_id: &str, acked: u64, sent: &mut Sent) {
    sent.refusal.accepted();
    {
        let mut runs = lock(&inner.unauthorized);
        if let Some(run) = runs.get_mut(server) {
            run.sessions.remove(session_id);
            // The credential works again for every session: a later run of
            // `401` is reported at once.
            if run.sessions.is_empty() {
                runs.remove(server);
            }
        }
    }
    inner.pool.note_upload_resumed(server, session_id);
    let Some(marker) = crate::upload_refusal::upload_stopped(&inner.recordings_dir, session_id)
    else {
        return;
    };
    if marker.server.as_deref() != Some(server) {
        return;
    }
    match crate::upload_refusal::remove_upload_stopped(&inner.recordings_dir, session_id) {
        Ok(()) => info!(
            event = "upstream_session_upload_resumed",
            session_id = %session_id,
            server = %server,
            acked,
            stopped_at = %marker.stopped_at,
            "the server accepts the session's upload again; the upload-stopped marker is removed"
        ),
        Err(err) => {
            warn!(session_id = %session_id, server = %server, error = %err, "cannot remove the upload-stopped marker");
        }
    }
}

/// A request about the session failed with `err`, which is neither a
/// deletion nor (for an append) a finalized recording: retry it, or stop the
/// upload, as [`crate::upload_refusal::classify_failure`] and the cutover
/// window say. `what` names the request (`registration`, `upload` or
/// `finalize`); an upload's or a finalize's `404` means the server does not
/// know the session, which is then registered again ([`server_lost_session`]).
fn refused_or_failed(
    inner: &Inner,
    server: &str,
    session_id: &str,
    outbox: OutboxState,
    sent: &mut Sent,
    err: &RestClientError,
    what: &'static str,
) -> Pass {
    let registration = what == "registration";
    match classify_failure(err) {
        Failure::Transient | Failure::NoCredential => {
            let (streak, event) = if registration {
                (
                    &mut sent.registration_failing,
                    "upstream_session_registration_failed",
                )
            } else {
                (&mut sent.upload_failing, "upstream_session_upload_failed")
            };
            retried_failure(streak, event, session_id, server, outbox.acked, err);
            retry_after(err)
        }
        Failure::Final(status) => {
            let reason = format!("{what} refused: {}", scrubbed_error(err));
            stop_refused(
                inner,
                server,
                session_id,
                &outbox,
                sent,
                Some(status),
                reason,
            );
            Pass::Done
        }
        // A `401` is this device's own credential for the server (expired or
        // rotated), not a cutover's: fixing it may take an operator longer
        // than the window, so it is retried without a limit, like a
        // credential that cannot be had, and logged at WARN at a bounded
        // rate. (The `--remote-server` uploader keeps its own rule.)
        Failure::RefusedForNow(401) => {
            let now = Instant::now();
            let (due, sessions) = {
                let mut runs = lock(&inner.unauthorized);
                let run = runs.entry(server.to_string()).or_default();
                run.sessions.insert(session_id.to_string());
                let due = run
                    .warned_at
                    .is_none_or(|at| now.duration_since(at) >= UNAUTHORIZED_WARN_INTERVAL);
                if due {
                    run.warned_at = Some(now);
                }
                (due, run.sessions.len())
            };
            if due {
                warn!(
                    event = "upstream_session_unauthorized",
                    session_id = %session_id,
                    server = %server,
                    sessions,
                    request = what,
                    acked = outbox.acked,
                    error = %scrubbed_error(err),
                    "the server does not accept this device's credential; retrying without a limit"
                );
            } else {
                debug!(
                    event = "upstream_session_unauthorized",
                    session_id = %session_id,
                    server = %server,
                    sessions,
                    request = what,
                    "the server still does not accept this device's credential"
                );
            }
            retry_after(err)
        }
        Failure::RefusedForNow(status) => {
            let window = inner.config.cutover_buffer;
            let first = !sent.refusal.is_running();
            match sent.refusal.refused(window) {
                Refused::Stop { for_how_long } => {
                    let reason = format!(
                        "{}: {what} refused: {}",
                        crate::upload_refusal::window_exceeded_reason(status, for_how_long, window),
                        scrubbed_error(err)
                    );
                    stop_refused(
                        inner,
                        server,
                        session_id,
                        &outbox,
                        sent,
                        Some(status),
                        reason,
                    );
                    Pass::Done
                }
                Refused::Retry { for_how_long } => {
                    // WARN once per run of refusals, DEBUG for its retries: a
                    // cutover refuses every live session of every daemon at
                    // once. `upstream_session_accepted_again` or
                    // `upstream_session_upload_stopped` closes the run.
                    if first {
                        warn!(
                            event = "upstream_session_refused_for_now",
                            session_id = %session_id,
                            server = %server,
                            status,
                            request = what,
                            window_secs = window.as_secs(),
                            error = %scrubbed_error(err),
                            "the server refuses the session; retrying for the cutover window"
                        );
                    } else {
                        debug!(
                            event = "upstream_session_refused_for_now",
                            session_id = %session_id,
                            server = %server,
                            status,
                            request = what,
                            refused_for_secs = for_how_long.as_secs(),
                            window_secs = window.as_secs(),
                            "the server still refuses the session"
                        );
                    }
                    if registration {
                        sent.registration_failing = true;
                    } else {
                        sent.upload_failing = true;
                    }
                    if !registration && status == 404 {
                        server_lost_session(inner, server, session_id, outbox, sent);
                    }
                    // The session waits out its own backoff before it is
                    // asked again; the others go on.
                    Pass::RetrySession
                }
            }
        }
    }
}

/// The server answered an append or a finalize `404` within the cutover
/// window: it does not know the session. Register it again and resend every
/// record (the server's high-water mark drops any it still has).
///
/// Each re-registration is logged at INFO: the session's backoff keeps them
/// few.
fn server_lost_session(
    inner: &Inner,
    server: &str,
    session_id: &str,
    mut outbox: OutboxState,
    sent: &mut Sent,
) {
    outbox.reregistrations += 1;
    // Each loss doubles the wait before the session is registered and resent
    // again, apart from the retry backoff; a loss more than a cutover window
    // after the last one belongs to another outage and starts over.
    let now = Instant::now();
    if sent
        .last_loss_at
        .is_some_and(|at| now.duration_since(at) > inner.config.cutover_buffer)
    {
        sent.reregistration_backoff = Duration::ZERO;
    }
    sent.last_loss_at = Some(now);
    sent.reregistration_backoff = if sent.reregistration_backoff.is_zero() {
        inner.config.reregistration_backoff
    } else {
        sent.reregistration_backoff * 2
    }
    .min(inner.config.max_reregistration_backoff);
    sent.hold_off = sent.reregistration_backoff;
    let events = ah_rest_server::ahr_events::events_ahr_path(&inner.recordings_dir, session_id);
    let bytes_resent = std::fs::metadata(&events).map_or(0, |meta| meta.len());
    info!(
        event = "upstream_session_reregistering",
        session_id = %session_id,
        server = %server,
        reregistrations = outbox.reregistrations,
        bytes_resent,
        next_in_ms = sent.reregistration_backoff.as_millis() as u64,
        "the server does not know the session; registering it again and resending its recording"
    );
    // With `acked` back at 0 the next pass sends the recording again from its
    // first record, batch by batch (`RecordingTail::read` starts over at the
    // file's first block). The server no longer knows the session, so it is
    // unregistered there until it accepts the registration again.
    outbox.acked = 0;
    outbox.registered = false;
    if let Err(err) = write_outbox(&inner.recordings_dir, session_id, server, &outbox) {
        warn!(session_id = %session_id, server = %server, error = %err, "cannot persist the upload state");
    }
    sent.registration = None;
}

/// `PUT /api/v1/direct-sessions` (`specs/REST-Service/API.md`, branch
/// `hub-perf-direct-bulk-spec-wip`, ada4c67d2151 and a0fa473cca2b): the bulk form of
/// the per-session registration, for the sessions a reconnect registers again.
const BULK_REGISTRATION_PATH: &str = "/api/v1/direct-sessions";

/// The most sessions one bulk request carries until the server says another
/// number (`413` with its `limit`).
const BULK_REGISTRATION_LIMIT: usize = 100;

/// What this connection has learnt of the server's bulk route. It starts
/// untried on every connection and a server without the route is asked once
/// per connection, not once per chunk (an old hub costs one probe per
/// reconnect).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BulkRoute {
    Untried,
    /// The route answered; `limit` is how many sessions one request may carry.
    Available {
        limit: usize,
    },
    /// The route is not there (`404`, `405`) or its answer is unreadable: the
    /// per-session registrations are used for the rest of the connection.
    Absent,
    /// The server called the request malformed (`400`, a bug of this daemon,
    /// logged as an error), or a chunk of two timed out ((b) B2):
    /// per-session for the rest of the connection only; the route is tried
    /// again on the next one.
    Skipped,
    /// The server answered the whole request `403`: the credential is valid
    /// and not allowed to register. Nothing is sent to it on this connection
    /// (no bulk request, no per-session PUT, no upload); the next connection
    /// asks once more.
    Forbidden,
}

/// One session the bulk request registers.
struct BulkCandidate {
    session_id: String,
    outbox: OutboxState,
    registration: DirectSessionRegistration,
    wanted: RegistrationKey,
    local_record: bool,
}

/// The server's answer to a bulk request.
#[derive(Deserialize)]
struct BulkAnswer {
    sessions: Vec<BulkEntry>,
}

/// One session's outcome in a bulk answer.
#[derive(Deserialize)]
struct BulkEntry {
    id: String,
    outcome: String,
    /// The handle the server gave (a `registered` entry; the per-session
    /// answer's `handle`, which [`adopt_registered_handle`] reads).
    #[serde(default)]
    handle: Option<serde_json::Value>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// The limit a `413` names (`{"code": "too_many_sessions", "limit": N}`).
fn bulk_limit_of(err: &RestClientError) -> Option<usize> {
    let RestClientError::ServerError { status, details } = err else {
        return None;
    };
    if *status != reqwest::StatusCode::PAYLOAD_TOO_LARGE {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(&details.detail)
        .ok()?
        .get("limit")?
        .as_u64()
        .and_then(|limit| usize::try_from(limit).ok())
}

/// Register the live sessions this connection has not registered yet in as
/// few requests as the server takes: one per `limit` sessions, in the order of
/// `order`. What it accepts is remembered as the per-session route does
/// ([`registration_accepted`]), so [`pay_session`] finds those registered and
/// sends only what is left (a session the bulk route did not cover, or a
/// server without the route).
///
/// Fewer than two sessions are not worth a request of their own, and a server
/// without the route is not asked again on this connection. A failure of the
/// whole request writes nothing (the spec), so the chunk is retried under the
/// worker's backoff ([`Pass::Retry`]).
#[allow(clippy::too_many_arguments)]
async fn register_in_bulk(
    inner: &Inner,
    client: &RestClient,
    server: &str,
    order: &[String],
    live: &HashSet<String>,
    sent: &mut HashMap<String, Sent>,
    reported_not_owed: &mut HashSet<String>,
    route: &mut BulkRoute,
) -> Pass {
    let mut limit = match *route {
        BulkRoute::Absent | BulkRoute::Skipped | BulkRoute::Forbidden => return Pass::Done,
        BulkRoute::Available { limit } => limit,
        BulkRoute::Untried => BULK_REGISTRATION_LIMIT,
    };
    let Some(device_id) = inner.device_id.get() else {
        return Pass::Done;
    };
    let headers = origin_headers(device_id);
    let mut candidates: Vec<BulkCandidate> = Vec::new();
    for session_id in order.iter().filter(|session_id| live.contains(*session_id)) {
        let Some(outbox) = outbox_of(inner, session_id, server, reported_not_owed) else {
            continue;
        };
        if outbox.settled() {
            continue;
        }
        let entry = sent.entry(session_id.clone()).or_default();
        // A session whose upload stopped after a refusal (FHA-M5) is not
        // registered again before the daemon starts again.
        if entry.stopped || entry.retry_at.is_some_and(|retry_at| Instant::now() < retry_at) {
            continue;
        }
        // What the per-session route would meet again is left to it; a
        // description that stalled waits its turn there, so this pass does
        // not wait for it a second time.
        let prepared = match prepare_registration(inner, server, session_id, &outbox, entry).await {
            Ok(prepared) => prepared,
            Err(Pass::RetrySession) => {
                defer_session(entry, &inner.config);
                continue;
            }
            Err(_) => continue,
        };
        let wanted = registration_key(&prepared.registration);
        if entry.registration.as_ref() == Some(&wanted) {
            continue;
        }
        candidates.push(BulkCandidate {
            session_id: session_id.clone(),
            outbox,
            registration: prepared.registration,
            wanted,
            local_record: prepared.local_record,
        });
    }
    if candidates.len() < 2 {
        return Pass::Done;
    }
    // Each answered chunk is drained from the front, so the next one starts
    // at 0 again.
    let at = 0;
    while at < candidates.len() {
        let end = (at + limit).min(candidates.len());
        let body = serde_json::json!({
            "sessions": candidates[at..end]
                .iter()
                .map(|candidate| {
                    let mut entry = serde_json::to_value(&candidate.registration)
                        .unwrap_or_else(|_| serde_json::json!({}));
                    if let Some(object) = entry.as_object_mut() {
                        object.insert("id".to_string(), candidate.session_id.clone().into());
                    }
                    entry
                })
                .collect::<Vec<_>>(),
        });
        let result: Result<serde_json::Value, RestClientError> = with_timeout(
            inner,
            client.request_json_with_headers(
                reqwest::Method::PUT,
                BULK_REGISTRATION_PATH,
                headers.clone(),
                Some(&body),
            ),
        )
        .await;
        match result {
            Ok(answer) => {
                *route = BulkRoute::Available { limit };
                let Ok(answer) = serde_json::from_value::<BulkAnswer>(answer) else {
                    // An answer this daemon cannot read: the per-session route
                    // registers them (nothing was remembered).
                    warn!(server = %server, "the server's bulk registration answer is not readable");
                    *route = BulkRoute::Absent;
                    return Pass::Done;
                };
                let mut outcomes: HashMap<String, BulkEntry> =
                    answer.sessions.into_iter().map(|entry| (entry.id.clone(), entry)).collect();
                for candidate in candidates.drain(at..end).collect::<Vec<_>>() {
                    let Some(entry) = outcomes.remove(&candidate.session_id) else {
                        continue;
                    };
                    let BulkCandidate {
                        session_id,
                        mut outbox,
                        registration,
                        wanted,
                        local_record,
                    } = candidate;
                    match entry.outcome.as_str() {
                        "registered" => {
                            let answer = match entry.handle {
                                Some(handle) => serde_json::json!({ "handle": handle }),
                                None => serde_json::json!({}),
                            };
                            let session_sent = sent.entry(session_id.clone()).or_default();
                            registration_accepted(
                                inner,
                                server,
                                &session_id,
                                &mut outbox,
                                session_sent,
                                &registration,
                                wanted,
                                local_record,
                                &answer,
                            )
                            .await;
                        }
                        "gone" => {
                            deleted_by_server(inner, server, &session_id, outbox, "registration")
                                .await;
                        }
                        "refused" => {
                            let detail = scrubbed(&format!(
                                "{}: {}",
                                entry.code.as_deref().unwrap_or("refused"),
                                entry.message.as_deref().unwrap_or("")
                            ));
                            registration_refused(inner, server, &session_id, outbox, detail);
                        }
                        other => {
                            warn!(
                                session_id = %session_id,
                                server = %server,
                                outcome = %other,
                                "a bulk registration outcome this daemon does not know; \
                                 the session is registered on its own"
                            );
                        }
                    }
                }
            }
            Err(err) => {
                // A chunk that took longer than the request timeout is not
                // sent whole again ((b) B2): the server is slow for this
                // many sessions at once, so the connection's chunks are
                // halved from now on, down to one session per request.
                if timed_out(&err) {
                    // Half of the chunk that timed out (not of the limit: a
                    // chunk smaller than the limit would be sent whole again).
                    let sent = end - at;
                    let smaller = sent / 2;
                    warn!(
                        event = "upstream_bulk_registration_timed_out",
                        server = %server,
                        sessions = sent,
                        next = smaller,
                        "a bulk registration timed out; its sessions are registered in smaller chunks"
                    );
                    if smaller >= 2 {
                        *route = BulkRoute::Available { limit: smaller };
                    } else {
                        // One session per request is the per-session route,
                        // which retries each on its own ((b) B1).
                        *route = BulkRoute::Skipped;
                    }
                    return Pass::Retry;
                }
                if let Some(smaller) = bulk_limit_of(&err) {
                    if smaller >= 1 && smaller < limit {
                        limit = smaller;
                        *route = BulkRoute::Available { limit };
                        continue;
                    }
                    *route = BulkRoute::Absent;
                    return Pass::Done;
                }
                match status_of(&err) {
                    // No route on this hub (it predates it): each session
                    // registers on its own for this connection, and the next
                    // connection probes once more.
                    Some(
                        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED,
                    ) => {
                        debug!(server = %server, "no bulk registration here; registering each session");
                        *route = BulkRoute::Absent;
                        return Pass::Done;
                    }
                    // `401`: the credential is not accepted (expired): the same
                    // as the per-session path's, which stops the pass and waits
                    // out the backoff while the credential is renewed. Never a
                    // fallback: it would be one failing PUT per session.
                    Some(reqwest::StatusCode::UNAUTHORIZED) => {
                        warn!(
                            server = %server,
                            error = %scrubbed_error(&err),
                            "the bulk registration was refused for its credential; nothing was written, retrying"
                        );
                        return Pass::Retry;
                    }
                    // `403`: valid and not allowed. Retrying cannot change it
                    // (the loop class OBS-M16 removes): nothing more is sent
                    // on this connection, once at warn with the hub's code.
                    // The sessions keep their outboxes, so the next connection
                    // (or a credential change, which reconnects) tries again.
                    Some(reqwest::StatusCode::FORBIDDEN) => {
                        warn!(
                            event = "upstream_bulk_registration_forbidden",
                            server = %server,
                            error = %scrubbed_error(&err),
                            "the server does not let this daemon register sessions; nothing is \
                             sent to it on this connection"
                        );
                        *route = BulkRoute::Forbidden;
                        return Pass::Done;
                    }
                    // `400`: the request is not what the route takes (no device
                    // id, no `sessions` array): this daemon's own bug. Say so,
                    // register per session for this connection, and try the
                    // route again on the next one (it is not marked absent
                    // for good).
                    Some(reqwest::StatusCode::BAD_REQUEST) => {
                        tracing::error!(
                            event = "upstream_bulk_registration_malformed",
                            server = %server,
                            error = %scrubbed_error(&err),
                            "the server called the bulk registration request malformed; \
                             registering each session on its own for this connection"
                        );
                        *route = BulkRoute::Skipped;
                        return Pass::Done;
                    }
                    _ => {}
                }
                warn!(
                    server = %server,
                    error = %scrubbed_error(&err),
                    "the bulk registration failed as a whole; nothing was written, retrying"
                );
                return retry_after(&err);
            }
        }
    }
    Pass::Done
}

/// What a registration is built from, and what the upload that follows reads.
struct Prepared {
    /// The session's `events.ahr`.
    events: PathBuf,
    /// The daemon's own recorder still runs.
    live: bool,
    /// The registration to send, as a daemon sends it.
    registration: DirectSessionRegistration,
    /// The daemon had a record of the session (else it is registered bare).
    local_record: bool,
}

/// Read what the registration of `session_id` says: its recording up to now
/// and the daemon's description of it. `Err` is what the pass does with the
/// session instead (it owes nothing, or its recording is not readable yet).
/// Shared by the per-session registration and the bulk one, so both send the
/// same body for a session.
async fn prepare_registration(
    inner: &Inner,
    server: &str,
    session_id: &str,
    outbox: &OutboxState,
    sent: &mut Sent,
) -> Result<Prepared, Pass> {
    // A session deleted on this machine (locally, or by a server it uploads
    // to) is not uploaded anywhere again: the origin stops uploading a
    // session it no longer holds and does not forward the deletion
    // (decision 6).
    if ah_rest_server::session_deletion::recording_marked_deleted(&inner.recordings_dir, session_id)
    {
        give_up(
            inner,
            server,
            session_id,
            outbox.clone(),
            "the session was deleted on this machine".to_string(),
        );
        return Err(Pass::Done);
    }
    let events = ah_rest_server::ahr_events::events_ahr_path(&inner.recordings_dir, session_id);
    let live = lock(&inner.live).contains(session_id);
    let len = std::fs::metadata(&events).map(|meta| meta.len()).unwrap_or(0);
    // Read only the blocks the recording gained since the last pass, one at a
    // time; a block still being written waits for the next pass. Reading the
    // whole recording each pass held all of it in memory, half a gigabyte for
    // a long session every half second (PMB-AREQ1, AH-MEM-CAP).
    if let Err(err) = sent.tail.catch_up(&events, len) {
        debug!(session_id = %session_id, error = %err, "the recording is not readable yet");
        return Err(Pass::Done);
    }
    sent.recorded = Some(sent.tail.lifecycle().clone());
    // A session the daemon cannot describe is still registered (AD-AREQ1),
    // bare: no host, agent or description. `local_record` says which.
    let Some(described) = local_step(
        inner,
        "describe",
        session_id,
        server,
        inner.local.describe(session_id),
    )
    .await
    else {
        return Err(Pass::RetrySession);
    };
    let local_record = described.is_some();
    // Either way it names this daemon (Fleet-Observability.md D6).
    let mut registration = DirectSessionRegistration {
        daemon: inner.config.daemon.clone(),
        ..described.unwrap_or_else(|| DirectSessionRegistration::bare(SessionStatus::Running))
    }
    .sanitized();
    // Its recorder is gone and the daemon has not caught up yet: the
    // session's own events say how it ended.
    if !live && !registration.status.is_terminal() {
        if let Some(status) = sent
            .recorded
            .as_ref()
            .and_then(|recorded| recorded.latest_status.clone())
            .filter(SessionStatus::is_terminal)
        {
            registration.status = status;
        }
    }
    if registration.status.is_terminal() && registration.ended_at.is_none() {
        registration.ended_at = Some(chrono::Utc::now());
    }
    let registration = registration.without_marks_unless_running();
    Ok(Prepared {
        events,
        live,
        registration,
        local_record,
    })
}

/// The server accepted `registration` of `session_id` (`answer` is its
/// per-session answer, or the bulk entry's `handle` in that shape): remember
/// it for this connection, persist that the session is registered, log it, and
/// adopt the name the server gave (SH-AREQ3). One place for both routes.
#[allow(clippy::too_many_arguments)]
async fn registration_accepted(
    inner: &Inner,
    server: &str,
    session_id: &str,
    outbox: &mut OutboxState,
    sent: &mut Sent,
    registration: &DirectSessionRegistration,
    wanted: RegistrationKey,
    local_record: bool,
    answer: &serde_json::Value,
) {
    sent.registration = Some(wanted);
    if !outbox.registered {
        outbox.registered = true;
        if let Err(err) = write_outbox(&inner.recordings_dir, session_id, server, outbox) {
            warn!(session_id = %session_id, server = %server, error = %err, "cannot persist the upload state");
        }
    }
    // With nothing left to upload no append will confirm that the server
    // takes the session again (FHA-M5), so the registration does.
    if outbox.acked >= sent.tail.records() {
        if sent.refusal.is_running() {
            info!(
                event = "upstream_session_accepted_again",
                session_id = %session_id,
                server = %server,
                "the server accepts the session again"
            );
        }
        accepted(inner, server, session_id, outbox.acked, sent);
    }
    let recovered = std::mem::take(&mut sent.registration_failing);
    log_registered(session_id, server, registration, local_record, recovered);
    log_owed_registered(inner, session_id, server);
    // SH-AREQ3: the name the server gave the session, when it is another one,
    // becomes its name here; the next registration (with every server)
    // carries it.
    local_step(
        inner,
        "adopt_name",
        session_id,
        server,
        adopt_registered_handle(
            inner.local.as_ref(),
            session_id,
            server,
            registration,
            answer,
        ),
    )
    .await;
}

/// The first registration `server` accepted for `session_id` since it became
/// owed: how long that took, at INFO (G1: a session owed while a backlog
/// uploaded waited for all of it).
fn log_owed_registered(inner: &Inner, session_id: &str, server: &str) {
    let owed_at = lock(&inner.owed_at).remove(&(session_id.to_string(), server.to_string()));
    if let Some(owed_at) = owed_at {
        info!(
            event = "upstream_session_owed_registered",
            session_id = %session_id,
            server = %server,
            latency_ms = owed_at.elapsed().as_millis() as u64,
            "the server registered the session this long after it became owed"
        );
    }
}

/// The server refused the registration of `session_id` for good (`400`,
/// `403`, `409`, or a bulk entry's `refused`): its upload there ends.
fn registration_refused(
    inner: &Inner,
    server: &str,
    session_id: &str,
    outbox: OutboxState,
    detail: String,
) {
    give_up(
        inner,
        server,
        session_id,
        outbox,
        format!("registration refused: {detail}"),
    );
}

/// Pay what `session_id` owes `server`, as far as possible now.
#[allow(clippy::too_many_arguments)]
async fn pay_session(
    inner: &Inner,
    client: &RestClient,
    server: &str,
    session_id: &str,
    mut outbox: OutboxState,
    sent: &mut Sent,
    step: Step,
    owed_seen: u64,
) -> Pass {
    let Prepared {
        events,
        live,
        registration,
        local_record,
    } = match prepare_registration(inner, server, session_id, &outbox, sent).await {
        Ok(prepared) => prepared,
        Err(pass) => return pass,
    };
    let Some(device_id) = inner.device_id.get() else {
        return Pass::Retry;
    };
    let headers = origin_headers(device_id);

    // Step 0: register (once per connection, and whenever the status or the
    // session's identity changes).
    let wanted = registration_key(&registration);
    if sent.registration.as_ref() != Some(&wanted) {
        let path = format!("/api/v1/sessions/{session_id}/direct");
        let result: Result<serde_json::Value, RestClientError> = with_timeout(
            inner,
            client.request_json_with_headers(
                reqwest::Method::PUT,
                &path,
                headers.clone(),
                Some(&registration),
            ),
        )
        .await;
        match result {
            Ok(answer) => {
                registration_accepted(
                    inner,
                    server,
                    session_id,
                    &mut outbox,
                    sent,
                    &registration,
                    wanted,
                    local_record,
                    &answer,
                )
                .await;
            }
            Err(err) if deleted_on_server(&err) => {
                return deleted_by_server(inner, server, session_id, outbox, "registration").await;
            }
            Err(err) if refusal_of(&err, RequestKind::Registration).is_some() => {
                let refusal =
                    refusal_of(&err, RequestKind::Registration).unwrap_or(Refusal::Bounded);
                if let Some(pass) =
                    after_refusal(refusal, sent, &err, session_id, server, "registration")
                {
                    return pass;
                }
                if refusal == Refusal::Permanent
                    && status_of(&err) == Some(reqwest::StatusCode::BAD_REQUEST)
                {
                    // A rule this daemon and that server disagree on: a bug
                    // to fix, not a refusal to retry ((b) B3).
                    error!(
                        event = "upstream_registration_rule_mismatch",
                        session_id = %session_id,
                        server = %server,
                        error = %scrubbed_error(&err),
                        "the server refused the session's registration by a rule this daemon's sanitized registration should pass"
                    );
                }
                registration_refused(inner, server, session_id, outbox, scrubbed_error(&err));
                return Pass::Done;
            }
            Err(err) => {
                return refused_or_failed(
                    inner,
                    server,
                    session_id,
                    outbox,
                    sent,
                    &err,
                    "registration",
                );
            }
        }
    }

    if step == Step::RegisterOnly {
        return Pass::Done;
    }

    // Step 1: upload the records past the server's acknowledgement, a batch
    // at a time, each read from the blocks that hold it; at most
    // `upload_batches_per_pass` of them, and none after another session
    // became owed (G1 f2). At least one is sent, so every pass advances.
    let total = sent.tail.records();
    let mut appends = 0usize;
    while outbox.acked < total {
        if appends > 0 {
            if inner.owed.load(std::sync::atomic::Ordering::SeqCst) != owed_seen {
                return Pass::MoreOwed { newly_owed: true };
            }
            if appends >= inner.config.upload_batches_per_pass {
                return Pass::MoreOwed { newly_owed: false };
            }
        }
        appends += 1;
        let start = outbox.acked;
        let end = start.saturating_add(inner.config.batch_records as u64).min(total);
        let batch = match sent.tail.read(&events, start, end) {
            Ok(batch) => batch,
            Err(err) => {
                debug!(session_id = %session_id, error = %err, "the recording is not readable yet");
                return Pass::Done;
            }
        };
        let mut frames = Vec::new();
        for (offset, record) in batch.iter().enumerate() {
            // A record's sequence number on the server is its ordinal in the
            // session's recording (1-based), and the server checks that an
            // agent event carries it. The local `event_idx` is the daemon's own
            // counter across all its sessions, so it is renumbered; the event
            // itself is sent unchanged.
            let mut record = upstream_record(record);
            if let Record::AgentEvent(event) = &mut record {
                event.event_idx = u32::try_from(start + offset as u64 + 1).unwrap_or(u32::MAX);
            }
            let mut bytes = Vec::new();
            if let Err(err) = record.write_to(&mut bytes) {
                warn!(session_id = %session_id, error = %err, "cannot encode a record");
                return Pass::Done;
            }
            frames.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            frames.extend_from_slice(&bytes);
        }
        let body = RecordingAppendRequest {
            frames,
            last_event_seq: end,
        };
        let result = with_timeout(
            inner,
            client.recording_append_with_headers(session_id, &body, headers.clone()),
        )
        .await;
        match result {
            Ok(answer) => {
                // The server holds every record up to `end` (ones it had are
                // dropped by its high-water mark).
                outbox.acked = answer.acknowledged_seq.max(end).min(total);
                accepted(inner, server, session_id, outbox.acked, sent);
                end_upload_streak(sent, session_id, server, outbox.acked);
                if let Err(err) = write_outbox(&inner.recordings_dir, session_id, server, &outbox) {
                    warn!(session_id = %session_id, server = %server, error = %err, "cannot persist the upload state");
                }
            }
            Err(err) if deleted_on_server(&err) => {
                return deleted_by_server(inner, server, session_id, outbox, "append").await;
            }
            Err(err) if status_of(&err) == Some(reqwest::StatusCode::CONFLICT) => {
                // Finalized there already (an earlier daemon finished it).
                end_upload_streak(sent, session_id, server, total);
                info!(
                    event = "upstream_session_already_finalized",
                    session_id = %session_id,
                    server = %server,
                    "the server already holds the session's finished recording"
                );
                outbox.acked = total;
                outbox.finalized = true;
                let _ = write_outbox(&inner.recordings_dir, session_id, server, &outbox);
                return Pass::Done;
            }
            Err(err) if status_of(&err) == Some(reqwest::StatusCode::NOT_FOUND) => {
                return refused_or_failed(inner, server, session_id, outbox, sent, &err, "upload");
            }
            Err(err) if refusal_of(&err, RequestKind::Append).is_some() => {
                let refusal = refusal_of(&err, RequestKind::Append).unwrap_or(Refusal::Bounded);
                if let Some(pass) = after_refusal(refusal, sent, &err, session_id, server, "append")
                {
                    return pass;
                }
                give_up(
                    inner,
                    server,
                    session_id,
                    outbox,
                    format!("upload refused: {}", scrubbed_error(&err)),
                );
                return Pass::Done;
            }
            Err(err) => {
                return refused_or_failed(inner, server, session_id, outbox, sent, &err, "upload");
            }
        }
    }

    // Step 3: finalize once the session ended and everything is acknowledged —
    // unless only the daemon's start stopped it, and its recorder may still
    // reconnect and make it run again (`crate::session_adoption`): until the
    // adoption window has passed, the server keeps taking its records.
    let held_for_adoption = sent
        .recorded
        .as_ref()
        .is_some_and(|recorded| awaits_adoption(recorded, inner.config.adoption_window));
    if !live && registration.status.is_terminal() && outbox.acked >= total && !held_for_adoption {
        let body = RecordingFinalizeRequest {
            final_event_seq: total,
        };
        match with_timeout(
            inner,
            client.recording_finalize_with_headers(session_id, &body, headers),
        )
        .await
        {
            Ok(_) => {
                accepted(inner, server, session_id, total, sent);
                end_upload_streak(sent, session_id, server, total);
                outbox.finalized = true;
                let _ = write_outbox(&inner.recordings_dir, session_id, server, &outbox);
                info!(
                    event = "upstream_session_finalized",
                    session_id = %session_id,
                    server = %server,
                    records = total,
                    "the session's recording is on the server"
                );
            }
            Err(err) if deleted_on_server(&err) => {
                return deleted_by_server(inner, server, session_id, outbox, "finalize").await;
            }
            Err(err) if finalize_count_mismatch(&err).is_some() && !sent.finalize_resynced => {
                // The server holds another number of records than this
                // finalize names ((b) B4): an append it applied after this
                // daemon gave the request up, or one it lost. Fewer: resume
                // the upload from its number (it keeps every record once, by
                // ordinal) and finalize again. More: this file is shorter
                // than what was sent (rewritten): give up, saying both.
                sent.finalize_resynced = true;
                let held = finalize_count_mismatch(&err).unwrap_or(0);
                if held < total {
                    warn!(
                        event = "upstream_session_finalize_resynced",
                        session_id = %session_id,
                        server = %server,
                        server_acked = held,
                        local = total,
                        "the server holds fewer records than the finalize named; resuming the upload from its number"
                    );
                    outbox.acked = held;
                    let _ = write_outbox(&inner.recordings_dir, session_id, server, &outbox);
                    return Pass::MoreOwed { newly_owed: false };
                }
                give_up(
                    inner,
                    server,
                    session_id,
                    outbox,
                    format!(
                        "finalize refused: {FINALIZE_SEQ_MISMATCH}: the server holds {held} records, \
                         this recording {total}"
                    ),
                );
            }
            Err(err) if status_of(&err) == Some(reqwest::StatusCode::NOT_FOUND) => {
                return refused_or_failed(
                    inner, server, session_id, outbox, sent, &err, "finalize",
                );
            }
            Err(err) if refusal_of(&err, RequestKind::Finalize).is_some() => {
                let refusal = refusal_of(&err, RequestKind::Finalize).unwrap_or(Refusal::Bounded);
                if finalize_count_mismatch(&err).is_none() {
                    if let Some(pass) =
                        after_refusal(refusal, sent, &err, session_id, server, "finalize")
                    {
                        return pass;
                    }
                }
                give_up(
                    inner,
                    server,
                    session_id,
                    outbox,
                    format!("finalize refused: {}", scrubbed_error(&err)),
                );
            }
            Err(err) => {
                return refused_or_failed(
                    inner, server, session_id, outbox, sent, &err, "finalize",
                );
            }
        }
    }
    Pass::Done
}

// ---------------------------------------------------------------------------
// What a server learns
// ---------------------------------------------------------------------------

/// The keys of a recorder's `session_metadata` event a server is sent: the
/// agent and the kind of workspace. Everything else it carries — the launch's
/// working directory and prompt, its repository starting point, its LLM
/// proxy — stays on this machine (`specs/Auto-Daemonization.md` § Daemon as
/// local proxy, item 6: the server learns the agent with its version and
/// model, the machine's name, the operator's description, the times, the
/// status and the events, never the working directory or the prompt).
const UPSTREAM_SESSION_METADATA_KEYS: &[&str] = &["agent", "workspace_provider"];

/// A session event as a server is sent it: [`UPSTREAM_SESSION_METADATA_KEYS`]
/// of a `session_metadata` event, every other event unchanged.
pub fn upstream_event(
    event: ah_rest_api_contract::SessionEvent,
) -> ah_rest_api_contract::SessionEvent {
    let ah_rest_api_contract::SessionEvent::Orchestration(mut orchestration) = event else {
        return event;
    };
    if orchestration.kind.as_slice() == b"session_metadata" {
        orchestration.payload = orchestration.payload.as_deref().map(|payload| {
            let kept = match serde_json::from_slice::<serde_json::Value>(payload) {
                Ok(serde_json::Value::Object(map)) => map
                    .into_iter()
                    .filter(|(key, _)| UPSTREAM_SESSION_METADATA_KEYS.contains(&key.as_str()))
                    .collect(),
                _ => serde_json::Map::new(),
            };
            serde_json::to_vec(&serde_json::Value::Object(kept)).unwrap_or_else(|_| b"{}".to_vec())
        });
    }
    ah_rest_api_contract::SessionEvent::Orchestration(orchestration)
}

/// A record of the local recording as a server is sent it: an agent event
/// through [`upstream_event`] (re-encoded only when that changed it), any
/// other record unchanged.
pub fn upstream_record(record: &Record) -> Record {
    let Record::AgentEvent(agent_event) = record else {
        return record.clone();
    };
    let Ok(event) =
        serde_json::from_slice::<ah_rest_api_contract::SessionEvent>(&agent_event.payload)
    else {
        return record.clone();
    };
    let sent = upstream_event(event.clone());
    if sent == event {
        return record.clone();
    }
    let mut changed = agent_event.clone();
    changed.payload = serde_json::to_vec(&sent).unwrap_or_else(|_| agent_event.payload.clone());
    Record::AgentEvent(changed)
}

// ---------------------------------------------------------------------------
// The reverse stream
// ---------------------------------------------------------------------------

type AttachInputs = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Vec<u8>>>>>;

/// Which catalog entry holds the reverse stream to each hub this daemon
/// reaches, by the hub id its `hello` names. Two entries that reach one hub by
/// two addresses would otherwise each hold a stream, and the hub, which keeps
/// one per machine, would end each as the other opened (observed: a stream
/// reopened every 20 ms, logged at INFO each time, on fleet hosts whose
/// catalog names the hub by its LAN name and its VPN address).
type HubsHeld = Arc<Mutex<HashMap<String, String>>>;

/// One catalog entry's hold on a hub in [`HubsHeld`], released when dropped:
/// when the stream ends, and also when its worker is aborted (the entry left the
/// catalog, or the daemon shuts down), so a standby entry never waits on a
/// holder that is gone.
struct HubHold {
    held: HubsHeld,
    hub: String,
    server: String,
}

impl Drop for HubHold {
    fn drop(&mut self) {
        let mut held = lock(&self.held);
        if held.get(&self.hub) == Some(&self.server) {
            held.remove(&self.hub);
        }
    }
}

/// Whether the `count`th reopening of a reverse stream is worth an INFO line:
/// the first and every power of two after it, so a stream that keeps being
/// reopened is reported at a falling rate instead of on every reopening.
fn reopen_is_reported(count: u64) -> bool {
    count.is_power_of_two()
}

async fn run_channel_worker(weak: std::sync::Weak<Inner>, server: String) {
    // The wait before the next attempt. It grows while the server refuses the
    // stream or ends it soon after opening, so a stream that keeps being
    // replaced is not reopened at wire speed.
    let mut backoff = Duration::ZERO;
    // How many times this worker reopened the stream after its first open.
    let mut reopens: u64 = 0;
    let mut opened_before = false;
    // The hub this entry reached last time, from its `hello`; and which other
    // entry was last reported as holding it, so standing by is said once.
    let mut hub_id: Option<String> = None;
    let mut reported_holder: Option<String> = None;
    loop {
        let Some(inner) = weak.upgrade() else { return };
        let Some(status) = inner.pool.status_of(&server) else {
            return;
        };
        // Another entry of this daemon holds the stream to the same hub: do
        // not open one, which would end it.
        let holder = hub_id.as_ref().and_then(|hub| {
            lock(&inner.hubs_held).get(hub).filter(|holder| **holder != server).cloned()
        });
        if let Some(holder) = holder {
            if reported_holder.as_deref() != Some(holder.as_str()) {
                info!(
                    event = "upstream_reverse_stream_shared",
                    server = %server,
                    holder = %holder,
                    "this server is the same hub as another catalog entry, which holds its reverse stream"
                );
                reported_holder = Some(holder);
            }
            let wait = inner.config.poll_interval;
            drop(inner);
            tokio::time::sleep(wait).await;
            continue;
        }
        let client = (status.state == ConnectionState::Online)
            .then(|| inner.pool.client(&server))
            .flatten();
        let Some(client) = client else {
            let wait = inner.config.poll_interval;
            drop(inner);
            tokio::time::sleep(wait).await;
            continue;
        };
        let Some(device_id) = inner.device_id.get().cloned() else {
            let wait = inner.config.poll_interval;
            drop(inner);
            tokio::time::sleep(wait).await;
            continue;
        };
        let headers = origin_headers(&device_id);
        let opened = with_timeout(
            &inner,
            client
                .open_event_stream_with_headers(&format!("/api/v1{DAEMON_CHANNEL_PATH}"), headers),
        )
        .await;
        let open_streams = inner.pool.open_streams();
        let mut stream = match opened {
            // Counted on the server's connection while it is open.
            Ok(stream) => {
                stream.holding(open_streams.open(&server, UpstreamStreamKind::ReverseStream))
            }
            Err(err) => {
                debug!(server = %server, error = %scrubbed_error(&err), "cannot open the reverse stream; retrying");
                backoff = next_channel_backoff(backoff, &inner.config);
                let wait = backoff;
                drop(inner);
                tokio::time::sleep(wait).await;
                continue;
            }
        };
        if !opened_before {
            info!(event = "upstream_reverse_stream_opened", server = %server, "reverse stream open");
            opened_before = true;
        } else {
            reopens += 1;
            if reopen_is_reported(reopens) {
                info!(
                    event = "upstream_reverse_stream_opened",
                    server = %server,
                    reopens,
                    "reverse stream reopened"
                );
            } else {
                debug!(server = %server, reopens, "reverse stream reopened");
            }
        }
        let opened_at = Instant::now();
        let config = inner.config.clone();
        let inputs: AttachInputs = Arc::default();
        let local = inner.local.clone();
        let hubs_held = inner.hubs_held.clone();
        let recordings_dir = inner.recordings_dir.clone();
        let statuses = inner.pool.status();
        let same_server = same_server_names(
            statuses.iter().map(|status| (status.name.as_str(), status.url.as_str())),
            &server,
        );
        let relayed_prompts = inner.relayed_prompts.clone();
        drop(inner);
        // This stream's hold on its hub for this daemon, and whether it found
        // another entry already holding it.
        let mut hold: Option<HubHold> = None;
        let mut shared = false;
        let reason = loop {
            let item = match tokio::time::timeout(config.channel_idle_timeout, stream.next()).await
            {
                Ok(Some(Ok(item))) => item,
                Ok(Some(Err(_))) => break "error",
                Ok(None) => break "eof",
                Err(_) => break "idle_timeout",
            };
            let SseItem::Event(event) = item else {
                continue;
            };
            if event.event.as_deref() == Some(DAEMON_CHANNEL_HELLO_EVENT) {
                let Ok(hello) = serde_json::from_str::<DaemonChannelHello>(&event.data) else {
                    continue;
                };
                let mut held = lock(&hubs_held);
                match held.get(&hello.hub_id) {
                    Some(other) if *other != server => shared = true,
                    _ => {
                        held.insert(hello.hub_id.clone(), server.clone());
                        drop(held);
                        hold = Some(HubHold {
                            held: hubs_held.clone(),
                            hub: hello.hub_id.clone(),
                            server: server.clone(),
                        });
                    }
                }
                hub_id = Some(hello.hub_id);
                if shared {
                    break "shared";
                }
                continue;
            }
            if event.event.as_deref() != Some(DAEMON_CHANNEL_REQUEST_EVENT) {
                continue;
            }
            let Ok(request) = serde_json::from_str::<DaemonChannelRequest>(&event.data) else {
                warn!(server = %server, "an unreadable reverse-stream request");
                continue;
            };
            let stream = StreamContext {
                client: &client,
                open_streams: &open_streams,
                device_id: &device_id,
                server: &server,
                same_server: &same_server,
                recordings_dir: &recordings_dir,
                relayed_prompts: &relayed_prompts,
            };
            handle_request(request, &stream, &local, &inputs);
        };
        // Every attachment of this stream ends with it, and so does its hold.
        lock(&inputs).clear();
        drop(hold);
        debug!(
            event = "upstream_reverse_stream_closed",
            server = %server,
            lived_ms = u64::try_from(opened_at.elapsed().as_millis()).unwrap_or(u64::MAX),
            reason,
            "reverse stream closed"
        );
        if shared {
            // The holder's stream was just replaced by this one; closing it
            // lets the holder reopen, and this entry stands by from now on.
            debug!(server = %server, "reverse stream closed: another entry holds this hub");
            if let Some(inner) = weak.upgrade() {
                let wait = inner.config.poll_interval;
                drop(inner);
                tokio::time::sleep(wait).await;
            }
            continue;
        }
        reported_holder = None;
        // A stream that lived a third of the idle timeout (one keep-alive
        // interval, 15 s, by default) was healthy: reopen it at once. One that
        // ended sooner is retried after a growing backoff.
        if opened_at.elapsed() >= config.channel_idle_timeout / 3 {
            backoff = Duration::ZERO;
            debug!(server = %server, "reverse stream closed; reopening");
        } else {
            backoff = next_channel_backoff(backoff, &config);
            debug!(
                server = %server,
                backoff = ?backoff,
                "reverse stream closed soon after opening; reopening after a backoff"
            );
            tokio::time::sleep(backoff).await;
        }
    }
}

/// What one reverse stream's requests are answered with: its connection,
/// this machine's device id, the catalog name holding the stream, every
/// catalog name of the same server ([`same_server_names`]) and the
/// recordings directory its uploads are recorded in.
struct StreamContext<'a> {
    client: &'a RestClient,
    /// Where an attachment's reply is counted while it streams.
    open_streams: &'a OpenStreams,
    device_id: &'a str,
    server: &'a str,
    same_server: &'a [String],
    recordings_dir: &'a Path,
    relayed_prompts: &'a Arc<RelayedPrompts>,
}

/// The catalog names that name the same server as `server` (the same
/// canonical URL, [`canonical_server_url`]), `server` among them: one
/// reverse stream serves them all, and a session may have been uploaded
/// under any of them. `servers` are the `(name, url)` pairs of the catalog.
fn same_server_names<'a>(
    servers: impl IntoIterator<Item = (&'a str, &'a str)>,
    server: &str,
) -> Vec<String> {
    let servers: Vec<(&str, String)> = servers
        .into_iter()
        .map(|(name, url)| (name, canonical_server_url(url)))
        .collect();
    let key = servers.iter().find(|(name, _)| *name == server).map(|(_, url)| url.clone());
    let mut names: Vec<String> = servers
        .iter()
        .filter(|(_, url)| key.as_ref() == Some(url))
        .map(|(name, _)| (*name).to_string())
        .collect();
    if !names.iter().any(|name| name == server) {
        names.push(server.to_string());
    }
    names
}

fn handle_request(
    request: DaemonChannelRequest,
    stream: &StreamContext<'_>,
    local: &Arc<dyn LocalSessions>,
    inputs: &AttachInputs,
) {
    let (client, device_id) = (stream.client, stream.device_id);
    match request {
        DaemonChannelRequest::Diff { id, session_id } => {
            let local = local.clone();
            answer_json(
                client,
                device_id,
                id,
                "diff",
                ah_rest_server::session_git::relayed(async move { local.diff(&session_id).await }),
            );
        }
        DaemonChannelRequest::Logs {
            id,
            session_id,
            query,
        } => {
            let local = local.clone();
            answer_json(client, device_id, id, "logs", async move {
                local.logs(&session_id, &query).await
            });
        }
        DaemonChannelRequest::Participants { id, session_id } => {
            let local = local.clone();
            answer_json(
                client,
                device_id,
                id,
                "participants",
                ah_rest_server::session_git::relayed(async move {
                    local.participants(&session_id).await
                }),
            );
        }
        DaemonChannelRequest::FsSnapshots {
            id,
            session_id,
            query,
        } => {
            let local = local.clone();
            answer_json(
                client,
                device_id,
                id,
                "snapshots",
                ah_rest_server::session_git::relayed(async move {
                    local.fs_snapshots(&session_id, &query).await
                }),
            );
        }
        DaemonChannelRequest::Files {
            id,
            session_id,
            query,
        } => {
            let local = local.clone();
            answer_json(
                client,
                device_id,
                id,
                "files",
                ah_rest_server::session_git::relayed(async move {
                    local.files(&session_id, &query).await
                }),
            );
        }
        DaemonChannelRequest::FileMetadata {
            id,
            session_id,
            path,
            query,
        } => {
            let local = local.clone();
            answer_json(
                client,
                device_id,
                id,
                "file metadata",
                ah_rest_server::session_git::relayed(async move {
                    local.file_metadata(&session_id, &path, &query).await
                }),
            );
        }
        DaemonChannelRequest::FileContent {
            id,
            session_id,
            path,
            query,
        } => {
            let local = local.clone();
            answer_json(client, device_id, id, "file content", async move {
                local.file_content(&session_id, &path, &query).await
            });
        }
        DaemonChannelRequest::FileDiff {
            id,
            session_id,
            path,
            query,
        } => {
            let local = local.clone();
            answer_json(
                client,
                device_id,
                id,
                "file diff",
                ah_rest_server::session_git::relayed(async move {
                    local.file_diff(&session_id, &path, &query).await
                }),
            );
        }
        DaemonChannelRequest::Attach {
            id,
            session_id,
            attach,
        } => {
            let (input_tx, input_rx) = mpsc::unbounded_channel();
            lock(inputs).insert(id.clone(), input_tx);
            let client = client.clone();
            let local = local.clone();
            let headers = origin_headers(device_id);
            let inputs = inputs.clone();
            // The reply is a request body streamed for the attachment's whole
            // life, so it is counted on the server's connection until then.
            let open = stream.open_streams.open(stream.server, UpstreamStreamKind::AttachReply);
            tokio::spawn(async move {
                let _open = open;
                serve_attach(&client, headers, &local, &id, &session_id, attach, input_rx).await;
                lock(&inputs).remove(&id);
            });
        }
        DaemonChannelRequest::AttachInput { id, data } => {
            use base64::Engine as _;
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else {
                return;
            };
            if let Some(tx) = lock(inputs).get(&id) {
                let _ = tx.send(bytes);
            }
        }
        DaemonChannelRequest::AttachClose { id } => {
            lock(inputs).remove(&id);
        }
        DaemonChannelRequest::Prompt {
            id,
            session_id,
            mut request,
            sent_at_ms,
        } => {
            // The server always names the operation; one that predates that
            // gets an id from its request, so its answer can name it too.
            let operation_id =
                request.operation_id.get_or_insert_with(|| format!("relay-{id}")).clone();
            // When it arrived, beside when the server sent it (G1 f4): the
            // reverse stream's carry time, the two hosts' clock skew included.
            let received_at_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
            info!(
                event = "upstream_relayed_prompt_arrived",
                server = %stream.server,
                request_id = %id,
                operation_id = %operation_id,
                session_id = %session_id,
                sent_at_ms = ?sent_at_ms,
                received_at_ms,
                carry_ms_including_clock_skew =
                    ?sent_at_ms.map(|sent| received_at_ms as i64 - sent as i64),
                "a prompt relayed by the server arrived"
            );
            // A delivery, not a read: not run as a relayed read, which only
            // shortens inspection waits. Only a session this machine sends to
            // this server, as for `sessionDeleted`: a server may write only to
            // what it was given, or any server in this machine's catalog could
            // drive any of its sessions.
            let local = local.clone();
            let prompts = stream.relayed_prompts.clone();
            let sent_there = sent_to(stream.recordings_dir, &session_id, stream.same_server);
            let target = PushTarget {
                client: client.clone(),
                device_id: device_id.to_string(),
            };
            answer_json(client, device_id, id, "prompt", async move {
                prompt_for_server(
                    sent_there,
                    relay_prompt(prompts, local, session_id, operation_id, request, target),
                )
                .await
            });
        }
        DaemonChannelRequest::ManagerDecision {
            id,
            session_id,
            request,
        } => {
            // A delivery, as a prompt is, and only for a session this machine
            // sends to this server: a server may write only to what it was
            // given. The checks (the claim, the wait, the session's own
            // consent) are this machine's, made by `manager_decision`.
            let local = local.clone();
            let sent_there = sent_to(stream.recordings_dir, &session_id, stream.same_server);
            answer_json(client, device_id, id, "manager decision", async move {
                prompt_for_server(sent_there, async move {
                    local.manager_decision(&session_id, request).await
                })
                .await
            });
        }
        DaemonChannelRequest::GateDecision {
            id,
            session_id,
            decision,
        } => {
            // A delivery, as a manager decision is, and only for a session
            // this machine sends to this server. Never relayed further.
            let local = local.clone();
            let sent_there = sent_to(stream.recordings_dir, &session_id, stream.same_server);
            answer_json(client, device_id, id, "gate decision", async move {
                prompt_for_server(sent_there, async move {
                    local.gate_decision(&session_id, decision).await
                })
                .await
            });
        }
        DaemonChannelRequest::ViewerIntent {
            id,
            session_id,
            intent,
        } => {
            // A delivery to this machine's own viewers, only for a session this
            // machine sends to this server, as for a manager decision.
            let local = local.clone();
            let sent_there = sent_to(stream.recordings_dir, &session_id, stream.same_server);
            answer_json(client, device_id, id, "viewer intent", async move {
                prompt_for_server(sent_there, async move {
                    local.viewer_intent(&session_id, intent).await
                })
                .await
            });
        }
        DaemonChannelRequest::ClaimItem {
            id,
            session_id,
            item_id,
            claimant,
        } => {
            // A claim decides who may deliver to the session, so it follows
            // the delivery's rule: only for a session this machine sends
            // to this server. It is taken in this machine's own claims, where
            // its own scheduler claims too.
            let local = local.clone();
            let sent_there = sent_to(stream.recordings_dir, &session_id, stream.same_server);
            answer_json(client, device_id, id, "claim", async move {
                prompt_for_server(sent_there, async move {
                    local.claim_item(&session_id, &item_id, &claimant).await
                })
                .await
            });
        }
        DaemonChannelRequest::ReleaseClaim {
            id,
            session_id,
            item_id,
            claimant,
        } => {
            let local = local.clone();
            let sent_there = sent_to(stream.recordings_dir, &session_id, stream.same_server);
            answer_json(client, device_id, id, "claim release", async move {
                prompt_for_server(sent_there, async move {
                    local.release_claim(&session_id, &item_id, &claimant).await
                })
                .await
            });
        }
        DaemonChannelRequest::StandingDigest {
            id,
            session_id,
            digest,
        } => {
            // A write into the session's queue, so only for a session this
            // machine sends to this server, as for a prompt: a server may
            // write only to what it was given
            // (Agent-Notification-Channel.md ANC-AREQ3, "only for a session
            // it registered with that hub").
            let local = local.clone();
            let sent_there = sent_to(stream.recordings_dir, &session_id, stream.same_server);
            answer_json(client, device_id, id, "standing digest", async move {
                prompt_for_server(sent_there, async move {
                    local.standing_digest(&session_id, &digest).await
                })
                .await
            });
        }
        DaemonChannelRequest::StopManager {
            id,
            session_id,
            item_id,
        } => {
            // A stop decides who may deliver to the session, as a claim does,
            // so it follows the claim's rule: only for a session this machine
            // sends to this server.
            let local = local.clone();
            let sent_there = sent_to(stream.recordings_dir, &session_id, stream.same_server);
            answer_json(client, device_id, id, "stop manager", async move {
                prompt_for_server(sent_there, async move {
                    local.stop_manager(&session_id, &item_id).await
                })
                .await
            });
        }
        DaemonChannelRequest::SessionDeleted { id, session_id } => {
            let local = local.clone();
            let sent_there = sent_to(stream.recordings_dir, &session_id, stream.same_server);
            let server = stream.server.to_string();
            answer_json(client, device_id, id, "session deletion", async move {
                delete_for_server(local.as_ref(), &server, &session_id, sent_there).await
            });
        }
    }
}

/// The status and body a `viewerIntent` answer carries: `delivered` or
/// `no-viewer` (`specs/REST-Service/API.md`, daemon-channel kind
/// `viewerIntent`), or the registry's refusal as a `400` with its code.
fn viewer_intent_answer(outcome: Result<DeliverOutcome, DashboardRefusal>) -> DaemonDiffAnswer {
    match outcome {
        Ok(DeliverOutcome::Delivered { .. }) => DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({ "outcome": "delivered" }),
        },
        Ok(DeliverOutcome::NoViewer) => DaemonDiffAnswer {
            status: 200,
            body: serde_json::json!({ "outcome": "no-viewer" }),
        },
        Err(refusal) => DaemonDiffAnswer {
            status: 400,
            body: serde_json::json!({ "code": refusal.code, "message": refusal.message }),
        },
    }
}

/// Answer a server's `prompt`, `managerDecision`, `gateDecision`,
/// `claimItem`, `releaseClaim` or `stopManager` (specs/REST-Service/API.md,
/// daemon-channel kinds of those names): `deliver` for a
/// session this machine sends to that server
/// (`sent_there`, [`sent_to`]), `404 session_not_found` for any other, which
/// is not delivered. The answer does not say whether the session exists here.
/// The prompts relayed down the reverse streams that are still being
/// delivered (G1 f4), by operation id, and the bounds on them.
pub(crate) struct RelayedPrompts {
    in_flight: Mutex<HashSet<String>>,
    budget: Duration,
    max_in_flight: usize,
    /// Every operation a server relayed here, for telling that server when
    /// its prompt gets further into the agent after it was answered
    /// ([`push_prompt_status`]): by operation id, oldest first, bounded.
    relayed: Mutex<RelayedOperations>,
}

/// How many relayed operations are remembered for their later status, and
/// for how long.
const RELAYED_OPERATIONS_KEPT: usize = 4096;
const RELAYED_OPERATION_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
struct RelayedOperations {
    by_operation: HashMap<String, RelayedOperation>,
    order: std::collections::VecDeque<String>,
}

/// A relayed operation: its session, where to tell its server, and how far
/// that server has been told it got.
struct RelayedOperation {
    session_id: String,
    target: PushTarget,
    told: u8,
    relayed_at: Instant,
}

/// The server a relayed prompt came from, as its reverse stream reaches it.
#[derive(Clone)]
pub(crate) struct PushTarget {
    client: RestClient,
    device_id: String,
}

/// How far a `promptStatus` says a prompt got; a server is told only of
/// progress.
fn prompt_status_rank(status: &str) -> u8 {
    match status {
        "processed" => 3,
        "delivered" => 2,
        "accepted" => 1,
        _ => 0,
    }
}

/// The `promptStatus` an answer to a relayed prompt reports: the field, or
/// `delivered` for an accepted answer from a server that predates it.
fn answered_prompt_status(answer: &DaemonDiffAnswer) -> Option<String> {
    if !(200..300).contains(&answer.status) {
        return None;
    }
    if let Some(status) = answer.body.get("promptStatus").and_then(serde_json::Value::as_str) {
        return Some(status.to_string());
    }
    (answer.body.get("accepted").and_then(serde_json::Value::as_bool) == Some(true))
        .then(|| "delivered".to_string())
}

/// How [`RelayedPrompts::admit`] took a relayed prompt.
enum RelayAdmission {
    /// Deliver it; the guard ends its entry however the delivery ends.
    Deliver(InFlightPrompt),
    /// The same operation is still being delivered: no second delivery.
    AlreadyInFlight,
    /// At [`RelayedPrompts::max_in_flight`]: nothing is started.
    Busy,
}

/// An operation's entry in [`RelayedPrompts`], removed when this drops: on
/// the delivery's success, its error, a panic and a cancellation alike.
struct InFlightPrompt {
    prompts: Arc<RelayedPrompts>,
    operation_id: String,
}

impl Drop for InFlightPrompt {
    fn drop(&mut self) {
        lock(&self.prompts.in_flight).remove(&self.operation_id);
    }
}

impl RelayedPrompts {
    fn new(budget: Duration, max_in_flight: usize) -> Self {
        Self {
            in_flight: Mutex::new(HashSet::new()),
            budget,
            max_in_flight,
            relayed: Mutex::default(),
        }
    }

    /// Remember `operation_id` of `session_id`, relayed by `target`'s server.
    fn remember(&self, operation_id: &str, session_id: &str, target: PushTarget) {
        let mut relayed = lock(&self.relayed);
        let now = Instant::now();
        if !relayed.by_operation.contains_key(operation_id) {
            relayed.order.push_back(operation_id.to_string());
        }
        relayed.by_operation.insert(
            operation_id.to_string(),
            RelayedOperation {
                session_id: session_id.to_string(),
                target,
                told: 0,
                relayed_at: now,
            },
        );
        while let Some(oldest) = relayed.order.front().cloned() {
            let stale = relayed
                .by_operation
                .get(&oldest)
                .is_none_or(|op| now.duration_since(op.relayed_at) > RELAYED_OPERATION_TTL);
            if !stale && relayed.order.len() <= RELAYED_OPERATIONS_KEPT {
                break;
            }
            relayed.order.pop_front();
            relayed.by_operation.remove(&oldest);
        }
    }

    /// Note that `operation_id`'s server knows it got as far as
    /// `prompt_status`; the target to tell when this is news to it.
    fn progressed(
        &self,
        operation_id: &str,
        session_id: &str,
        prompt_status: &str,
    ) -> Option<PushTarget> {
        let rank = prompt_status_rank(prompt_status);
        let mut relayed = lock(&self.relayed);
        let op = relayed.by_operation.get_mut(operation_id)?;
        if op.session_id != session_id || op.told >= rank {
            return None;
        }
        op.told = rank;
        Some(op.target.clone())
    }

    /// Note what `operation_id`'s server learned from its answer.
    fn answered(&self, operation_id: &str, session_id: &str, answer: &DaemonDiffAnswer) {
        if let Some(status) = answered_prompt_status(answer) {
            let _ = self.progressed(operation_id, session_id, &status);
        }
    }

    fn admit(self: &Arc<Self>, operation_id: &str) -> RelayAdmission {
        let mut in_flight = lock(&self.in_flight);
        if in_flight.contains(operation_id) {
            return RelayAdmission::AlreadyInFlight;
        }
        if in_flight.len() >= self.max_in_flight {
            return RelayAdmission::Busy;
        }
        in_flight.insert(operation_id.to_string());
        RelayAdmission::Deliver(InFlightPrompt {
            prompts: self.clone(),
            operation_id: operation_id.to_string(),
        })
    }

    fn len(&self) -> usize {
        lock(&self.in_flight).len()
    }
}

/// How long a refused relayed prompt's sender waits before it retries
/// ([`RelayAdmission::Busy`]).
const RELAYED_PROMPT_BUSY_RETRY_AFTER_SECS: u64 = 5;

/// Deliver a relayed prompt, answering within the answer budget (G1 f4).
///
/// The delivery runs as a task of its own: the local delivery path (its
/// admission, its journal, the wait for an earlier ordered input, a resume)
/// took longer than the server's 30 s wait on a busy machine, and the
/// server reported no answer though the prompt went on to be delivered. Past
/// the budget the answer says the delivery is under way (`delivery_uncertain`,
/// `originQueued`), and a retry with the same operation id gets the settled
/// outcome from the journal. While the operation is still being delivered
/// here, a retry gets the same answer without a second delivery. A daemon
/// stopped before the delivery settles leaves what the journal holds: a
/// prompt not yet in it is delivered by the next retry; one in it is
/// delivered when its session's consumer registers or by the next retry; one
/// in flight stays uncertain until an operator reconciles it.
async fn relay_prompt(
    prompts: Arc<RelayedPrompts>,
    local: Arc<dyn LocalSessions>,
    session_id: String,
    operation_id: String,
    request: SessionPromptRequest,
    target: PushTarget,
) -> DaemonDiffAnswer {
    prompts.remember(&operation_id, &session_id, target);
    let entry = match prompts.admit(&operation_id) {
        RelayAdmission::Deliver(entry) => entry,
        RelayAdmission::AlreadyInFlight => {
            return still_delivering(&session_id, &operation_id, prompts.budget);
        }
        RelayAdmission::Busy => {
            warn!(
                event = "upstream_relayed_prompt_busy",
                operation_id = %operation_id,
                session_id = %session_id,
                in_flight = prompts.len(),
                "a relayed prompt was refused: as many are being delivered as this daemon takes"
            );
            return DaemonDiffAnswer {
                status: 429,
                body: serde_json::json!({
                    "code": "origin_busy",
                    "message": "the machine running this session is delivering as many relayed \
                                prompts as it takes; nothing was sent, retry",
                    "retryAfterSeconds": RELAYED_PROMPT_BUSY_RETRY_AFTER_SECS,
                    "operationId": operation_id,
                }),
            };
        }
    };
    let started = Instant::now();
    let budget = prompts.budget;
    let (task_session, task_operation) = (session_id.clone(), operation_id.clone());
    let task_prompts = Arc::clone(&prompts);
    let mut delivery = tokio::spawn(async move {
        let _entry = entry;
        let answer = local.prompt(&task_session, request).await;
        let elapsed = started.elapsed();
        // Settled after its server was answered that it is still being
        // delivered: tell the server how far it got.
        if elapsed > budget {
            if let Some(status) = answered_prompt_status(&answer) {
                if let Some(target) =
                    task_prompts.progressed(&task_operation, &task_session, &status)
                {
                    push_prompt_status(&target, &task_session, &task_operation, &status).await;
                }
            }
        }
        info!(
            event = "upstream_relayed_prompt_settled",
            operation_id = %task_operation,
            session_id = %task_session,
            status = answer.status,
            accepted = ?answer.body.get("accepted").and_then(serde_json::Value::as_bool),
            elapsed_ms = elapsed.as_millis() as u64,
            over_budget = elapsed > budget,
            "a relayed prompt's delivery settled"
        );
        answer
    });
    match tokio::time::timeout(budget, &mut delivery).await {
        Ok(Ok(answer)) => {
            prompts.answered(&operation_id, &session_id, &answer);
            answer
        }
        Ok(Err(err)) => DaemonDiffAnswer {
            status: 500,
            body: serde_json::json!({
                "code": "origin_delivery_failed",
                "message": format!("the delivery ended without an answer: {err}"),
                "operationId": operation_id,
            }),
        },
        // The delivery goes on: dropping the handle does not cancel it.
        Err(_) => still_delivering(&session_id, &operation_id, budget),
    }
}

/// The answer for a relayed prompt still being delivered here (G1 f4): not
/// accepted yet, the delivery uncertain, and the operation to ask about.
fn still_delivering(session_id: &str, operation_id: &str, budget: Duration) -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 200,
        body: serde_json::json!({
            "sessionId": session_id,
            "accepted": false,
            "operationId": operation_id,
            "deliveryState": "pending",
            "stopReason": "delivery_uncertain",
            "stopDetail": format!(
                "the machine running this session is still delivering it (its answer budget is \
                 {} s); retry with this operationId for the outcome",
                budget.as_secs()
            ),
            "originQueued": true,
        }),
    }
}

async fn prompt_for_server(
    sent_there: bool,
    deliver: impl std::future::Future<Output = DaemonDiffAnswer>,
) -> DaemonDiffAnswer {
    if !sent_there {
        return DaemonDiffAnswer {
            status: 404,
            body: serde_json::json!({
                "code": "session_not_found",
                "message": "this machine does not send this session to this server",
            }),
        };
    }
    deliver.await
}

/// Whether this machine uploads `session_id` to the server whose catalog
/// names are `names`: an outbox exists under one of them. Every catalog
/// entry is owed every session started while it is configured.
fn sent_to(recordings_dir: &Path, session_id: &str, names: &[String]) -> bool {
    ah_rest_server::ahr_events::is_safe_session_id_component(session_id)
        && names.iter().any(|name| outbox_path(recordings_dir, session_id, name).is_file())
}

/// Answer a server's `sessionDeleted` for `session_id` (operator decision,
/// 2026-11-12, `specs/Session-Activity-States.md` § How an execution ends,
/// decision 6): delete this machine's copy and answer `204`, the
/// acknowledgement, once it holds none; any failure is a `500`, which the
/// server keeps for the next stream.
///
/// Only a session this machine sent that server is deleted. The server can
/// delete only what it was given, so a request for any other session is
/// answered `204` with nothing deleted: this machine holds no copy of it on
/// that server's behalf, and another server's session is not that server's
/// to delete. (A server reached by two catalog entries with different
/// addresses, whose stream is held by an entry added after the session
/// ended, is answered the same way, and this machine keeps its copy: the
/// entries share a stream through the hub id of its `hello`, which is not
/// known per entry.)
async fn delete_for_server(
    local: &dyn LocalSessions,
    server: &str,
    session_id: &str,
    sent_there: bool,
) -> DaemonDiffAnswer {
    // The id is the server's text: logged only when it is a plain id.
    let loggable = ah_rest_server::handlers::direct_sessions::loggable_id(session_id);
    let acknowledged = || DaemonDiffAnswer {
        status: 204,
        body: serde_json::Value::Null,
    };
    if !sent_there {
        info!(
            event = "upstream_session_deletion_not_ours",
            session_id = %loggable,
            server = %server,
            "a server deleted a session this machine did not send it; nothing is deleted here"
        );
        return acknowledged();
    }
    match local.delete_session(session_id).await {
        Ok(()) => {
            info!(
                event = "upstream_session_deleted_here",
                session_id = %loggable,
                server = %server,
                "a server deleted the session; this machine deleted its copy"
            );
            acknowledged()
        }
        Err(reason) => {
            let reason = scrubbed(&reason);
            warn!(
                event = "upstream_session_not_deleted_here",
                session_id = %loggable,
                server = %server,
                reason = %reason,
                "a server deleted the session, but this machine could not delete its copy; the \
                 server asks again"
            );
            DaemonDiffAnswer {
                status: 500,
                body: serde_json::json!({"code": "session_not_deleted", "message": reason}),
            }
        }
    }
}

/// Compute a request's one JSON answer and post it back for request `id`.
fn answer_json(
    client: &RestClient,
    device_id: &str,
    id: String,
    what: &'static str,
    answer: impl std::future::Future<Output = DaemonDiffAnswer> + Send + 'static,
) {
    let client = client.clone();
    let headers = origin_headers(device_id);
    tokio::spawn(async move {
        let answer = answer.await;
        let path = format!("/api/v1{DAEMON_CHANNEL_PATH}/{id}");
        let result: Result<serde_json::Value, RestClientError> = client
            .request_json_with_headers(reqwest::Method::POST, &path, headers, Some(&answer))
            .await;
        if let Err(err) = result {
            // Only worth a debug line: the requester times out.
            debug!(error = %err, "could not deliver a {what} answer");
        }
    });
}

/// Tell the server a relayed prompt came from that it got as far as
/// `prompt_status` (`POST /api/v1/daemon-channel/prompt-status`): the server
/// republishes it on the session's event stream. Best effort, like an
/// answer: a server that cannot be reached learns it from a retry.
async fn push_prompt_status(
    target: &PushTarget,
    session_id: &str,
    operation_id: &str,
    prompt_status: &str,
) {
    let push = ah_rest_api_contract::PromptStatusPush {
        session_id: session_id.to_string(),
        operation_id: operation_id.to_string(),
        prompt_status: prompt_status.to_string(),
    };
    let path = format!(
        "/api/v1{}",
        ah_rest_api_contract::DAEMON_CHANNEL_PROMPT_STATUS_PATH
    );
    let result: Result<serde_json::Value, RestClientError> = target
        .client
        .request_json_with_headers(
            reqwest::Method::POST,
            &path,
            origin_headers(&target.device_id),
            Some(&push),
        )
        .await;
    match result {
        Ok(_) => info!(
            event = "upstream_relayed_prompt_status_pushed",
            operation_id = %operation_id,
            session_id = %session_id,
            prompt_status = %prompt_status,
            "told the server a prompt it relayed got further into the agent"
        ),
        Err(err) => debug!(
            error = %err,
            operation_id = %operation_id,
            "could not tell the server a relayed prompt's later status"
        ),
    }
}

/// Forward this machine's prompt status changes ([`LocalSessions::prompt_status_changes`])
/// of the operations servers relayed here to those servers, until the
/// upstream ends.
async fn forward_prompt_status(
    prompts: std::sync::Weak<RelayedPrompts>,
    mut changes: tokio::sync::broadcast::Receiver<ah_rest_server::models::PromptStatusChange>,
) {
    loop {
        let change = match changes.recv().await {
            Ok(change) => change,
            // A lagged receiver skips what it missed: a retry tells those.
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        let Some(prompts) = prompts.upgrade() else {
            return;
        };
        let status = change.prompt_status.as_str();
        let target = prompts.progressed(&change.operation_id, &change.session_id, status);
        drop(prompts);
        if let Some(target) = target {
            push_prompt_status(&target, &change.session_id, &change.operation_id, status).await;
        }
    }
}

/// Serve one attachment: answer, then stream the session's terminal to the
/// server while its input comes back down the reverse stream.
async fn serve_attach(
    client: &RestClient,
    headers: reqwest::header::HeaderMap,
    local: &Arc<dyn LocalSessions>,
    id: &str,
    session_id: &str,
    attach: ah_connectivity::control_messages::AttachSessionTerminal,
    mut input: mpsc::UnboundedReceiver<Vec<u8>>,
) {
    // Anything unrecognised is read-only: a mode string this build does not
    // know is not permission to type.
    let read_write = matches!(attach.mode.as_str(), "rw" | "readwrite");
    let (out_tx, out_rx) = mpsc::channel::<Result<Vec<u8>, std::io::Error>>(64);
    // The screen snapshot unless the attach asked for no backlog or a byte
    // count (which the retained frames serve).
    let snapshot = matches!(attach.backlog.as_deref(), None | Some("") | Some("screen"));
    let subscription = if snapshot {
        local.subscribe_screen(session_id).await
    } else {
        local.subscribe_pty(session_id).await.map(|(backlog, live)| (backlog, live, 0))
    };
    let (backlog, mut live, skip) = match subscription {
        Ok(subscription) => subscription,
        Err(reason) => {
            let refusal = ControlMessage::AttachErr(AttachErr {
                code: "no_live_execution".to_string(),
                message: Some(reason),
            });
            let _ = out_tx.send(Ok(frame_attach_answer(&refusal))).await;
            drop(out_tx);
            let body = tokio_stream_from(out_rx);
            let _ = client
                .post_byte_stream(
                    &format!("/api/v1{DAEMON_CHANNEL_PATH}/{id}"),
                    headers,
                    DAEMON_ATTACH_STREAM_CONTENT_TYPE,
                    body,
                )
                .await;
            return;
        }
    };
    // Listed among the session's attachments until the attachment ends.
    let _presence = local.relayed_attachment(session_id, read_write);
    let ok = ControlMessage::AttachOk(AttachOk {
        execution_id: session_id.to_string(),
        cols: attach.cols,
        rows: attach.rows,
        connection_epoch: attach.connection_epoch,
    });
    let path = format!("/api/v1{DAEMON_CHANNEL_PATH}/{id}");
    let post = {
        let client = client.clone();
        let body = tokio_stream_from(out_rx);
        tokio::spawn(async move {
            client
                .post_byte_stream(&path, headers, DAEMON_ATTACH_STREAM_CONTENT_TYPE, body)
                .await
        })
    };
    let skip_backlog = attach.backlog.as_deref() == Some("none");
    // What the snapshot already painted is not sent again.
    let mut resent = ah_rest_server::task_socket::ResentFilter::new(skip);
    let downstream = async {
        if out_tx.send(Ok(frame_attach_answer(&ok))).await.is_err() {
            return;
        }
        if !skip_backlog {
            for frame in backlog {
                if out_tx.send(Ok(frame.to_length_prefixed_bytes())).await.is_err() {
                    return;
                }
            }
        }
        loop {
            match live.recv().await {
                Ok(frame) => {
                    let Some(frame) = resent.admit(frame) else {
                        continue;
                    };
                    let exit = matches!(frame, TaskManagerMessage::PtyExit(_));
                    if out_tx.send(Ok(frame.to_length_prefixed_bytes())).await.is_err() || exit {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    };
    let upstream = async {
        let mut carried: Vec<u8> = Vec::new();
        while let Some(bytes) = input.recv().await {
            carried.extend_from_slice(&bytes);
            while carried.len() >= 4 {
                let len =
                    u32::from_le_bytes(carried[0..4].try_into().expect("four bytes")) as usize;
                if len > 1024 * 1024 {
                    carried.clear();
                    break;
                }
                if carried.len() < 4 + len {
                    break;
                }
                let frame: Vec<u8> = carried.drain(..4 + len).collect();
                let mut reader = frame.as_slice();
                let Ok(message) = TaskManagerMessage::read_from(&mut reader).await else {
                    continue;
                };
                match message {
                    // Read-only is enforced here, on the machine running the
                    // session, whatever the server let through.
                    TaskManagerMessage::InjectInput(data) if read_write => {
                        local.inject_bytes(session_id, &data).await;
                    }
                    TaskManagerMessage::PtyResize((cols, rows)) => {
                        local.inject_resize(session_id, cols, rows).await;
                    }
                    _ => {}
                }
            }
        }
    };
    tokio::select! {
        _ = downstream => {}
        _ = upstream => {}
    }
    drop(out_tx);
    post.abort();
}

fn tokio_stream_from(
    mut rx: mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static {
    futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

// ---------------------------------------------------------------------------
// The daemon's own sessions, from its REST state
// ---------------------------------------------------------------------------

/// The status and JSON body of one of the daemon's own REST answers.
async fn json_answer(
    response: Result<axum::response::Response, ah_rest_server::error::ServerError>,
) -> DaemonDiffAnswer {
    use axum::response::IntoResponse as _;
    let response = response.unwrap_or_else(|err| err.into_response());
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(serde_json::Value::Null);
    DaemonDiffAnswer { status, body }
}

/// The daemon's own raw file answer as a `fileContent` answer: the bytes,
/// base64-encoded so they survive the JSON answer, beside the content type,
/// snapshot and path it served them with ([`DaemonFileContent`]). A refusal is
/// relayed as [`json_answer`] relays it. A file larger than
/// [`DAEMON_FILE_CONTENT_MAX_BYTES`] is answered `413
/// file_too_large_for_relay` rather than as an answer the server would refuse
/// for its size, which would leave the client waiting for the server's
/// timeout.
async fn file_content_answer(
    response: Result<axum::response::Response, ah_rest_server::error::ServerError>,
) -> DaemonDiffAnswer {
    use axum::response::IntoResponse as _;
    use base64::Engine as _;
    let response = response.unwrap_or_else(|err| err.into_response());
    if !response.status().is_success() {
        return json_answer(Ok(response)).await;
    }
    let (parts, body) = response.into_parts();
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    let content_type = header("content-type");
    let snapshot_id = header("x-ah-snapshot-id");
    let path = header("x-ah-file-path");
    let Ok(bytes) = axum::body::to_bytes(body, DAEMON_FILE_CONTENT_MAX_BYTES).await else {
        return DaemonDiffAnswer {
            status: 413,
            body: serde_json::json!({
                "code": "file_too_large_for_relay",
                "message": format!(
                    "the file is larger than the {} MiB this machine relays through a server",
                    DAEMON_FILE_CONTENT_MAX_BYTES / (1024 * 1024)
                ),
            }),
        };
    };
    let content = DaemonFileContent {
        path,
        snapshot_id,
        content_type,
        bytes_b64: base64::engine::general_purpose::STANDARD.encode(&bytes),
    };
    DaemonDiffAnswer {
        status: 200,
        body: serde_json::to_value(content).unwrap_or(serde_json::Value::Null),
    }
}

/// [`LocalSessions`] over the daemon's own REST state: the same answers its
/// `GET /api/v1/sessions/{id}`, `GET /api/v1/sessions/{id}/diff`,
/// `GET /api/v1/sessions/{id}/logs`, file and per-file diff endpoints and
/// terminal WebSocket give a local client.
pub struct AppStateLocalSessions {
    state: ah_rest_server::state::AppState,
    /// This machine's name, as every registration names it.
    host: Option<String>,
    /// The viewer registry the dashboard socket serves, which the `viewerIntent`
    /// request delivers into; `None` when the daemon has none, so no viewer is reached.
    dashboards: Option<Arc<crate::dashboards::DashboardService>>,
}

impl AppStateLocalSessions {
    /// Delivers `viewerIntent` requests through `dashboards`, the registry the
    /// daemon's dashboard socket serves, so a viewer that socket registered is reached.
    pub fn with_dashboards(mut self, dashboards: Arc<crate::dashboards::DashboardService>) -> Self {
        self.dashboards = Some(dashboards);
        self
    }

    /// Over `state`, naming this machine by its device name
    /// ([`ah_device_id::reported_device_name`]: `AH_DEVICE_NAME`, else the
    /// host name), resolved once.
    pub fn new(state: ah_rest_server::state::AppState) -> Self {
        let host = ah_device_id::reported_device_name();
        if let Some(reason) = device_name_problem(host.as_deref()) {
            warn!(
                event = "upstream_device_name_missing",
                reason,
                "this machine has no usable device name, so its sessions are registered with \
                 connected servers without a host; set AH_DEVICE_NAME"
            );
        }
        Self {
            state,
            host,
            dashboards: None,
        }
    }
}

/// Why `name` cannot name this machine's sessions on a server, if it
/// cannot: `unset` (no `AH_DEVICE_NAME` and no host name) or `invalid` (a
/// name the server would refuse, which a registration therefore drops).
fn device_name_problem(name: Option<&str>) -> Option<&'static str> {
    let Some(name) = name else {
        return Some("unset");
    };
    let kept = DirectSessionRegistration {
        host: Some(name.to_string()),
        ..DirectSessionRegistration::bare(SessionStatus::Running)
    }
    .sanitized()
    .host;
    kept.is_none().then_some("invalid")
}

/// The registration of the session `session` describes, as this machine
/// knows it. A launch-time stand-in for the version or model (`latest`,
/// `default`) is not a value and is left out ([`reported_agent_detail`]); so
/// is an agent name the server could not accept.
///
/// `handle` is the session's name here (`specs/Session-Handles.md`
/// SH-AREQ1), requested or generated: the one it holds in this machine's
/// store ([`own_handle`]), so a child session (its handle is its parent's)
/// and a session whose handle moved on to another one send none. `replace`
/// is whether its launch passed `--replace`: the server claims the name
/// again in its own scope (SH-AREQ5), and is sent only with a name.
///
/// [`reported_agent_detail`]: ah_rest_api_contract::reported_agent_detail
pub fn registration_of(
    session: &ah_rest_api_contract::Session,
    host: Option<&str>,
    handle: Option<&str>,
    replace: bool,
) -> DirectSessionRegistration {
    let detail =
        |value: &str| ah_rest_api_contract::reported_agent_detail(value).map(str::to_string);
    let name = handle.map(str::to_string);
    DirectSessionRegistration {
        agent: Some(session.agent.agent.software.to_string())
            .filter(|agent| ah_rest_api_contract::valid_direct_agent_name(agent)),
        agent_version: detail(&session.agent.agent.version),
        model: detail(&session.agent.model),
        host: host.map(str::to_string),
        description: session.description.clone(),
        replace: replace && name.is_some(),
        name,
        status: session.status.clone(),
        started_at: session.started_at.or(Some(session.created_at)),
        ended_at: session.ended_at,
        // The daemon is not the session's: the upload names it.
        daemon: ah_rest_api_contract::DirectSessionDaemon::default(),
        // As this daemon judges them on its own detail read
        // (`specs/Live-Upgrades.md` § Display); the hub cannot.
        runner_behind: session.activity.runner_behind,
        agent_upgrade_pending: session.activity.agent_upgrade_pending,
        // Read from the store, not the API view, by `describe`.
        manager: None,
        // Where the launch was started here (FES-AREQ10), which the server
        // records from the first registration. A session this machine did
        // not record one for sends none, and reads `unknown` there too.
        origin_front_end: Some(session.origin_front_end.clone()).filter(|origin| origin.is_known()),
    }
    .sanitized()
}

/// The Manager block `session_id` carries in this machine's store
/// (`InternalSession::manager_request`), if any; `None` when it has none or
/// the store cannot be read.
async fn manager_consent(
    state: &ah_rest_server::state::AppState,
    session_id: &str,
) -> Option<ah_rest_api_contract::ManagerRequest> {
    match state.session_store.get_session(session_id).await {
        Ok(stored) => stored.and_then(|stored| stored.manager_request),
        Err(error) => {
            tracing::warn!(
                session_id = ah_rest_server::handlers::direct_sessions::loggable_id(session_id),
                %error,
                "could not read the session's Manager consent to register it"
            );
            None
        }
    }
}

/// The name `session_id` holds in this machine's store, and whether its
/// launch passed `--replace` (`ah_local_db::session_handles`).
///
/// The name is the session's own current binding: `None` for a child
/// session, which has none (the store gives one only to a dotted id whose
/// parent is not a session), for a session whose handle moved on, and when
/// the store cannot be read. The view `GET /api/v1/sessions/{id}` shows is
/// not used, because it shows a child its parent's handle.
async fn own_handle(
    state: &ah_rest_server::state::AppState,
    session_id: &str,
) -> (Option<String>, bool) {
    let tenant = ah_local_db::TenantContext::default();
    let org_id = tenant.org_id().as_str();
    let name = async {
        let mut tx = state.db.begin_tenant_tx(org_id).await?;
        let current = ah_local_db::session_handles::SessionHandles::current_for(
            tx.as_mut(),
            org_id,
            session_id,
        )
        .await?;
        tx.commit().await?;
        Ok::<_, ah_local_db::Error>(current.map(|binding| binding.handle.name.to_string()))
    }
    .await
    .unwrap_or_else(|error| {
        debug!(session_id = %session_id, error = %error, "the session's handle is not readable");
        None
    });
    let replace = ah_local_db::SessionStore::for_database(&state.db, &tenant)
        .get(session_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|record| {
            ah_local_db::session_handles::HandleRequest::from_runtime_config(
                record.runtime_config.as_deref(),
            )
            .replace
        });
    (name, replace)
}

#[async_trait::async_trait]
impl LocalSessions for AppStateLocalSessions {
    async fn standing_digest(
        &self,
        session_id: &str,
        digest: &ah_notification_routing::StandingDigest,
    ) -> DaemonDiffAnswer {
        let Some(store) = self.state.notification_routes.as_ref() else {
            return DaemonDiffAnswer {
                status: 503,
                body: serde_json::json!({
                    "code": "notification_store_unavailable",
                    "message": "this daemon has no notification store to queue into",
                }),
            };
        };
        standing_digest_answer(store, session_id, digest).await
    }

    async fn viewer_intent(&self, session_id: &str, intent: ViewerIntent) -> DaemonDiffAnswer {
        let Some(dashboards) = &self.dashboards else {
            // No registry means no viewer of this machine's to reach.
            return viewer_intent_answer(Ok(DeliverOutcome::NoViewer));
        };
        viewer_intent_answer(dashboards.deliver_to_session(session_id, &intent))
    }

    async fn delete_session(&self, session_id: &str) -> Result<(), String> {
        ah_rest_server::handlers::sessions::delete_session_deleted_upstream(
            &self.state,
            &ah_local_db::TenantContext::default(),
            session_id,
        )
        .await
        .map_err(|error| error.to_string())
    }

    async fn describe(&self, session_id: &str) -> Option<DirectSessionRegistration> {
        // The registration uses only the record's fields: the view without
        // the prompt-cache estimate, whose first read of a session decodes its
        // whole recording. This runs on every upload pass, and for a session
        // of 913 MB that was gigabytes each time (AH-MEM-CAP, bare-001).
        let view = ah_rest_server::handlers::sessions::session_view(
            &self.state,
            &ah_local_db::TenantContext::default(),
            session_id,
            ah_rest_server::handlers::sessions::SessionDetail::Registration,
        )
        .await
        .ok()?;
        let (handle, replace) = own_handle(&self.state, session_id).await;
        let mut registration = registration_of(
            &view.session,
            self.host.as_deref(),
            handle.as_deref(),
            replace,
        );
        // The consent its launch recorded (`specs/Manager-Agent.md` FM-AREQ8),
        // which the API view does not show: a Manager on the server may answer
        // only what the session consented to here.
        registration.manager = manager_consent(&self.state, session_id).await;
        Some(registration)
    }

    /// SH-AREQ3: renames the session in this machine's store
    /// ([`SessionHandles::rename_on`], never taking a name a live session
    /// here holds), in one transaction, unless its handle history already
    /// has a binding it gave up for another name (`renamed`): a session
    /// adopts a server's name at most once, so servers answering different
    /// names cannot make it flap between them.
    ///
    /// [`SessionHandles::rename_on`]: ah_local_db::session_handles::SessionHandles::rename_on
    async fn adopt_name(&self, session_id: &str, name: &SessionName) -> Result<bool, String> {
        use ah_local_db::session_handles::{ReleaseReason, SessionHandles};
        let tenant = ah_local_db::TenantContext::default();
        let org_id = tenant.org_id().as_str();
        let mut tx =
            self.state.db.begin_tenant_tx(org_id).await.map_err(|error| error.to_string())?;
        let history = SessionHandles::history(tx.as_mut(), org_id, session_id)
            .await
            .map_err(|error| error.to_string())?;
        if history
            .iter()
            .any(|binding| matches!(binding.released, Some((_, ReleaseReason::Renamed))))
        {
            return Ok(false);
        }
        SessionHandles::rename_on(tx.as_mut(), org_id, session_id, name, false)
            .await
            .map_err(|error| error.to_string())?;
        tx.commit().await.map_err(|error| error.to_string())?;
        Ok(true)
    }

    async fn diff(&self, session_id: &str) -> DaemonDiffAnswer {
        json_answer(
            ah_rest_server::handlers::sessions::get_session_diff(
                axum::Extension(ah_local_db::TenantContext::default()),
                axum::extract::State(self.state.clone()),
                axum::extract::Path(session_id.to_string()),
                axum::extract::Query(Default::default()),
            )
            .await,
        )
        .await
    }

    async fn logs(&self, session_id: &str, query: &LogQuery) -> DaemonDiffAnswer {
        json_answer(
            ah_rest_server::handlers::sessions::get_session_logs(
                axum::Extension(ah_local_db::TenantContext::default()),
                axum::extract::State(self.state.clone()),
                axum::extract::Path(session_id.to_string()),
                axum::extract::Query(query.clone()),
            )
            .await,
        )
        .await
    }

    async fn participants(&self, session_id: &str) -> DaemonDiffAnswer {
        json_answer(
            ah_rest_server::handlers::sessions::get_session_participants(
                axum::Extension(ah_local_db::TenantContext::default()),
                axum::extract::State(self.state.clone()),
                axum::extract::Path(session_id.to_string()),
            )
            .await
            .map(axum::response::IntoResponse::into_response),
        )
        .await
    }

    /// Delivered by this machine's own prompt route, without its relay: a
    /// server relays to the session's origin, and this is the origin. The
    /// caller presents no credential here, so `from` is authorized as a local
    /// caller's (specs/REST-Service/API.md § Send Prompt to Existing Session,
    /// "A direct session").
    fn prompt_status_changes(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<ah_rest_server::models::PromptStatusChange>> {
        self.state.session_store.subscribe_prompt_status_changes()
    }

    async fn prompt(&self, session_id: &str, request: SessionPromptRequest) -> DaemonDiffAnswer {
        json_answer(
            ah_rest_server::handlers::sessions::prompt_session_here(
                &ah_local_db::TenantContext::default(),
                &ah_rest_server::middleware::tenant::RequestPrincipal(None),
                &self.state,
                session_id.to_string(),
                request,
            )
            .await
            .map(axum::response::IntoResponse::into_response),
        )
        .await
    }

    /// A relayed gate decision is sent down to the session's recorder as
    /// this machine's own decision route sends it (`404` when the request is
    /// not parked here, `503` when its recorder cannot be reached), and is
    /// never relayed further (specs/Sandboxing/Sudo-Broker.md § Approval
    /// transport).
    async fn gate_decision(
        &self,
        session_id: &str,
        decision: ah_rest_server::daemon_channel::GateDecisionRelay,
    ) -> DaemonDiffAnswer {
        use axum::response::IntoResponse as _;
        let gate = match decision.gate.as_str() {
            "sudo" => ah_rest_api_contract::InboxSecurityGate::Sudo,
            "egress" => ah_rest_api_contract::InboxSecurityGate::Egress,
            _ => return not_served(),
        };
        let request_id = decision.request_id;
        let decided = ah_rest_server::gate_decisions::decide_here(
            &self.state,
            session_id,
            gate,
            request_id,
            decision.into(),
        )
        .await
        .map(|()| {
            axum::Json(serde_json::json!({"id": request_id, "resolved": true})).into_response()
        });
        json_answer(decided).await
    }

    /// A relayed Manager decision is answered as this machine's own
    /// `POST /api/v1/sessions/{id}/manager-decision` answers a local caller
    /// that presents no credential: the claim, wait and consent checks are
    /// made here, and it is never relayed further
    /// (specs/REST-Service/API.md § Deliver a Manager decision, "A direct
    /// session").
    async fn manager_decision(
        &self,
        session_id: &str,
        request: ah_rest_api_contract::ManagerDecisionDelivery,
    ) -> DaemonDiffAnswer {
        let tenant = ah_local_db::TenantContext::default();
        let team = ah_local_db::TeamContext::new(tenant.clone(), None);
        json_answer(Ok(
            ah_rest_server::handlers::manager_decision::manager_decision_here(
                &self.state,
                &tenant,
                &team,
                session_id,
                request,
            )
            .await,
        ))
        .await
    }

    /// A relayed claim is taken as this machine's own `POST
    /// /api/v1/inbox/items/{itemId}/claim` takes it for a local caller that
    /// presents no credential, in its own claims, and never relayed further
    /// (specs/REST-Service/API.md § Claim an inbox item, the relay to a
    /// direct session's origin).
    async fn claim_item(
        &self,
        session_id: &str,
        item_id: &str,
        claimant: &str,
    ) -> DaemonDiffAnswer {
        let tenant = ah_local_db::TenantContext::default();
        let team = ah_local_db::TeamContext::new(tenant.clone(), None);
        json_answer(Ok(ah_rest_server::handlers::inbox::claim_inbox_item_here(
            &self.state,
            &tenant,
            &team,
            session_id,
            item_id,
            claimant,
        )
        .await))
        .await
    }

    /// A relayed stop, as this machine's own `POST
    /// /api/v1/inbox/items/{itemId}/stop-manager` answers a local caller
    /// that presents no credential, in its own claims (specs/REST-Service/API.md
    /// § Stop the Manager's activity on an item).
    async fn stop_manager(&self, session_id: &str, item_id: &str) -> DaemonDiffAnswer {
        let tenant = ah_local_db::TenantContext::default();
        let team = ah_local_db::TeamContext::new(tenant.clone(), None);
        json_answer(Ok(
            ah_rest_server::handlers::inbox::stop_inbox_item_manager_here(
                &self.state,
                &tenant,
                &team,
                session_id,
                item_id,
            )
            .await,
        ))
        .await
    }

    /// A relayed release, as this machine's own `DELETE
    /// /api/v1/inbox/items/{itemId}/claim` answers it.
    async fn release_claim(
        &self,
        session_id: &str,
        item_id: &str,
        claimant: &str,
    ) -> DaemonDiffAnswer {
        let tenant = ah_local_db::TenantContext::default();
        let team = ah_local_db::TeamContext::new(tenant.clone(), None);
        json_answer(Ok(
            ah_rest_server::handlers::inbox::release_inbox_item_claim_here(
                &self.state,
                &tenant,
                &team,
                session_id,
                item_id,
                claimant,
            )
            .await,
        ))
        .await
    }

    async fn fs_snapshots(
        &self,
        session_id: &str,
        query: &ListSessionFsSnapshotsQuery,
    ) -> DaemonDiffAnswer {
        json_answer(
            ah_rest_server::handlers::sessions::list_session_fs_snapshots(
                axum::Extension(ah_local_db::TenantContext::default()),
                axum::extract::State(self.state.clone()),
                axum::extract::Path(session_id.to_string()),
                axum::extract::Query(query.clone()),
            )
            .await,
        )
        .await
    }

    fn relayed_attachment(
        &self,
        session_id: &str,
        read_write: bool,
    ) -> Option<ah_rest_server::session_presence::AttachmentGuard> {
        let role = if read_write {
            ah_rest_api_contract::AttachmentRole::Driver
        } else {
            ah_rest_api_contract::AttachmentRole::Viewer
        };
        Some(self.state.session_presence.attach(session_id, role, true))
    }

    async fn files(&self, session_id: &str, query: &ListSessionFilesQuery) -> DaemonDiffAnswer {
        json_answer(
            ah_rest_server::handlers::sessions::list_session_files(
                axum::Extension(ah_local_db::TenantContext::default()),
                axum::extract::State(self.state.clone()),
                axum::extract::Path(session_id.to_string()),
                axum::extract::Query(query.clone()),
                axum::extract::Query(Default::default()),
            )
            .await,
        )
        .await
    }

    async fn file_metadata(
        &self,
        session_id: &str,
        path: &str,
        query: &SessionFileQuery,
    ) -> DaemonDiffAnswer {
        json_answer(
            ah_rest_server::handlers::sessions::get_session_file_metadata(
                axum::Extension(ah_local_db::TenantContext::default()),
                axum::extract::State(self.state.clone()),
                axum::extract::Path((session_id.to_string(), path.to_string())),
                axum::extract::Query(query.clone()),
            )
            .await,
        )
        .await
    }

    async fn file_content(
        &self,
        session_id: &str,
        path: &str,
        query: &SessionFileQuery,
    ) -> DaemonDiffAnswer {
        // The whole file, with no `Range`: the server serves ranges itself.
        file_content_answer(
            ah_rest_server::handlers::sessions::read_session_file_content(
                axum::Extension(ah_local_db::TenantContext::default()),
                axum::extract::State(self.state.clone()),
                axum::extract::Path((session_id.to_string(), path.to_string())),
                axum::extract::Query(query.clone()),
                axum::extract::Query(Default::default()),
                axum::http::HeaderMap::new(),
            )
            .await,
        )
        .await
    }

    async fn file_diff(
        &self,
        session_id: &str,
        path: &str,
        query: &SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        json_answer(
            ah_rest_server::handlers::sessions::get_session_file_diff(
                axum::Extension(ah_local_db::TenantContext::default()),
                axum::extract::State(self.state.clone()),
                axum::extract::Path((session_id.to_string(), path.to_string())),
                axum::extract::Query(query.clone()),
                axum::extract::Query(Default::default()),
            )
            .await,
        )
        .await
    }

    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    > {
        let controller = self
            .state
            .task_controller
            .as_ref()
            .ok_or_else(|| "this daemon serves no terminals".to_string())?;
        controller.subscribe_pty(session_id).await.map_err(|err| format!("{err:#}"))
    }

    async fn subscribe_screen(
        &self,
        session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
            u64,
        ),
        String,
    > {
        let controller = self
            .state
            .task_controller
            .as_ref()
            .ok_or_else(|| "this daemon serves no terminals".to_string())?;
        // Where the session's recorder wrote `recording.ahr`, which need not be
        // the daemon's `--recordings-dir` (they differ on a daemon without
        // AH_HOME); without it a gap in the stream cannot be repainted.
        let recording =
            ah_rest_server::handlers::recording_rpc::session_recording_on(&self.state, session_id)
                .map_err(|err| err.to_string())?;
        let painted = ah_rest_server::terminal_snapshot::subscribe_screen(
            controller.as_ref(),
            session_id,
            recording,
        )
        .await
        .map_err(|err| format!("{err:#}"))?;
        Ok((painted.backlog, painted.receiver, painted.skip))
    }

    async fn inject_bytes(&self, session_id: &str, bytes: &[u8]) {
        if let Some(controller) = self.state.task_controller.as_ref() {
            let _ = controller.inject_bytes(session_id, bytes).await;
        }
    }

    async fn inject_resize(&self, session_id: &str, cols: u16, rows: u16) {
        if let Some(controller) = self.state.task_controller.as_ref() {
            let _ = controller.inject_resize(session_id, cols, rows).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn a_prompt_is_delivered_only_for_a_session_sent_to_that_server() {
        let delivered = std::sync::atomic::AtomicBool::new(false);
        let deliver = || async {
            delivered.store(true, std::sync::atomic::Ordering::SeqCst);
            DaemonDiffAnswer {
                status: 200,
                body: serde_json::json!({"accepted": true}),
            }
        };

        let refused = prompt_for_server(false, deliver()).await;
        assert_eq!(refused.status, 404);
        assert_eq!(refused.body["code"], "session_not_found");
        assert!(
            !delivered.load(std::sync::atomic::Ordering::SeqCst),
            "a session not sent to the asking server must not be delivered"
        );

        let answered = prompt_for_server(true, deliver()).await;
        assert_eq!(answered.status, 200);
        assert!(delivered.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn the_primary_test_switch_is_on_only_for_a_value_that_says_so() {
        assert!(switch_is_on(Some("1")));
        assert!(switch_is_on(Some("yes")));
        assert!(!switch_is_on(Some("0")));
        assert!(!switch_is_on(Some("")));
        assert!(!switch_is_on(None));
    }

    #[test]
    fn a_server_is_sent_no_working_directory_or_prompt() {
        let payload = serde_json::json!({
            "agent": {"agent": {"software": "claude", "version": "1"}, "model": "", "count": 1},
            "task_prompt": "the launch prompt",
            "workspace_path": "/home/someone/work",
            "workspace_provider": "in_place",
            "llm_proxy": {"url": "http://proxy.invalid"},
        });
        let event = ah_rest_api_contract::SessionEvent::Orchestration(
            ah_rest_api_contract::types::SessionOrchestrationEvent {
                kind: b"session_metadata".to_vec(),
                target_session_id: None,
                description: None,
                payload: serde_json::to_vec(&payload).ok(),
                timestamp: 1,
            },
        );
        let record = Record::AgentEvent(ah_recorder::format::RecAgentEvent::new(
            1,
            7,
            ah_recorder::format::EVENT_TAG_AGENT_MESSAGE,
            serde_json::to_vec(&event).unwrap(),
        ));
        let Record::AgentEvent(sent) = upstream_record(&record) else {
            panic!("an agent event stays one");
        };
        let text = String::from_utf8_lossy(&sent.payload).into_owned();
        let decoded: ah_rest_api_contract::SessionEvent =
            serde_json::from_slice(&sent.payload).unwrap();
        let ah_rest_api_contract::SessionEvent::Orchestration(orchestration) = decoded else {
            panic!("still the metadata event");
        };
        let kept: serde_json::Value =
            serde_json::from_slice(orchestration.payload.as_deref().unwrap()).unwrap();
        assert_eq!(kept["workspace_provider"], "in_place");
        assert!(kept["agent"].is_object());
        for secret in ["the launch prompt", "/home/someone/work", "proxy.invalid"] {
            assert!(
                !text.contains(secret),
                "{secret} reached the server: {text}"
            );
        }
        // Any other event is sent byte for byte.
        let log = ah_rest_api_contract::SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            "/home/someone/work is fine in a log".to_string(),
            None,
            2,
        );
        let other = Record::AgentEvent(ah_recorder::format::RecAgentEvent::new(
            2,
            8,
            ah_recorder::format::EVENT_TAG_AGENT_MESSAGE,
            serde_json::to_vec(&log).unwrap(),
        ));
        assert_eq!(upstream_record(&other), other);
    }

    /// A running session's registration carries the upgrade marks this
    /// daemon's detail read attached to it; a session that ended carries none,
    /// whatever its activity still says (`specs/Live-Upgrades.md` § Display).
    #[test]
    fn a_registration_carries_a_running_sessions_upgrade_marks() {
        let mut session: ah_rest_api_contract::Session =
            serde_json::from_value(serde_json::json!({
                "id": "s",
                "task": {"prompt": "", "attachments": {}, "labels": {}},
                "agent": {"agent": {"software": "claude", "version": "2.1.312"}},
                "runtime": {"type": "local"},
                "workspace": {"snapshotProvider": "git", "mountPath": "/w"},
                "vcs": {"repoUrl": null, "branch": null, "commit": null},
                "status": "running",
                "createdAt": "2026-11-07T00:00:00Z",
                "updatedAt": "2026-11-07T00:00:00Z",
                "links": {"self": "", "events": "", "logs": ""},
            }))
            .expect("a minimal session");
        session.activity.runner_behind = true;
        session.activity.agent_upgrade_pending = true;
        let running = registration_of(&session, Some("build-07"), None, false);
        assert!(running.runner_behind && running.agent_upgrade_pending);
        let wire = serde_json::to_value(&running).unwrap();
        assert_eq!(wire["runnerBehind"], true, "{wire}");
        assert_eq!(wire["agentUpgradePending"], true, "{wire}");

        session.status = ah_rest_api_contract::SessionStatus::Completed;
        let ended = registration_of(&session, Some("build-07"), None, false);
        assert!(!ended.runner_behind && !ended.agent_upgrade_pending);
        let wire = serde_json::to_value(&ended).unwrap();
        assert!(wire.get("runnerBehind").is_none(), "{wire}");
        assert!(wire.get("agentUpgradePending").is_none(), "{wire}");
    }

    /// The startup warning names why a machine's sessions will carry no
    /// host: no name at all, or one a server would refuse.
    #[test]
    fn a_missing_or_unusable_device_name_is_named() {
        assert_eq!(device_name_problem(None), Some("unset"));
        assert_eq!(device_name_problem(Some("build-07")), None);
        assert_eq!(device_name_problem(Some("bad host/name")), Some("invalid"));
        assert_eq!(
            device_name_problem(Some(&"h".repeat(10_000))),
            Some("invalid")
        );
    }

    /// A secret an error carries never reaches what is logged or persisted.
    #[test]
    fn an_error_is_scrubbed_before_it_is_logged() {
        let text = scrubbed(&"refused: key ahpx_canary0123456789 is revoked");
        assert!(!text.contains("ahpx_"), "{text}");
        assert!(text.starts_with("refused: key "), "{text}");
    }

    #[test]
    fn server_names_round_trip_through_the_outbox_file_name() {
        for name in ["hub", "my hub/2", "ünï", "a.b"] {
            let encoded = encode_server_name(name);
            assert!(encoded.chars().all(|c| c.is_ascii_alphanumeric() || "-_%".contains(c)));
            assert_eq!(decode_server_name(&encoded).as_deref(), Some(name));
        }
    }

    #[test]
    fn two_urls_for_one_server_in_different_spellings_share_one_key() {
        assert_eq!(
            canonical_server_url("HTTPS://Hub.Example:443"),
            canonical_server_url("https://hub.example/")
        );
        assert_ne!(
            canonical_server_url("http://hub.example"),
            canonical_server_url("https://hub.example")
        );
        // A URL that does not parse is its own key, and matches only itself.
        assert_eq!(canonical_server_url("not a url"), "not a url");
    }

    #[test]
    fn the_first_name_of_each_server_holds_its_reverse_stream() {
        let names = reverse_stream_names([
            ("hub", "https://hub.example"),
            ("hub-alias", "https://HUB.example:443/"),
            ("lan", "http://10.0.0.5:8080"),
        ]);
        assert_eq!(
            names,
            BTreeSet::from(["hub".to_string(), "lan".to_string()])
        );
        assert!(reverse_stream_names(std::iter::empty()).is_empty());
    }

    #[test]
    fn the_backoff_starts_at_the_poll_interval_doubles_and_stops_at_the_maximum() {
        let config = DirectUpstreamConfig {
            poll_interval: Duration::from_millis(500),
            max_backoff: Duration::from_secs(2),
            ..DirectUpstreamConfig::default()
        };
        let mut backoff = Duration::ZERO;
        let mut steps = Vec::new();
        for _ in 0..5 {
            backoff = next_channel_backoff(backoff, &config);
            steps.push(backoff);
        }
        assert_eq!(
            steps,
            [500, 1000, 2000, 2000, 2000].map(Duration::from_millis)
        );
        // A poll interval of zero still backs off: the first step is 100 ms.
        let zero = DirectUpstreamConfig {
            poll_interval: Duration::ZERO,
            ..config
        };
        assert_eq!(
            next_channel_backoff(Duration::ZERO, &zero),
            Duration::from_millis(100)
        );
    }

    #[test]
    fn an_outbox_persists_and_only_unsettled_ones_are_owed() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ensure_outbox(dir.path(), "s-1", "hub").unwrap());
        assert!(!ensure_outbox(dir.path(), "s-1", "hub").unwrap());
        assert!(ensure_outbox(dir.path(), "s-2", "hub").unwrap());
        write_outbox(
            dir.path(),
            "s-2",
            "hub",
            &OutboxState {
                acked: 3,
                finalized: true,
                ..OutboxState::default()
            },
        )
        .unwrap();
        assert_eq!(
            scan_owed(dir.path()),
            vec![("s-1".to_string(), "hub".to_string())]
        );
        assert_eq!(read_outbox(dir.path(), "s-2", "hub").unwrap().acked, 3);
    }

    /// A raw file served by the daemon's own handler, as `raw_file_response`
    /// shapes it.
    fn raw_file(bytes: Vec<u8>) -> axum::response::Response {
        axum::response::Response::builder()
            .status(200)
            .header("content-type", "application/octet-stream")
            .header("x-ah-snapshot-id", "head")
            .header("x-ah-file-path", "blob.bin")
            .body(axum::body::Body::from(bytes))
            .unwrap()
    }

    #[tokio::test]
    async fn a_file_answer_carries_binary_bytes_base64_encoded() {
        use base64::Engine as _;
        let bytes = b"\x00\xff\xfe\x80not-utf8\xc3\x28".to_vec();
        let answer = file_content_answer(Ok(raw_file(bytes.clone()))).await;
        assert_eq!(answer.status, 200);
        let content: DaemonFileContent = serde_json::from_value(answer.body).unwrap();
        assert_eq!(
            (
                content.path.as_str(),
                content.snapshot_id.as_str(),
                content.content_type.as_str()
            ),
            ("blob.bin", "head", "application/octet-stream")
        );
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(content.bytes_b64).unwrap(),
            bytes
        );
    }

    #[tokio::test]
    async fn a_refused_file_is_relayed_as_its_refusal() {
        let answer = file_content_answer(Err(ah_rest_server::error::ServerError::NotFound(
            "not modified".to_string(),
        )))
        .await;
        assert_eq!(answer.status, 404);
        assert!(answer.body.to_string().contains("not modified"));
    }

    #[tokio::test]
    async fn a_file_too_large_to_relay_is_answered_413() {
        let answer =
            file_content_answer(Ok(raw_file(vec![b'x'; DAEMON_FILE_CONTENT_MAX_BYTES + 1]))).await;
        assert_eq!(answer.status, 413);
        assert_eq!(answer.body["code"], "file_too_large_for_relay");
        // The largest file that is relayed fits the answer a server accepts.
        let answer =
            file_content_answer(Ok(raw_file(vec![0xff; DAEMON_FILE_CONTENT_MAX_BYTES]))).await;
        assert_eq!(answer.status, 200);
        assert!(
            serde_json::to_vec(&answer).unwrap().len()
                < ah_rest_api_contract::DAEMON_ANSWER_MAX_BYTES
        );
    }

    /// A single-user server state over its own database in `dir`.
    async fn server_state(dir: &std::path::Path, name: &str) -> ah_rest_server::state::AppState {
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: dir.join(format!("{name}.sqlite")).to_string_lossy().to_string(),
            recordings_dir: Some(dir.join(format!("{name}-recordings"))),
            ..ah_rest_server::ServerConfig::default()
        };
        let deps = ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config)
            .await
            .expect("server state");
        deps.into_state_with_abort_handles().0
    }

    /// NI-M7 item 6: a server's deletion is applied for a session uploaded
    /// under any catalog name of that server (the names sharing its
    /// canonical URL share its one reverse stream), and only those.
    #[test]
    fn test_ni_m7_6_the_names_of_one_server_are_its_canonical_url_s() {
        let statuses = [
            ("hub-a", "https://Hub.Example:443"),
            ("hub-b", "https://hub.example/"),
            ("other", "https://other.example"),
        ];
        assert_eq!(same_server_names(statuses, "hub-b"), vec!["hub-a", "hub-b"]);
        assert_eq!(same_server_names(statuses, "other"), vec!["other"]);
        // A name the pool no longer lists stands for itself.
        assert_eq!(same_server_names(statuses, "gone"), vec!["gone"]);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(outbox_path(dir.path(), "s-1", "hub-a").parent().unwrap()).unwrap();
        std::fs::write(outbox_path(dir.path(), "s-1", "hub-a"), "{}").unwrap();
        let names = same_server_names(statuses, "hub-b");
        assert!(
            sent_to(dir.path(), "s-1", &names),
            "uploaded under a sibling name"
        );
        assert!(!sent_to(dir.path(), "s-1", &["other".to_string()]));
        assert!(
            !sent_to(dir.path(), "../s-1", &names),
            "an unsafe id is never ours"
        );
    }

    /// NI-M7 item 6 (`specs/Session-Activity-States.md` § How an execution
    /// ends, decision 6): the daemon's own deletion of a session a server
    /// deleted is the local `DELETE` (the row goes, and the recording is
    /// marked so it neither lists nor uploads again), without a second
    /// `session.finished` to the parent; deleting it again, or a session this
    /// machine never held, is `Ok` (it holds no copy). The control: an
    /// ordinary local `DELETE` of a sibling sub-session does tell the parent,
    /// so the parent's queue is where a second notice would show.
    #[tokio::test]
    async fn test_ni_m7_6_the_origins_deletion_is_the_local_delete_without_a_parent_notice() {
        use ah_notification_routing::{AdmissionAllowlist, AgentEventQueue, register_m3_producers};

        let dir = tempfile::tempdir().unwrap();
        let log_path = std::env::temp_dir().join(format!(
            "ah-server-ni-m7-6-origin-deletion-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create the test log");
        let hint = || format!("test log: {}", log_path.display());
        let local = server_state(dir.path(), "local").await;
        let tenant = ah_local_db::TenantContext::default();
        let org = tenant.org_id().as_str().to_string();
        for (id, parent) in [
            ("parent", None),
            ("deleted-upstream", Some("parent")),
            ("deleted-here", Some("parent")),
        ] {
            let mut record =
                ah_local_db::SessionRecord::new(id, "completed", "2026-11-14T08:00:00Z");
            record.parent_session_ids =
                parent.and_then(|parent| ah_local_db::SpawnParentage::from_ids(&[parent]).encode());
            ah_local_db::SessionStore::for_database(&local.db, &tenant)
                .insert(&record)
                .await
                .expect("the launch writes its row");
        }
        let recordings = dir.path().join("local-recordings");
        let sessions = AppStateLocalSessions {
            state: local.clone(),
            host: None,
            dashboards: None,
        };

        sessions
            .delete_session("deleted-upstream")
            .await
            .unwrap_or_else(|error| panic!("the origin's deletion: {error}; {}", hint()));
        ah_rest_server::handlers::sessions::delete_session(
            axum::Extension(tenant.clone()),
            axum::Extension(ah_local_db::TeamContext::new(tenant.clone(), None)),
            axum::extract::State(local.clone()),
            axum::extract::Path("deleted-here".to_string()),
            axum::body::Bytes::new(),
        )
        .await
        .unwrap_or_else(|error| panic!("the control's local DELETE: {error}; {}", hint()));

        let store = ah_local_db::SessionStore::for_database(&local.db, &tenant);
        assert!(
            store.get("deleted-upstream").await.expect("read").is_none(),
            "the row is gone; {}",
            hint()
        );
        assert!(
            ah_rest_server::session_deletion::recording_marked_deleted(
                &recordings,
                "deleted-upstream"
            ),
            "the recording is marked deleted; {}",
            hint()
        );
        sessions
            .delete_session("deleted-upstream")
            .await
            .unwrap_or_else(|error| panic!("deleting it again: {error}; {}", hint()));
        sessions
            .delete_session("never-held-here")
            .await
            .unwrap_or_else(|error| panic!("a session never held: {error}; {}", hint()));

        let store = local.notification_routes.clone().expect("the daemon's notification store");
        let mut allowlist = AdmissionAllowlist::new();
        register_m3_producers(&mut allowlist);
        let told = AgentEventQueue::new(store.pool().clone(), allowlist)
            .read_from(&org, "parent", 0)
            .await
            .expect("the parent's queue");
        use std::io::Write as _;
        let _ = writeln!(log, "parent's queue: {told:#?}");
        let about: Vec<_> = told
            .iter()
            .filter(|event| event.kind.as_str() == "session.finished")
            .filter_map(|event| event.correlation_id.as_deref())
            .collect();
        assert_eq!(
            about,
            vec!["deleted-here"],
            "only the ordinary DELETE tells the parent; {}",
            hint()
        );
    }

    /// AH-MEM-CAP (bare-001, 2026-11-25): describing a session for its
    /// registration, which the upstream does on every upload pass, reads no
    /// history. Before, it took the API's view of the session, whose
    /// prompt-cache estimate reads the whole history the first time: for a
    /// 913 MB recording that was a full decode, about 2 GB, each time a pass
    /// found the estimate not yet installed. The tracker staying unhydrated
    /// shows that nothing read it.
    #[tokio::test]
    async fn describing_a_session_for_its_registration_reads_no_history() {
        let dir = tempfile::tempdir().unwrap();
        let local = server_state(dir.path(), "local").await;
        let tenant = ah_local_db::TenantContext::default();
        let record = ah_local_db::SessionRecord::new("s-long", "running", "2026-11-06T08:00:00Z");
        ah_local_db::SessionStore::for_database(&local.db, &tenant)
            .insert(&record)
            .await
            .expect("the launch writes its row");
        let sessions = AppStateLocalSessions {
            state: local.clone(),
            host: Some("build-07".to_string()),
            dashboards: None,
        };
        let described = sessions.describe("s-long").await.expect("the session is described");
        assert_eq!(described.status, SessionStatus::Running);
        assert_eq!(
            local.cache_warmth.hydrated_warmth("s-long"),
            None,
            "describing the session read its history for the cache-warmth estimate"
        );
        assert_eq!(local.cache_warmth.queued_hydrations(), 0);
    }

    /// SH-AREQ1: a session launched here with `--name` (its row asks for the
    /// name, as `ah` writes it) is registered upstream with that name and
    /// its `--replace`, and the hub shows it as `host:name`.
    ///
    /// Both ends are real server states over real SQLite databases; the
    /// handlers are called directly rather than over HTTP, the boundary the
    /// upstream's transport adds nothing to here (the transport is covered by
    /// `tests/direct_upstream_m20.rs`).
    #[tokio::test]
    async fn sh_areq1_named_launch_registers_its_handle() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = std::env::temp_dir().join(format!(
            "ah-server-sh-areq1-named-launch-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create the test log");
        let hint = || format!("test log: {}", log_path.display());
        let local = server_state(dir.path(), "local").await;
        let hub = server_state(dir.path(), "hub").await;
        let tenant = ah_local_db::TenantContext::default();
        for (id, runtime_config) in [
            ("s-named", r#"{"session_name":"fix-parser"}"#),
            (
                "s-replacing",
                r#"{"session_name":"lint-fixes","session_name_replace":true}"#,
            ),
        ] {
            let mut record = ah_local_db::SessionRecord::new(id, "running", "2026-11-06T08:00:00Z");
            record.runtime_config = Some(runtime_config.to_string());
            ah_local_db::SessionStore::for_database(&local.db, &tenant)
                .insert(&record)
                .await
                .expect("the launch writes its row");
        }
        let sessions = AppStateLocalSessions {
            state: local,
            host: Some("build-07".to_string()),
            dashboards: None,
        };

        let named = sessions.describe("s-named").await.expect("the session is described");
        use std::io::Write as _;
        let _ = writeln!(
            log,
            "registration: {}",
            serde_json::to_string(&named).unwrap()
        );
        assert_eq!(named.name.as_deref(), Some("fix-parser"), "{}", hint());
        assert!(!named.replace, "{}", hint());
        let replacing = sessions.describe("s-replacing").await.expect("described");
        let _ = writeln!(
            log,
            "registration: {}",
            serde_json::to_string(&replacing).unwrap()
        );
        assert_eq!(
            (replacing.name.as_deref(), replacing.replace),
            (Some("lint-fixes"), true),
            "{}",
            hint()
        );

        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
            axum::http::HeaderValue::from_static("origin-build-07"),
        );
        let answer = ah_rest_server::handlers::direct_sessions::register_direct_session(
            axum::Extension(tenant.clone()),
            None,
            axum::extract::State(hub.clone()),
            axum::extract::Path("s-named".to_string()),
            headers,
            axum::Json(named),
        )
        .await
        .unwrap_or_else(|refusal| panic!("registration refused: {}; {}", refusal.status(), hint()));
        assert_eq!(
            answer.status(),
            axum::http::StatusCode::CREATED,
            "{}",
            hint()
        );
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await.unwrap();
        let _ = writeln!(log, "answer: {}", String::from_utf8_lossy(&body));
        let answer: ah_rest_api_contract::DirectSessionRegistered =
            serde_json::from_slice(&body).expect("the registration answer");
        assert_eq!(
            answer.handle.map(|handle| handle.display),
            Some("build-07:fix-parser".to_string()),
            "{}",
            hint()
        );

        let shown = ah_rest_server::handlers::sessions::get_session(
            axum::Extension(tenant),
            axum::extract::State(hub),
            axum::extract::Path("s-named".to_string()),
        )
        .await
        .unwrap_or_else(|error| panic!("the hub shows the session: {error}; {}", hint()))
        .0;
        let _ = writeln!(log, "hub session handle: {:?}", shown.session.handle);
        assert_eq!(
            shown.session.handle.map(|handle| handle.display),
            Some("build-07:fix-parser".to_string()),
            "{}",
            hint()
        );
    }

    /// A test log in the temp directory, and the hint naming it.
    fn sh_log(name: &str) -> (std::fs::File, String) {
        let path = std::env::temp_dir().join(format!(
            "ah-server-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        (file, format!("test log: {}", path.display()))
    }

    /// Write the row of a session launched here, asking for what
    /// `runtime_config` asks for, as `ah` writes it.
    async fn launched(state: &ah_rest_server::state::AppState, id: &str, runtime_config: &str) {
        let mut record = ah_local_db::SessionRecord::new(id, "running", "2026-11-06T08:00:00Z");
        record.runtime_config = Some(runtime_config.to_string());
        ah_local_db::SessionStore::for_database(&state.db, &ah_local_db::TenantContext::default())
            .insert(&record)
            .await
            .unwrap_or_else(|error| panic!("the launch of {id} writes its row: {error}"));
    }

    /// The name `session_id` holds in `state`'s store, if any.
    async fn local_name(
        state: &ah_rest_server::state::AppState,
        session_id: &str,
    ) -> Option<String> {
        let org_id = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        let mut tx = state.db.begin_tenant_tx(&org_id).await.expect("a transaction");
        let current = ah_local_db::session_handles::SessionHandles::current_for(
            tx.as_mut(),
            &org_id,
            session_id,
        )
        .await
        .expect("the handle reads");
        current.map(|binding| binding.handle.name.to_string())
    }

    /// The registration answer of a server that gave the session `name` in
    /// the host scope `qualifier`.
    fn answer_naming(session_id: &str, qualifier: &str, name: &str) -> serde_json::Value {
        let handle = ah_domain_types::session_handle::SessionHandle {
            scope: ah_domain_types::session_handle::HandleScopeKind::Host,
            qualifier: qualifier.to_string(),
            name: ah_domain_types::session_handle::SessionName::parse(name).unwrap(),
        };
        serde_json::to_value(ah_rest_api_contract::DirectSessionRegistered {
            session_id: session_id.to_string(),
            origin: "origin-build-07".to_string(),
            handle: Some(ah_rest_api_contract::SessionHandleView::of(&handle)),
        })
        .unwrap()
    }

    /// `PUT /api/v1/sessions/{id}/direct` of `registration` on `hub` from
    /// the machine `origin`, answered as the daemon reads it.
    async fn register_on(
        hub: &ah_rest_server::state::AppState,
        session_id: &str,
        origin: &'static str,
        registration: DirectSessionRegistration,
    ) -> serde_json::Value {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
            axum::http::HeaderValue::from_static(origin),
        );
        let answer = ah_rest_server::handlers::direct_sessions::register_direct_session(
            axum::Extension(ah_local_db::TenantContext::default()),
            None,
            axum::extract::State(hub.clone()),
            axum::extract::Path(session_id.to_string()),
            headers,
            axum::Json(registration),
        )
        .await
        .unwrap_or_else(|refusal| panic!("registration refused: {}", refusal.status()));
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await.unwrap();
        serde_json::from_slice(&body).expect("the registration answer is JSON")
    }

    /// SH-AREQ3: two sessions of one host ask for the same name (an isolated
    /// daemon beside the primary one); the second registers without
    /// `replace`, the hub gives it a generated name, and the daemon adopts
    /// it: its own store then holds the generated name, its next
    /// registration carries it, and the hub keeps it. The adoption happens
    /// once: a later answer naming yet another name is not adopted, and
    /// neither is one in another host's scope or one held here.
    ///
    /// Both ends are real server states over real SQLite databases, the hub's
    /// handler called directly as in [`sh_areq1_named_launch_registers_its_handle`].
    #[tokio::test]
    async fn sh_areq3_daemon_adopts_the_name_the_hub_gives() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let (mut log, hint) = sh_log("sh-areq3-adopt");
        let local = server_state(dir.path(), "local").await;
        let hub = server_state(dir.path(), "hub").await;
        let other_daemon = DirectSessionRegistration {
            host: Some("build-07".to_string()),
            name: Some("fix-parser".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        };
        let answer = register_on(&hub, "s-other", "origin-isolated", other_daemon).await;
        let _ = writeln!(log, "other daemon's answer: {answer}");

        launched(&local, "s-mine", r#"{"session_name":"fix-parser"}"#).await;
        launched(&local, "s-lint", r#"{"session_name":"lint"}"#).await;
        launched(&local, "s-holder", r#"{"session_name":"taken-here"}"#).await;
        let sessions = AppStateLocalSessions {
            state: local.clone(),
            host: Some("Build-07".to_string()),
            dashboards: None,
        };

        // Another host's scope, or a name a session here holds: kept.
        let registration = sessions.describe("s-lint").await.expect("described");
        for answer in [
            answer_naming("s-lint", "build-08", "lint-elsewhere"),
            answer_naming("s-lint", "build-07", "taken-here"),
        ] {
            let adopted =
                adopt_registered_handle(&sessions, "s-lint", "hub", &registration, &answer).await;
            let _ = writeln!(log, "answer {answer} adopted: {adopted}");
            assert!(!adopted, "{answer}; {hint}");
        }
        assert_eq!(
            local_name(&local, "s-lint").await.as_deref(),
            Some("lint"),
            "{hint}"
        );

        let registration = sessions.describe("s-mine").await.expect("described");
        assert_eq!(registration.name.as_deref(), Some("fix-parser"), "{hint}");
        let answer = register_on(&hub, "s-mine", "origin-build-07", registration.clone()).await;
        let _ = writeln!(log, "hub answer: {answer}");
        let given = answer["handle"]["name"].as_str().unwrap_or_default().to_string();
        assert!(
            !given.is_empty() && given != "fix-parser",
            "a generated name: {answer}; {hint}"
        );
        assert!(
            adopt_registered_handle(&sessions, "s-mine", "hub", &registration, &answer).await,
            "{hint}"
        );
        assert_eq!(
            local_name(&local, "s-mine").await,
            Some(given.clone()),
            "{hint}"
        );

        let again = sessions.describe("s-mine").await.expect("described");
        assert_eq!(again.name.as_deref(), Some(given.as_str()), "{hint}");
        let answer = register_on(&hub, "s-mine", "origin-build-07", again.clone()).await;
        let _ = writeln!(log, "hub answer to the adopted name: {answer}");
        assert_eq!(answer["handle"]["name"], serde_json::json!(given), "{hint}");
        assert!(
            !adopt_registered_handle(&sessions, "s-mine", "hub", &again, &answer).await,
            "{hint}"
        );

        // A second hub answering yet another name is not followed.
        let flapping = answer_naming("s-mine", "build-07", "second-hub-name");
        assert!(
            !adopt_registered_handle(&sessions, "s-mine", "hub-2", &again, &flapping).await,
            "{hint}"
        );
        assert_eq!(local_name(&local, "s-mine").await, Some(given), "{hint}");
    }

    /// SH-AREQ1: the daemon sends the name a session holds here, and none
    /// for a child session (its handle is its parent's) or one whose handle
    /// moved to another session. A dotted id whose head names no session is
    /// a session of its own and sends its own name.
    #[tokio::test]
    async fn sh_areq1_child_and_superseded_sessions_send_no_name() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let (mut log, hint) = sh_log("sh-areq1-no-name");
        let local = server_state(dir.path(), "local").await;
        launched(&local, "s-parent", r#"{"session_name":"review-2"}"#).await;
        launched(&local, "s-parent.corner-cases", "{}").await;
        launched(&local, "s-old", r#"{"session_name":"fix"}"#).await;
        launched(
            &local,
            "s-new",
            r#"{"session_name":"fix","session_name_replace":true}"#,
        )
        .await;
        launched(&local, "imported.bar", r#"{"session_name":"dotted"}"#).await;
        let sessions = AppStateLocalSessions {
            state: local,
            host: Some("build-07".to_string()),
            dashboards: None,
        };
        for (id, name, replace) in [
            ("s-parent", Some("review-2"), false),
            ("s-parent.corner-cases", None, false),
            ("s-old", None, false),
            ("s-new", Some("fix"), true),
            ("imported.bar", Some("dotted"), false),
        ] {
            let registration = sessions.describe(id).await.expect("described");
            let _ = writeln!(
                log,
                "{id}: {}",
                serde_json::to_string(&registration).unwrap()
            );
            assert_eq!(
                (registration.name.as_deref(), registration.replace),
                (name, replace),
                "{id}; {hint}"
            );
        }
    }
}
