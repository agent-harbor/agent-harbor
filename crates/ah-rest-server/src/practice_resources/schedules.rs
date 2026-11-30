// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `schedule` part kind's applier: materializes a desired
//! `[[schedules]]` part as an owned scheduled task, records a part's
//! reconciliation failure on it, and retires it
//! (`specs/Scheduled-Tasks.md` § "Planned Changes: Extension-Owned
//! Schedules").
//!
//! - **Upsert by owner key.** An owned task's name is derived from its owner
//!   key ([`PracticeOwnerKey::reserved_name`]), so it is created with
//!   `INSERT … ON CONFLICT DO NOTHING` and otherwise updated in place: an
//!   option change rewrites the same row, and two servers materializing the
//!   same key end with one row.
//! - **Revival.** A retired row whose owner is effective again is updated in
//!   place with `retired_at` cleared: same id, same run history.
//! - **Target.** A task template becomes the scheduler's `task` target with
//!   the scope's workspace (`workspace.id`) and, for a repository scope, the
//!   repository's checkout as the task's `workspace_path` (which is how task
//!   creation records the catalog repository on the task's sessions). It must
//!   be a valid task request; one that is not fails the part.
//! - **Retirement.** `retired_at` is set and `next_fire_at` cleared; per the
//!   part's `on_retire`, an in-flight run is left to finish or cancelled with
//!   its task.

use ah_domain_types::practice_owner::{PracticeOwnerKey, SCHEDULE_PART_KIND};
use ah_domain_types::scheduled_task::{
    HistoryRetention, MisfirePolicy, OnRetire, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskOwner, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_extensions::owned_parts::{
    DesiredResource, MaterializedRecurrence, MaterializedSchedule, MaterializedTarget, PartError,
    PartKind, SchedulePartKind,
};
use ah_local_db::{ScheduledTasksStore, TenantContext, TenantId};
use ah_rest_api_contract::CreateTaskRequest;
use anyhow::{Context as _, Result, anyhow};
use async_trait::async_trait;
use serde_json::{Value as Json, json};

use super::{ApplyContext, OwnedResource, PartApplier};
use crate::state::AppState;

/// The [`PartApplier`] of `[[schedules]]`.
#[derive(Debug, Default)]
pub struct ScheduleApplier;

fn tenant(org_id: &str) -> Result<TenantContext> {
    Ok(TenantContext::new(TenantId::new(org_id).map_err(
        |error| anyhow!("organization {org_id:?}: {error}"),
    )?))
}

/// The scheduler's target for a materialized schedule in its scope.
fn target_for(
    schedule: &MaterializedSchedule,
    key: &PracticeOwnerKey,
    ctx: &ApplyContext,
) -> Result<ScheduledTaskSpec, String> {
    let MaterializedTarget::Task { template } = &schedule.target;
    let mut payload = template.clone();
    let object = payload
        .as_object_mut()
        .ok_or_else(|| "the task template is not a table".to_string())?;
    // The scope's workspace: the task runs for it, and its sessions resolve
    // its DB workspace layer.
    let workspace = object.entry("workspace").or_insert_with(|| json!({}));
    let Some(workspace) = workspace.as_object_mut() else {
        return Err("the task template's `workspace` is not a table".to_string());
    };
    workspace.insert(
        "id".to_string(),
        Json::String(key.scope.workspace_id().to_string()),
    );
    // A repository scope runs in the repository's checkout; task creation
    // records the catalog repository whose root that is on the sessions.
    if let Some(repository_id) = key.scope.repository_id() {
        let root = ctx.repository_root(repository_id).ok_or_else(|| {
            format!("repository {repository_id} has no checkout this server can read")
        })?;
        object.insert("workspace_path".to_string(), Json::String(root.to_string()));
    }
    serde_json::from_value::<CreateTaskRequest>(payload.clone())
        .map_err(|error| format!("the task template is not a valid task request: {error}"))?;
    if crate::handlers::tasks::task_payload_uses_retired_extras_key(&payload) {
        return Err(format!(
            "the task template: {}",
            crate::handlers::tasks::RETIRED_EXTRAS_KEY_REFUSAL
        ));
    }
    Ok(ScheduledTaskSpec::Task {
        task_payload_json: payload,
    })
}

fn schedule_spec(recurrence: &MaterializedRecurrence) -> ScheduleSpec {
    let trigger = match recurrence {
        MaterializedRecurrence::Interval { every_secs } => ScheduleTrigger::Interval {
            every_secs: *every_secs,
            anchor_at: None,
        },
        MaterializedRecurrence::Cron { expression } => ScheduleTrigger::Cron {
            expression: expression.clone(),
        },
    };
    ScheduleSpec {
        trigger,
        timezone: "UTC".to_string(),
        jitter_secs: 0,
        natural_language_hint: None,
    }
}

#[async_trait]
impl PartApplier for ScheduleApplier {
    fn part_kind(&self) -> &dyn PartKind {
        &SchedulePartKind
    }

    async fn owned(&self, state: &AppState, org_id: &str) -> Result<Vec<OwnedResource>> {
        let tenant = tenant(org_id)?;
        let tasks = ScheduledTasksStore::for_database(state.db.as_ref(), &tenant)
            .list_owned_tasks(org_id, SCHEDULE_PART_KIND)
            .await?;
        Ok(tasks
            .into_iter()
            .filter_map(|task| {
                let owner = task.owner?;
                Some(OwnedResource {
                    key: owner.key,
                    id: task.id,
                    retired: task.retired_at.is_some(),
                })
            })
            .collect())
    }

    async fn apply(
        &self,
        state: &AppState,
        org_id: &str,
        desired: &DesiredResource,
        ctx: &ApplyContext,
    ) -> Result<Result<(), PartError>> {
        let schedule: MaterializedSchedule = serde_json::from_value(desired.spec.clone())
            .context("decoding a materialized schedule")?;
        let key = &desired.key;
        let part_error = |message: String| {
            Ok(Err(PartError {
                option: None,
                message: format!(
                    "extension '{}' schedule '{}': {message}",
                    key.extension, key.part_id
                ),
            }))
        };
        let target = match target_for(&schedule, key, ctx) {
            Ok(target) => target,
            Err(message) => return part_error(message),
        };
        let now = state.scheduled_tasks_clock.now();
        let owner = ScheduledTaskOwner {
            key: key.clone(),
            extension_title: desired.extension_title.clone(),
            on_retire: schedule.on_retire,
            controls: schedule.controls.clone(),
            error: None,
        };
        let tenant = tenant(org_id)?;
        let store = ScheduledTasksStore::for_database(state.db.as_ref(), &tenant);
        let name = key.reserved_name();
        let mut task = ScheduledTask {
            id: uuid::Uuid::now_v7().to_string(),
            org_id: org_id.to_string(),
            name: name.clone(),
            description: None,
            status: ScheduledTaskStatus::Enabled,
            paused_until: None,
            schedule: schedule_spec(&schedule.recurrence),
            target,
            concurrency_policy: schedule.concurrency_policy,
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
            workspace_uid: Some(key.scope.workspace_id().to_string()),
            repository_id: key.scope.repository_id(),
            owner: Some(owner),
            retired_at: None,
        };
        let existing = match store.get_task_by_name(org_id, &name).await? {
            Some(existing) => existing,
            None => {
                task.next_fire_at =
                    match ah_scheduled_tasks_parser::scheduled_next_fire_at(&task, now) {
                        Ok(next) => next,
                        Err(error) => {
                            return part_error(format!("the schedule does not evaluate: {error}"));
                        }
                    };
                if store.insert_task_if_absent(&task).await? {
                    tracing::info!(
                        target: "ah_audit",
                        event = "practice_schedule_materialized",
                        org_id,
                        owner = %key,
                        task_id = %task.id,
                        "practice-owned schedule created"
                    );
                    wake_runner(state);
                    return Ok(Ok(()));
                }
                // Another server created it meanwhile: update that row.
                store.get_task_by_name(org_id, &name).await?.ok_or_else(|| {
                    anyhow!("owned task {name} vanished after a conflicting insert")
                })?
            }
        };
        if existing.owner.as_ref().map(|owner| &owner.key) != Some(key) {
            return part_error(format!(
                "the reserved name {name} is held by scheduled task {}, which this part does not own",
                existing.id
            ));
        }
        let revived = existing.retired_at.is_some();
        let unchanged = !revived
            && existing.schedule == task.schedule
            && existing.target == task.target
            && existing.concurrency_policy == task.concurrency_policy
            && existing.workspace_uid == task.workspace_uid
            && existing.repository_id == task.repository_id
            && existing.owner == task.owner;
        if unchanged {
            return Ok(Ok(()));
        }
        task.id = existing.id.clone();
        task.description = existing.description.clone();
        task.status = existing.status;
        task.paused_until = existing.paused_until;
        task.created_at = existing.created_at;
        task.next_fire_at = if revived || existing.schedule != task.schedule {
            match ah_scheduled_tasks_parser::scheduled_next_fire_at(&task, now) {
                Ok(next) => next,
                Err(error) => {
                    return part_error(format!("the schedule does not evaluate: {error}"));
                }
            }
        } else {
            existing.next_fire_at
        };
        if !store.update_owned_task(&task).await? {
            return Err(anyhow!(
                "owned task {} was not updated (its owner changed meanwhile)",
                task.id
            ));
        }
        tracing::info!(
            target: "ah_audit",
            event = if revived { "practice_schedule_revived" } else { "practice_schedule_updated" },
            org_id,
            owner = %key,
            task_id = %task.id,
            "practice-owned schedule {}",
            if revived { "revived" } else { "updated in place" }
        );
        wake_runner(state);
        Ok(Ok(()))
    }

    async fn record_failure(
        &self,
        state: &AppState,
        org_id: &str,
        owned: &OwnedResource,
        error: &PartError,
    ) -> Result<()> {
        let tenant = tenant(org_id)?;
        let store = ScheduledTasksStore::for_database(state.db.as_ref(), &tenant);
        let Some(task) = store.get_task(org_id, &owned.id).await? else {
            return Ok(());
        };
        let Some(mut owner) = task.owner else {
            return Ok(());
        };
        if owner.error.as_deref() == Some(error.message.as_str()) {
            return Ok(());
        }
        owner.error = Some(error.message.clone());
        store.set_owner_facts(org_id, &owned.id, &owner).await?;
        Ok(())
    }

    async fn retire(&self, state: &AppState, org_id: &str, owned: &OwnedResource) -> Result<()> {
        let tenant = tenant(org_id)?;
        let store = ScheduledTasksStore::for_database(state.db.as_ref(), &tenant);
        let now = state.scheduled_tasks_clock.now();
        if !store.retire_task(org_id, &owned.id, now).await? {
            return Ok(());
        }
        tracing::info!(
            target: "ah_audit",
            event = "practice_schedule_retired",
            org_id,
            owner = %owned.key,
            task_id = %owned.id,
            "practice-owned schedule retired"
        );
        let on_retire = store
            .get_task(org_id, &owned.id)
            .await?
            .and_then(|task| task.owner)
            .map(|owner| owner.on_retire)
            .unwrap_or_default();
        if on_retire == OnRetire::Cancel {
            for (run_id, target_task_id) in store.list_in_flight_run_ids(org_id, &owned.id).await? {
                if let Some(target) = target_task_id.as_deref() {
                    crate::handlers::scheduled_tasks::try_cancel_workspace_task(
                        state, &tenant, target,
                    )
                    .await;
                }
                store
                    .update_run_state(org_id, &run_id, RunState::Cancelled, Some(now), None)
                    .await?;
            }
        }
        wake_runner(state);
        Ok(())
    }
}

/// Let the scheduler re-read its due set (a created, revived, rescheduled or
/// retired task).
fn wake_runner(state: &AppState) {
    if let Some(tx) = state.scheduled_tasks_wakeup_tx.as_ref() {
        let _ = tx.send(());
    }
}
