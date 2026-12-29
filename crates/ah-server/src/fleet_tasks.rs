// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launching on a connected server through the daemon (Self-Hosted-Fleet M14,
//! `specs/Self-Hosted-Fleet.md` §3.8).
//!
//! A task the local WebUI or the TUI starts with a fleet target is created on
//! that server over the daemon's pooled connection to it, with the catalog
//! entry's credential (the pool's resolver, `server_access::resolve_server_access`
//! in the CLI's daemon), and placed there (§3.4). The local surfaces never see
//! the server's address or its credential. [`UpstreamBroker`] serves this to
//! the REST API through [`ah_rest_server::fleet_upstream::FleetUpstream`] and
//! to the control socket (`LaunchTask` with a fleet target,
//! `GetFleetTargets`).

use ah_domain_types::SessionPriority;
use ah_rest_api_contract::Session;
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, ExecutorInventory, ExecutorSummaryResponse, FleetServer,
    InboxResponse, ProblemDetails, SessionOrigin,
};
use ah_rest_client::{RestClient, RestClientError};
use ah_rest_server::fleet_upstream::{
    FleetPtyFrame, FleetSession, FleetSessionChange, FleetTerminal, FleetTerminalOptions,
    FleetUpstream, FleetUpstreamError,
};
use async_trait::async_trait;
use futures_util::stream::BoxStream;
use serde::{Deserialize, Serialize};

use crate::server_pool::ConnectionState;
use crate::upstream::UpstreamBroker;

/// One connected server and its executors, as the control socket's
/// `GetFleetTargets` reports them to the TUI's fleet picker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FleetTargetServer {
    /// The server as `GET /api/v1/fleet/servers` lists it.
    pub server: FleetServer,
    /// Its executors' ids, when the server could be asked (empty otherwise).
    #[serde(default)]
    pub executors: Vec<String>,
    /// Why the executors could not be read, when they could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The wire name of a pool connection state.
fn state_name(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Connecting => "connecting",
        ConnectionState::Online => "online",
        ConnectionState::Offline => "offline",
    }
}

/// A credential-free account of a failed request to `server`.
pub(crate) fn upstream_error(server: &str, error: RestClientError) -> FleetUpstreamError {
    match error {
        RestClientError::ServerError { status, details } => FleetUpstreamError::Refused {
            server: server.to_string(),
            status: status.as_u16(),
            problem: details,
        },
        RestClientError::Auth(detail) => FleetUpstreamError::Refused {
            server: server.to_string(),
            status: 401,
            problem: Box::new(ProblemDetails {
                problem_type: "about:blank".to_string(),
                title: "Unauthorized".to_string(),
                status: Some(401),
                detail,
                errors: Default::default(),
            }),
        },
        other => FleetUpstreamError::Unavailable {
            server: server.to_string(),
            detail: other.to_string(),
        },
    }
}

impl UpstreamBroker {
    /// Every server in the pool, by name.
    pub fn fleet_servers(&self) -> Vec<FleetServer> {
        let mut servers: Vec<FleetServer> = self
            .pool()
            .status()
            .into_iter()
            .map(|status| FleetServer {
                name: status.name,
                url: status.url,
                state: state_name(status.state).to_string(),
            })
            .collect();
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        servers
    }

    /// The pooled client of `server`, or why there is none.
    pub(crate) fn fleet_client(&self, server: &str) -> Result<RestClient, FleetUpstreamError> {
        let Some(status) = self.pool().status_of(server) else {
            return Err(FleetUpstreamError::UnknownServer(server.to_string()));
        };
        self.pool().client(server).ok_or_else(|| FleetUpstreamError::Unavailable {
            server: server.to_string(),
            detail: format!("it is {}", state_name(status.state)),
        })
    }

    /// `server`'s executor inventory (its `GET /api/v1/executors`).
    pub async fn fleet_executors(
        &self,
        server: &str,
    ) -> Result<ExecutorInventory, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .list_executor_inventory(None, None)
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// `server`'s own executor summary (its `GET /api/v1/executors/summary`).
    pub async fn fleet_executor_summary(
        &self,
        server: &str,
    ) -> Result<ExecutorSummaryResponse, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client
            .get_executor_summary()
            .await
            .map_err(|error| upstream_error(server, error))
    }

    /// `server`'s inbox (its `GET /api/v1/inbox`).
    pub async fn fleet_inbox(&self, server: &str) -> Result<InboxResponse, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        client.get_inbox().await.map_err(|error| upstream_error(server, error))
    }

    /// Create `request` on `server` (its `POST /api/v1/tasks`).
    pub async fn create_fleet_task(
        &self,
        server: &str,
        request: &CreateTaskRequest,
    ) -> Result<CreateTaskResponse, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        tracing::info!(
            server,
            executor = ?request.labels.get("agentHarbor.executorId"),
            requires = request.requires.len(),
            "creating a task on a connected server"
        );
        let mut response = client
            .create_task(request)
            .await
            .map_err(|error| upstream_error(server, error))?;
        // Each session's origin: this server, and the executor it placed the
        // session on, which the server decides while creating the task
        // (§3.4) and reports as `executorId` (Self-Hosted-Fleet M6/M13). A
        // read that fails leaves the executor unknown; the task exists.
        let mut origins = Vec::with_capacity(response.session_ids.len());
        for session_id in &response.session_ids {
            let executor_id = match client.get_session_info(session_id).await {
                Ok(info) => info.executor_id,
                Err(error) => {
                    tracing::debug!(
                        server,
                        session_id = %session_id,
                        error = %error,
                        "could not read the new session's executor"
                    );
                    None
                }
            };
            origins.push(SessionOrigin {
                session_id: session_id.clone(),
                server: server.to_string(),
                executor_id,
            });
        }
        response.origins = origins;
        Ok(response)
    }

    /// Every server with its executors, for a fleet picker. A server that
    /// cannot be asked is still listed, with the reason.
    pub async fn fleet_targets(&self) -> Vec<FleetTargetServer> {
        let mut targets = Vec::new();
        for server in self.fleet_servers() {
            let (executors, error) = match self.fleet_executors(&server.name).await {
                Ok(inventory) => (
                    inventory.items.into_iter().map(|executor| executor.id).collect(),
                    None,
                ),
                Err(error) => (
                    Vec::new(),
                    Some(ah_rest_server::error::ServerError::from(error).to_string()),
                ),
            };
            targets.push(FleetTargetServer {
                server,
                executors,
                error,
            });
        }
        targets
    }
}

#[async_trait]
impl FleetUpstream for UpstreamBroker {
    fn servers(&self) -> Vec<FleetServer> {
        self.fleet_servers()
    }

    async fn executors(&self, server: &str) -> Result<ExecutorInventory, FleetUpstreamError> {
        self.fleet_executors(server).await
    }

    async fn executor_summary(
        &self,
        server: &str,
    ) -> Result<ExecutorSummaryResponse, FleetUpstreamError> {
        self.fleet_executor_summary(server).await
    }

    async fn create_task(
        &self,
        server: &str,
        request: &CreateTaskRequest,
    ) -> Result<CreateTaskResponse, FleetUpstreamError> {
        self.create_fleet_task(server, request).await
    }

    async fn inbox(&self, server: &str) -> Result<InboxResponse, FleetUpstreamError> {
        self.fleet_inbox(server).await
    }

    async fn captcha_ledger_post(
        &self,
        server: &str,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, FleetUpstreamError> {
        let client = self.fleet_client(server)?;
        let Some(device_id) = self.device_id() else {
            return Err(FleetUpstreamError::Unavailable {
                server: server.to_string(),
                detail: "this machine's device id is not known yet".to_string(),
            });
        };
        let mut headers = reqwest::header::HeaderMap::new();
        let value = reqwest::header::HeaderValue::from_str(device_id).map_err(|_| {
            FleetUpstreamError::Unavailable {
                server: server.to_string(),
                detail: "this machine's device id is not a header value".to_string(),
            }
        })?;
        headers.insert(
            ah_rest_api_contract::direct_sessions::DIRECT_SESSION_ORIGIN_HEADER,
            value,
        );
        client
            .request_json_with_headers(reqwest::Method::POST, path, headers, Some(body))
            .await
            .map_err(|error| upstream_error(server, error))
    }

    fn sessions(&self) -> Vec<FleetSession> {
        self.fleet_sessions()
    }

    fn session_changes(&self) -> BoxStream<'static, FleetSessionChange> {
        self.fleet_session_changes()
    }

    async fn session(&self, server: &str, session_id: &str) -> Result<Session, FleetUpstreamError> {
        self.fleet_session(server, session_id).await
    }

    async fn update_session_priority(
        &self,
        server: &str,
        session_id: &str,
        priority: SessionPriority,
    ) -> Result<Session, FleetUpstreamError> {
        self.fleet_update_session_priority(server, session_id, priority).await
    }

    async fn session_history(
        &self,
        server: &str,
        session_id: &str,
    ) -> Result<Vec<ah_rest_api_contract::SessionEvent>, FleetUpstreamError> {
        self.fleet_session_history(server, session_id).await
    }

    async fn session_history_page(
        &self,
        server: &str,
        session_id: &str,
        query: Option<&str>,
    ) -> Result<serde_json::Value, FleetUpstreamError> {
        self.fleet_session_history_page(server, session_id, query).await
    }

    async fn session_events(
        &self,
        server: &str,
        session_id: &str,
        query: Option<&str>,
        last_event_id: Option<&str>,
    ) -> Result<
        BoxStream<'static, ah_rest_server::fleet_upstream::FleetEventFrame>,
        FleetUpstreamError,
    > {
        self.fleet_session_events(server, session_id, query, last_event_id).await
    }

    async fn claim_item(
        &self,
        server: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<ah_rest_api_contract::InboxClaimOutcome, FleetUpstreamError> {
        self.fleet_claim_item(server, item_id, claimant).await
    }

    async fn release_item_claim(
        &self,
        server: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<(), FleetUpstreamError> {
        self.fleet_release_item_claim(server, item_id, claimant).await
    }

    async fn deliver_manager_decision(
        &self,
        server: &str,
        session_id: &str,
        delivery: &ah_rest_api_contract::ManagerDecisionDelivery,
    ) -> Result<ah_rest_api_contract::ManagerDecisionAnswer, FleetUpstreamError> {
        self.fleet_deliver_manager_decision(server, session_id, delivery).await
    }

    async fn stop_manager(
        &self,
        server: &str,
        item_id: &str,
    ) -> Result<ah_rest_api_contract::InboxManagerStopped, FleetUpstreamError> {
        self.fleet_stop_manager(server, item_id).await
    }

    async fn prompt_session(
        &self,
        server: &str,
        session_id: &str,
        request: &ah_rest_api_contract::SessionPromptRequest,
    ) -> Result<ah_rest_api_contract::SessionPromptResponse, FleetUpstreamError> {
        self.fleet_prompt_session(server, session_id, request).await
    }

    async fn respond_to_question(
        &self,
        server: &str,
        session_id: &str,
        request_id: &str,
        request: &ah_rest_api_contract::RespondToFeedbackRequest,
    ) -> Result<serde_json::Value, FleetUpstreamError> {
        self.fleet_respond_to_question(server, session_id, request_id, request).await
    }

    async fn set_question_tags(
        &self,
        server: &str,
        session_id: &str,
        request_id: &str,
        change: &ah_rest_api_contract::FeedbackTagsChange,
    ) -> Result<ah_rest_api_contract::FeedbackTagsResponse, FleetUpstreamError> {
        self.fleet_set_question_tags(server, session_id, request_id, change).await
    }

    fn session_pty(
        &self,
        server: &str,
        session_id: &str,
    ) -> Result<BoxStream<'static, FleetPtyFrame>, FleetUpstreamError> {
        self.fleet_session_pty(server, session_id)
    }

    async fn open_terminal(
        &self,
        server: &str,
        session_id: &str,
        options: FleetTerminalOptions,
    ) -> Result<FleetTerminal, FleetUpstreamError> {
        self.open_fleet_terminal(server, session_id, options).await
    }
}
