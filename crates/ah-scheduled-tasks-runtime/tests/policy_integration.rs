// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Scheduled Tasks runtime's S.5 policy
//! enforcement: concurrency policy, misfire reconciler, and the
//! history-retention reaper.
//!
//! Each test boots a fresh per-test SQLite tempfile (NOT `:memory:`)
//! and drives the [`Runner`] with [`StubClock`] + [`StubFireDispatcher`]
//! so each assertion can step time deterministically.

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{Database, PoolConfig, ScheduledTasksStore};
use ah_scheduled_tasks_runtime::{
    HistoryReaperStats, Runner, RunnerConfig, reap_history,
    stubs::{StubClock, StubFireDispatcher},
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::json;
use serial_test::file_serial;
use std::time::Duration as StdDuration;
use tempfile::TempDir;
use uuid::Uuid;

const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";

async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("scheduled_tasks.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default())
        .await
        .expect("open sqlite database");
    (db, dir)
}

fn t0() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-06-11T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn task_with(name: &str, policy: ConcurrencyPolicy, next_fire_at: DateTime<Utc>) -> ScheduledTask {
    ScheduledTask {
        id: Uuid::now_v7().to_string(),
        org_id: TENANT_A.to_string(),
        name: name.to_string(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            // 60 s interval keeps recompute fast even when the test
            // advances the clock by hours.
            trigger: ScheduleTrigger::Interval {
                every_secs: 60,
                anchor_at: None,
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: json!({ "prompt": "test", "workspace_id": "ws-test" }),
        },
        concurrency_policy: policy,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        next_fire_at: Some(next_fire_at),
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: None,
        notify_on_failure: false,
        created_at: t0(),
        updated_at: t0(),
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    }
}

fn fast_poll_config() -> RunnerConfig {
    RunnerConfig {
        poll_interval: StdDuration::from_millis(50),
        log_tag: Some("policy-test".to_string()),
        // Policy enforcement tests don't exercise misfire reconcile
        // unless a test opts in; keep the reconciler disabled here.
        misfire_lateness_threshold_secs: None,
        ..RunnerConfig::default()
    }
}

async fn wait_until<F>(timeout: StdDuration, mut cond: F)
where
    F: FnMut() -> bool,
{
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if cond() {
            return;
        }
        tokio::time::sleep(StdDuration::from_millis(5)).await;
    }
    panic!("condition never became true within {timeout:?}");
}

async fn wait_until_async<F, Fut>(timeout: StdDuration, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if cond().await {
            return;
        }
        tokio::time::sleep(StdDuration::from_millis(5)).await;
    }
    panic!("condition never became true within {timeout:?}");
}

// =====================================================================
// Concurrency-policy enforcement
// =====================================================================

/// S.5 verification 12: Allow policy permits two consecutive fires to
/// dispatch concurrently; both run rows exist in the store.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn concurrency_allow_permits_overlapping_runs() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    // 1-second cadence so two fires land in quick succession.
    let mut task = task_with(
        "allow-overlap",
        ConcurrencyPolicy::Allow,
        t0() + ChronoDuration::seconds(1),
    );
    task.schedule.trigger = ScheduleTrigger::Interval {
        every_secs: 1,
        anchor_at: None,
    };
    store.create_task(&task).await.expect("create_task");

    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    let (runner, handle) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        fast_poll_config(),
    );
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    // Advance past the first two fires.
    clock.advance(ChronoDuration::seconds(3));
    wait_until(StdDuration::from_secs(5), || dispatcher.count() >= 2).await;

    // Both runs landed in the store.
    let runs = store.list_runs(TENANT_A, &task.id, 10).await.unwrap();
    assert!(
        runs.len() >= 2,
        "Allow policy should land at least 2 runs; got {} runs: {runs:?}",
        runs.len()
    );

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// S.5 verification 13: Forbid policy skips a fire while a previous
/// run is still in flight; the skipped row carries
/// `skipped_reason = "ConcurrencyForbid"` and the dispatcher is not
/// called for the second fire.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn concurrency_forbid_skips_when_previous_inflight() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    // Build the task with Forbid; the fire time lands shortly after
    // t0.
    let mut task = task_with(
        "forbid-skip",
        ConcurrencyPolicy::Forbid,
        t0() + ChronoDuration::seconds(1),
    );
    task.schedule.trigger = ScheduleTrigger::Interval {
        every_secs: 1,
        anchor_at: None,
    };
    store.create_task(&task).await.expect("create_task");

    // Seed an existing Running row so the Forbid path triggers
    // immediately on the very first poll.  This bypasses the
    // race-condition where the dispatcher might be quick enough
    // for the second fire to find the first run already terminal.
    let stub_run = ScheduledTaskRun {
        id: Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: TENANT_A.to_string(),
        fire_at: t0() - ChronoDuration::seconds(10),
        started_at: Some(t0() - ChronoDuration::seconds(10)),
        ended_at: None,
        state: RunState::Running,
        target_session_id: None,
        target_task_id: Some("seed-task-id".to_string()),
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: t0() - ChronoDuration::seconds(10),
    };
    store.create_run(&stub_run).await.expect("seed run");

    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    let (runner, handle) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        fast_poll_config(),
    );
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    clock.advance(ChronoDuration::seconds(2));
    // Wait for the Forbid path to record the Skipped row.
    wait_until_async(StdDuration::from_secs(5), || async {
        store
            .list_runs(TENANT_A, &task.id, 10)
            .await
            .map(|rs| rs.iter().any(|r| r.state == RunState::Skipped))
            .unwrap_or(false)
    })
    .await;

    let runs = store.list_runs(TENANT_A, &task.id, 10).await.unwrap();
    let skipped: Vec<_> = runs.iter().filter(|r| r.state == RunState::Skipped).collect();
    assert!(
        !skipped.is_empty(),
        "expected at least one Skipped row; got {runs:?}"
    );
    for r in &skipped {
        assert_eq!(r.skipped_reason.as_deref(), Some("ConcurrencyForbid"));
        assert!(r.target_task_id.is_none());
    }
    // The dispatcher was not called: the seed run is Running but the
    // stub never saw it (we created it directly via the store).
    assert_eq!(
        dispatcher.count(),
        0,
        "Forbid should not dispatch the second fire; got {} dispatches",
        dispatcher.count(),
    );

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// S.5 verification 14: Replace policy cancels in-flight runs before
/// dispatching a fresh fire.  The older run row flips to `Replaced`
/// and the dispatcher's `cancel` method is invoked with the prior
/// target_task_id.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn concurrency_replace_cancels_inflight() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let mut task = task_with(
        "replace-cancel",
        ConcurrencyPolicy::Replace,
        t0() + ChronoDuration::seconds(1),
    );
    task.schedule.trigger = ScheduleTrigger::Interval {
        every_secs: 1,
        anchor_at: None,
    };
    store.create_task(&task).await.expect("create_task");

    // Seed an in-flight Running row with a downstream target_task_id
    // so the Replace path has something concrete to cancel.
    let in_flight_id = Uuid::now_v7().to_string();
    let in_flight = ScheduledTaskRun {
        id: in_flight_id.clone(),
        scheduled_task_id: task.id.clone(),
        org_id: TENANT_A.to_string(),
        fire_at: t0() - ChronoDuration::seconds(30),
        started_at: Some(t0() - ChronoDuration::seconds(30)),
        ended_at: None,
        state: RunState::Running,
        target_session_id: None,
        target_task_id: Some("downstream-abc".to_string()),
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: t0() - ChronoDuration::seconds(30),
    };
    store.create_run(&in_flight).await.expect("seed run");

    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    let (runner, handle) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        fast_poll_config(),
    );
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    clock.advance(ChronoDuration::seconds(2));
    // Wait for the dispatcher to be called and the seed row to be
    // flipped to Replaced.
    wait_until(StdDuration::from_secs(5), || dispatcher.count() >= 1).await;
    wait_until_async(StdDuration::from_secs(5), || async {
        store
            .get_run(TENANT_A, &in_flight_id)
            .await
            .map(|r| r.is_some_and(|r| r.state == RunState::Replaced))
            .unwrap_or(false)
    })
    .await;

    // Old run flipped to Replaced + skipped_reason.
    let old = store.get_run(TENANT_A, &in_flight_id).await.unwrap().unwrap();
    assert_eq!(old.state, RunState::Replaced);
    assert_eq!(old.skipped_reason.as_deref(), Some("ConcurrencyReplace"));
    // Dispatcher.cancel was called with the downstream id.
    let cancelled = dispatcher.cancelled_snapshot();
    assert!(
        cancelled.iter().any(|c| c.as_deref() == Some("downstream-abc")),
        "dispatcher.cancel should have been called with downstream-abc; got {cancelled:?}",
    );
    // A new run row exists in Succeeded or Running.
    let runs = store.list_runs(TENANT_A, &task.id, 10).await.unwrap();
    assert!(
        runs.iter().any(|r| r.id != in_flight_id && r.state != RunState::Replaced),
        "a fresh run row should exist; got {runs:?}",
    );

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

// =====================================================================
// Misfire-policy enforcement
// =====================================================================

/// S.5 verification 15: Host downtime spans two missed fires; with
/// `MisfirePolicy::RunOnce`, exactly one catch-up run is dispatched
/// and the older missed fire is recorded as `Skipped(Misfire)`.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn misfire_runonce_one_catchup() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    // Hourly interval anchored at t0; next_fire_at = t0+1h.
    // Boot at t0+2h30m so we missed t0+1h and t0+2h.
    let anchor = t0();
    let mut task = task_with(
        "runonce-catchup",
        ConcurrencyPolicy::Allow,
        anchor + ChronoDuration::hours(1),
    );
    task.schedule.trigger = ScheduleTrigger::Interval {
        every_secs: 3600,
        anchor_at: Some(anchor),
    };
    task.misfire_policy = MisfirePolicy::RunOnce;
    store.create_task(&task).await.expect("create_task");

    let boot_at = anchor + ChronoDuration::hours(2) + ChronoDuration::minutes(30);
    let clock = StubClock::new(boot_at);
    let dispatcher = StubFireDispatcher::always_succeeds();
    let cfg = RunnerConfig {
        poll_interval: StdDuration::from_millis(50),
        log_tag: Some("misfire-runonce".to_string()),
        misfire_lateness_threshold_secs: Some(60),
        ..RunnerConfig::default()
    };
    let (runner, handle) = Runner::new(db.pool().clone(), clock.clone(), dispatcher.clone(), cfg);
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    // Give the reconciler + a few poll iterations time to land.
    // Expect: 1 Skipped(Misfire) (for the older missed fire t0+1h)
    // and 1 Pending → dispatched catch-up (for t0+2h).
    wait_until_async(StdDuration::from_secs(5), || async {
        let runs = store.list_runs(TENANT_A, &task.id, 20).await.unwrap_or_default();
        let skipped = runs
            .iter()
            .filter(|r| {
                r.state == RunState::Skipped && r.skipped_reason.as_deref() == Some("Misfire")
            })
            .count();
        let dispatched_catchup = runs
            .iter()
            .filter(|r| r.state == RunState::Succeeded || r.state == RunState::Running)
            .count();
        skipped >= 1 && dispatched_catchup >= 1 && dispatcher.count() >= 1
    })
    .await;

    let runs = store.list_runs(TENANT_A, &task.id, 20).await.unwrap();
    let skipped_misfire: Vec<_> = runs
        .iter()
        .filter(|r| r.state == RunState::Skipped && r.skipped_reason.as_deref() == Some("Misfire"))
        .collect();
    assert_eq!(
        skipped_misfire.len(),
        1,
        "RunOnce: expected exactly 1 Skipped(Misfire) row; got {} -- runs={runs:?}",
        skipped_misfire.len()
    );
    let dispatched_catchup: Vec<_> = runs
        .iter()
        .filter(|r| r.state == RunState::Succeeded || r.state == RunState::Running)
        .collect();
    assert_eq!(
        dispatched_catchup.len(),
        1,
        "RunOnce: expected exactly 1 catch-up dispatch; got {} -- runs={runs:?}",
        dispatched_catchup.len(),
    );
    assert_eq!(dispatcher.count(), 1, "dispatcher should fire exactly once");

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// S.5 verification 16: Same downtime with
/// `MisfirePolicy::RunAll { catch_up_window_secs: 7200 }` produces
/// two catch-up runs (both within the 2h window).
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn misfire_runall_catches_up_within_window() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let anchor = t0();
    let mut task = task_with(
        "runall-catchup",
        ConcurrencyPolicy::Allow,
        anchor + ChronoDuration::hours(1),
    );
    task.schedule.trigger = ScheduleTrigger::Interval {
        every_secs: 3600,
        anchor_at: Some(anchor),
    };
    task.misfire_policy = MisfirePolicy::RunAll {
        catch_up_window_secs: 7200,
    };
    store.create_task(&task).await.expect("create_task");

    let boot_at = anchor + ChronoDuration::hours(2) + ChronoDuration::minutes(30);
    let clock = StubClock::new(boot_at);
    let dispatcher = StubFireDispatcher::always_succeeds();
    let cfg = RunnerConfig {
        poll_interval: StdDuration::from_millis(50),
        log_tag: Some("misfire-runall".to_string()),
        misfire_lateness_threshold_secs: Some(60),
        ..RunnerConfig::default()
    };
    let (runner, handle) = Runner::new(db.pool().clone(), clock.clone(), dispatcher.clone(), cfg);
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    wait_until(StdDuration::from_secs(8), || dispatcher.count() >= 2).await;
    let runs = store.list_runs(TENANT_A, &task.id, 20).await.unwrap();
    let catchups: Vec<_> = runs
        .iter()
        .filter(|r| r.state == RunState::Succeeded || r.state == RunState::Running)
        .collect();
    assert!(
        catchups.len() >= 2,
        "RunAll within window should produce at least 2 catch-ups; got {} runs={runs:?}",
        catchups.len()
    );

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// S.5 verification 17: A missed fire older than
/// `catch_up_window_secs` is recorded as `Skipped(Misfire)` rather
/// than dispatched.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn misfire_runall_skips_outside_window() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let anchor = t0();
    let mut task = task_with(
        "runall-skip",
        ConcurrencyPolicy::Allow,
        anchor + ChronoDuration::hours(1),
    );
    task.schedule.trigger = ScheduleTrigger::Interval {
        every_secs: 3600,
        anchor_at: Some(anchor),
    };
    // 10-minute window: at boot t0+5h, all missed fires (t0+1h ..
    // t0+5h) fall WAY outside the window and should all be Skipped.
    task.misfire_policy = MisfirePolicy::RunAll {
        catch_up_window_secs: 600,
    };
    store.create_task(&task).await.expect("create_task");

    let boot_at = anchor + ChronoDuration::hours(5);
    let clock = StubClock::new(boot_at);
    let dispatcher = StubFireDispatcher::always_succeeds();
    let cfg = RunnerConfig {
        poll_interval: StdDuration::from_millis(50),
        log_tag: Some("misfire-skip".to_string()),
        misfire_lateness_threshold_secs: Some(60),
        ..RunnerConfig::default()
    };
    let (runner, handle) = Runner::new(db.pool().clone(), clock.clone(), dispatcher.clone(), cfg);
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    // Wait until at least one Skipped(Misfire) row lands.
    wait_until_async(StdDuration::from_secs(5), || async {
        store
            .list_runs(TENANT_A, &task.id, 20)
            .await
            .map(|rs| {
                rs.iter().any(|r| {
                    r.state == RunState::Skipped && r.skipped_reason.as_deref() == Some("Misfire")
                })
            })
            .unwrap_or(false)
    })
    .await;
    // Give the Runner a moment to confirm it isn't dispatching the
    // old fires.
    tokio::time::sleep(StdDuration::from_millis(300)).await;
    let runs = store.list_runs(TENANT_A, &task.id, 20).await.unwrap();
    let skipped_misfire: Vec<_> = runs
        .iter()
        .filter(|r| r.state == RunState::Skipped && r.skipped_reason.as_deref() == Some("Misfire"))
        .collect();
    assert!(
        skipped_misfire.len() >= 2,
        "expected multiple Skipped(Misfire) rows for fires outside the window; got {}",
        skipped_misfire.len(),
    );
    // The dispatcher must NOT have been called for any of the old
    // misfires (it may have dispatched a freshly-due fire after the
    // reconciler advanced next_fire_at, but that's a different fire
    // -- guarded by the misfire_lateness_threshold).  Confirm that
    // no Succeeded run row exists with a fire_at older than
    // (now - window).
    let window_start = boot_at - ChronoDuration::seconds(600);
    let bad: Vec<_> = runs
        .iter()
        .filter(|r| r.state == RunState::Succeeded && r.fire_at < window_start)
        .collect();
    assert!(
        bad.is_empty(),
        "no Succeeded run row should exist for a fire outside the catch-up window; got {bad:?}",
    );

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

// =====================================================================
// History-retention reaper
// =====================================================================

/// S.5 verification 18: max_runs = 5 keeps only the 5 most recent
/// Succeeded rows; older rows are deleted by the reaper.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn history_retention_prunes_old_succeeded() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let mut task = task_with(
        "retention-prune",
        ConcurrencyPolicy::Allow,
        t0() + ChronoDuration::hours(1),
    );
    task.history_retention = HistoryRetention {
        max_runs: Some(5),
        max_age_days: None,
    };
    store.create_task(&task).await.expect("create_task");

    // Seed 10 Succeeded rows with monotonically increasing fire_at +
    // created_at so the "newest first" ordering is unambiguous.
    let mut seeded_ids = Vec::new();
    for i in 0..10 {
        let at = t0() + ChronoDuration::seconds(i);
        let run = ScheduledTaskRun {
            id: Uuid::now_v7().to_string(),
            scheduled_task_id: task.id.clone(),
            org_id: TENANT_A.to_string(),
            fire_at: at,
            started_at: Some(at),
            ended_at: Some(at + ChronoDuration::seconds(1)),
            state: RunState::Succeeded,
            target_session_id: None,
            target_task_id: Some(format!("task-{i}")),
            error: None,
            skipped_reason: None,
            failure_reason: None,
            metadata_json: None,
            created_at: at,
        };
        store.create_run(&run).await.expect("seed run");
        seeded_ids.push((run.id, at));
    }

    // Sanity: all 10 are present.
    let before = store.list_runs(TENANT_A, &task.id, 20).await.unwrap();
    assert_eq!(before.len(), 10);

    // Run the reaper.
    let stats = reap_history(&store, TENANT_A, Utc::now()).await.expect("reap_history");
    assert_eq!(
        stats.deleted_succeeded, 5,
        "expected 5 Succeeded rows deleted; stats={stats:?}",
    );
    assert_eq!(stats.total_deleted(), 5);

    // Only the 5 most-recent rows remain.  list_runs orders by
    // fire_at DESC; the survivors must be the 5 highest fire_at
    // (i.e. seeded indices 5..10).
    let after = store.list_runs(TENANT_A, &task.id, 20).await.unwrap();
    assert_eq!(after.len(), 5);
    let survivors: std::collections::HashSet<_> = after.iter().map(|r| r.id.as_str()).collect();
    for (id, at) in &seeded_ids[5..] {
        assert!(
            survivors.contains(id.as_str()),
            "row with fire_at={at} should have survived; survivors={survivors:?}",
        );
    }
}

/// S.5 verification 19: The reaper preserves in-flight (Running)
/// rows even if they're older than the retention window.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn history_retention_preserves_inflight() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let mut task = task_with(
        "retention-inflight",
        ConcurrencyPolicy::Allow,
        t0() + ChronoDuration::hours(1),
    );
    task.history_retention = HistoryRetention {
        max_runs: Some(2),
        max_age_days: Some(1),
    };
    store.create_task(&task).await.expect("create_task");

    let now = Utc::now();
    // Three rows: two Succeeded (one fresh, one very old) + one
    // Running (very old).  With max_runs=2 + max_age_days=1, the
    // old Succeeded row should be pruned but the Running row must
    // survive.
    let fresh_succeeded = ScheduledTaskRun {
        id: Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: TENANT_A.to_string(),
        fire_at: now,
        started_at: Some(now),
        ended_at: Some(now),
        state: RunState::Succeeded,
        target_session_id: None,
        target_task_id: None,
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: now,
    };
    let old_succeeded = ScheduledTaskRun {
        id: Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: TENANT_A.to_string(),
        fire_at: now - ChronoDuration::days(10),
        started_at: Some(now - ChronoDuration::days(10)),
        ended_at: Some(now - ChronoDuration::days(10)),
        state: RunState::Succeeded,
        target_session_id: None,
        target_task_id: None,
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: now - ChronoDuration::days(10),
    };
    let old_running = ScheduledTaskRun {
        id: Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: TENANT_A.to_string(),
        fire_at: now - ChronoDuration::days(10) - ChronoDuration::seconds(1),
        started_at: Some(now - ChronoDuration::days(10) - ChronoDuration::seconds(1)),
        ended_at: None,
        state: RunState::Running,
        target_session_id: None,
        target_task_id: Some("never-finished".to_string()),
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: now - ChronoDuration::days(10) - ChronoDuration::seconds(1),
    };
    store.create_run(&fresh_succeeded).await.expect("seed fresh");
    store.create_run(&old_succeeded).await.expect("seed old succeeded");
    store.create_run(&old_running).await.expect("seed old running");

    let stats = reap_history(&store, TENANT_A, now).await.expect("reap_history");
    assert_eq!(
        stats.deleted_succeeded, 1,
        "old Succeeded row should be pruned"
    );
    assert_eq!(stats.deleted_failed, 0);
    assert_eq!(
        stats.skipped_inflight, 1,
        "Running row should be counted as skipped_inflight"
    );

    let after = store.list_runs(TENANT_A, &task.id, 20).await.unwrap();
    let states: Vec<_> = after.iter().map(|r| (r.id.clone(), r.state)).collect();
    // The old Running row must survive.
    assert!(
        after.iter().any(|r| r.id == old_running.id && r.state == RunState::Running),
        "Running row must NOT be deleted by the reaper; got {states:?}",
    );
    // The fresh Succeeded row survives.
    assert!(
        after.iter().any(|r| r.id == fresh_succeeded.id),
        "fresh Succeeded row should survive; got {states:?}",
    );
    // The old Succeeded row is gone.
    assert!(
        !after.iter().any(|r| r.id == old_succeeded.id),
        "old Succeeded row should be pruned; got {states:?}",
    );
}

/// S.5 verification 20: Pruning run rows does NOT cascade-delete the
/// underlying ScheduledTask row.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn history_retention_does_not_delete_task_records() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let mut task = task_with(
        "retention-task-survives",
        ConcurrencyPolicy::Allow,
        t0() + ChronoDuration::hours(1),
    );
    task.history_retention = HistoryRetention {
        max_runs: Some(0),
        max_age_days: None,
    };
    store.create_task(&task).await.expect("create_task");

    let now = Utc::now();
    for i in 0..3 {
        let at = now + ChronoDuration::seconds(i);
        let run = ScheduledTaskRun {
            id: Uuid::now_v7().to_string(),
            scheduled_task_id: task.id.clone(),
            org_id: TENANT_A.to_string(),
            fire_at: at,
            started_at: Some(at),
            ended_at: Some(at),
            state: RunState::Succeeded,
            target_session_id: None,
            target_task_id: None,
            error: None,
            skipped_reason: None,
            failure_reason: None,
            metadata_json: None,
            created_at: at,
        };
        store.create_run(&run).await.expect("seed run");
    }

    let stats = reap_history(&store, TENANT_A, now).await.expect("reap_history");
    // max_runs=0 means "delete every terminal row" -- the test
    // exercises the most extreme case the reaper supports.
    assert_eq!(stats.deleted_succeeded, 3);

    // The runs are gone.
    let after_runs = store.list_runs(TENANT_A, &task.id, 20).await.unwrap();
    assert_eq!(after_runs.len(), 0);
    // The parent task row is still present + unchanged.
    let after_task = store
        .get_task(TENANT_A, &task.id)
        .await
        .expect("get_task")
        .expect("task row must survive");
    assert_eq!(after_task.id, task.id);
    assert_eq!(after_task.name, task.name);

    // The reaper returns a HistoryReaperStats with sane defaults.
    assert!(stats != HistoryReaperStats::default() || stats.total_deleted() == 0);
}
