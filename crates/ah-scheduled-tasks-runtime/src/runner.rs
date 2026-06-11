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

use ah_domain_types::scheduled_task::{
    RunState, ScheduledTask, ScheduledTaskRun, ScheduledTaskStatus,
};
use ah_local_db::{ScheduledTasksDbError, ScheduledTasksStore};
use ah_scheduled_tasks_parser::next_fire;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use sqlx::AnyPool;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

use crate::clock::Clock;
use crate::fire_dispatcher::{DispatchError, FireDispatcher};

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
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            poll_interval: std::time::Duration::from_secs(5),
            log_tag: None,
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
        loop {
            // 1. Read due rows + process each.
            let now = self.clock.now();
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
                self.process_due_row(row, now).await;
            }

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

    /// Process one due row: claim the fire by inserting a `Pending`
    /// run row; on `DuplicateFire` skip (another host has the claim).
    /// Otherwise flip to `Running`, call the dispatcher, write the
    /// terminal state, then recompute `next_fire_at`.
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

        // 1. Claim the fire: INSERT a Pending run row.
        let run_id = uuid::Uuid::now_v7().to_string();
        let pending_run = ScheduledTaskRun {
            id: run_id.clone(),
            scheduled_task_id: row.id.clone(),
            tenant_id: row.tenant_id.clone(),
            fire_at,
            started_at: None,
            ended_at: None,
            state: RunState::Pending,
            target_session_id: None,
            target_task_id: None,
            error: None,
            metadata_json: None,
            created_at: now,
        };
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

        // 2. Flip the run row to Running so concurrency-policy code
        //    (S.5) can see in-flight runs even before the dispatcher
        //    returns.  Set started_at to `now`.
        if let Err(e) = store
            .update_run_state(&row.tenant_id, &run_id, RunState::Running, None, None)
            .await
        {
            warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, run_id = %run_id, error = %e, "failed to flip run row to Running; continuing with dispatch");
        }

        // 3. Dispatch.
        let running_run = ScheduledTaskRun {
            state: RunState::Running,
            started_at: Some(self.clock.now()),
            ..pending_run
        };
        let dispatch_result = self.dispatcher.dispatch(&row, &running_run).await;

        // 4. Write terminal state + dispatcher outcome onto the run row.
        let ended_at = self.clock.now();
        match dispatch_result {
            Ok(outcome) => {
                // Direct UPDATE to set the terminal columns the
                // dispatcher populated; the store doesn't have a
                // dedicated helper for this combo (target_session_id +
                // target_task_id + metadata + state) so we issue the
                // statements inline.
                if let Err(e) = self.write_succeeded(&row, &run_id, ended_at, &outcome).await {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, run_id = %run_id, error = %e, "failed to write Succeeded state");
                }
            }
            Err(err) => {
                let err_msg = match &err {
                    DispatchError::Transport(s) | DispatchError::Rejected(s) => s.clone(),
                };
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, run_id = %run_id, error = %err, "dispatch failed");
                if let Err(e) = store
                    .update_run_state(
                        &row.tenant_id,
                        &run_id,
                        RunState::Failed,
                        Some(ended_at),
                        Some(format!("dispatch failed: {err}: {err_msg}")),
                    )
                    .await
                {
                    warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, run_id = %run_id, error = %e, "failed to write Failed state");
                }
            }
        }

        // 5. Recompute next_fire_at anchored at `now + 1 second` so two
        //    fires that landed in the same poll tick don't coalesce.
        //    Then write `last_fire_at` / `last_run_state` /
        //    `next_fire_at` back via update_task.
        let anchor = self.clock.now() + ChronoDuration::seconds(1);
        let new_next_fire = match next_fire(&row.schedule, anchor) {
            Ok(t) => Some(t),
            Err(e) => {
                warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, error = %e, "failed to compute next_fire_at; setting NULL (schedule exhausted or invalid)");
                None
            }
        };
        let mut updated = row.clone();
        updated.last_fire_at = Some(fire_at);
        updated.last_run_state = Some(
            match self.read_terminal_state(&row.tenant_id, &run_id).await {
                Some(s) => s,
                None => RunState::Failed,
            },
        );
        updated.next_fire_at = new_next_fire;
        updated.updated_at = self.clock.now();
        if let Err(e) = store.update_task(&updated).await {
            warn!(target: "ah_scheduled_tasks_runtime", tag = %tag, task_id = %row.id, error = %e, "failed to update next_fire_at on task row");
        }
    }

    async fn read_terminal_state(&self, tenant_id: &str, run_id: &str) -> Option<RunState> {
        let store = ScheduledTasksStore::new(&self.pool);
        store.get_run(tenant_id, run_id).await.ok().flatten().map(|r| r.state)
    }

    async fn write_succeeded(
        &self,
        task: &ScheduledTask,
        run_id: &str,
        ended_at: DateTime<Utc>,
        outcome: &crate::fire_dispatcher::DispatchOutcome,
    ) -> Result<(), ScheduledTasksDbError> {
        let metadata_str = match &outcome.metadata {
            Some(v) => Some(serde_json::to_string(v)?),
            None => None,
        };
        let result: sqlx::any::AnyQueryResult = sqlx::query(
            r#"
            UPDATE scheduled_task_runs
            SET state = ?,
                ended_at = ?,
                target_session_id = ?,
                target_task_id = ?,
                metadata_json = ?
            WHERE id = ? AND tenant_id = ?
            "#,
        )
        .bind(RunState::Succeeded.as_db_str())
        .bind(ended_at.to_rfc3339())
        .bind(outcome.target_session_id.as_deref())
        .bind(outcome.target_task_id.as_deref())
        .bind(metadata_str)
        .bind(run_id)
        .bind(&task.tenant_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(ScheduledTasksDbError::Generic(format!(
                "Succeeded write missed run {run_id}"
            )));
        }
        Ok(())
    }

    /// Compute the next sleep horizon — the earlier of:
    /// - `now + poll_interval`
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
        let poll_horizon = now
            + ChronoDuration::from_std(self.config.poll_interval)
                .unwrap_or(ChronoDuration::seconds(5));
        // Fast path: query the store for the minimum future
        // next_fire_at.  We don't have a dedicated helper today so we
        // run the SELECT inline; the SQL is tightly scoped + tenant-
        // agnostic (the Runner already polls cross-tenant via
        // due_now).
        let earliest_next: Option<DateTime<Utc>> = match sqlx::query(
            r#"
            SELECT MIN(next_fire_at) AS earliest
            FROM scheduled_tasks
            WHERE status = 'Enabled'
              AND next_fire_at IS NOT NULL
              AND next_fire_at > ?
              AND (paused_until IS NULL OR paused_until <= ?)
            "#,
        )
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
        let _ = store; // store handle is conceptually used; kept on the API for clarity.
        match earliest_next {
            Some(t) if t < poll_horizon => t,
            _ => poll_horizon,
        }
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
                false
            }
            _ = &mut self.shutdown_rx => true,
        }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runner_config_default_uses_five_second_interval() {
        let cfg = RunnerConfig::default();
        assert_eq!(cfg.poll_interval, std::time::Duration::from_secs(5));
        assert!(cfg.log_tag.is_none());
    }

    #[test]
    fn runner_error_store_wraps_db_error() {
        let inner = ScheduledTasksDbError::Generic("boom".to_string());
        let outer: RunnerError = inner.into();
        assert!(outer.to_string().contains("store error"));
        assert!(outer.to_string().contains("boom"));
    }
}
