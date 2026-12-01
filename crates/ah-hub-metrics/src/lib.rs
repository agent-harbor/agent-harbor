// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's operational metrics (Hub Hot-Path Performance, HHP-M1).
//!
//! - [`registry`]: counters, gauges and histograms in labelled families,
//!   rendered in the Prometheus text format;
//! - [`hub`]: the fixed set of `ah_hub_*` metrics the fleet scrapes;
//! - [`context`]: the unit of work (request, job) being polled, which
//!   attributes database waits and names a poll that blocks its worker;
//! - [`watchdog`]: the 100 ms runtime watchdog and the runtime sampler;
//! - [`runtime`]: the process runtime's builder (named threads, a bounded
//!   blocking pool).
//!
//! The metrics are served by `ah-rest-server` on its own listener
//! (`--metrics-listen`); this crate only records and renders.

pub mod context;
pub mod hub;
pub mod registry;
pub mod runtime;
pub mod watchdog;

pub use context::{
    CheckpointMode, Instrumented, PERF_TARGET, TaskContext, append_step_histogram, in_background,
    record_append_step, record_db_checkpoint, record_db_checkpoint_result, record_db_commit,
    record_fold_commit, record_job, record_pool_acquire, record_pool_acquire_timeout,
    record_wal_reset, record_wal_reset_backoff, register_collector, set_group_commit_totals,
    time_job,
};
pub use hub::{HubMetrics, Job, Outcome, hub, status_class};

/// The `Content-Type` of [`HubMetrics::render`]'s output.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";
