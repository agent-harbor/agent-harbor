// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's connected servers, as its REST API serves them to the local
//! WebUI (Self-Hosted-Fleet M14, `specs/Self-Hosted-Fleet.md` §3.8).
//!
//! The REST server does not hold the connections itself: the workstation's
//! daemon runtime starts the connection pool after the REST state exists and
//! installs a [`FleetUpstream`] into the [`FleetUpstreamSlot`] the
//! configuration carries (the pattern of
//! `ServerConfig::account_limits_manual_refresh`). A server with nothing
//! installed — a hub, a test server — serves an empty server list, refuses
//! executor reads with `404`, and refuses a task whose labels name a server
//! (`ah_rest_api_contract::TASK_SERVER_LABEL`) with `400` rather than run it
//! itself while the caller believes it runs elsewhere.
//!
//! Self-Hosted-Fleet M15 adds the fleet's sessions: the daemon's index of the
//! sessions on its connected servers ([`FleetUpstream::sessions`], the
//! coarse lifecycle index of Federated-Remote-Daemon M2) and its changes
//! ([`FleetUpstream::session_changes`]), which `GET /api/v1/sessions` merges
//! into the local list and `GET /api/v1/sessions/{id}/events` follows for a
//! fleet session; the server's own view of one session
//! ([`FleetUpstream::session`]); and the session's terminal
//! ([`FleetUpstream::open_terminal`]), which the terminal WebSocket of a
//! fleet session bridges to, the session raised to its full stream while it
//! is open. The defaults describe a daemon with no fleet (nothing listed,
//! nothing opened), so an implementation only overrides what it serves.

use std::sync::{Arc, RwLock};

use ah_domain_types::SessionPriority;
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, ExecutorInventory, ExecutorSummaryResponse, FleetServer,
    InboxClaimOutcome, InboxResponse, ManagerDecisionAnswer, ManagerDecisionDelivery,
    ProblemDetails, Session, SessionEvent, SessionPromptRequest, SessionPromptResponse,
    SessionStatus,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::stream::BoxStream;

use crate::error::ServerError;

/// Why the daemon could not do what was asked of a connected server.
#[derive(Debug, Clone, PartialEq)]
pub enum FleetUpstreamError {
    /// No `[servers.<name>]` entry of that name.
    UnknownServer(String),
    /// The server is not reachable now (offline, connecting, a transport
    /// failure); a retry may succeed.
    Unavailable {
        /// The catalog name.
        server: String,
        /// Credential-free reason.
        detail: String,
    },
    /// The server answered with an error; its problem document is relayed.
    Refused {
        /// The catalog name.
        server: String,
        /// The server's HTTP status.
        status: u16,
        /// The server's problem document.
        problem: Box<ProblemDetails>,
    },
}

impl From<FleetUpstreamError> for ServerError {
    fn from(error: FleetUpstreamError) -> Self {
        match error {
            FleetUpstreamError::UnknownServer(server) => ServerError::NotFound(format!(
                "no connected server named '{server}' (see `ah servers list`)"
            )),
            FleetUpstreamError::Unavailable { server, detail } => ServerError::ServiceUnavailable(
                format!("the connected server '{server}' is not reachable now: {detail}"),
            ),
            FleetUpstreamError::Refused {
                server,
                status,
                problem,
            } => ServerError::UpstreamRefused {
                server,
                status,
                problem,
            },
        }
    }
}

/// One session on a connected server, as the daemon's lifecycle index knows
/// it (Self-Hosted-Fleet M15): with `server` and `executor`, its origin.
#[derive(Debug, Clone, PartialEq)]
pub struct FleetSession {
    /// The catalog name of the server it lives on.
    pub server: String,
    pub session_id: String,
    /// The enrolled executor of `server` it runs on, when known.
    pub executor: Option<String>,
    pub status: SessionStatus,
    /// The agent software (`claude`, `codex`, ...), when the server said.
    pub agent: Option<String>,
    /// The repository, credential-free, when the server said.
    pub repo: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    /// The front-end the session was started from (FES-AREQ10), as its
    /// server reported it; `unknown` from a server that predates it.
    pub origin_front_end: ah_domain_types::OriginFrontEnd,
    /// The machine it runs on (its `workspace.host`), when its server knows
    /// it; `server` names only the server that lists it.
    pub host: Option<String>,
    /// What a front-end shows it as, as its server shows it (FES-AREQ9):
    /// the prompt's first line, description, handle, branch, and what its
    /// machine withholds.
    pub title: Option<String>,
    pub description: Option<String>,
    pub handle: Option<ah_rest_api_contract::SessionHandleView>,
    pub branch: Option<String>,
    pub withheld: Vec<String>,
}

/// A change of the daemon's index of fleet sessions.
#[derive(Debug, Clone, PartialEq)]
pub enum FleetSessionChange {
    /// A session was added or its state changed. Boxed: a fleet session
    /// carries its display fields (title, handle, ...), so the other
    /// variants would otherwise each take its size.
    Upserted(Box<FleetSession>),
    /// A session left the index (deleted on its server, or gone from it).
    Removed { server: String, session_id: String },
    /// Sessions changed in bulk (a server's sessions were rebuilt from its
    /// list, a server left the catalog, or this follower fell behind): read
    /// [`FleetUpstream::sessions`] again.
    Rebuilt,
}

/// One Server-Sent Event of a fleet session's PTY stream on its server
/// (`GET /api/v1/sessions/{id}/pty`), as the server sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetPtyFrame {
    /// The SSE event name (`pty`).
    pub event: Option<String>,
    pub data: String,
}

/// One Server-Sent Event of a fleet session's event stream on its server
/// (`GET /api/v1/sessions/{id}/events`), as the server sent it: its name,
/// its id (the session event's sequence number) and its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetEventFrame {
    pub event: Option<String>,
    pub id: Option<String>,
    pub data: String,
}

/// How the terminal of a fleet session is attached: the options of
/// `GET /api/v1/sessions/{id}/terminal` the daemon passes on to the server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FleetTerminalOptions {
    /// Watch without typing (`mode=observer`); enforced by the daemon and
    /// again by the server and the machine running the session.
    pub read_only: bool,
    /// `screen`, a byte count, or `none`; `None`: the server's default.
    pub backlog: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

/// An open terminal of a fleet session.
pub struct FleetTerminal {
    /// The catalog name of the session's server.
    pub server: String,
    /// The session-socket byte stream (length-prefixed `TaskManagerMessage`
    /// frames: `ServerToFollower` down, `FollowerToServer` up), the stream a
    /// local attach reads from the recorder's socket.
    pub stream: ah_ipc::BoxedIpcStream,
    /// Holds the session raised to its full event and PTY stream on its
    /// server (Federated-Remote-Daemon M2 elevation) for as long as the
    /// terminal is open; dropping it lets the session fall back to lifecycle
    /// tracking.
    pub elevation: Option<Box<dyn Send + Sync>>,
}

impl std::fmt::Debug for FleetTerminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetTerminal")
            .field("server", &self.server)
            .field("elevated", &self.elevation.is_some())
            .finish_non_exhaustive()
    }
}

/// The daemon's connections to its `[servers.<name>]` entries, as the REST
/// API uses them.
#[async_trait]
pub trait FleetUpstream: Send + Sync {
    /// Every connected server, by name.
    fn servers(&self) -> Vec<FleetServer>;

    /// `server`'s executors: its `GET /api/v1/executors`, read over the
    /// daemon's connection with the catalog entry's credential.
    async fn executors(&self, server: &str) -> Result<ExecutorInventory, FleetUpstreamError>;

    /// `server`'s own executor summary (its `GET /api/v1/executors/summary`,
    /// what its WebUI's badge shows), read over the daemon's connection with
    /// the catalog entry's credential (DAPP-AREQ3).
    async fn executor_summary(
        &self,
        server: &str,
    ) -> Result<ExecutorSummaryResponse, FleetUpstreamError> {
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Create `request` on `server` (its `POST /api/v1/tasks`), where its
    /// placement (an executor label, `requires`) is decided.
    async fn create_task(
        &self,
        server: &str,
        request: &CreateTaskRequest,
    ) -> Result<CreateTaskResponse, FleetUpstreamError>;

    /// Every session on the connected servers, from the daemon's lifecycle
    /// index (one row per catalog name that lists it).
    fn sessions(&self) -> Vec<FleetSession> {
        Vec::new()
    }

    /// The index's changes from now on; ends when the daemon stops.
    fn session_changes(&self) -> BoxStream<'static, FleetSessionChange> {
        Box::pin(futures::stream::empty())
    }

    /// `server`'s own view of `session_id` (its `GET /api/v1/sessions/{id}`),
    /// read over the daemon's connection.
    async fn session(&self, server: &str, session_id: &str) -> Result<Session, FleetUpstreamError> {
        let _ = session_id;
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// POST `body` to `path` of `server`'s captcha ledger
    /// (`crate::captcha_ledger`, AQ13), over the daemon's connection with
    /// the catalog entry's credential and this machine's device id
    /// (`X-AH-Device-Id`), and return the answer. A daemon with no
    /// connection to `server` answers [`FleetUpstreamError::Unavailable`]:
    /// the caller refuses `cap_unavailable`, never reserves locally.
    async fn captcha_ledger_post(
        &self,
        server: &str,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, FleetUpstreamError> {
        let _ = (path, body);
        Err(FleetUpstreamError::Unavailable {
            server: server.to_string(),
            detail: "this daemon has no connection to it".to_string(),
        })
    }

    /// `server`'s inbox (its `GET /api/v1/inbox`), read over the daemon's
    /// connection with the catalog entry's credential, for the merged inbox
    /// (`specs/Inbox-Prioritization.md` § "A fleet's inbox through the local
    /// daemon").
    async fn inbox(&self, server: &str) -> Result<InboxResponse, FleetUpstreamError> {
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Set `server`'s session `session_id` to `priority` (its
    /// `PATCH /api/v1/sessions/{id}`), over the daemon's connection with the
    /// catalog entry's credential: an inbox item's priority change goes to
    /// its server (`specs/Inbox-Prioritization.md` § "A fleet's inbox through
    /// the local daemon"). Returns the session as the server now has it.
    async fn update_session_priority(
        &self,
        server: &str,
        session_id: &str,
        priority: SessionPriority,
    ) -> Result<Session, FleetUpstreamError> {
        let _ = (session_id, priority);
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// `server`'s history of `session_id` (its
    /// `GET /api/v1/sessions/{id}/events/history`, the latest page), oldest
    /// first: what a Manager on this server is shown of another server's
    /// session (`specs/Manager-Agent.md` § The evaluation scheduler,
    /// "Sessions on other servers", "What the owner supplies").
    async fn session_history(
        &self,
        server: &str,
        session_id: &str,
    ) -> Result<Vec<SessionEvent>, FleetUpstreamError> {
        let _ = session_id;
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// `server`'s own answer to `GET /api/v1/sessions/{id}/events/history`
    /// with the caller's `query` (`limit`, `before`, `view`, `redact`, as
    /// sent), relayed as it is: the daemon's `/events/history` of a fleet
    /// session, whose recordings are on its server (FES-AREQ9; the daemon
    /// federation issue, item 7).
    async fn session_history_page(
        &self,
        server: &str,
        session_id: &str,
        query: Option<&str>,
    ) -> Result<serde_json::Value, FleetUpstreamError> {
        let _ = (session_id, query);
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// `server`'s own event stream of `session_id` (its
    /// `GET /api/v1/sessions/{id}/events?{query}`, resumed after
    /// `last_event_id` when given), relayed frame by frame with the server's
    /// ids: the daemon's `/events` of a fleet session, so a front-end that
    /// follows it gets its history and live events, and resumes after the
    /// last id it read, as on the server (the daemon federation issue,
    /// item 7). The stream ends when the server's does.
    async fn session_events(
        &self,
        server: &str,
        session_id: &str,
        query: Option<&str>,
        last_event_id: Option<&str>,
    ) -> Result<BoxStream<'static, FleetEventFrame>, FleetUpstreamError> {
        let _ = (session_id, query, last_event_id);
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Claim `server`'s inbox item `item_id` for `claimant` (its
    /// `POST /api/v1/inbox/items/{itemId}/claim`): a scheduler claims another
    /// server's item on that server ("The claim is taken on the owning
    /// server"). Another Manager's live claim is an answer
    /// ([`InboxClaimOutcome::Held`]), not an error.
    async fn claim_item(
        &self,
        server: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<InboxClaimOutcome, FleetUpstreamError> {
        let _ = (item_id, claimant);
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Release `claimant`'s claim on `server`'s inbox item `item_id` (its
    /// `DELETE /api/v1/inbox/items/{itemId}/claim`); another claimant's claim
    /// is left alone there.
    async fn release_item_claim(
        &self,
        server: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<(), FleetUpstreamError> {
        let _ = (item_id, claimant);
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Stop the Manager's activity on `server`'s inbox item `item_id`, for
    /// the user (its `POST /api/v1/inbox/items/{itemId}/stop-manager`): the
    /// stop is taken where the item's claims are held. A refusal is the
    /// server's, relayed.
    async fn stop_manager(
        &self,
        server: &str,
        item_id: &str,
    ) -> Result<ah_rest_api_contract::InboxManagerStopped, FleetUpstreamError> {
        let _ = item_id;
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Send `server` a Manager's decision about its session `session_id`
    /// (its `POST /api/v1/sessions/{id}/manager-decision`): only the decision
    /// crosses servers, and the owner checks the claim, the wait and the
    /// session's own consent before it delivers (`specs/Manager-Agent.md`
    /// § The evaluation scheduler, "Sessions on other servers", "Only the
    /// decision crosses the substrate"). The owner's verdict and its `409`
    /// refusals are answers ([`ManagerDecisionAnswer`]), not errors.
    async fn deliver_manager_decision(
        &self,
        server: &str,
        session_id: &str,
        delivery: &ManagerDecisionDelivery,
    ) -> Result<ManagerDecisionAnswer, FleetUpstreamError> {
        let _ = (session_id, delivery);
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Send `server` a message for its session `session_id` (its
    /// `POST /api/v1/sessions/{id}/prompt`), as the daemon's own prompt route
    /// does for a fleet session (`specs/REST-Service/API.md` § Send Prompt to
    /// Existing Session, "a fleet session on a daemon"). A refusal is the
    /// server's, relayed.
    async fn prompt_session(
        &self,
        server: &str,
        session_id: &str,
        request: &SessionPromptRequest,
    ) -> Result<SessionPromptResponse, FleetUpstreamError> {
        let _ = (session_id, request);
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Send `server` an answer to the question its session `session_id`
    /// holds under `request_id` (its
    /// `POST /api/v1/sessions/{id}/feedback/{request}/respond`), as the
    /// daemon's own answer route does for a fleet session: the owner checks
    /// that the question is still held and types the answer. Its body
    /// (`accepted`, or `accepted: false` with a `reason`) is relayed as it
    /// answered; an error status is a refusal, relayed.
    async fn respond_to_question(
        &self,
        server: &str,
        session_id: &str,
        request_id: &str,
        request: &ah_rest_api_contract::RespondToFeedbackRequest,
    ) -> Result<serde_json::Value, FleetUpstreamError> {
        let _ = (session_id, request_id, request);
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Change the tags of the feedback request `request_id` that `server`'s
    /// session `session_id` raised (its
    /// `PATCH /api/v1/sessions/{id}/feedback/{request}/tags`), as the daemon's
    /// own tags route does for a fleet session (`specs/Agent-Feedback.md`
    /// § Tags, "Changing them"). The owner applies and normalizes the change;
    /// its answer is relayed, its refusal (`400`, `404`) too.
    async fn set_question_tags(
        &self,
        server: &str,
        session_id: &str,
        request_id: &str,
        change: &ah_rest_api_contract::FeedbackTagsChange,
    ) -> Result<ah_rest_api_contract::FeedbackTagsResponse, FleetUpstreamError> {
        let _ = (session_id, request_id, change);
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Follow `server`'s PTY stream of `session_id` (its
    /// `GET /api/v1/sessions/{id}/pty`), the session raised to its full
    /// stream for as long as the returned stream is held; the stream ends
    /// when the server's does (an ended session's replay is over).
    fn session_pty(
        &self,
        server: &str,
        session_id: &str,
    ) -> Result<BoxStream<'static, FleetPtyFrame>, FleetUpstreamError> {
        let _ = session_id;
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    /// Open the terminal of `session_id` on `server` with the catalog
    /// entry's credential, the session raised to its full stream while the
    /// returned terminal is held.
    async fn open_terminal(
        &self,
        server: &str,
        session_id: &str,
        options: FleetTerminalOptions,
    ) -> Result<FleetTerminal, FleetUpstreamError> {
        let _ = (session_id, options);
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }
}

/// Where the daemon installs its [`FleetUpstream`]; empty by default. Cloning
/// shares it.
#[derive(Clone, Default)]
pub struct FleetUpstreamSlot {
    inner: Arc<RwLock<Option<Arc<dyn FleetUpstream>>>>,
}

impl std::fmt::Debug for FleetUpstreamSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetUpstreamSlot")
            .field("installed", &self.get().is_some())
            .finish()
    }
}

impl FleetUpstreamSlot {
    /// Install `upstream`, replacing any installed one.
    pub fn install(&self, upstream: Arc<dyn FleetUpstream>) {
        *self.inner.write().unwrap_or_else(|poison| poison.into_inner()) = Some(upstream);
    }

    /// Remove the installed upstream (at shutdown).
    pub fn uninstall(&self) {
        *self.inner.write().unwrap_or_else(|poison| poison.into_inner()) = None;
    }

    /// The installed upstream, if any.
    pub fn get(&self) -> Option<Arc<dyn FleetUpstream>> {
        self.inner.read().unwrap_or_else(|poison| poison.into_inner()).clone()
    }
}

/// The connected server `labels` names ([`ah_rest_api_contract::TASK_SERVER_LABEL`]),
/// trimmed; `None` when absent or blank.
#[must_use]
pub fn requested_server(labels: &std::collections::HashMap<String, String>) -> Option<&str> {
    labels
        .get(ah_rest_api_contract::TASK_SERVER_LABEL)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_label_is_read_trimmed_and_blank_is_none() {
        let mut labels = std::collections::HashMap::new();
        assert_eq!(requested_server(&labels), None);
        labels.insert(
            ah_rest_api_contract::TASK_SERVER_LABEL.to_string(),
            "  ".into(),
        );
        assert_eq!(requested_server(&labels), None);
        labels.insert(
            ah_rest_api_contract::TASK_SERVER_LABEL.to_string(),
            " hub ".into(),
        );
        assert_eq!(requested_server(&labels), Some("hub"));
    }

    #[test]
    fn an_empty_slot_holds_nothing_until_installed() {
        struct Nothing;
        #[async_trait]
        impl FleetUpstream for Nothing {
            fn servers(&self) -> Vec<FleetServer> {
                Vec::new()
            }
            async fn executors(
                &self,
                server: &str,
            ) -> Result<ExecutorInventory, FleetUpstreamError> {
                Err(FleetUpstreamError::UnknownServer(server.to_string()))
            }
            async fn create_task(
                &self,
                server: &str,
                _request: &CreateTaskRequest,
            ) -> Result<CreateTaskResponse, FleetUpstreamError> {
                Err(FleetUpstreamError::UnknownServer(server.to_string()))
            }
        }
        let slot = FleetUpstreamSlot::default();
        assert!(slot.get().is_none());
        let shared = slot.clone();
        shared.install(Arc::new(Nothing));
        assert!(slot.get().is_some(), "clones share the slot");
        slot.uninstall();
        assert!(shared.get().is_none());
    }
}
