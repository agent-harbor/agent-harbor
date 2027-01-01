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
//!
//! A `task` fire's run stays in flight while its task runs
//! ([`DispatchOutcome::in_flight`]): the Runner asks
//! [`AdmittingFireDispatcher::task_outcome`] for the task's outcome, read
//! from its sessions, and ends the run with it — so `Forbid`, `Replace` and
//! `timeout_secs` act on a task that is still running. A run that fails
//! publishes `ScheduledTaskFailed` through Notification Routing when its
//! schedule set `notify_on_failure` ([`AdmittingFireDispatcher::notify_failure`]).

use std::sync::Arc;

use ah_domain_types::scheduled_task::{ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec};
use ah_local_db::{TeamContext, TenantContext, TenantId};
use ah_rest_api_contract::{CreateTaskRequest, LaunchCaller, LaunchCallerKind};
use ah_scheduled_tasks_runtime::fire_dispatcher::{SystemTaskHandler, SystemTaskOutcome};
use ah_scheduled_tasks_runtime::{
    DispatchError, DispatchOutcome, FireDispatcher, TargetTaskOutcome, task_outcome_from_sessions,
};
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
            authority: crate::sudo_authority::LaunchAuthority::Unattended,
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
        .map_err(launch_dispatch_error)?;
        let metadata = serde_json::to_value(&response).ok();
        Ok(DispatchOutcome {
            target_session_id: None,
            target_task_id: Some(response.task_id),
            metadata,
            // The run takes the task's outcome (`task_outcome`).
            in_flight: true,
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
            // An inbound is done once it is accepted.
            SynthesizeInboundResponse::Accepted { session_id, .. } => Ok(DispatchOutcome {
                target_session_id: Some(session_id),
                target_task_id: None,
                metadata,
                in_flight: false,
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
                            in_flight: false,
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
                if crate::handlers::tasks::task_payload_uses_retired_extras_key(task_payload_json) {
                    return Err(DispatchError::Rejected(format!(
                        "scheduled task {}: {}",
                        task.id,
                        crate::handlers::tasks::RETIRED_EXTRAS_KEY_REFUSAL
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

    /// The fire-time check of a practice-owned task, against the server's
    /// configuration as it is now ([`crate::practice_resources::owner_is_effective`]).
    async fn owner_is_effective(&self, task: &ScheduledTask) -> Result<bool, DispatchError> {
        crate::practice_resources::owner_is_effective(&self.state, task)
            .await
            .map_err(|error| DispatchError::Transport(format!("{error:#}")))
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

    /// The outcome of the run's task, from the statuses of its sessions
    /// ([`task_outcome_from_sessions`]); for a task with no session (a
    /// workflow task) its own terminal status. A task that no longer exists
    /// fails the run.
    async fn task_outcome(
        &self,
        org_id: &str,
        task_id: &str,
    ) -> Result<Option<TargetTaskOutcome>, DispatchError> {
        let tenant = tenant_of(org_id, &format!("the run of task {task_id}"))?;
        let task = ah_local_db::TaskStore::for_database(self.state.db.as_ref(), &tenant)
            .get(&ah_local_db::TaskId(task_id.to_string()))
            .await
            .map_err(|error| DispatchError::Transport(format!("read task {task_id}: {error}")))?;
        let Some(task) = task else {
            return Ok(Some(TargetTaskOutcome::Failed {
                detail: format!("downstream task {task_id} no longer exists"),
            }));
        };
        let filters = ah_rest_api_contract::FilterQuery {
            task_id: Some(task_id.to_string()),
            ..Default::default()
        };
        let sessions = self
            .state
            .session_store
            .list_sessions_for_tenant(&filters, tenant.org_id().as_ref(), false)
            .await
            .map_err(|error| {
                DispatchError::Transport(format!("list the sessions of task {task_id}: {error}"))
            })?;
        if sessions.is_empty() {
            return Ok(match task.status.as_str() {
                "completed" => Some(TargetTaskOutcome::Succeeded),
                "cancelled" => Some(TargetTaskOutcome::Cancelled),
                "failed" => Some(TargetTaskOutcome::Failed {
                    detail: format!("downstream task {task_id} failed"),
                }),
                _ => None,
            });
        }
        let statuses: Vec<_> = sessions.iter().map(|session| session.status.clone()).collect();
        Ok(task_outcome_from_sessions(task_id, &statuses))
    }

    /// Publish `ScheduledTaskFailed` to the organization's owners through
    /// the server's notification router (the inbox sink and the routes the
    /// organization configured). Without a notification store (a server
    /// started without one) the failure is logged instead.
    async fn notify_failure(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
        failure_reason: Option<&str>,
        error: &str,
    ) {
        use ah_notification_routing::{
            BasicNotificationRouter, ContentFormat, NewNotification, NotificationKind,
            NotificationPayload, NotificationRecipient, NotificationRouter as _,
            NotificationSource, Trust, Urgency,
        };
        let (Some(store), Some(resolver)) = (
            self.state.notification_routes.clone(),
            self.state.notification_resolver.clone(),
        ) else {
            tracing::warn!(
                scheduled_task = %task.id,
                run = %run.id,
                ?failure_reason,
                "scheduled run failed; no notification store is wired to publish ScheduledTaskFailed"
            );
            return;
        };
        let router = BasicNotificationRouter::with_resolver_and_awaiters(
            store,
            self.state.notification_sinks.clone(),
            resolver,
            self.state.notification_awaiters.clone(),
            task.org_id.clone(),
        );
        let notification = NewNotification {
            recipient: NotificationRecipient::Role {
                org_id: task.org_id.clone(),
                role: "owner".to_string(),
            },
            kind: NotificationKind::ScheduledTaskFailed,
            urgency: Urgency::High,
            source: NotificationSource::Infrastructure {
                component: "scheduled-tasks".to_string(),
            },
            // External, not Substrate (Agent-Notification-Channel.md §
            // Security): the title quotes the schedule's free-form `name`,
            // set by any member or by the manager agent, and the body quotes
            // the dispatch error, which can carry a response body.
            trust: Trust::External,
            payload: NotificationPayload {
                title: format!("Scheduled task {:?} failed", task.name),
                body: Some(error.to_string()),
                body_format: ContentFormat::Text,
                attachments: Vec::new(),
                extras: serde_json::json!({
                    "scheduled_task_id": task.id,
                    "run_id": run.id,
                    "fire_at": run.fire_at,
                    "failure_reason": failure_reason,
                }),
            },
            expect_response: false,
            response_schema: None,
            expires_at: None,
            correlation_id: Some(format!("scheduled-task-run:{}", run.id)),
            // One notification per failed run, even if a retry publishes again.
            idempotency_key: Some(format!("scheduled-task-failed:{}", run.id)),
        };
        if let Err(error) = router.publish(notification).await {
            tracing::warn!(
                scheduled_task = %task.id,
                run = %run.id,
                %error,
                "could not publish ScheduledTaskFailed"
            );
        }
    }
}

/// The [`DispatchError`] a refused in-process launch records. A placement
/// refusal is typed, so the run records `failure_reason =
/// "NoMatchingExecutor"` (Executor-Enrollment § 6.8; Scheduled-Tasks.md §
/// Verification points → Failure surfaces, point 25); anything else rejects
/// the fire.
fn launch_dispatch_error(error: ServerError) -> DispatchError {
    match error {
        ServerError::NoMatchingExecutor { unmet } => DispatchError::NoMatchingExecutor {
            unmet: unmet.iter().map(|unmet| format!("{}: {}", unmet.name, unmet.reason)).collect(),
        },
        // A single-user server's form of the same refusal
        // (`hosted_placement::single_user_refusal`): the run could not be
        // placed. With no unmet feature (nothing connected), its detail
        // names what was missing.
        ServerError::ExecutorPlacementRefused { detail, unmet, .. } => {
            DispatchError::NoMatchingExecutor {
                unmet: if unmet.is_empty() {
                    vec![detail]
                } else {
                    unmet
                },
            }
        }
        other => DispatchError::Rejected(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a server for several people, without its administrator's setting,
    /// a scheduled fire of a `manager-harness` task, which the task handler
    /// starts itself, is rejected with the refusal, naming the setting. (A
    /// native scheduled task is a queued session the executor refuses when it
    /// would start it, as every queued session.)
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_scheduled_task_on_a_server_for_several_people_is_refused() {
        use ah_domain_types::scheduled_task::{
            ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec,
            ScheduleTrigger, ScheduledTaskStatus,
        };
        use chrono::Utc;
        let mut state =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies")
                .into_state();
        state.config.deployment_mode = DeploymentMode::MultiTenant;
        let payload = serde_json::json!({
            "prompt": "a scheduled orchestrated task",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "agents": [{
                "type": "claude",
                "version": "latest",
                "count": 1,
                "settings": { "model": "sonnet" },
            }],
            "output": { "format": "text", "flavor": "native" },
            "taskExecutor": { "engine": "manager-harness" },
        });
        let task = ScheduledTask {
            id: "stk-several-people".into(),
            org_id: ah_local_db::DEFAULT_TENANT_ID.into(),
            name: "several people".into(),
            description: None,
            status: ScheduledTaskStatus::Enabled,
            paused_until: None,
            schedule: ScheduleSpec {
                trigger: ScheduleTrigger::Cron {
                    expression: "@daily".into(),
                },
                timezone: "UTC".into(),
                jitter_secs: 0,
                natural_language_hint: None,
            },
            target: ScheduledTaskSpec::Task {
                task_payload_json: payload,
            },
            concurrency_policy: ConcurrencyPolicy::Forbid,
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
        };
        let run = ScheduledTaskRun {
            id: "run-several-people".into(),
            scheduled_task_id: "stk-several-people".into(),
            org_id: ah_local_db::DEFAULT_TENANT_ID.into(),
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
        };
        let refused = AdmittingFireDispatcher::new(state)
            .dispatch(&task, &run)
            .await
            .err()
            .map(|error| format!("{error:?}"))
            .unwrap_or_default();
        assert!(
            refused.contains(crate::hosted_placement::RUN_TASKS_OF_OTHER_PEOPLE_KEY),
            "a scheduled fire must be refused, naming the setting: {refused:?}"
        );
    }

    /// Both placement refusals record `NoMatchingExecutor` with what was
    /// unmet; other launch errors reject the fire. The single-user form is
    /// also driven end to end (`scheduler_defects_e2e.rs`,
    /// `scheduled_run_that_cannot_be_placed_is_classified_and_notified`); the
    /// fleet form needs a multi-executor server, so it is covered here.
    #[test]
    fn placement_refusals_are_classified_no_matching_executor() {
        let fleet = launch_dispatch_error(ServerError::NoMatchingExecutor {
            unmet: vec![ah_local_db::placement::UnmetFeatureReason {
                name: ah_domain_types::executor_features::FeatureName::new("gpu.cuda")
                    .expect("feature name"),
                reason: "no executor advertises this feature".into(),
            }],
        });
        assert_eq!(
            fleet.failure_reason(),
            Some("NoMatchingExecutor"),
            "{fleet:?}"
        );
        assert!(
            matches!(&fleet, DispatchError::NoMatchingExecutor { unmet }
                if unmet == &vec!["gpu.cuda: no executor advertises this feature".to_string()]),
            "{fleet:?}"
        );
        let single_user = launch_dispatch_error(ServerError::ExecutorPlacementRefused {
            detail: "nothing is connected".into(),
            connected_executors: Vec::new(),
            unmet: Vec::new(),
        });
        assert!(
            matches!(&single_user, DispatchError::NoMatchingExecutor { unmet }
                if unmet == &vec!["nothing is connected".to_string()]),
            "{single_user:?}"
        );
        let other = launch_dispatch_error(ServerError::TaskNotFound("task".into()));
        assert_eq!(other.failure_reason(), None, "{other:?}");
    }

    /// A schedule's stored task is judged when it fires, however old it is: one
    /// that hides or overlays a place its launch would not apply is rejected
    /// with the refusal that names the setting. Control: without the list the
    /// fire is not rejected for it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_fire_whose_launch_would_not_apply_a_path_list_is_rejected() {
        use ah_domain_types::scheduled_task::{
            ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec,
            ScheduleTrigger, ScheduledTaskStatus,
        };
        let state =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies")
                .into_state();
        let dispatcher = AdmittingFireDispatcher::new(state);
        let now = chrono::Utc::now();
        for key in ["blacklist-paths", "overlay-paths", ""] {
            let mut sandbox = serde_json::json!({ "mode": "dynamic" });
            if !key.is_empty() {
                sandbox[key] = serde_json::json!(["/srv/place"]);
            }
            let payload = serde_json::json!({
                "prompt": "a scheduled task",
                "repo": { "mode": "none" },
                "runtime": { "type": "local" },
                "agents": [{
                    "type": "claude",
                    "version": "latest",
                    "count": 1,
                    "settings": { "model": "sonnet" },
                }],
                "output": { "format": "text", "flavor": "native" },
                "sandbox": sandbox,
            });
            let task = ScheduledTask {
                id: uuid::Uuid::now_v7().to_string(),
                org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                name: format!("path-lists-{key}"),
                description: None,
                status: ScheduledTaskStatus::Enabled,
                paused_until: None,
                schedule: ScheduleSpec {
                    trigger: ScheduleTrigger::Cron {
                        expression: "0 * * * *".into(),
                    },
                    timezone: "UTC".into(),
                    jitter_secs: 0,
                    natural_language_hint: None,
                },
                target: ScheduledTaskSpec::Task {
                    task_payload_json: payload.clone(),
                },
                concurrency_policy: ConcurrencyPolicy::Forbid,
                misfire_policy: MisfirePolicy::RunOnce,
                history_retention: HistoryRetention::default(),
                next_fire_at: None,
                last_fire_at: None,
                last_run_state: None,
                consecutive_failure_count: 0,
                timeout_secs: None,
                notify_on_failure: false,
                created_at: now,
                updated_at: now,
                workspace_uid: None,
                repository_id: None,
                owner: None,
                retired_at: None,
            };
            let run = ScheduledTaskRun {
                id: uuid::Uuid::now_v7().to_string(),
                scheduled_task_id: task.id.clone(),
                org_id: task.org_id.clone(),
                fire_at: now,
                started_at: None,
                ended_at: None,
                state: RunState::Pending,
                target_session_id: None,
                target_task_id: None,
                error: None,
                skipped_reason: None,
                failure_reason: None,
                metadata_json: None,
                created_at: now,
            };
            let fired = dispatcher.launch(&task, &run, &payload).await;
            let rejected = matches!(&fired, Err(DispatchError::Rejected(why))
                if why.contains(&format!("sandbox.{key} names \"/srv/place\"")));
            assert_eq!(rejected, !key.is_empty(), "{key:?} fired: {fired:?}");
        }
    }

    /// A schedule's stored task is judged when it fires, however old it is: one
    /// that names a sandbox profile the server does not support is rejected with
    /// the refusal that names it. Control: under `local` the fire is not
    /// rejected for the profile.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_fire_under_an_unsupported_sandbox_profile_is_rejected() {
        use ah_domain_types::scheduled_task::{
            ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec,
            ScheduleTrigger, ScheduledTaskStatus,
        };
        let state =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies")
                .into_state();
        let dispatcher = AdmittingFireDispatcher::new(state);
        let now = chrono::Utc::now();
        for (name, supported) in [("default-tight", false), ("local", true)] {
            let payload = serde_json::json!({
                "prompt": "a scheduled task",
                "repo": { "mode": "none" },
                "runtime": { "type": "local" },
                "agents": [{
                    "type": "claude",
                    "version": "latest",
                    "count": 1,
                    "settings": { "model": "sonnet" },
                }],
                "output": { "format": "text", "flavor": "native" },
                "sandbox": { "profile": name },
            });
            let task = ScheduledTask {
                id: uuid::Uuid::now_v7().to_string(),
                org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                name: format!("profile-{name}"),
                description: None,
                status: ScheduledTaskStatus::Enabled,
                paused_until: None,
                schedule: ScheduleSpec {
                    trigger: ScheduleTrigger::Cron {
                        expression: "0 * * * *".into(),
                    },
                    timezone: "UTC".into(),
                    jitter_secs: 0,
                    natural_language_hint: None,
                },
                target: ScheduledTaskSpec::Task {
                    task_payload_json: payload.clone(),
                },
                concurrency_policy: ConcurrencyPolicy::Forbid,
                misfire_policy: MisfirePolicy::RunOnce,
                history_retention: HistoryRetention::default(),
                next_fire_at: None,
                last_fire_at: None,
                last_run_state: None,
                consecutive_failure_count: 0,
                timeout_secs: None,
                notify_on_failure: false,
                created_at: now,
                updated_at: now,
                workspace_uid: None,
                repository_id: None,
                owner: None,
                retired_at: None,
            };
            let run = ScheduledTaskRun {
                id: uuid::Uuid::now_v7().to_string(),
                scheduled_task_id: task.id.clone(),
                org_id: task.org_id.clone(),
                fire_at: now,
                started_at: None,
                ended_at: None,
                state: RunState::Pending,
                target_session_id: None,
                target_task_id: None,
                error: None,
                skipped_reason: None,
                failure_reason: None,
                metadata_json: None,
                created_at: now,
            };
            let fired = dispatcher.launch(&task, &run, &payload).await;
            let rejected = matches!(&fired, Err(DispatchError::Rejected(why))
                if why.contains(&format!("sandbox.profile {name:?} is not supported")));
            assert_eq!(rejected, !supported, "the profile {name} fired: {fired:?}");
        }
    }
}
