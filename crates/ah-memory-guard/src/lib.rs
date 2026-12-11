// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A long-lived process watches its own memory and stops itself before it can
//! take the host down ([`specs/Process-Memory-Bounds.md`], PMB-AREQ2 and
//! PMB-AREQ3).
//!
//! The agent wrappers and the daemon start a [`MemoryGuard`] when they start.
//! Its thread measures the process's footprint — anonymous, shared and
//! swapped memory — every [`DEFAULT_INTERVAL`] and escalates against a cap:
//!
//! 1. when the footprint crosses the soft limit ([`SOFT_LIMIT_PERCENT`] of
//!    the cap) it sheds (runs the registered shedders and returns freed heap
//!    to the system), warns in its log and tells the process's warning
//!    listeners ([`add_warning_listener`]); while the footprint stays above
//!    the soft limit it returns freed heap to the system at every check;
//! 2. at the cap it sheds, measures again, and if the footprint is still at or
//!    above the cap it logs an error and asks the process to stop the way an
//!    operator would ([`request_stop_with_sigterm`]), so that the process's
//!    own shutdown path seals what it must. A process that cannot stop
//!    cleanly yet (no `SIGTERM` handler installed) is asked again at the next
//!    check;
//! 3. if the process has not stopped [`DEFAULT_STOP_GRACE`] after it was
//!    asked to — or has been over the cap that long without being able to be
//!    asked — the guard exits it at once with [`FORCED_EXIT_STATUS`]: the
//!    host matters more than a shutdown that does not finish.
//!
//! The decisions are a pure state machine ([`Escalation`]); the probe
//! ([`ProcSelfStatus`]), the shedding and the stop are injected, so each part
//! is tested on its own.
//!
//! [`specs/Process-Memory-Bounds.md`]: ../../../specs/Process-Memory-Bounds.md

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{debug, error, info, warn};

/// The environment variable that sets the cap of every guarded process: `off`,
/// a byte count with an optional `KiB`/`MiB`/`GiB` suffix, or a percentage
/// of the host's memory (`25%`). Unset: [`default_cap`].
/// [`component_cap_env`] names a per-component variable that overrides it.
pub const CAP_ENV: &str = "AH_MEMORY_CAP";

/// The environment variable that overrides [`DEFAULT_INTERVAL`], in
/// milliseconds. Meant for tests, which cannot wait ten seconds per check.
pub const INTERVAL_ENV: &str = "AH_MEMORY_CAP_INTERVAL_MS";

/// How often the guard measures the process.
///
/// One check reads `/proc/self/status` (a few microseconds), so at this rate
/// the guard's cost is negligible even for an idle process. The bound it puts
/// on an overshoot is this interval times the process's growth rate: the
/// fastest growth observed in the field (~33 MB/s) overshoots by ~330 MB.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(10);

/// How long the guard waits for the process to stop after asking it to (or,
/// for a process that cannot be asked yet, after it went over the cap)
/// before it exits the process itself.
pub const DEFAULT_STOP_GRACE: Duration = Duration::from_secs(60);

/// The soft limit, as a percentage of the cap.
pub const SOFT_LIMIT_PERCENT: u64 = 80;

/// The share of the host's memory the default cap allows one process.
pub const DEFAULT_CAP_PERCENT_OF_HOST: u64 = 25;

/// The default cap's absolute ceiling: on a large host one process still
/// never takes more than this.
pub const DEFAULT_CAP_CEILING: u64 = 8 * GIB;

/// The default cap's ceiling for `component` when no cap variable is set:
/// [`DEFAULT_CAP_CEILING`] for every component, the daemon included.
pub fn default_cap_ceiling(component: &str) -> u64 {
    match component {
        "daemon" => DAEMON_DEFAULT_CAP_CEILING,
        _ => DEFAULT_CAP_CEILING,
    }
}

/// The daemon's default cap ceiling ([`default_cap_ceiling`]).
pub const DAEMON_DEFAULT_CAP_CEILING: u64 = DEFAULT_CAP_CEILING;

/// The default cap's floor for `component`: the default is never below it,
/// whatever share of the host that is.
///
/// The daemon's is 4 GiB. A daemon that has read one long recording whole
/// holds about 2.6 GB from its first minutes and stays there
/// (nixos-ci-bare-001, 2026-11-25: a 913 MB recording, 165 wrappers); the
/// 2 GiB default of AH-MEM-CAP MEM2 would have stopped it at start-up, and
/// the next `ah` command would have started it again, in a loop. A leak is
/// stopped by the growth limit ([`GrowthLimit::for_component`]) long before
/// the cap.
pub fn default_cap_floor(component: &str) -> u64 {
    match component {
        "daemon" => DAEMON_DEFAULT_CAP_FLOOR,
        _ => 0,
    }
}

/// The daemon's default cap floor ([`default_cap_floor`]).
pub const DAEMON_DEFAULT_CAP_FLOOR: u64 = 4 * GIB;

/// The cap `component` runs under, as `lookup` (an environment) configures it,
/// with `available` memory: its own variable ([`component_cap_env`]), else
/// [`CAP_ENV`], else the default up to [`default_cap_ceiling`]. Returns the
/// cap (`None`: no guard), what was wrong with a setting that does not parse,
/// and the variable that was read. [`MemoryGuard::from_env_up_to`] resolves a
/// process's own cap the same way; a spawner uses this to know the cap of the
/// process it starts (`specs/Process-Memory-Bounds.md` § Placement).
pub fn resolve_component_cap(
    component: &str,
    lookup: impl Fn(&str) -> Option<String>,
    available: Option<u64>,
) -> (Option<u64>, Option<String>, String) {
    let component_env = component_cap_env(component);
    let (variable, setting) = match lookup(&component_env) {
        Some(value) => (component_env, Some(value)),
        None => (CAP_ENV.to_string(), lookup(CAP_ENV)),
    };
    let (cap, problem) = resolve_cap_within(
        setting.as_deref(),
        available,
        default_cap_floor(component),
        default_cap_ceiling(component),
    );
    (cap, problem, variable)
}

/// The exit status of a process the guard had to exit itself
/// (`EX_TEMPFAIL`: a temporary failure that a relaunch is invited to retry).
pub const FORCED_EXIT_STATUS: i32 = 75;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

/// The variable that sets the cap of one component, overriding [`CAP_ENV`]:
/// `AH_MEMORY_CAP_` followed by the component's name in upper case with `-`
/// as `_` (`agent-recorder` → `AH_MEMORY_CAP_AGENT_RECORDER`).
pub fn component_cap_env(component: &str) -> String {
    let name: String = component
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("{CAP_ENV}_{name}")
}

/// What a cap variable asked for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CapSetting {
    /// No guard.
    Off,
    /// A cap of this many bytes.
    Bytes(u64),
    /// A cap of this percentage (0 < p ≤ 100) of the host's memory.
    PercentOfHost(f64),
}

/// Parse a cap variable's value. Units are binary (`KiB`, `MiB`, `GiB`; `K`,
/// `M`, `G` and `KB`, `MB`, `GB` mean the same), case-insensitive, with
/// optional spaces before the unit.
pub fn parse_cap(value: &str) -> Result<CapSetting, String> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("off") {
        return Ok(CapSetting::Off);
    }
    if let Some(percent) = trimmed.strip_suffix('%') {
        let percent: f64 =
            percent.trim().parse().map_err(|_| format!("`{value}` is not a percentage"))?;
        if !(percent > 0.0 && percent <= 100.0) {
            return Err(format!("`{value}` is not a percentage in (0, 100]"));
        }
        return Ok(CapSetting::PercentOfHost(percent));
    }
    let digits_end = trimmed.find(|c: char| !c.is_ascii_digit()).unwrap_or(trimmed.len());
    let (number, unit) = trimmed.split_at(digits_end);
    let number: u64 = number.parse().map_err(|_| format!("`{value}` is not a size"))?;
    let multiplier = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => KIB,
        "m" | "mb" | "mib" => MIB,
        "g" | "gb" | "gib" => GIB,
        _ => return Err(format!("`{value}` has an unknown unit")),
    };
    let bytes = number
        .checked_mul(multiplier)
        .ok_or_else(|| format!("`{value}` is too large"))?;
    if bytes == 0 {
        return Err(format!("`{value}` is a zero cap; use `off` for no guard"));
    }
    Ok(CapSetting::Bytes(bytes))
}

/// The cap when no cap variable is set: [`DEFAULT_CAP_PERCENT_OF_HOST`] of
/// the memory available to the process, at most [`DEFAULT_CAP_CEILING`].
pub fn default_cap(available_memory: u64) -> u64 {
    default_cap_up_to(available_memory, DEFAULT_CAP_CEILING)
}

/// [`default_cap`] for a process whose own ceiling is `ceiling`: the smaller
/// of [`DEFAULT_CAP_PERCENT_OF_HOST`] of the available memory and `ceiling`.
pub fn default_cap_up_to(available_memory: u64, ceiling: u64) -> u64 {
    default_cap_within(available_memory, 0, ceiling)
}

/// [`default_cap`] for a process whose default is at least `floor` and at
/// most `ceiling`; the ceiling wins over the floor.
pub fn default_cap_within(available_memory: u64, floor: u64, ceiling: u64) -> u64 {
    (available_memory / 100 * DEFAULT_CAP_PERCENT_OF_HOST).max(floor).min(ceiling)
}

/// The cap a process runs under, from the value of its cap variable (the
/// component's, else [`CAP_ENV`]): `None` when the guard is off or no cap
/// can be worked out (a percentage, or the default, when the available
/// memory is unknown). The second value is a problem with the setting to
/// report; the default applies in its place.
pub fn resolve_cap(
    setting: Option<&str>,
    available_memory: Option<u64>,
) -> (Option<u64>, Option<String>) {
    resolve_cap_up_to(setting, available_memory, DEFAULT_CAP_CEILING)
}

/// [`resolve_cap`] for a process whose default cap stops at `ceiling`
/// ([`default_cap_up_to`]). A cap variable that is set is taken as it is.
pub fn resolve_cap_up_to(
    setting: Option<&str>,
    available_memory: Option<u64>,
    ceiling: u64,
) -> (Option<u64>, Option<String>) {
    resolve_cap_within(setting, available_memory, 0, ceiling)
}

/// [`resolve_cap`] for a process whose default lies between `floor` and
/// `ceiling` ([`default_cap_within`]). A cap variable that is set is taken as
/// it is.
pub fn resolve_cap_within(
    setting: Option<&str>,
    available_memory: Option<u64>,
    floor: u64,
    ceiling: u64,
) -> (Option<u64>, Option<String>) {
    let (setting, problem) = match setting {
        None => (None, None),
        Some(value) => match parse_cap(value) {
            Ok(parsed) => (Some(parsed), None),
            Err(problem) => (
                None,
                Some(format!("{problem}; using the default memory cap")),
            ),
        },
    };
    let cap = match setting {
        Some(CapSetting::Off) => None,
        Some(CapSetting::Bytes(bytes)) => Some(bytes),
        Some(CapSetting::PercentOfHost(percent)) => {
            available_memory.map(|memory| (memory as f64 * percent / 100.0) as u64)
        }
        None => available_memory.map(|memory| default_cap_within(memory, floor, ceiling)),
    };
    (cap, problem)
}

/// The soft limit and the cap, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    pub soft: u64,
    pub cap: u64,
}

impl Thresholds {
    /// The thresholds of a cap: the soft limit is [`SOFT_LIMIT_PERCENT`] of it.
    pub fn for_cap(cap: u64) -> Self {
        Self {
            soft: cap / 100 * SOFT_LIMIT_PERCENT,
            cap,
        }
    }
}

/// What a measurement calls for, before any shedding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assessment {
    /// Below the soft limit.
    Below,
    /// At or above the soft limit, below the cap. `crossed` is true the first
    /// time after the footprint was below the soft limit: shed and warn then.
    Soft { crossed: bool },
    /// At or above the cap: shed, measure again, and report the new
    /// footprint to [`Escalation::after_shed`].
    OverCap,
}

/// What a measurement taken right after shedding at the cap calls for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterShed {
    /// Shedding brought the footprint below the cap.
    Recovered,
    /// Ask the process to stop, and report with
    /// [`Escalation::stop_delivered`] whether the request was delivered.
    RequestStop,
    /// The process has been over the cap for the grace period without a stop
    /// that could be delivered: exit it.
    ForceExit,
}

/// The guard's decisions, separate from measuring, shedding and stopping.
#[derive(Debug, Clone)]
pub struct Escalation {
    thresholds: Thresholds,
    stop_grace: Duration,
    /// Whether the footprint crossed the soft limit since it was last below.
    soft_crossed: bool,
    /// When the footprint was first found over the cap after shedding, while
    /// no stop has been delivered.
    over_cap_since: Option<Instant>,
    /// When the stop was delivered. Once set, never withdrawn: the process
    /// may be part way through its shutdown, and a footprint that falls back
    /// under the cap during that shutdown does not make it safe to keep
    /// running a process that was told to stop.
    stop_delivered_at: Option<Instant>,
}

impl Escalation {
    pub fn new(thresholds: Thresholds, stop_grace: Duration) -> Self {
        Self {
            thresholds,
            stop_grace,
            soft_crossed: false,
            over_cap_since: None,
            stop_delivered_at: None,
        }
    }

    pub fn thresholds(&self) -> Thresholds {
        self.thresholds
    }

    /// Whether a stop has been delivered: the guard only waits for it now.
    pub fn stopping(&self) -> bool {
        self.stop_delivered_at.is_some()
    }

    /// Whether the process was told to stop at least the grace period before
    /// `now` and is still running: exit it, whatever its footprint.
    pub fn stop_overdue(&self, now: Instant) -> bool {
        self.stop_delivered_at
            .is_some_and(|at| now.duration_since(at) >= self.stop_grace)
    }

    /// Assess one measurement.
    pub fn assess(&mut self, footprint: u64) -> Assessment {
        if footprint < self.thresholds.soft {
            self.soft_crossed = false;
            return Assessment::Below;
        }
        if footprint < self.thresholds.cap {
            let crossed = !self.soft_crossed;
            self.soft_crossed = true;
            return Assessment::Soft { crossed };
        }
        self.soft_crossed = true;
        Assessment::OverCap
    }

    /// Decide on the measurement taken right after shedding at the cap.
    pub fn after_shed(&mut self, footprint: u64, now: Instant) -> AfterShed {
        if footprint < self.thresholds.cap {
            self.over_cap_since = None;
            return AfterShed::Recovered;
        }
        let since = *self.over_cap_since.get_or_insert(now);
        if now.duration_since(since) >= self.stop_grace {
            AfterShed::ForceExit
        } else {
            AfterShed::RequestStop
        }
    }

    /// Record that the stop asked for after [`AfterShed::RequestStop`] was
    /// delivered at `now`.
    pub fn stop_delivered(&mut self, now: Instant) {
        self.stop_delivered_at.get_or_insert(now);
    }
}

/// Sustained growth that stops a process below its cap: a leak is stopped
/// long before it reaches a cap set high enough for the process's legitimate
/// peaks (`specs/Process-Memory-Bounds.md` § The memory guard, "Growth").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrowthLimit {
    /// No growth is judged before the process has run this long: its start-up
    /// (reading its state, its first passes) may allocate a lot at once.
    pub warmup: Duration,
    /// Growth is measured over consecutive windows of this length.
    pub window: Duration,
    /// The rate the footprint may grow at; a window that grew faster counts.
    pub bytes_per_hour: u64,
    /// How many consecutive windows must have grown faster before the process
    /// is stopped: one step that then stays flat is not a leak.
    pub windows: u32,
}

impl GrowthLimit {
    /// The growth limit of `component`, if it has one. The daemon's: after a
    /// 15-minute start-up, two consecutive 10-minute windows that each grew at
    /// more than 1 GiB/h. A daemon that has settled stays flat (2.53-2.74 GB
    /// over 40 min on nixos-ci-bare-001, 2026-11-25), while the leak seen
    /// there grew in steps of 1.3-2.9 GB every 3-13 min, or ~1 MB/s.
    pub fn for_component(component: &str) -> Option<Self> {
        (component == "daemon").then_some(Self {
            warmup: Duration::from_secs(15 * 60),
            window: Duration::from_secs(10 * 60),
            bytes_per_hour: GIB,
            windows: 2,
        })
    }

    /// The growth one window may show before it counts.
    pub fn bytes_per_window(&self) -> u64 {
        (self.bytes_per_hour as u128 * self.window.as_millis() / 3_600_000) as u64
    }
}

/// Tracks a process's footprint against its [`GrowthLimit`].
#[derive(Debug, Clone)]
pub struct GrowthWatch {
    limit: GrowthLimit,
    started: Instant,
    /// Where the current window began: when, and the footprint then.
    window_start: Option<(Instant, u64)>,
    /// Consecutive windows, up to the last one closed, that grew faster.
    grown_windows: u32,
}

impl GrowthWatch {
    pub fn new(limit: GrowthLimit, started: Instant) -> Self {
        Self {
            limit,
            started,
            window_start: None,
            grown_windows: 0,
        }
    }

    /// Record a measurement at `now`. Returns the growth of the window just
    /// closed when it completes [`GrowthLimit::windows`] consecutive windows
    /// that each grew faster than the limit.
    pub fn observe(&mut self, now: Instant, footprint: u64) -> Option<u64> {
        if now.saturating_duration_since(self.started) < self.limit.warmup {
            return None;
        }
        let (began, at_start) = *self.window_start.get_or_insert((now, footprint));
        if now.saturating_duration_since(began) < self.limit.window {
            return None;
        }
        let grown = footprint.saturating_sub(at_start);
        self.window_start = Some((now, footprint));
        if grown > self.limit.bytes_per_window() {
            self.grown_windows += 1;
        } else {
            self.grown_windows = 0;
        }
        (self.grown_windows >= self.limit.windows).then_some(grown)
    }
}

/// Measures a process's footprint, in bytes.
pub trait FootprintProbe: Send {
    fn footprint(&self) -> io::Result<u64>;
}

/// The current process's footprint from `/proc/self/status`
/// ([`parse_status_footprint`]).
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcSelfStatus;

impl FootprintProbe for ProcSelfStatus {
    fn footprint(&self) -> io::Result<u64> {
        let status = std::fs::read_to_string("/proc/self/status")?;
        parse_status_footprint(&status).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "/proc/self/status has no VmRSS")
        })
    }
}

/// The memory of a process that the host cannot reclaim without it: its
/// anonymous and shared resident memory plus what is swapped out
/// (`RssAnon` + `RssShmem` + `VmSwap` of `/proc/<pid>/status`; see
/// `proc_pid_status(5)`,
/// <https://man7.org/linux/man-pages/man5/proc_pid_status.5.html>). Mapped
/// files (`RssFile`) are left out: the kernel can drop them under pressure.
/// Swap counts because a process pushed to swap still costs the host. On a
/// kernel without the `Rss*` breakdown (before 4.5) `VmRSS` stands in.
/// `None` without either.
pub fn parse_status_footprint(status: &str) -> Option<u64> {
    let swap = kib_field(status, "VmSwap:").unwrap_or(0);
    let resident = match kib_field(status, "RssAnon:") {
        Some(anon) => anon + kib_field(status, "RssShmem:").unwrap_or(0),
        None => kib_field(status, "VmRSS:")?,
    };
    Some((resident + swap) * KIB)
}

/// `MemTotal` of a `/proc/meminfo` text, in bytes.
pub fn parse_meminfo_total(meminfo: &str) -> Option<u64> {
    kib_field(meminfo, "MemTotal:").map(|kib| kib * KIB)
}

/// The memory available to this process: the host's `MemTotal`, or less
/// when a cgroup (v2) the process runs in has a lower `memory.max`; `None`
/// where neither can be read.
pub fn available_memory() -> Option<u64> {
    let host = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .as_deref()
        .and_then(parse_meminfo_total);
    let cgroup = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .as_deref()
        .and_then(cgroup_v2_path)
        .and_then(|path| cgroup_memory_limit(Path::new("/sys/fs/cgroup"), &path));
    match (host, cgroup) {
        (Some(host), Some(limit)) => Some(host.min(limit)),
        (host, limit) => host.or(limit),
    }
}

/// The cgroup v2 path of a `/proc/self/cgroup` text (its `0::<path>` line).
pub fn cgroup_v2_path(proc_cgroup: &str) -> Option<String> {
    proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::to_string)
}

/// The lowest `memory.max` of the cgroup at `path` under `root` and of every
/// ancestor of it; `None` when none of them sets a limit (`max`) or the
/// files cannot be read.
pub fn cgroup_memory_limit(root: &Path, path: &str) -> Option<u64> {
    let mut dir = PathBuf::from(root);
    let mut lowest: Option<u64> = None;
    for component in path.split('/').filter(|c| !c.is_empty()) {
        dir.push(component);
        let limit = std::fs::read_to_string(dir.join("memory.max"))
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok());
        if let Some(limit) = limit {
            lowest = Some(lowest.map_or(limit, |l| l.min(limit)));
        }
    }
    lowest
}

/// The value of a `Name:   1234 kB` line.
fn kib_field(text: &str, name: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(name))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|number| number.parse().ok())
}

/// Return the heap memory the allocator holds but no longer uses to the
/// system (glibc `malloc_trim(0)`,
/// <https://man7.org/linux/man-pages/man3/malloc_trim.3.html>). A no-op
/// where the allocator has no such call.
pub fn trim_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` takes no pointers and may be called at any time.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Ask the current process to stop by sending it `SIGTERM`, so that its own
/// shutdown path runs (the wrapper stops the agent and seals the recording;
/// the daemon runs its shutdown phases). Returns false, sending nothing,
/// while the process has no `SIGTERM` handler: the default action would kill
/// it without that shutdown, and an ignored signal would do nothing.
pub fn request_stop_with_sigterm() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: queries the current action only (a null new action).
        let handled = unsafe {
            let mut current: libc::sigaction = std::mem::zeroed();
            libc::sigaction(libc::SIGTERM, std::ptr::null(), &mut current) == 0
                && current.sa_sigaction != libc::SIG_DFL
                && current.sa_sigaction != libc::SIG_IGN
        };
        if !handled {
            return false;
        }
        // SAFETY: `kill` takes no pointers; signalling our own pid is valid.
        unsafe { libc::kill(libc::getpid(), libc::SIGTERM) == 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Exit the current process at once with [`FORCED_EXIT_STATUS`], without
/// running destructors or `atexit` handlers, which a process that failed to
/// shut down within its grace period cannot be trusted to finish.
pub fn force_exit() {
    // SAFETY: `_exit` never returns and takes no pointers.
    unsafe { libc::_exit(FORCED_EXIT_STATUS) }
}

/// Something a component can free when memory runs short (a cache, a buffer
/// it can rebuild). Called on the guard's thread.
pub type Shedder = Box<dyn Fn() + Send>;

/// What the guard tells the process's warning listeners when the process
/// crosses its soft limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryWarning {
    /// The guarded component (`agent-recorder`, `daemon`, …).
    pub component: String,
    /// The footprint that crossed the soft limit, in bytes.
    pub footprint: u64,
    /// The soft limit, in bytes.
    pub soft_limit: u64,
    /// The cap, in bytes.
    pub cap: u64,
}

impl MemoryWarning {
    /// One line for a person reading the session: what crossed, what
    /// follows at the cap.
    pub fn message(&self) -> String {
        format!(
            "memory guard: this {} process uses {} of memory, over its soft limit of {} (cap {}); \
             it is returning freed memory to the system, and at the cap it is stopped \
             (specs/Process-Memory-Bounds.md, {CAP_ENV})",
            self.component,
            human_bytes(self.footprint),
            human_bytes(self.soft_limit),
            human_bytes(self.cap),
        )
    }
}

/// `bytes` for a person: GiB with one decimal, whole MiB, or bytes.
fn human_bytes(bytes: u64) -> String {
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{bytes} B")
    }
}

/// A listener for [`MemoryWarning`]s. Called on the guard's thread, so it
/// must not block: hand the warning to a channel and return.
pub type WarningListener = Box<dyn Fn(&MemoryWarning) + Send + Sync>;

/// A registered listener, shared so that it can be called outside the
/// registry's lock.
type SharedListener = Arc<dyn Fn(&MemoryWarning) + Send + Sync>;

/// The registered listeners, each with the id its handle removes it by.
type ListenerRegistry = Vec<(u64, SharedListener)>;

/// The process's warning listeners. Process-wide, because the guard is: it
/// starts with the process (`ah`'s `main`), before the component that can
/// tell anyone about it (the recorder and its session) exists.
static WARNING_LISTENERS: Mutex<ListenerRegistry> = Mutex::new(Vec::new());
static NEXT_WARNING_LISTENER: AtomicU64 = AtomicU64::new(0);

fn warning_listeners() -> MutexGuard<'static, ListenerRegistry> {
    // A listener that panicked left a list that is still a valid list.
    WARNING_LISTENERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Tell `listener` of every soft-limit crossing of this process's guard
/// until the returned handle is dropped.
#[must_use = "the listener is removed when the handle is dropped"]
pub fn add_warning_listener(listener: WarningListener) -> WarningListenerHandle {
    let id = NEXT_WARNING_LISTENER.fetch_add(1, Ordering::Relaxed);
    warning_listeners().push((id, Arc::from(listener)));
    WarningListenerHandle { id }
}

/// Keeps a listener of [`add_warning_listener`] registered; dropping it
/// removes the listener.
#[derive(Debug)]
pub struct WarningListenerHandle {
    id: u64,
}

impl Drop for WarningListenerHandle {
    fn drop(&mut self) {
        warning_listeners().retain(|(id, _)| *id != self.id);
    }
}

/// Tell every registered listener of `warning`, outside the registry's lock
/// so that a listener may add or drop listeners.
fn tell_warning_listeners(warning: &MemoryWarning) {
    let listeners: Vec<_> = warning_listeners().iter().map(|(_, l)| Arc::clone(l)).collect();
    for listener in listeners {
        listener(warning);
    }
}

/// A shedder registered with [`add_shedder`], shared so that it can be called
/// outside the registry's lock.
type SharedShedder = Arc<dyn Fn() + Send + Sync>;

/// The process-wide shedders: each with the id its handle removes it by, the
/// component whose guard runs it, and its name for the log.
type ShedderRegistry = Vec<(u64, String, String, SharedShedder)>;

/// The shedders of components that exist only after the guard started.
/// Process-wide for the reason [`WARNING_LISTENERS`] is: the guard starts
/// with the process (`ah`'s `main`), and the recorder whose structures can be
/// shed starts later (`specs/Process-Memory-Bounds.md` § Escalation of the
/// recorder (PMB-AREQ6), step 2).
static SHEDDERS: Mutex<ShedderRegistry> = Mutex::new(Vec::new());
static NEXT_SHEDDER: AtomicU64 = AtomicU64::new(0);

fn shedders() -> MutexGuard<'static, ShedderRegistry> {
    // A shedder that panicked left a list that is still a valid list.
    SHEDDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Run `shedder` whenever the guard of `component` (`agent-recorder`,
/// `daemon`, …) sheds, until the returned handle is dropped: on crossing the
/// soft limit and at the cap, before it returns freed heap to the system.
///
/// It runs on the guard's thread and must not block: a structure owned by
/// another thread or task is best shed by setting a flag its owner reads.
#[must_use = "the shedder is removed when the handle is dropped"]
pub fn add_shedder(
    component: &str,
    name: &str,
    shedder: Box<dyn Fn() + Send + Sync>,
) -> ShedderHandle {
    let id = NEXT_SHEDDER.fetch_add(1, Ordering::Relaxed);
    shedders().push((
        id,
        component.to_string(),
        name.to_string(),
        Arc::from(shedder),
    ));
    ShedderHandle { id }
}

/// Keeps a shedder of [`add_shedder`] registered; dropping it removes the
/// shedder.
#[derive(Debug)]
pub struct ShedderHandle {
    id: u64,
}

impl Drop for ShedderHandle {
    fn drop(&mut self) {
        shedders().retain(|(id, ..)| *id != self.id);
    }
}

/// The check interval [`INTERVAL_ENV`] sets, else [`DEFAULT_INTERVAL`].
fn interval_from_env() -> Duration {
    std::env::var(INTERVAL_ENV)
        .ok()
        .and_then(|ms| ms.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_INTERVAL)
}

/// A guard for the current process. Build it with [`MemoryGuard::from_env`]
/// or [`MemoryGuard::new`], register shedders, then [`MemoryGuard::spawn`].
pub struct MemoryGuard {
    component: String,
    escalation: Escalation,
    interval: Duration,
    probe: Box<dyn FootprintProbe>,
    shedders: Vec<(String, Shedder)>,
    /// Returns freed heap to the system: [`trim_allocator`], replaced by
    /// tests that count the calls.
    trimmer: Box<dyn Fn() + Send>,
    probe_failed: bool,
    growth: Option<GrowthWatch>,
}

impl MemoryGuard {
    /// A guard with the given cap, probing with `probe`, checking every
    /// `interval` and allowing `stop_grace` for the process to stop.
    pub fn new(
        component: impl Into<String>,
        cap: u64,
        interval: Duration,
        stop_grace: Duration,
        probe: Box<dyn FootprintProbe>,
    ) -> Self {
        Self {
            component: component.into(),
            escalation: Escalation::new(Thresholds::for_cap(cap), stop_grace),
            interval,
            probe,
            shedders: Vec::new(),
            trimmer: Box::new(trim_allocator),
            probe_failed: false,
            growth: None,
        }
    }

    /// Stop the process also on sustained growth below the cap
    /// ([`GrowthLimit`]), counting its start-up from `started`.
    pub fn with_growth_limit(mut self, limit: GrowthLimit, started: Instant) -> Self {
        self.growth = Some(GrowthWatch::new(limit, started));
        self
    }

    /// The guard of `component` as the environment configures it, with the
    /// component's default floor and ceiling ([`default_cap_floor`],
    /// [`default_cap_ceiling`]) and its growth limit
    /// ([`GrowthLimit::for_component`]) from now. `None` when the guard is
    /// off or this platform has no probe.
    pub fn from_env_for(component: &str) -> Option<Self> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let (cap, problem, variable) = resolve_component_cap(
            component,
            |name| std::env::var(name).ok(),
            available_memory(),
        );
        if let Some(problem) = problem {
            warn!(component, "{variable}: {problem}");
        }
        let guard = Self::new(
            component,
            cap?,
            interval_from_env(),
            DEFAULT_STOP_GRACE,
            Box::new(ProcSelfStatus),
        );
        Some(match GrowthLimit::for_component(component) {
            Some(limit) => guard.with_growth_limit(limit, Instant::now()),
            None => guard,
        })
    }

    /// The guard of the current process as the environment configures it
    /// ([`component_cap_env`] of `component`, else [`CAP_ENV`], and
    /// [`INTERVAL_ENV`]), probing `/proc/self/status`; `None` when the guard
    /// is off or this platform has no probe. `component` names the process
    /// in the guard's log lines (`agent-recorder`, `daemon`, …).
    pub fn from_env(component: &str) -> Option<Self> {
        Self::from_env_up_to(component, DEFAULT_CAP_CEILING)
    }

    /// [`Self::from_env`] for a component whose default cap stops at
    /// `ceiling` ([`default_cap_up_to`]); a cap variable overrides it.
    pub fn from_env_up_to(component: &str, ceiling: u64) -> Option<Self> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let component_env = component_cap_env(component);
        let (variable, setting) = match std::env::var(&component_env) {
            Ok(value) => (component_env, Some(value)),
            Err(_) => (CAP_ENV.to_string(), std::env::var(CAP_ENV).ok()),
        };
        let (cap, problem) = resolve_cap_up_to(setting.as_deref(), available_memory(), ceiling);
        if let Some(problem) = problem {
            warn!(component, "{variable}: {problem}");
        }
        let cap = cap?;
        Some(Self::new(
            component,
            cap,
            interval_from_env(),
            DEFAULT_STOP_GRACE,
            Box::new(ProcSelfStatus),
        ))
    }

    /// The thresholds the guard enforces.
    pub fn thresholds(&self) -> Thresholds {
        self.escalation.thresholds()
    }

    /// Register something to free when memory runs short.
    pub fn with_shedder(mut self, name: impl Into<String>, shedder: Shedder) -> Self {
        self.shedders.push((name.into(), shedder));
        self
    }

    /// Start the guard's thread, which stops the process with
    /// [`request_stop_with_sigterm`] and, past the grace period,
    /// [`force_exit`].
    pub fn spawn(self) -> io::Result<JoinHandle<()>> {
        self.spawn_with(request_stop_with_sigterm, force_exit)
    }

    /// [`Self::spawn`] with the stop and the forced exit injected, for tests
    /// and for a process that stops some other way. `stop` returns whether
    /// the request was delivered.
    pub fn spawn_with(
        mut self,
        stop: impl Fn() -> bool + Send + 'static,
        exit: impl Fn() + Send + 'static,
    ) -> io::Result<JoinHandle<()>> {
        let thresholds = self.thresholds();
        info!(
            component = %self.component,
            cap_bytes = thresholds.cap,
            soft_limit_bytes = thresholds.soft,
            interval_ms = self.interval.as_millis() as u64,
            "memory guard started (specs/Process-Memory-Bounds.md)"
        );
        std::thread::Builder::new().name("ah-memory-guard".to_string()).spawn(move || {
            loop {
                std::thread::sleep(self.interval);
                if self.check(&stop, &exit) {
                    return;
                }
            }
        })
    }

    /// One check: measure, and act on what [`Escalation`] decides. Returns
    /// true once the guard has nothing left to do (it exited the process,
    /// which only an injected `exit` returns from).
    pub fn check(&mut self, stop: &impl Fn() -> bool, exit: &impl Fn()) -> bool {
        self.check_at(Instant::now(), stop, exit)
    }

    /// [`Self::check`] at `now`, for tests that let time pass at once.
    pub fn check_at(&mut self, now: Instant, stop: &impl Fn() -> bool, exit: &impl Fn()) -> bool {
        let thresholds = self.thresholds();
        if self.escalation.stop_overdue(now) {
            let footprint = self.probe.footprint().ok();
            error!(
                component = %self.component,
                footprint_bytes = footprint,
                cap_bytes = thresholds.cap,
                status = FORCED_EXIT_STATUS,
                "memory guard: the process was told to stop and did not stop within its grace \
                 period; exiting it now"
            );
            exit();
            return true;
        }
        if self.escalation.stopping() {
            // Told to stop; give its shutdown the grace period.
            return false;
        }
        let footprint = match self.probe.footprint() {
            Ok(footprint) => {
                self.probe_failed = false;
                footprint
            }
            Err(problem) => {
                if !self.probe_failed {
                    warn!(
                        component = %self.component,
                        %problem,
                        "memory guard could not measure the process; it is unguarded until it can"
                    );
                }
                self.probe_failed = true;
                return false;
            }
        };
        let grown = self.growth.as_mut().and_then(|growth| growth.observe(now, footprint));
        if let Some(grown) = grown {
            if footprint < thresholds.cap {
                self.shed();
                return self.stop_for_growth(now, footprint, grown, stop);
            }
        }
        match self.escalation.assess(footprint) {
            Assessment::Below => false,
            // Still above the soft limit: give back what was freed since the
            // last check. glibc keeps freed heap in its arenas; without this
            // a process climbs to its cap on memory it no longer uses.
            Assessment::Soft { crossed: false } => {
                (self.trimmer)();
                false
            }
            Assessment::Soft { crossed: true } => {
                self.shed();
                warn!(
                    component = %self.component,
                    footprint_bytes = footprint,
                    soft_limit_bytes = thresholds.soft,
                    cap_bytes = thresholds.cap,
                    "memory guard: the process crossed its soft memory limit; shedding caches"
                );
                tell_warning_listeners(&MemoryWarning {
                    component: self.component.clone(),
                    footprint,
                    soft_limit: thresholds.soft,
                    cap: thresholds.cap,
                });
                false
            }
            Assessment::OverCap => {
                self.shed();
                let after = self.probe.footprint().unwrap_or(footprint);
                match self.escalation.after_shed(after, now) {
                    AfterShed::Recovered => {
                        warn!(
                            component = %self.component,
                            footprint_bytes = footprint,
                            after_shedding_bytes = after,
                            cap_bytes = thresholds.cap,
                            "memory guard: the process reached its memory cap; shedding brought \
                             it back under"
                        );
                        false
                    }
                    AfterShed::RequestStop => {
                        if stop() {
                            self.escalation.stop_delivered(now);
                            error!(
                                component = %self.component,
                                footprint_bytes = after,
                                cap_bytes = thresholds.cap,
                                "memory guard: the process is over its memory cap after \
                                 shedding; stopping it cleanly (SIGTERM) so that it can be \
                                 relaunched (specs/Process-Memory-Bounds.md, {CAP_ENV})"
                            );
                        } else {
                            warn!(
                                component = %self.component,
                                footprint_bytes = after,
                                cap_bytes = thresholds.cap,
                                "memory guard: the process is over its memory cap but cannot be \
                                 stopped cleanly yet (no SIGTERM handler); asking again at the \
                                 next check"
                            );
                        }
                        false
                    }
                    AfterShed::ForceExit => {
                        error!(
                            component = %self.component,
                            footprint_bytes = after,
                            cap_bytes = thresholds.cap,
                            status = FORCED_EXIT_STATUS,
                            "memory guard: the process has been over its memory cap for its \
                             whole grace period and could not be stopped cleanly; exiting it now"
                        );
                        exit();
                        true
                    }
                }
            }
        }
    }

    /// Ask the process to stop for sustained growth below its cap; the grace
    /// period and the forced exit after it are the cap's.
    fn stop_for_growth(
        &mut self,
        now: Instant,
        footprint: u64,
        grown: u64,
        stop: &impl Fn() -> bool,
    ) -> bool {
        let limit = self.growth.as_ref().map(|growth| growth.limit);
        if stop() {
            self.escalation.stop_delivered(now);
            error!(
                component = %self.component,
                footprint_bytes = footprint,
                grown_bytes_last_window = grown,
                growth_limit = ?limit,
                cap_bytes = self.thresholds().cap,
                "memory guard: the process kept growing faster than its growth limit after its \
                 start-up; stopping it cleanly (SIGTERM) so that it can be relaunched \
                 (specs/Process-Memory-Bounds.md)"
            );
        } else {
            warn!(
                component = %self.component,
                footprint_bytes = footprint,
                grown_bytes_last_window = grown,
                "memory guard: the process keeps growing but cannot be stopped cleanly yet (no \
                 SIGTERM handler)"
            );
        }
        false
    }

    fn shed(&self) {
        for (name, shedder) in &self.shedders {
            debug!(component = %self.component, shedder = %name, "memory guard: shedding");
            shedder();
        }
        // The process-wide shedders of this component ([`add_shedder`]),
        // called outside the registry's lock so that one may add or drop
        // shedders.
        let registered: Vec<(String, SharedShedder)> = shedders()
            .iter()
            .filter(|(_, component, ..)| *component == self.component)
            .map(|(_, _, name, shedder)| (name.clone(), Arc::clone(shedder)))
            .collect();
        for (name, shedder) in registered {
            debug!(component = %self.component, shedder = %name, "memory guard: shedding");
            shedder();
        }
        (self.trimmer)();
    }
}

#[cfg(test)]
mod tests;
