// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cgroup v2 management for resource limits and metrics.

#![cfg(target_os = "linux")]

pub mod error;
pub mod nested;

use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tracing::{debug, info};
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, error::Error>;

/// Configuration for PID limits
#[derive(Debug, Clone, PartialEq)]
pub struct PidLimits {
    /// Maximum number of processes/threads (pids.max)
    pub max: Option<u64>,
}

impl Default for PidLimits {
    fn default() -> Self {
        Self {
            // Default to reasonable limit to prevent fork bombs
            max: Some(1024),
        }
    }
}

/// Configuration for memory limits
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryLimits {
    /// Soft memory limit in bytes (memory.high) - triggers reclaim but doesn't kill
    pub high: Option<u64>,
    /// Hard memory limit in bytes (memory.max) - triggers OOM kill
    pub max: Option<u64>,
    /// Maximum swap usage in bytes (memory.swap.max).
    ///
    /// This defaults to zero so `memory.max` cannot be bypassed by swapping
    /// anonymous pages out of the cgroup's resident-memory charge.
    pub swap_max: Option<u64>,
}

impl Default for MemoryLimits {
    fn default() -> Self {
        Self {
            // Default to 1GB high limit, 2GB max limit
            high: Some(1024 * 1024 * 1024),    // 1GB
            max: Some(2 * 1024 * 1024 * 1024), // 2GB
            swap_max: Some(0),
        }
    }
}

/// Configuration for CPU limits
#[derive(Debug, Clone, PartialEq)]
pub struct CpuLimits {
    /// CPU quota as percentage (cpu.max) - e.g., "50000 100000" for 50% of one CPU
    pub max: Option<String>,
}

impl Default for CpuLimits {
    fn default() -> Self {
        Self {
            // Default to 80% of one CPU core
            max: Some("80000 100000".to_string()),
        }
    }
}

/// Complete cgroup configuration
#[derive(Debug, Clone, PartialEq)]
pub struct CgroupConfig {
    /// Base path for cgroup filesystem (usually /sys/fs/cgroup)
    pub cgroup_root: PathBuf,
    /// PID limits
    pub pids: PidLimits,
    /// Memory limits
    pub memory: MemoryLimits,
    /// CPU limits
    pub cpu: CpuLimits,
}

impl Default for CgroupConfig {
    fn default() -> Self {
        Self {
            cgroup_root: PathBuf::from("/sys/fs/cgroup"),
            pids: PidLimits::default(),
            memory: MemoryLimits::default(),
            cpu: CpuLimits::default(),
        }
    }
}

/// Resource usage metrics collected from cgroups
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CgroupMetrics {
    /// Current number of processes
    pub current_pids: Option<u64>,
    /// Current memory usage in bytes
    pub memory_current: Option<u64>,
    /// Memory usage events (e.g., OOM kills)
    pub memory_events: Option<std::collections::HashMap<String, u64>>,
    /// CPU usage in nanoseconds
    pub cpu_usage: Option<u64>,
    /// CPU user time in nanoseconds
    pub cpu_user: Option<u64>,
    /// CPU system time in nanoseconds
    pub cpu_system: Option<u64>,
}

/// Cgroup manager for resource control
pub struct CgroupManager {
    config: CgroupConfig,
    session_id: String,
    cgroup_path: Option<PathBuf>,
    attached_processes: HashMap<u32, AttachedProcess>,
    /// Delegate `sbx-<uuid>/job/` to the workload for nested sandboxes
    /// ([`Self::with_nested_delegation`]).
    nested_delegation: bool,
}

struct AttachedProcess {
    return_path: PathBuf,
    start_time: u64,
}

impl Default for CgroupManager {
    fn default() -> Self {
        Self::new(CgroupConfig::default())
    }
}

impl CgroupManager {
    /// Create a new cgroup manager with the given configuration
    pub fn new(config: CgroupConfig) -> Self {
        let session_id = format!("sbx-{}", Uuid::new_v4().simple());
        Self {
            config,
            session_id,
            cgroup_path: None,
            attached_processes: HashMap::new(),
            nested_delegation: false,
        }
    }

    /// Delegate a subtree below this sandbox's limits to its workload, so a
    /// sandbox can run inside it (`specs/Sandboxing/Local-Sandboxing-on-Linux.md`
    /// §31.2). [`Self::setup_limits`] then also creates `sbx-<uuid>/job/`
    /// (marked delegated, capped in descendants and depth) and
    /// `sbx-<uuid>/job/workload/`, and passes the nestable controllers down.
    /// `sbx-<uuid>/` then distributes controllers and so can hold no
    /// process: [`Self::add_process`] is refused, and the caller places its
    /// workload with [`Self::nested_placement`] instead.
    pub fn with_nested_delegation(mut self) -> Self {
        self.nested_delegation = true;
        self
    }

    /// Whether this manager delegates a nested subtree.
    pub fn delegates_nested_subtree(&self) -> bool {
        self.nested_delegation
    }

    /// Where the workload goes when this manager delegates a nested subtree,
    /// once [`Self::setup_limits`] succeeded; `None` otherwise.
    pub fn nested_placement(&self) -> Option<nested::NestedPlacement> {
        if !self.nested_delegation {
            return None;
        }
        let job = self.cgroup_path.as_ref()?.join(nested::JOB_CGROUP);
        Some(nested::NestedPlacement {
            workload: job.join(nested::WORKLOAD_CGROUP),
            job,
        })
    }

    /// Get the cgroup path for this session
    pub fn cgroup_path(&self) -> Option<&Path> {
        self.cgroup_path.as_deref()
    }

    /// Set up cgroup subtree and limits
    pub fn setup_limits(&mut self) -> Result<()> {
        self.validate_config()?;

        if let Some(cgroup_path) = &self.cgroup_path {
            self.verify_configured_limits(cgroup_path)?;
            return Ok(());
        }

        let cgroup_root = fs::canonicalize(&self.config.cgroup_root).map_err(|error| {
            error::Error::Setup(format!(
                "failed to resolve delegated cgroup root {}: {error}",
                self.config.cgroup_root.display()
            ))
        })?;
        self.verify_cgroup_v2_mount(&cgroup_root)?;
        if self.nested_delegation && !nested::host_cgroup2_has_nsdelegate() {
            // Without nsdelegate a cgroup namespace root is no delegation
            // boundary: the workload could write job/'s own files and move
            // processes across it (§31.6). Refuse rather than delegate.
            return Err(error::Error::Setup(
                "nested sandboxes need the cgroup v2 hierarchy mounted with nsdelegate, \
                 and this host's is not (see /proc/self/mountinfo); without it the \
                 delegated subtree would not be a boundary"
                    .to_string(),
            ));
        }
        self.enable_required_controllers(&cgroup_root)?;
        self.config.cgroup_root = cgroup_root.clone();

        // The caller delegates the root; AH always owns a distinct, direct
        // child. Limits and counters on the delegated root are never accepted
        // as evidence for a sandbox session.
        let cgroup_path = cgroup_root.join(&self.session_id);
        fs::create_dir(&cgroup_path).map_err(|error| {
            error::Error::Setup(format!(
                "failed to create AH cgroup {}: {error}",
                cgroup_path.display()
            ))
        })?;

        let setup_result = (|| {
            self.set_pid_limits(&cgroup_path)?;
            self.set_memory_limits(&cgroup_path)?;
            self.set_cpu_limits(&cgroup_path)?;
            self.verify_configured_limits(&cgroup_path)?;
            if self.nested_delegation {
                self.delegate_nested_subtree(&cgroup_root, &cgroup_path)?;
            }
            Ok(())
        })();
        if let Err(setup_error) = setup_result {
            // The partial tree holds no process yet: remove it bottom-up.
            let removed = remove_descendant_cgroups(&cgroup_path)
                .and_then(|()| fs::remove_dir(&cgroup_path).map_err(error::Error::Io));
            return match removed {
                Ok(()) => Err(setup_error),
                Err(cleanup_error) => Err(error::Error::Setup(format!(
                    "{setup_error}; failed to remove partial AH cgroup {}: {cleanup_error}",
                    cgroup_path.display()
                ))),
            };
        }

        self.cgroup_path = Some(cgroup_path.clone());
        info!(
            "Created and verified AH cgroup subtree at {:?}",
            cgroup_path
        );
        debug!("Applied resource limits to cgroup {:?}", cgroup_path);
        Ok(())
    }

    /// Add a process to the cgroup
    pub fn add_process(&mut self, pid: u32) -> Result<()> {
        if self.nested_delegation {
            return Err(error::Error::Setup(format!(
                "cannot attach PID {pid} to an AH cgroup that delegates a nested subtree: it \
                 distributes controllers and must hold no process; the workload is placed in \
                 {}/{} by the sandbox setup",
                nested::JOB_CGROUP,
                nested::WORKLOAD_CGROUP
            )));
        }
        let cgroup_path = self.cgroup_path.as_ref().ok_or_else(|| {
            error::Error::Setup("cannot attach a process before cgroup setup succeeds".to_string())
        })?;
        let original_cgroup = process_cgroup_path(pid)?;
        let start_time = process_start_time(pid)?;
        if original_cgroup == *cgroup_path {
            if !self.attached_processes.contains_key(&pid) {
                return Err(error::Error::Setup(format!(
                    "PID {pid} is already in the AH cgroup, but no safe return cgroup was recorded"
                )));
            }
            return Ok(());
        }
        if !original_cgroup.starts_with(&self.config.cgroup_root) {
            return Err(error::Error::Setup(format!(
                "PID {pid} is in {}, outside delegated root {}",
                original_cgroup.display(),
                self.config.cgroup_root.display()
            )));
        }
        if let Some(attached) = self.attached_processes.get(&pid) {
            if attached.return_path != original_cgroup || attached.start_time != start_time {
                return Err(error::Error::Setup(format!(
                    "refusing to reattach changed PID {pid} from {}; its recorded return cgroup is {}",
                    original_cgroup.display(),
                    attached.return_path.display()
                )));
            }
        }

        // Record the safe return path before the migration syscall. If the
        // write succeeds but verification fails, cleanup must still restore
        // the supervisor instead of treating it as an unowned workload.
        self.attached_processes.insert(
            pid,
            AttachedProcess {
                return_path: original_cgroup,
                start_time,
            },
        );
        fs::write(cgroup_path.join("cgroup.procs"), pid.to_string()).map_err(|error| {
            error::Error::Setup(format!(
                "failed to attach PID {pid} to {}: {error}",
                cgroup_path.display()
            ))
        })?;
        let attached_cgroup = process_cgroup_path(pid)?;
        if attached_cgroup != *cgroup_path {
            return Err(error::Error::Setup(format!(
                "PID {pid} attachment mismatch: expected {}, observed {}",
                cgroup_path.display(),
                attached_cgroup.display()
            )));
        }
        debug!("Added PID {} to cgroup {:?}", pid, cgroup_path);
        Ok(())
    }

    /// Collect resource usage metrics
    pub fn collect_metrics(&self) -> Result<CgroupMetrics> {
        let cgroup_path = self.cgroup_path.as_ref().ok_or_else(|| {
            error::Error::Metrics(
                "cannot collect enforcement metrics before cgroup setup succeeds".to_string(),
            )
        })?;
        let mut metrics = CgroupMetrics {
            current_pids: None,
            memory_current: None,
            memory_events: None,
            cpu_usage: None,
            cpu_user: None,
            cpu_system: None,
        };

        if self.config.pids.max.is_some() {
            metrics.current_pids = Some(read_single_u64(&cgroup_path.join("pids.current"))?);
        }
        if self.config.memory.high.is_some()
            || self.config.memory.max.is_some()
            || self.config.memory.swap_max.is_some()
        {
            metrics.memory_current = Some(read_single_u64(&cgroup_path.join("memory.current"))?);
            metrics.memory_events = Some(read_keyed_u64_file(&cgroup_path.join("memory.events"))?);
        }
        if self.config.cpu.max.is_some() {
            let cpu = read_keyed_u64_file(&cgroup_path.join("cpu.stat"))?;
            metrics.cpu_usage = Some(required_metric(&cpu, "usage_usec")? * 1000);
            metrics.cpu_user = Some(required_metric(&cpu, "user_usec")? * 1000);
            metrics.cpu_system = Some(required_metric(&cpu, "system_usec")? * 1000);
        }

        Ok(metrics)
    }

    /// Clean up the cgroup subtree
    pub fn cleanup(&mut self) -> Result<()> {
        let Some(cgroup_path) = self.cgroup_path.clone() else {
            return Ok(());
        };

        // Only restore processes AH explicitly attached. Enumerating the child
        // and moving every member would release surviving workload descendants
        // into the supervisor cgroup and defeat the resource boundary.
        for (&pid, attached) in &self.attached_processes {
            if !Path::new(&format!("/proc/{pid}")).exists() {
                continue;
            }
            if process_start_time(pid)? != attached.start_time {
                // PID reuse must never cause an unrelated workload process to
                // be released into the supervisor cgroup.
                continue;
            }
            let observed = process_cgroup_path(pid)?;
            if observed == attached.return_path {
                continue;
            }
            if !observed.starts_with(&cgroup_path) {
                return Err(error::Error::Setup(format!(
                    "refusing cleanup for PID {pid}: expected it below {} or at {}, observed {}",
                    cgroup_path.display(),
                    attached.return_path.display(),
                    observed.display()
                )));
            }
            fs::write(attached.return_path.join("cgroup.procs"), pid.to_string()).map_err(
                |error| {
                    error::Error::Setup(format!(
                        "failed to restore PID {pid} to {}: {error}",
                        attached.return_path.display()
                    ))
                },
            )?;
            let restored = process_cgroup_path(pid)?;
            if restored != attached.return_path {
                return Err(error::Error::Setup(format!(
                    "PID {pid} restore mismatch: expected {}, observed {}",
                    attached.return_path.display(),
                    restored.display()
                )));
            }
        }

        // cgroup.kill is recursive: once the supervisor has been restored it
        // deterministically terminates every workload member, including any
        // process that created a nested cgroup of its own.
        if cgroup_is_populated(&cgroup_path)? {
            fs::write(cgroup_path.join("cgroup.kill"), "1").map_err(|error| {
                error::Error::Setup(format!(
                    "failed to kill remaining workload subtree {}: {error}",
                    cgroup_path.display()
                ))
            })?;
            wait_until_unpopulated(&cgroup_path, Duration::from_secs(2))?;
        }
        remove_descendant_cgroups(&cgroup_path)?;
        fs::remove_dir(&cgroup_path).map_err(|error| {
            error::Error::Setup(format!(
                "failed to remove AH cgroup {}: {error}",
                cgroup_path.display()
            ))
        })?;
        self.cgroup_path = None;
        self.attached_processes.clear();
        info!("Cleaned up cgroup subtree {:?}", cgroup_path);
        Ok(())
    }

    fn validate_config(&self) -> Result<()> {
        if !self.config.cgroup_root.is_absolute() {
            return Err(error::Error::Setup(format!(
                "delegated cgroup root must be absolute: {}",
                self.config.cgroup_root.display()
            )));
        }
        if self.config.pids.max == Some(0) {
            return Err(error::Error::Limit(
                "pids.max must be greater than zero".to_string(),
            ));
        }
        if matches!((self.config.memory.high, self.config.memory.max), (Some(high), Some(max)) if high > max)
        {
            return Err(error::Error::Limit(
                "memory.high must not exceed memory.max".to_string(),
            ));
        }
        if let Some(cpu_max) = &self.config.cpu.max {
            canonical_cpu_max(cpu_max)?;
        }
        Ok(())
    }

    fn verify_cgroup_v2_mount(&self, cgroup_root: &Path) -> Result<()> {
        let path = CString::new(cgroup_root.as_os_str().as_bytes()).map_err(|_| {
            error::Error::Setup(format!(
                "delegated cgroup root contains a NUL byte: {}",
                cgroup_root.display()
            ))
        })?;
        // SAFETY: `path` is NUL-terminated and `stat` points to writable
        // storage initialized by `statfs(2)` on success.
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(path.as_ptr(), &mut stat) } == -1 {
            return Err(error::Error::Setup(format!(
                "failed to stat delegated cgroup root {}: {}",
                cgroup_root.display(),
                std::io::Error::last_os_error()
            )));
        }
        if stat.f_type as u64 != libc::CGROUP2_SUPER_MAGIC as u64 {
            return Err(error::Error::Setup(format!(
                "delegated root {} is not on a cgroup v2 filesystem",
                cgroup_root.display()
            )));
        }
        Ok(())
    }

    /// Build `job/` and `job/workload/` below the AH child `cgroup_path` and
    /// hand the nestable controllers down to `job/` (§31.2). `cgroup_root`'s
    /// children only see the controllers it distributes, so the nestable ones
    /// it offers are enabled there too.
    fn delegate_nested_subtree(&self, cgroup_root: &Path, cgroup_path: &Path) -> Result<()> {
        let offered = read_word_list(&cgroup_root.join("cgroup.controllers"))?;
        let nestable: Vec<&'static str> = nested::NESTABLE_CONTROLLERS
            .iter()
            .copied()
            .filter(|controller| offered.iter().any(|item| item == controller))
            .collect();
        enable_controllers(cgroup_root, &nestable)?;
        enable_controllers(cgroup_path, &nestable)?;

        let job = cgroup_path.join(nested::JOB_CGROUP);
        fs::create_dir(&job).map_err(|error| {
            error::Error::Setup(format!(
                "failed to create the delegated cgroup {}: {error}",
                job.display()
            ))
        })?;
        write_control_exact(
            &job.join("cgroup.max.descendants"),
            &nested::JOB_MAX_DESCENDANTS.to_string(),
        )?;
        write_control_exact(
            &job.join("cgroup.max.depth"),
            &nested::JOB_MAX_DEPTH.to_string(),
        )?;
        nested::mark_delegated(&job).map_err(|error| {
            error::Error::Setup(format!(
                "failed to mark {} delegated ({}): {error}; the kernel must support user \
                 extended attributes on cgroupfs (Linux 5.7 or later)",
                job.display(),
                nested::DELEGATE_XATTR
            ))
        })?;
        let workload = job.join(nested::WORKLOAD_CGROUP);
        fs::create_dir(&workload).map_err(|error| {
            error::Error::Setup(format!(
                "failed to create the workload cgroup {}: {error}",
                workload.display()
            ))
        })?;
        info!(
            "Delegated nested cgroup subtree {:?} (controllers {:?})",
            job, nestable
        );
        Ok(())
    }

    fn enable_required_controllers(&self, cgroup_root: &Path) -> Result<()> {
        let required = self.required_controllers();
        if required.is_empty() {
            return Ok(());
        }
        let available = read_word_list(&cgroup_root.join("cgroup.controllers"))?;
        let missing: Vec<_> = required
            .iter()
            .filter(|controller| !available.iter().any(|item| item == *controller))
            .copied()
            .collect();
        if !missing.is_empty() {
            return Err(error::Error::Setup(format!(
                "delegated cgroup root {} is missing controllers {missing:?}; available={available:?}",
                cgroup_root.display()
            )));
        }
        let request = required
            .iter()
            .map(|controller| format!("+{controller}"))
            .collect::<Vec<_>>()
            .join(" ");
        fs::write(cgroup_root.join("cgroup.subtree_control"), request).map_err(|error| {
            error::Error::Setup(format!(
                "failed to enable controllers below delegated root {}: {error}; the root must be writable and contain no processes",
                cgroup_root.display()
            ))
        })?;
        let enabled = read_word_list(&cgroup_root.join("cgroup.subtree_control"))?;
        if required.iter().any(|controller| !enabled.iter().any(|item| item == controller)) {
            return Err(error::Error::Setup(format!(
                "controller enablement mismatch below {}: required={required:?} enabled={enabled:?}",
                cgroup_root.display()
            )));
        }
        Ok(())
    }

    fn required_controllers(&self) -> Vec<&'static str> {
        let mut required = Vec::new();
        if self.config.pids.max.is_some() {
            required.push("pids");
        }
        if self.config.memory.high.is_some()
            || self.config.memory.max.is_some()
            || self.config.memory.swap_max.is_some()
        {
            required.push("memory");
        }
        if self.config.cpu.max.is_some() {
            required.push("cpu");
        }
        required
    }

    /// Set PID limits
    fn set_pid_limits(&self, cgroup_path: &Path) -> Result<()> {
        if let Some(max_pids) = self.config.pids.max {
            write_control_exact(&cgroup_path.join("pids.max"), &max_pids.to_string())?;
            debug!("Set pids.max to {}", max_pids);
        }
        Ok(())
    }

    /// Set memory limits
    fn set_memory_limits(&self, cgroup_path: &Path) -> Result<()> {
        if let Some(high) = self.config.memory.high {
            write_control_exact(
                &cgroup_path.join("memory.high"),
                &canonical_memory_bytes(high),
            )?;
            debug!("Set memory.high to {} bytes", high);
        }
        if let Some(max) = self.config.memory.max {
            write_control_exact(
                &cgroup_path.join("memory.max"),
                &canonical_memory_bytes(max),
            )?;
            debug!("Set memory.max to {} bytes", max);
        }
        if let Some(swap_max) = self.config.memory.swap_max {
            write_control_exact(
                &cgroup_path.join("memory.swap.max"),
                &canonical_memory_bytes(swap_max),
            )?;
            debug!("Set memory.swap.max to {} bytes", swap_max);
        }
        Ok(())
    }

    /// Set CPU limits
    fn set_cpu_limits(&self, cgroup_path: &Path) -> Result<()> {
        if let Some(ref max) = self.config.cpu.max {
            let canonical = canonical_cpu_max(max)?;
            write_control_exact(&cgroup_path.join("cpu.max"), &canonical)?;
            debug!("Set cpu.max to {}", canonical);
        }
        Ok(())
    }

    fn verify_configured_limits(&self, cgroup_path: &Path) -> Result<()> {
        if cgroup_path.parent() != Some(self.config.cgroup_root.as_path())
            || cgroup_path
                .file_name()
                .and_then(|name| name.to_str())
                .is_none_or(|name| !name.starts_with("sbx-"))
        {
            return Err(error::Error::Setup(format!(
                "AH cgroup {} is not a distinct direct child of delegated root {}",
                cgroup_path.display(),
                self.config.cgroup_root.display()
            )));
        }
        if let Some(max) = self.config.pids.max {
            verify_control(&cgroup_path.join("pids.max"), &max.to_string())?;
        }
        if let Some(high) = self.config.memory.high {
            verify_control(
                &cgroup_path.join("memory.high"),
                &canonical_memory_bytes(high),
            )?;
        }
        if let Some(max) = self.config.memory.max {
            verify_control(
                &cgroup_path.join("memory.max"),
                &canonical_memory_bytes(max),
            )?;
        }
        if let Some(swap_max) = self.config.memory.swap_max {
            verify_control(
                &cgroup_path.join("memory.swap.max"),
                &canonical_memory_bytes(swap_max),
            )?;
        }
        if let Some(cpu) = &self.config.cpu.max {
            verify_control(&cgroup_path.join("cpu.max"), &canonical_cpu_max(cpu)?)?;
        }
        Ok(())
    }
}

/// A memory limit as the kernel stores it: cgroup v2 rounds `memory.high`,
/// `memory.max` and `memory.swap.max` down to a whole number of pages
/// (`page_counter_memparse`), so a limit computed from host memory (80% of
/// `MemTotal`) reads back smaller than written unless it is rounded the same
/// way first.
fn canonical_memory_bytes(bytes: u64) -> String {
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page = if page > 0 { page as u64 } else { 4096 };
    (bytes - bytes % page).to_string()
}

fn canonical_cpu_max(raw: &str) -> Result<String> {
    let mut fields = raw.split_whitespace();
    let quota = fields
        .next()
        .ok_or_else(|| error::Error::Limit("cpu.max is missing its quota".to_string()))?;
    let period = fields
        .next()
        .ok_or_else(|| error::Error::Limit("cpu.max is missing its period".to_string()))?;
    if fields.next().is_some() {
        return Err(error::Error::Limit(
            "cpu.max must contain exactly a quota and period".to_string(),
        ));
    }
    if quota != "max" {
        let quota = quota.parse::<u64>().map_err(|error| {
            error::Error::Limit(format!("invalid cpu.max quota {quota:?}: {error}"))
        })?;
        if quota == 0 {
            return Err(error::Error::Limit(
                "cpu.max quota must be greater than zero".to_string(),
            ));
        }
    }
    let period_value = period.parse::<u64>().map_err(|error| {
        error::Error::Limit(format!("invalid cpu.max period {period:?}: {error}"))
    })?;
    if period_value == 0 {
        return Err(error::Error::Limit(
            "cpu.max period must be greater than zero".to_string(),
        ));
    }
    Ok(format!("{quota} {period}"))
}

/// Enable `controllers` in `path`'s `cgroup.subtree_control` and verify
/// they are on. Each must be offered in `path`'s `cgroup.controllers`.
fn enable_controllers(path: &Path, controllers: &[&str]) -> Result<()> {
    if controllers.is_empty() {
        return Ok(());
    }
    let request = controllers
        .iter()
        .map(|controller| format!("+{controller}"))
        .collect::<Vec<_>>()
        .join(" ");
    fs::write(path.join("cgroup.subtree_control"), &request).map_err(|error| {
        error::Error::Setup(format!(
            "failed to enable controllers {controllers:?} below {}: {error}; it must be \
             writable and contain no processes",
            path.display()
        ))
    })?;
    let enabled = read_word_list(&path.join("cgroup.subtree_control"))?;
    if let Some(missing) = controllers
        .iter()
        .find(|controller| !enabled.iter().any(|item| item == *controller))
    {
        return Err(error::Error::Setup(format!(
            "controller {missing} is not enabled below {} after enabling it; enabled={enabled:?}",
            path.display()
        )));
    }
    Ok(())
}

fn write_control_exact(path: &Path, expected: &str) -> Result<()> {
    fs::write(path, expected).map_err(|error| {
        error::Error::Limit(format!("failed to write {}: {error}", path.display()))
    })?;
    verify_control(path, expected)
}

fn verify_control(path: &Path, expected: &str) -> Result<()> {
    let observed = fs::read_to_string(path).map_err(|error| {
        error::Error::Limit(format!("failed to read back {}: {error}", path.display()))
    })?;
    if observed.trim() != expected {
        return Err(error::Error::Limit(format!(
            "limit mismatch at {}: expected {expected:?}, observed {:?}",
            path.display(),
            observed.trim()
        )));
    }
    Ok(())
}

fn read_word_list(path: &Path) -> Result<Vec<String>> {
    fs::read_to_string(path)
        .map(|contents| contents.split_whitespace().map(str::to_string).collect())
        .map_err(|error| error::Error::Setup(format!("failed to read {}: {error}", path.display())))
}

fn read_single_u64(path: &Path) -> Result<u64> {
    let raw = fs::read_to_string(path).map_err(|error| {
        error::Error::Metrics(format!("failed to read {}: {error}", path.display()))
    })?;
    raw.trim().parse::<u64>().map_err(|error| {
        error::Error::Metrics(format!(
            "invalid numeric metric in {}: {:?}: {error}",
            path.display(),
            raw.trim()
        ))
    })
}

fn read_keyed_u64_file(path: &Path) -> Result<HashMap<String, u64>> {
    let raw = fs::read_to_string(path).map_err(|error| {
        error::Error::Metrics(format!("failed to read {}: {error}", path.display()))
    })?;
    let mut metrics = HashMap::new();
    for line in raw.lines() {
        let mut fields = line.split_whitespace();
        let key = fields.next().ok_or_else(|| {
            error::Error::Metrics(format!("empty metric line in {}", path.display()))
        })?;
        let value = fields.next().ok_or_else(|| {
            error::Error::Metrics(format!("metric {key:?} has no value in {}", path.display()))
        })?;
        if fields.next().is_some() {
            return Err(error::Error::Metrics(format!(
                "metric {key:?} has extra fields in {}",
                path.display()
            )));
        }
        let value = value.parse::<u64>().map_err(|error| {
            error::Error::Metrics(format!(
                "metric {key:?} has invalid value {value:?} in {}: {error}",
                path.display()
            ))
        })?;
        metrics.insert(key.to_string(), value);
    }
    if metrics.is_empty() {
        return Err(error::Error::Metrics(format!(
            "metric file {} is empty",
            path.display()
        )));
    }
    Ok(metrics)
}

fn required_metric(metrics: &HashMap<String, u64>, key: &str) -> Result<u64> {
    metrics
        .get(key)
        .copied()
        .ok_or_else(|| error::Error::Metrics(format!("required cgroup metric {key:?} is absent")))
}

fn cgroup_is_populated(path: &Path) -> Result<bool> {
    let events = read_keyed_u64_file(&path.join("cgroup.events"))
        .map_err(|error| error::Error::Setup(error.to_string()))?;
    match events.get("populated") {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        value => Err(error::Error::Setup(format!(
            "invalid populated value {value:?} in {}",
            path.join("cgroup.events").display()
        ))),
    }
}

fn wait_until_unpopulated(path: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if !cgroup_is_populated(path)? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(error::Error::Setup(format!(
                "cgroup {} remained populated after cgroup.kill for {timeout:?}",
                path.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn remove_descendant_cgroups(path: &Path) -> Result<()> {
    let entries = fs::read_dir(path).map_err(|error| {
        error::Error::Setup(format!(
            "failed to enumerate cgroup descendants in {}: {error}",
            path.display()
        ))
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            error::Error::Setup(format!(
                "failed to enumerate cgroup descendants in {}: {error}",
                path.display()
            ))
        })?;
        let file_type = entry.file_type().map_err(|error| {
            error::Error::Setup(format!(
                "failed to inspect cgroup descendant {}: {error}",
                entry.path().display()
            ))
        })?;
        if !file_type.is_dir() {
            continue;
        }
        remove_descendant_cgroups(&entry.path())?;
        fs::remove_dir(entry.path()).map_err(|error| {
            error::Error::Setup(format!(
                "failed to remove empty descendant cgroup {}: {error}",
                entry.path().display()
            ))
        })?;
    }
    Ok(())
}

fn process_cgroup_path(pid: u32) -> Result<PathBuf> {
    let proc_path = format!("/proc/{pid}/cgroup");
    let raw = fs::read_to_string(&proc_path)
        .map_err(|error| error::Error::Setup(format!("failed to read {proc_path}: {error}")))?;
    let relative = raw
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or_else(|| error::Error::Setup(format!("{proc_path} has no cgroup v2 entry")))?;
    if !relative.starts_with('/') || relative.split('/').any(|part| part == "..") {
        return Err(error::Error::Setup(format!(
            "invalid cgroup v2 path {relative:?} in {proc_path}"
        )));
    }
    fs::canonicalize(Path::new("/sys/fs/cgroup").join(relative.trim_start_matches('/'))).map_err(
        |error| {
            error::Error::Setup(format!(
                "failed to resolve cgroup path {relative:?} for PID {pid}: {error}"
            ))
        },
    )
}

fn process_start_time(pid: u32) -> Result<u64> {
    let proc_path = format!("/proc/{pid}/stat");
    let raw = fs::read_to_string(&proc_path)
        .map_err(|error| error::Error::Setup(format!("failed to read {proc_path}: {error}")))?;
    // comm (field 2) is parenthesized and may contain spaces or parentheses;
    // fields after its final ')' start at field 3. starttime is field 22.
    let suffix = raw.rsplit_once(')').map(|(_, suffix)| suffix).ok_or_else(|| {
        error::Error::Setup(format!("malformed process stat record in {proc_path}"))
    })?;
    let value = suffix
        .split_whitespace()
        .nth(19)
        .ok_or_else(|| error::Error::Setup(format!("{proc_path} omitted process start time")))?;
    value.parse::<u64>().map_err(|error| {
        error::Error::Setup(format!(
            "invalid process start time {value:?} in {proc_path}: {error}"
        ))
    })
}

#[cfg(test)]
mod tests {

    #[test]
    fn memory_limits_are_rounded_down_to_whole_pages_as_the_kernel_stores_them() {
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
        // The host-relative default that failed on a 128 GiB host after a
        // reboot changed MemTotal: 80% of it is not page-aligned.
        assert_eq!(
            canonical_memory_bytes(107_864_119_705),
            (107_864_119_705 / page * page).to_string()
        );
        assert_eq!(canonical_memory_bytes(page * 3 + 1), (page * 3).to_string());
        assert_eq!(canonical_memory_bytes(page * 3), (page * 3).to_string());
    }

    use super::*;

    /// Verifies that CgroupConfig default values are correctly set for cgroup root path,
    /// PID limits (1024), memory limits (1GB high, 2GB max), and CPU limits (80% of one core).
    #[test]
    fn test_cgroup_config_defaults() {
        let config = CgroupConfig::default();

        assert_eq!(config.cgroup_root, PathBuf::from("/sys/fs/cgroup"));
        assert_eq!(config.pids.max, Some(1024));
        assert_eq!(config.memory.high, Some(1024 * 1024 * 1024)); // 1GB
        assert_eq!(config.memory.max, Some(2 * 1024 * 1024 * 1024)); // 2GB
        assert_eq!(config.memory.swap_max, Some(0));
        assert_eq!(config.cpu.max, Some("80000 100000".to_string()));
    }

    /// Verifies that CgroupManager cannot report empty metrics as enforcement
    /// evidence before setup has succeeded.
    #[test]
    fn test_cgroup_manager_creation() {
        let config = CgroupConfig::default();
        let manager = CgroupManager::new(config);

        // Test that manager can be created and configured
        assert!(manager.cgroup_path().is_none());

        assert!(manager.collect_metrics().is_err());
    }

    /// Verifies that PidLimits defaults to 1024 max processes and can be customized.
    #[test]
    fn test_pid_limits_config() {
        let limits = PidLimits::default();
        assert_eq!(limits.max, Some(1024));

        let custom_limits = PidLimits { max: Some(512) };
        assert_eq!(custom_limits.max, Some(512));
    }

    /// Verifies that MemoryLimits defaults to 1GB high and 2GB max limits and can be customized.
    #[test]
    fn test_memory_limits_config() {
        let limits = MemoryLimits::default();
        assert_eq!(limits.high, Some(1024 * 1024 * 1024)); // 1GB
        assert_eq!(limits.max, Some(2 * 1024 * 1024 * 1024)); // 2GB

        let custom_limits = MemoryLimits {
            high: Some(512 * 1024 * 1024), // 512MB
            max: Some(1024 * 1024 * 1024), // 1GB
            swap_max: Some(256 * 1024 * 1024),
        };
        assert_eq!(custom_limits.high, Some(512 * 1024 * 1024));
        assert_eq!(custom_limits.max, Some(1024 * 1024 * 1024));
        assert_eq!(custom_limits.swap_max, Some(256 * 1024 * 1024));
    }

    /// Verifies that CpuLimits defaults to 80% of one CPU core and can be customized.
    #[test]
    fn test_cpu_limits_config() {
        let limits = CpuLimits::default();
        assert_eq!(limits.max, Some("80000 100000".to_string()));

        let custom_limits = CpuLimits {
            max: Some("50000 100000".to_string()), // 50% of one CPU
        };
        assert_eq!(custom_limits.max, Some("50000 100000".to_string()));
    }
}
