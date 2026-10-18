// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scheduler runtime for the Scheduled Tasks subsystem (Phase S.4).
//!
//! The host spawns one [`Runner`] per tenant (or a single global
//! Runner that polls across tenants — the [`ScheduledTasksStore::due_now`]
//! call is tenant-agnostic).  The Runner loops:
//!
//!   1. Read [`ScheduledTasksStore::due_now`] for `now`.
//!   2. For each due row: insert a `Pending` [`ScheduledTaskRun`]
//!      keyed `(scheduled_task_id, fire_at)`; on `DuplicateFire` skip
//!      (another host has claimed the fire).
//!   3. Flip the row to `Running`, call [`FireDispatcher::dispatch`].
//!   4. Write the run's terminal state (`Succeeded` / `Failed`) plus
//!      any `target_session_id` / `target_task_id` returned by the
//!      dispatcher.
//!   5. Recompute `next_fire_at` via
//!      [`ah_scheduled_tasks_parser::next_fire`] anchored at
//!      `now + 1 second` so two fires that landed in the same poll
//!      tick don't coalesce.
//!   6. Sleep until `min(now + poll_interval, earliest next_fire_at)`
//!      or until a wake-up arrives on the channel
//!      ([`RunnerHandle::wakeup_tx`]) or shutdown is requested.
//!
//! The [`Clock`] and [`FireDispatcher`] traits are abstracted so that
//! the S.4 / S.5 / S.6 / S.7 tests can drive the Runner without a
//! real clock or REST surface.  The REST server runs it with
//! [`SystemClock`] and its own in-process dispatcher
//! (`ah_rest_server::scheduled_launch::AdmittingFireDispatcher`); an
//! out-of-process runner can use [`fire_dispatcher::RestFireDispatcher`].
//!
//! See [`specs/Scheduled-Tasks.md`] §"Scheduler runtime" for the
//! design rationale and the spec's multi-host-coordination notes.

pub mod clock;
pub mod fire_dispatcher;
pub mod retention;
pub mod runner;
pub mod stubs;

pub use clock::{Clock, SystemClock};
pub use fire_dispatcher::{
    DispatchError, DispatchOutcome, FireDispatcher, RestFireDispatcher, SystemTaskHandler,
    SystemTaskOutcome,
};
pub use retention::{HistoryReaperStats, reap_history};
pub use runner::{Runner, RunnerConfig, RunnerError, RunnerHandle};
