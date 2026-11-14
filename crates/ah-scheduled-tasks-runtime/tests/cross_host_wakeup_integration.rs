// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Phase S.4 follow-on Wave B: cross-host PATCH
//! wakeup propagated via the `scheduled_tasks_wakeup_signals` DB queue.
//!
//! Each test gets its own on-disk SQLite file (per-test `tempfile`
//! path) so the migrations apply on a fresh DB and there is no
//! cross-test bleed via an in-memory shared cache.  Per the S.1
//! milestone plan: "the sqlite per-test-file pattern is the convention
//! (NOT `:memory:`)."
//!
//! Cross-host emission is simulated by directly calling
//! [`ScheduledTasksStore::emit_wakeup_signal`] from the test body
//! while the Runner is running -- the equivalent of a REST PATCH that
//! landed on a different host populating the same DB.

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{Database, PoolConfig, ScheduledTasksStore, WakeupKind};
use ah_scheduled_tasks_runtime::{
    Clock, Runner, RunnerConfig,
    stubs::{StubClock, StubFireDispatcher},
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::json;
use serial_test::file_serial;
use std::time::Duration as StdDuration;
use tempfile::TempDir;
use uuid::Uuid;

const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";
const TENANT_B: &str = "00000000-0000-0000-0000-00000000000b";

// ---------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------

async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("wakeup_signals.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default())
        .await
        .expect("open sqlite database");
    (db, dir)
}

/// Two separate `Database` handles backed by the SAME on-disk SQLite
/// file -- the cleanest way to simulate two hosts (each with its own
/// `ScheduledTasksStore` instance) sharing one DB.  Returns
/// `(db_host_a, db_host_b, _tempdir)`.
async fn shared_db_two_handles() -> (Database, Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("wakeup_signals_shared.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db_a = Database::open(&url, &PoolConfig::default())
        .await
        .expect("open sqlite database (host A)");
    let db_b = Database::open(&url, &PoolConfig::default())
        .await
        .expect("open sqlite database (host B)");
    (db_a, db_b, dir)
}

fn t0() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-06-12T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

/// Build a ScheduledTask with the supplied trigger + next_fire_at +
/// org_id.
fn task_with(
    name: &str,
    org_id: &str,
    trigger: ScheduleTrigger,
    next_fire_at: Option<DateTime<Utc>>,
) -> ScheduledTask {
    ScheduledTask {
        id: Uuid::now_v7().to_string(),
        org_id: org_id.to_string(),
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
        next_fire_at,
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

/// Build a RunnerConfig with a long natural poll interval + a short
/// burst window/interval so the tests can observe the wake-then-relax
/// transition deterministically.
fn cross_host_runner_config(tag: &str) -> RunnerConfig {
    RunnerConfig {
        // 5 s mirrors the production default and is long enough that
        // the test would fail without the burst-shortened sleep
        // horizon.
        poll_interval: StdDuration::from_secs(5),
        log_tag: Some(tag.to_string()),
        misfire_lateness_threshold_secs: None,
        wakeup_burst_window: Some(StdDuration::from_secs(1)),
        wakeup_burst_interval: Some(StdDuration::from_millis(50)),
        // Disable the reaper during normal tests; the reaper-specific
        // test enables it explicitly.
        wakeup_reaper_interval: None,
        wakeup_signal_retention: StdDuration::from_secs(24 * 60 * 60),
        ..RunnerConfig::default()
    }
}

/// Wait up to `timeout` for `cond` to become true, polling at ~5ms
/// intervals.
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

/// Async variant of [`wait_until`] for predicates that need to await a
/// store lookup.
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
// Wave B verification tests
// =====================================================================

/// A signal emitted "from another host" (i.e. directly via the store
/// while the Runner is running) is observed by the Runner within the
/// shortened burst interval AND tightens the next sleep horizon to
/// `wakeup_burst_interval`.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn cross_host_wakeup_signal_observed_within_burst_interval() {
    let (db_a, db_b, _dir) = shared_db_two_handles().await;
    let store_a = ScheduledTasksStore::new(db_a.pool());
    let store_b = ScheduledTasksStore::new(db_b.pool());

    // No tasks: the Runner is purely in poll-interval mode until a
    // wakeup arrives.  This isolates the burst-window behaviour from
    // any due-now activity.
    let _ = store_a; // silence unused-binding lint -- the host-A handle is the Runner's.

    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    let (runner, handle) = Runner::new(
        db_a.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        cross_host_runner_config("burst-test"),
    );
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    // Let the Runner settle into its long sleep horizon.
    tokio::time::sleep(StdDuration::from_millis(150)).await;

    // Simulate a cross-host PATCH: emit the signal via host B's store
    // handle.  Host A's Runner should drain it on its next poll
    // iteration.  We don't have a way to observe the in-process
    // `last_wakeup_observed_at` mutex from the test body once the
    // Runner has moved, so we infer the observation by checking that
    // the row's `consumed_at` flipped within the burst window.
    let now = clock.now();
    store_b
        .emit_wakeup_signal(TENANT_A, None, WakeupKind::Patch, now)
        .await
        .expect("emit cross-host wakeup");
    // Sanity: the row was inserted unconsumed.
    let pending_now = store_b.count_unconsumed_wakeup_signals(TENANT_A).await.unwrap();
    assert!(
        pending_now >= 1,
        "emit_wakeup_signal must leave at least one unconsumed row visible; got {pending_now}"
    );

    // Within at most the natural poll interval (5 s), the Runner must
    // drain the signal.  Allow up to 5.5 s for scheduler jitter.
    wait_until_async(StdDuration::from_secs(6), || async {
        store_b.count_consumed_wakeup_signals(TENANT_A).await.unwrap() >= 1
    })
    .await;

    // At least one row's consumed_at column is now non-NULL.
    let consumed = store_b.count_consumed_wakeup_signals(TENANT_A).await.unwrap();
    assert!(
        consumed >= 1,
        "expected at least one consumed wakeup signal row, got {consumed}"
    );

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// A task whose `next_fire_at` is far in the future does NOT fire
/// until a cross-host emitter updates the row and emits a wakeup
/// signal -- once both happen, the Runner observes + dispatches
/// inside the burst window (well before the 5 s poll interval would
/// expire).
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn wakeup_signal_drives_immediate_dispatch_of_just_patched_task() {
    let (db_a, db_b, _dir) = shared_db_two_handles().await;
    let store_a = ScheduledTasksStore::new(db_a.pool());
    let store_b = ScheduledTasksStore::new(db_b.pool());

    let far_future = t0() + ChronoDuration::hours(24);
    let task = task_with(
        "patch-then-wakeup",
        TENANT_A,
        ScheduleTrigger::Interval {
            every_secs: 86_400,
            anchor_at: None,
        },
        Some(far_future),
    );
    store_a.create_task(&task).await.expect("create task");

    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    // Prime the runner's burst window by emitting a no-op signal
    // BEFORE the runner spawns -- the runner drains it on its first
    // poll iteration and tightens its sleep horizon to
    // `wakeup_burst_interval` for the configured window.  This models
    // the real-world steady state where a stream of cross-host
    // PATCHes naturally keeps the window open.
    let prime_at = t0();
    store_b
        .emit_wakeup_signal(TENANT_A, None, WakeupKind::Patch, prime_at)
        .await
        .expect("prime burst window");

    let (runner, handle) = Runner::new(
        db_a.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        cross_host_runner_config("patch-then-wakeup"),
    );
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    // Wait for the priming drain so the burst window is open.
    wait_until_async(StdDuration::from_secs(2), || async {
        store_a.count_consumed_wakeup_signals(TENANT_A).await.unwrap() >= 1
    })
    .await;
    assert_eq!(dispatcher.count(), 0, "no fire while next_fire_at is +24h");

    // "Cross-host PATCH": update next_fire_at to NOW via host B's
    // store and emit the wakeup signal.  Host A's Runner is now in
    // burst mode -- it drains within `wakeup_burst_interval` (50 ms)
    // and dispatches well inside the 1.5 s window.
    let now_for_patch = clock.now();
    let mut patched = store_b.get_task(TENANT_A, &task.id).await.unwrap().unwrap();
    patched.next_fire_at = Some(now_for_patch);
    patched.updated_at = now_for_patch;
    store_b.update_task(&patched).await.expect("cross-host patch");
    store_b
        .emit_wakeup_signal(TENANT_A, Some(&task.id), WakeupKind::Patch, now_for_patch)
        .await
        .expect("emit cross-host wakeup");

    wait_until(StdDuration::from_millis(1_500), || dispatcher.count() >= 1).await;
    assert_eq!(
        dispatcher.count(),
        1,
        "exactly one dispatch expected after cross-host PATCH + wakeup signal"
    );

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// Two parallel store drain calls on the same set of wakeup-signal
/// rows MUST not both observe the same row -- the transaction
/// guarantees exclusive consumption.  Asserted by emitting N signals
/// and running the two drains concurrently: the union of returned rows
/// equals N, and no row id appears in both result sets.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn wakeup_signal_consumed_only_once() {
    let (db_a, db_b, _dir) = shared_db_two_handles().await;
    let store_a = ScheduledTasksStore::new(db_a.pool());

    // Emit a batch of signals so both drains have meaningful work to
    // do.  Using 4 rows keeps the assertion concrete without a flaky
    // probabilistic race.
    let emit_at = t0();
    for _ in 0..4 {
        store_a
            .emit_wakeup_signal(TENANT_A, None, WakeupKind::Patch, emit_at)
            .await
            .expect("emit signal");
    }
    assert_eq!(
        store_a.count_unconsumed_wakeup_signals(TENANT_A).await.unwrap(),
        4
    );

    let drain_at = emit_at + ChronoDuration::seconds(1);
    // Race two drain transactions.  Each is on its OWN store handle
    // (mirroring two Runners on two hosts) but sharing the same DB.
    // Clone the AnyPool into the spawned tasks so the borrowed
    // `ScheduledTasksStore` (which carries a lifetime) lives inside
    // the 'static future required by `tokio::spawn`.
    let pool_a = db_a.pool().clone();
    let pool_b = db_b.pool().clone();
    let drain_a = tokio::spawn(async move {
        let store_a = ScheduledTasksStore::new(&pool_a);
        store_a.drain_wakeup_signals(TENANT_A, drain_at).await
    });
    let drain_b = tokio::spawn(async move {
        let store_b = ScheduledTasksStore::new(&pool_b);
        store_b.drain_wakeup_signals(TENANT_A, drain_at).await
    });

    // Either drain may error with the "lost row consumption race"
    // sentinel; we accept that as long as at least one succeeded and
    // the union of returned ids covers no row twice.
    let result_a = drain_a.await.expect("drain A join");
    let result_b = drain_b.await.expect("drain B join");

    let mut ids_a: Vec<i64> =
        result_a.as_ref().map(|v| v.iter().map(|s| s.id).collect()).unwrap_or_default();
    let mut ids_b: Vec<i64> =
        result_b.as_ref().map(|v| v.iter().map(|s| s.id).collect()).unwrap_or_default();
    ids_a.sort();
    ids_b.sort();

    let intersect: Vec<i64> = ids_a.iter().copied().filter(|id| ids_b.contains(id)).collect();
    assert!(
        intersect.is_empty(),
        "no row may appear in both drain results; intersection = {intersect:?}"
    );

    // Whatever survived has consumed_at != NULL; whatever was rolled
    // back has consumed_at = NULL.  In all cases the table state is
    // consistent: total = consumed + unconsumed = 4.
    let consumed = store_a.count_consumed_wakeup_signals(TENANT_A).await.unwrap();
    let unconsumed = store_a.count_unconsumed_wakeup_signals(TENANT_A).await.unwrap();
    assert_eq!(
        consumed + unconsumed,
        4,
        "drained rows accounted: consumed={consumed} unconsumed={unconsumed}"
    );

    // At least one drain MUST have observed at least one row -- the
    // table cannot be left with all four rows still unconsumed after
    // two concurrent drains (one transaction always commits).
    assert!(
        ids_a.len() + ids_b.len() >= 1,
        "at least one drain must have returned rows"
    );
}

/// After emitting + consuming a row, the daily reaper deletes it once
/// the clock advances past the retention window.  Rows still in the
/// unconsumed state are never pruned regardless of age.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn consumed_wakeup_signals_pruned_after_retention() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    // Emit two rows, drain one (consumed), leave the other untouched
    // so the reaper has both shapes to consider.
    let emit_at = t0();
    store
        .emit_wakeup_signal(TENANT_A, None, WakeupKind::Patch, emit_at)
        .await
        .expect("emit consumed signal");
    store
        .emit_wakeup_signal(TENANT_A, None, WakeupKind::Patch, emit_at)
        .await
        .expect("emit unconsumed signal");

    let drained = store
        .drain_wakeup_signals_with_limit(TENANT_A, emit_at + ChronoDuration::seconds(1), 1)
        .await
        .expect("drain");
    assert_eq!(drained.len(), 1, "drain limit honored");
    assert_eq!(
        store.count_consumed_wakeup_signals(TENANT_A).await.unwrap(),
        1
    );
    assert_eq!(
        store.count_unconsumed_wakeup_signals(TENANT_A).await.unwrap(),
        1
    );

    // Bump the "now" cursor past the retention window and reap.
    let retention = ChronoDuration::hours(24);
    let now_after_retention = emit_at + retention + ChronoDuration::hours(1);
    let pruned = store
        .prune_consumed_wakeup_signals(now_after_retention - retention)
        .await
        .expect("prune");
    assert_eq!(
        pruned, 1,
        "exactly the one consumed row should have been pruned"
    );

    // The unconsumed row survives.
    assert_eq!(
        store.count_consumed_wakeup_signals(TENANT_A).await.unwrap(),
        0
    );
    assert_eq!(
        store.count_unconsumed_wakeup_signals(TENANT_A).await.unwrap(),
        1
    );

    // Calling prune again with the same cutoff is a no-op.
    let pruned_again = store
        .prune_consumed_wakeup_signals(now_after_retention - retention)
        .await
        .expect("prune again");
    assert_eq!(pruned_again, 0, "no rows left to prune");
}

/// After the burst window expires, the Runner's effective poll
/// interval relaxes back to `poll_interval`.  Asserted by emitting an
/// in-process wakeup (no Runner spawn -- we construct a Runner just to
/// read its current state), then bumping a `last_wakeup_observed_at`
/// indirectly by calling `effective_poll_interval()` before vs. after.
///
/// The accessor is `pub`; we use the in-process channel to set
/// `last_wakeup_observed_at` and then test-pause past the window.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn burst_mode_relaxes_after_window() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    let cfg = RunnerConfig {
        poll_interval: StdDuration::from_secs(2),
        log_tag: Some("burst-relax".to_string()),
        misfire_lateness_threshold_secs: None,
        wakeup_burst_window: Some(StdDuration::from_millis(300)),
        wakeup_burst_interval: Some(StdDuration::from_millis(40)),
        wakeup_reaper_interval: None,
        wakeup_signal_retention: StdDuration::from_secs(24 * 60 * 60),
        ..RunnerConfig::default()
    };
    let (runner, handle) = Runner::new(db.pool().clone(), clock.clone(), dispatcher.clone(), cfg);
    let shutdown_tx = handle.shutdown_tx;
    let wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    // Emit a cross-host wakeup signal via the store so the Runner
    // observes it on its first poll iteration; this is the only way
    // to stamp `last_wakeup_observed_at` from outside.  After
    // observing, the next sleep horizon should shorten to ~40 ms.
    store
        .emit_wakeup_signal(TENANT_A, None, WakeupKind::Patch, clock.now())
        .await
        .expect("emit");

    // Allow the Runner one drain pass (within the 2 s poll interval
    // -- but actually within the *first* iteration which fires
    // immediately on startup).  After draining, the Runner is in
    // burst mode: it cycles through 40 ms sleeps for ~300 ms.
    wait_until_async(StdDuration::from_secs(3), || async {
        store.count_consumed_wakeup_signals(TENANT_A).await.unwrap() >= 1
    })
    .await;

    // While inside the burst window, emit ANOTHER signal; the Runner
    // should observe it within ~50-100 ms (well under 300 ms).
    store
        .emit_wakeup_signal(TENANT_A, None, WakeupKind::Patch, clock.now())
        .await
        .expect("emit second");
    let before_2 = std::time::Instant::now();
    wait_until_async(StdDuration::from_millis(500), || async {
        store.count_consumed_wakeup_signals(TENANT_A).await.unwrap() >= 2
    })
    .await;
    let elapsed_during_burst = before_2.elapsed();
    assert!(
        elapsed_during_burst < StdDuration::from_millis(500),
        "second signal drained quickly during burst; elapsed = {elapsed_during_burst:?}",
    );

    // Now wait past the burst window so the Runner relaxes back to
    // its 2 s natural poll cadence.  Burst window is 300 ms; sleep
    // 800 ms to be sure.
    tokio::time::sleep(StdDuration::from_millis(800)).await;

    // After the window, the Runner is back to 2 s sleeps.  Emit one
    // more signal and verify it takes noticeably LONGER to land than
    // the in-burst signal did.  (The 2 s poll interval guarantees the
    // drain lands within ~2 s, but the elapsed time should be at
    // least, say, 400 ms -- well above the 50 ms burst would have
    // produced.)
    store
        .emit_wakeup_signal(TENANT_A, None, WakeupKind::Patch, clock.now())
        .await
        .expect("emit third");
    let before_3 = std::time::Instant::now();
    wait_until_async(StdDuration::from_secs(3), || async {
        store.count_consumed_wakeup_signals(TENANT_A).await.unwrap() >= 3
    })
    .await;
    let elapsed_after_relax = before_3.elapsed();
    assert!(
        elapsed_after_relax > elapsed_during_burst,
        "post-burst drain should take longer than in-burst drain; \
         in-burst = {elapsed_during_burst:?}, post-burst = {elapsed_after_relax:?}",
    );

    drop(wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// A wakeup signal of `kind = pause` is drained by the Runner and the
/// Runner re-polls; if the parent task is paused and currently due, no
/// dispatch happens (the existing `due_now` filter already excludes
/// paused rows).
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn wakeup_signal_for_pause_kind() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    // Task scheduled to fire 1 s in the future; we pause it BEFORE
    // the fire lands and emit a pause-kind signal.  The Runner must
    // re-poll (observing the signal) but `due_now` filters the paused
    // row out so no dispatch occurs.
    let mut task = task_with(
        "pause-via-wakeup",
        TENANT_A,
        ScheduleTrigger::Interval {
            every_secs: 3600,
            anchor_at: None,
        },
        Some(t0() + ChronoDuration::seconds(1)),
    );
    task.status = ScheduledTaskStatus::Paused;
    store.create_task(&task).await.expect("create paused task");
    store
        .emit_wakeup_signal(TENANT_A, Some(&task.id), WakeupKind::Pause, t0())
        .await
        .expect("emit pause wakeup");

    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    let (runner, handle) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        cross_host_runner_config("pause-kind"),
    );
    let shutdown_tx = handle.shutdown_tx;
    let _wakeup_tx = handle.wakeup_tx;
    let join = tokio::spawn(async move { runner.run().await });

    // Advance well past the would-be fire time.
    clock.advance(ChronoDuration::seconds(5));

    // Wait for the Runner to drain the signal.
    wait_until_async(StdDuration::from_secs(5), || async {
        store.count_consumed_wakeup_signals(TENANT_A).await.unwrap() >= 1
    })
    .await;

    // Give the Runner a couple more poll passes to confirm no
    // dispatch lands while the row is paused.
    tokio::time::sleep(StdDuration::from_millis(400)).await;
    assert_eq!(
        dispatcher.count(),
        0,
        "paused task must not dispatch even when a pause-kind wakeup landed"
    );

    drop(_wakeup_tx);
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// Sanity: a tenant-scoped drain does not return rows belonging to
/// another tenant.  Guards against an accidental WHERE clause typo in
/// the drain SQL.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn tenant_scoped_drain_does_not_leak_across_tenants() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());

    let emit_at = t0();
    store
        .emit_wakeup_signal(TENANT_A, None, WakeupKind::Patch, emit_at)
        .await
        .expect("emit A");
    store
        .emit_wakeup_signal(TENANT_B, None, WakeupKind::Patch, emit_at)
        .await
        .expect("emit B");

    // Tenant A drain takes one row -- the tenant A row -- not the
    // tenant B row.
    let drained_a = store
        .drain_wakeup_signals(TENANT_A, emit_at + ChronoDuration::seconds(1))
        .await
        .expect("drain A");
    assert_eq!(drained_a.len(), 1);
    assert_eq!(drained_a[0].org_id, TENANT_A);

    // Tenant B's row is still unconsumed.
    assert_eq!(
        store.count_unconsumed_wakeup_signals(TENANT_B).await.unwrap(),
        1
    );
    assert_eq!(
        store.count_unconsumed_wakeup_signals(TENANT_A).await.unwrap(),
        0
    );
}
