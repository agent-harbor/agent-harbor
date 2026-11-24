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

/// A multi-thread runtime builder with every driver enabled, `workers` async
/// workers (when `None`: `TOKIO_WORKER_THREADS`, as Tokio reads it, or the
/// number of CPUs), named threads and the blocking pool capped at
/// [`max_blocking_threads`].
///
/// Tokio starts its workers when the runtime is built, before any blocking
/// thread exists, so the first `workers` threads it names are the workers.
pub fn multi_thread_builder(workers: Option<usize>) -> tokio::runtime::Builder {
    let workers = workers
        .or_else(|| {
            std::env::var("TOKIO_WORKER_THREADS")
                .ok()
                .and_then(|value| value.trim().parse::<usize>().ok())
        })
        .or_else(|| std::thread::available_parallelism().ok().map(usize::from))
        .unwrap_or(1)
        .max(1);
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
}
