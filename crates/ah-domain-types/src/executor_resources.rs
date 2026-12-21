// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The resource blocks of the executor's control messages
//! (`specs/Executor-Enrollment.md` §6.7 "Scheduling hook"): the static
//! [`ResourceCapacity`] an executor announces in its `Hello`, and the
//! [`ResourceUsage`] counters every `Heartbeat` carries.
//!
//! The executor **reports counters and does not judge them**: every CPU and
//! pressure figure here is cumulative since some origin the executor chose
//! (boot, or its own start), and the server derives shares from the
//! increments between heartbeats over `fleet.capacity.window`
//! (`specs/Fleet-Capacity.md` → Signal 1: Host Room). An executor that
//! restarts sends counters that went down; the server skips that interval.
//!
//! Every block and field is optional, so an executor that cannot measure
//! something (no PSI off Linux, no load average on Windows) sends `None`, and
//! a JSON peer that predates these blocks still parses (`#[serde(default)]`).
//! No field is skipped when absent: the control messages are also encoded
//! with postcard, which is not self-describing, so every field is always
//! written.
//!
//! The types live here, beside [`crate::executor_features`], so the
//! executor's resource probe and the server's verdict can share them without
//! depending on the QUIC transport; `ah_connectivity::resource_usage`
//! re-exports them for the control messages.

use serde::{Deserialize, Serialize};

/// The most data roots one heartbeat reports. An executor with more reports
/// the fullest ones; the server ignores any beyond this.
pub const MAX_DATA_ROOTS: usize = 32;

/// Static capacity announced in `Hello` (§6.7 `ResourceCapacity`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ResourceCapacity {
    /// Logical CPU cores.
    #[serde(default)]
    pub logical_cores: Option<u32>,
    /// Total memory, bytes.
    #[serde(default)]
    pub memory_bytes: Option<u64>,
}

/// Dynamic usage carried by every `Heartbeat` (§6.7 `ResourceUsage`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ResourceUsage {
    /// Logical CPU cores now (a VM may be resized while it runs).
    #[serde(default)]
    pub logical_cores: Option<u32>,
    /// Cumulative per-mode CPU time across all cores, and the time all cores
    /// were saturated.
    #[serde(default)]
    pub cpu: Option<CpuTimes>,
    /// Linux PSI totals of the cgroup the sessions run in.
    #[serde(default)]
    pub cgroup_pressure: Option<PressureTotals>,
    /// Host-wide Linux PSI totals.
    #[serde(default)]
    pub host_pressure: Option<PressureTotals>,
    /// Load averages, where the OS has them.
    #[serde(default)]
    pub load_average: Option<LoadAverages>,
    /// Memory now.
    #[serde(default)]
    pub memory: Option<MemoryUsage>,
    /// Free space on the filesystems holding Agent Harbor's working data,
    /// fullest first, at most [`MAX_DATA_ROOTS`].
    #[serde(default)]
    pub data_roots: Vec<DataRootUsage>,
}

/// Cumulative CPU time across all cores, in milliseconds, reduced to the two
/// modes every OS reports (Linux, macOS and Windows all split CPU time into
/// per-mode counters; the executor sums them): busy (user, nice, system, irq)
/// and idle (idle, iowait). Steal time is in neither.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct CpuTimes {
    /// Busy CPU time, summed over cores.
    pub busy_millis: u64,
    /// Idle CPU time, summed over cores.
    pub idle_millis: u64,
    /// Wall time during which all cores were saturated (each at least 95%
    /// busy over a one-second sample).
    pub saturated_millis: u64,
}

/// Linux PSI `some` totals (`/proc/pressure/*` or a cgroup's `*.pressure`),
/// microseconds.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct PressureTotals {
    /// `cpu some total`.
    pub cpu_some_micros: u64,
    /// `io some total`.
    pub io_some_micros: u64,
}

/// The 1-, 5- and 15-minute load averages.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Default)]
pub struct LoadAverages {
    /// 1-minute load average.
    pub one: f64,
    /// 5-minute load average.
    pub five: f64,
    /// 15-minute load average.
    pub fifteen: f64,
}

/// Memory now, bytes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct MemoryUsage {
    /// Total memory.
    pub total_bytes: u64,
    /// Available memory (what new work can use without swapping).
    pub available_bytes: u64,
}

/// One data root's filesystem.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DataRootUsage {
    /// The data root, as the executor names it.
    pub path: String,
    /// Free bytes on its filesystem.
    pub free_bytes: u64,
    /// Total bytes of its filesystem.
    #[serde(default)]
    pub total_bytes: Option<u64>,
}
