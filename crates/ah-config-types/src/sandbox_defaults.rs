// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-relative sandbox resource defaults.
//!
//! The `[sandbox]` resource keys that a launch leaves unset are resolved here,
//! against the capacity of the host the sandbox runs on, and nowhere else
//! (`specs/Configuration.md` § "Host-relative resource defaults"). Every launch
//! path calls [`resolve_host_resources`]: the local CLI (`ah sandbox run`,
//! `ah agent start` and the direct launchers built on it), REST task creation
//! and the sandbox-profile reduction (`resolve_sandbox_spec`, step 5).
//!
//! The policy:
//!
//! - `limits.cpu-max`: no quota. A `cpu.max` quota is not work-conserving: it
//!   throttles a build even when every other core is idle, and a quota of
//!   "80% of one core" made every agent build run on less than one CPU. CPU
//!   fairness between sessions and the developer's own processes comes from
//!   cgroup v2's proportional `cpu.weight`, which every sandbox scope already
//!   has (<https://docs.kernel.org/admin-guide/cgroup-v2.html#weights>).
//! - `limits.memory-max`: 80% of the host's memory, where "host" is the
//!   smaller of physical memory and the `memory.max` of the cgroups the
//!   launcher runs in. Memory is not work-conserving, so it needs a cap.
//! - `limits.memory-high`: unset. Above `memory.high` the kernel throttles the
//!   cgroup's allocations; with swap disabled for sandboxes (`memory.swap.max
//!   = 0`) anonymous memory cannot be reclaimed, so a `memory.high` below the
//!   working set of a parallel build stalls it
//!   (<https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-interface-files>).
//! - `limits.pids-max`: 256 per available CPU, at least 1024. `pids.max`
//!   counts threads, and a parallel build runs one multi-threaded compiler or
//!   linker per CPU, so a fixed limit that fits a laptop fails a large host.
//! - `tmpfs-size`: half of the resolved `memory-max`, the kernel's own tmpfs
//!   default relative to RAM (<https://docs.kernel.org/filesystems/tmpfs.html>).
//!   tmpfs pages are charged to the sandbox's memory cgroup, so `/tmp` can never
//!   take more than the sandbox's memory budget; the size limit only turns a
//!   runaway `/tmp` into `ENOSPC` before it becomes an OOM kill.
//!
//! Explicit values always win; only unset keys are resolved.

use crate::sandbox::SandboxConfig;
use ah_domain_types::sandbox::ByteSize;

/// Percentage of host memory a sandbox may use by default.
pub const DEFAULT_MEMORY_MAX_PERCENT: u64 = 80;
/// `memory-max` when the host's memory cannot be determined: a bounded value
/// rather than none, so an unknown host never runs an unlimited sandbox.
pub const FALLBACK_MEMORY_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// `pids-max` per available CPU.
pub const PIDS_PER_CPU: u32 = 256;
/// The smallest default `pids-max` (and the default when the CPU count is
/// unknown).
pub const MIN_DEFAULT_PIDS_MAX: u32 = 1024;
/// The smallest default `tmpfs-size`. A default of `0` would disable `/tmp`
/// isolation, so a tiny `memory-max` still yields a (small) private `/tmp`.
pub const MIN_DEFAULT_TMPFS_BYTES: u64 = 1024 * 1024;

/// The capacity of the host a sandbox runs on.
///
/// `None` means "unknown"; the resolution then uses bounded fallbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SandboxHostCapacity {
    /// CPUs available to the launcher (affinity mask and cgroup CPU quota
    /// applied), as reported by [`std::thread::available_parallelism`].
    pub available_cpus: Option<u32>,
    /// Memory available to the launcher, in bytes: physical memory, lowered
    /// to the `memory.max` of the cgroups the launcher runs in.
    pub physical_memory_bytes: Option<u64>,
}

impl SandboxHostCapacity {
    /// A host whose capacity is unknown.
    pub const UNKNOWN: Self = Self {
        available_cpus: None,
        physical_memory_bytes: None,
    };

    /// Measure the host this process runs on.
    pub fn detect() -> Self {
        let available_cpus = std::thread::available_parallelism()
            .ok()
            .map(|n| u32::try_from(n.get()).unwrap_or(u32::MAX));
        let physical = detect_physical_memory_bytes();
        let cgroup = detect_cgroup_memory_limit();
        let physical_memory_bytes = match (physical, cgroup) {
            (Some(p), Some(c)) => Some(p.min(c)),
            (p, c) => p.or(c),
        };
        Self {
            available_cpus,
            physical_memory_bytes,
        }
    }
}

/// Resource settings as configured: `None` is "not set by anyone".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConfiguredResources {
    /// `limits.pids-max`.
    pub pids_max: Option<u32>,
    /// `limits.memory-max`, in bytes.
    pub memory_max: Option<u64>,
    /// `limits.memory-high`, in bytes.
    pub memory_high: Option<u64>,
    /// `tmpfs-size`, in bytes (`0` disables `/tmp` isolation).
    pub tmpfs_size: Option<u64>,
}

/// Resource settings with every host-relative default resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedResources {
    /// `pids.max`.
    pub pids_max: u32,
    /// `memory.max`, in bytes.
    pub memory_max: u64,
    /// `memory.high`, in bytes; only ever the configured value.
    pub memory_high: Option<u64>,
    /// The private `/tmp` size, in bytes.
    pub tmpfs_size: u64,
}

/// Resolve every unset resource setting against `capacity` (see the module
/// documentation for the policy). Configured values are returned unchanged.
pub fn resolve_host_resources(
    configured: ConfiguredResources,
    capacity: &SandboxHostCapacity,
) -> ResolvedResources {
    let pids_max = configured.pids_max.unwrap_or_else(|| default_pids_max(capacity));
    // A configured memory-high above the default memory-max raises the
    // default rather than producing a configuration that fails validation
    // (`memory-high <= memory-max`).
    let memory_max = configured.memory_max.unwrap_or_else(|| {
        default_memory_max_bytes(capacity).max(configured.memory_high.unwrap_or(0))
    });
    let tmpfs_size = configured
        .tmpfs_size
        .unwrap_or_else(|| (memory_max / 2).max(MIN_DEFAULT_TMPFS_BYTES));
    ResolvedResources {
        pids_max,
        memory_max,
        memory_high: configured.memory_high,
        tmpfs_size,
    }
}

/// Fill the unset resource keys of a `[sandbox]` configuration
/// (`limits.pids-max`, `limits.memory-max`, `tmpfs-size`) from
/// [`resolve_host_resources`]. Explicit values, including ones that do not
/// parse, are left as they are, so [`SandboxConfig::validate`] still reports
/// them. `limits.cpu-max` and `limits.memory-high` stay unset unless
/// configured.
pub fn resolve_sandbox_config_for_host(
    mut config: SandboxConfig,
    capacity: &SandboxHostCapacity,
) -> SandboxConfig {
    let mut limits = config.limits.take().unwrap_or_default();
    let parse = |value: &Option<String>| value.as_deref().and_then(|s| ByteSize::parse(s).ok());
    // An explicit value that does not parse is still explicit: it is not
    // replaced, and a default derived from it is not computed.
    let unparsable_memory_max = limits.memory_max.is_some() && parse(&limits.memory_max).is_none();
    let resolved = resolve_host_resources(
        ConfiguredResources {
            pids_max: limits.pids_max,
            memory_max: parse(&limits.memory_max).map(|b| b.bytes()),
            memory_high: parse(&limits.memory_high).map(|b| b.bytes()),
            tmpfs_size: parse(&config.tmpfs_size).map(|b| b.bytes()),
        },
        capacity,
    );
    limits.pids_max = Some(resolved.pids_max);
    limits.memory_max.get_or_insert_with(|| resolved.memory_max.to_string());
    if !unparsable_memory_max {
        config.tmpfs_size.get_or_insert_with(|| resolved.tmpfs_size.to_string());
    }
    config.limits = Some(limits);
    config
}

/// The default `pids-max` for `capacity`.
pub fn default_pids_max(capacity: &SandboxHostCapacity) -> u32 {
    capacity
        .available_cpus
        .map(|cpus| cpus.saturating_mul(PIDS_PER_CPU))
        .unwrap_or(0)
        .max(MIN_DEFAULT_PIDS_MAX)
}

/// The default `memory-max` for `capacity`, in bytes.
pub fn default_memory_max_bytes(capacity: &SandboxHostCapacity) -> u64 {
    match capacity.physical_memory_bytes.filter(|bytes| *bytes > 0) {
        Some(memory) => {
            let share = u128::from(memory) * u128::from(DEFAULT_MEMORY_MAX_PERCENT) / 100;
            u64::try_from(share).unwrap_or(u64::MAX).max(1)
        }
        None => FALLBACK_MEMORY_MAX_BYTES,
    }
}

fn detect_physical_memory_bytes() -> Option<u64> {
    detect_physical_memory_bytes_platform()
}

#[cfg(target_os = "linux")]
fn detect_physical_memory_bytes_platform() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mem_total = meminfo.lines().find(|line| line.starts_with("MemTotal:"))?;
    let kib = mem_total.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    kib.checked_mul(1024)
}

#[cfg(target_os = "macos")]
fn detect_physical_memory_bytes_platform() -> Option<u64> {
    // sysctl(3) `hw.memsize`: the physical memory size in bytes.
    let name = std::ffi::CString::new("hw.memsize").ok()?;
    let mut value: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    // SAFETY: `name` is a valid NUL-terminated string, `value` is a writable
    // u64 and `size` holds its size, as sysctlbyname requires.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut u64).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0 && value > 0).then_some(value)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn detect_physical_memory_bytes_platform() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
fn detect_cgroup_memory_limit() -> Option<u64> {
    let membership = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    cgroup_memory_limit(std::path::Path::new("/sys/fs/cgroup"), &membership)
}

#[cfg(not(target_os = "linux"))]
fn detect_cgroup_memory_limit() -> Option<u64> {
    None
}

/// The lowest `memory.max` on the path from the cgroup v2 root to the cgroup
/// named in `membership` (the contents of `/proc/self/cgroup`), or `None` when
/// none of them is limited. A process is bound by every ancestor's limit, not
/// only its own (<https://docs.kernel.org/admin-guide/cgroup-v2.html#memory>).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn cgroup_memory_limit(cgroup_root: &std::path::Path, membership: &str) -> Option<u64> {
    // cgroup v2 has a single hierarchy, listed as `0::<path>`.
    let path = membership.lines().find_map(|line| line.strip_prefix("0::"))?.trim();
    let mut dir = cgroup_root.to_path_buf();
    let mut lowest = None;
    for component in path.split('/').filter(|c| !c.is_empty()) {
        dir.push(component);
        let Ok(raw) = std::fs::read_to_string(dir.join("memory.max")) else {
            continue;
        };
        if let Ok(limit) = raw.trim().parse::<u64>() {
            lowest = Some(lowest.map_or(limit, |l: u64| l.min(limit)));
        }
    }
    lowest
}

#[cfg(test)]
mod tests;
