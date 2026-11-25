// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The runtime watchdog: a task that asks to wake every [`TICK`] and measures
//! how late it woke. A late tick means no worker was free to run it, or the
//! timer was not being driven: the runtime as a whole was stalled. (One
//! blocked worker among several leaves the tick on time; the per-poll check
//! of [`crate::context`] names that one.)
//!
//! It also samples the runtime's stable metrics into the registry at each
//! scrape: workers, alive tasks, the global queue, and each worker's busy time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::time::Instant;

use crate::context::{LONG_STALL, PERF_TARGET, SLOW_POLL};
use crate::hub::hub;

/// How often the watchdog asks to wake.
pub const TICK: Duration = Duration::from_millis(100);

static STARTED: AtomicBool = AtomicBool::new(false);

/// Start the watchdog and the runtime sampler on `handle`, once per process.
/// Later calls do nothing, so every server a process builds can call it.
pub fn start(handle: &tokio::runtime::Handle) {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let sampled = handle.clone();
    hub().collectors.register("runtime", move || sample_runtime(&sampled));
    handle.spawn(run());
}

/// The watchdog loop.
pub async fn run() {
    loop {
        let deadline = Instant::now() + TICK;
        tokio::time::sleep_until(deadline).await;
        observe_tick(Instant::now().saturating_duration_since(deadline));
    }
}

/// Record one tick that ran `late` after its deadline.
pub fn observe_tick(late: Duration) {
    let metrics = hub();
    metrics.runtime_watchdog_lateness_seconds.with(&[]).observe_duration(late);
    if late >= SLOW_POLL {
        metrics.runtime_stalls_total.with(&["100ms", "tick"]).inc();
        if late >= LONG_STALL {
            metrics.runtime_stalls_total.with(&["1s", "tick"]).inc();
        }
        tracing::warn!(
            target: PERF_TARGET,
            late_ms = late.as_secs_f64() * 1000.0,
            "runtime stall: the watchdog tick ran late"
        );
    }
}

fn sample_runtime(handle: &tokio::runtime::Handle) {
    let metrics = hub();
    let runtime = handle.metrics();
    let workers = runtime.num_workers();
    metrics.runtime_workers.with(&[]).set(workers as f64);
    metrics.runtime_alive_tasks.with(&[]).set(runtime.num_alive_tasks() as f64);
    metrics
        .runtime_global_queue_depth
        .with(&[])
        .set(runtime.global_queue_depth() as f64);
    for worker in 0..workers {
        let busy = runtime.worker_total_busy_duration(worker);
        metrics
            .runtime_worker_busy_seconds_total
            .with(&[&worker.to_string()])
            .set(busy.as_secs_f64());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_tick_is_a_stall_and_an_on_time_one_is_not() {
        let stalls = || hub().runtime_stalls_total.with(&["100ms", "tick"]).get();
        let long = || hub().runtime_stalls_total.with(&["1s", "tick"]).get();
        let (before, before_long) = (stalls(), long());
        observe_tick(Duration::from_millis(2));
        assert_eq!(stalls(), before);
        observe_tick(Duration::from_millis(300));
        assert_eq!(stalls(), before + 1);
        assert_eq!(long(), before_long);
        observe_tick(Duration::from_millis(1500));
        assert_eq!(long(), before_long + 1);
    }
}
