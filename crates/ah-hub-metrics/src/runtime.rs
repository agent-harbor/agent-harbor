// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The process runtime's configuration (HHP audit X4): named threads, so a
//! stack capture, `top -H` and the watchdog's lines say which pool a thread
//! is in, and a bounded blocking pool.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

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

/// A multi-thread runtime builder with every driver enabled, the
/// [`resolve_workers`] count of async workers (`workers` when the environment
/// does not set one; `None` for one per CPU), named threads and the blocking
/// pool capped at [`max_blocking_threads`].
///
/// Tokio starts its workers when the runtime is built, before any blocking
/// thread exists, so the first `workers` threads it names are the workers.
pub fn multi_thread_builder(workers: Option<usize>) -> tokio::runtime::Builder {
    let workers = resolve_workers(
        workers,
        std::env::var(WORKER_THREADS_ENV).ok().as_deref(),
        std::thread::available_parallelism().ok().map(usize::from),
    );
    let started = Arc::new(AtomicUsize::new(0));
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder
        .enable_all()
        .worker_threads(workers)
        .max_blocking_threads(max_blocking_threads())
        .thread_name_fn(move || {
            let n = started.fetch_add(1, Ordering::Relaxed);
            if n < workers {
                format!("{WORKER_PREFIX}{n}")
            } else {
                format!("{BLOCKING_PREFIX}{}", n - workers)
            }
        });
    builder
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
