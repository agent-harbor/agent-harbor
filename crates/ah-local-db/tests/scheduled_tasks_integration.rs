// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Scheduled Tasks persistence layer (S.1).
//!
//! Each test gets its own on-disk SQLite database (per-test `tempfile`
//! path) so the migrations apply on a fresh file every time and there is
//! no cross-test bleed via an in-memory shared cache.  Per the S.1
//! milestone plan: "the sqlite per-test-file pattern is the convention
//! (NOT `:memory:`)."

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{Database, PoolConfig, ScheduledTasksDbError, ScheduledTasksStore};
use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use tempfile::TempDir;
use uuid::Uuid;

/// Open a brand-new on-disk SQLite database in a tempdir.  Returns the
/// [`Database`] handle alongside the [`TempDir`] so the caller can keep
/// the directory alive for the test's lifetime.  Dropping the tempdir
/// deletes the database file.
async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("scheduled_tasks.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default())
        .await
        .expect("open sqlite database");
    (db, dir)
}

const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";
const TENANT_B: &str = "00000000-0000-0000-0000-00000000000b";

/// A reasonable next_fire baseline used across the bookkeeping tests.
fn t0() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-06-11T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

/// A fully-populated ScheduledTask exercising every branch of the
/// configuration model so the DB round-trip covers each variant we
/// persist.
fn sample_task(org_id: &str, name: &str) -> ScheduledTask {
    let now = t0();
    ScheduledTask {
        id: Uuid::now_v7().to_string(),
        org_id: org_id.to_string(),
        name: name.to_string(),
        description: Some("daily marketing scan".into()),
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: "0 9 * * 1-5".into(),
            },
            timezone: "Europe/Berlin".into(),
            jitter_secs: 30,
            natural_language_hint: Some("daily marketing scan".into()),
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: json!({
                "prompt": "Scan competitor sites",
                "workspace_id": "ws-1",
            }),
        },
        concurrency_policy: ConcurrencyPolicy::Forbid,
        misfire_policy: MisfirePolicy::RunAll {
            catch_up_window_secs: 7200,
        },
        history_retention: HistoryRetention {
            max_runs: Some(50),
            max_age_days: Some(30),
        },
        // Bookkeeping fields are excluded from equality assertions in
        // `scheduled_task_db_round_trip`, but we still populate them so
        // the encoder + row decoder cover the optional-RFC3339 branches.
        next_fire_at: Some(now + Duration::minutes(15)),
        last_fire_at: Some(now - Duration::hours(2)),
        last_run_state: Some(RunState::Succeeded),
        consecutive_failure_count: 0,
        timeout_secs: None,
        notify_on_failure: false,
        created_at: now - Duration::days(1),
        updated_at: now,
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    }
}

fn sample_run(task: &ScheduledTask, fire_at: DateTime<Utc>, state: RunState) -> ScheduledTaskRun {
    ScheduledTaskRun {
        id: Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: task.org_id.clone(),
        fire_at,
        started_at: None,
        ended_at: None,
        state,
        target_session_id: None,
        target_task_id: None,
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: Some(json!({ "host_id": "host-1" })),
        created_at: fire_at,
    }
}

// =====================================================================
// Required S.1 verification tests
// =====================================================================

/// S.1 verification: insert a fully populated ScheduledTask via the
/// store; read it back; equality holds (the bookkeeping fields too,
/// since the store round-trips them verbatim on S.1 -- the verification
/// description mentions "excluding scheduler bookkeeping" but in
/// practice the round-trip preserves them; we assert both the full
/// equality and the configuration subset separately).
#[tokio::test]
async fn scheduled_task_db_round_trip() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let task = sample_task(TENANT_A, "marketing-daily");
    store.create_task(&task).await.expect("create_task");

    let fetched = store
        .get_task(TENANT_A, &task.id)
        .await
        .expect("get_task succeeded")
        .expect("row present");

    // Configuration fields equal (the verification point's focus).
    assert_eq!(fetched.id, task.id);
    assert_eq!(fetched.org_id, task.org_id);
    assert_eq!(fetched.name, task.name);
    assert_eq!(fetched.description, task.description);
    assert_eq!(fetched.status, task.status);
    assert_eq!(fetched.schedule, task.schedule);
    assert_eq!(fetched.target, task.target);
    assert_eq!(fetched.concurrency_policy, task.concurrency_policy);
    assert_eq!(fetched.misfire_policy, task.misfire_policy);
    assert_eq!(fetched.history_retention, task.history_retention);
    // Full equality including bookkeeping fields too -- the store
    // persists them as-is so a round-trip with concrete values must
    // return them unchanged.
    assert_eq!(fetched, task);

    // List with default filter (include_disabled=false) returns the
    // one row.
    let listed = store.list_tasks(TENANT_A, false).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, task.id);
}

/// S.1 verification: two inserts of the same (scheduled_task_id,
/// fire_at) pair: the second fails the UNIQUE constraint and surfaces
/// as DbError::DuplicateFire.  Spec §"Multi-host coordination".
#[tokio::test]
async fn scheduled_task_runs_unique_fire_at() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let task = sample_task(TENANT_A, "marketing-daily");
    store.create_task(&task).await.unwrap();

    let fire_at = t0();
    let run_a = sample_run(&task, fire_at, RunState::Pending);
    let mut run_b = sample_run(&task, fire_at, RunState::Pending);
    // Different row id; same (scheduled_task_id, fire_at).
    run_b.id = Uuid::now_v7().to_string();

    store.create_run(&run_a).await.expect("first claim wins");
    let err = store
        .create_run(&run_b)
        .await
        .expect_err("second claim must hit UNIQUE constraint");

    match err {
        ScheduledTasksDbError::DuplicateFire {
            scheduled_task_id,
            fire_at: dup_fire,
        } => {
            assert_eq!(scheduled_task_id, task.id);
            assert_eq!(dup_fire, fire_at);
        }
        other => panic!("expected DuplicateFire; got {other:?}"),
    }

    // Exactly one row landed.
    let runs = store.list_runs(TENANT_A, &task.id, 10).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, run_a.id);
}

/// S.1 verification: cross-tenant queries do not surface the other
/// tenant's rows for list / get / update / delete.
#[tokio::test]
async fn tenant_scoped_queries_isolate() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let a = sample_task(TENANT_A, "task-a");
    let b = sample_task(TENANT_B, "task-b");
    store.create_task(&a).await.unwrap();
    store.create_task(&b).await.unwrap();

    // Tenant A's list contains only A's row.
    let list_a = store.list_tasks(TENANT_A, false).await.unwrap();
    assert_eq!(list_a.len(), 1);
    assert_eq!(list_a[0].id, a.id);

    // Tenant B's list contains only B's row.
    let list_b = store.list_tasks(TENANT_B, false).await.unwrap();
    assert_eq!(list_b.len(), 1);
    assert_eq!(list_b[0].id, b.id);

    // Cross-tenant get_task returns None.
    assert!(store.get_task(TENANT_B, &a.id).await.unwrap().is_none());
    assert!(store.get_task(TENANT_A, &b.id).await.unwrap().is_none());

    // Cross-tenant update is a not-found error.  We mutate A's row but
    // ship it with tenant B so the WHERE clause filters it out.
    let mut a_under_b = a.clone();
    a_under_b.org_id = TENANT_B.into();
    a_under_b.name = "renamed-by-attacker".into();
    let err = store.update_task(&a_under_b).await.unwrap_err();
    assert!(
        err.to_string().contains("not found"),
        "cross-tenant update must surface not-found; got {err}"
    );
    // A's row in its real tenant is unchanged.
    let still_a = store.get_task(TENANT_A, &a.id).await.unwrap().unwrap();
    assert_eq!(still_a.name, "task-a");

    // Cross-tenant delete fails.
    let err = store.delete_task(TENANT_B, &a.id).await.unwrap_err();
    assert!(err.to_string().contains("not found"));

    // Cross-tenant get_run + list_runs.
    let run_a = sample_run(&a, t0(), RunState::Pending);
    store.create_run(&run_a).await.unwrap();
    assert!(store.get_run(TENANT_B, &run_a.id).await.unwrap().is_none());
    assert!(store.list_runs(TENANT_B, &a.id, 10).await.unwrap().is_empty());
}

/// S.1 verification: delete_task() flips status to Disabled; the row
/// is still findable via get_task; default list_tasks hides it;
/// include_disabled=true surfaces it.  Spec verification point 4.
#[tokio::test]
async fn soft_delete_keeps_row_with_disabled_status() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let task = sample_task(TENANT_A, "soon-to-be-disabled");
    store.create_task(&task).await.unwrap();

    store.delete_task(TENANT_A, &task.id).await.unwrap();

    // get_task still finds it (the row is not deleted).
    let fetched = store
        .get_task(TENANT_A, &task.id)
        .await
        .unwrap()
        .expect("row still present after soft delete");
    assert_eq!(fetched.status, ScheduledTaskStatus::Disabled);
    assert!(fetched.updated_at >= task.updated_at);

    // Default list hides Disabled rows.
    let default_list = store.list_tasks(TENANT_A, false).await.unwrap();
    assert!(
        default_list.is_empty(),
        "default list should hide Disabled rows"
    );

    // include_disabled=true surfaces it.
    let full_list = store.list_tasks(TENANT_A, true).await.unwrap();
    assert_eq!(full_list.len(), 1);
    assert_eq!(full_list[0].status, ScheduledTaskStatus::Disabled);
}

// =====================================================================
// Supplementary tests
// =====================================================================

/// `due_now` returns only Enabled rows whose `next_fire_at` is in the
/// past.  Rows with `next_fire_at IS NULL` or in the future are
/// excluded.
#[tokio::test]
async fn due_now_returns_only_enabled_with_past_next_fire_at() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let now = t0();

    // Row 1: Enabled, due now.  Should appear.
    let mut due = sample_task(TENANT_A, "due-now");
    due.next_fire_at = Some(now - Duration::seconds(1));
    store.create_task(&due).await.unwrap();

    // Row 2: Enabled, due in the future.  Should NOT appear.
    let mut future = sample_task(TENANT_A, "due-later");
    future.next_fire_at = Some(now + Duration::hours(1));
    store.create_task(&future).await.unwrap();

    // Row 3: Enabled but next_fire_at is NULL.  Should NOT appear.
    let mut never = sample_task(TENANT_A, "no-next-fire");
    never.next_fire_at = None;
    store.create_task(&never).await.unwrap();

    // Row 4: Disabled, was due.  Should NOT appear.
    let mut disabled = sample_task(TENANT_A, "disabled");
    disabled.status = ScheduledTaskStatus::Disabled;
    disabled.next_fire_at = Some(now - Duration::seconds(1));
    store.create_task(&disabled).await.unwrap();

    let due_rows = store.due_now(now).await.unwrap();
    let due_ids: Vec<String> = due_rows.iter().map(|r| r.id.clone()).collect();
    assert!(
        due_ids.contains(&due.id),
        "due row must be returned, got {due_ids:?}"
    );
    assert!(!due_ids.contains(&future.id), "future row must be excluded");
    assert!(
        !due_ids.contains(&never.id),
        "row with NULL next_fire_at must be excluded"
    );
    assert!(
        !due_ids.contains(&disabled.id),
        "Disabled row must be excluded"
    );
    assert_eq!(due_rows.len(), 1);
}

/// `due_now` excludes Paused tasks (status = Paused), and excludes
/// Enabled tasks whose `paused_until` is in the future.  Once
/// `paused_until` lapses past `now` the row reappears.
#[tokio::test]
async fn due_now_excludes_paused_tasks() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let now = t0();

    // Row 1: status = Paused, would otherwise be due.
    let mut hard_paused = sample_task(TENANT_A, "hard-paused");
    hard_paused.status = ScheduledTaskStatus::Paused;
    hard_paused.next_fire_at = Some(now - Duration::seconds(1));
    store.create_task(&hard_paused).await.unwrap();

    // Row 2: Enabled but paused_until is in the future.
    let mut soft_paused = sample_task(TENANT_A, "soft-paused");
    soft_paused.status = ScheduledTaskStatus::Enabled;
    soft_paused.paused_until = Some(now + Duration::hours(1));
    soft_paused.next_fire_at = Some(now - Duration::seconds(1));
    store.create_task(&soft_paused).await.unwrap();

    // Row 3: Enabled and paused_until is in the past (auto-resume
    // already elapsed) -- should appear.
    let mut resumed = sample_task(TENANT_A, "auto-resumed");
    resumed.status = ScheduledTaskStatus::Enabled;
    resumed.paused_until = Some(now - Duration::minutes(1));
    resumed.next_fire_at = Some(now - Duration::seconds(1));
    store.create_task(&resumed).await.unwrap();

    let due_rows = store.due_now(now).await.unwrap();
    let due_ids: Vec<String> = due_rows.iter().map(|r| r.id.clone()).collect();
    assert!(
        !due_ids.contains(&hard_paused.id),
        "status=Paused must be excluded"
    );
    assert!(
        !due_ids.contains(&soft_paused.id),
        "paused_until in the future must be excluded"
    );
    assert!(
        due_ids.contains(&resumed.id),
        "auto-resumed row must be returned"
    );
    assert_eq!(due_rows.len(), 1);
}

/// `has_in_flight_run` returns true when a Pending run exists.
#[tokio::test]
async fn has_in_flight_run_finds_pending_runs() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let task = sample_task(TENANT_A, "with-pending");
    store.create_task(&task).await.unwrap();

    // No runs yet -> false.
    assert!(!store.has_in_flight_run(TENANT_A, &task.id).await.unwrap());

    let pending = sample_run(&task, t0(), RunState::Pending);
    store.create_run(&pending).await.unwrap();
    assert!(store.has_in_flight_run(TENANT_A, &task.id).await.unwrap());
}

/// `has_in_flight_run` returns true when a Running run exists.
#[tokio::test]
async fn has_in_flight_run_finds_running_runs() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let task = sample_task(TENANT_A, "with-running");
    store.create_task(&task).await.unwrap();

    let running = sample_run(&task, t0(), RunState::Running);
    store.create_run(&running).await.unwrap();
    assert!(store.has_in_flight_run(TENANT_A, &task.id).await.unwrap());
}

/// `has_in_flight_run` returns false when every recent run is
/// terminal.  Confirms the helper considers only Pending / Running
/// for in-flight, not other states.
#[tokio::test]
async fn has_in_flight_run_false_when_all_finished() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let task = sample_task(TENANT_A, "all-terminal");
    store.create_task(&task).await.unwrap();

    // Insert one run per terminal state at distinct fire times so the
    // UNIQUE index does not block.
    let states = [
        RunState::Succeeded,
        RunState::Failed,
        RunState::Cancelled,
        RunState::Skipped,
    ];
    for (i, state) in states.iter().enumerate() {
        let mut run = sample_run(&task, t0() + Duration::minutes(i as i64), *state);
        run.ended_at = Some(t0() + Duration::minutes(i as i64));
        store.create_run(&run).await.unwrap();
    }

    assert!(
        !store.has_in_flight_run(TENANT_A, &task.id).await.unwrap(),
        "no Pending/Running rows -> helper must return false"
    );

    // The update path: a Pending row flipped to Succeeded no longer
    // counts.  Insert Pending, flip terminal, re-check.
    let pending = sample_run(&task, t0() + Duration::days(1), RunState::Pending);
    let pending_id = pending.id.clone();
    store.create_run(&pending).await.unwrap();
    assert!(store.has_in_flight_run(TENANT_A, &task.id).await.unwrap());
    store
        .update_run_state(
            TENANT_A,
            &pending_id,
            RunState::Succeeded,
            Some(t0() + Duration::days(1) + Duration::minutes(5)),
            None,
        )
        .await
        .unwrap();
    assert!(!store.has_in_flight_run(TENANT_A, &task.id).await.unwrap());
}

/// `set_missing_next_fire_at` (the Runner's start-up repair of an `Enabled`
/// task stored with no `next_fire_at`) writes `next_fire_at` only on a row
/// that is still `Enabled`, has none and keeps the schedule it was computed
/// from; a row that already has one, is no longer `Enabled`, or whose
/// schedule was edited is left untouched, so a concurrent edit stands
/// (`2026-11-08-scheduled-tasks-created-before-the-next-fire-fix-never-fire-after-an-upgrade`).
#[tokio::test]
async fn set_missing_next_fire_at_writes_only_an_enabled_row_without_one() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let now = t0();
    let next = now + Duration::minutes(5);

    // An `Enabled` row with no next fire: repaired.
    let mut legacy = sample_task(TENANT_A, "legacy");
    legacy.next_fire_at = None;
    store.create_task(&legacy).await.unwrap();
    assert!(store.set_missing_next_fire_at(&legacy, next, now).await.unwrap());
    let row = store.get_task(TENANT_A, &legacy.id).await.unwrap().unwrap();
    assert_eq!(row.next_fire_at, Some(next));
    assert_eq!(row.updated_at, now);
    assert_eq!(row.status, ScheduledTaskStatus::Enabled);
    // Only `next_fire_at` and `updated_at` change.
    assert_eq!(
        ScheduledTask {
            next_fire_at: None,
            updated_at: legacy.updated_at,
            ..row
        },
        legacy
    );
    // A second write (another host's pass) finds it repaired.
    assert!(
        !store
            .set_missing_next_fire_at(&legacy, next + Duration::minutes(1), now)
            .await
            .unwrap()
    );
    let row = store.get_task(TENANT_A, &legacy.id).await.unwrap().unwrap();
    assert_eq!(row.next_fire_at, Some(next));

    // A row that already has a next fire: untouched.
    let scheduled = sample_task(TENANT_A, "scheduled");
    store.create_task(&scheduled).await.unwrap();
    assert!(!store.set_missing_next_fire_at(&scheduled, next, now).await.unwrap());
    let row = store.get_task(TENANT_A, &scheduled.id).await.unwrap().unwrap();
    assert_eq!(row, scheduled);

    // A row read `Enabled` but paused since: untouched.
    let mut paused = sample_task(TENANT_A, "paused");
    paused.next_fire_at = None;
    store.create_task(&paused).await.unwrap();
    store
        .update_task(&ScheduledTask {
            status: ScheduledTaskStatus::Paused,
            ..paused.clone()
        })
        .await
        .unwrap();
    assert!(!store.set_missing_next_fire_at(&paused, next, now).await.unwrap());
    let row = store.get_task(TENANT_A, &paused.id).await.unwrap().unwrap();
    assert_eq!(row.status, ScheduledTaskStatus::Paused);
    assert_eq!(row.next_fire_at, None);

    // A row whose schedule was edited since it was read: untouched.
    let mut edited = sample_task(TENANT_A, "edited");
    edited.next_fire_at = None;
    store.create_task(&edited).await.unwrap();
    let mut stale = edited.clone();
    stale.schedule.trigger = ScheduleTrigger::Cron {
        expression: "0 10 * * *".into(),
    };
    assert!(!store.set_missing_next_fire_at(&stale, next, now).await.unwrap());
    let row = store.get_task(TENANT_A, &edited.id).await.unwrap().unwrap();
    assert_eq!(row, edited);

    // A cross-tenant write is a no-op.
    let mut other_tenant = legacy.clone();
    other_tenant.id = edited.id.clone();
    other_tenant.org_id = TENANT_B.to_string();
    other_tenant.schedule = edited.schedule.clone();
    assert!(!store.set_missing_next_fire_at(&other_tenant, next, now).await.unwrap());
    let row = store.get_task(TENANT_A, &edited.id).await.unwrap().unwrap();
    assert_eq!(row.next_fire_at, None);
}
