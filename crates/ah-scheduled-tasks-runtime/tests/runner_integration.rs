// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the scheduler [`Runner`] (Phase S.4).
//!
//! Each test gets its own on-disk SQLite database (per-test `tempfile`
//! path) so the migrations apply on a fresh file every time and there
//! is no cross-test bleed via an in-memory shared cache.  Per the
//! S.1 milestone plan: "the sqlite per-test-file pattern is the
//! convention (NOT `:memory:`)."
//!
//! The Runner is driven with [`StubClock`] + [`StubFireDispatcher`]
//! so each test can step time forward deterministically and verify
//! the dispatcher invocation count + the row's mutated state.

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{Database, PoolConfig, ScheduledTasksStore};
use ah_scheduled_tasks_runtime::{
    Clock, DispatchError, Runner, RunnerConfig,
    stubs::{StubClock, StubFireDispatcher},
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::json;
use serial_test::file_serial;
use std::time::Duration as StdDuration;
use tempfile::TempDir;
use uuid::Uuid;

const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";

// ---------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------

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

/// Build a ScheduledTask with the supplied trigger + next_fire_at.
fn task_with(name: &str, trigger: ScheduleTrigger, next_fire_at: DateTime<Utc>) -> ScheduledTask {
    ScheduledTask {
        id: Uuid::now_v7().to_string(),
        org_id: TENANT_A.to_string(),
        name: name.to_string(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger,
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: json!({ "prompt": "test", "workspace_id": "ws-test" }),
        },
        concurrency_policy: ConcurrencyPolicy::Allow,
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
        log_tag: Some("test".to_string()),
        // S.4 tests don't exercise the misfire reconciler.
        misfire_lateness_threshold_secs: None,
        ..RunnerConfig::default()
    }
}

/// Wait up to `timeout` for `cond` to become true, polling at ~5ms intervals.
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

/// Async variant of [`wait_until`] for predicates that need to await
/// a store lookup.  The closure returns a future and is invoked on
/// every poll tick.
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
// Required S.4 verification tests
// =====================================================================

/// S.4 verification 1: A scheduled task with `next_fire_at = T` fires
/// within one poll-interval of T once the clock advances past T.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn scheduler_fires_at_next_fire_at() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let fire_time = t0() + ChronoDuration::seconds(5);
    let task = task_with(
        "fire-at-T",
        ScheduleTrigger::Interval {
            every_secs: 3600,
            anchor_at: None,
        },
        fire_time,
    );
    store.create_task(&task).await.expect("create_task");

    let clock = StubClock::new(t0()); // T - 5s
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

    // Advance clock past T; Runner should observe + dispatch within one
    // poll interval.
    clock.advance(ChronoDuration::seconds(6));
    wait_until(StdDuration::from_secs(5), || dispatcher.count() >= 1).await;

    assert_eq!(dispatcher.count(), 1, "exactly one dispatch expected");
    assert_eq!(
        dispatcher.last_dispatched().as_deref(),
        Some(task.id.as_str()),
        "dispatched task id should match",
    );

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// S.4 verification 2: After a fire, the store's `next_fire_at` advances
/// to the next match of the schedule (verified for cron + interval + rrule).
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn scheduler_recomputes_next_fire_after_each_fire() {
    // Three sub-cases: interval, cron, rrule.  Each runs independently
    // with its own DB so a per-row hop is observable end-to-end.
    async fn case(trigger: ScheduleTrigger) {
        let (db, _dir) = fresh_db().await;
        let store = ScheduledTasksStore::new(db.pool());

        let fire_time = t0() + ChronoDuration::seconds(2);
        let task = task_with("recompute", trigger, fire_time);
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

        clock.advance(ChronoDuration::seconds(3));
        wait_until(StdDuration::from_secs(5), || dispatcher.count() >= 1).await;

        // The next_fire_at field on the task row must have advanced
        // strictly past the original fire_time.
        wait_until_async(StdDuration::from_secs(3), || async {
            match store.get_task(TENANT_A, &task.id).await {
                Ok(Some(t)) => match t.next_fire_at {
                    Some(next) => next > fire_time,
                    None => false,
                },
                _ => false,
            }
        })
        .await;

        let updated = store.get_task(TENANT_A, &task.id).await.unwrap().unwrap();
        assert!(
            updated.next_fire_at.unwrap() > fire_time,
            "next_fire_at must move strictly past the original fire",
        );
        assert_eq!(updated.last_fire_at, Some(fire_time));
        assert!(
            matches!(updated.last_run_state, Some(RunState::Succeeded)),
            "last_run_state should be Succeeded; got {:?}",
            updated.last_run_state
        );

        drop(_wakeup_tx);
        let _ = shutdown_tx.send(());
        let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
    }

    case(ScheduleTrigger::Interval {
        every_secs: 60,
        anchor_at: None,
    })
    .await;
    case(ScheduleTrigger::Cron {
        expression: "* * * * *".to_string(),
    })
    .await;
    // NOTE: We use DAILY here (not MINUTELY) because the underlying
    // `rrule` crate iterates from DTSTART when computing `set.after(_).all(1)`;
    // for FREQ=MINUTELY anchored at the epoch, that's tens of millions
    // of iterations to reach the test cursor's year.  The recompute
    // semantics are identical across FREQ values — the crucial
    // assertion is `next > fire_time` which holds for any matching
    // schedule — so the cheaper trigger is sufficient.  Production
    // hosts that need fast-cadence RRULEs would (post-S.4) configure a
    // DTSTART closer to "now"; see the parser-crate TODO in S.3.
    case(ScheduleTrigger::RRule {
        rule: "FREQ=DAILY;INTERVAL=1".to_string(),
    })
    .await;
}

/// S.4 verification 3: A paused row is not returned by `due_now` even
/// when `next_fire_at <= now`; resume re-enables firing.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn scheduler_honors_pause_flag() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let fire_time = t0() + ChronoDuration::seconds(5);
    let mut task = task_with(
        "pause-test",
        ScheduleTrigger::Interval {
            every_secs: 3600,
            anchor_at: None,
        },
        fire_time,
    );
    task.status = ScheduledTaskStatus::Paused;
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

    // Advance past T while paused: no dispatch.
    clock.advance(ChronoDuration::seconds(10));
    tokio::time::sleep(StdDuration::from_millis(300)).await;
    assert_eq!(dispatcher.count(), 0, "paused task must not dispatch");

    // Resume: flip status back to Enabled and re-fetch.
    let mut resumed = store.get_task(TENANT_A, &task.id).await.unwrap().unwrap();
    resumed.status = ScheduledTaskStatus::Enabled;
    resumed.updated_at = Utc::now();
    store.update_task(&resumed).await.expect("resume update");

    // Wait one poll interval; Runner should now fire.
    wait_until(StdDuration::from_secs(5), || dispatcher.count() >= 1).await;
    assert_eq!(dispatcher.count(), 1, "resumed task must dispatch once");

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// S.4 verification 4: A PATCH that changes the schedule wakes the
/// runtime so the new fire is honored without waiting for the next
/// poll interval.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn scheduler_handles_wakeup_on_patch() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    // Initial task with next_fire_at way in the future.
    let initial_fire = t0() + ChronoDuration::hours(24);
    let task = task_with(
        "wakeup-test",
        ScheduleTrigger::Interval {
            every_secs: 86_400,
            anchor_at: None,
        },
        initial_fire,
    );
    store.create_task(&task).await.expect("create_task");

    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    // Slow poll interval so the test verifies that the wakeup truly
    // shortcut the sleep horizon (a fast-poll config would mask the
    // signal).
    let cfg = RunnerConfig {
        poll_interval: StdDuration::from_secs(30),
        log_tag: Some("wakeup".to_string()),
        misfire_lateness_threshold_secs: None,
        ..RunnerConfig::default()
    };
    let (runner, handle) = Runner::new(db.pool().clone(), clock.clone(), dispatcher.clone(), cfg);
    let wakeup_tx = handle.wakeup_tx;
    let shutdown_tx = handle.shutdown_tx;
    let join = tokio::spawn(async move { runner.run().await });

    // Let the Runner enter its long sleep.
    tokio::time::sleep(StdDuration::from_millis(200)).await;
    assert_eq!(dispatcher.count(), 0, "no fire while next_fire_at is +24h");

    // Simulate a PATCH: pull the schedule forward so the task fires now.
    let mut patched = store.get_task(TENANT_A, &task.id).await.unwrap().unwrap();
    let now_plus_one = clock.now() + ChronoDuration::seconds(1);
    patched.next_fire_at = Some(now_plus_one);
    patched.updated_at = Utc::now();
    store.update_task(&patched).await.expect("patch");
    clock.advance(ChronoDuration::seconds(2));

    // Send the wake-up signal — the Runner should observe it and
    // re-poll well before the 30s poll interval would naturally expire.
    wakeup_tx.send(()).expect("wakeup_tx send");
    wait_until(StdDuration::from_secs(5), || dispatcher.count() >= 1).await;
    assert_eq!(dispatcher.count(), 1, "wakeup triggered fire");

    drop(wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// S.4 verification 5: Two Runner instances racing on the same row see
/// exactly one fire dispatch; the second's INSERT into
/// `scheduled_task_runs` fails the UNIQUE `(scheduled_task_id, fire_at)`
/// constraint and is logged as "claimed by another host".
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn multi_host_dedup_via_unique_index() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let fire_time = t0() + ChronoDuration::seconds(2);
    let task = task_with(
        "race-test",
        ScheduleTrigger::Interval {
            every_secs: 3600,
            anchor_at: None,
        },
        fire_time,
    );
    store.create_task(&task).await.expect("create_task");

    let clock = StubClock::new(t0());
    let d1 = StubFireDispatcher::always_succeeds();
    let d2 = StubFireDispatcher::always_succeeds();
    let (r1, h1) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        d1.clone(),
        fast_poll_config(),
    );
    let (r2, h2) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        d2.clone(),
        fast_poll_config(),
    );
    let sh1 = h1.shutdown_tx;
    let sh2 = h2.shutdown_tx;
    let _wx1 = h1.wakeup_tx;
    let _wx2 = h2.wakeup_tx;
    let j1 = tokio::spawn(async move { r1.run().await });
    let j2 = tokio::spawn(async move { r2.run().await });

    // Advance past T; both Runners race for the fire claim.  Exactly
    // one wins (records a dispatch); the other observes DuplicateFire.
    clock.advance(ChronoDuration::seconds(3));
    wait_until(StdDuration::from_secs(5), || d1.count() + d2.count() >= 1).await;
    // Give the loser one more poll interval to confirm it skips.
    tokio::time::sleep(StdDuration::from_millis(300)).await;
    let total = d1.count() + d2.count();
    assert_eq!(
        total,
        1,
        "exactly one Runner should have dispatched; d1={} d2={}",
        d1.count(),
        d2.count(),
    );

    drop(_wx1);
    drop(_wx2);
    let _ = sh1.send(());
    let _ = sh2.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), j1).await;
    let _ = tokio::time::timeout(StdDuration::from_secs(2), j2).await;
}

// =====================================================================
// Supplementary S.4 tests
// =====================================================================

/// Shutdown signal is honored: the run() future resolves Ok within a
/// short time of receiving `()` on `shutdown_tx`.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn runner_shutdown_signal_is_respected() {
    let (db, _dir) = fresh_db().await;
    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    let (runner, handle) = Runner::new(db.pool().clone(), clock, dispatcher, fast_poll_config());
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });
    tokio::time::sleep(StdDuration::from_millis(100)).await;
    shutdown_tx.send(()).expect("shutdown_tx send");
    let result = tokio::time::timeout(StdDuration::from_secs(3), join)
        .await
        .expect("run() should return after shutdown signal");
    assert!(result.is_ok());
    assert!(result.unwrap().is_ok());
}

/// Runner continues processing fires after a dispatch error.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn runner_continues_after_dispatch_error() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let task_a = task_with(
        "fail-task",
        ScheduleTrigger::Interval {
            every_secs: 60,
            anchor_at: None,
        },
        t0() + ChronoDuration::seconds(2),
    );
    let task_b = task_with(
        "ok-task",
        ScheduleTrigger::Interval {
            every_secs: 60,
            anchor_at: None,
        },
        t0() + ChronoDuration::seconds(2),
    );
    store.create_task(&task_a).await.expect("create A");
    store.create_task(&task_b).await.expect("create B");

    let clock = StubClock::new(t0());
    let task_a_id = task_a.id.clone();
    let dispatcher = StubFireDispatcher::custom(move |t| {
        if t.id == task_a_id {
            Err(DispatchError::Rejected("intentional".into()))
        } else {
            Ok(Default::default())
        }
    });
    let (runner, handle) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        fast_poll_config(),
    );
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    clock.advance(ChronoDuration::seconds(3));
    wait_until(StdDuration::from_secs(5), || dispatcher.count() >= 2).await;
    wait_until_async(StdDuration::from_secs(5), || {
        let store = store.clone();
        let task_a_id = task_a.id.clone();
        let task_b_id = task_b.id.clone();
        async move {
            let Ok(a_runs) = store.list_runs(TENANT_A, &task_a_id, 5).await else {
                return false;
            };
            let Ok(b_runs) = store.list_runs(TENANT_A, &task_b_id, 5).await else {
                return false;
            };
            a_runs.first().is_some_and(|run| run.state == RunState::Failed)
                && b_runs.first().is_some_and(|run| run.state == RunState::Succeeded)
        }
    })
    .await;

    // Both tasks must have been dispatched (one failed, one succeeded);
    // the failed run row must be Failed, the succeeded one Succeeded.
    let a_runs = store.list_runs(TENANT_A, &task_a.id, 5).await.unwrap();
    let b_runs = store.list_runs(TENANT_A, &task_b.id, 5).await.unwrap();
    assert_eq!(a_runs.len(), 1);
    assert_eq!(b_runs.len(), 1);
    assert_eq!(a_runs[0].state, RunState::Failed);
    assert_eq!(b_runs[0].state, RunState::Succeeded);
    assert!(a_runs[0].error.is_some());

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// Runner does not double-fire the same task within one poll interval.
/// The Runner's claim + `last_fire_at` advance must prevent the same
/// row from being re-dispatched on the very next poll tick.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn runner_does_not_double_fire_within_one_poll_interval() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    // Task whose next_fire_at is in the past — would the Runner re-fire it?
    let task = task_with(
        "no-double-fire",
        // Hourly cadence so the recompute doesn't immediately re-arm
        // the task in the past.
        ScheduleTrigger::Interval {
            every_secs: 3600,
            anchor_at: None,
        },
        t0() + ChronoDuration::seconds(1),
    );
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

    clock.advance(ChronoDuration::seconds(2));
    wait_until(StdDuration::from_secs(5), || dispatcher.count() >= 1).await;
    // Sleep across a few poll intervals.  The Runner must NOT fire again.
    tokio::time::sleep(StdDuration::from_millis(500)).await;
    assert_eq!(
        dispatcher.count(),
        1,
        "interval=1h task must not double-fire within the poll interval after the recompute"
    );

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// The RunnerHandle returned by `Runner::new` carries channels the
/// caller can wire into AppState.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn runner_new_returns_handle_with_channels() {
    let (db, _dir) = fresh_db().await;
    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    let (runner, handle) = Runner::new(db.pool().clone(), clock, dispatcher, fast_poll_config());
    // Channels should be usable while the Runner is alive (the
    // receivers live on the Runner; dropping it before sending would
    // close them).
    assert!(handle.wakeup_tx.send(()).is_ok());
    // shutdown_tx is consumed by send; can't double-send.
    handle.shutdown_tx.send(()).expect("shutdown signal accepted");
    // Drop runner explicitly to silence the unused-binding lint.
    drop(runner);
}
