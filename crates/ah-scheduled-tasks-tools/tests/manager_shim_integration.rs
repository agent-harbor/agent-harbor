// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Wave-E manager-agent registration shim.
//!
//! Drives every `manager.scheduled_task.*` tool through the
//! `ManagerAgentToolRegistry` against a fresh on-disk SQLite DB and
//! asserts the LLM-callable surface matches the typed Rust API the
//! shim wraps.

mod common;

use ah_domain_types::scheduled_task::{RunState, ScheduledTaskStatus, TenantId};
use ah_local_db::{Database, PoolConfig, ScheduledTasksStore};
use ah_manager_agent::{ManagerAgentToolRegistry, ToolContext, ToolError as MaToolError};
use ah_scheduled_tasks_tools::manager_shim::{
    ALL_TOOL_NAMES, register_all, register_all_with_task_canceller,
};
use common::{FailureLog, WorkspaceTasks, mark_running_with_task};
use serde_json::json;
use serial_test::file_serial;
use tempfile::TempDir;

// =====================================================================
// Helpers
// =====================================================================

const TENANT: &str = "00000000-0000-0000-0000-00000000000b";

fn test_pool_config() -> PoolConfig {
    PoolConfig {
        connect_timeout: 240,
        ..PoolConfig::default()
    }
}

async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("manager_shim.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &test_pool_config()).await.expect("open sqlite database");
    (db, dir)
}

fn registry() -> ManagerAgentToolRegistry {
    let mut reg = ManagerAgentToolRegistry::new();
    register_all(&mut reg);
    reg
}

fn simple_create_payload(name: &str, expression: &str) -> serde_json::Value {
    json!({
        "name": name,
        "description": null,
        "schedule": {
            "trigger": { "kind": "cron", "expression": expression },
            "timezone": "UTC",
            "jitter_secs": 0,
            "natural_language_hint": null
        },
        "target": {
            "kind": "task",
            "task_payload_json": { "prompt": "hello", "workspace_id": "ws-1" }
        },
        "concurrency_policy": "Allow",
        "misfire_policy": { "kind": "run_once" },
        "history_retention": { "max_runs": null, "max_age_days": null },
        "status": "Enabled",
        "paused_until": null
    })
}

// =====================================================================
// Tests
// =====================================================================

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_create_tool_dispatches_to_underlying_api() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let payload = simple_create_payload("shim-created", "0 * * * *");
    let resp = reg
        .dispatch("manager.scheduled_task.create", payload, &ctx)
        .await
        .expect("create dispatch");

    // The shim returns the ScheduledTask JSON.
    assert_eq!(resp["name"], "shim-created");
    assert_eq!(resp["org_id"], TENANT);
    let id = resp["id"].as_str().expect("id present").to_string();

    // And the row genuinely landed in the store.
    let store = ScheduledTasksStore::new(db.pool());
    let fetched = store.get_task(TENANT, &id).await.unwrap().expect("row");
    assert_eq!(fetched.name, "shim-created");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_list_tool_returns_descriptors_after_create() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let _ = reg
        .dispatch(
            "manager.scheduled_task.create",
            simple_create_payload("list-target", "0 * * * *"),
            &ctx,
        )
        .await
        .expect("create");

    let resp = reg
        .dispatch("manager.scheduled_task.list", json!({}), &ctx)
        .await
        .expect("list dispatch");
    let arr = resp.as_array().expect("list is an array");
    assert!(
        arr.iter().any(|t| t["name"] == "list-target"),
        "list response must include the created task"
    );
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_show_tool_bundles_config_and_recent_runs() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    // Create a task...
    let create = reg
        .dispatch(
            "manager.scheduled_task.create",
            simple_create_payload("show-target", "0 * * * *"),
            &ctx,
        )
        .await
        .expect("create");
    let id = create["id"].as_str().unwrap().to_string();

    // ...trigger one run (so recent_runs is non-empty)...
    let _ = reg
        .dispatch("manager.scheduled_task.trigger", json!({ "id": &id }), &ctx)
        .await
        .expect("trigger");

    // ...and assert show() bundles config + next_fires + recent_runs.
    let resp = reg
        .dispatch("manager.scheduled_task.show", json!({ "id": &id }), &ctx)
        .await
        .expect("show");
    assert!(resp.get("task").is_some(), "show response includes task");
    assert!(
        resp.get("next_fires").is_some(),
        "show response includes next_fires"
    );
    assert!(
        resp.get("recent_runs").is_some(),
        "show response includes recent_runs"
    );
    let runs = resp["recent_runs"].as_array().expect("recent_runs is array");
    assert_eq!(runs.len(), 1, "exactly one run after trigger");
    let next_fires = resp["next_fires"].as_array().expect("next_fires is array");
    assert_eq!(next_fires.len(), 5);
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_pause_tool_flips_status() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let create = reg
        .dispatch(
            "manager.scheduled_task.create",
            simple_create_payload("pause-target", "0 * * * *"),
            &ctx,
        )
        .await
        .expect("create");
    let id = create["id"].as_str().unwrap().to_string();

    let resp = reg
        .dispatch("manager.scheduled_task.pause", json!({ "id": &id }), &ctx)
        .await
        .expect("pause");
    assert_eq!(resp["status"], "Paused");

    // And it's actually persisted.
    let store = ScheduledTasksStore::new(db.pool());
    let fetched = store.get_task(TENANT, &id).await.unwrap().expect("row");
    assert!(matches!(fetched.status, ScheduledTaskStatus::Paused));
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_resume_tool_recomputes_next_fire_at() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let create = reg
        .dispatch(
            "manager.scheduled_task.create",
            simple_create_payload("resume-target", "0 * * * *"),
            &ctx,
        )
        .await
        .expect("create");
    let id = create["id"].as_str().unwrap().to_string();

    // Pause first so resume has something to flip back.
    let _ = reg
        .dispatch("manager.scheduled_task.pause", json!({ "id": &id }), &ctx)
        .await
        .expect("pause");

    let resp = reg
        .dispatch("manager.scheduled_task.resume", json!({ "id": &id }), &ctx)
        .await
        .expect("resume");
    assert_eq!(resp["status"], "Enabled");
    let next_fire = resp["next_fire_at"].as_str().expect("next_fire_at populated");
    assert!(!next_fire.is_empty(), "resume must recompute next_fire_at");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_trigger_tool_inserts_pending_run() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let create = reg
        .dispatch(
            "manager.scheduled_task.create",
            simple_create_payload("trigger-target", "0 * * * *"),
            &ctx,
        )
        .await
        .expect("create");
    let id = create["id"].as_str().unwrap().to_string();

    let resp = reg
        .dispatch("manager.scheduled_task.trigger", json!({ "id": &id }), &ctx)
        .await
        .expect("trigger");
    assert_eq!(resp["skipped"], false);
    assert_eq!(resp["run"]["state"], "Pending");

    // And it's persisted.
    let store = ScheduledTasksStore::new(db.pool());
    let runs = store.list_runs(TENANT, &id, 10).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert!(matches!(runs[0].state, RunState::Pending));
}

/// Create a `Replace` task through the `reg` tools and fire it once; leave
/// that run as the Runner leaves a dispatched `task` fire's run while its
/// downstream task `downstream_task_id` runs. Returns the task's id and the
/// run's.
async fn replace_task_with_running_previous_fire(
    reg: &ManagerAgentToolRegistry,
    ctx: &ToolContext<'_>,
    downstream_task_id: &str,
) -> (String, String) {
    let mut payload = simple_create_payload("replace-running", "0 * * * *");
    payload["concurrency_policy"] = json!("Replace");
    let create = reg
        .dispatch("manager.scheduled_task.create", payload, ctx)
        .await
        .expect("create");
    let id = create["id"].as_str().expect("task id").to_string();
    let first = reg
        .dispatch("manager.scheduled_task.trigger", json!({ "id": &id }), ctx)
        .await
        .expect("first trigger");
    let run_id = first["run"]["id"].as_str().expect("run id").to_string();
    mark_running_with_task(ctx.pool, TENANT, &run_id, downstream_task_id).await;
    (id, run_id)
}

/// Regression (issue 2026-11-08, "A manager-tool trigger under Replace leaves
/// the replaced run's task running"): the `manager.scheduled_task.trigger`
/// tool, registered with the server's task-cancel hook, cancels the
/// downstream task of the run it replaces under `Replace`.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_trigger_tool_under_replace_cancels_the_replaced_runs_task() {
    let mut log = FailureLog::new(
        "manager_shim_integration",
        "manager_trigger_tool_under_replace_cancels_the_replaced_runs_task",
    );
    let (db, _dir) = fresh_db().await;
    let tasks = WorkspaceTasks::new();
    let mut reg = ManagerAgentToolRegistry::new();
    register_all_with_task_canceller(&mut reg, tasks.clone());
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());
    let downstream = tasks.start("downstream-task-shim");
    let (id, previous_run_id) =
        replace_task_with_running_previous_fire(&reg, &ctx, "downstream-task-shim").await;
    log.record(format_args!(
        "task {id}: previous run {previous_run_id} Running with downstream-task-shim"
    ));

    let resp = reg
        .dispatch("manager.scheduled_task.trigger", json!({ "id": &id }), &ctx)
        .await
        .expect("replacing trigger");
    log.record(format_args!("the replacing trigger answered {resp}"));
    log.record(format_args!("cancel requests: {:?}", tasks.requests()));

    assert!(
        downstream.stops().await,
        "the replaced run's downstream task is still running after the Replace trigger returned"
    );
    assert_eq!(
        tasks.requests(),
        vec![(TENANT.to_string(), "downstream-task-shim".to_string())]
    );
    assert_eq!(resp["replaced_run_ids"], json!([previous_run_id]));
    assert_eq!(resp["run"]["state"], "Pending");
    let store = ScheduledTasksStore::new(db.pool());
    let replaced = store.get_run(TENANT, &previous_run_id).await.unwrap().expect("previous run");
    assert_eq!(replaced.state, RunState::Replaced);
}

/// Tools registered without a task-cancel hook ([`register_all`]) cannot
/// stop a replaced run's task, so their trigger refuses a `Replace` over a
/// run whose task is running. The refusal reaches the manager as an
/// internal error (the server's wiring, not the LLM's input), and the run
/// keeps running.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_trigger_tool_without_a_task_canceller_refuses_a_replace_over_a_running_task() {
    let mut log = FailureLog::new(
        "manager_shim_integration",
        "manager_trigger_tool_without_a_task_canceller_refuses_a_replace_over_a_running_task",
    );
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());
    let (id, previous_run_id) =
        replace_task_with_running_previous_fire(&reg, &ctx, "downstream-task-unwired").await;

    let refused = reg.dispatch("manager.scheduled_task.trigger", json!({ "id": &id }), &ctx).await;
    log.record(format_args!("the replacing trigger answered {refused:?}"));

    match refused {
        Err(MaToolError::Internal { detail }) => {
            assert!(detail.starts_with("unsupported: "), "{detail}");
            assert!(detail.contains("downstream-task-unwired"), "{detail}");
        }
        other => panic!("a Replace trigger that cannot stop the replaced task: {other:?}"),
    }
    let store = ScheduledTasksStore::new(db.pool());
    let runs = store.list_runs(TENANT, &id, 10).await.unwrap();
    assert_eq!(runs.len(), 1, "the refused trigger must not queue a run");
    assert_eq!(runs[0].id, previous_run_id);
    assert_eq!(runs[0].state, RunState::Running);
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_delete_tool_soft_deletes() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let create = reg
        .dispatch(
            "manager.scheduled_task.create",
            simple_create_payload("delete-target", "0 * * * *"),
            &ctx,
        )
        .await
        .expect("create");
    let id = create["id"].as_str().unwrap().to_string();

    let resp = reg
        .dispatch("manager.scheduled_task.delete", json!({ "id": &id }), &ctx)
        .await
        .expect("delete");
    assert_eq!(resp["deleted"], true);
    assert_eq!(resp["id"], id);

    // Default list excludes Disabled rows.
    let list = reg
        .dispatch("manager.scheduled_task.list", json!({}), &ctx)
        .await
        .expect("list");
    assert!(
        !list.as_array().unwrap().iter().any(|t| t["id"] == id),
        "delete-target must not appear in default list()"
    );

    // include_disabled exposes the row.
    let list_with_disabled = reg
        .dispatch(
            "manager.scheduled_task.list",
            json!({ "include_disabled": true }),
            &ctx,
        )
        .await
        .expect("list-all");
    assert!(
        list_with_disabled
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == id && t["status"] == "Disabled"),
        "include_disabled list must surface the soft-deleted row"
    );
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_show_runs_tool_paginates() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    // Use Allow so multiple triggers all land as Pending rows.
    let create = reg
        .dispatch(
            "manager.scheduled_task.create",
            simple_create_payload("paginate-target", "0 * * * *"),
            &ctx,
        )
        .await
        .expect("create");
    let id = create["id"].as_str().unwrap().to_string();

    // Insert 3 runs via trigger.
    for _ in 0..3 {
        let _ = reg
            .dispatch("manager.scheduled_task.trigger", json!({ "id": &id }), &ctx)
            .await
            .expect("trigger");
    }

    // Default limit returns all 3.
    let default_runs = reg
        .dispatch(
            "manager.scheduled_task.show_runs",
            json!({ "id": &id }),
            &ctx,
        )
        .await
        .expect("show_runs default");
    assert_eq!(default_runs.as_array().unwrap().len(), 3);

    // limit=2 returns 2.
    let limited = reg
        .dispatch(
            "manager.scheduled_task.show_runs",
            json!({ "id": &id, "limit": 2 }),
            &ctx,
        )
        .await
        .expect("show_runs limit=2");
    assert_eq!(limited.as_array().unwrap().len(), 2);
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_cancel_run_tool_idempotent_on_terminal() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let create = reg
        .dispatch(
            "manager.scheduled_task.create",
            simple_create_payload("cancel-target", "0 * * * *"),
            &ctx,
        )
        .await
        .expect("create");
    let id = create["id"].as_str().unwrap().to_string();

    let triggered = reg
        .dispatch("manager.scheduled_task.trigger", json!({ "id": &id }), &ctx)
        .await
        .expect("trigger");
    let run_id = triggered["run"]["id"].as_str().unwrap().to_string();

    // First cancel flips to Cancelled.
    let cancelled = reg
        .dispatch(
            "manager.scheduled_task.cancel_run",
            json!({ "id": &id, "run_id": &run_id }),
            &ctx,
        )
        .await
        .expect("cancel");
    assert_eq!(cancelled["state"], "Cancelled");
    let ended_at_first = cancelled["ended_at"].as_str().unwrap().to_string();

    // Second cancel is idempotent.
    let again = reg
        .dispatch(
            "manager.scheduled_task.cancel_run",
            json!({ "id": &id, "run_id": &run_id }),
            &ctx,
        )
        .await
        .expect("re-cancel");
    assert_eq!(again["state"], "Cancelled");
    assert_eq!(again["ended_at"].as_str().unwrap(), ended_at_first);
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_parse_natural_tool_translates_phrase() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let resp = reg
        .dispatch(
            "manager.scheduled_task.parse_natural",
            json!({ "phrase": "every weekday at 9am Berlin" }),
            &ctx,
        )
        .await
        .expect("parse_natural");

    assert_eq!(resp["spec"]["trigger"]["kind"], "cron");
    assert_eq!(resp["spec"]["trigger"]["expression"], "0 9 * * 1-5");
    assert_eq!(resp["spec"]["timezone"], "Europe/Berlin");
    assert!(resp["next_fires"].as_array().unwrap().len() == 5);
    let human_echo = resp["human_echo"].as_str().unwrap();
    assert!(
        human_echo.contains("Europe/Berlin"),
        "human_echo must mention the timezone, got {human_echo:?}"
    );
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_update_tool_patches_in_place() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let create = reg
        .dispatch(
            "manager.scheduled_task.create",
            simple_create_payload("update-target", "0 * * * *"),
            &ctx,
        )
        .await
        .expect("create");
    let id = create["id"].as_str().unwrap().to_string();

    let resp = reg
        .dispatch(
            "manager.scheduled_task.update",
            json!({ "id": &id, "description": "patched description" }),
            &ctx,
        )
        .await
        .expect("update");
    assert_eq!(resp["description"], "patched description");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tools_registered_via_register_all_have_correct_names() {
    let reg = registry();
    let descriptors = reg.descriptors();
    let names: Vec<String> = descriptors.iter().map(|d| d.name.clone()).collect();
    let expected: Vec<String> = ALL_TOOL_NAMES.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        names, expected,
        "register_all order must match ALL_TOOL_NAMES"
    );
    assert_eq!(descriptors.len(), 11, "register_all must register 11 tools");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_show_unknown_id_returns_not_found() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let err = reg
        .dispatch(
            "manager.scheduled_task.show",
            json!({ "id": "no-such-task" }),
            &ctx,
        )
        .await
        .expect_err("show on unknown id must error");
    assert!(matches!(err, MaToolError::NotFound { .. }), "got {err:?}");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn manager_create_with_empty_name_returns_invalid_input() {
    let (db, _dir) = fresh_db().await;
    let reg = registry();
    let tenant: TenantId = TENANT.into();
    let ctx = ToolContext::new(&tenant, db.pool());

    let mut payload = simple_create_payload("ignored", "0 * * * *");
    payload["name"] = json!("   ");

    let err = reg
        .dispatch("manager.scheduled_task.create", payload, &ctx)
        .await
        .expect_err("empty name must error");
    assert!(
        matches!(err, MaToolError::InvalidInput { .. }),
        "got {err:?}"
    );
}
