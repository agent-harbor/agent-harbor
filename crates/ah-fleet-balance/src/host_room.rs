// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Signal 1, **host room**: the verdict whether an executor can take more work
//! (`specs/Fleet-Capacity.md` → Signal 1: Host Room; FM-AREQ3, FM-AREQ6;
//! milestone FM8 of `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`).
//!
//! The executor reports cumulative counters in its heartbeats and does not
//! judge them (`specs/Executor-Enrollment.md` §6.7). This module is the
//! judgement: from the counter samples the server kept over
//! `fleet.capacity.window` it derives the measures (`cpu_headroom`,
//! `busy_cores`, `cpu_pressure`, `io_pressure`, memory, disk) and the verdict
//! `full | room | ok | unknown`, with the load-average fallback and the
//! verdict's `cpu_source`.
//!
//! Like the rest of this crate it is pure: no I/O, and the clock (`now`) and
//! the liveness window are parameters. The server keeps the samples and calls
//! [`host_room`]; placement, the balance model and the delivery of the
//! `capacity:*` notifications read the [`HostRoom`] it returns.
//!
//! # How the counters become measures
//!
//! Each [`CounterSample`] holds cumulative totals at one instant. A measure is
//! the sum of the counters' increments over consecutive pairs of samples
//! inside the window, divided by the wall time those pairs span. A pair in
//! which a counter went **down** (the executor restarted and its counters
//! started again from zero) contributes nothing to that counter, so a restart
//! loses one heartbeat interval of coverage rather than producing a negative
//! or enormous share. The wall time a counter's valid pairs span is its
//! *coverage*; the CPU counters must cover at least half the window, or the
//! verdict falls back to the load average (spec: "Fallback").
//!
//! The disk measure is the **least** free space among the reported data roots:
//! the host is as full as its fullest Agent Harbor filesystem, because work
//! placed on it writes to all of them. Memory and disk come from the latest
//! sample that reports them. A host that reports no memory or no disk figure
//! cannot be `full` for that reason, and cannot be `room` either: room is a
//! positive statement the server has no evidence for.

use chrono::{DateTime, Duration, Utc};

use crate::config::HostRoomConfig;

/// The cumulative CPU counters of one heartbeat (per-mode CPU time across all
/// cores, reduced to what the verdict reads).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuCounters {
    /// CPU time spent busy (every mode but idle and iowait), summed over all
    /// cores, in milliseconds since the counters started.
    pub busy_cpu_millis: u64,
    /// Wall time during which **all** cores were saturated (each at least 95%
    /// busy over a one-second sample), in milliseconds since the counters
    /// started.
    pub saturated_millis: u64,
}

/// Linux PSI `some` totals (`/proc/pressure/{cpu,io}` or the cgroup's
/// `cpu.pressure` / `io.pressure`), in microseconds since boot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PressureCounters {
    /// `cpu some total`.
    pub cpu_some_micros: u64,
    /// `io some total`.
    pub io_some_micros: u64,
}

/// Free space on one filesystem holding Agent Harbor's working data.
#[derive(Debug, Clone, PartialEq)]
pub struct DataRootSpace {
    /// The data root (a workspace, branch-clone, build-cache or snapshot
    /// directory), as the executor names it.
    pub path: String,
    /// Free bytes on the filesystem that holds it.
    pub free_bytes: u64,
}

/// One heartbeat's resource reading, as the server keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct CounterSample {
    /// When the server received the heartbeat.
    pub at: DateTime<Utc>,
    /// The host's logical core count.
    pub cores: Option<u32>,
    /// The CPU counters; `None` for an executor that does not send them.
    pub cpu: Option<CpuCounters>,
    /// PSI totals of the cgroup the sessions run in (Linux).
    pub cgroup_pressure: Option<PressureCounters>,
    /// Host-wide PSI totals (Linux).
    pub host_pressure: Option<PressureCounters>,
    /// The 1-minute load average.
    pub load_1m: Option<f64>,
    /// Total memory, bytes.
    pub memory_total_bytes: Option<u64>,
    /// Available memory, bytes.
    pub memory_available_bytes: Option<u64>,
    /// Free space per data root; empty when not reported.
    pub data_roots: Vec<DataRootSpace>,
}

/// Signal 1's verdict (Fleet-Capacity.md, Signal 1). `offline` is not a
/// verdict: presence reports it, and the balance feed splits it out of
/// `unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostRoomVerdict {
    /// Room for more work.
    Room,
    /// Neither full nor room.
    Ok,
    /// No more work should go here while another candidate qualifies.
    Full,
    /// Not enough evidence for a verdict.
    Unknown,
}

/// Which measure the CPU part of the verdict came from (`cpu_source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CpuSource {
    /// The CPU counters covered at least half the window.
    Headroom,
    /// The load-average fallback.
    Load,
}

/// A reason a verdict is `full`. A verdict may have several.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FullCause {
    /// `cpu_headroom` under `fleet.capacity.min-headroom`.
    CpuHeadroom,
    /// `cpu_pressure` over `fleet.capacity.max-cpu-pressure`.
    CpuPressure,
    /// `io_pressure` over `fleet.capacity.max-io-pressure`.
    IoPressure,
    /// Available memory under `fleet.capacity.full-memory`.
    Memory,
    /// Free space under `fleet.capacity.full-disk`. Also raised as disk
    /// pressure (spec: "A `full` verdict caused by disk is also raised as
    /// disk pressure").
    Disk,
    /// The load fallback: the minimum 1-minute load over the last hour
    /// exceeded the core count.
    Load,
}

/// The measures of Signal 1 over the window; `None` where the executor did
/// not report what the measure needs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostRoomMeasures {
    /// Logical cores, from the latest sample that reports them.
    pub cores: Option<u32>,
    /// Share of the covered window during which the cores were not all
    /// saturated.
    pub cpu_headroom: Option<f64>,
    /// Mean busy cores over the covered window.
    pub busy_cores: Option<f64>,
    /// How much of the window the CPU counters cover.
    pub cpu_coverage: Duration,
    /// Share of the covered window with runnable tasks waiting for a CPU.
    pub cpu_pressure: Option<f64>,
    /// Share of the covered window with tasks waiting for I/O.
    pub io_pressure: Option<f64>,
    /// Minimum 1-minute load average over the last hour.
    pub min_load_last_hour: Option<f64>,
    /// Available memory as a share of total, from the latest sample.
    pub memory_available_fraction: Option<f64>,
    /// Total memory, bytes, from the latest sample.
    pub memory_total_bytes: Option<u64>,
    /// Available memory, bytes, from the latest sample.
    pub memory_available_bytes: Option<u64>,
    /// The least free space among the data roots of the latest sample that
    /// reports any.
    pub disk_free_bytes: Option<u64>,
    /// The data roots of that sample, fullest (least free) first: the ones a
    /// disk-pressure message names.
    pub data_roots: Vec<DataRootSpace>,
}

/// The verdict with its source, causes and measures.
#[derive(Debug, Clone, PartialEq)]
pub struct HostRoom {
    /// The verdict.
    pub verdict: HostRoomVerdict,
    /// Where the CPU judgement came from; `None` when the verdict is
    /// `unknown` for lack of any CPU evidence.
    pub cpu_source: Option<CpuSource>,
    /// Why the verdict is `full`; empty otherwise.
    pub full_causes: Vec<FullCause>,
    /// The measures the verdict was judged on.
    pub measures: HostRoomMeasures,
}

impl HostRoom {
    /// Whether the verdict is `full` because of disk: the condition the
    /// server also raises as disk pressure.
    pub fn disk_pressure(&self) -> bool {
        self.full_causes.contains(&FullCause::Disk)
    }
}

/// One hour, the span of the load fallback's minimum.
const LOAD_FALLBACK_SPAN_MINUTES: i64 = 60;

/// Signal 1's verdict for one executor at `now`.
///
/// `samples` are the executor's readings in any order; those older than
/// `config.window` or later than `now` are ignored. `liveness` is the
/// presence liveness window: with no sample within it the verdict is
/// `unknown`.
pub fn host_room(
    samples: &[CounterSample],
    config: &HostRoomConfig,
    now: DateTime<Utc>,
    liveness: Duration,
) -> HostRoom {
    let window_start = now - config.window;
    let mut in_window: Vec<&CounterSample> =
        samples.iter().filter(|s| s.at >= window_start && s.at <= now).collect();
    in_window.sort_by_key(|s| s.at);

    let measures = measures_of(&in_window, now);
    let unknown = |measures: HostRoomMeasures| HostRoom {
        verdict: HostRoomVerdict::Unknown,
        cpu_source: None,
        full_causes: Vec::new(),
        measures,
    };

    // No heartbeat within the liveness window.
    match in_window.last() {
        Some(latest) if latest.at >= now - liveness => {}
        _ => return unknown(measures),
    }

    let mut causes = Vec::new();
    // Memory and disk apply whatever the CPU source.
    if measures
        .memory_available_fraction
        .is_some_and(|fraction| fraction < config.full_memory)
    {
        causes.push(FullCause::Memory);
    }
    if measures.disk_free_bytes.is_some_and(|free| free < config.full_disk_bytes) {
        causes.push(FullCause::Disk);
    }

    let headroom_covers = measures.cpu_coverage * 2 >= config.window;
    let cpu_source = if headroom_covers {
        if measures.cpu_headroom.is_some_and(|headroom| headroom < config.min_headroom) {
            causes.push(FullCause::CpuHeadroom);
        }
        if measures.cpu_pressure.is_some_and(|pressure| pressure > config.max_cpu_pressure) {
            causes.push(FullCause::CpuPressure);
        }
        if measures.io_pressure.is_some_and(|pressure| pressure > config.max_io_pressure) {
            causes.push(FullCause::IoPressure);
        }
        CpuSource::Headroom
    } else {
        match (measures.min_load_last_hour, measures.cores) {
            (Some(load), Some(cores)) => {
                if load > f64::from(cores) {
                    causes.push(FullCause::Load);
                }
                CpuSource::Load
            }
            // Neither the counters nor the fallback have an answer.
            _ => return unknown(measures),
        }
    };

    let verdict = if !causes.is_empty() {
        HostRoomVerdict::Full
    } else if cpu_source == CpuSource::Headroom
        && measures.memory_available_fraction.is_some_and(|f| f > config.room_memory)
        && measures.disk_free_bytes.is_some_and(|free| free > config.room_disk_bytes)
    {
        HostRoomVerdict::Room
    } else {
        // The load fallback is "no better than ok".
        HostRoomVerdict::Ok
    };
    causes.sort();
    HostRoom {
        verdict,
        cpu_source: Some(cpu_source),
        full_causes: causes,
        measures,
    }
}

/// The sum of a counter's increments over consecutive samples that both
/// report it, and the wall time those pairs span. A pair whose counter went
/// down (a restart) is skipped.
fn increments<T>(
    samples: &[&CounterSample],
    counter: impl Fn(&CounterSample) -> Option<T>,
    value: impl Fn(&T) -> u64,
) -> (u64, Duration) {
    let mut total = 0u64;
    let mut covered = Duration::zero();
    for pair in samples.windows(2) {
        let (Some(before), Some(after)) = (counter(pair[0]), counter(pair[1])) else {
            continue;
        };
        let (before, after) = (value(&before), value(&after));
        if after < before {
            continue;
        }
        let span = pair[1].at - pair[0].at;
        if span <= Duration::zero() {
            continue;
        }
        total = total.saturating_add(after - before);
        covered += span;
    }
    (total, covered)
}

/// `part` (in `unit_per_milli` units per wall millisecond) as a share of
/// `covered`, clamped to `[0, 1]`; `None` when nothing is covered.
fn share(part: u64, covered: Duration, unit_per_milli: f64) -> Option<f64> {
    let millis = covered.num_milliseconds();
    (millis > 0).then(|| (part as f64 / unit_per_milli / millis as f64).clamp(0.0, 1.0))
}

fn measures_of(samples: &[&CounterSample], now: DateTime<Utc>) -> HostRoomMeasures {
    let cores = samples.iter().rev().find_map(|s| s.cores);

    let (saturated, cpu_coverage) = increments(samples, |s| s.cpu, |c| c.saturated_millis);
    let (busy, _) = increments(samples, |s| s.cpu, |c| c.busy_cpu_millis);
    let cpu_headroom = share(saturated, cpu_coverage, 1.0).map(|saturated| 1.0 - saturated);
    let busy_cores = {
        let millis = cpu_coverage.num_milliseconds();
        (millis > 0).then(|| {
            let mean = busy as f64 / millis as f64;
            cores.map_or(mean, |c| mean.min(f64::from(c)))
        })
    };

    // PSI in the sessions' cgroup when the executor reports it, else
    // host-wide (spec: "measured in the cgroup the sessions run in, else
    // host-wide"). Microseconds: 1000 per wall millisecond.
    let pressure_of = |scope: fn(&CounterSample) -> Option<PressureCounters>| {
        let (cpu, covered) = increments(samples, scope, |p| p.cpu_some_micros);
        let (io, _) = increments(samples, scope, |p| p.io_some_micros);
        (share(cpu, covered, 1000.0), share(io, covered, 1000.0))
    };
    let cgroup = pressure_of(|s| s.cgroup_pressure);
    let (cpu_pressure, io_pressure) = if cgroup.0.is_some() {
        cgroup
    } else {
        pressure_of(|s| s.host_pressure)
    };

    let hour_ago = now - Duration::minutes(LOAD_FALLBACK_SPAN_MINUTES);
    let min_load_last_hour = samples
        .iter()
        .filter(|s| s.at >= hour_ago)
        .filter_map(|s| s.load_1m.filter(|l| l.is_finite() && *l >= 0.0))
        .reduce(f64::min);

    let memory = samples
        .iter()
        .rev()
        .find_map(|s| s.memory_total_bytes.zip(s.memory_available_bytes));
    let memory_available_fraction = memory
        .filter(|(total, _)| *total > 0)
        .map(|(total, available)| (available as f64 / total as f64).clamp(0.0, 1.0));

    let mut data_roots = samples
        .iter()
        .rev()
        .find(|s| !s.data_roots.is_empty())
        .map(|s| s.data_roots.clone())
        .unwrap_or_default();
    data_roots.sort_by_key(|r| r.free_bytes);
    let disk_free_bytes = data_roots.first().map(|r| r.free_bytes);

    HostRoomMeasures {
        cores,
        cpu_headroom,
        busy_cores,
        cpu_coverage,
        cpu_pressure,
        io_pressure,
        min_load_last_hour,
        memory_available_fraction,
        memory_total_bytes: memory.map(|(t, _)| t),
        memory_available_bytes: memory.map(|(_, a)| a),
        disk_free_bytes,
        data_roots,
    }
}
