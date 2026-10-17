// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's scheduled-task fire dispatcher: every target in process
//! (`specs/Scheduled-Tasks.md` § "Relationship to existing systems",
//! § "Concurrency policy"; `specs/Execution-Profiles.md` § "Caller
//! adapters", campaign milestone WA5).
//!
//! A scheduled task's `Task` target stores a `CreateTaskRequest`. Its fire
//! used to be posted to `POST /api/v1/tasks` over HTTP, which admitted it as a
//! manual launch: the occurrence's identity and the schedule's `timeout_secs`
//! were lost on the way. [`AdmittingFireDispatcher`] creates the task in
//! process instead, through the same `create_task` body as the REST route
//! ([`crate::handlers::tasks::create_task_from_body`]), with the occurrence
//! as the caller (`schedule`, reference `<scheduled task>/<run>`), the run as
//! the idempotency key — so a fire retried after a crash recovers the
//! contract it was admitted with instead of launching twice — and
//! `timeout_secs` as the contract's `max-runtime`.
//!
//! The other two things a fire can need from the server are in process too,
//! so no loopback URL, port or credential is involved (the runner is spawned
//! before the server binds, so it could not know the port, and its HTTP
//! requests carried no credential):
//!
//! - a `delegated_agent_inbound` target runs the inbound route's body
//!   ([`crate::handlers::delegated_agent_inbound::synthesize_inbound_for`]):
//!   the agent's engagement gateway, then its session;
//! - a cancel (a `Replace` overlap, a `timeout_secs` expiry) runs the
//!   task-cancel route's body
//!   ([`crate::handlers::tasks::cancel_task_in_process`]).
//!
//! The audit-log reaper's system sentinel stays with the in-process
//! [`SystemTaskHandler`] it always had.

use std::sync::Arc;

use ah_domain_types::scheduled_task::{ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec};
use ah_local_db::{TeamContext, TenantContext, TenantId};
use ah_rest_api_contract::{CreateTaskRequest, LaunchCaller, LaunchCallerKind};
use ah_scheduled_tasks_runtime::fire_dispatcher::{SystemTaskHandler, SystemTaskOutcome};
use ah_scheduled_tasks_runtime::{DispatchError, DispatchOutcome, FireDispatcher};
use async_trait::async_trait;

use crate::admission::TaskLaunchOrigin;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::handlers::delegated_agent_inbound::{
    SynthesizeInboundError, SynthesizeInboundRequest, SynthesizeInboundResponse,
    synthesize_inbound_for,
};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// The idempotency key of a schedule occurrence: its run.
pub fn occurrence_key(run: &ScheduledTaskRun) -> String {
    format!("scheduled-task-run:{}", run.id)
}

/// The caller reference of a schedule occurrence: the schedule and its run.
pub fn occurrence_reference(task: &ScheduledTask, run: &ScheduledTaskRun) -> String {
    format!("{}/{}", task.id, run.id)
}

/// The organization `org_id` names, as a tenant context.
fn tenant_of(org_id: &str, what: &str) -> Result<TenantContext, DispatchError> {
    TenantId::new(org_id)
        .map(TenantContext::new)
        .map_err(|error| DispatchError::Rejected(format!("{what} has an invalid org: {error}")))
}

/// The server's [`FireDispatcher`]: `Task` targets through admission, the
/// delegated-agent inbound target through the inbound route's body, cancels
/// through the task-cancel route's body, and system sentinels through the
/// installed [`SystemTaskHandler`]. Nothing goes over HTTP.
pub struct AdmittingFireDispatcher {
    state: AppState,
    system_task_handler: Option<Arc<dyn SystemTaskHandler>>,
}

impl AdmittingFireDispatcher {
    /// A dispatcher over `state`.
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            system_task_handler: None,
        }
    }

    /// Give `handler` the first look at every `Task` target, as the
    /// audit-log reaper's sentinel needs.
    #[must_use]
    pub fn with_system_task_handler(mut self, handler: Arc<dyn SystemTaskHandler>) -> Self {
        self.system_task_handler = Some(handler);
        self
    }

    async fn launch(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
        payload: &serde_json::Value,
    ) -> Result<DispatchOutcome, DispatchError> {
        let tenant = tenant_of(&task.org_id, &format!("scheduled task {}", task.id))?;
        // A schedule runs at the organization level and has no user of its
        // own; on a single-user deployment it acts as the local owner, as its
        // HTTP fire did.
        let principal = AuthenticatedTenantPrincipal {
            user_id: None,
            role: (self.state.config.deployment_mode != DeploymentMode::MultiTenant)
                .then(|| "owner".to_string()),
        };
        let team = TeamContext::new(tenant.clone(), None);
        let body = serde_json::to_vec(payload)
            .map_err(|error| DispatchError::Rejected(format!("encode the payload: {error}")))?;
        let origin = TaskLaunchOrigin {
            caller: LaunchCaller {
                kind: LaunchCallerKind::Schedule,
                reference: Some(occurrence_reference(task, run)),
            },
            idempotency_key: Some(occurrence_key(run)),
            schedule_timeout_secs: task.timeout_secs,
            binding: Some(crate::binding_ledger::schedule_binding(&task.id)),
        };
        let (_, response) = crate::handlers::tasks::create_task_from_body(
            self.state.clone(),
            tenant,
            team,
            principal,
            &body,
            origin,
        )
        .await
        .map_err(|error| DispatchError::Rejected(error.to_string()))?;
        let metadata = serde_json::to_value(&response).ok();
        Ok(DispatchOutcome {
            target_session_id: None,
            target_task_id: Some(response.task_id),
            metadata,
        })
    }

    /// A `delegated_agent_inbound` fire: the inbound route's body, in
    /// process. An engagement rejection fails the run with its reason, as
    /// the HTTP dispatcher reported it.
    async fn inbound(
        &self,
        task: &ScheduledTask,
        agent_id: &str,
        scope_key: &str,
        inbound_payload_json: &serde_json::Value,
    ) -> Result<DispatchOutcome, DispatchError> {
        let tenant = tenant_of(&task.org_id, &format!("scheduled task {}", task.id))?;
        let request = SynthesizeInboundRequest {
            scope_key: scope_key.to_string(),
            inbound_payload: inbound_payload_json.clone(),
            origin: "scheduled_task".to_string(),
        };
        let synthesized = synthesize_inbound_for(&self.state, &tenant, agent_id, &request)
            .await
            .map_err(|error| match error {
                // The store failing is the transport of an in-process
                // call; everything else is the target refusing the fire.
                SynthesizeInboundError::Store(_) => DispatchError::Transport(error.to_string()),
                other => {
                    DispatchError::Rejected(format!("delegated agent {agent_id} inbound: {other}"))
                }
            })?;
        let metadata = serde_json::to_value(&synthesized.response).ok();
        match synthesized.response {
            SynthesizeInboundResponse::Accepted { session_id, .. } => Ok(DispatchOutcome {
                target_session_id: Some(session_id),
                target_task_id: None,
                metadata,
            }),
            SynthesizeInboundResponse::Rejected { reason, .. } => Err(DispatchError::Rejected(
                format!("engagement gateway rejected inbound: {reason}"),
            )),
        }
    }
}

#[async_trait]
impl FireDispatcher for AdmittingFireDispatcher {
    async fn dispatch(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
    ) -> Result<DispatchOutcome, DispatchError> {
        match &task.target {
            ScheduledTaskSpec::Task { task_payload_json } => {
                if let Some(handler) = self.system_task_handler.as_ref() {
                    if let SystemTaskOutcome::Handled { metadata } =
                        handler.try_handle(task, run, task_payload_json).await?
                    {
                        return Ok(DispatchOutcome {
                            target_session_id: None,
                            target_task_id: None,
                            metadata,
                        });
                    }
                }
                // A payload that is not a task request is refused with the
                // reason, exactly as `POST /api/v1/tasks` refuses it.
                if let Err(error) =
                    serde_json::from_value::<CreateTaskRequest>(task_payload_json.clone())
                {
                    return Err(DispatchError::Rejected(format!(
                        "scheduled task {} carries a payload that is not a task request: {error}",
                        task.id
                    )));
                }
                self.launch(task, run, task_payload_json).await
            }
            ScheduledTaskSpec::DelegatedAgentInbound {
                agent_id,
                scope_key,
                inbound_payload_json,
            } => self.inbound(task, agent_id, scope_key, inbound_payload_json).await,
        }
    }

    async fn cancel(
        &self,
        org_id: &str,
        target_task_id: Option<&str>,
    ) -> Result<(), DispatchError> {
        let Some(task_id) = target_task_id else {
            // Claimed but never dispatched: there is no task to cancel.
            return Ok(());
        };
        let tenant = tenant_of(org_id, &format!("the run of task {task_id}"))?;
        match crate::handlers::tasks::cancel_task_in_process(
            self.state.clone(),
            tenant,
            task_id.to_string(),
        )
        .await
        {
            Ok(response) => {
                tracing::info!(
                    task_id,
                    status = ?response.status,
                    affected = response.affected_sessions.len(),
                    "scheduled run's downstream task cancelled"
                );
                if response.failed_sessions.is_empty() {
                    Ok(())
                } else {
                    Err(DispatchError::Rejected(format!(
                        "cancelling task {task_id} failed for {} session(s)",
                        response.failed_sessions.len()
                    )))
                }
            }
            // The task is gone (or was never created): nothing to cancel.
            Err(ServerError::TaskNotFound(_)) => Ok(()),
            Err(error) => Err(DispatchError::Rejected(format!(
                "cancelling task {task_id}: {error}"
            ))),
        }
    }
}
