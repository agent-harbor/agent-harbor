// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one-shot `at` trigger of Scheduled Tasks (`specs/Scheduled-Tasks.md`
//! § "The `at` trigger"; milestone AQ5 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! * `scheduled_task_at_trigger_fires_once` (verification entry): an `at` task
//!   fires once at its instant and ends `Completed`; a runner restarted before
//!   the instant still fires it, once; a restart after it fires nothing again.
//! * `at_task_whose_instant_passed_during_downtime_fires_once`: a host that was
//!   down at the instant fires the task once when it returns (the misfire
//!   policy), never twice.
//! * `at_task_skipped_by_concurrency_policy_still_completes` and
//!   `at_task_paused_through_its_instant_completes_without_a_fire`: the two
//!   other ways an instant is handled leave the task finished too.
//!
//! Each test has its own on-disk SQLite database and its own log file, which is
//! named only when the test fails.

#[path = "common/failure_log.rs"]
mod failure_log;

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{Database, PoolConfig, ScheduledTasksStore};
use ah_scheduled_tasks_runtime::{
    Runner, RunnerConfig,
    stubs::{StubClock, StubFireDispatcher},
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use failure_log::FailureLog;
use serde_json::json;
use serial_test::file_serial;
use std::time::Duration as StdDuration;
use tempfile::TempDir;
use uuid::Uuid;

const ORG: &str = "00000000-0000-0000-0000-00000000000a";

async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("scheduled_tasks.sqlite");
    let db = Database::open(
        &format!("sqlite:{}", path.display()),
        &PoolConfig::default(),
    )
    .await
    .expect("open sqlite database");
    (db, dir)
}

fn t0() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-01T08:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

/// An enabled one-shot task due at `at`.
fn at_task(name: &str, at: DateTime<Utc>) -> ScheduledTask {
    ScheduledTask {
        id: Uuid::now_v7().to_string(),
        org_id: ORG.to_string(),
        name: name.to_string(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::At { at },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: json!({ "prompt": "follow up" }),
        },
        concurrency_policy: ConcurrencyPolicy::Allow,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        next_fire_at: Some(at),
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

fn config(misfire_threshold: Option<u32>) -> RunnerConfig {
    RunnerConfig {
        poll_interval: StdDuration::from_millis(50),
        log_tag: Some("at-trigger-test".to_string()),
        misfire_lateness_threshold_secs: misfire_threshold,
        ..RunnerConfig::default()
    }
}

/// A runner "process": starts over `db` with `clock` and `dispatcher`, and
/// stops when [`RunningRunner::stop`] is called (a restart is a stop and a new
/// start over the same database).
struct RunningRunner {
    shutdown: tokio::sync::oneshot::Sender<()>,
    _wakeup: tokio::sync::mpsc::UnboundedSender<()>,
    join: tokio::task::JoinHandle<()>,
}

impl RunningRunner {
    fn start(
        db: &Database,
        clock: &StubClock,
        dispatcher: &StubFireDispatcher,
        misfire_threshold: Option<u32>,
    ) -> Self {
        let (runner, handle) = Runner::new(
            db.pool().clone(),
            clock.clone(),
            dispatcher.clone(),
            config(misfire_threshold),
        );
        Self {
            shutdown: handle.shutdown_tx,
            _wakeup: handle.wakeup_tx,
            join: tokio::spawn(async move {
                let _ = runner.run().await;
            }),
        }
    }

    async fn stop(self) {
        let _ = self.shutdown.send(());
        let _ = tokio::time::timeout(StdDuration::from_secs(5), self.join).await;
    }
}

async fn wait_for<F, Fut>(what: &str, mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + StdDuration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if condition().await {
            return;
        }
        tokio::time::sleep(StdDuration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Let a few poll intervals pass: "nothing more happens" needs the absence of
/// a late fire.
async fn settle() {
    tokio::time::sleep(StdDuration::from_millis(600)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[file_serial(scheduled_tasks_runtime)]
async fn scheduled_task_at_trigger_fires_once() {
    let mut log = FailureLog::new("at-trigger", "fires-once");
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let at = t0() + ChronoDuration::hours(1);
    let task = at_task("follow-up", at);
    store.create_task(&task).await.expect("create the task");
    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();

    // Before the instant nothing fires, and a restart changes nothing.
    let first = RunningRunner::start(&db, &clock, &dispatcher, None);
    settle().await;
    assert_eq!(
        dispatcher.count(),
        0,
        "an at task never fires before its instant"
    );
    first.stop().await;
    let before = store.get_task(ORG, &task.id).await.unwrap().unwrap();
    log.record(format_args!("before the instant: {before:?}"));
    assert_eq!(before.status, ScheduledTaskStatus::Enabled);
    assert_eq!(
        before.next_fire_at,
        Some(at),
        "the restart left the instant in place"
    );

    // A restarted runner still fires it at the instant, once.
    let second = RunningRunner::start(&db, &clock, &dispatcher, None);
    clock.set(at + ChronoDuration::seconds(1));
    wait_for("the one fire", || async { dispatcher.count() >= 1 }).await;
    wait_for("the task to be completed", || async {
        store
            .get_task(ORG, &task.id)
            .await
            .unwrap()
            .is_some_and(|task| task.status == ScheduledTaskStatus::Completed)
    })
    .await;
    settle().await;
    assert_eq!(dispatcher.count(), 1, "the instant fires once");
    let done = store.get_task(ORG, &task.id).await.unwrap().unwrap();
    log.record(format_args!("after the fire: {done:?}"));
    assert_eq!(
        done.status,
        ScheduledTaskStatus::Completed,
        "it ends completed"
    );
    assert_eq!(done.next_fire_at, None, "a completed task has no next fire");
    assert_eq!(done.last_fire_at, Some(at));
    assert_eq!(done.last_run_state, Some(RunState::Succeeded));

    // Neither time passing nor a restart fires it again.
    clock.advance(ChronoDuration::days(30));
    settle().await;
    second.stop().await;
    let third = RunningRunner::start(&db, &clock, &dispatcher, Some(300));
    settle().await;
    third.stop().await;
    assert_eq!(dispatcher.count(), 1, "a completed task never fires again");
    let runs = store.list_runs(ORG, &task.id, 10).await.unwrap();
    assert_eq!(runs.len(), 1, "one run row: {runs:?}");
    assert_eq!(runs[0].fire_at, at);
}

#[tokio::test(flavor = "multi_thread")]
#[file_serial(scheduled_tasks_runtime)]
async fn at_task_whose_instant_passed_during_downtime_fires_once() {
    let mut log = FailureLog::new("at-trigger", "downtime");
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let at = t0() + ChronoDuration::hours(1);
    let task = at_task("follow-up-missed", at);
    store.create_task(&task).await.expect("create the task");
    let dispatcher = StubFireDispatcher::always_succeeds();

    // The host is down at the instant and returns a day later: the misfire
    // reconciler (threshold 5 minutes) makes up the one fire.
    let clock = StubClock::new(at + ChronoDuration::days(1));
    let runner = RunningRunner::start(&db, &clock, &dispatcher, Some(300));
    wait_for("the make-up fire", || async { dispatcher.count() >= 1 }).await;
    wait_for("the task to be completed", || async {
        store
            .get_task(ORG, &task.id)
            .await
            .unwrap()
            .is_some_and(|task| task.status == ScheduledTaskStatus::Completed)
    })
    .await;
    settle().await;
    runner.stop().await;
    log.record(format_args!(
        "runs: {:?}",
        store.list_runs(ORG, &task.id, 10).await
    ));
    assert_eq!(
        dispatcher.count(),
        1,
        "the missed instant fires once on return"
    );
    let runs = store.list_runs(ORG, &task.id, 10).await.unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[file_serial(scheduled_tasks_runtime)]
async fn at_task_skipped_by_concurrency_policy_still_completes() {
    let mut log = FailureLog::new("at-trigger", "forbid-skip");
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let at = t0() + ChronoDuration::minutes(5);
    let mut task = at_task("follow-up-forbid", at);
    task.concurrency_policy = ConcurrencyPolicy::Forbid;
    store.create_task(&task).await.expect("create the task");
    // A run of the task still in flight makes the fire a skip.
    let in_flight = ah_domain_types::scheduled_task::ScheduledTaskRun {
        id: Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: ORG.to_string(),
        fire_at: t0() - ChronoDuration::hours(1),
        started_at: Some(t0()),
        ended_at: None,
        state: RunState::Running,
        target_session_id: None,
        target_task_id: None,
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: t0(),
    };
    store.create_run(&in_flight).await.expect("create the in-flight run");
    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    let runner = RunningRunner::start(&db, &clock, &dispatcher, None);
    clock.set(at + ChronoDuration::seconds(1));
    wait_for("the task to be completed", || async {
        store
            .get_task(ORG, &task.id)
            .await
            .unwrap()
            .is_some_and(|task| task.status == ScheduledTaskStatus::Completed)
    })
    .await;
    runner.stop().await;
    let done = store.get_task(ORG, &task.id).await.unwrap().unwrap();
    log.record(format_args!("task: {done:?}"));
    assert_eq!(done.last_run_state, Some(RunState::Skipped));
    assert_eq!(dispatcher.count(), 0, "a skipped fire dispatches nothing");
}

#[tokio::test(flavor = "multi_thread")]
#[file_serial(scheduled_tasks_runtime)]
async fn at_task_paused_through_its_instant_completes_without_a_fire() {
    let mut log = FailureLog::new("at-trigger", "paused-through");
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let at = t0() + ChronoDuration::minutes(5);
    let mut task = at_task("follow-up-held", at);
    // Held until after its instant: a hold is not caught up.
    task.status = ScheduledTaskStatus::Paused;
    task.paused_until = Some(at + ChronoDuration::minutes(10));
    task.next_fire_at = None;
    store.create_task(&task).await.expect("create the task");
    let clock = StubClock::new(t0());
    let dispatcher = StubFireDispatcher::always_succeeds();
    let runner = RunningRunner::start(&db, &clock, &dispatcher, None);
    clock.set(at + ChronoDuration::minutes(11));
    wait_for("the hold to end and the task to complete", || async {
        store
            .get_task(ORG, &task.id)
            .await
            .unwrap()
            .is_some_and(|task| task.status == ScheduledTaskStatus::Completed)
    })
    .await;
    settle().await;
    runner.stop().await;
    let done = store.get_task(ORG, &task.id).await.unwrap().unwrap();
    log.record(format_args!("task: {done:?}"));
    assert_eq!(done.next_fire_at, None);
    assert_eq!(
        dispatcher.count(),
        0,
        "the instant passed during the hold: no fire"
    );
}
