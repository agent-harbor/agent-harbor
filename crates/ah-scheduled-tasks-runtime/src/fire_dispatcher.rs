// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `FireDispatcher` trait + the HTTP [`RestFireDispatcher`]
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
//! The REST server runs its runner with its own in-process dispatcher
//! (`ah_rest_server::scheduled_launch::AdmittingFireDispatcher`): a
//! `task` target is created through admission, a
//! `delegated_agent_inbound` target goes through the inbound handler's
//! session path, and a cancel through the task-cancel handler's body,
//! all without a loopback URL, a port or a credential.
//!
//! [`RestFireDispatcher`] does the same over HTTP against a server's REST
//! surface, for a runner outside the server process:
//!
//! - [`ScheduledTaskSpec::Task`] posts to `POST /api/v1/tasks` with the
//!   stored `task_payload_json` body.
//! - [`ScheduledTaskSpec::DelegatedAgentInbound`] posts to
//!   `POST /api/v1/delegated-agents/{agent_id}/inbound` with a
//!   [`SynthesizeInboundRequest`]-shaped body carrying the configured
//!   `scope_key` + `inbound_payload_json`.  The handler runs the F.7
//!   engagement filter (and F.13 quota gate when wired), then either
//!   resolves an existing session or creates a fresh one.
//! - A cancel sends `DELETE /api/v1/tasks/{id}`.
//!
//! See the milestone status entry under §S.4 in
//! `milestones/Scheduled-Tasks.milestones.org` for the wiring
//! receipt.

use ah_domain_types::scheduled_task::{ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec};
use async_trait::async_trait;
use std::sync::Arc;

// ---------------------------------------------------------------------
// SystemTaskHandler — pluggable in-process handler for sentinel payloads
// ---------------------------------------------------------------------

/// Pluggable trait the [`RestFireDispatcher`] consults BEFORE posting
/// a `ScheduledTaskSpec::Task` fire to `/api/v1/tasks`.
///
/// This is how Phase F.13 wires the audit-log daily reaper without
/// adding a heavyweight `SystemMaintenance` variant to
/// [`ScheduledTaskSpec`].  The reaper is registered as a regular
/// `Task`-typed scheduled task whose `task_payload_json` carries a
/// sentinel `{"kind": "system.audit_log_reap", ...}`.  The REST
/// server installs a [`SystemTaskHandler`] that recognises the
/// sentinel and runs the reaper in-process; for every other payload
/// the handler returns [`SystemTaskOutcome::NotHandled`] and the
/// dispatcher falls back to the regular REST round-trip.
///
/// Multiple sentinel kinds can be multiplexed through a single
/// handler implementation (one match per kind).  System tasks have no
/// downstream `target_task_id`, so the
/// [`SystemTaskOutcome::Handled`] outcome only carries an optional
/// metadata bag for the run row.
#[async_trait]
pub trait SystemTaskHandler: Send + Sync + 'static {
    /// Inspect `task_payload_json` and decide whether this handler
    /// owns the payload.  Implementations MUST be cheap to call —
    /// the dispatcher invokes this on every `Task`-variant fire.
    async fn try_handle(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
        task_payload_json: &serde_json::Value,
    ) -> Result<SystemTaskOutcome, DispatchError>;
}

/// Result of a [`SystemTaskHandler::try_handle`] call.
#[derive(Debug, Clone, Default)]
pub enum SystemTaskOutcome {
    /// The payload was not a system-task sentinel; the dispatcher
    /// should fall back to the regular REST dispatch.
    #[default]
    NotHandled,
    /// The handler owned the payload and finished the dispatch
    /// in-process.  The optional metadata bag is round-tripped onto
    /// the run row.
    Handled {
        /// Optional metadata to persist on the run row.
        metadata: Option<serde_json::Value>,
    },
}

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

    /// Whether the run stays in flight after the dispatch: `true` when the
    /// fire started a downstream task (`target_task_id`) whose outcome is the
    /// run's outcome, which the Runner then follows through
    /// [`FireDispatcher::task_outcome`]. `false` (the default) ends the run
    /// `Succeeded` at dispatch, as for a delegated-agent inbound (done once it
    /// is accepted) or an in-process system task.
    ///
    /// A run that stays in flight is what `Forbid` skips against, what
    /// `Replace` cancels and what `timeout_secs` expires
    /// (`specs/Scheduled-Tasks.md` § "Run history";
    /// issue `2026-10-11-a-scheduled-run-leaves-the-in-flight-states-at-dispatch`).
    pub in_flight: bool,
}

/// How a run's downstream task ended, as [`FireDispatcher::task_outcome`]
/// reports it once the task is terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetTaskOutcome {
    /// Every session of the task completed.
    Succeeded,
    /// The task failed (a session failed, or the task is gone); the detail
    /// is recorded as the run's `error`.
    Failed {
        /// What failed, for the run's `error` column.
        detail: String,
    },
    /// The task was cancelled or stopped.
    Cancelled,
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
#[derive(Debug, Clone, thiserror::Error)]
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

    /// No executor satisfies the task's `requires` features
    /// (`specs/Executor-Enrollment.md` § 6.8; the tasks endpoint's `409
    /// {"error": "no_matching_executor", "unmet": [...]}`). The run records
    /// `failure_reason = "NoMatchingExecutor"`.
    #[error("no matching executor (unmet: {})", unmet.join("; "))]
    NoMatchingExecutor {
        /// Each unmet requirement, as `<feature>: <why>`.
        unmet: Vec<String>,
    },
}

impl DispatchError {
    /// The structured `failure_reason` a run that failed with this error
    /// records (`specs/Scheduled-Tasks.md` § "Run history"), if any.
    pub fn failure_reason(&self) -> Option<&'static str> {
        match self {
            DispatchError::NoMatchingExecutor { .. } => Some("NoMatchingExecutor"),
            DispatchError::Transport(_) | DispatchError::Rejected(_) => None,
        }
    }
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
    /// asks the dispatcher to cancel the downstream task. `org_id` is
    /// the organization of the scheduled task (and so of its task).
    ///
    /// Semantics:
    ///
    /// * The REST server's dispatcher
    ///   (`ah_rest_server::scheduled_launch::AdmittingFireDispatcher`)
    ///   cancels the task in process, through the task-cancel handler's
    ///   body (`DELETE /api/v1/tasks/{id}`); a task that no longer exists
    ///   is a successful no-op.
    /// * [`RestFireDispatcher`] sends `DELETE {base}/tasks/{id}`.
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
    async fn cancel(
        &self,
        _org_id: &str,
        _target_task_id: Option<&str>,
    ) -> Result<(), DispatchError> {
        Ok(())
    }

    /// The outcome of a run's downstream task `task_id` in `org_id`, once it
    /// is terminal; `None` while it still runs. The Runner polls this for
    /// every run a dispatch left in flight ([`DispatchOutcome::in_flight`])
    /// and ends the run with the task's outcome.
    ///
    /// The default reports `None` for ever, so a dispatcher that sets
    /// `in_flight` must implement it.
    async fn task_outcome(
        &self,
        _org_id: &str,
        _task_id: &str,
    ) -> Result<Option<TargetTaskOutcome>, DispatchError> {
        Ok(None)
    }

    /// The fire-time check of a practice-owned task
    /// (`specs/Scheduled-Tasks.md` § "Planned Changes: Extension-Owned
    /// Schedules", item 4): whether `task`'s owner — its Extension, in its
    /// instantiation scope — is still effective. The Runner asks before it
    /// dispatches any run of an owned task and skips the run
    /// (`skipped_reason = "OwnerNotEffective"`) when it is not, which closes
    /// the window between a configuration change and the next
    /// reconciliation. Never asked for a manual task.
    ///
    /// The default answers `true`: a dispatcher with no configuration to
    /// resolve (the stubs, the HTTP dispatcher) cannot check.
    async fn owner_is_effective(&self, _task: &ScheduledTask) -> Result<bool, DispatchError> {
        Ok(true)
    }

    /// Publish a `ScheduledTaskFailed` notification for `run` of `task`,
    /// which failed with `error` (and the structured `failure_reason`, if
    /// any), per Notification Routing (`specs/Scheduled-Tasks.md` §
    /// "Relationship to existing systems"). The Runner calls it once per
    /// failed run of a task with `notify_on_failure`. Failures to publish
    /// are the implementation's to log; the default does nothing (no
    /// router to publish through).
    async fn notify_failure(
        &self,
        _task: &ScheduledTask,
        _run: &ScheduledTaskRun,
        _failure_reason: Option<&str>,
        _error: &str,
    ) {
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

    /// Optional in-process handler consulted before the regular REST
    /// dispatch for [`ScheduledTaskSpec::Task`] variants.  When the
    /// handler returns [`SystemTaskOutcome::Handled`], the dispatcher
    /// short-circuits the round-trip.  Used by F.13's audit-log
    /// daily reaper (see
    /// `ah_delegated_agent_session::audit_log_reaper`).
    system_task_handler: Option<Arc<dyn SystemTaskHandler>>,
}

impl RestFireDispatcher {
    /// Construct a new [`RestFireDispatcher`] pointed at `base_url`.
    ///
    /// `base_url` should not end with a slash; the dispatcher appends
    /// the per-target path itself.  An optional `bearer_token` is
    /// attached as `Authorization: Bearer <token>` on every request.
    pub fn new(base_url: impl Into<String>, bearer_token: Option<String>) -> Self {
        let base_url = base_url.into();
        Self {
            // Trusts the CA the server's catalog entry names (`ca_cert_file`).
            http_client: ah_rest_client::trust::client_builder(&base_url)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            base_url: Arc::new(base_url),
            bearer_token: bearer_token.map(Arc::new),
            system_task_handler: None,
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
            system_task_handler: None,
        }
    }

    /// Attach a [`SystemTaskHandler`] that gets first crack at every
    /// `ScheduledTaskSpec::Task` fire.  When the handler returns
    /// [`SystemTaskOutcome::Handled`] the dispatcher short-circuits
    /// the REST round-trip.  Used by the REST server boot path to
    /// install the F.13 audit-log reaper handler.
    #[must_use]
    pub fn with_system_task_handler(mut self, handler: Arc<dyn SystemTaskHandler>) -> Self {
        self.system_task_handler = Some(handler);
        self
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
            // The no-executor refusal is structured (`error.rs`'s
            // `NoMatchingExecutorBody`): keep it typed so the run records
            // its `failure_reason`.
            if status == reqwest::StatusCode::CONFLICT {
                if let Some(unmet) = no_matching_executor_refusal(&body) {
                    return Err(DispatchError::NoMatchingExecutor { unmet });
                }
            }
            return Err(DispatchError::Rejected(format!(
                "POST {url} returned {status}: {body}"
            )));
        }
        let body_json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| DispatchError::Rejected(format!("invalid JSON response: {e}")))?;
        // The endpoint answers `CreateTaskResponse` (`task_id`,
        // `session_ids`, ...); decode it rather than probing keys, so the
        // created task's ID is recorded on the run (issue
        // `2026-10-11-a-scheduled-runs-downstream-task-id-is-never-recorded`).
        let created: ah_rest_api_contract::CreateTaskResponse =
            serde_json::from_value(body_json.clone()).map_err(|e| {
                DispatchError::Rejected(format!("POST {url} answered no task: {e}: {body_json}"))
            })?;
        Ok(DispatchOutcome {
            target_session_id: created.session_ids.first().cloned(),
            target_task_id: Some(created.task_id),
            metadata: Some(body_json),
            in_flight: true,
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
                    in_flight: false,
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
        run: &ScheduledTaskRun,
    ) -> Result<DispatchOutcome, DispatchError> {
        match &task.target {
            ScheduledTaskSpec::Task { task_payload_json } => {
                // F.13 / Phase S system-task short-circuit: when a
                // SystemTaskHandler is installed and recognises the
                // payload as a sentinel (e.g.
                // `{"kind": "system.audit_log_reap"}`), the handler
                // runs in-process and the dispatcher skips the
                // /api/v1/tasks round-trip.
                if let Some(handler) = self.system_task_handler.as_ref() {
                    match handler.try_handle(task, run, task_payload_json).await? {
                        SystemTaskOutcome::Handled { metadata } => {
                            return Ok(DispatchOutcome {
                                target_session_id: None,
                                target_task_id: None,
                                metadata,
                                in_flight: false,
                            });
                        }
                        SystemTaskOutcome::NotHandled => {}
                    }
                }
                self.dispatch_task(task_payload_json).await
            }
            ScheduledTaskSpec::DelegatedAgentInbound {
                agent_id,
                scope_key,
                inbound_payload_json,
            } => self.dispatch_delegated_inbound(agent_id, scope_key, inbound_payload_json).await,
        }
    }

    async fn cancel(
        &self,
        _org_id: &str,
        target_task_id: Option<&str>,
    ) -> Result<(), DispatchError> {
        let Some(id) = target_task_id else {
            // The previous fire was claimed but never reached dispatch
            // (state = Pending).  No downstream task exists yet; the
            // Runner's flip-to-Replaced is sufficient on its own.
            return Ok(());
        };
        // The server cancels a task with `DELETE /api/v1/tasks/{id}` (the
        // `cancel_task` handler); there is no `/tasks/{id}/cancel` route.
        let url = format!("{}/tasks/{id}", self.base_url);
        let builder = self.http_client.delete(&url);
        let response = self
            .attach_auth(builder)
            .send()
            .await
            .map_err(|e| DispatchError::Transport(format!("DELETE {url} failed: {e}")))?;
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
            "DELETE {url} returned {status}: {body}"
        )))
    }

    /// The task's outcome from its sessions (`GET {base}/sessions?task_id=`):
    /// see [`task_outcome_from_sessions`].
    async fn task_outcome(
        &self,
        _org_id: &str,
        task_id: &str,
    ) -> Result<Option<TargetTaskOutcome>, DispatchError> {
        let url = format!("{}/sessions", self.base_url);
        let builder = self.http_client.get(&url).query(&[("task_id", task_id)]);
        let response = self
            .attach_auth(builder)
            .send()
            .await
            .map_err(|e| DispatchError::Transport(format!("GET {url} failed: {e}")))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(DispatchError::Rejected(format!(
                "GET {url}?task_id={task_id} returned {status}: {body}"
            )));
        }
        #[derive(serde::Deserialize)]
        struct Sessions {
            #[serde(default)]
            items: Vec<SessionStatusOnly>,
        }
        #[derive(serde::Deserialize)]
        struct SessionStatusOnly {
            status: ah_rest_api_contract::SessionStatus,
        }
        let sessions: Sessions = response
            .json()
            .await
            .map_err(|e| DispatchError::Rejected(format!("invalid JSON response: {e}")))?;
        let statuses: Vec<_> = sessions.items.into_iter().map(|s| s.status).collect();
        Ok(task_outcome_from_sessions(task_id, &statuses))
    }
}

/// The unmet requirements of a `409` placement refusal from the tasks
/// endpoint, as `<feature>: <why>`; `None` for any other `409`. Two bodies
/// carry it (the server's `error.rs`): `{"error": "no_matching_executor",
/// "unmet": [{"name", "reason"}]}`, and a single-user server's problem
/// document whose `type` ends in `/no-matching-executor`, with `unmet` as
/// strings under `errors` (and `detail` naming what was missing when nothing
/// is connected).
fn no_matching_executor_refusal(body: &str) -> Option<Vec<String>> {
    let body: serde_json::Value = serde_json::from_str(body).ok()?;
    if body.get("error").and_then(|e| e.as_str()) == Some("no_matching_executor") {
        let unmet = body.get("unmet").and_then(|u| u.as_array()).cloned().unwrap_or_default();
        return Some(
            unmet
                .iter()
                .map(|unmet| {
                    format!(
                        "{}: {}",
                        unmet.get("name").and_then(|n| n.as_str()).unwrap_or("?"),
                        unmet.get("reason").and_then(|r| r.as_str()).unwrap_or("")
                    )
                })
                .collect(),
        );
    }
    let problem_type = body.get("type").and_then(|t| t.as_str())?;
    if !problem_type.ends_with("/no-matching-executor") {
        return None;
    }
    let unmet: Vec<String> = body
        .pointer("/errors/unmet")
        .and_then(|u| u.as_array())
        .map(|u| u.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    if unmet.is_empty() {
        let detail = body.get("detail").and_then(|d| d.as_str()).unwrap_or("no executor");
        return Some(vec![detail.to_string()]);
    }
    Some(unmet)
}

/// A task's outcome from the statuses of its sessions, once every one of
/// them is terminal (`None` before that, and for a task with no session
/// yet): `Failed` if any session failed or was interrupted, else
/// `Cancelled` if any was cancelled or stopped, else `Succeeded`.
///
/// An `interrupted` session is one whose execution was lost and that
/// nobody stopped: its agent crashed, or a reboot or logout killed it
/// (`specs/Session-Activity-States.md` § How an execution ends). It is
/// resumable, but for the schedule's owner the run did not do its work, so
/// it fails the run and `notify_on_failure` alerts for it. Only a stop or
/// cancel someone chose (`stopped`, `cancelled`) ends the run as the silent
/// `Cancelled` (`specs/Scheduled-Tasks.md` § Run history,
/// operator decision of 2026-11-13).
pub fn task_outcome_from_sessions(
    task_id: &str,
    statuses: &[ah_rest_api_contract::SessionStatus],
) -> Option<TargetTaskOutcome> {
    use ah_rest_api_contract::SessionStatus;
    if statuses.is_empty() || !statuses.iter().all(SessionStatus::is_terminal) {
        return None;
    }
    let count = |status: SessionStatus| statuses.iter().filter(|s| **s == status).count();
    let failed = count(SessionStatus::Failed);
    let interrupted = count(SessionStatus::Interrupted);
    if failed + interrupted > 0 {
        let total = statuses.len();
        let ends: Vec<String> = [(failed, "failed"), (interrupted, "interrupted")]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, end)| format!("{n} of {total} session(s) {end}"))
            .collect();
        return Some(TargetTaskOutcome::Failed {
            detail: format!("downstream task {task_id}: {}", ends.join(", ")),
        });
    }
    if statuses
        .iter()
        .any(|s| matches!(s, SessionStatus::Cancelled | SessionStatus::Stopped))
    {
        return Some(TargetTaskOutcome::Cancelled);
    }
    Some(TargetTaskOutcome::Succeeded)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A crashed scheduled run still alerts (`specs/Scheduled-Tasks.md` §
    /// "Run history", operator decision of 2026-11-13): a
    /// session that ended `interrupted` (its agent crashed, or a reboot
    /// killed it) fails the run, so `notify_on_failure` fires for it; only
    /// the operator's own `cancelled` / `stopped` is the silent `Cancelled`.
    #[test]
    fn test_ni_m7_a_crashed_scheduled_session_fails_its_run() {
        use ah_rest_api_contract::SessionStatus;
        let outcome = task_outcome_from_sessions("t1", &[SessionStatus::Interrupted]);
        assert!(
            matches!(&outcome, Some(TargetTaskOutcome::Failed { detail })
                if detail.contains("t1") && detail.contains("interrupted")),
            "an interrupted session is a failed run: {outcome:?}"
        );
        // One crash among the operator's stops still fails the run.
        let outcome = task_outcome_from_sessions(
            "t1",
            &[
                SessionStatus::Stopped,
                SessionStatus::Interrupted,
                SessionStatus::Completed,
            ],
        );
        assert!(
            matches!(&outcome, Some(TargetTaskOutcome::Failed { .. })),
            "{outcome:?}"
        );
        // The operator's own stop or cancel stays silent.
        for quiet in [SessionStatus::Stopped, SessionStatus::Cancelled] {
            assert_eq!(
                task_outcome_from_sessions("t1", &[quiet.clone(), SessionStatus::Completed]),
                Some(TargetTaskOutcome::Cancelled),
                "{quiet:?}"
            );
        }
        assert_eq!(
            task_outcome_from_sessions("t1", &[SessionStatus::Completed]),
            Some(TargetTaskOutcome::Succeeded)
        );
        let failed =
            task_outcome_from_sessions("t1", &[SessionStatus::Failed, SessionStatus::Interrupted]);
        assert!(
            matches!(&failed, Some(TargetTaskOutcome::Failed { detail })
                if detail.ends_with(": 1 of 2 session(s) failed, 1 of 2 session(s) interrupted")),
            "the detail counts each kind of end: {failed:?}"
        );
    }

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

    // ---------------------------------------------------------------------
    // SystemTaskHandler integration tests
    // ---------------------------------------------------------------------

    use ah_domain_types::scheduled_task::{
        ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec,
        ScheduleTrigger, ScheduledTaskStatus,
    };
    use chrono::Utc;
    use std::sync::Mutex;

    /// Test stub that returns `Handled` for any payload whose
    /// `kind` field equals the configured sentinel.  Records every
    /// `try_handle` call into a public `Vec` so the test can assert
    /// the dispatcher delegated to it.
    struct StubSystemTaskHandler {
        sentinel: &'static str,
        calls: Mutex<Vec<serde_json::Value>>,
    }

    #[async_trait]
    impl SystemTaskHandler for StubSystemTaskHandler {
        async fn try_handle(
            &self,
            _task: &ScheduledTask,
            _run: &ScheduledTaskRun,
            payload: &serde_json::Value,
        ) -> Result<SystemTaskOutcome, DispatchError> {
            self.calls.lock().unwrap().push(payload.clone());
            let kind = payload.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            if kind == self.sentinel {
                Ok(SystemTaskOutcome::Handled {
                    metadata: Some(serde_json::json!({"reaped": true})),
                })
            } else {
                Ok(SystemTaskOutcome::NotHandled)
            }
        }
    }

    fn make_task(payload: serde_json::Value) -> ScheduledTask {
        ScheduledTask {
            id: "stk-test".into(),
            org_id: "t-test".into(),
            name: "test".into(),
            description: None,
            status: ScheduledTaskStatus::Enabled,
            paused_until: None,
            schedule: ScheduleSpec {
                trigger: ScheduleTrigger::Interval {
                    every_secs: 60,
                    anchor_at: None,
                },
                timezone: "UTC".into(),
                jitter_secs: 0,
                natural_language_hint: None,
            },
            target: ScheduledTaskSpec::Task {
                task_payload_json: payload,
            },
            concurrency_policy: ConcurrencyPolicy::Allow,
            misfire_policy: MisfirePolicy::RunOnce,
            history_retention: HistoryRetention::default(),
            next_fire_at: None,
            last_fire_at: None,
            last_run_state: None,
            consecutive_failure_count: 0,
            timeout_secs: None,
            notify_on_failure: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            workspace_uid: None,
            repository_id: None,
            owner: None,
            retired_at: None,
        }
    }

    fn make_run() -> ScheduledTaskRun {
        ScheduledTaskRun {
            id: "run-test".into(),
            scheduled_task_id: "stk-test".into(),
            org_id: "t-test".into(),
            fire_at: Utc::now(),
            started_at: None,
            ended_at: None,
            state: RunState::Pending,
            target_session_id: None,
            target_task_id: None,
            error: None,
            skipped_reason: None,
            failure_reason: None,
            metadata_json: None,
            created_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn audit_log_reaper_sentinel_dispatches_to_in_process_reaper_not_rest() {
        // RestFireDispatcher points at a base URL that is intentionally
        // unreachable.  When the handler claims the payload, the
        // dispatcher MUST NOT touch the network.
        let handler = Arc::new(StubSystemTaskHandler {
            sentinel: "system.audit_log_reap",
            calls: Mutex::new(Vec::new()),
        });
        let dispatcher = RestFireDispatcher::new("http://127.0.0.1:1/api/v1", None)
            .with_system_task_handler(handler.clone() as Arc<dyn SystemTaskHandler>);
        let task = make_task(serde_json::json!({
            "kind": "system.audit_log_reap",
            "retention_days": 90,
        }));
        let run = make_run();
        let outcome = dispatcher.dispatch(&task, &run).await.expect("handler short-circuit");
        assert_eq!(handler.calls.lock().unwrap().len(), 1);
        assert_eq!(outcome.metadata.unwrap()["reaped"], true);
        assert!(outcome.target_task_id.is_none());
    }

    #[tokio::test]
    async fn non_sentinel_task_payload_falls_through_to_rest() {
        // When the handler returns NotHandled, the dispatcher tries
        // the REST round-trip.  Point at an unreachable URL so the
        // fallback path is observable as a Transport error.
        let handler = Arc::new(StubSystemTaskHandler {
            sentinel: "system.audit_log_reap",
            calls: Mutex::new(Vec::new()),
        });
        let dispatcher = RestFireDispatcher::new("http://127.0.0.1:1/api/v1", None)
            .with_system_task_handler(handler.clone() as Arc<dyn SystemTaskHandler>);
        let task = make_task(serde_json::json!({"kind": "user.task"}));
        let run = make_run();
        let result = dispatcher.dispatch(&task, &run).await;
        // Either way, the handler must have been consulted.
        assert_eq!(handler.calls.lock().unwrap().len(), 1);
        // And the dispatcher must have fallen through to the REST
        // path (which fails because the URL is unreachable).
        assert!(matches!(result, Err(DispatchError::Transport(_))));
    }

    /// The dispatcher reaches a server behind an internal CA through that
    /// server's catalog `ca_cert_file` (M2 item 0). Real TLS, no mock: the
    /// helper asserts the handshake is refused until the CA is registered. The
    /// canned answer is not a task response, so the dispatch itself errors;
    /// only the trust decision is under test.
    #[tokio::test]
    async fn rest_dispatch_trusts_the_catalog_ca() {
        ah_rest_client::trust::test_tls::assert_trusts_catalog_ca("{}", |url| async move {
            let dispatcher = RestFireDispatcher::new(format!("{url}/api/v1"), None);
            let _ = dispatcher
                .dispatch(
                    &make_task(serde_json::json!({"kind": "user.task"})),
                    &make_run(),
                )
                .await;
        })
        .await;
    }
}
