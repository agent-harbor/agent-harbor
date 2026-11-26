// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a recording append's time goes, step by step (Hub Hot-Path
//! Performance HHP-M5: the append target is p99 <= 10 ms, HPA-AREQ2).
//!
//! The append route ([`crate::handlers::recording::append_recording`]) times
//! each of its steps with [`timed`] (or [`record`] for a step it measures
//! itself) into process-wide totals, and [`means`] reads them back: the mean
//! time and the number of times each step ran since the process started (or
//! since [`reset`]). Two relaxed atomic adds per step, no lock and no
//! allocation, so it stays on in production; the harness and the tests read
//! it to attribute the append's latency to its steps. Each run is also
//! observed into the hub's `ah_hub_append_step_duration_seconds{step}`
//! histogram, whose series each step looks up once and keeps, so that too is
//! atomic adds only. A release run's per-step tails thus reach `/metrics`: the
//! means alone could not say which step makes an append's p99.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A step of a recording append, in the order the route runs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppendStep {
    /// The upload token or tenant authorization (`authorize_recording_upload`).
    Auth,
    /// The deleted-session check and the session's existence (I1).
    SessionLookup,
    /// The direct session's origin check (I2).
    OriginCheck,
    /// Parsing and validating the frames (I4).
    Parse,
    /// Reading the session's recording generation (I2).
    Generation,
    /// Reading (or creating) the recordings index row (I3).
    IndexRow,
    /// Writing the frames to `events.ahr`, the events lock included (I5, I7).
    Write,
    /// Publishing the written events to live subscribers (I9).
    Publish,
    /// Committing the high-water mark (group commit, I3).
    HwmCommit,
    /// Adding the written frames to the session index (I8).
    SessionIndex,
    /// Writing the batch's badge attribution events to the ledger.
    BadgeLedger,
}

impl AppendStep {
    /// Every step, in route order.
    pub const ALL: [Self; 11] = [
        Self::Auth,
        Self::SessionLookup,
        Self::OriginCheck,
        Self::Parse,
        Self::Generation,
        Self::IndexRow,
        Self::Write,
        Self::Publish,
        Self::HwmCommit,
        Self::SessionIndex,
        Self::BadgeLedger,
    ];

    /// The step's name in reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::SessionLookup => "session_lookup",
            Self::OriginCheck => "origin_check",
            Self::Parse => "parse",
            Self::Generation => "generation",
            Self::IndexRow => "index_row",
            Self::Write => "write",
            Self::Publish => "publish",
            Self::HwmCommit => "hwm_commit",
            Self::SessionIndex => "session_index",
            Self::BadgeLedger => "badge_ledger",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

const STEPS: usize = AppendStep::ALL.len();
static NANOS: [AtomicU64; STEPS] = [const { AtomicU64::new(0) }; STEPS];
static COUNTS: [AtomicU64; STEPS] = [const { AtomicU64::new(0) }; STEPS];
static MAX_NANOS: [AtomicU64; STEPS] = [const { AtomicU64::new(0) }; STEPS];
static READ_BYTES: [AtomicU64; STEPS] = [const { AtomicU64::new(0) }; STEPS];
/// Whether steps also record the bytes the process read meanwhile
/// ([`set_read_attribution`]).
static ATTRIBUTE_READS: AtomicBool = AtomicBool::new(false);

/// Also record, per step, the bytes the whole process read through
/// read(2)-family calls while it ran (`rchar` of `/proc/self/io`, Linux).
/// Off by default: it reads a `/proc` file around every step. Meant for a
/// process appending one batch at a time (a test), where a step's difference
/// is that step's reads plus whatever ran in the background meanwhile.
pub fn set_read_attribution(enabled: bool) {
    ATTRIBUTE_READS.store(enabled, Ordering::Relaxed);
}

fn process_read_bytes() -> Option<u64> {
    let io = std::fs::read_to_string("/proc/self/io").ok()?;
    io.lines().find_map(|line| line.strip_prefix("rchar: "))?.trim().parse().ok()
}

/// One run of a step being measured: [`Probe::start`] before it,
/// [`Probe::finish`] after.
#[derive(Debug)]
pub struct Probe {
    started: Instant,
    read_bytes: Option<u64>,
}

impl Probe {
    pub fn start() -> Self {
        let read_bytes = ATTRIBUTE_READS.load(Ordering::Relaxed).then(process_read_bytes).flatten();
        Self {
            started: Instant::now(),
            read_bytes,
        }
    }

    /// Add this run to `step`'s totals.
    pub fn finish(self, step: AppendStep) {
        record(step, self.started.elapsed());
        if let (Some(before), Some(after)) = (self.read_bytes, process_read_bytes()) {
            READ_BYTES[step.index()].fetch_add(after.saturating_sub(before), Ordering::Relaxed);
        }
    }
}

/// Add one run of `step` that took `elapsed`, to the totals and to the
/// hub's per-step histogram.
pub fn record(step: AppendStep, elapsed: Duration) {
    // Each step's hub series, looked up on its first run and kept: an
    // append's observation is the histogram's atomic adds, no lock and no
    // allocation.
    static SERIES: [std::sync::OnceLock<std::sync::Arc<ah_hub_metrics::registry::Histogram>>;
        AppendStep::ALL.len()] = [const { std::sync::OnceLock::new() }; AppendStep::ALL.len()];
    SERIES[step.index()]
        .get_or_init(|| ah_hub_metrics::append_step_histogram(step.as_str()))
        .observe_duration(elapsed);
    let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
    NANOS[step.index()].fetch_add(nanos, Ordering::Relaxed);
    COUNTS[step.index()].fetch_add(1, Ordering::Relaxed);
    MAX_NANOS[step.index()].fetch_max(nanos, Ordering::Relaxed);
}

/// Run `future` as one run of `step`, and return its output.
pub async fn timed<T>(step: AppendStep, future: impl Future<Output = T>) -> T {
    let probe = Probe::start();
    let output = future.await;
    probe.finish(step);
    output
}

/// One step's totals, as [`means`] reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepMean {
    pub step: AppendStep,
    /// How many times the step ran.
    pub runs: u64,
    /// Its mean duration (zero when it never ran).
    pub mean: Duration,
    /// Its longest run: tells a burst (one slow first sight) from a steady
    /// wait.
    pub max: Duration,
    /// The bytes the process read per run of it, on average, when read
    /// attribution is on ([`set_read_attribution`]); 0 otherwise.
    pub read_bytes: u64,
}

/// Every step's run count and mean duration, in route order.
pub fn means() -> Vec<StepMean> {
    AppendStep::ALL
        .iter()
        .map(|&step| {
            let runs = COUNTS[step.index()].load(Ordering::Relaxed);
            let nanos = NANOS[step.index()].load(Ordering::Relaxed);
            let mean = Duration::from_nanos(nanos.checked_div(runs).unwrap_or(0));
            let max = Duration::from_nanos(MAX_NANOS[step.index()].load(Ordering::Relaxed));
            let read_bytes =
                READ_BYTES[step.index()].load(Ordering::Relaxed).checked_div(runs).unwrap_or(0);
            StepMean {
                step,
                runs,
                mean,
                max,
                read_bytes,
            }
        })
        .collect()
}

/// Zero every step's totals.
pub fn reset() {
    for step in AppendStep::ALL {
        NANOS[step.index()].store(0, Ordering::Relaxed);
        COUNTS[step.index()].store(0, Ordering::Relaxed);
        MAX_NANOS[step.index()].store(0, Ordering::Relaxed);
        READ_BYTES[step.index()].store(0, Ordering::Relaxed);
    }
}

/// [`means`] as one line: `step=mean_ms(max max_ms)/runs ...`, with
/// ` read NB` (bytes read per run) after the max when read attribution is on.
pub fn report() -> String {
    means()
        .iter()
        .map(|m| {
            let reads = if ATTRIBUTE_READS.load(Ordering::Relaxed) {
                format!(" read {}B", m.read_bytes)
            } else {
                String::new()
            };
            format!(
                "{}={:.3}ms(max {:.3}){reads}/{}",
                m.step.as_str(),
                m.mean.as_secs_f64() * 1e3,
                m.max.as_secs_f64() * 1e3,
                m.runs
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_step_is_listed_once_in_route_order() {
        for (index, step) in AppendStep::ALL.iter().enumerate() {
            assert_eq!(step.index(), index, "{step:?}");
        }
    }

    #[tokio::test]
    async fn a_timed_step_adds_one_run_and_its_time() {
        // Process-wide totals: read the change, not the absolute values.
        let before = means()[AppendStep::BadgeLedger.index()];
        timed(
            AppendStep::BadgeLedger,
            tokio::time::sleep(Duration::from_millis(5)),
        )
        .await;
        let after = means()[AppendStep::BadgeLedger.index()];
        // Other tests of this binary may append concurrently.
        assert!(after.runs > before.runs);
        assert!(
            after.mean * u32::try_from(after.runs).unwrap()
                >= before.mean * u32::try_from(before.runs).unwrap() + Duration::from_millis(4)
        );
    }
}
