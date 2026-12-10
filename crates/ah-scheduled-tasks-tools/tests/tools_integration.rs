// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the [`ScheduledTaskTools`] manager-agent
//! surface (Phase S.7).
//!
//! Each test gets its own on-disk SQLite database (per-test `tempfile`
//! path) per the S.1 convention -- never `:memory:`.

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{Database, PoolConfig, ScheduledTasksStore};
use ah_scheduled_tasks_tools::{
    CreateInput, ListInput, ScheduledTaskTools, ToolError, TriggerInput, UpdateInput,
};
use chrono::{Duration as ChronoDuration, Timelike, Utc};
use serde_json::json;
use serial_test::file_serial;
use tempfile::TempDir;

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

// =====================================================================
// Schedule validation parity with the REST surface
// (issues/2026-11-08-the-manager-scheduled-task-tools-accept-schedules-
// the-rest-surface-refuses.org)
// =====================================================================

/// `jitter_secs` one second above the host cap
/// (`ah_scheduled_tasks_parser::DEFAULT_JITTER_CAP_SECS`, 3600).
const OVER_CAP_JITTER_SECS: u32 = 3601;

/// A cron schedule whose timezone is not an IANA zone: it never
/// evaluates, so an enabled task carrying it would never fire.
fn unknown_timezone_schedule() -> ScheduleSpec {
    ScheduleSpec {
        trigger: ScheduleTrigger::Cron {
            expression: "0 * * * *".to_string(),
        },
        timezone: "Mars/Olympus_Mons".to_string(),
        jitter_secs: 0,
        natural_language_hint: None,
    }
}

/// An hourly cron schedule whose jitter exceeds the host cap.
fn over_cap_jitter_schedule() -> ScheduleSpec {
    ScheduleSpec {
        trigger: ScheduleTrigger::Cron {
            expression: "0 * * * *".to_string(),
        },
        timezone: "UTC".to_string(),
        jitter_secs: OVER_CAP_JITTER_SECS,
        natural_language_hint: None,
    }
}

/// The tenant's rows, soft-deleted ones included, read straight from
/// the store so a refused call that wrote anything is caught.
async fn stored_tasks(db: &Database) -> Vec<ah_domain_types::scheduled_task::ScheduledTask> {
    ScheduledTasksStore::new(db.pool())
        .list_tasks(TENANT, true)
        .await
        .expect("list stored tasks")
}

/// Spec § Jitter: implementations cap `jitter_secs` at the host limit
/// (default 3600). REST refuses 3601 with `scheduled_task_schedule_invalid`;
/// the tool performs the same operation in-process, so it refuses it too
/// and stores nothing.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_create_refuses_jitter_above_cap_and_stores_nothing() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let mut input = simple_task_input("over-cap-jitter", "0 * * * *");
    input.schedule = over_cap_jitter_schedule();
    let err = tools.create(input).await.unwrap_err();
    assert!(matches!(err, ToolError::Schedule(_)), "got {err:?}");
    assert!(
        stored_tasks(&db).await.is_empty(),
        "a refused create must store nothing"
    );
}

/// The cap itself is allowed: only jitter *above* it is refused.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_create_accepts_jitter_at_cap() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let mut input = simple_task_input("at-cap-jitter", "0 * * * *");
    input.schedule.jitter_secs = OVER_CAP_JITTER_SECS - 1;
    let task = tools.create(input).await.expect("jitter at the cap is allowed");
    assert!(
        task.next_fire_at.is_some(),
        "an enabled valid task gets a next fire"
    );
    assert_eq!(stored_tasks(&db).await.len(), 1);
}

/// Spec § Scheduled tasks (CRUD): a schedule that does not evaluate is
/// refused. Before the fix the tool stored it with `next_fire_at = None`:
/// an enabled task that never fires.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_create_refuses_unknown_timezone_and_stores_nothing() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let mut input = simple_task_input("unknown-tz", "0 * * * *");
    input.schedule = unknown_timezone_schedule();
    let err = tools.create(input).await.unwrap_err();
    assert!(matches!(err, ToolError::Schedule(_)), "got {err:?}");
    assert!(
        stored_tasks(&db).await.is_empty(),
        "a refused create must store nothing"
    );
}

/// A malformed cron expression does not evaluate either.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_create_refuses_malformed_cron_and_stores_nothing() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let err = tools
        .create(simple_task_input("bad-cron", "not a cron expression"))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Schedule(_)), "got {err:?}");
    assert!(
        stored_tasks(&db).await.is_empty(),
        "a refused create must store nothing"
    );
}

/// An `update` that sets a schedule REST would refuse is refused the same
/// way, and the stored row is left exactly as it was.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_update_refuses_invalid_schedule_and_leaves_row_unchanged() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    let task = tools.create(simple_task_input("stable", "0 * * * *")).await.expect("create");
    let before = stored_tasks(&db).await;
    assert_eq!(before.len(), 1);

    for (label, schedule) in [
        ("over-cap jitter", over_cap_jitter_schedule()),
        ("unknown timezone", unknown_timezone_schedule()),
    ] {
        let payload = UpdateInput {
            // Other fields in the same call must not be written either.
            name: Some(format!("renamed-{label}")),
            schedule: Some(schedule),
            ..Default::default()
        };
        let err = tools.update(&task.id, payload).await.unwrap_err();
        assert!(
            matches!(err, ToolError::Schedule(_)),
            "{label}: got {err:?}"
        );
        assert_eq!(
            stored_tasks(&db).await,
            before,
            "{label}: the stored row changed"
        );
    }
}

/// A status change on a stored task whose schedule does not evaluate
/// recomputes `next_fire_at` and is refused too, as REST's PATCH is:
/// resuming it would otherwise leave an enabled task that never fires.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_update_status_refuses_stored_unevaluable_schedule() {
    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    // Neither surface evaluates a paused task's schedule, and a build
    // before this fix stored unevaluable schedules outright: put such a
    // paused row in the store directly, bypassing the tool's validation.
    let created = tools
        .create({
            let mut input = simple_task_input("legacy-bad-tz", "0 * * * *");
            input.status = ScheduledTaskStatus::Paused;
            input
        })
        .await
        .expect("create paused");
    let store = ScheduledTasksStore::new(db.pool());
    let mut legacy = created.clone();
    legacy.schedule = unknown_timezone_schedule();
    store.update_task(&legacy).await.expect("store legacy row");
    let before = stored_tasks(&db).await;

    let err = tools
        .update(
            &created.id,
            UpdateInput {
                status: Some(ScheduledTaskStatus::Enabled),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Schedule(_)), "got {err:?}");
    assert_eq!(stored_tasks(&db).await, before, "the stored row changed");
}

/// A retired practice-owned task never fires: an `update` that recomputes
/// `next_fire_at` leaves it `None`, as REST's `computed_next_fire_at` does.
#[tokio::test]
#[file_serial(scheduled_tasks_tools)]
async fn tool_update_of_retired_task_keeps_next_fire_at_none() {
    use ah_domain_types::practice_owner::{InstantiationScope, PracticeOwnerKey};
    use ah_domain_types::scheduled_task::{OnRetire, ScheduledTaskOwner};

    let (db, _dir) = fresh_db().await;
    let tools = ScheduledTaskTools::new(db.pool(), TENANT.into());

    // Build a valid row with the tool, then store a practice-owned, retired
    // copy of it under its own id and name, as reconciliation would leave it.
    let template = tools.create(simple_task_input("template", "0 * * * *")).await.expect("create");
    let store = ScheduledTasksStore::new(db.pool());
    let mut owned = template.clone();
    owned.id = uuid::Uuid::now_v7().to_string();
    owned.name = "owned-retired".to_string();
    owned.owner = Some(ScheduledTaskOwner {
        key: PracticeOwnerKey {
            extension: "example-practice".to_string(),
            part_kind: "schedule".to_string(),
            part_id: "hourly".to_string(),
            scope: InstantiationScope::Workspace {
                workspace_id: "ws_01JTESTWORKSPACE0000000000".to_string(),
            },
        },
        extension_title: None,
        on_retire: OnRetire::Finish,
        controls: Default::default(),
        error: None,
    });
    owned.next_fire_at = None;
    owned.retired_at = Some(Utc::now());
    store.create_task(&owned).await.expect("store retired owned row");

    let updated = tools
        .update(
            &owned.id,
            UpdateInput {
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
            },
        )
        .await
        .expect("update retired task");
    assert_eq!(
        updated.next_fire_at, None,
        "a retired task must not be re-armed"
    );
    let stored = store.get_task(TENANT, &owned.id).await.unwrap().expect("row");
    assert_eq!(stored.next_fire_at, None);
}
