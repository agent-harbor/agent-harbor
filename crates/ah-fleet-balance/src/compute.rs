// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The compute supply `C` (Balance-Model.md, Compute supply `C`).
//!
//! ```text
//! spare_cpu      = max(0, cores × (1 − min_headroom) − busy_cores)
//! spare_sessions = min(floor(spare_cpu    / cpu_per_session),
//!                      floor(spare_memory / memory_per_session),
//!                      free_slots)                      (only when a cap is configured)
//! C_executor     = running_sessions + spare_sessions
//! ```

use ah_rest_api_contract::fleet_balance::HostRoomStatus;

use crate::ModelError;
use crate::config::FootprintConfig;
use crate::inputs::{ExecutorInput, HostMeasures, ObservedFootprint};

/// Where a [`Footprint`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FootprintSource {
    /// The executor's own median over at least the minimum of sessions.
    Executor,
    /// The fleet median: the executor observed too few sessions.
    Fleet,
    /// The priors (`1.0` core, `4 GiB`): the fleet observed too few as well.
    Prior,
}

/// What one session consumes of an executor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Footprint {
    /// Busy cores one session adds.
    pub cpu_per_session: f64,
    /// Memory one session adds, bytes.
    pub memory_per_session_bytes: f64,
    /// Which fallback supplied it.
    pub source: FootprintSource,
}

/// The Signal 1 thresholds the spare estimate keeps below, so the model never
/// plans an executor into `full`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostThresholds {
    /// `fleet.capacity.min-headroom`.
    pub min_headroom: f64,
    /// `fleet.capacity.full-memory`, the available-memory fraction of the
    /// `full` floor.
    pub full_memory: f64,
}

/// The footprint an executor's sessions are converted with: its own median
/// with at least `min_observed_sessions` observations, else the fleet median
/// with as many, else the priors.
///
/// "The fleet uses the priors" (Compute supply `C`) is read as the same rule
/// one level up: a fleet median over fewer than `min_observed_sessions`
/// sessions is no better a measure than an executor's, so it falls back too.
///
/// A median that is zero, negative or not finite is **not measured**: no
/// session can add no cores, and a NaN is no observation. It falls back to
/// the next tier like a median over too few sessions, so one broken reading
/// about one executor never aborts the snapshot (FBAL-M2: a missing input is
/// "reported under unknown rather than guessed"; here the next tier is the
/// spec's own fallback, not a guess).
pub fn resolve_footprint(
    own: Option<&ObservedFootprint>,
    fleet: Option<&ObservedFootprint>,
    config: &FootprintConfig,
) -> Footprint {
    let usable = |observed: Option<&ObservedFootprint>| {
        observed.copied().filter(|o| {
            o.sessions >= config.min_observed_sessions
                && measured(o.cpu_per_session)
                && measured(o.memory_per_session_bytes)
        })
    };
    let from = |o: ObservedFootprint, source| Footprint {
        cpu_per_session: o.cpu_per_session,
        memory_per_session_bytes: o.memory_per_session_bytes,
        source,
    };
    if let Some(o) = usable(own) {
        from(o, FootprintSource::Executor)
    } else if let Some(o) = usable(fleet) {
        from(o, FootprintSource::Fleet)
    } else {
        Footprint {
            cpu_per_session: config.prior_cpu_per_session,
            memory_per_session_bytes: config.prior_memory_per_session_bytes,
            source: FootprintSource::Prior,
        }
    }
}

/// Whether a measured per-session figure is an observation: positive and
/// finite.
fn measured(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

/// Signal 1 measures that cannot be right: a negative or non-finite number,
/// busy cores above the core count, or available memory above the total.
/// The error names the measure; [`effective_verdict`] reads it as `unknown`.
pub fn check_measures(measures: &HostMeasures) -> Result<(), ModelError> {
    for (name, value) in [
        ("cores", measures.cores),
        ("busy_cores", measures.busy_cores),
        ("memory_total_bytes", measures.memory_total_bytes),
        ("memory_available_bytes", measures.memory_available_bytes),
    ] {
        if !(value.is_finite() && value >= 0.0) {
            return Err(ModelError::input(
                format!("measures.{name}"),
                format!("{value} is not a non-negative number"),
            ));
        }
    }
    if measures.busy_cores > measures.cores {
        return Err(ModelError::input(
            "measures.busy_cores",
            format!("{} busy of {} cores", measures.busy_cores, measures.cores),
        ));
    }
    if measures.memory_available_bytes > measures.memory_total_bytes {
        return Err(ModelError::input(
            "measures.memory_available_bytes",
            format!(
                "{} available of {} total",
                measures.memory_available_bytes, measures.memory_total_bytes
            ),
        ));
    }
    Ok(())
}

/// An executor's spare sessions, by CPU, memory and free slots.
///
/// This is the one function `specs/Fleet-Balance/Fleet-Balance.md` Open
/// Question 4 lets an alternative replace (storage and RAM per project class
/// as the limits, CPU acting only through latency): it takes the executor's
/// measures and footprint and returns its spare sessions, and nothing else
/// in the model knows which limit bound.
///
/// `spare_memory` is available memory minus the verdict's `full` floor
/// (`full_memory` of total memory). The model validates the measures before
/// calling it ([`crate::BalanceModel::snapshot`]); a measure that is not
/// finite still yields no spare here rather than a wrapped count.
pub fn spare_sessions(
    measures: &HostMeasures,
    footprint: &Footprint,
    thresholds: &HostThresholds,
) -> u32 {
    let spare_cpu =
        (measures.cores * (1.0 - thresholds.min_headroom) - measures.busy_cores).max(0.0);
    let spare_memory = (measures.memory_available_bytes
        - measures.memory_total_bytes * thresholds.full_memory)
        .max(0.0);
    let by_cpu = whole_sessions(spare_cpu / footprint.cpu_per_session);
    let by_memory = whole_sessions(spare_memory / footprint.memory_per_session_bytes);
    let by_resources = by_cpu.min(by_memory);
    match measures.free_slots {
        Some(slots) => by_resources.min(slots),
        None => by_resources,
    }
}

/// One executor's contribution to the compute supply.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutorCompute {
    /// The sessions running on it, which count in full.
    pub running: u32,
    /// Its spare sessions; 0 when `full`.
    pub spare: u32,
    /// The footprint the spare was computed with (`None` when `full`, where
    /// no spare is estimated).
    pub footprint: Option<Footprint>,
}

impl ExecutorCompute {
    /// `C_executor = running_sessions + spare_sessions`.
    pub fn sessions(&self) -> u32 {
        self.running.saturating_add(self.spare)
    }
}

/// An executor's compute contribution by its host-room verdict: `room` and
/// `ok` contribute their running and spare sessions, `full` its running
/// sessions and no spare "whatever this estimate said", and `unknown` or
/// `offline` nothing (`None`; it is listed under `unknown`).
///
/// The measures of a `room`, `ok` or `full` executor are checked with
/// [`check_measures`]. Impossible ones (64.5 busy of 64 cores) mean the
/// verdict was judged on a broken heartbeat, so the executor is treated as
/// `unknown`: it contributes nothing and is counted under `unknown`, rather
/// than abort the snapshot or be planned from numbers that cannot be true
/// (FBAL-M2: a missing input is "reported under unknown rather than
/// guessed"). [`effective_verdict`] gives the verdict the snapshot reports.
/// Those of an `unknown` or `offline` executor are stale by definition and
/// are not read at all.
pub fn executor_compute(
    executor: &ExecutorInput,
    fleet_footprint: Option<&ObservedFootprint>,
    footprints: &FootprintConfig,
    thresholds: &HostThresholds,
) -> Option<ExecutorCompute> {
    let running = executor.running.values().fold(0u32, |sum, n| sum.saturating_add(*n));
    match effective_verdict(executor) {
        HostRoomStatus::Room | HostRoomStatus::Ok => {
            let footprint =
                resolve_footprint(executor.footprint.as_ref(), fleet_footprint, footprints);
            Some(ExecutorCompute {
                running,
                spare: spare_sessions(&executor.measures, &footprint, thresholds),
                footprint: Some(footprint),
            })
        }
        HostRoomStatus::Full => Some(ExecutorCompute {
            running,
            spare: 0,
            footprint: None,
        }),
        HostRoomStatus::Unknown | HostRoomStatus::Offline => None,
    }
}

/// The host-room verdict the model uses and reports: the executor's own,
/// except that a `room`, `ok` or `full` executor whose measures
/// [`check_measures`] refuses is `unknown`.
pub fn effective_verdict(executor: &ExecutorInput) -> HostRoomStatus {
    match executor.verdict {
        HostRoomStatus::Room | HostRoomStatus::Ok | HostRoomStatus::Full
            if check_measures(&executor.measures).is_err() =>
        {
            HostRoomStatus::Unknown
        }
        verdict => verdict,
    }
}

/// `floor` of a non-negative session count, 0 for anything not finite and
/// non-negative, saturating at `u32::MAX`.
fn whole_sessions(sessions: f64) -> u32 {
    if sessions.is_finite() && sessions > 0.0 {
        // Truncation is the floor here: the value is positive and finite,
        // and the cast saturates above u32::MAX.
        sessions.floor() as u32
    } else {
        0
    }
}
