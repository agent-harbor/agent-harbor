// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runner-level regressions for the scheduler defects Enabled-Practices EP5
//! fixes (`specs/Scheduled-Tasks.md`; the real-server end-to-end cover is
//! `tests/e2e-tests/acp-client-runs-scenario/tests/scheduler_defects_e2e.rs`):
//!
//! - a REST `trigger`'s `Pending` run is dispatched, with its override prompt
//!   and labels (`2026-10-11-a-manual-scheduled-task-trigger-is-never-dispatched`,
//!   `2026-10-11-a-scheduled-trigger-ignores-its-override-prompt-and-labels`);
//! - a run whose dispatch started a task stays in flight until the task ends,
//!   `Forbid` skips against it, and it takes the task's outcome, a failure
//!   notifying once, as a timed-out run does (`2026-10-11-a-scheduled-run-leaves-the-in-flight-states-at-dispatch`,
//!   `2026-10-11-a-scheduled-runs-started-at-is-never-saved`,
//!   `2026-10-11-scheduled-run-failures-are-neither-classified-nor-notified`);
//! - a run a cancel ended keeps its state, and the schedule's last run state,
//!   when its task then fails
//!   (`2026-11-13-a-scheduled-run-ended-by-a-cancel-still-records-its-tasks-failed-as-the-schedules-last-run-state`);
//! - a task paused until an instant resumes then, without a catch-up
//!   (`2026-10-11-a-paused-scheduled-task-never-resumes-at-paused-until`);
//! - the history reaper runs at startup and daily on the Runner's clock
//!   (`2026-10-11-scheduled-task-run-history-is-never-reaped`).
//!
//! # Stand-ins
//!
//! The Runner is driven with the crate's [`StubClock`] (time is stepped past
//! each fire) and [`TrackingDispatcher`], a test [`FireDispatcher`] that
//! records what it was asked to launch and reports the downstream task's
//! outcome the test sets. It stands in for the server's dispatcher, which
//! launches real tasks and is covered end to end by the real-server test
//! above; here the subject is the Runner and its store, which are real
//! (SQLite file per test).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskRun, ScheduledTaskRunExtras, ScheduledTaskSpec,
    ScheduledTaskStatus,
};
use ah_local_db::{Database, PoolConfig, ScheduledTasksStore};
use ah_scheduled_tasks_runtime::{
    DispatchError, DispatchOutcome, FireDispatcher, Runner, RunnerConfig, TargetTaskOutcome,
    stubs::StubClock,
};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::json;
use serial_test::file_serial;
use tempfile::TempDir;
use uuid::Uuid;

const TENANT: &str = "00000000-0000-0000-0000-00000000000a";

async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let url = format!(
        "sqlite:{}",
        dir.path().join("scheduled_tasks.sqlite").display()
    );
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

fn every_minute_task(name: &str, next_fire_at: Option<DateTime<Utc>>) -> ScheduledTask {
    ScheduledTask {
        id: Uuid::now_v7().to_string(),
        org_id: TENANT.to_string(),
        name: name.to_string(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Interval {
                every_secs: 60,
                anchor_at: None,
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: json!({ "prompt": "stored prompt", "labels": { "kept": "yes" } }),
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

fn config() -> RunnerConfig {
    RunnerConfig {
        poll_interval: StdDuration::from_millis(50),
        log_tag: Some("defects".to_string()),
        misfire_lateness_threshold_secs: None,
        run_tracking_interval: StdDuration::from_millis(20),
        ..RunnerConfig::default()
    }
}

async fn wait_for<F, Fut>(what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = std::time::Instant::now();
    while start.elapsed() < StdDuration::from_secs(10) {
        if cond().await {
            return;
        }
        tokio::time::sleep(StdDuration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

/// One `notify_failure` call: `(run id, failure_reason)`.
type Notified = (String, Option<String>);

/// A dispatcher that "launches" `task-<n>` for every `Task` fire (recording
/// the payload it was given) and reports the outcome the test set for it.
#[derive(Clone, Default)]
struct TrackingDispatcher {
    launched: Arc<Mutex<Vec<serde_json::Value>>>,
    outcomes: Arc<Mutex<HashMap<String, TargetTaskOutcome>>>,
    /// `(run id, failure_reason)` per `notify_failure` call.
    notified: Arc<Mutex<Vec<Notified>>>,
}

impl TrackingDispatcher {
    fn launched(&self) -> Vec<serde_json::Value> {
        self.launched.lock().unwrap().clone()
    }

    fn finish(&self, task_id: &str, outcome: TargetTaskOutcome) {
        self.outcomes.lock().unwrap().insert(task_id.to_string(), outcome);
    }
}

#[async_trait]
impl FireDispatcher for TrackingDispatcher {
    async fn dispatch(
        &self,
        task: &ScheduledTask,
        _run: &ScheduledTaskRun,
    ) -> Result<DispatchOutcome, DispatchError> {
        let ScheduledTaskSpec::Task { task_payload_json } = &task.target else {
            return Err(DispatchError::Rejected("not a task target".into()));
        };
        let mut launched = self.launched.lock().unwrap();
        launched.push(task_payload_json.clone());
        Ok(DispatchOutcome {
            target_task_id: Some(format!("task-{}", launched.len())),
            in_flight: true,
            ..DispatchOutcome::default()
        })
    }

    async fn task_outcome(
        &self,
        _org_id: &str,
        task_id: &str,
    ) -> Result<Option<TargetTaskOutcome>, DispatchError> {
        Ok(self.outcomes.lock().unwrap().get(task_id).cloned())
    }

    async fn notify_failure(
        &self,
        _task: &ScheduledTask,
        run: &ScheduledTaskRun,
        failure_reason: Option<&str>,
        _error: &str,
    ) {
        self.notified
            .lock()
            .unwrap()
            .push((run.id.clone(), failure_reason.map(str::to_string)));
    }
}

/// The prompt of the `index`-th task the dispatcher launched.
fn launched_prompt(dispatcher: &TrackingDispatcher, index: usize) -> serde_json::Value {
    dispatcher.launched()[index]["prompt"].clone()
}

async fn run_of(store: &ScheduledTasksStore<'_>, run_id: &str) -> ScheduledTaskRun {
    store.get_run(TENANT, run_id).await.expect("read run").expect("the run")
}

/// A `Pending` run as `POST /scheduled-tasks/{id}/trigger` inserts it, with
/// an extras row carrying `override_prompt` and `labels`, is dispatched with
/// them applied to a copy of the payload; it records `started_at` and its
/// task, stays in flight until the task ends, and does not move
/// `next_fire_at`; under `Forbid` the scheduled fire after it is dispatched,
/// with the stored prompt.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn a_triggered_run_is_dispatched_with_its_override() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let far = t0() + ChronoDuration::days(30);
    // Under `Forbid`, an undispatched trigger stayed in flight and every
    // later fire was skipped against it.
    let task = ScheduledTask {
        concurrency_policy: ConcurrencyPolicy::Forbid,
        ..every_minute_task("triggered", Some(far))
    };
    store.create_task(&task).await.unwrap();
    let run = ScheduledTaskRun {
        id: Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: TENANT.to_string(),
        fire_at: t0(),
        started_at: None,
        ended_at: None,
        state: RunState::Pending,
        target_session_id: None,
        target_task_id: None,
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: t0(),
    };
    store.create_run(&run).await.unwrap();
    let extras = ScheduledTaskRunExtras {
        id: Uuid::now_v7().to_string(),
        run_id: run.id.clone(),
        org_id: TENANT.to_string(),
        override_prompt: Some("one-off prompt".to_string()),
        labels: vec!["urgent".to_string(), "team=ops".to_string()],
        created_at: t0(),
    };
    store.create_run_extras(&extras).await.unwrap();
    store
        .set_run_metadata(
            TENANT,
            &run.id,
            &json!({ "override_prompt_id": extras.id, "labels": extras.labels, "trigger_origin": "rest" }),
        )
        .await
        .unwrap();

    let clock = StubClock::new(t0());
    let dispatcher = TrackingDispatcher::default();
    let (runner, handle) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        config(),
    );
    let join = tokio::spawn(runner.run());

    wait_for("the triggered run's dispatch to be recorded", || async {
        run_of(&store, &run.id).await.target_task_id.is_some()
    })
    .await;
    let launched = dispatcher.launched();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0]["prompt"], json!("one-off prompt"));
    assert_eq!(
        launched[0]["labels"],
        json!({ "kept": "yes", "urgent": "", "team": "ops" })
    );
    let dispatched = run_of(&store, &run.id).await;
    assert_eq!(dispatched.state, RunState::Running);
    assert_eq!(dispatched.target_task_id.as_deref(), Some("task-1"));
    let started_at = dispatched.started_at.expect("the dispatch records started_at");
    assert!(started_at >= run.fire_at);
    // The stored target is unchanged and the schedule keeps its next fire
    // (the fire is recorded on the task just after its dispatch).
    wait_for("the trigger to be recorded on its task", || async {
        store.get_task(TENANT, &task.id).await.unwrap().unwrap().last_fire_at.is_some()
    })
    .await;
    let stored = store.get_task(TENANT, &task.id).await.unwrap().unwrap();
    assert_eq!(stored.target, task.target);
    assert_eq!(stored.next_fire_at, Some(far));
    assert_eq!(stored.last_fire_at, Some(run.fire_at));

    dispatcher.finish("task-1", TargetTaskOutcome::Succeeded);
    wait_for("the run to take its task's outcome", || async {
        run_of(&store, &run.id).await.state == RunState::Succeeded
    })
    .await;
    let done = run_of(&store, &run.id).await;
    assert!(done.ended_at.expect("ended_at") >= started_at);

    // The scheduled fire after the trigger is dispatched, not skipped.
    clock.set(far);
    wait_for("the scheduled fire after the trigger", || async {
        dispatcher.launched().len() == 2
    })
    .await;
    let runs = store.list_runs(TENANT, &task.id, 10).await.unwrap();
    assert!(
        runs.iter().all(|r| r.state != RunState::Skipped),
        "a fire after the trigger was skipped: {runs:?}"
    );
    assert_eq!(launched_prompt(&dispatcher, 1), json!("stored prompt"));

    let _ = handle.shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// A fire that started a task stays `Running`; under `Forbid` the next fire
/// is skipped while it runs; when the task fails the run fails with its
/// detail and one notification, and the following fire is dispatched.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn a_run_stays_in_flight_until_its_task_ends() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let first_fire = t0() + ChronoDuration::seconds(60);
    let task = ScheduledTask {
        concurrency_policy: ConcurrencyPolicy::Forbid,
        notify_on_failure: true,
        ..every_minute_task("forbid", Some(first_fire))
    };
    store.create_task(&task).await.unwrap();
    let clock = StubClock::new(t0());
    let dispatcher = TrackingDispatcher::default();
    let (runner, handle) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        config(),
    );
    let join = tokio::spawn(runner.run());

    clock.set(first_fire);
    wait_for("the first fire to be recorded", || async {
        store
            .list_runs(TENANT, &task.id, 10)
            .await
            .unwrap()
            .first()
            .is_some_and(|run| run.target_task_id.is_some())
    })
    .await;
    assert_eq!(dispatcher.launched().len(), 1);
    let runs = store.list_runs(TENANT, &task.id, 10).await.unwrap();
    let first = runs[0].clone();
    assert_eq!(first.state, RunState::Running, "{first:?}");
    assert_eq!(first.target_task_id.as_deref(), Some("task-1"));
    assert!(first.started_at.is_some(), "started_at is saved: {first:?}");

    // The next fire comes while task-1 still runs.
    clock.set(first_fire + ChronoDuration::seconds(60));
    wait_for("the Forbid skip", || async {
        store.list_runs(TENANT, &task.id, 10).await.unwrap().len() == 2
    })
    .await;
    let runs = store.list_runs(TENANT, &task.id, 10).await.unwrap();
    assert_eq!(runs[0].state, RunState::Skipped);
    assert_eq!(runs[0].skipped_reason.as_deref(), Some("ConcurrencyForbid"));
    assert_eq!(
        dispatcher.launched().len(),
        1,
        "Forbid launched a second task"
    );
    assert_eq!(run_of(&store, &first.id).await.state, RunState::Running);

    // The task fails: so does the run, notifying once.
    dispatcher.finish(
        "task-1",
        TargetTaskOutcome::Failed {
            detail: "downstream task task-1: 1 of 1 session(s) failed".into(),
        },
    );
    wait_for("the run to fail with its task", || async {
        run_of(&store, &first.id).await.state == RunState::Failed
    })
    .await;
    let failed = run_of(&store, &first.id).await;
    assert!(failed.error.as_deref().unwrap_or("").contains("session(s) failed"));
    assert_eq!(failed.failure_reason, None);
    assert_eq!(
        *dispatcher.notified.lock().unwrap(),
        vec![(first.id.clone(), None)]
    );

    // With nothing in flight, the following fire is dispatched.
    clock.set(first_fire + ChronoDuration::seconds(120));
    wait_for("the following fire", || async {
        dispatcher.launched().len() == 2
    })
    .await;

    let _ = handle.shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// A run that exceeds its task's `timeout_secs` ends `Failed(Timeout)`, its
/// task is cancelled, and — a terminal `Failed` like any other — a task with
/// `notify_on_failure` publishes one `ScheduledTaskFailed` for it
/// (`2026-10-11-scheduled-run-failures-are-neither-classified-nor-notified`).
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn a_timed_out_run_fails_and_notifies() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let first_fire = t0() + ChronoDuration::seconds(60);
    let task = ScheduledTask {
        timeout_secs: Some(300),
        notify_on_failure: true,
        ..every_minute_task("times-out", Some(first_fire))
    };
    store.create_task(&task).await.unwrap();
    let clock = StubClock::new(t0());
    let dispatcher = TrackingDispatcher::default();
    let (runner, handle) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        config(),
    );
    let join = tokio::spawn(runner.run());

    clock.set(first_fire);
    wait_for("the first fire to be recorded", || async {
        store
            .list_runs(TENANT, &task.id, 10)
            .await
            .unwrap()
            .first()
            .is_some_and(|run| run.target_task_id.is_some())
    })
    .await;
    let first = store.list_runs(TENANT, &task.id, 10).await.unwrap()[0].clone();
    assert_eq!(first.state, RunState::Running, "{first:?}");
    assert!(dispatcher.notified.lock().unwrap().is_empty());

    // Past `timeout_secs` from its start; task-1 never ends by itself.
    let started = first.started_at.expect("started_at");
    clock.set(started + ChronoDuration::seconds(301));
    wait_for("the run to time out", || async {
        run_of(&store, &first.id).await.state == RunState::Failed
    })
    .await;
    let failed = run_of(&store, &first.id).await;
    assert_eq!(
        failed.failure_reason.as_deref(),
        Some("Timeout"),
        "{failed:?}"
    );
    wait_for("the timeout's notification", || async {
        !dispatcher.notified.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        *dispatcher.notified.lock().unwrap(),
        vec![(first.id.clone(), Some("Timeout".to_string()))],
        "a timed-out run of a notify_on_failure task notifies once"
    );

    let _ = handle.shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

/// A dispatcher whose [`FireDispatcher::task_outcome`] first cancels the run
/// it is asked about, exactly as `manager.scheduled_task.cancel_run` does
/// (`update_run_state(.., Cancelled, ..)`), and then reports the run's task
/// `Failed`. It makes deterministic the race that
/// `Runner::track_running_runs` must lose gracefully: the run was listed
/// `Running`, and a cancel ended it before the task's outcome was written.
struct CancelledWhileReadingOutcome {
    pool: sqlx::AnyPool,
    run_id: String,
    /// The run id of each `notify_failure` call.
    notified: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl FireDispatcher for CancelledWhileReadingOutcome {
    async fn dispatch(
        &self,
        _task: &ScheduledTask,
        _run: &ScheduledTaskRun,
    ) -> Result<DispatchOutcome, DispatchError> {
        Err(DispatchError::Rejected(
            "this test dispatches nothing".into(),
        ))
    }

    async fn task_outcome(
        &self,
        org_id: &str,
        _task_id: &str,
    ) -> Result<Option<TargetTaskOutcome>, DispatchError> {
        ScheduledTasksStore::new(&self.pool)
            .update_run_state(org_id, &self.run_id, RunState::Cancelled, Some(t0()), None)
            .await
            .expect("cancel the run");
        Ok(Some(TargetTaskOutcome::Failed {
            detail: "downstream task task-1: 1 of 1 session(s) interrupted".into(),
        }))
    }

    async fn notify_failure(
        &self,
        _task: &ScheduledTask,
        run: &ScheduledTaskRun,
        _failure_reason: Option<&str>,
        _error: &str,
    ) {
        self.notified.lock().unwrap().push(run.id.clone());
    }
}

/// A run a cancel ended keeps its state when its task then reports `Failed`
/// (an agent that exits mid-cancel ends its session `interrupted`): the run
/// stays `Cancelled`, no `ScheduledTaskFailed` is published, and the
/// schedule's `last_run_state` is not overwritten with `Failed`
/// (`2026-11-13-a-scheduled-run-ended-by-a-cancel-still-records-its-tasks-failed-as-the-schedules-last-run-state`;
/// `specs/Scheduled-Tasks.md` § "Run history").
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn a_run_cancelled_before_its_task_fails_keeps_the_last_run_state() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let fire_at = t0();
    let task = ScheduledTask {
        notify_on_failure: true,
        ..every_minute_task("cancelled", None)
    };
    store.create_task(&task).await.unwrap();
    // The fire as the Runner records it at dispatch: in flight on task-1.
    let run = ScheduledTaskRun {
        id: Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: TENANT.to_string(),
        fire_at,
        started_at: Some(fire_at),
        ended_at: None,
        state: RunState::Running,
        target_session_id: None,
        target_task_id: Some("task-1".to_string()),
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: fire_at,
    };
    store.create_run(&run).await.unwrap();
    store
        .record_fire(&task, fire_at, RunState::Running, None, fire_at)
        .await
        .unwrap();
    let before = store.get_task(TENANT, &task.id).await.unwrap().unwrap();
    assert_eq!(before.last_fire_at, Some(fire_at));
    assert_eq!(before.last_run_state, Some(RunState::Running));

    let notified = Arc::new(Mutex::new(Vec::new()));
    let dispatcher = CancelledWhileReadingOutcome {
        pool: db.pool().clone(),
        run_id: run.id.clone(),
        notified: notified.clone(),
    };
    let (runner, _handle) = Runner::new(
        db.pool().clone(),
        StubClock::new(fire_at + ChronoDuration::seconds(30)),
        dispatcher,
        config(),
    );

    let ended = runner.track_running_runs().await;

    let after_run = run_of(&store, &run.id).await;
    assert_eq!(after_run.state, RunState::Cancelled, "{after_run:?}");
    assert_eq!(
        after_run.error, None,
        "the cancel's row was rewritten: {after_run:?}"
    );
    assert!(
        notified.lock().unwrap().is_empty(),
        "a cancelled run published ScheduledTaskFailed"
    );
    let after = store.get_task(TENANT, &task.id).await.unwrap().unwrap();
    assert_eq!(
        after.last_run_state, before.last_run_state,
        "the schedule recorded the task's Failed for a run a cancel ended"
    );
    assert_eq!(
        ended, 0,
        "a run the cancel ended was counted as ended by its task"
    );
}

/// A task paused until an instant is resumed when the instant passes —
/// `Enabled`, `paused_until` cleared, `next_fire_at` after the resume — and
/// the fires the pause covered (including a stale `next_fire_at`) are not
/// caught up.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn a_task_paused_until_an_instant_resumes_without_catch_up() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let until = t0() + ChronoDuration::seconds(5);
    let task = ScheduledTask {
        status: ScheduledTaskStatus::Paused,
        paused_until: Some(until),
        ..every_minute_task("paused", Some(t0() + ChronoDuration::seconds(1)))
    };
    store.create_task(&task).await.unwrap();
    // And one held while `Enabled`, whose stale fire must not be released.
    let held = ScheduledTask {
        paused_until: Some(until),
        ..every_minute_task("held", Some(t0() + ChronoDuration::seconds(1)))
    };
    store.create_task(&held).await.unwrap();
    let clock = StubClock::new(t0());
    let dispatcher = TrackingDispatcher::default();
    let (runner, handle) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        config(),
    );
    let join = tokio::spawn(runner.run());

    let resumed_at = t0() + ChronoDuration::seconds(130);
    clock.set(resumed_at);
    for id in [&task.id, &held.id] {
        wait_for("the task to resume at paused_until", || async {
            let row = store.get_task(TENANT, id).await.unwrap().unwrap();
            row.status == ScheduledTaskStatus::Enabled && row.paused_until.is_none()
        })
        .await;
        let row = store.get_task(TENANT, id).await.unwrap().unwrap();
        let next = row.next_fire_at.expect("a next fire");
        assert!(
            next > resumed_at,
            "the next fire {next} is not after the resume"
        );
    }
    tokio::time::sleep(StdDuration::from_millis(300)).await;
    assert!(
        dispatcher.launched().is_empty(),
        "a catch-up fire was dispatched"
    );
    for id in [&task.id, &held.id] {
        assert!(store.list_runs(TENANT, id, 10).await.unwrap().is_empty());
    }

    let _ = handle.shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}

async fn insert_terminal_runs(
    store: &ScheduledTasksStore<'_>,
    task: &ScheduledTask,
    from: i64,
    n: i64,
) {
    for i in from..from + n {
        let at = t0() - ChronoDuration::hours(48) + ChronoDuration::minutes(i);
        store
            .create_run(&ScheduledTaskRun {
                id: Uuid::now_v7().to_string(),
                scheduled_task_id: task.id.clone(),
                org_id: TENANT.to_string(),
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
            })
            .await
            .unwrap();
    }
}

/// With `max_runs = 2`, five runs are trimmed to the newest two by the pass
/// the Runner makes when it starts, and three more by the pass a day later on
/// its clock — not before.
#[tokio::test]
#[file_serial(scheduled_tasks_runtime)]
async fn the_history_reaper_runs_at_startup_and_daily() {
    let (db, _dir) = fresh_db().await;
    let store = ScheduledTasksStore::new(db.pool());
    let task = ScheduledTask {
        history_retention: HistoryRetention {
            max_runs: Some(2),
            max_age_days: None,
        },
        ..every_minute_task("reaped", None)
    };
    store.create_task(&task).await.unwrap();
    insert_terminal_runs(&store, &task, 0, 5).await;
    let clock = StubClock::new(t0());
    let dispatcher = TrackingDispatcher::default();
    let (runner, handle) = Runner::new(
        db.pool().clone(),
        clock.clone(),
        dispatcher.clone(),
        config(),
    );
    let join = tokio::spawn(runner.run());

    wait_for("the startup reaper pass", || async {
        store.list_runs(TENANT, &task.id, 10).await.unwrap().len() == 2
    })
    .await;
    let kept: Vec<_> = store
        .list_runs(TENANT, &task.id, 10)
        .await
        .unwrap()
        .iter()
        .map(|r| r.fire_at)
        .collect();
    let newest = t0() - ChronoDuration::hours(48);
    assert_eq!(
        kept,
        vec![
            newest + ChronoDuration::minutes(4),
            newest + ChronoDuration::minutes(3)
        ]
    );

    insert_terminal_runs(&store, &task, 5, 3).await;
    tokio::time::sleep(StdDuration::from_millis(300)).await;
    assert_eq!(
        store.list_runs(TENANT, &task.id, 10).await.unwrap().len(),
        5,
        "the reaper ran again before a day passed"
    );
    clock.set(t0() + ChronoDuration::hours(24) + ChronoDuration::seconds(1));
    wait_for("the daily reaper pass", || async {
        store.list_runs(TENANT, &task.id, 10).await.unwrap().len() == 2
    })
    .await;

    let _ = handle.shutdown_tx.send(());
    let _ = tokio::time::timeout(StdDuration::from_secs(2), join).await;
}
