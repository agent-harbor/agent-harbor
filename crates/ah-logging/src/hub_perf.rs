// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's performance observability in the subscriber (HHP-M1):
//!
//! - the operational timing lines (target [`PERF_TARGET`]: slow requests,
//!   slow jobs, blocked workers, "Server listening") are copied to stderr
//!   when the process logs to a file and asked for it
//!   ([`copy_perf_lines_to_stderr`]), so a service's journal carries them;
//!   with [`STDERR_TARGETS_ENV`] set, the INFO and above lines of the targets
//!   it names are copied too, so the journal carries the whole service log;
//! - every pooled-connection acquisition `sqlx` reports (target
//!   `sqlx::pool::acquire`) is recorded with [`ah_hub_metrics::record_pool_acquire`],
//!   attributed to the unit of work being polled.
//!
//! `sqlx` 0.8 names no pool in its acquisition event, so `ah-local-db`
//! configures each timed pool to report at its own level ([`pool_of_acquire`]):
//! the main pool at TRACE, the SQLite read pool at DEBUG. Acquisitions slower
//! than the pool's slow threshold are reported at WARN instead, with the
//! threshold, and each pool has its own threshold, which names it
//! ([`pool_of_slow_threshold`]; `ah_local_db::db_status::Pool::slow_acquire_threshold`).

use std::sync::RwLock;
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

/// The environment variable naming more targets whose INFO and above lines a
/// process that copies its [`PERF_TARGET`] lines to stderr copies as well: a
/// comma-separated list of target prefixes, such as `ah_` for every Agent
/// Harbor crate. Unset or empty, only the [`PERF_TARGET`] lines are copied.
/// A service sets it so its journal carries its whole log, not only the
/// timing lines (OBS-M16: a hub's start-up, migration and open errors were
/// in its log file alone).
pub const STDERR_TARGETS_ENV: &str = "AH_LOG_STDERR";

/// The target prefixes read from [`STDERR_TARGETS_ENV`].
static STDERR_TARGET_PREFIXES: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// Whether [`STDERR_TARGET_PREFIXES`] is non-empty, so the usual case takes
/// no lock.
static HAS_STDERR_TARGET_PREFIXES: AtomicBool = AtomicBool::new(false);

/// Copy the [`PERF_TARGET`] lines at INFO and above to stderr as well, when
/// the process logs to a file. A server sets it; a TUI never does. Nothing is
/// written while stderr is reserved ([`crate::reserve_stderr`]).
///
/// When enabled, the target prefixes in [`STDERR_TARGETS_ENV`] are read too,
/// and their INFO and above lines copied as well.
pub fn copy_perf_lines_to_stderr(enabled: bool) {
    let prefixes = if enabled {
        stderr_target_prefixes(std::env::var(STDERR_TARGETS_ENV).ok().as_deref())
    } else {
        Vec::new()
    };
    HAS_STDERR_TARGET_PREFIXES.store(!prefixes.is_empty(), Ordering::Relaxed);
    if let Ok(mut current) = STDERR_TARGET_PREFIXES.write() {
        *current = prefixes;
    }
    PERF_TO_STDERR.store(enabled, Ordering::Relaxed);
}

/// The target prefixes of a [`STDERR_TARGETS_ENV`] value: comma-separated,
/// trimmed, empty entries dropped.
fn stderr_target_prefixes(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|prefix| !prefix.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether a line of `target` at `level` is copied to stderr, given whether
/// copying is on and the extra target prefixes.
fn copied_to_stderr(enabled: bool, target: &str, level: Level, prefixes: &[String]) -> bool {
    enabled
        && level <= Level::INFO
        && (target == PERF_TARGET || prefixes.iter().any(|prefix| target.starts_with(prefix)))
}

pub(crate) fn perf_to_stderr_enabled(metadata: &tracing::Metadata<'_>) -> bool {
    let enabled = PERF_TO_STDERR.load(Ordering::Relaxed);
    if !enabled || *metadata.level() > Level::INFO {
        return false;
    }
    if metadata.target() == PERF_TARGET {
        return true;
    }
    if !HAS_STDERR_TARGET_PREFIXES.load(Ordering::Relaxed) {
        return false;
    }
    STDERR_TARGET_PREFIXES.read().is_ok_and(|prefixes| {
        copied_to_stderr(enabled, metadata.target(), *metadata.level(), &prefixes)
    })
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
        Some(threshold) => pool_of_slow_threshold(threshold),
        None if *level == Level::TRACE => "main",
        None if *level == Level::DEBUG => "read",
        None => "other",
    }
}

/// The pool a slow acquisition's threshold names, in whole milliseconds: the
/// read pool's 1 s ([`READ_POOL_SLOW_ACQUIRE_SECS`]), the main pool's 2 s
/// (`sqlx`'s default, so any other threshold is the main pool's too), and
/// 2 s plus 1 to 5 ms for `side`, `notification`, `notification_poll`,
/// `history` and `backup`, as `ah_local_db::db_status::Pool::slow_acquire_threshold`
/// sets them.
pub fn pool_of_slow_threshold(threshold_secs: f64) -> &'static str {
    let millis = (threshold_secs * 1000.0).round();
    if millis == (READ_POOL_SLOW_ACQUIRE_SECS * 1000.0).round() {
        return "read";
    }
    match millis as i64 {
        2001 => "side",
        2002 => "notification",
        2003 => "notification_poll",
        2004 => "history",
        2005 => "backup",
        _ => "main",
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
            _ => {}
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "event" => self.event = Some(value.to_owned()),
            "pool" => self.pool = Some(value.to_owned()),
            "mode" => self.mode = Some(value.to_owned()),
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
                    ah_hub_metrics::record_db_checkpoint(
                        pool_label(fields.pool.as_deref()),
                        checkpoint_mode(fields.mode.as_deref()),
                        elapsed,
                    );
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
    fn stderr_copies_only_perf_lines_when_no_targets_are_named() {
        let none = stderr_target_prefixes(None);
        assert!(none.is_empty());
        assert!(stderr_target_prefixes(Some("")).is_empty());
        assert!(stderr_target_prefixes(Some(" , ,")).is_empty());
        assert!(copied_to_stderr(true, PERF_TARGET, Level::INFO, &none));
        assert!(copied_to_stderr(true, PERF_TARGET, Level::WARN, &none));
        assert!(!copied_to_stderr(true, PERF_TARGET, Level::DEBUG, &none));
        assert!(!copied_to_stderr(
            true,
            "ah_rest_server::session_index",
            Level::INFO,
            &none
        ));
        assert!(!copied_to_stderr(true, "ah_local_db", Level::ERROR, &none));
        // Copying off: nothing, named targets or not.
        let ah = stderr_target_prefixes(Some("ah_"));
        assert!(!copied_to_stderr(false, PERF_TARGET, Level::INFO, &none));
        assert!(!copied_to_stderr(false, "ah_local_db", Level::ERROR, &ah));
    }

    #[test]
    fn stderr_copies_info_and_above_of_the_named_target_prefixes() {
        let ah = stderr_target_prefixes(Some("ah_"));
        assert_eq!(ah, vec!["ah_".to_string()]);
        assert!(copied_to_stderr(
            true,
            "ah_rest_server::session_index",
            Level::INFO,
            &ah
        ));
        assert!(copied_to_stderr(
            true,
            "ah_local_db::migrations",
            Level::WARN,
            &ah
        ));
        assert!(copied_to_stderr(true, "ah_cli", Level::ERROR, &ah));
        assert!(copied_to_stderr(true, PERF_TARGET, Level::INFO, &ah));
        // DEBUG and TRACE of a named target stay in the file.
        assert!(!copied_to_stderr(true, "ah_rest_server", Level::DEBUG, &ah));
        assert!(!copied_to_stderr(true, "ah_rest_server", Level::TRACE, &ah));
        // Targets outside the prefixes stay in the file at every level.
        assert!(!copied_to_stderr(true, "sqlx::query", Level::INFO, &ah));
        assert!(!copied_to_stderr(true, "hyper::proto", Level::ERROR, &ah));
        assert!(!copied_to_stderr(true, "tower_http", Level::WARN, &ah));

        let several = stderr_target_prefixes(Some(" ah_rest_server , llm_api_proxy,"));
        assert_eq!(
            several,
            vec!["ah_rest_server".to_string(), "llm_api_proxy".to_string()]
        );
        assert!(copied_to_stderr(
            true,
            "llm_api_proxy::remote",
            Level::INFO,
            &several
        ));
        assert!(!copied_to_stderr(
            true,
            "ah_local_db",
            Level::INFO,
            &several
        ));
    }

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
}
