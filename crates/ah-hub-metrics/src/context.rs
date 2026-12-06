// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a unit of work is (a request's route, a job), carried while its future
//! is polled, so that what happens inside it can be attributed:
//!
//! - a database pool acquisition adds its wait to the unit's pool-wait total
//!   and is labelled with the unit's workload;
//! - a single poll that holds the worker for [`SLOW_POLL`] or more is reported
//!   at WARN with the unit's name: the worker was blocked, by that unit.
//!
//! The context is a thread-local set for the duration of each poll of an
//! [`Instrumented`] future, which is how `tokio::task_local!` works too; work
//! the unit spawns onto other tasks is not attributed to it.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use crate::hub::{Job, Outcome, hub};

/// The log target of the hub's operational timing lines (slow requests, slow
/// jobs, blocked workers). `ah-logging` copies it to stderr when the log goes
/// to a file, so it reaches the journal.
pub const PERF_TARGET: &str = "ah_hub_perf";

/// A poll this long or longer blocked its worker (HPA-AREQ2: never ≥ 100 ms).
pub const SLOW_POLL: Duration = Duration::from_millis(100);
/// The second stall threshold (PAGE alert in the fleet's rules).
pub const LONG_STALL: Duration = Duration::from_secs(1);
/// A job slower than this is logged.
pub const SLOW_JOB: Duration = Duration::from_secs(1);

/// The `workload` label of work that is not a request (the `Workload` enum of
/// `ah_local_db::admission` names the rest).
pub const UNATTRIBUTED: &str = "unattributed";
/// The `workload` label of an HTTP request.
pub const REQUEST_API: &str = "request_api";

/// One unit of work.
#[derive(Debug)]
pub struct TaskContext {
    /// The `workload` label of database work done inside it.
    pub workload: &'static str,
    /// What it is, for a log line: `GET /api/v1/sessions/{id}` or `job summary_fold`.
    pub name: Arc<str>,
    pool_wait_nanos: AtomicU64,
    acquisitions: AtomicU64,
    /// The read pool's share of the two above (REST-Service/API.md
    /// HPA-AREQ4: a session list's line names its read-pool waits).
    read_pool_wait_nanos: AtomicU64,
    read_acquisitions: AtomicU64,
    /// Values the unit read once and its later steps reuse ([`Self::memo`]),
    /// by key: kept for the unit alone, so nothing outlives it.
    memos:
        std::sync::Mutex<std::collections::HashMap<String, Arc<dyn std::any::Any + Send + Sync>>>,
}

impl TaskContext {
    pub fn new(workload: &'static str, name: impl Into<Arc<str>>) -> Arc<Self> {
        Arc::new(Self {
            workload,
            name: name.into(),
            pool_wait_nanos: AtomicU64::new(0),
            acquisitions: AtomicU64::new(0),
            read_pool_wait_nanos: AtomicU64::new(0),
            read_acquisitions: AtomicU64::new(0),
            memos: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    /// Time spent waiting for pooled database connections so far.
    pub fn pool_wait(&self) -> Duration {
        Duration::from_nanos(self.pool_wait_nanos.load(Ordering::Relaxed))
    }

    /// Pooled connections acquired so far.
    pub fn acquisitions(&self) -> u64 {
        self.acquisitions.load(Ordering::Relaxed)
    }

    /// Time spent waiting for the read pool's connections so far.
    pub fn read_pool_wait(&self) -> Duration {
        Duration::from_nanos(self.read_pool_wait_nanos.load(Ordering::Relaxed))
    }

    /// Read-pool connections acquired so far.
    pub fn read_acquisitions(&self) -> u64 {
        self.read_acquisitions.load(Ordering::Relaxed)
    }

    /// The value memoized under `key` for this unit, if any.
    pub fn memo<T: std::any::Any + Send + Sync>(&self, key: &str) -> Option<Arc<T>> {
        let memos = self.memos.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(memos.get(key)?).downcast::<T>().ok()
    }

    /// Memoize `value` under `key` for the rest of this unit (HHP-M6: a
    /// request's steps read a session's row once).
    pub fn remember<T: std::any::Any + Send + Sync>(&self, key: &str, value: Arc<T>) {
        self.memos
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.to_string(), value);
    }

    fn add_pool_wait(&self, pool: &str, wait: Duration) {
        let nanos = u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX);
        self.pool_wait_nanos.fetch_add(nanos, Ordering::Relaxed);
        self.acquisitions.fetch_add(1, Ordering::Relaxed);
        if pool == "read" {
            self.read_pool_wait_nanos.fetch_add(nanos, Ordering::Relaxed);
            self.read_acquisitions.fetch_add(1, Ordering::Relaxed);
        }
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<TaskContext>>> = const { RefCell::new(None) };
}

/// The context of the unit being polled on this thread, if any.
pub fn current() -> Option<Arc<TaskContext>> {
    CURRENT.with(|current| current.borrow().clone())
}

/// Record one pooled-connection acquisition: its wait goes to the current
/// unit's total and to `ah_hub_db_pool_acquire_duration_seconds{pool,workload}`.
pub fn record_pool_acquire(pool: &str, wait: Duration) {
    let workload = CURRENT.with(|current| {
        let current = current.borrow();
        match current.as_ref() {
            Some(context) => {
                context.add_pool_wait(pool, wait);
                context.workload
            }
            None => UNATTRIBUTED,
        }
    });
    hub()
        .db_pool_acquire_duration_seconds
        .with(&[pool, workload])
        .observe_duration(wait);
}

/// Record one pooled-connection acquisition that timed out, as
/// `ah_hub_db_pool_acquire_timeouts_total{pool,workload}`. The workload is the
/// current unit's; `pool` is [`UNKNOWN_POOL`] when the caller cannot tell
/// (`sqlx` 0.8's `PoolTimedOut` names no pool).
pub fn record_pool_acquire_timeout(pool: &str) {
    let workload = CURRENT
        .with(|current| current.borrow().as_ref().map_or(UNATTRIBUTED, |context| context.workload));
    hub().db_pool_acquire_timeouts_total.with(&[pool, workload]).inc();
}

/// The `pool` label of a timeout whose pool is not known.
pub const UNKNOWN_POOL: &str = "unknown";

/// Record one commit of a write transaction on `pool`
/// (`ah_hub_db_commit_duration_seconds{pool}`): the time from asking to commit
/// to the commit's return, the fsync included. For the hub's commit path
/// (HHP-M5's group commit: one call per group).
pub fn record_db_commit(pool: &str, elapsed: Duration) {
    hub().db_commit_duration_seconds.with(&[pool]).observe_duration(elapsed);
}

/// The `ah_hub_append_step_duration_seconds{step}` series of a recording
/// append's `step` (`parse`, `write`, `hwm_commit`, ...: the hub's append
/// timing), so a release run's step tails are visible, not only a test's
/// means (HHP-M5). Looking a series up takes the family's lock and builds its
/// key: the append timing does it once per step and keeps the series, so an
/// append's observation is only the histogram's atomic adds.
pub fn append_step_histogram(step: &'static str) -> Arc<crate::registry::Histogram> {
    hub().append_step_duration_seconds.with(&[step])
}

/// Record one run of `step` ([`append_step_histogram`], looked up each
/// call: for tests and rare callers).
pub fn record_append_step(step: &'static str, elapsed: Duration) {
    append_step_histogram(step).observe_duration(elapsed);
}

/// Record one recording-summary fold-writer batch: `rows` rows written in a
/// transaction that took `transaction` from begin to commit, under the row
/// lock held for `held` (HHP-M5).
pub fn record_fold_commit(rows: usize, transaction: Duration, held: Duration) {
    // The three series, looked up once: a batch's observations are atomic
    // adds only, with no lock and no allocation.
    static SERIES: std::sync::OnceLock<[Arc<crate::registry::Histogram>; 3]> =
        std::sync::OnceLock::new();
    let [rows_series, duration, hold] = SERIES.get_or_init(|| {
        let metrics = hub();
        [
            metrics.fold_commit_rows.with(&[]),
            metrics.fold_commit_duration_seconds.with(&[]),
            metrics.fold_commit_hold_seconds.with(&[]),
        ]
    });
    rows_series.observe(rows as f64);
    duration.observe_duration(transaction);
    hold.observe_duration(held);
}

/// Set the high-water-mark group committer's totals since start: `commits`
/// carrying `bumps`, and the seconds spent acquiring, in statements (the
/// write lock) and committing (HHP-M5). Called by a scrape-time collector.
pub fn set_group_commit_totals(
    commits: u64,
    bumps: u64,
    acquire: Duration,
    statements: Duration,
    commit: Duration,
) {
    let metrics = hub();
    // Counters: raised to the committer's totals, which only grow.
    for (counter, total) in [
        (metrics.group_commits_total.with(&[]), commits),
        (metrics.group_commit_bumps_total.with(&[]), bumps),
    ] {
        counter.add(total.saturating_sub(counter.get()));
    }
    for (phase, seconds) in [
        ("acquire", acquire),
        ("statements", statements),
        ("commit", commit),
    ] {
        metrics
            .group_commit_seconds_total
            .with(&[phase])
            .raise_to(seconds.as_secs_f64());
    }
}

/// Run `collect` before every render of the hub's metrics, under `key` (a
/// second registration with the same key replaces the first).
pub fn register_collector(key: &str, collect: impl Fn() + Send + Sync + 'static) {
    hub().collectors.register(key, collect);
}

/// Record one WAL checkpoint on `pool` in `mode` (`passive`, `full`,
/// `restart`, `truncate`) as `ah_hub_db_checkpoint_duration_seconds{pool,mode}`;
/// one over [`SLOW_JOB`] is also logged.
pub fn record_db_checkpoint(pool: &str, mode: CheckpointMode, elapsed: Duration) {
    hub()
        .db_checkpoint_duration_seconds
        .with(&[pool, mode.as_str()])
        .observe_duration(elapsed);
    if elapsed >= SLOW_JOB {
        tracing::info!(
            target: PERF_TARGET,
            pool,
            mode = mode.as_str(),
            duration_ms = elapsed.as_secs_f64() * 1000.0,
            "slow checkpoint"
        );
    }
}

/// Record a WAL checkpoint's row on `pool` in `mode` (HF10): its frames as
/// `ah_hub_db_checkpoint_frames{pool,mode,frames}`, a blocked one in
/// `ah_hub_db_checkpoint_busy_total`, and the WAL's size after it as
/// `ah_hub_db_wal_bytes{pool}`.
pub fn record_db_checkpoint_result(
    pool: &str,
    mode: CheckpointMode,
    busy: bool,
    log_frames: i64,
    checkpointed_frames: i64,
    wal_bytes: u64,
) {
    let metrics = hub();
    let mode = mode.as_str();
    metrics.db_checkpoint_frames.with(&[pool, mode, "log"]).set(log_frames as f64);
    metrics
        .db_checkpoint_frames
        .with(&[pool, mode, "checkpointed"])
        .set(checkpointed_frames as f64);
    if busy {
        metrics.db_checkpoint_busy_total.with(&[pool, mode]).inc();
    }
    metrics.db_wal_bytes.with(&[pool]).set(wal_bytes as f64);
}

/// Record a WAL reset on `pool` (HF10) with its `outcome` (`ok`, `busy`,
/// `error`) as `ah_hub_db_wal_resets_total{pool,outcome}`; a successful one
/// also sets `ah_hub_db_wal_last_reset_seconds{pool}` to now.
pub fn record_wal_reset(pool: &str, outcome: &str) {
    let metrics = hub();
    let outcome = match outcome {
        "ok" => "ok",
        "busy" => "busy",
        _ => "error",
    };
    metrics.db_wal_resets_total.with(&[pool, outcome]).inc();
    if outcome == "ok" {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64());
        metrics.db_wal_last_reset_seconds.with(&[pool]).set(now);
    }
}

/// Record the checkpointer's current WAL reset backoff on `pool` (HF10c) as
/// `ah_hub_db_wal_reset_backoff_seconds{pool}`.
pub fn record_wal_reset_backoff(pool: &str, seconds: f64) {
    hub().db_wal_reset_backoff_seconds.with(&[pool]).set(seconds);
}

/// The mode of a WAL checkpoint (`PRAGMA wal_checkpoint(<mode>)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckpointMode {
    Passive,
    Full,
    Restart,
    Truncate,
}

impl CheckpointMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CheckpointMode::Passive => "passive",
            CheckpointMode::Full => "full",
            CheckpointMode::Restart => "restart",
            CheckpointMode::Truncate => "truncate",
        }
    }
}

/// Restores the previous context when a poll ends, unwinding included.
struct Restore(Option<Arc<TaskContext>>);

impl Drop for Restore {
    fn drop(&mut self) {
        let previous = self.0.take();
        CURRENT.with(|current| *current.borrow_mut() = previous);
    }
}

/// Run `f` with `context` current on this thread, and report the call if it
/// held the thread for [`SLOW_POLL`] or more. `phase` says which part of the
/// unit was running (`handler`, `body`, `job`).
pub fn enter<R>(context: &Arc<TaskContext>, phase: &'static str, f: impl FnOnce() -> R) -> R {
    let previous = CURRENT.with(|current| current.borrow_mut().replace(Arc::clone(context)));
    let _restore = Restore(previous);
    let started = Instant::now();
    let result = f();
    let held = started.elapsed();
    if held >= SLOW_POLL {
        report_blocked_worker(&context.name, phase, held);
    }
    result
}

/// A worker was held by one poll for `held`.
pub fn report_blocked_worker(name: &str, phase: &'static str, held: Duration) {
    let metrics = hub();
    metrics.runtime_stalls_total.with(&["100ms", "poll"]).inc();
    if held >= LONG_STALL {
        metrics.runtime_stalls_total.with(&["1s", "poll"]).inc();
    }
    tracing::warn!(
        target: PERF_TARGET,
        unit = name,
        phase,
        held_ms = held.as_secs_f64() * 1000.0,
        thread = std::thread::current().name().unwrap_or("?"),
        "blocked worker: one poll held an async worker"
    );
}

/// A future polled with a [`TaskContext`] current.
pub struct Instrumented<F> {
    inner: F,
    context: Arc<TaskContext>,
    phase: &'static str,
}

impl<F> Instrumented<F> {
    pub fn new(inner: F, context: Arc<TaskContext>, phase: &'static str) -> Self {
        Self {
            inner,
            context,
            phase,
        }
    }

    pub fn context(&self) -> &Arc<TaskContext> {
        &self.context
    }
}

impl<F: Future> Future for Instrumented<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        // SAFETY: `inner` is structurally pinned: it is never moved out of
        // `self`, and `Instrumented` has no `Drop` impl and is `Unpin` only
        // when `F` is. The other fields are not pinned.
        let this = unsafe { self.get_unchecked_mut() };
        let inner = unsafe { Pin::new_unchecked(&mut this.inner) };
        let context = Arc::clone(&this.context);
        enter(&context, this.phase, || inner.poll(cx))
    }
}

/// `future` run in a context of its own named for `job` ("job <name>"), so
/// its pooled-connection acquires are labelled `workload=<name>` and its
/// whole-history reads are counted under its name; unlike [`time_job`] it
/// records no job duration, for work that loops for the server's life (a
/// queue's worker) or runs per event (HHP-M6). An inner context wins over an
/// outer one while its future is polled.
pub fn in_background<F: Future>(job: Job, future: F) -> Instrumented<F> {
    let context = TaskContext::new(job.as_str(), format!("job {}", job.as_str()));
    Instrumented::new(future, context, "job")
}

/// Whether a job's result counts as a success.
pub trait JobResult {
    fn outcome(&self) -> Outcome;
}

impl JobResult for () {
    fn outcome(&self) -> Outcome {
        Outcome::Ok
    }
}

impl<T, E> JobResult for Result<T, E> {
    fn outcome(&self) -> Outcome {
        match self {
            Ok(_) => Outcome::Ok,
            Err(_) => Outcome::Error,
        }
    }
}

impl<T> JobResult for Option<T> {
    fn outcome(&self) -> Outcome {
        Outcome::Ok
    }
}

/// Run one execution of a background job: its duration goes to
/// `ah_hub_job_duration_seconds{job,outcome}`, a run slower than [`SLOW_JOB`]
/// is logged at INFO, and its polls are watched like a request's.
pub async fn time_job<F>(job: Job, future: F) -> F::Output
where
    F: Future,
    F::Output: JobResult,
{
    // Its database work is labelled with the job (HHP-M6: the holders of the
    // main pool after a restart were all `unattributed`).
    let context = TaskContext::new(job.as_str(), format!("job {}", job.as_str()));
    let started = Instant::now();
    let output = Instrumented::new(future, Arc::clone(&context), "job").await;
    record_job(
        job,
        output.outcome(),
        started.elapsed(),
        context.pool_wait(),
    );
    output
}

/// Record a job execution timed by the caller (a synchronous job, or one on
/// the blocking pool).
pub fn record_job(job: Job, outcome: Outcome, elapsed: Duration, pool_wait: Duration) {
    hub()
        .job_duration_seconds
        .with(&[job.as_str(), outcome.as_str()])
        .observe_duration(elapsed);
    if elapsed >= SLOW_JOB {
        tracing::info!(
            target: PERF_TARGET,
            job = job.as_str(),
            outcome = outcome.as_str(),
            duration_ms = elapsed.as_secs_f64() * 1000.0,
            pool_wait_ms = pool_wait.as_secs_f64() * 1000.0,
            "slow job"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquisitions_are_attributed_to_the_current_unit() {
        let context = TaskContext::new(REQUEST_API, "GET /x");
        enter(&context, "handler", || {
            record_pool_acquire("test_attrib", Duration::from_millis(3));
            record_pool_acquire("test_attrib", Duration::from_millis(2));
        });
        record_pool_acquire("test_attrib", Duration::from_millis(7));
        assert_eq!(context.pool_wait(), Duration::from_millis(5));
        assert_eq!(context.acquisitions(), 2);
        let metrics = hub();
        let attributed = metrics
            .db_pool_acquire_duration_seconds
            .get(&["test_attrib", REQUEST_API])
            .unwrap();
        assert_eq!(attributed.count(), 2);
        let other = metrics
            .db_pool_acquire_duration_seconds
            .get(&["test_attrib", UNATTRIBUTED])
            .unwrap();
        assert_eq!(other.count(), 1);
        assert!(current().is_none(), "the context ends with the poll");
    }

    /// HHP-M6: the holders of the pool are named. An acquire made inside
    /// `in_background` is labelled with its job, one inside `time_job` with
    /// that job (no longer `unattributed`), and an inner context wins over an
    /// outer one while its future is polled.
    #[tokio::test]
    async fn background_work_is_attributed_to_its_job() {
        let series = |workload: &str| {
            hub()
                .db_pool_acquire_duration_seconds
                .get(&["test_holder", workload])
                .map_or(0, |histogram| histogram.count())
        };
        let fill = crate::Job::UsageFill.as_str();
        let backfill = crate::Job::StartupBackfill.as_str();
        let fold = crate::Job::SummaryFold.as_str();
        let view = crate::Job::AccountLimitsView.as_str();
        let warmth = crate::Job::CacheWarmth.as_str();
        let (view_before, warmth_before) = (series(view), series(warmth));
        // HF-holders: the account limits view's rebuild and the cache-warmth
        // job, the main pool's largest named holders on 0.6.18.
        in_background(crate::Job::AccountLimitsView, async {
            record_pool_acquire("test_holder", Duration::from_millis(1));
        })
        .await;
        time_job(crate::Job::CacheWarmth, async {
            record_pool_acquire("test_holder", Duration::from_millis(1));
        })
        .await;
        assert_eq!(
            (series(view), series(warmth)),
            (view_before + 1, warmth_before + 1),
            "the view rebuild and cache warmth are each named"
        );
        let before = (
            series(fill),
            series(backfill),
            series(fold),
            series(UNATTRIBUTED),
        );
        in_background(crate::Job::UsageFill, async {
            record_pool_acquire("test_holder", Duration::from_millis(1));
            assert_eq!(
                current().expect("a context").name.as_ref(),
                "job usage_fill"
            );
        })
        .await;
        time_job(crate::Job::SummaryFold, async {
            record_pool_acquire("test_holder", Duration::from_millis(1));
            in_background(crate::Job::StartupBackfill, async {
                record_pool_acquire("test_holder", Duration::from_millis(1));
            })
            .await;
        })
        .await;
        assert_eq!(
            (
                series(fill),
                series(backfill),
                series(fold),
                series(UNATTRIBUTED)
            ),
            (before.0 + 1, before.1 + 1, before.2 + 1, before.3),
            "each acquire under its own job, none unattributed"
        );
        assert!(current().is_none(), "the contexts end with their polls");
    }

    #[test]
    fn a_long_poll_is_counted_as_a_stall() {
        let before = hub().runtime_stalls_total.with(&["100ms", "poll"]).get();
        let context = TaskContext::new(REQUEST_API, "GET /slow");
        enter(&context, "handler", || {
            std::thread::sleep(Duration::from_millis(120))
        });
        let after = hub().runtime_stalls_total.with(&["100ms", "poll"]).get();
        assert!(after > before);
    }

    #[test]
    fn timeouts_commits_and_checkpoints_are_recorded() {
        let context = TaskContext::new(REQUEST_API, "GET /t");
        enter(&context, "handler", || {
            record_pool_acquire_timeout(UNKNOWN_POOL)
        });
        let timeouts =
            hub().db_pool_acquire_timeouts_total.get(&[UNKNOWN_POOL, REQUEST_API]).unwrap();
        assert!(timeouts.get() >= 1);
        record_db_commit("test_commit", Duration::from_millis(3));
        record_db_checkpoint(
            "test_commit",
            CheckpointMode::Passive,
            Duration::from_millis(40),
        );
        record_append_step("test_step", Duration::from_millis(2));
        record_fold_commit(3, Duration::from_millis(4), Duration::from_millis(5));
        register_collector("test_group_commit", || {
            set_group_commit_totals(
                7,
                21,
                Duration::from_millis(1),
                Duration::from_millis(2),
                Duration::from_millis(3),
            );
        });
        let rendered = hub().render();
        for expected in [
            "ah_hub_fold_commit_rows_count 1",
            "ah_hub_group_commits_total 7",
            "ah_hub_group_commit_bumps_total 21",
            "ah_hub_group_commit_seconds_total{phase=\"commit\"} 0.003",
            "# TYPE ah_hub_group_commit_seconds_total counter",
        ] {
            assert!(rendered.contains(expected), "{expected} in {rendered}");
        }
        assert!(
            rendered.contains("ah_hub_append_step_duration_seconds_count{step=\"test_step\"} 1"),
            "{rendered}"
        );
        assert!(
            rendered.contains("ah_hub_db_commit_duration_seconds_count{pool=\"test_commit\"} 1"),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "ah_hub_db_checkpoint_duration_seconds_count{pool=\"test_commit\",mode=\"passive\"} 1"
            ),
            "{rendered}"
        );
    }

    #[tokio::test]
    async fn time_job_records_outcome() {
        let ok: Result<(), ()> = time_job(Job::Gc, async { Ok(()) }).await;
        let err: Result<(), ()> = time_job(Job::Gc, async { Err(()) }).await;
        assert!(ok.is_ok() && err.is_err());
        let metrics = hub();
        assert!(metrics.job_duration_seconds.get(&["gc", "ok"]).unwrap().count() >= 1);
        assert!(metrics.job_duration_seconds.get(&["gc", "error"]).unwrap().count() >= 1);
    }
}
