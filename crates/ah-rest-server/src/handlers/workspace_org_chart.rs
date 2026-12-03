// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live inputs of the workspace Org-Chart projection
//! (`GET /api/v1/workspaces/{id}/org-chart`, handler in
//! [`super::workspaces`]): the scheduler's state for the heartbeats a
//! workspace declares, and the applied Workspace Template's manifest data.
//!
//! The projection itself is `ah_org_context::org_chart::project_org_chart`, a
//! pure function shared with the offline `ah workspace org-chart`; this module
//! only *reads* what that function takes as live state.
//!
//! # How a heartbeat finds its scheduled task
//!
//! A workspace declares its heartbeats as `schedules.<id>` configuration
//! entries. Scheduled tasks carry **no workspace or owner column yet**
//! ([Scheduled Tasks → Planned Changes: Extension-Owned
//! Schedules](../../../../specs/Scheduled-Tasks.md#planned-changes-extension-owned-schedules)
//! adds both), so the join is by the task's name: a scheduled task named like
//! the schedule id, in the caller's organization, belongs to the heartbeat —
//! unless it is soft-deleted, or it is a `task` target whose payload names a
//! *different* workspace. Until the owner key exists a same-named task made by
//! hand for another workspace of the same organization is indistinguishable
//! from the heartbeat; the planned owner key replaces this join.
//!
//! No persistent-session or trigger-binding store exists yet, so
//! `oracles[].live` and `triggers[].live` stay absent and the response's
//! `liveSources` says so.

use std::collections::BTreeMap;

use ah_domain_types::scheduled_task::{
    RunState, ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_extensions::builtin::InstalledWithBuiltins;
use ah_local_db::{ScheduledTasksStore, TenantContext};
use ah_org_context::org_chart::TemplateInfo;
use ah_rest_api_contract::org::{HeartbeatLiveStatus, HeartbeatRunStatus};
use chrono::{DateTime, SecondsFormat, Utc};

use crate::ServerResult;
use crate::error::ServerError;
use crate::state::AppState;

fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The Org-Chart vocabulary for a run's state: `succeeded`, `running`,
/// `failed`, `misfired` (a skipped run whose reason is `Misfire`) and, beyond
/// the four the spec lists, `skipped` and `cancelled` (which also covers a
/// replaced run).
pub(crate) fn heartbeat_run_status(run: &ScheduledTaskRun) -> HeartbeatRunStatus {
    match run.state {
        RunState::Pending | RunState::Provisioning | RunState::Running => {
            HeartbeatRunStatus::Running
        }
        RunState::Succeeded => HeartbeatRunStatus::Succeeded,
        RunState::Failed => HeartbeatRunStatus::Failed,
        RunState::Cancelled | RunState::Replaced => HeartbeatRunStatus::Cancelled,
        RunState::Skipped if run.skipped_reason.as_deref() == Some("Misfire") => {
            HeartbeatRunStatus::Misfired
        }
        RunState::Skipped => HeartbeatRunStatus::Skipped,
    }
}

/// Whether `task` may be the heartbeat of workspace `workspace_uid`: not
/// soft-deleted, and not a `task` target whose payload names another
/// workspace (`workspaceId` or `workspace_id`).
pub(crate) fn task_may_belong_to(task: &ScheduledTask, workspace_uid: &str) -> bool {
    if task.status == ScheduledTaskStatus::Disabled {
        return false;
    }
    match &task.target {
        ScheduledTaskSpec::Task { task_payload_json } => {
            let named = ["workspaceId", "workspace_id"]
                .iter()
                .find_map(|key| task_payload_json.get(*key)?.as_str());
            named.is_none_or(|named| named == workspace_uid)
        }
        _ => true,
    }
}

/// A scheduled task and its latest run as the projection's live status.
pub(crate) fn heartbeat_live(
    task: &ScheduledTask,
    latest_run: Option<&ScheduledTaskRun>,
) -> HeartbeatLiveStatus {
    HeartbeatLiveStatus {
        paused: task.status == ScheduledTaskStatus::Paused,
        last_run_at: latest_run
            .map(|run| rfc3339(run.started_at.unwrap_or(run.fire_at)))
            // A task whose runs were reaped still remembers when it last fired.
            .or_else(|| task.last_fire_at.map(rfc3339)),
        last_run_status: latest_run.map(heartbeat_run_status),
        next_run_at: task.next_fire_at.map(rfc3339),
        latest_session_id: latest_run.and_then(|run| run.target_session_id.clone()),
        latest_task_id: latest_run.and_then(|run| run.target_task_id.clone()),
    }
}

/// The scheduler state of the schedules `schedule_ids` of workspace
/// `workspace_uid`, by schedule id. A schedule with no matching scheduled task
/// is simply absent.
pub(crate) async fn read_schedule_live(
    state: &AppState,
    tenant: &TenantContext,
    workspace_uid: &str,
    schedule_ids: &[String],
) -> ServerResult<BTreeMap<String, HeartbeatLiveStatus>> {
    let mut live = BTreeMap::new();
    if schedule_ids.is_empty() {
        return Ok(live);
    }
    let store = ScheduledTasksStore::for_database(state.db.as_ref(), tenant);
    let org_id = tenant.org_id().as_str();
    let internal = |what: &str, error: ah_local_db::ScheduledTasksDbError| {
        ServerError::Internal(format!("failed to read the {what}: {error}"))
    };
    let tasks = store
        .list_tasks(org_id, false)
        .await
        .map_err(|e| internal("scheduled tasks", e))?;
    for id in schedule_ids {
        let Some(task) = tasks
            .iter()
            .find(|task| task.name == *id && task_may_belong_to(task, workspace_uid))
        else {
            continue;
        };
        let latest = store
            .list_runs(org_id, &task.id, 1)
            .await
            .map_err(|e| internal("scheduled task runs", e))?;
        live.insert(id.clone(), heartbeat_live(task, latest.first()));
    }
    Ok(live)
}

/// The manifest data of the template `config` names, or `None` when the
/// workspace applied no template or its manifest cannot be read (the chart then
/// has no department tags and no template title; the failure is logged).
pub(crate) async fn template_info_for(config: &serde_json::Value) -> Option<TemplateInfo> {
    let name = ah_org_context::org_chart::workspace_template_name(config)?.to_string();
    let lookup = name.clone();
    // Discovering the built-ins reads the ah-lib chain: blocking work.
    let found = tokio::task::spawn_blocking(move || {
        let store = InstalledWithBuiltins::with_default_ah_lib(
            ah_extensions::store::extensions_store_roots(),
        );
        store
            .layered()
            .manifest(&lookup)
            .map(|manifest| manifest.and_then(|manifest| manifest.org_chart_template_info()))
    })
    .await;
    match found {
        Ok(Ok(info)) => info,
        Ok(Err(error)) => {
            tracing::warn!(template = %name, %error, "the applied workspace template's manifest could not be read");
            None
        }
        Err(error) => {
            tracing::warn!(template = %name, %error, "reading the workspace template manifest failed");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::scheduled_task::{
        ConcurrencyPolicy, HistoryRetention, MisfirePolicy, ScheduleSpec, ScheduleTrigger,
    };
    use serde_json::json;

    fn task(status: ScheduledTaskStatus, payload: serde_json::Value) -> ScheduledTask {
        let now = Utc::now();
        ScheduledTask {
            id: "t1".into(),
            org_id: "org".into(),
            name: "daily".into(),
            description: None,
            status,
            paused_until: None,
            schedule: ScheduleSpec {
                trigger: ScheduleTrigger::Cron {
                    expression: "0 8 * * *".into(),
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
            created_at: now,
            updated_at: now,
            workspace_uid: None,
            repository_id: None,
            owner: None,
            retired_at: None,
        }
    }

    fn run(state: RunState, reason: Option<&str>) -> ScheduledTaskRun {
        ScheduledTaskRun {
            id: "r1".into(),
            scheduled_task_id: "t1".into(),
            org_id: "org".into(),
            fire_at: Utc::now(),
            started_at: None,
            ended_at: None,
            state,
            target_session_id: None,
            target_task_id: None,
            error: None,
            skipped_reason: reason.map(str::to_string),
            failure_reason: None,
            metadata_json: None,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn run_states_map_onto_the_org_chart_vocabulary() {
        use HeartbeatRunStatus as S;
        for (state, reason, expected) in [
            (RunState::Pending, None, S::Running),
            (RunState::Provisioning, None, S::Running),
            (RunState::Running, None, S::Running),
            (RunState::Succeeded, None, S::Succeeded),
            (RunState::Failed, None, S::Failed),
            (RunState::Cancelled, None, S::Cancelled),
            (RunState::Replaced, Some("ConcurrencyReplace"), S::Cancelled),
            (RunState::Skipped, Some("Misfire"), S::Misfired),
            (RunState::Skipped, Some("ConcurrencyForbid"), S::Skipped),
            (RunState::Skipped, None, S::Skipped),
        ] {
            assert_eq!(
                heartbeat_run_status(&run(state, reason)),
                expected,
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_task_is_matched_unless_deleted_or_aimed_at_another_workspace() {
        let uid = "ws_01";
        assert!(task_may_belong_to(
            &task(ScheduledTaskStatus::Enabled, json!({})),
            uid
        ));
        assert!(task_may_belong_to(
            &task(ScheduledTaskStatus::Paused, json!({})),
            uid
        ));
        assert!(!task_may_belong_to(
            &task(ScheduledTaskStatus::Disabled, json!({})),
            uid
        ));
        let same = json!({ "workspaceId": uid });
        assert!(task_may_belong_to(
            &task(ScheduledTaskStatus::Enabled, same),
            uid
        ));
        let other = json!({ "workspace_id": "ws_02" });
        assert!(!task_may_belong_to(
            &task(ScheduledTaskStatus::Enabled, other),
            uid
        ));
    }

    #[test]
    fn live_status_reports_the_latest_run_and_the_pause() {
        let mut paused = task(ScheduledTaskStatus::Paused, json!({}));
        paused.next_fire_at = Some(Utc::now());
        let mut finished = run(RunState::Succeeded, None);
        finished.target_task_id = Some("task-9".into());
        let live = heartbeat_live(&paused, Some(&finished));
        assert!(live.paused);
        assert_eq!(live.last_run_status, Some(HeartbeatRunStatus::Succeeded));
        assert_eq!(live.latest_task_id.as_deref(), Some("task-9"));
        assert!(live.next_run_at.is_some() && live.last_run_at.is_some());
        // A task that never fired reports no run at all.
        let never = heartbeat_live(&task(ScheduledTaskStatus::Enabled, json!({})), None);
        assert_eq!(never.last_run_status, None);
        assert_eq!(never.last_run_at, None);
        assert!(!never.paused);
    }
}
