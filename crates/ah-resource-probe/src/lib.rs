// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor's resource probe (`specs/Executor-Enrollment.md` §6.7
//! `ResourceUsage`; `specs/Fleet-Capacity.md` → Signal 1: Host Room;
//! milestone FM8).
//!
//! The executor **reports counters and does not judge them**. This crate
//! produces the [`ResourceUsage`] block of every heartbeat and the
//! [`ResourceCapacity`] block of `Hello`:
//!
//! * cumulative busy and idle CPU time across all cores, and the wall time
//!   during which **all** cores were saturated (each at least
//!   [`SATURATED_PERCENT`] busy over a one-second sample). The counters are
//!   integrated from per-core usage sampled about once a second
//!   ([`CpuAccumulator`]), which every OS reports; they start at zero when the
//!   probe starts, and the server skips the interval in which they reset;
//! * Linux PSI `cpu some` and `io some` totals, for the cgroup the executor
//!   (and so the sessions it starts) runs in and for the host
//!   ([`parse_psi_some_total`], [`cgroup_v2_path`]);
//! * the load averages, total and available memory;
//! * free space on the filesystems holding Agent Harbor's working data
//!   (the data roots the caller passes), fullest first.
//!
//! [`SystemProbe`] reads the running host. It takes the roots of `/proc` and
//! of the cgroup v2 hierarchy as parameters, so a test can point it at a tree
//! of fixture files on the real filesystem. Callers that need fixture values
//! for the whole block (the "heartbeat to verdict" test) implement
//! [`ResourceSource`] instead.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_domain_types::executor_resources::{
    CpuTimes, DataRootUsage, LoadAverages, MAX_DATA_ROOTS, MemoryUsage, PressureTotals,
    ResourceCapacity, ResourceUsage,
};
use sysinfo::System;

/// The per-core usage, in percent, at or above which a core counts as
/// saturated in a one-second sample (Fleet-Capacity.md: "all cores at least
/// 95% busy over a one-second sample").
pub const SATURATED_PERCENT: f32 = 95.0;

/// How often a caller should call [`SystemProbe::sample_cpu`]: the
/// saturation test is defined over one-second samples.
pub const CPU_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// A source of the resource blocks: the running host ([`SystemProbe`]), or
/// fixture values in a test.
pub trait ResourceSource: Send {
    /// The static capacity announced in `Hello`.
    fn capacity(&mut self) -> ResourceCapacity;
    /// The counters for the next heartbeat.
    fn usage(&mut self) -> ResourceUsage;
}

/// Integrates per-core usage samples into cumulative CPU counters.
///
/// Fractional milliseconds are kept, so many short samples do not round
/// away; the reported counters are whole milliseconds and never decrease.
#[derive(Debug, Clone, Default)]
pub struct CpuAccumulator {
    busy_millis: f64,
    idle_millis: f64,
    saturated_millis: f64,
}

impl CpuAccumulator {
    /// Adds one sample: each core's usage in percent over the last `elapsed`
    /// of wall time. An empty sample (no cores known) adds nothing. Values
    /// outside `[0, 100]` (a platform rounding past 100) are clamped.
    pub fn observe(&mut self, per_core_percent: &[f32], elapsed: Duration) {
        if per_core_percent.is_empty() {
            return;
        }
        let wall_millis = elapsed.as_secs_f64() * 1000.0;
        let mut saturated = true;
        for usage in per_core_percent {
            let usage = if usage.is_finite() {
                usage.clamp(0.0, 100.0)
            } else {
                0.0
            };
            saturated &= usage >= SATURATED_PERCENT;
            let busy = f64::from(usage) / 100.0;
            self.busy_millis += busy * wall_millis;
            self.idle_millis += (1.0 - busy) * wall_millis;
        }
        if saturated {
            self.saturated_millis += wall_millis;
        }
    }

    /// The counters so far.
    pub fn times(&self) -> CpuTimes {
        CpuTimes {
            busy_millis: self.busy_millis as u64,
            idle_millis: self.idle_millis as u64,
            saturated_millis: self.saturated_millis as u64,
        }
    }
}

/// The `total=` of the `some` line of a PSI file
/// (<https://docs.kernel.org/accounting/psi.html>), in microseconds:
///
/// ```text
/// some avg10=0.00 avg60=0.00 avg300=0.00 total=12345
/// full avg10=0.00 avg60=0.00 avg300=0.00 total=6789
/// ```
pub fn parse_psi_some_total(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix("some "))
        .and_then(|rest| rest.split_whitespace().find_map(|field| field.strip_prefix("total=")))
        .and_then(|total| total.parse().ok())
}

/// The cgroup v2 path of a process from its `/proc/<pid>/cgroup` text: the
/// path of the unified hierarchy's `0::<path>` line
/// (<https://docs.kernel.org/admin-guide/cgroup-v2.html#processes>).
/// `None` on a cgroup v1-only host.
pub fn cgroup_v2_path(proc_cgroup: &str) -> Option<String> {
    proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(|path| path.trim().to_string())
}

/// PSI totals from a directory holding `cpu.pressure` and `io.pressure`
/// (a cgroup v2 directory), or `cpu` and `io` (`/proc/pressure`). `None`
/// unless both files read and parse.
fn read_pressure(dir: &Path, cpu_file: &str, io_file: &str) -> Option<PressureTotals> {
    let read = |name: &str| {
        std::fs::read_to_string(dir.join(name))
            .ok()
            .and_then(|text| parse_psi_some_total(&text))
    };
    Some(PressureTotals {
        cpu_some_micros: read(cpu_file)?,
        io_some_micros: read(io_file)?,
    })
}

/// Free space on each data root's filesystem, fullest first, at most
/// [`MAX_DATA_ROOTS`]. A root that does not exist or cannot be measured is
/// left out rather than reported as empty.
pub fn data_root_usage(roots: &[PathBuf]) -> Vec<DataRootUsage> {
    let usage: Vec<DataRootUsage> = roots
        .iter()
        .filter_map(|root| {
            let free_bytes = fs2::available_space(root).ok()?;
            Some(DataRootUsage {
                path: root.display().to_string(),
                free_bytes,
                total_bytes: fs2::total_space(root).ok(),
            })
        })
        .collect();
    fullest_first(usage)
}

/// Orders data-root readings fullest (least free) first and keeps at most
/// [`MAX_DATA_ROOTS`], so a heartbeat bounded by that limit still carries
/// the roots nearest to `full`.
pub fn fullest_first(mut usage: Vec<DataRootUsage>) -> Vec<DataRootUsage> {
    usage.sort_by_key(|r| r.free_bytes);
    usage.truncate(MAX_DATA_ROOTS);
    usage
}

/// Where [`SystemProbe`] reads the Linux pseudo-filesystems from.
#[derive(Debug, Clone)]
pub struct LinuxRoots {
    /// The `/proc` mount.
    pub proc: PathBuf,
    /// The cgroup v2 mount.
    pub cgroup: PathBuf,
}

impl Default for LinuxRoots {
    fn default() -> Self {
        Self {
            proc: PathBuf::from("/proc"),
            cgroup: PathBuf::from("/sys/fs/cgroup"),
        }
    }
}

/// The probe of the running host.
pub struct SystemProbe {
    system: System,
    cpu: CpuAccumulator,
    last_sample: Option<Instant>,
    data_roots: Vec<PathBuf>,
    linux: LinuxRoots,
}

impl SystemProbe {
    /// A probe of this host reporting the given data roots, reading Linux
    /// pressure from the standard mounts.
    pub fn new(data_roots: Vec<PathBuf>) -> Self {
        Self::with_linux_roots(data_roots, LinuxRoots::default())
    }

    /// A probe reading Linux pressure under `linux` (a test's fixture tree).
    pub fn with_linux_roots(data_roots: Vec<PathBuf>, linux: LinuxRoots) -> Self {
        let mut system = System::new();
        // The first refresh only sets sysinfo's baseline; usage is measured
        // from the next one.
        system.refresh_cpu_usage();
        Self {
            system,
            cpu: CpuAccumulator::default(),
            last_sample: Some(Instant::now()),
            data_roots,
            linux,
        }
    }

    /// Takes one CPU sample: the per-core usage since the previous call.
    /// Call it every [`CPU_SAMPLE_INTERVAL`]; a longer gap is still counted,
    /// as one coarser sample.
    pub fn sample_cpu(&mut self) {
        self.system.refresh_cpu_usage();
        let now = Instant::now();
        let elapsed = self
            .last_sample
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        self.last_sample = Some(now);
        let per_core: Vec<f32> = self.system.cpus().iter().map(|c| c.cpu_usage()).collect();
        self.cpu.observe(&per_core, elapsed);
    }

    /// PSI of the cgroup this process runs in (Linux, cgroup v2).
    fn cgroup_pressure(&self) -> Option<PressureTotals> {
        let text = std::fs::read_to_string(self.linux.proc.join("self/cgroup")).ok()?;
        let path = cgroup_v2_path(&text)?;
        let dir = self.linux.cgroup.join(path.trim_start_matches('/'));
        read_pressure(&dir, "cpu.pressure", "io.pressure")
    }

    /// Host-wide PSI (Linux).
    fn host_pressure(&self) -> Option<PressureTotals> {
        read_pressure(&self.linux.proc.join("pressure"), "cpu", "io")
    }

    fn logical_cores(&self) -> Option<u32> {
        let cores = self.system.cpus().len();
        (cores > 0).then(|| u32::try_from(cores).unwrap_or(u32::MAX))
    }
}

impl ResourceSource for SystemProbe {
    fn capacity(&mut self) -> ResourceCapacity {
        self.system.refresh_memory();
        ResourceCapacity {
            logical_cores: self.logical_cores(),
            memory_bytes: Some(self.system.total_memory()).filter(|b| *b > 0),
        }
    }

    fn usage(&mut self) -> ResourceUsage {
        self.system.refresh_memory();
        let total = self.system.total_memory();
        // Windows reports no load average (sysinfo returns zeros there).
        let load_average = (!cfg!(windows)).then(|| {
            let load = System::load_average();
            LoadAverages {
                one: load.one,
                five: load.five,
                fifteen: load.fifteen,
            }
        });
        ResourceUsage {
            logical_cores: self.logical_cores(),
            cpu: Some(self.cpu.times()),
            cgroup_pressure: self.cgroup_pressure(),
            host_pressure: self.host_pressure(),
            load_average,
            memory: (total > 0).then(|| MemoryUsage {
                total_bytes: total,
                available_bytes: self.system.available_memory(),
            }),
            data_roots: data_root_usage(&self.data_roots),
        }
    }
}
