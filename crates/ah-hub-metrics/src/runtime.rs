// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The process runtime's configuration (HHP audit X4): named threads, so a
//! stack capture, `top -H` and the watchdog's lines say which pool a thread
//! is in, and a bounded blocking pool.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The blocking pool's default size cap. Tokio's own default is 512; a
/// blocking task queues once this many run. Set `AH_MAX_BLOCKING_THREADS` to
/// change it.
pub const DEFAULT_MAX_BLOCKING_THREADS: usize = 256;

/// The environment variable that overrides [`DEFAULT_MAX_BLOCKING_THREADS`].
pub const MAX_BLOCKING_THREADS_ENV: &str = "AH_MAX_BLOCKING_THREADS";

/// The worker-thread name prefix: `ah-worker-0` .. `ah-worker-{N-1}`.
pub const WORKER_PREFIX: &str = "ah-worker-";
/// The blocking-thread name prefix: `ah-blocking-{n}`.
pub const BLOCKING_PREFIX: &str = "ah-blocking-";

/// The blocking pool's cap from the environment, or the default.
pub fn max_blocking_threads() -> usize {
    std::env::var(MAX_BLOCKING_THREADS_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MAX_BLOCKING_THREADS)
}

/// The environment variable that sets every runtime's worker count, over
/// what the caller asked for: Tokio's own name for it.
pub const WORKER_THREADS_ENV: &str = "TOKIO_WORKER_THREADS";

/// The worker count of a runtime: [`WORKER_THREADS_ENV`] when it holds a
/// positive number, else `requested`, else the number of CPUs; at least one.
///
/// The variable wins over `requested` so that it stays the operator's
/// fallback when a size chosen in code turns out too small for a command
/// (`ah_cli::RuntimeSize`, RA-M8).
#[must_use]
pub fn resolve_workers(requested: Option<usize>, env: Option<&str>, cpus: Option<usize>) -> usize {
    env.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .or(requested)
        .or(cpus)
        .unwrap_or(1)
        .max(1)
}

/// How long [`RuntimeBuilder::build`] waits for every worker to take its
/// thread. A worker does so within milliseconds of the runtime's start, even
/// on a loaded host. The bound only keeps a runtime whose worker never
/// starts from hanging the process: when it is reached, `build` still
/// returns the runtime (startup does not fail) and logs a warning that a
/// thread's name may not match its work.
pub const WORKER_START_BOUND: Duration = Duration::from_secs(10);

/// The name of the `started`-th thread (counting from 0) a runtime with
/// `workers` workers starts: the first `workers` are `ah-worker-0` ..
/// `ah-worker-{workers-1}`, every later one `ah-blocking-{n}` from 0.
#[must_use]
pub fn thread_name(started: usize, workers: usize) -> String {
    match started.checked_sub(workers) {
        None => format!("{WORKER_PREFIX}{started}"),
        Some(blocking) => format!("{BLOCKING_PREFIX}{blocking}"),
    }
}

/// A multi-thread runtime builder with every driver enabled, the
/// [`resolve_workers`] count of async workers (`workers` when the environment
/// does not set one; `None` for one per CPU), named threads and the blocking
/// pool capped at [`max_blocking_threads`].
///
/// [`RuntimeBuilder::build`] names each thread for the work it runs:
/// `ah-worker-*` for the async workers, `ah-blocking-*` for the blocking
/// pool. It waits for the workers to take their threads first, at most
/// [`WORKER_START_BOUND`]; past that it builds the runtime anyway and logs a
/// warning instead of failing startup.
///
/// One case is not covered: `tokio::task::block_in_place` moves the calling
/// worker's scheduler onto a new `ah-blocking-*` pool thread, and the
/// `ah-worker-*` thread runs the blocking closure until it takes its
/// scheduler back. Tokio does this by design, and a thread's name cannot
/// follow it.
pub fn multi_thread_builder(workers: Option<usize>) -> RuntimeBuilder {
    RuntimeBuilder {
        workers: resolve_workers(
            workers,
            std::env::var(WORKER_THREADS_ENV).ok().as_deref(),
            std::thread::available_parallelism().ok().map(usize::from),
        ),
        max_blocking_threads: max_blocking_threads(),
    }
}

/// The process runtime's settings, from [`multi_thread_builder`]; its
/// [`build`](Self::build) names every thread for the kind of work it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeBuilder {
    workers: usize,
    max_blocking_threads: usize,
}

impl RuntimeBuilder {
    /// The number of async workers the runtime gets.
    #[must_use]
    pub fn workers(&self) -> usize {
        self.workers
    }

    /// Builds the runtime, and returns it once every worker runs on a thread
    /// named `ah-worker-*` (GitHub #718).
    ///
    /// Tokio starts each worker by queueing it as a job on its blocking pool
    /// and starting a pool thread for it, and a pool thread takes whatever
    /// job is oldest, whichever thread it was started for. Names are given
    /// when a thread starts ([`thread_name`]), in start order, and a Rust
    /// thread's name cannot change afterwards. So were blocking work queued
    /// while a worker's job still waited, the `ah-blocking-*` thread started
    /// for that work could take the worker's job, and the blocking work would
    /// run on the `ah-worker-*` thread meant for the worker.
    ///
    /// No other job can be queued before `build` returns, and a worker parks
    /// only on the thread that took its job. So this waits until every worker
    /// has parked once, which an idle worker does at once: by then the first
    /// `workers` threads, the ones named for workers, hold the workers, and
    /// every thread started later runs blocking work only. The wait is
    /// bounded by [`WORKER_START_BOUND`]: once that has passed, `build`
    /// returns the runtime anyway and logs a warning, so startup never fails
    /// or hangs on it.
    ///
    /// `tokio::task::block_in_place` is outside this; see
    /// [`multi_thread_builder`].
    ///
    /// Every call starts a new runtime whose threads are numbered from 0.
    ///
    /// # Errors
    ///
    /// Tokio's, when it cannot create the runtime's drivers or threads.
    pub fn build(&self) -> std::io::Result<tokio::runtime::Runtime> {
        let workers = self.workers;
        let started = Arc::new(AtomicUsize::new(0));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(workers)
            .max_blocking_threads(self.max_blocking_threads)
            .thread_name_fn(move || thread_name(started.fetch_add(1, Ordering::Relaxed), workers))
            .build()?;
        let metrics = runtime.metrics();
        let all_started = wait_until(WORKER_START_BOUND, || {
            (0..metrics.num_workers()).all(|worker| worker_has_parked(&metrics, worker))
        });
        if !all_started {
            tracing::warn!(
                workers,
                bound_ms = WORKER_START_BOUND.as_millis(),
                "not every runtime worker started in time; a thread's name may not match its work"
            );
        }
        Ok(runtime)
    }
}

/// Whether `worker` has parked at least once. Tokio counts parks only where
/// it has 64-bit atomics; elsewhere this answers yes and names stay as
/// started.
#[cfg(target_has_atomic = "64")]
fn worker_has_parked(metrics: &tokio::runtime::RuntimeMetrics, worker: usize) -> bool {
    metrics.worker_park_count(worker) > 0
}

#[cfg(not(target_has_atomic = "64"))]
fn worker_has_parked(_metrics: &tokio::runtime::RuntimeMetrics, _worker: usize) -> bool {
    true
}

/// Polls `done` until it answers true (then true) or `bound` has passed
/// (then false). It is polled at least once.
fn wait_until(bound: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + bound;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_micros(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workers_and_blocking_threads_are_named_apart() {
        let runtime = multi_thread_builder(Some(2)).build().unwrap();
        let (worker, blocking) = runtime.block_on(async {
            let worker = tokio::spawn(async { std::thread::current().name().map(str::to_owned) })
                .await
                .unwrap();
            let blocking =
                tokio::task::spawn_blocking(|| std::thread::current().name().map(str::to_owned))
                    .await
                    .unwrap();
            (worker, blocking)
        });
        let worker = worker.unwrap();
        assert!(
            worker == "ah-worker-0" || worker == "ah-worker-1",
            "{worker}"
        );
        assert!(blocking.unwrap().starts_with(BLOCKING_PREFIX));
    }

    /// GitHub #718: Tokio starts each worker by queueing it on the blocking
    /// pool, and any pool thread takes the oldest queued job. Blocking work
    /// queued right after `build()` used to start a thread named
    /// `ah-blocking-*` that could take a worker's job while the thread named
    /// for it was still starting, leaving the blocking work on an
    /// `ah-worker-*` thread. Every round queues blocking and async work at
    /// once, so the race gets many chances; no round may mix the names up.
    #[test]
    fn work_queued_right_after_build_runs_on_threads_named_for_its_kind() {
        const WORKERS: usize = 4;
        const ROUNDS: usize = 40;
        const JOBS: usize = 16;
        for round in 0..ROUNDS {
            let runtime = multi_thread_builder(Some(WORKERS)).build().unwrap();
            let (blocking, async_tasks) = runtime.block_on(async {
                let blocking: Vec<_> = (0..JOBS)
                    .map(|_| {
                        tokio::task::spawn_blocking(|| {
                            // Hold the thread a moment, so each job needs a
                            // thread of its own and more of them start.
                            std::thread::sleep(std::time::Duration::from_millis(2));
                            std::thread::current().name().map(str::to_owned)
                        })
                    })
                    .collect();
                let async_tasks: Vec<_> = (0..JOBS)
                    .map(|_| {
                        tokio::spawn(async { std::thread::current().name().map(str::to_owned) })
                    })
                    .collect();
                let mut blocking_names = Vec::new();
                for job in blocking {
                    blocking_names.push(job.await.unwrap());
                }
                let mut async_names = Vec::new();
                for task in async_tasks {
                    async_names.push(task.await.unwrap());
                }
                (blocking_names, async_names)
            });
            for name in &blocking {
                assert!(
                    name.as_deref().is_some_and(|name| name.starts_with(BLOCKING_PREFIX)),
                    "round {round}: blocking work ran on {name:?}; all: {blocking:?}"
                );
            }
            for name in &async_tasks {
                let is_worker = name
                    .as_deref()
                    .and_then(|name| name.strip_prefix(WORKER_PREFIX))
                    .and_then(|index| index.parse::<usize>().ok())
                    .is_some_and(|index| index < WORKERS);
                assert!(
                    is_worker,
                    "round {round}: async task ran on {name:?}; all: {async_tasks:?}"
                );
            }
        }
    }

    /// Threads are named in start order: the first `workers` for the
    /// workers, every later one for blocking work, each kind from 0.
    #[test]
    fn threads_are_named_by_start_order_workers_first() {
        let names: Vec<_> = (0..5).map(|started| thread_name(started, 2)).collect();
        assert_eq!(
            names,
            [
                "ah-worker-0",
                "ah-worker-1",
                "ah-blocking-0",
                "ah-blocking-1",
                "ah-blocking-2"
            ]
        );
        assert_eq!(thread_name(0, 0), "ah-blocking-0");
    }

    /// The wait for the workers ends as soon as they are up, and ends anyway
    /// (answering false) once its bound has passed, so a worker that never
    /// starts cannot hang `build`.
    #[test]
    fn the_wait_for_the_workers_is_bounded() {
        let mut polls = 0;
        assert!(wait_until(Duration::ZERO, || {
            polls += 1;
            true
        }));
        assert_eq!(polls, 1, "polled once even with no time left");

        let mut polls = 0;
        assert!(wait_until(Duration::from_secs(60), || {
            polls += 1;
            polls == 3
        }));
        assert_eq!(polls, 3);

        let started = Instant::now();
        assert!(!wait_until(Duration::from_millis(20), || false));
        assert!(started.elapsed() >= Duration::from_millis(20));
    }

    /// `build` hands back a runtime whose every worker has started, and each
    /// call numbers its own threads from 0.
    #[test]
    fn build_returns_once_every_worker_has_started() {
        let builder = multi_thread_builder(Some(3));
        assert_eq!(builder.workers(), 3);
        for _ in 0..2 {
            let runtime = builder.build().unwrap();
            let metrics = runtime.metrics();
            assert_eq!(metrics.num_workers(), 3);
            assert!((0..3).all(|worker| worker_has_parked(&metrics, worker)));
            let blocking = runtime.block_on(async {
                tokio::task::spawn_blocking(|| std::thread::current().name().map(str::to_owned))
                    .await
                    .unwrap()
            });
            assert_eq!(blocking.as_deref(), Some("ah-blocking-0"));
        }
    }

    /// `TOKIO_WORKER_THREADS` wins over the size asked for in code (the
    /// operator's fallback); without it the request stands, and without a
    /// request the CPUs decide. Nothing yields zero workers.
    #[test]
    fn the_environment_overrides_the_requested_worker_count() {
        assert_eq!(resolve_workers(Some(2), Some("8"), Some(32)), 8);
        assert_eq!(resolve_workers(Some(2), Some(" 3 "), Some(32)), 3);
        assert_eq!(resolve_workers(Some(2), None, Some(32)), 2);
        assert_eq!(resolve_workers(None, None, Some(32)), 32);
        for unusable in ["", "0", "many", "-1"] {
            assert_eq!(
                resolve_workers(Some(2), Some(unusable), Some(32)),
                2,
                "{unusable:?}"
            );
        }
        assert_eq!(resolve_workers(None, None, None), 1);
        assert_eq!(resolve_workers(Some(0), None, Some(32)), 1);
    }
}
