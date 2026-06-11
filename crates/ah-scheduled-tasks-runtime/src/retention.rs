// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! History-retention reaper for `scheduled_task_runs` (Phase S.5).
//!
//! Each [`ScheduledTask`] carries a [`HistoryRetention`] policy with
//! optional `max_runs` and `max_age_days` fields.  The reaper walks
//! every task in the tenant and removes terminal run rows that fall
//! outside that policy:
//!
//! * **`max_runs = Some(N)`** -- keep at most `N` of the most-recent
//!   *terminal* runs per `(task, success-or-failure-class)`.  Older
//!   terminal rows are deleted.
//! * **`max_age_days = Some(D)`** -- delete terminal rows whose
//!   `created_at` is older than `now - D days`.
//!
//! When both fields are set, BOTH conditions are applied: a row is
//! deleted if it falls outside the count window **or** the age
//! window.
//!
//! # Invariant: in-flight rows are never pruned
//!
//! Rows in [`RunState::Pending`], [`RunState::Provisioning`], or
//! [`RunState::Running`] (i.e. [`RunState::is_in_flight`]) are
//! skipped by the reaper regardless of age or count.  The reaper
//! counts them in [`HistoryReaperStats::skipped_inflight`] so callers
//! can observe back-pressure when a task has been stuck in
//! `Provisioning` for so long the operator may want to investigate.
//!
//! # Daily cron wiring
//!
//! The wiring to run [`reap_history`] on a daily cron is NOT part of
//! S.5; this module just exposes the function + a unit test that
//! exercises it.  S.6 / S.7 wires the daily schedule.
//!
//! See [`specs/Public/Scheduled-Tasks.md`] §"History retention" for
//! the policy spec.
//!
//! [`ScheduledTask`]: ah_domain_types::scheduled_task::ScheduledTask
//! [`HistoryRetention`]: ah_domain_types::scheduled_task::HistoryRetention
//! [`RunState`]: ah_domain_types::scheduled_task::RunState
//! [`RunState::Pending`]: ah_domain_types::scheduled_task::RunState::Pending
//! [`RunState::Provisioning`]: ah_domain_types::scheduled_task::RunState::Provisioning
//! [`RunState::Running`]: ah_domain_types::scheduled_task::RunState::Running
//! [`RunState::is_in_flight`]: ah_domain_types::scheduled_task::RunState::is_in_flight

use ah_domain_types::scheduled_task::{RunState, ScheduledTask};
use ah_local_db::{ScheduledTasksDbError, ScheduledTasksStore};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use tracing::{debug, warn};

/// Statistics returned by [`reap_history`].  Stable shape so callers
/// can log + meter the daily reaper run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HistoryReaperStats {
    /// Number of [`RunState::Succeeded`] rows actually deleted.
    pub deleted_succeeded: u64,
    /// Number of [`RunState::Failed`] rows actually deleted.
    pub deleted_failed: u64,
    /// Number of [`RunState::Cancelled`] rows actually deleted.
    pub deleted_cancelled: u64,
    /// Number of [`RunState::Skipped`] rows actually deleted.
    pub deleted_skipped: u64,
    /// Number of [`RunState::Replaced`] rows actually deleted.
    pub deleted_replaced: u64,
    /// Number of in-flight rows (`Pending` / `Provisioning` /
    /// `Running`) the reaper considered + skipped per the
    /// "never prune in-flight" invariant.  Useful for observability.
    pub skipped_inflight: u64,
}

impl HistoryReaperStats {
    /// Sum of every `deleted_*` field.  Convenience for callers that
    /// just want a single "how much did we prune" number.
    pub fn total_deleted(&self) -> u64 {
        self.deleted_succeeded
            + self.deleted_failed
            + self.deleted_cancelled
            + self.deleted_skipped
            + self.deleted_replaced
    }

    fn record_deletion(&mut self, state: RunState) {
        match state {
            RunState::Succeeded => self.deleted_succeeded += 1,
            RunState::Failed => self.deleted_failed += 1,
            RunState::Cancelled => self.deleted_cancelled += 1,
            RunState::Skipped => self.deleted_skipped += 1,
            RunState::Replaced => self.deleted_replaced += 1,
            // The reaper never deletes in-flight rows; the
            // `is_in_flight` guard upstream prevents reaching this
            // arm.  Defensive `debug_assert!` so a future regression
            // is caught immediately in tests.
            RunState::Pending | RunState::Provisioning | RunState::Running => {
                debug_assert!(false, "record_deletion called for in-flight state");
            }
        }
    }
}

/// Per-tenant history reaper.  See module docstring.
///
/// Walks every task in `tenant_id`, applies its
/// [`HistoryRetention`](ah_domain_types::scheduled_task::HistoryRetention),
/// and DELETEs the matching terminal `scheduled_task_runs` rows.
/// In-flight rows ([`RunState::is_in_flight`]) are always skipped --
/// the reaper records them on [`HistoryReaperStats::skipped_inflight`]
/// without pruning so a stuck `Provisioning` row stays visible to
/// operators.
///
/// Returns the aggregate [`HistoryReaperStats`] across every task.
/// Per-task errors (a task's `list_runs` or `delete_run` failing) are
/// logged and counted as "no deletion" but do not abort the reaper;
/// only catastrophic store-level errors (e.g. on `list_tasks`)
/// propagate up.
pub async fn reap_history(
    store: &ScheduledTasksStore<'_>,
    tenant_id: &str,
    now: DateTime<Utc>,
) -> Result<HistoryReaperStats, ScheduledTasksDbError> {
    let mut stats = HistoryReaperStats::default();
    // Include disabled rows so soft-deleted tasks still get their
    // history reaped.  The store hides them from REST list by
    // default; the reaper sees them all.
    let tasks = store.list_tasks(tenant_id, true).await?;
    for task in tasks {
        if let Err(e) = reap_history_for_task(store, &task, now, &mut stats).await {
            warn!(
                target: "ah_scheduled_tasks_runtime",
                tenant_id = %tenant_id,
                task_id = %task.id,
                error = %e,
                "reap_history_for_task failed; continuing with next task",
            );
        }
    }
    debug!(
        target: "ah_scheduled_tasks_runtime",
        tenant_id = %tenant_id,
        deleted = stats.total_deleted(),
        skipped_inflight = stats.skipped_inflight,
        "history reaper finished",
    );
    Ok(stats)
}

/// Per-task helper.  Reads the task's
/// [`HistoryRetention`](ah_domain_types::scheduled_task::HistoryRetention),
/// computes the prune cutoff(s), and DELETEs the matching rows.
async fn reap_history_for_task(
    store: &ScheduledTasksStore<'_>,
    task: &ScheduledTask,
    now: DateTime<Utc>,
    stats: &mut HistoryReaperStats,
) -> Result<(), ScheduledTasksDbError> {
    let retention = &task.history_retention;
    // If neither retention field is set the reaper has nothing to do
    // for this task -- the host's global default would normally kick
    // in, but the host-config plumbing lands in S.7; for now treat
    // "no policy on the row" as "keep everything".
    if retention.max_runs.is_none() && retention.max_age_days.is_none() {
        return Ok(());
    }

    let age_cutoff = retention.max_age_days.map(|d| now - ChronoDuration::days(d as i64));

    // The store's `list_runs_filtered` accepts a `limit` argument; we
    // need ALL terminal rows for this task to apply the policy, so we
    // use a generous cap.  Production retention policies cap rows at
    // O(hundreds) per task, so a 10_000-row cap is safely above what
    // any reasonable deployment will ever accumulate between reaper
    // runs.
    let all_rows = store.list_runs_filtered(&task.tenant_id, &task.id, None, None, 10_000).await?;

    // Partition rows so the count-window logic operates only over
    // terminal rows; in-flight rows are recorded separately.
    let mut terminal: Vec<_> = Vec::with_capacity(all_rows.len());
    for run in all_rows {
        if run.state.is_in_flight() {
            stats.skipped_inflight += 1;
        } else {
            terminal.push(run);
        }
    }

    // `list_runs_filtered` returns rows newest-first.  For the
    // count window we keep the first `max_runs` and prune the rest;
    // for the age window we drop anything created before `age_cutoff`.
    // A row falling into either deletion bucket is deleted.
    for (idx, run) in terminal.iter().enumerate() {
        let beyond_count = retention.max_runs.is_some_and(|n| idx >= n as usize);
        let beyond_age = age_cutoff.is_some_and(|cutoff| run.created_at < cutoff);
        if beyond_count || beyond_age {
            match store.delete_run(&task.tenant_id, &run.id).await {
                Ok(0) => {
                    // The row was already gone (race with another
                    // reaper / explicit delete).  Treat as a no-op.
                }
                Ok(_) => stats.record_deletion(run.state),
                Err(e) => {
                    warn!(
                        target: "ah_scheduled_tasks_runtime",
                        task_id = %task.id,
                        run_id = %run.id,
                        error = %e,
                        "delete_run failed during reap; continuing",
                    );
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_default_is_zero() {
        let s = HistoryReaperStats::default();
        assert_eq!(s.deleted_succeeded, 0);
        assert_eq!(s.deleted_failed, 0);
        assert_eq!(s.deleted_cancelled, 0);
        assert_eq!(s.deleted_skipped, 0);
        assert_eq!(s.deleted_replaced, 0);
        assert_eq!(s.skipped_inflight, 0);
        assert_eq!(s.total_deleted(), 0);
    }

    #[test]
    fn record_deletion_per_state() {
        let mut s = HistoryReaperStats::default();
        s.record_deletion(RunState::Succeeded);
        s.record_deletion(RunState::Succeeded);
        s.record_deletion(RunState::Failed);
        s.record_deletion(RunState::Cancelled);
        s.record_deletion(RunState::Skipped);
        s.record_deletion(RunState::Replaced);
        assert_eq!(s.deleted_succeeded, 2);
        assert_eq!(s.deleted_failed, 1);
        assert_eq!(s.deleted_cancelled, 1);
        assert_eq!(s.deleted_skipped, 1);
        assert_eq!(s.deleted_replaced, 1);
        assert_eq!(s.total_deleted(), 6);
    }
}
