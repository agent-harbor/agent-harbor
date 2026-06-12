// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `FireDispatcher` trait + the production [`RestFireDispatcher`]
//! implementation.
//!
//! The trait abstracts "what to do when a scheduled task fires".  The
//! [`crate::runner::Runner`] has already inserted a `Pending` row in
//! `scheduled_task_runs` keyed `(scheduled_task_id, fire_at)` before
//! calling `dispatch()`; the dispatcher's job is to act on the
//! configured [`ah_domain_types::scheduled_task::ScheduledTaskSpec`]
//! variant and return a [`DispatchOutcome`] that tells the Runner
//! which fields to write back on the run row.
//!
//! ## Production wiring
//!
//! [`RestFireDispatcher`] is wired against an in-process [`reqwest`]
//! client pointed at the host's own REST surface.
//!
//! - [`ScheduledTaskSpec::Task`] posts to `POST /api/v1/tasks` with the
//!   stored `task_payload_json` body.  This route exists today
//!   (`ah-rest-server/src/handlers/tasks.rs`) so the production path is
//!   live.
//! - [`ScheduledTaskSpec::DelegatedAgentInbound`] posts to
//!   `POST /api/v1/delegated-agents/{agent_id}/inbound` with a
//!   [`SynthesizeInboundRequest`]-shaped body carrying the configured
//!   `scope_key` + `inbound_payload_json`.  The handler runs the F.7
//!   engagement filter (and F.13 quota gate when wired), then either
//!   resolves an existing session or creates a fresh one.  The S.4
//!   follow-on (June 2026) landed this route; the dispatcher's
//!   `dispatch_delegated_inbound` method now wires through end-to-end.
//!
//! See the milestone status entry under §S.4 in
//! `specs/Public/Scheduled-Tasks.milestones.org` for the wiring
//! receipt.

use ah_domain_types::scheduled_task::{ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec};
use async_trait::async_trait;
use std::sync::Arc;

// ---------------------------------------------------------------------
// DispatchOutcome
// ---------------------------------------------------------------------

/// Result of a successful [`FireDispatcher::dispatch`] call.
///
/// All fields are optional because some target variants don't produce
/// every kind of downstream id (e.g. the
/// [`ScheduledTaskSpec::DelegatedAgentInbound`] variant creates a
/// session id but not a task id, and vice-versa).  The Runner writes
/// whichever fields are `Some` into the matching columns of the run
/// row.
#[derive(Debug, Default, Clone)]
pub struct DispatchOutcome {
    /// The Delegated-Agent session id created for this fire (for
    /// `DelegatedAgentInbound` target variants).
    pub target_session_id: Option<String>,

    /// The workspace task id created for this fire (for `Task` target
    /// variants).
    pub target_task_id: Option<String>,

    /// Optional bag of dispatch-time + result metadata the dispatcher
    /// wants to round-trip onto the run row's `metadata_json` column.
    /// The Runner writes this verbatim; tests may inspect it.
    pub metadata: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------
// DispatchError
// ---------------------------------------------------------------------

/// Errors a [`FireDispatcher`] may return.
///
/// The Runner records the error string on the run row's `error`
/// column and transitions the row to [`ah_domain_types::scheduled_task::RunState::Failed`].
/// The Runner does NOT abort its loop on a dispatch error — the next
/// fire of the same task (or any other task) proceeds normally.
#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    /// The dispatcher couldn't reach the target surface — network
    /// failure, timeout, etc.  Surfaced to the run row's `error`
    /// column for operator visibility.
    #[error("transport error: {0}")]
    Transport(String),

    /// The target surface accepted the request but rejected it — e.g.
    /// the task body was malformed, the delegated agent doesn't exist,
    /// or a REST handler returned 4xx.
    #[error("target rejected: {0}")]
    Rejected(String),
}

// ---------------------------------------------------------------------
// FireDispatcher trait
// ---------------------------------------------------------------------

/// Abstraction over "what to do when a scheduled task fires".
///
/// Implementations:
///
/// * [`RestFireDispatcher`] — production impl that POSTs to the local
///   REST surface.
/// * [`crate::stubs::StubFireDispatcher`] — test impl that records
///   each dispatch and returns a configurable [`DispatchOutcome`].
///
/// The trait is generic over `&ScheduledTask` + `&ScheduledTaskRun` so
/// the dispatcher can read both the task's `target_spec_json` and the
/// run's `fire_at` (for logging / metadata).  Implementations must be
/// `Send + Sync + 'static` — the Runner shares them across fire
/// dispatches and tests may pass them to multiple threads.
#[async_trait]
pub trait FireDispatcher: Send + Sync + 'static {
    /// Dispatch a single fire.  The Runner has already inserted a
    /// `Pending` `scheduled_task_runs` row keyed
    /// `(scheduled_task_id, fire_at)`; the dispatcher's job is to
    /// translate the `task.target` variant into the appropriate
    /// downstream call and return a [`DispatchOutcome`] for the
    /// Runner to persist on the run row.
    async fn dispatch(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
    ) -> Result<DispatchOutcome, DispatchError>;

    /// Best-effort cancellation of the downstream workspace task or
    /// session a previous fire created.  Used by
    /// [`ah_domain_types::scheduled_task::ConcurrencyPolicy::Replace`]
    /// enforcement (S.5): when a new fire arrives while a previous
    /// run is still in-flight, the Runner flips the older run row to
    /// [`ah_domain_types::scheduled_task::RunState::Replaced`] and
    /// asks the dispatcher to cancel the downstream task.
    ///
    /// Semantics:
    ///
    /// * The production [`RestFireDispatcher`] POSTs
    ///   `/api/v1/tasks/{id}/cancel`; a 404 (the task already finished)
    ///   is treated as a successful no-op.
    /// * Stub implementations record the request for test inspection
    ///   and return `Ok(())`.
    /// * `target_task_id` is `None` when the previous fire was claimed
    ///   but had not yet reached dispatch (state = `Pending`); in that
    ///   case the implementation returns `Ok(())` without contacting
    ///   the regular task surface.
    ///
    /// The default implementation is a no-op so existing dispatcher
    /// impls don't break source compatibility; callers that need
    /// cancellation semantics override it explicitly.
    async fn cancel(&self, _target_task_id: Option<&str>) -> Result<(), DispatchError> {
        Ok(())
    }
}

// ---------------------------------------------------------------------
// RestFireDispatcher — production impl
// ---------------------------------------------------------------------

/// Production [`FireDispatcher`] that POSTs to the local REST surface.
///
/// Wraps an in-process [`reqwest::Client`] pointed at the configured
/// base URL (typically `http://127.0.0.1:<port>/api/v1`).  Two routes:
///
/// - `POST {base_url}/tasks` for [`ScheduledTaskSpec::Task`] variants.
/// - `POST {base_url}/delegated-agents/{agent_id}/inbound` for
///   [`ScheduledTaskSpec::DelegatedAgentInbound`] (DEFERRED — see the
///   module-level docstring for status).
///
/// The dispatcher carries an optional bearer token used by both routes
/// to authenticate the scheduler-runtime-originated calls against the
/// host's normal auth middleware.
#[derive(Clone)]
pub struct RestFireDispatcher {
    /// REST base URL, e.g. `http://127.0.0.1:8080/api/v1`.  No trailing
    /// slash — the dispatcher appends `/tasks` / `/delegated-agents/...`
    /// suffixes.
    base_url: Arc<String>,

    /// Shared `reqwest::Client` so connection pooling carries across
    /// dispatches.  `Arc`-wrapped so cloning the dispatcher is cheap.
    http_client: reqwest::Client,

    /// Optional bearer token to attach to each request.  When `None`,
    /// the dispatcher relies on the host's auth middleware being
    /// configured to accept localhost-originated requests without a
    /// token (the typical dev / single-host deployment).
    bearer_token: Option<Arc<String>>,
}

impl RestFireDispatcher {
    /// Construct a new [`RestFireDispatcher`] pointed at `base_url`.
    ///
    /// `base_url` should not end with a slash; the dispatcher appends
    /// the per-target path itself.  An optional `bearer_token` is
    /// attached as `Authorization: Bearer <token>` on every request.
    pub fn new(base_url: impl Into<String>, bearer_token: Option<String>) -> Self {
        Self {
            base_url: Arc::new(base_url.into()),
            http_client: reqwest::Client::new(),
            bearer_token: bearer_token.map(Arc::new),
        }
    }

    /// Construct with a caller-provided `reqwest::Client` for tests
    /// that want to point the dispatcher at a `mockito`-style local
    /// listener.  Not used by production callers today.
    pub fn with_client(
        base_url: impl Into<String>,
        bearer_token: Option<String>,
        client: reqwest::Client,
    ) -> Self {
        Self {
            base_url: Arc::new(base_url.into()),
            http_client: client,
            bearer_token: bearer_token.map(Arc::new),
        }
    }

    fn attach_auth(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.bearer_token.as_deref() {
            Some(token) => builder.bearer_auth(token),
            None => builder,
        }
    }

    async fn dispatch_task(
        &self,
        task_payload_json: &serde_json::Value,
    ) -> Result<DispatchOutcome, DispatchError> {
        let url = format!("{}/tasks", self.base_url);
        let builder = self.http_client.post(&url).json(task_payload_json);
        let response = self
            .attach_auth(builder)
            .send()
            .await
            .map_err(|e| DispatchError::Transport(format!("POST {url} failed: {e}")))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(DispatchError::Rejected(format!(
                "POST {url} returned {status}: {body}"
            )));
        }
        let body_json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| DispatchError::Rejected(format!("invalid JSON response: {e}")))?;
        // Extract the task id from the response.  The standard shape is
        // either `{ "id": "..." }` or `{ "task": { "id": "..." } }`;
        // honor both for forward-compatibility.
        let task_id = body_json
            .get("id")
            .and_then(|v| v.as_str())
            .or_else(|| body_json.get("task").and_then(|t| t.get("id")).and_then(|v| v.as_str()))
            .map(|s| s.to_string());
        Ok(DispatchOutcome {
            target_session_id: None,
            target_task_id: task_id,
            metadata: Some(body_json),
        })
    }

    async fn dispatch_delegated_inbound(
        &self,
        agent_id: &str,
        scope_key: &str,
        inbound_payload_json: &serde_json::Value,
    ) -> Result<DispatchOutcome, DispatchError> {
        // S.4 follow-on wire: POST to
        // /delegated-agents/{agent_id}/inbound with the synthetic-
        // inbound shape the REST handler expects (see
        // `ah_rest_server::handlers::delegated_agent_inbound`).
        let url = format!(
            "{base}/delegated-agents/{agent_id}/inbound",
            base = self.base_url,
        );
        let body = serde_json::json!({
            "scope_key": scope_key,
            "inbound_payload": inbound_payload_json,
            "origin": "scheduled_task",
        });
        let builder = self.http_client.post(&url).json(&body);
        let response = self
            .attach_auth(builder)
            .send()
            .await
            .map_err(|e| DispatchError::Transport(format!("POST {url} failed: {e}")))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(DispatchError::Rejected(format!(
                "POST {url} returned {status}: {text}"
            )));
        }
        let body_json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| DispatchError::Rejected(format!("invalid JSON response: {e}")))?;
        // The handler returns either
        // `{ "outcome": "accepted", "session_id": "...", "created": ... }`
        // or `{ "outcome": "rejected", "reason": "...", "detail": {...} }`.
        // The rejected branch is a successful HTTP call (2xx) but a
        // failed dispatch from the scheduler's point of view -- the
        // synthetic inbound was rejected by the agent's engagement
        // filter.  Surface that as `DispatchError::Rejected` so the
        // run row is `Failed` with the explanatory reason.
        let outcome_tag = body_json.get("outcome").and_then(|v| v.as_str()).unwrap_or("");
        match outcome_tag {
            "accepted" => {
                let session_id =
                    body_json.get("session_id").and_then(|v| v.as_str()).map(|s| s.to_string());
                Ok(DispatchOutcome {
                    target_session_id: session_id,
                    target_task_id: None,
                    metadata: Some(body_json),
                })
            }
            "rejected" => {
                let reason = body_json.get("reason").and_then(|v| v.as_str()).unwrap_or("unknown");
                Err(DispatchError::Rejected(format!(
                    "engagement gateway rejected inbound: {reason}"
                )))
            }
            _ => Err(DispatchError::Rejected(format!(
                "POST {url} returned unrecognized outcome shape: {body_json}"
            ))),
        }
    }
}

#[async_trait]
impl FireDispatcher for RestFireDispatcher {
    async fn dispatch(
        &self,
        task: &ScheduledTask,
        _run: &ScheduledTaskRun,
    ) -> Result<DispatchOutcome, DispatchError> {
        match &task.target {
            ScheduledTaskSpec::Task { task_payload_json } => {
                self.dispatch_task(task_payload_json).await
            }
            ScheduledTaskSpec::DelegatedAgentInbound {
                agent_id,
                scope_key,
                inbound_payload_json,
            } => self.dispatch_delegated_inbound(agent_id, scope_key, inbound_payload_json).await,
        }
    }

    async fn cancel(&self, target_task_id: Option<&str>) -> Result<(), DispatchError> {
        let Some(id) = target_task_id else {
            // The previous fire was claimed but never reached dispatch
            // (state = Pending).  No downstream task exists yet; the
            // Runner's flip-to-Replaced is sufficient on its own.
            return Ok(());
        };
        let url = format!("{}/tasks/{id}/cancel", self.base_url);
        let builder = self.http_client.post(&url);
        let response = self
            .attach_auth(builder)
            .send()
            .await
            .map_err(|e| DispatchError::Transport(format!("POST {url} failed: {e}")))?;
        let status = response.status();
        // 404 means the regular task already terminated (or never
        // existed).  Treat as a successful no-op since the
        // `ConcurrencyPolicy::Replace` enforcer doesn't care about the
        // downstream task once the run row is marked Replaced.
        if status == reqwest::StatusCode::NOT_FOUND || status.is_success() {
            return Ok(());
        }
        let body = response.text().await.unwrap_or_default();
        Err(DispatchError::Rejected(format!(
            "POST {url} returned {status}: {body}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_outcome_default_is_empty() {
        let outcome = DispatchOutcome::default();
        assert!(outcome.target_session_id.is_none());
        assert!(outcome.target_task_id.is_none());
        assert!(outcome.metadata.is_none());
    }

    #[test]
    fn dispatch_error_messages_round_trip() {
        let e1 = DispatchError::Transport("boom".into());
        assert!(e1.to_string().contains("transport error"));
        assert!(e1.to_string().contains("boom"));
        let e2 = DispatchError::Rejected("bad shape".into());
        assert!(e2.to_string().contains("target rejected"));
        assert!(e2.to_string().contains("bad shape"));
    }

    #[test]
    fn rest_fire_dispatcher_can_be_constructed_without_token() {
        let _ = RestFireDispatcher::new("http://127.0.0.1:8080/api/v1", None);
    }
}
