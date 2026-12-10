// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Scheduler [`Runner`] — the background tokio task that drives
//! Scheduled Tasks (Phase S.4).
//!
//! See the crate-level docstring for the high-level loop description.
//! Production callers spawn the Runner via [`Runner::new`] +
//! [`tokio::spawn`]; tests use the same construction but drive the
//! [`crate::stubs::StubClock`] manually to advance time past each
//! scheduled fire.
//!
//! The Runner is intentionally non-`Clone`: there is exactly one
//! instance per process (or per tenant in multi-tenant deployments).
//! It owns its own [`tokio::sync::mpsc::UnboundedReceiver`] for
//! wake-up events; the [`RunnerHandle`] returned from [`Runner::new`]
//! carries the matching `UnboundedSender` so REST PATCH handlers can
//! signal "the schedule changed; re-poll".

use std::sync::Arc;
use std::time::Instant;

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, MisfirePolicy, RunState, ScheduleTrigger, ScheduledTask, ScheduledTaskRun,
    ScheduledTaskRunExtras, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::dialect::portable;
use ah_local_db::{ScheduledTasksDbError, ScheduledTasksStore};
use ah_scheduled_tasks_parser::{
    next_fire_for_task, preview_fires_for_task_until, preview_fires_until_cap,
    scheduled_next_fire_at,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use sqlx::AnyPool;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

use crate::clock::Clock;
use crate::fire_dispatcher::{FireDispatcher, TargetTaskOutcome};
use crate::retention::reap_history;

// ---------------------------------------------------------------------
// RunnerConfig
// ---------------------------------------------------------------------

/// Configuration for a [`Runner`] instance.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// How often the Runner re-polls the store even when no fire is
    /// imminent.  Defaults to 5 seconds, matching the
    /// `S.4` deliverables in the milestone plan.
    pub poll_interval: std::time::Duration,

    /// Optional log tag — the Runner attaches it to every log line so
    /// multi-tenant deployments can distinguish concurrent Runners in
    /// the same log stream.  When `None`, defaults to `"scheduler"`.
    pub log_tag: Option<String>,

    /// How late a missed fire must be (in seconds) before the
    /// misfire reconciler treats it as actually missed.  `None`
    /// disables the reconciler entirely (any historical
    /// `next_fire_at` in the past is treated as a normal due-now
    /// claim by the main loop).  `Some(300)` (the default) lines up
    /// with the spec's `scheduled_tasks.misfire_lateness_threshold_secs`
    /// host config.
    ///
    /// See [`Runner::misfire_reconcile`] for the semantics.
    pub misfire_lateness_threshold_secs: Option<u32>,

    /// Phase S.4 Wave B: cross-host PATCH wakeup "wake-then-relax"
    /// window.  When the Runner observes any wakeup signal (either via
    /// the in-process `wakeup_rx` channel or by draining a row from
    /// `scheduled_tasks_wakeup_signals`), it shortens its sleep
    /// horizon to [`Self::wakeup_burst_interval`] for the duration of
    /// this window.  Rationale: a recent PATCH on another host means
    /// more touches are likely imminent (resume reapers, retries, etc.),
    /// so we poll faster until the dust settles.
    ///
    /// `None` disables the burst mechanism entirely (sleep horizon
    /// always uses `poll_interval`).  Defaults to `Some(1 s)`.
    pub wakeup_burst_window: Option<std::time::Duration>,

    /// Phase S.4 Wave B: the shortened sleep horizon used while the
    /// Runner is inside its [`Self::wakeup_burst_window`] after a
    /// recent wakeup observation.  Only consulted when
    /// `wakeup_burst_window` is `Some`.  Defaults to `Some(50 ms)`.
    ///
    /// `None` falls back to `poll_interval` even while the burst
    /// window is open -- equivalent to `wakeup_burst_window = None`
    /// but kept as a separate field so an operator can express
    /// "shorten the horizon but only to X" without re-tuning the
    /// window length.
    pub wakeup_burst_interval: Option<std::time::Duration>,

    /// Phase S.4 Wave B: how often the Runner sweeps consumed
    /// wakeup-signal rows older than [`Self::wakeup_signal_retention`].
    /// `None` disables the reaper (rows accumulate forever -- only
    /// recommended in tests).  Defaults to `Some(60 s)`.
    pub wakeup_reaper_interval: Option<std::time::Duration>,

    /// Phase S.4 Wave B: how long consumed wakeup-signal rows are
    /// kept around as a debugging trail before the reaper deletes
    /// them.  Defaults to 24 hours.
    pub wakeup_signal_retention: std::time::Duration,

    /// How often the history reaper applies every task's
    /// `history_retention`, measured on the Runner's [`Clock`] (spec §
    /// "History retention": "Pruning runs daily"). The first pass runs when
    /// the Runner starts. `None` disables the reaper. Defaults to 24 hours.
    pub history_reaper_interval: Option<std::time::Duration>,

    /// The least real time between two passes that follow in-flight runs'
    /// downstream tasks ([`Runner::track_running_runs`]); the loop's own
    /// cadence (`poll_interval`, or the burst interval after a wakeup) is the
    /// upper bound. Defaults to 1 second.
    pub run_tracking_interval: std::time::Duration,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            poll_interval: std::time::Duration::from_secs(5),
            log_tag: None,
            misfire_lateness_threshold_secs: Some(300),
            wakeup_burst_window: Some(std::time::Duration::from_secs(1)),
            wakeup_burst_interval: Some(std::time::Duration::from_millis(50)),
            wakeup_reaper_interval: Some(std::time::Duration::from_secs(60)),
            wakeup_signal_retention: std::time::Duration::from_secs(24 * 60 * 60),
            history_reaper_interval: Some(std::time::Duration::from_secs(24 * 60 * 60)),
            run_tracking_interval: std::time::Duration::from_secs(1),
        }
    }
}

// ---------------------------------------------------------------------
// RunnerError
// ---------------------------------------------------------------------

/// Terminal errors the Runner surfaces from [`Runner::run`].
///
/// Per-fire errors (dispatch failure, parser failure on a specific
/// row's schedule) are logged + recorded on the run row without
/// aborting the loop; only catastrophic store-level errors propagate
/// up here.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// The store returned an error on a top-level call (e.g. `due_now`).
    /// The Runner does not attempt to retry these — the host's
    /// supervisor decides whether to restart.
    #[error("store error: {0}")]
    Store(#[from] ScheduledTasksDbError),
}

// ---------------------------------------------------------------------
// RunnerHandle
// ---------------------------------------------------------------------

/// Caller-side handle for a running [`Runner`].
///
/// `wakeup_tx` is the channel REST PATCH handlers send `()` on when
/// they change a row's `schedule` field; the Runner re-polls
/// immediately on receipt so the next fire is not delayed by the
/// `poll_interval`.
///
/// `shutdown_tx` is the [`tokio::sync::oneshot`] used to request a
/// graceful exit.  The Runner finishes any in-flight dispatch and then
/// returns from `run()` with `Ok(())`.
///
/// The handle is `Clone` only insofar as the `wakeup_tx` is —
/// `shutdown_tx` is `oneshot::Sender<()>` which is not `Clone` so the
/// caller is responsible for keeping it alive until they want to stop
/// the Runner.
pub struct RunnerHandle {
    /// Send `()` to wake the Runner from its sleep horizon and trigger
    /// an immediate re-poll.  Used by the REST PATCH handler when it
    /// touches the `schedule` field on a row.
    pub wakeup_tx: mpsc::UnboundedSender<()>,

    /// Send `()` to ask the Runner to exit gracefully.  The Runner
    /// finishes its current iteration (if any) and returns `Ok(())`
    /// from `run()`.
    pub shutdown_tx: oneshot::Sender<()>,
}

// ---------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------

/// The Scheduler runtime driver.
///
/// Generic over a [`Clock`] and a [`FireDispatcher`] so tests can
/// drive the loop with [`crate::stubs::StubClock`] +
/// [`crate::stubs::StubFireDispatcher`] without touching real time or
/// the REST surface.
///
/// Construct via [`Runner::new`] which also returns a [`RunnerHandle`]
/// the caller stores on `AppState` (or analogous) so REST handlers can
/// signal wake-ups.  Drive via [`Runner::run`] (typically inside
/// [`tokio::spawn`]).
pub struct Runner<C: Clock, F: FireDispatcher> {
    pool: AnyPool,
    clock: Arc<C>,
    dispatcher: Arc<F>,
    config: RunnerConfig,
    wakeup_rx: mpsc::UnboundedReceiver<()>,
    shutdown_rx: oneshot::Receiver<()>,
    /// Phase S.4 Wave B: real-wallclock instant of the most recent
    /// wakeup observation (in-process channel OR DB-drained signal).
    /// `None` until the first observation.  The sleep-horizon
    /// computation consults this to decide whether to use the
    /// shortened `wakeup_burst_interval` instead of `poll_interval`.
    last_wakeup_observed_at: Option<Instant>,
    /// Phase S.4 Wave B: real-wallclock instant of the most recent
    /// `prune_consumed_wakeup_signals` call.  `None` until the first
    /// sweep; gates the reaper to its configured cadence.
    last_wakeup_reaper_at: Option<Instant>,
    /// Clock instant of the most recent history-reaper pass; `None` until
    /// the first (at startup).
    last_history_reap_at: Option<DateTime<Utc>>,
    /// Real-wallclock instant of the most recent
    /// [`Runner::track_running_runs`] pass.
    last_run_tracking_at: Option<Instant>,
}

impl<C: Clock, F: FireDispatcher> Runner<C, F> {
    /// Construct a new Runner.
    ///
    /// Returns the Runner itself (which the caller passes to
    /// `tokio::spawn(runner.run())`) plus a [`RunnerHandle`] for the
    /// wake-up + shutdown channels.
    ///
    /// `pool` is the database pool from `ah-local-db::Database::pool`.
    /// The Runner builds a fresh [`ScheduledTasksStore`] from the pool
    /// on each iteration; the pool itself is `Clone` (it's an
    /// `Arc`-backed handle internally).
    pub fn new(
        pool: AnyPool,
        clock: C,
        dispatcher: F,
        config: RunnerConfig,
    ) -> (Self, RunnerHandle) {
        let (wakeup_tx, wakeup_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let runner = Self {
            pool,
            clock: Arc::new(clock),
            dispatcher: Arc::new(dispatcher),
            config,
            wakeup_rx,
            shutdown_rx,
            last_wakeup_observed_at: None,
            last_wakeup_reaper_at: None,
            last_history_reap_at: None,
            last_run_tracking_at: None,
        };
        let handle = RunnerHandle {
            wakeup_tx,
            shutdown_tx,
        };
        (runner, handle)
    }

    fn log_tag(&self) -> &str {
        self.config.log_tag.as_deref().unwrap_or("scheduler")
    }

    /// Drive the scheduler loop until `shutdown_rx` resolves.
    ///
    /// One iteration:
    ///
    ///   1. Read [`ScheduledTasksStore::due_now`] for the clock's current
    ///      `now`.
    ///   2. For each due row, call [`Runner::process_due_row`].
    ///   3. Compute the next sleep horizon (`min(now + poll_interval,
    ///      earliest next_fire_at across enabled rows)`).
    ///   4. `tokio::select!` on `clock.sleep_until(horizon)`,
    ///      `wakeup_rx.recv()`, and `shutdown_rx`.
    ///
    /// Returns when `shutdown_rx` resolves; never panics on per-row
    /// errors (they are logged + recorded on the run row).
    pub async fn run(mut self) -> Result<(), RunnerError> {
        let tag = self.log_tag().to_string();
        info!(target: "ah_scheduled_tasks_runtime", tag = %tag, "Runner started");
        // Give every `Enabled` task stored with no `next_fire_at` (by a
        // build before the next-fire fix) its next fire, before anything
        // reads `next_fire_at`: `misfire_reconcile` and `due_now` skip such
        // rows, so without it they never fire.
        let now = self.clock.now();
        self.repair_missing_next_fires(now).await;
        // S.5: reconcile missed fires before entering the main loop.
        // Per-row failures are logged but don't abort startup --
        // catastrophic store errors propagate via `?`.
        if self.config.misfire_lateness_threshold_secs.is_some() {
            let now = self.clock.now();
            if let Err(e) = self.misfire_reconcile(now).await {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, error = %e, "misfire_reconcile failed; entering main loop anyway");
            }
        }
        loop {
            // 0. Resume tasks whose `paused_until` has passed, before the
            //    due query, so a released hold fires on its recomputed
            //    schedule rather than catching up a stale fire.
            let now = self.clock.now();
            self.resume_held_tasks(now).await;

            // 1. Read due rows + process each.
            let due = {
                let store = ScheduledTasksStore::new(&self.pool);
                match store.due_now(now).await {
                    Ok(rows) => rows,
                    Err(e) => {
                        warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, error = %e, "due_now failed; sleeping one poll interval before retry");
                        // Don't propagate transient store errors; just
                        // wait one poll interval and try again.  Test
                        // observability: this branch logs warn! so a
                        // failing store surfaces in the logs.
                        if self
                            .sleep_with_signals(
                                now + ChronoDuration::from_std(self.config.poll_interval)
                                    .unwrap_or(ChronoDuration::seconds(5)),
                            )
                            .await
                        {
                            break;
                        }
                        continue;
                    }
                }
            };
            for row in due {
                // A due row still carrying a passed `paused_until` was held:
                // it resumes (fresh `next_fire_at`) instead of releasing the
                // stale fire the hold covered. The sweep above handles it
                // too; this closes the window of a clock that moved between
                // the two.
                if row.paused_until.is_some() {
                    self.resume_held_task(&row, now).await;
                    continue;
                }
                self.process_due_row(row, now).await;
            }

            // 1a. Dispatch the `Pending` runs a REST `trigger` queued.
            self.dispatch_pending_runs(self.clock.now()).await;

            // 1a'. End the runs whose downstream task has ended.
            self.maybe_track_running_runs().await;

            // 1b. (S.8) Sweep for runs whose per-task `timeout_secs`
            //     has elapsed; flip them to Failed(failure_reason="Timeout")
            //     and call the dispatcher's best-effort cancel hook.
            //     Errors are logged but never abort the loop.
            self.timeout_watch(self.clock.now()).await;

            // 1c. (S.4 Wave B) Drain cross-host wakeup signals so a
            //     PATCH that landed on another host shortens this
            //     Runner's next sleep horizon to
            //     `wakeup_burst_interval`.  Errors are logged but
            //     never abort the loop -- the in-process channel +
            //     natural poll interval are the fallback.
            self.drain_wakeup_signals().await;

            // 1d. (S.4 Wave B) Periodic reaper for consumed
            //     wakeup-signal rows older than the retention window.
            //     Gated to `wakeup_reaper_interval` real-time cadence.
            self.maybe_reap_wakeup_signals().await;

            // 1e. The daily history reaper (`history_retention`).
            self.maybe_reap_history(self.clock.now()).await;

            // 2. Compute sleep horizon.
            let horizon = {
                let store = ScheduledTasksStore::new(&self.pool);
                self.compute_sleep_horizon(&store, self.clock.now()).await
            };

            // 3. Sleep until horizon OR signal arrives.
            if self.sleep_with_signals(horizon).await {
                break;
            }
        }
        info!(target: "ah_scheduled_tasks_runtime", tag = %tag, "Runner exiting");
        Ok(())
    }

    /// Process one due row: enforce the configured concurrency
    /// policy; claim the fire by inserting a `Pending` run row; on
    /// `DuplicateFire` skip (another host has the claim).  Otherwise
    /// dispatch it ([`Self::dispatch_claimed_run`]), then record the fire
    /// and the recomputed `next_fire_at` on the task.
    async fn process_due_row(&self, row: ScheduledTask, now: DateTime<Utc>) {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let fire_at = match row.next_fire_at {
            Some(t) => t,
            None => {
                // Defensive: due_now never returns rows with NULL
                // next_fire_at, so this branch only fires if a row
                // changed between the SELECT and our consumption.
                debug!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, "due row had NULL next_fire_at; skipping");
                return;
            }
        };

        // 0. A practice-owned task fires only while its owner is effective
        //    (the fire-time check), and that is decided before the
        //    concurrency policy acts: a `Replace` fire that races a disable
        //    must not cancel the previous run's task (which its `on_retire`
        //    may let finish) on the way to being skipped.
        if let Some(reason) = self.owner_skip_reason(&row).await {
            if let Err(e) = self.record_skipped_row(&row, fire_at, reason, now).await {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, error = %e, "failed to insert the skipped row of a practice-owned fire");
            }
            self.record_fire(&row, fire_at, RunState::Skipped, true).await;
            return;
        }

        // 0b. (S.5) Enforce the concurrency policy BEFORE allocating a
        //    fire claim.  Allow lets the dispatch proceed unchanged.
        //    Forbid records a Skipped(ConcurrencyForbid) row + bails.
        //    Replace flips every in-flight run to Replaced + cancels its
        //    downstream task, then falls through to the normal
        //    claim+dispatch path.  A run is in flight from its claim until
        //    its downstream task ends, so both policies see a previous fire
        //    whose task is still running.
        match row.concurrency_policy {
            ConcurrencyPolicy::Allow => {}
            ConcurrencyPolicy::Forbid => {
                match store.has_in_flight_run(&row.org_id, &row.id).await {
                    Ok(true) => {
                        if let Err(e) =
                            self.record_skipped_row(&row, fire_at, "ConcurrencyForbid", now).await
                        {
                            warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, error = %e, "failed to insert Skipped(ConcurrencyForbid) row");
                        }
                        // Advance the schedule + bookkeeping like a
                        // regular fire would so the row's
                        // next_fire_at moves past `fire_at`.
                        self.record_fire(&row, fire_at, RunState::Skipped, true).await;
                        return;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, error = %e, "has_in_flight_run failed; proceeding as if no in-flight run");
                    }
                }
            }
            ConcurrencyPolicy::Replace => self.replace_in_flight_runs(&row).await,
        }

        // 1. Claim the fire: INSERT a Pending run row.
        let pending_run = new_run(&row, fire_at, now, None);
        match store.create_run(&pending_run).await {
            Ok(()) => {}
            Err(ScheduledTasksDbError::DuplicateFire {
                scheduled_task_id,
                fire_at,
            }) => {
                info!(
                    target: "ah_scheduled_tasks_runtime",
                    tag = %tag,
                    task_id = %scheduled_task_id,
                    fire_at = %fire_at,
                    "claimed by another host; skipping fire"
                );
                // Multi-host coordination: another host already
                // claimed this fire.  Do NOT recompute next_fire_at —
                // the host that successfully claimed will do that.
                return;
            }
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, error = %e, "failed to insert Pending run row; skipping");
                return;
            }
        }

        // 2-4. Dispatch (its owner already checked), then record the fire
        //      and the next one.
        let state = self.dispatch_claimed_run(&row, pending_run, true).await;
        self.record_fire(&row, fire_at, state, true).await;
    }

    /// Flip every in-flight run of `task` to `Replaced` and cancel its
    /// downstream task (`ConcurrencyPolicy::Replace`). Errors are logged and
    /// never abort the new fire: the run row's `Replaced` state is the
    /// authoritative signal.
    async fn replace_in_flight_runs(&self, task: &ScheduledTask) {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let in_flight = match store.list_in_flight_run_ids(&task.org_id, &task.id).await {
            Ok(in_flight) => in_flight,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "list_in_flight_run_ids failed; proceeding without cancellation");
                return;
            }
        };
        let cancel_now = self.clock.now();
        for (old_run_id, target_task_id) in &in_flight {
            if let Err(e) = store.mark_run_replaced(&task.org_id, old_run_id, cancel_now).await {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, run_id = %old_run_id, error = %e, "failed to flip older run to Replaced");
            }
            if let Err(e) = self.dispatcher.cancel(&task.org_id, target_task_id.as_deref()).await {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, run_id = %old_run_id, error = %e, "dispatcher.cancel reported error; continuing");
            }
        }
    }

    /// Dispatch a claimed (`Pending`) run of `task` and record the outcome on
    /// the run row; the state the run is left in.
    ///
    /// 1. Unless `owner_checked` (a scheduled fire checks before its
    ///    concurrency policy acts), a practice-owned task's run is skipped
    ///    ([`Self::owner_skip_reason`]) when its owner is not effective.
    /// 2. The run leaves `Pending` for `Running` with its `started_at`, in one
    ///    conditional statement ([`ScheduledTasksStore::claim_pending_run`]);
    ///    a run another runner claimed first, or one replaced or cancelled
    ///    meanwhile, is not dispatched.
    /// 3. A one-off trigger's extras (override prompt, labels) are applied to
    ///    a copy of the target ([`apply_run_extras`]); the dispatcher runs it.
    /// 4. A dispatch that started a downstream task leaves the run `Running`
    ///    with the task's ID until the task ends
    ///    ([`Self::track_running_runs`]); any other success ends it
    ///    `Succeeded`; a failure ends it `Failed` with its structured
    ///    `failure_reason` and, for a task with `notify_on_failure`, a
    ///    `ScheduledTaskFailed` notification.
    async fn dispatch_claimed_run(
        &self,
        task: &ScheduledTask,
        run: ScheduledTaskRun,
        owner_checked: bool,
    ) -> RunState {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        if !owner_checked {
            if let Some(reason) = self.owner_skip_reason(task).await {
                if let Err(e) =
                    store.skip_pending_run(&task.org_id, &run.id, reason, self.clock.now()).await
                {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, run_id = %run.id, error = %e, "failed to skip the run");
                }
                return RunState::Skipped;
            }
        }
        let started_at = self.clock.now();
        match store.claim_pending_run(&task.org_id, &run.id, started_at).await {
            Ok(true) => {}
            Ok(false) => {
                debug!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, run_id = %run.id, "run left Pending before its dispatch; not dispatching");
                return self
                    .read_run_state(&task.org_id, &run.id)
                    .await
                    .unwrap_or(RunState::Skipped);
            }
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, run_id = %run.id, error = %e, "failed to claim the run; not dispatching");
                return RunState::Pending;
            }
        }
        let running_run = ScheduledTaskRun {
            state: RunState::Running,
            started_at: Some(started_at),
            ..run
        };
        let target = match self.with_run_extras(task, &running_run).await {
            Ok(target) => target,
            Err(error) => {
                self.fail_run(task, &running_run, None, &error).await;
                return RunState::Failed;
            }
        };
        match self.dispatcher.dispatch(&target, &running_run).await {
            Ok(outcome) => {
                let finished = (!outcome.in_flight).then(|| self.clock.now());
                match store
                    .record_run_dispatch(
                        &task.org_id,
                        &running_run.id,
                        outcome.target_session_id.as_deref(),
                        outcome.target_task_id.as_deref(),
                        outcome.metadata.as_ref(),
                        finished,
                    )
                    .await
                {
                    Ok(true) => {
                        if finished.is_some() {
                            RunState::Succeeded
                        } else {
                            RunState::Running
                        }
                    }
                    Ok(false) => {
                        // Replaced, cancelled or timed out while the dispatch
                        // ran; that state stands.
                        self.read_run_state(&task.org_id, &running_run.id)
                            .await
                            .unwrap_or(RunState::Running)
                    }
                    Err(e) => {
                        warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, run_id = %running_run.id, error = %e, "failed to record the dispatch");
                        RunState::Running
                    }
                }
            }
            Err(err) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, run_id = %running_run.id, error = %err, "dispatch failed");
                let error = format!("dispatch failed: {err}");
                self.fail_run(task, &running_run, err.failure_reason(), &error).await;
                RunState::Failed
            }
        }
    }

    /// End a `Running` run `Failed` with `error` and `failure_reason`, and
    /// publish the `ScheduledTaskFailed` notification when `task` opted in
    /// (`notify_on_failure`).
    async fn fail_run(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
        failure_reason: Option<&str>,
        error: &str,
    ) {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        match store
            .finish_running_run(
                &task.org_id,
                &run.id,
                RunState::Failed,
                self.clock.now(),
                Some(error),
                failure_reason,
            )
            .await
        {
            Ok(true) => {
                if task.notify_on_failure {
                    self.dispatcher.notify_failure(task, run, failure_reason, error).await;
                }
            }
            Ok(false) => {}
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, run_id = %run.id, error = %e, "failed to write Failed state");
            }
        }
    }

    /// `task` with the one-off extras of `run` (a `trigger`'s override prompt
    /// and labels) applied to its target; `task` itself for a run without
    /// extras. An extras row the run points at that cannot be read fails the
    /// run rather than dispatching the stored prompt in its place.
    async fn with_run_extras(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
    ) -> Result<ScheduledTask, String> {
        let points_at_extras = run
            .metadata_json
            .as_ref()
            .and_then(|meta| meta.get("override_prompt_id"))
            .is_some_and(|id| !id.is_null());
        if !points_at_extras {
            return Ok(task.clone());
        }
        let store = ScheduledTasksStore::new(&self.pool);
        match store.get_run_extras(&task.org_id, &run.id).await {
            Ok(Some(extras)) => Ok(apply_run_extras(task, &extras)),
            Ok(None) => Err(format!(
                "run {} names an override that does not exist",
                run.id
            )),
            Err(e) => Err(format!("could not read the run's override: {e}")),
        }
    }

    /// Publish `ScheduledTaskFailed` for a run the timeout watcher ended, when
    /// its task set `notify_on_failure`. Read failures are logged: the run's
    /// `Failed(Timeout)` state is already recorded.
    async fn notify_timed_out_run(&self, org_id: &str, run_id: &str, detail: &str) {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let run = match store.get_run(org_id, run_id).await {
            Ok(Some(run)) => run,
            Ok(None) => return,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %run_id, error = %e, "timeout_watch: could not read the timed-out run to notify");
                return;
            }
        };
        match store.get_task(org_id, &run.scheduled_task_id).await {
            Ok(Some(task)) if task.notify_on_failure => {
                self.dispatcher.notify_failure(&task, &run, Some("Timeout"), detail).await;
            }
            Ok(_) => {}
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %run_id, error = %e, "timeout_watch: could not read the timed-out run's task to notify");
            }
        }
    }

    async fn read_run_state(&self, org_id: &str, run_id: &str) -> Option<RunState> {
        let store = ScheduledTasksStore::new(&self.pool);
        store.get_run(org_id, run_id).await.ok().flatten().map(|r| r.state)
    }

    /// Record a fire of `task` due at `fire_at` that left its run in
    /// `state`: `last_fire_at`, `last_run_state` and, when `advance`, the
    /// next fire after now (plus one second, so two fires that landed in the
    /// same poll tick don't coalesce), jittered per task
    /// ([`next_fire_for_task`]). Only those columns are written
    /// ([`ScheduledTasksStore::record_fire`]).
    async fn record_fire(
        &self,
        task: &ScheduledTask,
        fire_at: DateTime<Utc>,
        state: RunState,
        advance: bool,
    ) {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let now = self.clock.now();
        let next = advance.then(|| {
            match next_fire_for_task(task, now + ChronoDuration::seconds(1)) {
                Ok(t) => Some(t),
                Err(e) => {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "failed to compute next_fire_at; setting NULL (schedule exhausted or invalid)");
                    None
                }
            }
        });
        if let Err(e) = store.record_fire(task, fire_at, state, next, now).await {
            warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "failed to record the fire on the task row");
        }
    }

    /// The fire-time check of a practice-owned task: why a fire of `task`
    /// must be skipped, or `None` when it may proceed (always for a manual
    /// task). A practice-owned task fires only while its owner is effective
    /// ([`FireDispatcher::owner_is_effective`]): a fire that races a disable
    /// is skipped (`OwnerNotEffective`) before anything is dispatched, even
    /// if reconciliation has not retired the task yet. A check that cannot be
    /// made skips the fire too (`OwnerCheckFailed`): a schedule whose
    /// practice may be off must not fire.
    async fn owner_skip_reason(&self, task: &ScheduledTask) -> Option<&'static str> {
        task.owner.as_ref()?;
        let tag = self.log_tag();
        let reason = match self.dispatcher.owner_is_effective(task).await {
            Ok(true) => return None,
            Ok(false) => "OwnerNotEffective",
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "the owner fire-time check failed; skipping the fire");
                "OwnerCheckFailed"
            }
        };
        info!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, reason, "practice-owned fire skipped at fire time");
        Some(reason)
    }

    /// Insert a `Skipped` row carrying a structured `skipped_reason`.
    ///
    /// Used by [`ConcurrencyPolicy::Forbid`] (reason `"ConcurrencyForbid"`),
    /// the misfire reconciler (reason `"Misfire"`) and the fire-time check
    /// of a practice-owned task ([`Self::owner_skip_reason`]).
    async fn record_skipped_row(
        &self,
        task: &ScheduledTask,
        fire_at: DateTime<Utc>,
        skipped_reason: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ScheduledTasksDbError> {
        let store = ScheduledTasksStore::new(&self.pool);
        let run = ScheduledTaskRun {
            ended_at: Some(now),
            state: RunState::Skipped,
            skipped_reason: Some(skipped_reason.to_string()),
            ..new_run(task, fire_at, now, None)
        };
        match store.create_run(&run).await {
            Ok(()) => Ok(()),
            // A duplicate fire_at is a multi-host race: another host
            // already claimed (or skipped) this fire.  Treat as a
            // soft success.
            Err(ScheduledTasksDbError::DuplicateFire { .. }) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Dispatch every `Pending` run that is due (a REST `trigger` inserts
    /// one; a runner that stopped between its claim and its dispatch leaves
    /// one), through the same path as a scheduled fire
    /// ([`Self::dispatch_claimed_run`]): the trigger's override prompt and
    /// labels apply, and its run stays in flight while its task runs. The
    /// trigger handler has already applied the concurrency policy.
    ///
    /// A `Pending` run due longer ago than the misfire lateness threshold is
    /// not dispatched but recorded `Skipped(Misfire)`, as a missed fire is.
    /// Returns how many runs were dispatched.
    pub async fn dispatch_pending_runs(&self, now: DateTime<Utc>) -> usize {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let runs = match store.list_due_pending_runs(now).await {
            Ok(runs) => runs,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, error = %e, "list_due_pending_runs failed");
                return 0;
            }
        };
        let lateness = ChronoDuration::seconds(i64::from(
            self.config.misfire_lateness_threshold_secs.unwrap_or(300),
        ));
        let mut dispatched = 0;
        for run in runs {
            if run.fire_at + lateness < now {
                if let Err(e) = store.skip_pending_run(&run.org_id, &run.id, "Misfire", now).await {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %run.id, error = %e, "failed to skip a stale Pending run");
                }
                continue;
            }
            let task = match store.get_task(&run.org_id, &run.scheduled_task_id).await {
                Ok(Some(task)) => task,
                Ok(None) => {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %run.id, "Pending run of a missing task; skipping");
                    continue;
                }
                Err(e) => {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %run.id, error = %e, "failed to read a Pending run's task");
                    continue;
                }
            };
            let fire_at = run.fire_at;
            let state = self.dispatch_claimed_run(&task, run, false).await;
            // A trigger is a fire (`last_fire_at`), but not of the schedule:
            // `next_fire_at` stays.
            self.record_fire(&task, fire_at, state, false).await;
            dispatched += 1;
        }
        dispatched
    }

    /// End every in-flight run whose downstream task has ended, with that
    /// task's outcome ([`FireDispatcher::task_outcome`]): `Succeeded`,
    /// `Failed` (and its notification) or `Cancelled`. Returns how many runs
    /// were ended. Runs a `Replace`, a cancel or the timeout watcher ended
    /// first keep their state.
    pub async fn track_running_runs(&self) -> usize {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let runs = match store.list_running_task_runs().await {
            Ok(runs) => runs,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, error = %e, "list_running_task_runs failed");
                return 0;
            }
        };
        let mut ended = 0;
        for run in runs {
            let Some(task_id) = run.target_task_id.as_deref() else {
                continue;
            };
            let outcome = match self.dispatcher.task_outcome(&run.org_id, task_id).await {
                Ok(Some(outcome)) => outcome,
                Ok(None) => continue,
                Err(e) => {
                    debug!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %run.id, error = %e, "task_outcome failed; retrying on the next pass");
                    continue;
                }
            };
            let task = match store.get_task(&run.org_id, &run.scheduled_task_id).await {
                Ok(Some(task)) => task,
                Ok(None) => continue,
                Err(e) => {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %run.id, error = %e, "failed to read a running run's task");
                    continue;
                }
            };
            let state = match &outcome {
                TargetTaskOutcome::Succeeded => RunState::Succeeded,
                TargetTaskOutcome::Cancelled => RunState::Cancelled,
                TargetTaskOutcome::Failed { detail } => {
                    self.fail_run(&task, &run, None, detail).await;
                    RunState::Failed
                }
            };
            if state != RunState::Failed {
                match store
                    .finish_running_run(&run.org_id, &run.id, state, self.clock.now(), None, None)
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(e) => {
                        warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %run.id, error = %e, "failed to end a run with its task's outcome");
                        continue;
                    }
                }
            }
            if let Err(e) =
                store.set_last_run_state(&run.org_id, &task.id, run.fire_at, state).await
            {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "failed to record the run's outcome on its task");
            }
            info!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %run.id, task_id = %task_id, state = %state.as_db_str(), "run ended with its downstream task");
            ended += 1;
        }
        ended
    }

    /// Resume every task whose `paused_until` has passed, exactly as the
    /// REST `resume` does: `status = Enabled`, `paused_until` cleared and
    /// `next_fire_at` recomputed from now, so no fire missed while paused is
    /// caught up (`specs/Scheduled-Tasks.md` § "Lifecycle controls"; issue
    /// `2026-10-11-a-paused-scheduled-task-never-resumes-at-paused-until`).
    /// An `Enabled` task held by a `paused_until` is released the same way.
    /// Returns how many tasks were resumed.
    pub async fn resume_held_tasks(&self, now: DateTime<Utc>) -> usize {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let held = match store.list_tasks_due_to_resume(now).await {
            Ok(held) => held,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, error = %e, "list_tasks_due_to_resume failed");
                return 0;
            }
        };
        let mut resumed = 0;
        for task in held {
            if self.resume_held_task(&task, now).await {
                resumed += 1;
            }
        }
        resumed
    }

    /// Resume one held `task` (see [`Self::resume_held_tasks`]); whether it
    /// was resumed.
    async fn resume_held_task(&self, task: &ScheduledTask, now: DateTime<Utc>) -> bool {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let Some(paused_until) = task.paused_until else {
            return false;
        };
        let enabled = ScheduledTask {
            status: ScheduledTaskStatus::Enabled,
            paused_until: None,
            ..task.clone()
        };
        let next = match scheduled_next_fire_at(&enabled, now) {
            Ok(next) => next,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "resuming with no next fire: the schedule does not evaluate");
                None
            }
        };
        match store.resume_held_task(&task.org_id, &task.id, paused_until, next, now).await {
            Ok(true) => {
                info!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, "resumed at paused_until");
                // A one-shot whose instant passed during the hold has no fire
                // left (a hold is not caught up): it is finished, not an
                // enabled task that never fires.
                if next.is_none() && matches!(task.schedule.trigger, ScheduleTrigger::At { .. }) {
                    if let Err(e) = store.complete_one_shot(&task.org_id, &task.id, now).await {
                        warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "failed to complete a one-shot whose instant passed during its hold");
                    }
                }
                true
            }
            Ok(false) => false,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "failed to resume a held task");
                false
            }
        }
    }

    /// Apply every task's `history_retention` (spec § "History retention":
    /// pruning runs daily) when [`RunnerConfig::history_reaper_interval`] has
    /// passed on the Runner's clock since the last pass (the first pass runs
    /// at startup). Returns the number of run rows deleted, or `None` when no
    /// pass was due.
    pub async fn maybe_reap_history(&mut self, now: DateTime<Utc>) -> Option<u64> {
        let interval = self.config.history_reaper_interval?;
        let interval = ChronoDuration::from_std(interval).unwrap_or(ChronoDuration::days(1));
        if self.last_history_reap_at.is_some_and(|last| now < last + interval) {
            return None;
        }
        self.last_history_reap_at = Some(now);
        Some(self.reap_history_once(now).await)
    }

    /// One history-reaper pass over every tenant that has scheduled tasks;
    /// the number of run rows deleted. Per-tenant failures are logged.
    pub async fn reap_history_once(&self, now: DateTime<Utc>) -> u64 {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let orgs = match store.list_task_org_ids().await {
            Ok(orgs) => orgs,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, error = %e, "history reaper: listing tenants failed");
                return 0;
            }
        };
        let mut deleted = 0;
        for org in orgs {
            match reap_history(&store, &org, now).await {
                Ok(stats) => deleted += stats.total_deleted(),
                Err(e) => {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, org_id = %org, error = %e, "history reaper failed for a tenant");
                }
            }
        }
        if deleted > 0 {
            info!(target: "ah_scheduled_tasks_runtime", tag = %tag, deleted, "history reaper pruned run rows");
        }
        deleted
    }

    /// Start-up repair of `Enabled` tasks that have no `next_fire_at`.
    ///
    /// Builds before the next-fire fix stored REST-created tasks with
    /// `next_fire_at = NULL`; [`ScheduledTasksStore::due_now`] and
    /// [`Self::misfire_reconcile`] skip such rows, so they never fire (issue
    /// `2026-11-08-scheduled-tasks-created-before-the-next-fire-fix-never-fire-after-an-upgrade`).
    /// `specs/Scheduled-Tasks.md` has `next_fire_at` null on an `Enabled`
    /// task only once its rule is exhausted, so each such row gets
    /// [`scheduled_next_fire_at`] from `now`, as `resume` computes it: fires
    /// missed while the row had none are not caught up.
    ///
    /// An exhausted schedule computes `None` and is left as it is, and one
    /// that does not evaluate is logged and left, so the pass is idempotent.
    /// The write is conditional
    /// ([`ScheduledTasksStore::set_missing_next_fire_at`]): a concurrent edit,
    /// pause or another Runner's repair stands. Errors are logged, never
    /// propagated. Returns how many tasks were given a next fire.
    pub async fn repair_missing_next_fires(&self, now: DateTime<Utc>) -> usize {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let tasks = match store.list_all_enabled_tasks().await {
            Ok(tasks) => tasks,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, error = %e, "listing enabled tasks for the next-fire repair failed");
                return 0;
            }
        };
        let mut repaired = 0;
        for task in tasks.iter().filter(|task| task.next_fire_at.is_none()) {
            let next = match scheduled_next_fire_at(task, now) {
                Ok(Some(next)) => next,
                // Exhausted: `NULL` is its correct `next_fire_at`.
                Ok(None) => continue,
                Err(e) => {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "an enabled task has no next fire and its schedule does not evaluate; left as it is");
                    continue;
                }
            };
            match store.set_missing_next_fire_at(task, next, now).await {
                Ok(true) => {
                    info!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, next_fire_at = %next, "gave an enabled task with no next fire its next fire");
                    repaired += 1;
                }
                Ok(false) => {
                    debug!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, "next-fire repair skipped: the task changed since it was read");
                }
                Err(e) => {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "failed to store the repaired next fire");
                }
            }
        }
        repaired
    }

    /// S.5 misfire reconciler.  Runs once at Runner startup.  For each
    /// enabled task whose `next_fire_at` is far enough in the past
    /// that the host downtime "missed" it (more than
    /// `misfire_lateness_threshold_secs` late), enumerate the missed
    /// fires and apply the configured [`MisfirePolicy`]:
    ///
    /// * [`MisfirePolicy::RunOnce`] — enqueue exactly the most-recent
    ///   missed fire (as a `Pending` row); record every older missed
    ///   fire as `Skipped(Misfire)`.
    /// * [`MisfirePolicy::RunAll`] — enqueue every missed fire that
    ///   falls within `catch_up_window_secs` of `now` as a `Pending`
    ///   row; older missed fires are recorded as `Skipped(Misfire)`.
    ///
    /// `Pending` rows are then picked up by the main poll loop on its
    /// next iteration -- the reconciler does not dispatch directly.
    pub async fn misfire_reconcile(&self, now: DateTime<Utc>) -> Result<(), RunnerError> {
        let tag = self.log_tag().to_string();
        let lateness = self.config.misfire_lateness_threshold_secs.unwrap_or(300);
        let lateness = ChronoDuration::seconds(lateness as i64);
        let store = ScheduledTasksStore::new(&self.pool);
        let tasks = store.list_all_enabled_tasks().await?;
        for task in tasks {
            let Some(expected_at) = task.next_fire_at else {
                continue;
            };
            // Normal polling will pick up fires within the lateness
            // threshold; the reconciler only steps in past the
            // threshold.
            if now < expected_at + lateness {
                continue;
            }
            // Enumerate every missed fire from `expected_at - 1s` to
            // `now`.  We bias the lower bound by 1 second so the
            // initial `expected_at` itself counts as a missed fire
            // (preview_fires_until yields fires strictly after the
            // `from` cursor).
            let from = expected_at - ChronoDuration::seconds(1);
            let missed = match preview_fires_for_task_until(&task, from, now) {
                Ok(v) => v,
                Err(e) => {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "preview_fires_until failed; skipping misfire reconcile for this task");
                    continue;
                }
            };
            if missed.is_empty() {
                continue;
            }
            if missed.len() as u32 == preview_fires_until_cap() {
                warn!(
                    target: "ah_scheduled_tasks_runtime",
                    tag = %tag,
                    task_id = %task.id,
                    cap = preview_fires_until_cap(),
                    "preview_fires_until hit cap during misfire reconcile; older missed fires will be ignored",
                );
            }
            match &task.misfire_policy {
                MisfirePolicy::RunOnce => {
                    // Most-recent missed fire becomes the catch-up
                    // (point `next_fire_at` at it so the main poll
                    // loop dispatches exactly one fire for it on its
                    // next iteration).  Earlier missed fires are
                    // recorded directly as Skipped(Misfire) here.
                    let (last, head) = missed.split_last().expect("missed non-empty");
                    for skipped in head {
                        if let Err(e) =
                            self.record_skipped_row(&task, *skipped, "Misfire", now).await
                        {
                            warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "record_skipped_row failed; continuing");
                        }
                    }
                    self.set_next_fire_to(&task, *last).await;
                }
                MisfirePolicy::RunAll {
                    catch_up_window_secs,
                } => {
                    let window_start = now - ChronoDuration::seconds(*catch_up_window_secs as i64);
                    // Partition missed fires into "inside the
                    // window" (catch-ups, to be dispatched inline)
                    // and "older" (Skipped(Misfire)).
                    let mut in_window: Vec<DateTime<Utc>> = Vec::new();
                    for at in &missed {
                        if *at >= window_start {
                            in_window.push(*at);
                        } else if let Err(e) =
                            self.record_skipped_row(&task, *at, "Misfire", now).await
                        {
                            warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "record_skipped_row (RunAll) failed");
                        }
                    }
                    if let Some((first_catch_up, rest)) = in_window.split_first() {
                        // Dispatch every catch-up except the latest
                        // inline so the main loop is not flooded
                        // with N due fires on its next iteration.
                        // The latest catch-up becomes the
                        // `next_fire_at` so the main loop picks it
                        // up via due_now (gives the dispatcher a
                        // chance to see the row first via the
                        // normal claim path).
                        for catch_up in rest {
                            self.dispatch_catch_up_inline(&task, *catch_up, now).await;
                        }
                        self.set_next_fire_to(&task, *first_catch_up).await;
                    } else if let Some(last_at) = missed.last().copied() {
                        // Every missed fire fell outside the window;
                        // still advance past them so the main loop
                        // doesn't immediately re-trigger the
                        // reconciler on the same slot.
                        self.advance_next_fire_past(&task, last_at).await;
                    }
                }
            }
        }
        Ok(())
    }

    /// Dispatch a catch-up fire inline (insert Pending, then the regular
    /// dispatch path).  Used by the RunAll misfire reconciler for every
    /// catch-up except the latest -- the latest is handed off to the main
    /// loop via `set_next_fire_to` so the regular due-now flow handles it.
    async fn dispatch_catch_up_inline(
        &self,
        task: &ScheduledTask,
        fire_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let pending_run = new_run(
            task,
            fire_at,
            now,
            Some(serde_json::json!({ "catch_up": true })),
        );
        match store.create_run(&pending_run).await {
            Ok(()) => {}
            Err(ScheduledTasksDbError::DuplicateFire { .. }) => return,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "create_run failed for inline catch-up");
                return;
            }
        }
        self.dispatch_claimed_run(task, pending_run, false).await;
    }

    /// Force the task row's `next_fire_at` to a specific instant.
    /// Used by the misfire reconciler to make the main loop dispatch
    /// the earliest catch-up fire on its next iteration.
    async fn set_next_fire_to(&self, task: &ScheduledTask, when: DateTime<Utc>) {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let mut updated = task.clone();
        updated.next_fire_at = Some(when);
        updated.updated_at = self.clock.now();
        if let Err(e) = store.update_task(&updated).await {
            warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "update_task during misfire reconcile (set_next_fire_to) failed");
        }
    }

    /// Advance the task row's `next_fire_at` past `from`.  Used by the
    /// misfire reconciler after it has enqueued catch-up rows.
    async fn advance_next_fire_past(&self, task: &ScheduledTask, from: DateTime<Utc>) {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let anchor = from + ChronoDuration::seconds(1);
        let new_next_fire = match next_fire_for_task(task, anchor) {
            Ok(t) => Some(t),
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "next_fire failed during misfire reconcile bookkeeping");
                None
            }
        };
        let mut updated = task.clone();
        updated.next_fire_at = new_next_fire;
        updated.updated_at = self.clock.now();
        if let Err(e) = store.update_task(&updated).await {
            warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %task.id, error = %e, "update_task during misfire reconcile failed");
        }
    }

    /// [`Self::track_running_runs`], at most once per
    /// [`RunnerConfig::run_tracking_interval`] of real time.
    async fn maybe_track_running_runs(&mut self) {
        let due = self
            .last_run_tracking_at
            .is_none_or(|last| last.elapsed() >= self.config.run_tracking_interval);
        if due {
            self.last_run_tracking_at = Some(Instant::now());
            self.track_running_runs().await;
        }
    }

    /// Phase S.4 Wave B helper: drain any unconsumed wakeup signals
    /// across all tenants and stamp `last_wakeup_observed_at` when at
    /// least one row was returned.  Errors are logged but never
    /// abort the loop -- the natural poll interval is the fallback.
    async fn drain_wakeup_signals(&mut self) {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let now = self.clock.now();
        match store.drain_all_wakeup_signals(now).await {
            Ok(signals) if !signals.is_empty() => {
                let consumed_ids: Vec<i64> = signals.iter().map(|s| s.id).collect();
                debug!(
                    target: "ah_scheduled_tasks_runtime",
                    tag = %tag,
                    consumed = consumed_ids.len(),
                    "drained cross-host wakeup signals",
                );
                self.last_wakeup_observed_at = Some(Instant::now());
                // The signals are not currently used beyond stamping
                // `last_wakeup_observed_at` -- a future revision can
                // dispatch targeted updates per `scheduled_task_id`
                // and `kind`.  For now we just record that we observed
                // them so the next sleep horizon shortens.
                let _ = consumed_ids; // silence unused-var when log level filters debug out.
            }
            Ok(_) => {
                // Nothing to drain; common case.
            }
            Err(e) => {
                warn!(
                    target: "ah_scheduled_tasks_runtime",
                    tag = %tag,
                    error = %e,
                    "drain_all_wakeup_signals failed; cross-host wakeup may be delayed",
                );
            }
        }
    }

    /// Phase S.4 Wave B helper: periodically prune consumed
    /// wakeup-signal rows older than the configured retention window.
    /// Gated to one sweep per `wakeup_reaper_interval`; `None`
    /// disables the reaper entirely.
    async fn maybe_reap_wakeup_signals(&mut self) {
        let Some(cadence) = self.config.wakeup_reaper_interval else {
            return;
        };
        let now_real = Instant::now();
        let due = match self.last_wakeup_reaper_at {
            None => true,
            Some(prev) => now_real.duration_since(prev) >= cadence,
        };
        if !due {
            return;
        }
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let retention = match ChronoDuration::from_std(self.config.wakeup_signal_retention) {
            Ok(d) => d,
            Err(_) => ChronoDuration::seconds(24 * 60 * 60),
        };
        let cutoff = self.clock.now() - retention;
        match store.prune_consumed_wakeup_signals(cutoff).await {
            Ok(n) if n > 0 => {
                debug!(
                    target: "ah_scheduled_tasks_runtime",
                    tag = %tag,
                    pruned = n,
                    cutoff = %cutoff.to_rfc3339(),
                    "reaped consumed wakeup signals",
                );
            }
            Ok(_) => {}
            Err(e) => {
                warn!(
                    target: "ah_scheduled_tasks_runtime",
                    tag = %tag,
                    error = %e,
                    "prune_consumed_wakeup_signals failed; retrying on next reaper tick",
                );
            }
        }
        self.last_wakeup_reaper_at = Some(now_real);
    }

    /// Compute the next sleep horizon — the earlier of:
    /// - `now + poll_interval` (or `now + wakeup_burst_interval` while
    ///   the wake-then-relax burst window is open)
    /// - the earliest `next_fire_at` across all enabled, non-paused rows.
    ///
    /// The Runner uses this to avoid a busy-loop when there is nothing
    /// imminent, while still re-polling at `poll_interval` even when no
    /// rows are present (so a `create_task` that lands between iterations
    /// is observed within at most one interval).
    async fn compute_sleep_horizon(
        &self,
        store: &ScheduledTasksStore<'_>,
        now: DateTime<Utc>,
    ) -> DateTime<Utc> {
        // Phase S.4 Wave B: "wake-then-relax" -- if we have observed a
        // wakeup recently (in-process channel OR DB-drained signal),
        // shorten the poll cadence to `wakeup_burst_interval` until
        // the burst window expires.  Outside the window we use the
        // normal `poll_interval`.
        let base_interval = self.current_poll_interval();
        let poll_horizon =
            now + ChronoDuration::from_std(base_interval).unwrap_or(ChronoDuration::seconds(5));
        // Fast path: query the store for the minimum future
        // next_fire_at.  We don't have a dedicated helper today so we
        // run the SELECT inline; the SQL is tightly scoped + tenant-
        // agnostic (the Runner already polls cross-tenant via
        // due_now).
        let earliest_sql = match portable(
            &self.pool,
            r#"
            SELECT MIN(next_fire_at) AS earliest
            FROM scheduled_tasks
            WHERE status = 'Enabled'
              AND next_fire_at IS NOT NULL
              AND next_fire_at > ?
              AND (paused_until IS NULL OR paused_until <= ?)
            "#,
        )
        .await
        {
            Ok(sql) => sql,
            Err(error) => {
                debug!(target: "ah_scheduled_tasks_runtime", %error, "earliest_next_fire dialect detection failed; using poll_horizon");
                return poll_horizon;
            }
        };
        let earliest_next: Option<DateTime<Utc>> = match sqlx::query(&earliest_sql)
            .bind(now.to_rfc3339())
            .bind(now.to_rfc3339())
            .fetch_one(&self.pool)
            .await
        {
            Ok(row) => {
                use sqlx::Row;
                match row.try_get::<Option<String>, _>("earliest") {
                    Ok(Some(s)) => {
                        DateTime::parse_from_rfc3339(&s).ok().map(|d| d.with_timezone(&Utc))
                    }
                    Ok(None) => None,
                    Err(e) => {
                        debug!(target: "ah_scheduled_tasks_runtime", error = %e, "earliest_next decode failed; using poll_horizon");
                        None
                    }
                }
            }
            Err(e) => {
                debug!(target: "ah_scheduled_tasks_runtime", error = %e, "earliest_next_fire query failed; using poll_horizon");
                None
            }
        };
        // A held task wakes the Runner when its `paused_until` arrives.
        let hold_end = match store.earliest_hold_end(now).await {
            Ok(end) => end,
            Err(e) => {
                debug!(target: "ah_scheduled_tasks_runtime", error = %e, "earliest_hold_end failed; using poll_horizon");
                None
            }
        };
        [earliest_next, hold_end]
            .into_iter()
            .flatten()
            .filter(|t| *t < poll_horizon)
            .min()
            .unwrap_or(poll_horizon)
    }

    /// Sleep until `horizon` OR until a wake-up or shutdown signal.
    /// Returns `true` if shutdown was requested (caller should break).
    async fn sleep_with_signals(&mut self, horizon: DateTime<Utc>) -> bool {
        let clock = Arc::clone(&self.clock);
        tokio::select! {
            _ = clock.sleep_until(horizon) => false,
            _ = self.wakeup_rx.recv() => {
                debug!(target: "ah_scheduled_tasks_runtime", tag = %self.log_tag(), "wakeup received; re-polling");
                // Drain any extra wake-ups so a burst of PATCHes
                // doesn't cause N re-polls.
                while self.wakeup_rx.try_recv().is_ok() {}
                // Phase S.4 Wave B: an in-process wakeup also opens
                // the burst window so the next sleep horizon shortens
                // to `wakeup_burst_interval` (parity with a DB-drained
                // signal).
                self.last_wakeup_observed_at = Some(Instant::now());
                false
            }
            _ = &mut self.shutdown_rx => true,
        }
    }

    /// Phase S.4 Wave B: choose between `poll_interval` and the
    /// shorter `wakeup_burst_interval`.  Returns the latter when
    /// `last_wakeup_observed_at` falls within `wakeup_burst_window`
    /// of `Instant::now()` AND both burst-window fields are populated.
    fn current_poll_interval(&self) -> std::time::Duration {
        let (Some(window), Some(burst)) = (
            self.config.wakeup_burst_window,
            self.config.wakeup_burst_interval,
        ) else {
            return self.config.poll_interval;
        };
        let Some(last) = self.last_wakeup_observed_at else {
            return self.config.poll_interval;
        };
        if last.elapsed() <= window {
            // The burst interval is intended to be SHORTER than the
            // poll interval; if a misconfiguration inverted them, fall
            // back to the smaller one so we never lengthen the sleep
            // during a burst window.
            burst.min(self.config.poll_interval)
        } else {
            self.config.poll_interval
        }
    }

    /// Phase S.4 Wave B test hook: returns the currently effective
    /// poll interval (burst-shortened when applicable).  Used by the
    /// cross-host integration tests to assert that an observed wakeup
    /// tightened the sleep horizon.
    pub fn effective_poll_interval(&self) -> std::time::Duration {
        self.current_poll_interval()
    }

    /// Phase S.4 Wave B test hook: returns the real-wallclock instant
    /// at which the most recent wakeup signal was observed (either
    /// via the in-process channel or via a DB-drained row).  `None`
    /// until the first observation.
    pub fn last_wakeup_observed_at(&self) -> Option<Instant> {
        self.last_wakeup_observed_at
    }

    /// Convenience accessor used by tests to verify the Runner was
    /// constructed with the expected status filter -- a placeholder
    /// for the explicit pause-flag honoring code that is enforced via
    /// `due_now` in the store layer.
    ///
    /// Real production code does not need this; the
    /// [`ScheduledTaskStatus::Enabled`] filter lives entirely in
    /// `due_now`.
    pub fn _status_filter_marker() -> ScheduledTaskStatus {
        ScheduledTaskStatus::Enabled
    }

    /// Phase S.8 timeout watcher.
    ///
    /// Reads every in-flight run row whose parent task carries a
    /// non-NULL `timeout_secs`.  For each row whose
    /// `started_at + timeout_secs <= now`, the watcher:
    ///
    ///   1. Flips the row to [`RunState::Failed`] with
    ///      `failure_reason = "Timeout"` via
    ///      [`ScheduledTasksStore::update_run_state_with_reason`].
    ///   2. Best-effort calls `dispatcher.cancel(target_task_id)` to
    ///      stop the downstream workspace task.  Cancellation errors
    ///      are logged but never abort the loop -- the run row's
    ///      Failed state is the authoritative signal.
    ///
    /// Public for direct test-driving.  The main poll loop calls this
    /// after each `process_due_row` pass; callers can invoke it
    /// directly in unit tests without spinning up the full loop.
    pub async fn timeout_watch(&self, now: DateTime<Utc>) {
        let tag = self.log_tag().to_string();
        let store = ScheduledTasksStore::new(&self.pool);
        let rows = match store.list_in_flight_runs_with_timeout().await {
            Ok(rs) => rs,
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, error = %e, "list_in_flight_runs_with_timeout failed");
                return;
            }
        };
        for row in rows {
            let deadline = row.started_at + ChronoDuration::seconds(row.timeout_secs as i64);
            if now < deadline {
                continue;
            }
            let detail = format!(
                "run exceeded per-task timeout_secs={}; deadline {}, observed at {}",
                row.timeout_secs,
                deadline.to_rfc3339(),
                now.to_rfc3339(),
            );
            if let Err(e) = store
                .update_run_state_with_reason(
                    &row.org_id,
                    &row.run_id,
                    RunState::Failed,
                    Some(now),
                    Some(detail.clone()),
                    Some("Timeout".to_string()),
                )
                .await
            {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %row.run_id, error = %e, "timeout_watch: update_run_state_with_reason failed");
                continue;
            }
            // Best-effort cancel the downstream task / session.  An
            // error here is non-fatal; the run row's Failed state
            // already documents the timeout.
            if let Err(e) = self.dispatcher.cancel(&row.org_id, row.target_task_id.as_deref()).await
            {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %row.run_id, error = %e, "timeout_watch: dispatcher.cancel reported error");
            }
            info!(target: "ah_scheduled_tasks_runtime", tag = %tag, run_id = %row.run_id, "timeout_watch: flipped run to Failed(failure_reason=\"Timeout\")");
            // A timeout is a terminal `Failed` like any other: a task with
            // `notify_on_failure` publishes `ScheduledTaskFailed` for it.
            self.notify_timed_out_run(&row.org_id, &row.run_id, &detail).await;
        }
    }
}

/// A new `Pending` run of `task` for its fire due at `fire_at`, created at
/// `now`.
fn new_run(
    task: &ScheduledTask,
    fire_at: DateTime<Utc>,
    now: DateTime<Utc>,
    metadata_json: Option<serde_json::Value>,
) -> ScheduledTaskRun {
    ScheduledTaskRun {
        id: uuid::Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: task.org_id.clone(),
        fire_at,
        started_at: None,
        ended_at: None,
        state: RunState::Pending,
        target_session_id: None,
        target_task_id: None,
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json,
        created_at: now,
    }
}

/// `task` with a trigger's one-off `extras` applied to its target, for one
/// dispatch (`specs/Scheduled-Tasks.md` § "Lifecycle controls"; issue
/// `2026-10-11-a-scheduled-trigger-ignores-its-override-prompt-and-labels`).
/// The stored task is not changed.
///
/// For a `task` target, `override_prompt` replaces `task_payload_json.prompt`
/// and each label is added to `task_payload_json.labels` (the task
/// endpoint's `key → value` map): `key=value` sets `key`, a bare `label` sets
/// `label` to `""`. A `delegated_agent_inbound` target has no prompt field
/// the spec names, so it is dispatched unchanged.
pub fn apply_run_extras(task: &ScheduledTask, extras: &ScheduledTaskRunExtras) -> ScheduledTask {
    let mut task = task.clone();
    if let ScheduledTaskSpec::Task { task_payload_json } = &mut task.target {
        if !task_payload_json.is_object() {
            return task;
        }
        if let Some(prompt) = &extras.override_prompt {
            task_payload_json["prompt"] = serde_json::Value::String(prompt.clone());
        }
        if !extras.labels.is_empty() {
            if !task_payload_json.get("labels").is_some_and(serde_json::Value::is_object) {
                task_payload_json["labels"] = serde_json::json!({});
            }
            if let Some(labels) = task_payload_json["labels"].as_object_mut() {
                for label in &extras.labels {
                    let (key, value) = label.split_once('=').unwrap_or((label.as_str(), ""));
                    labels.insert(
                        key.to_string(),
                        serde_json::Value::String(value.to_string()),
                    );
                }
            }
        }
    }
    task
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runner_config_default_uses_five_second_interval() {
        let cfg = RunnerConfig::default();
        assert_eq!(cfg.poll_interval, std::time::Duration::from_secs(5));
        assert!(cfg.log_tag.is_none());
        // S.5 default: 300 s lateness threshold for misfire
        // reconciliation; lines up with the host-config default.
        assert_eq!(cfg.misfire_lateness_threshold_secs, Some(300));
        // S.4 Wave B: defaults to a 1-second wake-then-relax window
        // with a 50 ms shortened poll cadence and a 60-second reaper
        // sweeping consumed signals retained for 24 hours.
        assert_eq!(
            cfg.wakeup_burst_window,
            Some(std::time::Duration::from_secs(1))
        );
        assert_eq!(
            cfg.wakeup_burst_interval,
            Some(std::time::Duration::from_millis(50))
        );
        assert_eq!(
            cfg.wakeup_reaper_interval,
            Some(std::time::Duration::from_secs(60))
        );
        assert_eq!(
            cfg.wakeup_signal_retention,
            std::time::Duration::from_secs(24 * 60 * 60)
        );
    }

    #[test]
    fn runner_error_store_wraps_db_error() {
        let inner = ScheduledTasksDbError::Generic("boom".to_string());
        let outer: RunnerError = inner.into();
        assert!(outer.to_string().contains("store error"));
        assert!(outer.to_string().contains("boom"));
    }
}
