// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the [`ScheduledTaskTools`] manager-agent
//! surface (Phase S.7).
//!
//! Each test gets its own on-disk SQLite database (per-test `tempfile`
//! path) per the S.1 convention -- never `:memory:`.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use ah_domain_types::practice_owner::{InstantiationScope, PracticeOwnerKey};
use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, OnRetire, RunState, ScheduleSpec,
    ScheduleTrigger, ScheduledTask, ScheduledTaskOwner, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{Database, PoolConfig, ScheduledTasksStore};
use ah_scheduled_tasks_tools::{
    CreateInput, ListInput, ScheduledTaskTools, ToolError, TriggerInput, UpdateInput,
};
use chrono::{Duration as ChronoDuration, Timelike, Utc};
use common::{DownstreamTask, FailureLog, FakeServer, mark_running_with_task};
use serde_json::json;
use serial_test::file_serial;
use sqlx::AnyPool;
use tempfile::TempDir;
use uuid::Uuid;

const TENANT: &str = "00000000-0000-0000-0000-00000000000a";

fn test_pool_config() -> PoolConfig {
    PoolConfig {
        connect_timeout: 240,
        ..PoolConfig::default()
    }
}

async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("scheduled_tasks.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &test_pool_config()).await.expect("open sqlite database");
    (db, dir)
}

fn hourly_marketing_input() -> CreateInput {
    // Modelled on the spec's "Marketing agent monitoring hashtags
    // every hour" worked example
    // (specs/Scheduled-Tasks.md §"Worked examples").
    CreateInput {
        name: "marketing-hashtag-hourly".to_string(),
        description: Some(
            "Review tweets posted in the last hour with the configured hashtag and reply per the marketing AGENTS.md.".to_string(),
        ),
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: "0 * * * *".to_string(),
            },
            timezone: "UTC".to_string(),
            jitter_secs: 60,
            natural_language_hint: Some("every hour".to_string()),
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: json!({
                "prompt": "Review tweets posted in the last hour with the configured hashtag and reply per the marketing AGENTS.md.",
                "delegated_agent_id": "<da-marketing-id>",
                "labels": { "channel": "marketing" }
            }),
        },
        concurrency_policy: ConcurrencyPolicy::Forbid,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention {
            max_runs: Some(200),
            max_age_days: None,
        },
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
    }
}

fn simple_task_input(name: &str, expression: &str) -> CreateInput {
    CreateInput {
        name: name.to_string(),
        description: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: expression.to_string(),
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: json!({ "prompt": "hello", "workspace_id": "ws-1" }),
        },
        concurrency_policy: ConcurrencyPolicy::Allow,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
    }
}

// =====================================================================
// Required S.7 verification tests
// =====================================================================

/// S.7 verification 1 (spec verification point 21): parse_natural
/// translates each documented input correctly.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn parse_natural_translates_documented_inputs() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    // "every weekday at 9am Berlin" → Cron "0 9 * * 1-5" Europe/Berlin
    let out = tools
        .parse_natural("every weekday at 9am Berlin")
        .expect("parse weekday-9am-berlin");
    match out.spec.trigger {
        ScheduleTrigger::Cron { ref expression } => {
            assert_eq!(expression, "0 9 * * 1-5");
        }
        ref other => panic!("expected cron, got {other:?}"),
    }
    assert_eq!(out.spec.timezone, "Europe/Berlin");
    assert!(!out.next_fires.is_empty(), "preview should yield fires");

    // "every 2 hours" → Interval PT2H
    let out = tools.parse_natural("every 2 hours").expect("parse every 2 hours");
    match out.spec.trigger {
        ScheduleTrigger::Interval { every_secs, .. } => {
            assert_eq!(every_secs, 7200);
        }
        ref other => panic!("expected interval, got {other:?}"),
    }

    // "@daily" → Cron "0 0 * * *"
    let out = tools.parse_natural("@daily").expect("parse @daily");
    match out.spec.trigger {
        ScheduleTrigger::Cron { ref expression } => {
            assert_eq!(expression, "0 0 * * *");
        }
        ref other => panic!("expected cron, got {other:?}"),
    }
}

/// S.7 verification 2 (spec verification point 22): create from the
/// marketing-hourly worked example yields a working schedule whose
/// first fire matches the next top-of-hour in UTC.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn create_from_marketing_hourly_example() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let before = Utc::now();
    let task = tools.create(hourly_marketing_input()).await.expect("create marketing-hourly");
    let after = Utc::now();

    // The row landed.
    assert_eq!(task.name, "marketing-hashtag-hourly");
    assert_eq!(task.concurrency_policy, ConcurrencyPolicy::Forbid);
    assert!(matches!(task.status, ScheduledTaskStatus::Enabled));

    // next_fire_at must be the next top-of-hour in UTC strictly after
    // create time, moved by the example's `jitter_secs = 60` (spec §
    // "Jitter": an offset within ±30 s, deterministic per task and base).
    let next = task.next_fire_at.expect("next_fire_at populated");
    let base = (next + ChronoDuration::seconds(30))
        .with_minute(0)
        .and_then(|t| t.with_second(0))
        .and_then(|t| t.with_nanosecond(0))
        .expect("the top of the hour");
    assert!(
        (next - base).num_seconds().abs() <= 30,
        "next_fire_at {next} is not the top of the hour {base} within its jitter"
    );
    assert_eq!(
        next,
        ah_scheduled_tasks_parser::next_fire_for_task(&task, before).expect("the next fire"),
        "the stored first fire is the task's jittered fire"
    );
    assert!(
        next > before,
        "next_fire_at must be strictly after create-call instant; next={next}, before={before}"
    );
    // And no more than one hour out (plus the jitter): the cron pattern
    // matches the top-of-hour, so the next one is at most 60 minutes away.
    assert!(
        next - after <= ChronoDuration::hours(1) + ChronoDuration::seconds(30),
        "next_fire_at should be within one hour, got delta={delta:?}",
        delta = next - after
    );

    // The row exists in the store.
    let store = ScheduledTasksStore::new(db.pool());
    let fetched = store.get_task(TENANT, &task.id).await.unwrap().expect("row");
    assert_eq!(fetched.id, task.id);
}

/// S.7 verification 3: show() bundles configuration + next_fires(5) +
/// recent_runs(10) in a single response.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn show_bundles_config_next_fires_recent_runs() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let task = tools.create(hourly_marketing_input()).await.expect("create");

    let out = tools.show(&task.id).await.expect("show");
    assert_eq!(out.task.id, task.id);
    assert_eq!(
        out.next_fires.len(),
        5,
        "show() must return exactly 5 next fires"
    );
    // Newly created task has no runs yet.
    assert!(out.recent_runs.is_empty(), "no runs yet for fresh task");

    // The bundle is strictly chronological.
    for w in out.next_fires.windows(2) {
        assert!(w[0] < w[1], "next_fires must be strictly increasing");
    }
}

// =====================================================================
// Parse-natural supplementary tests
// =====================================================================

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn parse_natural_every_monday_at_9am() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());
    let out = tools.parse_natural("every Monday at 9am").expect("parse");
    match out.spec.trigger {
        ScheduleTrigger::Cron { ref expression } => assert_eq!(expression, "0 9 * * 1"),
        ref other => panic!("expected cron, got {other:?}"),
    }
    assert_eq!(out.spec.timezone, "UTC");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn parse_natural_every_30_minutes() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());
    let out = tools.parse_natural("every 30 minutes").expect("parse");
    match out.spec.trigger {
        ScheduleTrigger::Interval { every_secs, .. } => assert_eq!(every_secs, 1800),
        ref other => panic!("expected interval, got {other:?}"),
    }
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn parse_natural_at_named_tz_round_trips() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    // London + Tokyo + Sydney + Mumbai + New York + Los Angeles + Sao Paulo.
    let cases = [
        ("every day at 8am London", "Europe/London"),
        ("every day at 8am Tokyo", "Asia/Tokyo"),
        ("every day at 8am Sydney", "Australia/Sydney"),
        ("every day at 8am Mumbai", "Asia/Kolkata"),
        ("every day at 8am New York", "America/New_York"),
        ("every day at 8am Los Angeles", "America/Los_Angeles"),
        ("every day at 8am Sao Paulo", "America/Sao_Paulo"),
    ];
    for (input, expected_tz) in cases {
        let out = tools.parse_natural(input).unwrap_or_else(|e| panic!("{input}: {e}"));
        assert_eq!(out.spec.timezone, expected_tz, "input={input}");
        // human_echo should mention the timezone (sanity).
        assert!(
            out.human_echo.contains(expected_tz),
            "human_echo {:?} should mention {expected_tz}",
            out.human_echo
        );
    }
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn parse_natural_unrecognised_returns_error() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());
    let err = tools.parse_natural("dance the polka").unwrap_err();
    assert!(matches!(err, ToolError::NaturalLanguage(_)), "got {err:?}");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn parse_natural_unknown_timezone_returns_error() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());
    let err = tools.parse_natural("every day at 8am Atlantis").unwrap_err();
    assert!(matches!(err, ToolError::NaturalLanguage(_)), "got {err:?}");
}

// =====================================================================
// CRUD + lifecycle supplementary tests
// =====================================================================

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_create_then_show_round_trips() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let task = tools
        .create(simple_task_input("daily-scan", "0 9 * * *"))
        .await
        .expect("create");
    assert_eq!(task.name, "daily-scan");

    let out = tools.show(&task.id).await.expect("show");
    assert_eq!(out.task.id, task.id);
    assert_eq!(out.task.name, "daily-scan");
    assert!(!out.next_fires.is_empty());
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_pause_then_resume_recomputes_next_fire_at() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let task = tools.create(simple_task_input("pauseable", "0 * * * *")).await.expect("create");
    let original_next = task.next_fire_at.expect("populated on create");

    // Pause: status flips; next_fire_at left intact (resume recomputes).
    let paused = tools.pause(&task.id).await.expect("pause");
    assert!(matches!(paused.status, ScheduledTaskStatus::Paused));

    // Pause again is idempotent.
    let paused2 = tools.pause(&task.id).await.expect("re-pause");
    assert_eq!(paused2.updated_at, paused.updated_at);

    // Resume: status back to Enabled + next_fire_at recomputed from now.
    let before = Utc::now();
    let resumed = tools.resume(&task.id).await.expect("resume");
    assert!(matches!(resumed.status, ScheduledTaskStatus::Enabled));
    let new_next = resumed.next_fire_at.expect("recomputed");
    assert!(new_next >= original_next || new_next >= before);

    // Resume again is idempotent.
    let resumed2 = tools.resume(&task.id).await.expect("re-resume");
    assert!(matches!(resumed2.status, ScheduledTaskStatus::Enabled));
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_inserts_pending_run() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let task = tools
        .create(simple_task_input("triggerable", "0 * * * *"))
        .await
        .expect("create");
    let out = tools.trigger(&task.id, TriggerInput::default()).await.expect("trigger");
    assert!(!out.skipped);
    assert!(matches!(out.run.state, RunState::Pending));
    assert_eq!(out.run.scheduled_task_id, task.id);
    // Trigger origin recorded in metadata for audit.
    let meta = out.run.metadata_json.as_ref().expect("metadata populated");
    assert_eq!(
        meta.get("trigger_origin").and_then(|v| v.as_str()),
        Some("manager_tool")
    );

    // The run is observable via show_runs.
    let runs = tools.show_runs(&task.id, 10).await.expect("show_runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, out.run.id);
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_with_override_prompt_persists_extras() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let task = tools
        .create(simple_task_input("extras-test", "0 * * * *"))
        .await
        .expect("create");
    let payload = TriggerInput {
        override_prompt: Some("urgent: scan now".to_string()),
        labels: vec!["urgent".into(), "ops".into()],
    };
    let out = tools.trigger(&task.id, payload).await.expect("trigger");
    // The run's metadata_json carries the back-patched override_prompt_id.
    let meta = out.run.metadata_json.as_ref().expect("metadata populated");
    let extras_id = meta
        .get("override_prompt_id")
        .and_then(|v| v.as_str())
        .expect("override_prompt_id set");
    assert!(!extras_id.is_empty());
    let labels = meta.get("labels").and_then(|v| v.as_array()).expect("labels echoed");
    assert_eq!(labels.len(), 2);

    // The extras row is fetchable by run_id from the store.
    let store = ScheduledTasksStore::new(db.pool());
    let extras = store.get_run_extras(TENANT, &out.run.id).await.unwrap().expect("extras row");
    assert_eq!(extras.override_prompt.as_deref(), Some("urgent: scan now"));
    assert_eq!(extras.labels.len(), 2);
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_cancel_run_idempotent_on_terminal() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let task = tools
        .create(simple_task_input("cancelable", "0 * * * *"))
        .await
        .expect("create");
    let out = tools.trigger(&task.id, TriggerInput::default()).await.expect("trigger");

    // First cancel flips to Cancelled.
    let cancelled = tools.cancel_run(&task.id, &out.run.id).await.expect("cancel");
    assert!(matches!(cancelled.state, RunState::Cancelled));
    let ended_first = cancelled.ended_at.expect("ended_at set");

    // Second cancel on the now-terminal row returns the row unchanged
    // (idempotent).
    let again = tools.cancel_run(&task.id, &out.run.id).await.expect("re-cancel terminal");
    assert!(matches!(again.state, RunState::Cancelled));
    assert_eq!(again.ended_at, Some(ended_first));
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_forbid_inserts_skipped_when_in_flight() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    // Forbid policy.
    let mut input = simple_task_input("forbid-test", "0 * * * *");
    input.concurrency_policy = ConcurrencyPolicy::Forbid;
    let task = tools.create(input).await.expect("create");

    // First trigger lands as Pending.
    let first = tools.trigger(&task.id, TriggerInput::default()).await.expect("first trigger");
    assert!(!first.skipped);
    assert!(matches!(first.run.state, RunState::Pending));

    // Second trigger while first is still Pending → Skipped.
    let second = tools.trigger(&task.id, TriggerInput::default()).await.expect("second trigger");
    assert!(second.skipped);
    assert!(matches!(second.run.state, RunState::Skipped));
    assert_eq!(
        second.run.skipped_reason.as_deref(),
        Some("ConcurrencyForbid")
    );
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_replace_flips_in_flight_runs() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    // Replace policy.
    let mut input = simple_task_input("replace-test", "0 * * * *");
    input.concurrency_policy = ConcurrencyPolicy::Replace;
    let task = tools.create(input).await.expect("create");

    // First trigger.
    let first = tools.trigger(&task.id, TriggerInput::default()).await.expect("first trigger");
    assert!(!first.skipped);

    // Second trigger flips the first to Replaced.
    let second = tools.trigger(&task.id, TriggerInput::default()).await.expect("second trigger");
    assert!(!second.skipped);
    assert_eq!(second.replaced_run_ids, vec![first.run.id.clone()]);

    // The old run row is now Replaced.
    let runs = tools.show_runs(&task.id, 10).await.expect("show_runs");
    let prev = runs.iter().find(|r| r.id == first.run.id).expect("first row present");
    assert!(matches!(prev.state, RunState::Replaced));
    assert_eq!(prev.skipped_reason.as_deref(), Some("ConcurrencyReplace"));
}

/// A task whose previous fire was dispatched and whose downstream task runs.
struct RunningPreviousFire {
    task_id: String,
    /// The previous fire's run: `Running`, with the downstream task's id.
    run_id: String,
    downstream: DownstreamTask,
}

/// Fire task `task_id` once, as an earlier trigger did, and leave that run as
/// the Runner leaves a dispatched `task` fire's run while its downstream task
/// `downstream_task_id` (started in `server`) runs. The fire is made through
/// tools of its own, without server hooks, so it does not depend on the hooks
/// a test then triggers with.
async fn fire_and_leave_running(
    pool: &AnyPool,
    server: &FakeServer,
    task_id: &str,
    downstream_task_id: &str,
) -> RunningPreviousFire {
    let tools = ScheduledTaskTools::new(pool, TENANT.into());
    let previous = tools.trigger(task_id, TriggerInput::default()).await.expect("first trigger");
    assert_eq!(previous.run.state, RunState::Pending, "{previous:?}");
    let downstream = server.start(downstream_task_id);
    mark_running_with_task(pool, TENANT, &previous.run.id, downstream_task_id).await;
    RunningPreviousFire {
        task_id: task_id.to_string(),
        run_id: previous.run.id,
        downstream,
    }
}

/// Create a manual `Replace` task and leave its previous fire running, with
/// its downstream task `downstream_task_id` (see [`fire_and_leave_running`]).
async fn replace_task_with_running_previous_fire(
    pool: &AnyPool,
    server: &FakeServer,
    downstream_task_id: &str,
) -> RunningPreviousFire {
    let mut input = simple_task_input("replace-running", "0 * * * *");
    input.concurrency_policy = ConcurrencyPolicy::Replace;
    let task = ScheduledTaskTools::new(pool, TENANT.into())
        .create(input)
        .await
        .expect("create");
    fire_and_leave_running(pool, server, &task.id, downstream_task_id).await
}

/// Regression (issue 2026-11-08, "A manager-tool trigger under Replace leaves
/// the replaced run's task running"): under `Replace`, a trigger whose
/// previous run's downstream task is running cancels that task, through the
/// server hooks, as the REST trigger and the Runner's own `Replace` do
/// (`specs/Scheduled-Tasks.md` § "Concurrency policy", verification point 14).
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_replace_cancels_the_replaced_runs_running_task() {
    let mut log = FailureLog::new(
        "tools_integration",
        "tool_trigger_replace_cancels_the_replaced_runs_running_task",
    );
    let (db, _dir) = fresh_db().await;
    let server = FakeServer::new();
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into()).with_server_hooks(server.clone());
    let previous =
        replace_task_with_running_previous_fire(db.pool(), &server, "downstream-task-1").await;
    log.record(format_args!(
        "task {}: previous run {} Running with downstream-task-1",
        previous.task_id, previous.run_id
    ));

    let replacing = tools
        .trigger(&previous.task_id, TriggerInput::default())
        .await
        .expect("trigger");
    log.record(format_args!("the replacing trigger answered {replacing:?}"));
    log.record(format_args!("cancels: {:?}", server.cancels()));

    assert!(
        previous.downstream.stops().await,
        "the replaced run's downstream task is still running after the Replace trigger returned"
    );
    assert_eq!(
        server.cancels(),
        vec![(TENANT.to_string(), "downstream-task-1".to_string())],
        "the trigger must cancel the replaced run's task, once, in the task's organization"
    );
    assert_eq!(replacing.replaced_run_ids, vec![previous.run_id.clone()]);
    assert!(!replacing.skipped);
    assert_eq!(replacing.run.state, RunState::Pending);
    let store = ScheduledTasksStore::new(db.pool());
    let replaced = store.get_run(TENANT, &previous.run_id).await.unwrap().expect("previous run");
    assert_eq!(replaced.state, RunState::Replaced);
    assert_eq!(
        replaced.skipped_reason.as_deref(),
        Some("ConcurrencyReplace")
    );
}

/// Under `Replace` every in-flight run is replaced, but only a dispatched one
/// has a downstream task to cancel: a still-`Pending` run is replaced without
/// a cancel, and the dispatched run's task is cancelled once.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_replace_replaces_pending_and_running_runs_and_cancels_the_running_task() {
    let mut log = FailureLog::new(
        "tools_integration",
        "tool_trigger_replace_replaces_pending_and_running_runs_and_cancels_the_running_task",
    );
    let (db, _dir) = fresh_db().await;
    let server = FakeServer::new();
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into()).with_server_hooks(server.clone());
    // Under `Allow` two fires are in flight at once: the first dispatched,
    // with its task running, the second still `Pending`.
    let task = tools
        .create(simple_task_input("replace-mixed", "0 * * * *"))
        .await
        .expect("create");
    let running = fire_and_leave_running(db.pool(), &server, &task.id, "downstream-task-4").await;
    let pending = tools.trigger(&task.id, TriggerInput::default()).await.expect("second trigger");
    assert_eq!(pending.run.state, RunState::Pending);
    let switched = UpdateInput {
        concurrency_policy: Some(ConcurrencyPolicy::Replace),
        ..UpdateInput::default()
    };
    tools.update(&task.id, switched).await.expect("switch to Replace");

    let replacing = tools.trigger(&task.id, TriggerInput::default()).await.expect("trigger");
    log.record(format_args!("the replacing trigger answered {replacing:?}"));
    log.record(format_args!("cancels: {:?}", server.cancels()));

    assert!(
        running.downstream.stops().await,
        "the replaced dispatched run's downstream task is still running"
    );
    assert_eq!(
        server.cancels(),
        vec![(TENANT.to_string(), "downstream-task-4".to_string())],
        "only the dispatched run has a task to cancel"
    );
    let mut replaced_run_ids = replacing.replaced_run_ids.clone();
    replaced_run_ids.sort();
    let mut in_flight = vec![running.run_id.clone(), pending.run.id.clone()];
    in_flight.sort();
    assert_eq!(replaced_run_ids, in_flight);
    let store = ScheduledTasksStore::new(db.pool());
    for run_id in &in_flight {
        let run = store.get_run(TENANT, run_id).await.unwrap().expect("in-flight run");
        assert_eq!(run.state, RunState::Replaced, "{run:?}");
    }
    assert_eq!(replacing.run.state, RunState::Pending);
}

/// Without server hooks the tools cannot stop a replaced run's task, and
/// once the run is `Replaced` nothing else would. A `Replace` trigger that
/// would replace a run whose task is running is refused, and leaves the run
/// and the run history as they were.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_replace_without_server_hooks_refuses_and_changes_nothing() {
    let mut log = FailureLog::new(
        "tools_integration",
        "tool_trigger_replace_without_server_hooks_refuses_and_changes_nothing",
    );
    let (db, _dir) = fresh_db().await;
    // Only starts the downstream task: the tools under test have no hooks.
    let server = FakeServer::new();
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());
    let previous =
        replace_task_with_running_previous_fire(db.pool(), &server, "downstream-task-2").await;

    let refused = tools.trigger(&previous.task_id, TriggerInput::default()).await;
    log.record(format_args!("the replacing trigger answered {refused:?}"));

    match refused {
        Err(ToolError::Unsupported(detail)) => {
            assert!(detail.contains(&previous.run_id), "{detail}");
            assert!(detail.contains("downstream-task-2"), "{detail}");
        }
        other => panic!("a Replace trigger that cannot stop the replaced task: {other:?}"),
    }
    let runs = tools.show_runs(&previous.task_id, 10).await.expect("show_runs");
    log.record(format_args!("runs after the refusal: {runs:?}"));
    assert_eq!(runs.len(), 1, "the refused trigger must not queue a run");
    assert_eq!(runs[0].id, previous.run_id);
    assert_eq!(runs[0].state, RunState::Running);
    assert_eq!(runs[0].target_task_id.as_deref(), Some("downstream-task-2"));
}

/// A cancel the server refuses does not undo the replacement: the run stays
/// `Replaced` and the new run is queued, as in the REST trigger and the
/// Runner's own `Replace`, which log the refusal.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_replace_keeps_the_replacement_when_the_task_cancel_fails() {
    let mut log = FailureLog::new(
        "tools_integration",
        "tool_trigger_replace_keeps_the_replacement_when_the_task_cancel_fails",
    );
    let (db, _dir) = fresh_db().await;
    let server = FakeServer::refusing_cancels("the task surface is unavailable");
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into()).with_server_hooks(server.clone());
    let previous =
        replace_task_with_running_previous_fire(db.pool(), &server, "downstream-task-3").await;

    let replacing = tools
        .trigger(&previous.task_id, TriggerInput::default())
        .await
        .expect("a refused cancel must not fail the trigger");
    log.record(format_args!("the replacing trigger answered {replacing:?}"));

    assert_eq!(
        server.cancels(),
        vec![(TENANT.to_string(), "downstream-task-3".to_string())]
    );
    assert_eq!(replacing.replaced_run_ids, vec![previous.run_id.clone()]);
    assert_eq!(replacing.run.state, RunState::Pending);
    let store = ScheduledTasksStore::new(db.pool());
    let replaced = store.get_run(TENANT, &previous.run_id).await.unwrap().expect("previous run");
    assert_eq!(replaced.state, RunState::Replaced);
}

/// Insert a practice-owned `Replace` task, as reconciliation materializes the
/// `[[schedules]]` part `nightly` of the Extension `test-practice` for the
/// workspace `ws_test` (`specs/Scheduled-Tasks.md` § "Planned Changes:
/// Extension-Owned Schedules"), with the default `on_retire = "finish"`; its
/// id.
async fn create_owned_replace_task(pool: &AnyPool) -> String {
    let key = PracticeOwnerKey {
        extension: "test-practice".to_string(),
        part_kind: "schedule".to_string(),
        part_id: "nightly".to_string(),
        scope: InstantiationScope::Workspace {
            workspace_id: "ws_test".to_string(),
        },
    };
    let shape = simple_task_input("owned-shape", "0 * * * *");
    let now = Utc::now();
    let task = ScheduledTask {
        id: Uuid::now_v7().to_string(),
        org_id: TENANT.to_string(),
        name: key.reserved_name(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: shape.schedule,
        target: shape.target,
        concurrency_policy: ConcurrencyPolicy::Replace,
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
        workspace_uid: Some("ws_test".to_string()),
        repository_id: None,
        owner: Some(ScheduledTaskOwner {
            key,
            extension_title: None,
            on_retire: OnRetire::Finish,
            controls: BTreeMap::new(),
            error: None,
        }),
        retired_at: None,
    };
    ScheduledTasksStore::new(pool)
        .create_task(&task)
        .await
        .expect("insert the owned task");
    task.id
}

/// The skipped `Replace` trigger of a practice-owned task whose previous
/// fire's downstream task runs: the owner check comes first, as in the REST
/// trigger, so the trigger is recorded `Skipped` with `reason` and the
/// previous run, which `on_retire = "finish"` lets finish, is neither
/// replaced nor cancelled. The owner was retired first when `retire`; the
/// tools carry `server` as their hooks when `with_hooks`, and ask it about
/// the owner only then and only for a task that is not retired.
async fn assert_owned_replace_trigger_is_skipped(
    test_name: &str,
    server: Arc<FakeServer>,
    with_hooks: bool,
    retire: bool,
    reason: &str,
) {
    let mut log = FailureLog::new("tools_integration", test_name);
    let (db, _dir) = fresh_db().await;
    let task_id = create_owned_replace_task(db.pool()).await;
    let previous = fire_and_leave_running(db.pool(), &server, &task_id, "downstream-owned").await;
    let store = ScheduledTasksStore::new(db.pool());
    if retire {
        assert!(store.retire_task(TENANT, &task_id, Utc::now()).await.expect("retire"));
    }
    let mut tools = ScheduledTaskTools::new(db.pool(), TENANT.into());
    if with_hooks {
        tools = tools.with_server_hooks(server.clone());
    }

    let answer = tools.trigger(&task_id, TriggerInput::default()).await;
    log.record(format_args!("the trigger answered {answer:?}"));
    log.record(format_args!(
        "owner checks: {:?}; cancels: {:?}",
        server.owner_checks(),
        server.cancels()
    ));

    let skipped = answer.expect("a skipped trigger is answered with its Skipped run");
    assert!(skipped.skipped);
    assert_eq!(skipped.run.state, RunState::Skipped);
    assert_eq!(skipped.run.skipped_reason.as_deref(), Some(reason));
    assert_eq!(
        skipped.run.metadata_json,
        Some(json!({ "trigger_origin": "manager_tool" }))
    );
    assert!(skipped.replaced_run_ids.is_empty(), "{skipped:?}");
    assert!(
        server.cancels().is_empty(),
        "a skipped trigger must not cancel the previous run's task"
    );
    let expected_checks = if with_hooks && !retire {
        vec![task_id.clone()]
    } else {
        Vec::new()
    };
    assert_eq!(server.owner_checks(), expected_checks);
    let left = store.get_run(TENANT, &previous.run_id).await.unwrap().expect("previous run");
    assert_eq!(left.state, RunState::Running, "{left:?}");
    assert_eq!(left.target_task_id.as_deref(), Some("downstream-owned"));
    let runs = tools.show_runs(&task_id, 10).await.expect("show_runs");
    log.record(format_args!("runs: {runs:?}"));
    assert_eq!(runs.len(), 2, "the previous run and the skipped trigger");
}

/// A retired practice-owned task is not fired: a `Replace` trigger of it is
/// skipped (`OwnerNotEffective`) without asking the server about its owner,
/// and leaves its in-flight run to finish.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_replace_skips_a_retired_owned_task_and_leaves_its_run() {
    assert_owned_replace_trigger_is_skipped(
        "tool_trigger_replace_skips_a_retired_owned_task_and_leaves_its_run",
        FakeServer::new(),
        true,
        true,
        "OwnerNotEffective",
    )
    .await;
}

/// The retirement needs no server hooks: without them, a `Replace` trigger
/// of a retired owned task is skipped too, rather than refused for the task
/// it cannot cancel.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_replace_without_server_hooks_skips_a_retired_owned_task() {
    assert_owned_replace_trigger_is_skipped(
        "tool_trigger_replace_without_server_hooks_skips_a_retired_owned_task",
        FakeServer::new(),
        false,
        true,
        "OwnerNotEffective",
    )
    .await;
}

/// An owned task not yet retired, whose owner the server no longer finds
/// effective (its practice was just disabled), is skipped
/// (`OwnerNotEffective`) and its in-flight run left to finish.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_replace_skips_an_owned_task_whose_owner_is_not_effective() {
    assert_owned_replace_trigger_is_skipped(
        "tool_trigger_replace_skips_an_owned_task_whose_owner_is_not_effective",
        FakeServer::with_owner_not_effective(),
        true,
        false,
        "OwnerNotEffective",
    )
    .await;
}

/// An owner check the server cannot make skips the trigger
/// (`OwnerCheckFailed`): a trigger of a task whose practice may be off must
/// not cancel its in-flight run.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_replace_skips_an_owned_task_whose_owner_check_fails() {
    assert_owned_replace_trigger_is_skipped(
        "tool_trigger_replace_skips_an_owned_task_whose_owner_check_fails",
        FakeServer::with_failing_owner_check("the practice catalog is unavailable"),
        true,
        false,
        "OwnerCheckFailed",
    )
    .await;
}

/// An owned task whose owner is effective is replaced like a manual one:
/// the server is asked about the owner once, and the replaced run's task is
/// cancelled.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_trigger_replace_of_an_owned_task_whose_owner_is_effective_cancels_its_task() {
    let mut log = FailureLog::new(
        "tools_integration",
        "tool_trigger_replace_of_an_owned_task_whose_owner_is_effective_cancels_its_task",
    );
    let (db, _dir) = fresh_db().await;
    let server = FakeServer::new();
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into()).with_server_hooks(server.clone());
    let task_id = create_owned_replace_task(db.pool()).await;
    let previous = fire_and_leave_running(db.pool(), &server, &task_id, "downstream-task-6").await;

    let replacing = tools.trigger(&task_id, TriggerInput::default()).await.expect("trigger");
    log.record(format_args!("the replacing trigger answered {replacing:?}"));
    log.record(format_args!(
        "owner checks: {:?}; cancels: {:?}",
        server.owner_checks(),
        server.cancels()
    ));

    assert_eq!(server.owner_checks(), vec![task_id.clone()]);
    assert!(
        previous.downstream.stops().await,
        "the replaced run's downstream task is still running after the Replace trigger returned"
    );
    assert_eq!(
        server.cancels(),
        vec![(TENANT.to_string(), "downstream-task-6".to_string())]
    );
    assert!(!replacing.skipped);
    assert_eq!(replacing.replaced_run_ids, vec![previous.run_id.clone()]);
    assert_eq!(replacing.run.state, RunState::Pending);
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_update_schedule_recomputes_next_fire_at() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let task = tools
        .create(simple_task_input("updateable", "0 * * * *"))
        .await
        .expect("create");
    let _original_next = task.next_fire_at.expect("populated");

    // Switch from hourly cron to a 30-minute interval.
    let payload = UpdateInput {
        schedule: Some(ScheduleSpec {
            trigger: ScheduleTrigger::Interval {
                every_secs: 1800,
                anchor_at: None,
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        }),
        ..Default::default()
    };
    let updated = tools.update(&task.id, payload).await.expect("update");
    match updated.schedule.trigger {
        ScheduleTrigger::Interval { every_secs, .. } => assert_eq!(every_secs, 1800),
        other => panic!("expected interval, got {other:?}"),
    }
    // next_fire_at recomputed: must be within the new 30-minute step.
    let new_next = updated.next_fire_at.expect("populated");
    let now = Utc::now();
    assert!(new_next > now - ChronoDuration::seconds(1));
    assert!(new_next <= now + ChronoDuration::minutes(31));
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_list_filters_paused_status() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let a = tools.create(simple_task_input("a", "0 * * * *")).await.expect("create-a");
    let _b = tools.create(simple_task_input("b", "0 * * * *")).await.expect("create-b");
    let _ = tools.pause(&a.id).await.expect("pause-a");

    let all = tools.list(ListInput::default()).await.expect("list-all");
    assert_eq!(all.len(), 2);

    let only_paused = tools
        .list(ListInput {
            include_disabled: false,
            paused: Some(true),
        })
        .await
        .expect("list-paused");
    assert_eq!(only_paused.len(), 1);
    assert_eq!(only_paused[0].id, a.id);

    let not_paused = tools
        .list(ListInput {
            include_disabled: false,
            paused: Some(false),
        })
        .await
        .expect("list-not-paused");
    assert_eq!(not_paused.len(), 1);
    assert_eq!(not_paused[0].name, "b");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_delete_soft_deletes_task() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let task = tools.create(simple_task_input("doomed", "0 * * * *")).await.expect("create");

    tools.delete(&task.id).await.expect("delete");

    // Default list hides disabled rows.
    let all = tools.list(ListInput::default()).await.expect("list");
    assert!(all.is_empty());

    // include_disabled=true exposes the row.
    let all_with_disabled = tools
        .list(ListInput {
            include_disabled: true,
            paused: None,
        })
        .await
        .expect("list-all");
    assert_eq!(all_with_disabled.len(), 1);
    assert!(matches!(
        all_with_disabled[0].status,
        ScheduledTaskStatus::Disabled
    ));
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_show_unknown_id_returns_not_found() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());
    let err = tools.show("not-a-real-id").await.unwrap_err();
    assert!(matches!(err, ToolError::NotFound), "got {err:?}");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_pause_unknown_id_returns_not_found() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());
    let err = tools.pause("not-a-real-id").await.unwrap_err();
    assert!(matches!(err, ToolError::NotFound), "got {err:?}");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_create_rejects_empty_name() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());
    let mut input = simple_task_input("", "0 * * * *");
    input.name = "   ".to_string();
    let err = tools.create(input).await.unwrap_err();
    assert!(matches!(err, ToolError::InvalidInput(_)), "got {err:?}");
}

#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_with_wakeup_sends_signal_on_create() {
    let (db, _dir) = fresh_db().await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into()).with_wakeup(tx);

    let _ = tools.create(simple_task_input("wakey", "0 * * * *")).await.expect("create");
    // Wake-up signal should be queued.
    assert!(
        rx.try_recv().is_ok(),
        "wake-up signal expected after create"
    );
}
