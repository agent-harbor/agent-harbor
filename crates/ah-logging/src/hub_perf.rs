// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's performance observability in the subscriber (HHP-M1):
//!
//! - the operational timing lines (target [`PERF_TARGET`]: slow requests,
//!   slow jobs, blocked workers, "Server listening") are copied to stderr
//!   when the process logs to a file and asked for it
//!   ([`copy_perf_lines_to_stderr`]), so a service's journal carries them;
//! - every pooled-connection acquisition `sqlx` reports (target
//!   `sqlx::pool::acquire`) is recorded with [`ah_hub_metrics::record_pool_acquire`],
//!   attributed to the unit of work being polled.
//!
//! `sqlx` 0.8 names no pool in its acquisition event, so `ah-local-db`
//! configures each timed pool to report at its own level ([`pool_of_acquire`]):
//! the main pool at TRACE, the SQLite read pool at DEBUG. Acquisitions slower
//! than the pool's slow threshold are reported at WARN instead, with the
//! threshold, which tells the two apart: 1 s for the read pool, 2 s (sqlx's
//! default) for the main pool.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

pub use ah_hub_metrics::PERF_TARGET;

/// The target of `sqlx`'s pool-acquisition events.
pub const SQLX_ACQUIRE_TARGET: &str = "sqlx::pool::acquire";

/// The read pool's slow-acquire threshold, which identifies its slow events.
pub const READ_POOL_SLOW_ACQUIRE_SECS: f64 = 1.0;

static PERF_TO_STDERR: AtomicBool = AtomicBool::new(false);

/// Copy the [`PERF_TARGET`] lines at INFO and above to stderr as well, when
/// the process logs to a file. A server sets it; a TUI never does. Nothing is
/// written while stderr is reserved ([`crate::reserve_stderr`]).
pub fn copy_perf_lines_to_stderr(enabled: bool) {
    PERF_TO_STDERR.store(enabled, Ordering::Relaxed);
}

pub(crate) fn perf_to_stderr_enabled(metadata: &tracing::Metadata<'_>) -> bool {
    PERF_TO_STDERR.load(Ordering::Relaxed)
        && metadata.target() == PERF_TARGET
        && *metadata.level() <= Level::INFO
}

/// Stderr, or nothing while it is reserved.
#[derive(Clone, Copy, Default)]
pub(crate) struct PerfStderr;

pub(crate) enum PerfStderrWriter {
    Stderr(std::io::Stderr),
    Discard,
}

impl std::io::Write for PerfStderrWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            PerfStderrWriter::Stderr(stderr) => stderr.write(buf),
            PerfStderrWriter::Discard => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            PerfStderrWriter::Stderr(stderr) => stderr.flush(),
            PerfStderrWriter::Discard => Ok(()),
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for PerfStderr {
    type Writer = PerfStderrWriter;

    fn make_writer(&'a self) -> Self::Writer {
        if crate::stderr_is_reserved() {
            PerfStderrWriter::Discard
        } else {
            PerfStderrWriter::Stderr(std::io::stderr())
        }
    }
}

/// The pool an acquisition event came from (see the module documentation).
pub fn pool_of_acquire(level: &Level, slow_threshold_secs: Option<f64>) -> &'static str {
    match slow_threshold_secs {
        Some(threshold) if (threshold - READ_POOL_SLOW_ACQUIRE_SECS).abs() < 1e-9 => "read",
        Some(_) => "main",
        None if *level == Level::TRACE => "main",
        None if *level == Level::DEBUG => "read",
        None => "other",
    }
}

/// Records `sqlx`'s pool-acquisition events as metrics.
pub struct PoolAcquireLayer;

#[derive(Default)]
struct AcquireFields {
    acquired_after_secs: Option<f64>,
    slow_threshold_secs: Option<f64>,
    /// `event` of a [`PERF_TARGET`] line (`pool_acquire_timeout`,
    /// `db_commit`, `db_checkpoint`), and its `pool`, `mode`, `elapsed_secs`.
    event: Option<String>,
    pool: Option<String>,
    mode: Option<String>,
    elapsed_secs: Option<f64>,
    /// A checkpoint's row (HF10): `busy`, `log`, `checkpointed` frames, the
    /// WAL's size after it, and a reset's outcome.
    busy: Option<i64>,
    log: Option<i64>,
    checkpointed: Option<i64>,
    wal_bytes: Option<u64>,
    reset: Option<String>,
    /// HF10c: the reset backoff after the attempt, seconds.
    backoff_secs: Option<f64>,
}

/// The `event` of `ah-local-db`'s line per committed transaction (HHP-M5's
/// group commit): `pool`, `elapsed_secs`, at TRACE.
pub const DB_COMMIT_EVENT: &str = "db_commit";
/// The `event` of `ah-local-db`'s line per WAL checkpoint: `pool`, `mode`,
/// `elapsed_secs`, at TRACE.
pub const DB_CHECKPOINT_EVENT: &str = "db_checkpoint";

/// A `pool` label from an event, from the bounded set the hub uses.
fn pool_label(pool: Option<&str>) -> &'static str {
    match pool {
        Some("main") => "main",
        Some("read") => "read",
        Some("worker") => "worker",
        Some("history") => "history",
        _ => "other",
    }
}

fn checkpoint_mode(mode: Option<&str>) -> ah_hub_metrics::CheckpointMode {
    use ah_hub_metrics::CheckpointMode;
    match mode {
        Some("full") => CheckpointMode::Full,
        Some("restart") => CheckpointMode::Restart,
        Some("truncate") => CheckpointMode::Truncate,
        _ => CheckpointMode::Passive,
    }
}

/// The `event` of `ah_local_db::note_sqlx_error`'s line.
pub const POOL_ACQUIRE_TIMEOUT_EVENT: &str = "pool_acquire_timeout";

impl Visit for AcquireFields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        match field.name() {
            // sqlx spells it this way.
            "aquired_after_secs" | "acquired_after_secs" => self.acquired_after_secs = Some(value),
            "slow_acquire_threshold_secs" => self.slow_threshold_secs = Some(value),
            "elapsed_secs" => self.elapsed_secs = Some(value),
            "backoff_secs" => self.backoff_secs = Some(value),
            _ => {}
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        match field.name() {
            "busy" => self.busy = Some(value),
            "log" => self.log = Some(value),
            "checkpointed" => self.checkpointed = Some(value),
            "wal_bytes" => self.wal_bytes = u64::try_from(value).ok(),
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "wal_bytes" => self.wal_bytes = Some(value),
            "busy" | "log" | "checkpointed" => {
                self.record_i64(field, i64::try_from(value).unwrap_or(i64::MAX));
            }
            _ => {}
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "event" => self.event = Some(value.to_owned()),
            "pool" => self.pool = Some(value.to_owned()),
            "mode" => self.mode = Some(value.to_owned()),
            "reset" => self.reset = Some(value.to_owned()),
            _ => {}
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}

impl<S: Subscriber> Layer<S> for PoolAcquireLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let metadata = event.metadata();
        let mut fields = AcquireFields::default();
        if metadata.target() == PERF_TARGET {
            event.record(&mut fields);
            let elapsed = fields
                .elapsed_secs
                .filter(|secs| secs.is_finite() && *secs >= 0.0)
                .map(Duration::from_secs_f64);
            match (fields.event.as_deref(), elapsed) {
                (Some(POOL_ACQUIRE_TIMEOUT_EVENT), _) => {
                    ah_hub_metrics::record_pool_acquire_timeout(
                        ah_hub_metrics::context::UNKNOWN_POOL,
                    );
                }
                // Failed commits and checkpoints are timed too: a slow failure
                // is still time the writer was held.
                (Some(DB_COMMIT_EVENT), Some(elapsed)) => {
                    ah_hub_metrics::record_db_commit(pool_label(fields.pool.as_deref()), elapsed);
                }
                (Some(DB_CHECKPOINT_EVENT), Some(elapsed)) => {
                    let pool = pool_label(fields.pool.as_deref());
                    let mode = checkpoint_mode(fields.mode.as_deref());
                    ah_hub_metrics::record_db_checkpoint(pool, mode, elapsed);
                    if let (Some(busy), Some(log), Some(checkpointed)) =
                        (fields.busy, fields.log, fields.checkpointed)
                    {
                        ah_hub_metrics::record_db_checkpoint_result(
                            pool,
                            mode,
                            busy != 0,
                            log,
                            checkpointed,
                            fields.wal_bytes.unwrap_or(0),
                        );
                    }
                    if let Some(reset) = fields.reset.as_deref() {
                        ah_hub_metrics::record_wal_reset(pool, reset);
                    }
                    if let Some(backoff) = fields.backoff_secs.filter(|secs| secs.is_finite()) {
                        ah_hub_metrics::record_wal_reset_backoff(pool, backoff);
                    }
                }
                _ => {}
            }
            return;
        }
        if metadata.target() != SQLX_ACQUIRE_TARGET {
            return;
        }
        event.record(&mut fields);
        let Some(secs) = fields.acquired_after_secs.filter(|secs| secs.is_finite() && *secs >= 0.0)
        else {
            return;
        };
        let pool = pool_of_acquire(metadata.level(), fields.slow_threshold_secs);
        ah_hub_metrics::record_pool_acquire(pool, Duration::from_secs_f64(secs));
    }
}

/// [`PoolAcquireLayer`] with its filter: `sqlx`'s acquisition events at every
/// level and the [`PERF_TARGET`] lines at every level (acquire timeouts,
/// commits, checkpoints), nothing else. The stderr copy has its own filter
/// (INFO and above), so the TRACE commit lines never reach it.
pub fn pool_acquire_layer<S>() -> impl Layer<S> + Send + Sync + 'static
where
    S: Subscriber + for<'span> tracing_subscriber::registry::LookupSpan<'span>,
{
    PoolAcquireLayer.with_filter(
        tracing_subscriber::filter::Targets::new()
            .with_target(
                SQLX_ACQUIRE_TARGET,
                tracing::level_filters::LevelFilter::TRACE,
            )
            .with_target(PERF_TARGET, tracing::level_filters::LevelFilter::TRACE),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt as _;

    #[test]
    fn acquisitions_are_recorded_per_pool() {
        let subscriber = tracing_subscriber::registry().with(pool_acquire_layer());
        let count = |pool: &str| {
            ah_hub_metrics::hub()
                .db_pool_acquire_duration_seconds
                .get(&[pool, "unattributed"])
                .map_or(0, |histogram| histogram.count())
        };
        let (main, read) = (count("main"), count("read"));
        tracing::subscriber::with_default(subscriber, || {
            tracing::trace!(target: "sqlx::pool::acquire", aquired_after_secs = 0.002_f64, "acquired connection");
            tracing::debug!(target: "sqlx::pool::acquire", aquired_after_secs = 0.001_f64, "acquired connection");
            tracing::warn!(
                target: "sqlx::pool::acquire",
                aquired_after_secs = 3.0_f64,
                slow_acquire_threshold_secs = 2.0_f64,
                "acquired connection, but time to acquire exceeded slow threshold"
            );
            tracing::warn!(
                target: "sqlx::pool::acquire",
                aquired_after_secs = 1.5_f64,
                slow_acquire_threshold_secs = 1.0_f64,
                "acquired connection, but time to acquire exceeded slow threshold"
            );
            tracing::info!(target: "other", aquired_after_secs = 9.0_f64, "ignored");
        });
        assert_eq!(count("main"), main + 2);
        assert_eq!(count("read"), read + 2);
    }

    #[test]
    fn an_acquire_timeout_is_counted() {
        let subscriber = tracing_subscriber::registry().with(pool_acquire_layer());
        let timeouts = || {
            ah_hub_metrics::hub()
                .db_pool_acquire_timeouts_total
                .get(&["unknown", "unattributed"])
                .map_or(0, |counter| counter.get())
        };
        let before = timeouts();
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(target: PERF_TARGET, event = "pool_acquire_timeout", "timed out");
            tracing::warn!(target: PERF_TARGET, event = "other", "not a timeout");
        });
        assert_eq!(timeouts(), before + 1);
    }

    #[test]
    fn commits_and_checkpoints_are_recorded() {
        let subscriber = tracing_subscriber::registry().with(pool_acquire_layer());
        let hub = ah_hub_metrics::hub();
        let commits = || hub.db_commit_duration_seconds.get(&["main"]).map_or(0, |h| h.count());
        let checkpoints = || {
            hub.db_checkpoint_duration_seconds
                .get(&["main", "passive"])
                .map_or(0, |h| h.count())
        };
        let (c, k) = (commits(), checkpoints());
        tracing::subscriber::with_default(subscriber, || {
            tracing::trace!(target: PERF_TARGET, event = "db_commit", pool = "main", elapsed_secs = 0.004_f64, ok = true, bumps = 3_u64, sessions = 2_u64);
            tracing::trace!(target: PERF_TARGET, event = "db_commit", pool = "main", elapsed_secs = 0.2_f64, ok = false, bumps = 1_u64, sessions = 1_u64);
            tracing::trace!(target: PERF_TARGET, event = "db_checkpoint", pool = "main", mode = "passive", elapsed_secs = 0.05_f64, ok = true);
        });
        assert_eq!(commits(), c + 2);
        assert_eq!(checkpoints(), k + 1);
    }

    /// HF10: a checkpoint's row and the WAL's size become gauges, a blocked
    /// checkpoint a count, and a reset its outcome and time.
    #[test]
    fn checkpoint_rows_and_wal_resets_are_recorded() {
        let subscriber = tracing_subscriber::registry().with(pool_acquire_layer());
        let hub = ah_hub_metrics::hub();
        let busy = || hub.db_checkpoint_busy_total.get(&["read", "passive"]).map_or(0, |c| c.get());
        let resets =
            |outcome: &str| hub.db_wal_resets_total.get(&["read", outcome]).map_or(0, |c| c.get());
        let (b, ok, blocked) = (busy(), resets("ok"), resets("busy"));
        tracing::subscriber::with_default(subscriber, || {
            tracing::trace!(target: PERF_TARGET, event = "db_checkpoint", pool = "read", mode = "passive", elapsed_secs = 0.01_f64, ok = true, busy = 1_i64, log = 26_999_i64, checkpointed = 26_531_i64, wal_bytes = 111_000_000_u64);
            tracing::trace!(target: PERF_TARGET, event = "db_checkpoint", pool = "read", mode = "truncate", elapsed_secs = 0.02_f64, ok = true, busy = 1_i64, log = 10_i64, checkpointed = 10_i64, wal_bytes = 111_000_000_u64, reset = "busy");
            tracing::trace!(target: PERF_TARGET, event = "db_checkpoint", pool = "read", mode = "truncate", elapsed_secs = 0.02_f64, ok = true, busy = 0_i64, log = 0_i64, checkpointed = 0_i64, wal_bytes = 0_u64, reset = "ok");
        });
        assert_eq!(busy(), b + 1);
        assert_eq!(resets("busy"), blocked + 1);
        assert_eq!(resets("ok"), ok + 1);
        let frames =
            |kind: &str| hub.db_checkpoint_frames.get(&["read", "passive", kind]).unwrap().get();
        assert_eq!(
            (frames("log"), frames("checkpointed")),
            (26_999.0, 26_531.0)
        );
        assert_eq!(
            hub.db_wal_bytes.get(&["read"]).unwrap().get(),
            0.0,
            "the size after the reset"
        );
        assert!(hub.db_wal_last_reset_seconds.get(&["read"]).unwrap().get() > 1.0e9);
    }
}
