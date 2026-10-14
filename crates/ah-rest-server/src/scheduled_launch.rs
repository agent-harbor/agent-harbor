// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Schedule occurrences launch through the one admission path
//! (`specs/Execution-Profiles.md` § "Caller adapters", campaign milestone
//! WA5).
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
//! Everything else — the audit-log reaper's system sentinel, the
//! delegated-agent inbound target, cancellation — is the wrapped
//! dispatcher's, unchanged.

use ah_domain_types::scheduled_task::{ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec};
use ah_local_db::{TeamContext, TenantContext, TenantId};
use ah_rest_api_contract::{CreateTaskRequest, LaunchCaller, LaunchCallerKind};
use ah_scheduled_tasks_runtime::{DispatchError, DispatchOutcome, FireDispatcher};
use async_trait::async_trait;

use crate::admission::TaskLaunchOrigin;
use crate::config::DeploymentMode;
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

/// A [`FireDispatcher`] that creates `Task` targets through admission in
/// process and hands every other fire to `inner`.
pub struct AdmittingFireDispatcher<D> {
    state: AppState,
    inner: D,
}

impl<D> AdmittingFireDispatcher<D> {
    /// Wrap `inner`.
    pub fn new(state: AppState, inner: D) -> Self {
        Self { state, inner }
    }

    async fn launch(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
        payload: &serde_json::Value,
    ) -> Result<DispatchOutcome, DispatchError> {
        let org = TenantId::new(&task.org_id).map_err(|error| {
            DispatchError::Rejected(format!(
                "scheduled task {} has an invalid org: {error}",
                task.id
            ))
        })?;
        let tenant = TenantContext::new(org);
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
}

#[async_trait]
impl<D: FireDispatcher> FireDispatcher for AdmittingFireDispatcher<D> {
    async fn dispatch(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
    ) -> Result<DispatchOutcome, DispatchError> {
        if let ScheduledTaskSpec::Task { task_payload_json } = &task.target {
            // Only a task request is a launch; a system sentinel (the
            // audit-log reaper's) is not one and stays with `inner`.
            if serde_json::from_value::<CreateTaskRequest>(task_payload_json.clone()).is_ok() {
                return self.launch(task, run, task_payload_json).await;
            }
        }
        self.inner.dispatch(task, run).await
    }

    async fn cancel(&self, target_task_id: Option<&str>) -> Result<(), DispatchError> {
        self.inner.cancel(target_task_id).await
    }
}
