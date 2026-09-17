// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Safety primitives shared by the cgroup enforcement binaries and tests.
//!
//! The abusive test programs are deliberately dangerous when containment is
//! absent. This crate therefore owns two independent fences:
//!
//! - hard, downward-only ceilings inside each abusive program; and
//! - a session/process-group guard that terminates and reaps the entire test
//!   boundary, including descendants left behind after the direct child exits.
//!
//! # Platform split
//!
//! cgroups are a Linux kernel feature, so the enforcement harness only *runs*
//! on Linux. The crate nonetheless has to *compile* wherever the repo-wide
//! Clippy hook runs (`.pre-commit-config.yaml:177` lints `--workspace` with
//! only a handful of macOS FUSE exclusions), so the platform boundary is
//! declared to the compiler instead of being left implicit:
//!
//! - Portable items (ceilings, env overrides, the unique full-output
//!   [`TestLog`], and the pure `/proc`/cgroup-file parsers) are unconditional.
//! - The process-boundary guard and PID/signal probes rest on `setsid(2)`,
//!   `kill(2)` and `waitpid(2)` and are therefore `#[cfg(unix)]`. The gate is
//!   deliberately `unix`, not `target_os = "linux"`: macOS compiles all of it
//!   today (see [`enable_child_subreaper`]) and narrowing the gate would
//!   silently drop that code out of the macOS lint run.
//! - Any attempt to use a Unix-only item on a non-Unix target is a *compile*
//!   error, which is the loudest possible failure.
//!
//! Every binary in the crate keeps an unconditional `fn main` so its `[[bin]]`
//! target still links, and every one of them **refuses on non-Unix** with a
//! message naming the crate and the missing controller. That includes
//! `fork_bomb` and `cpu_burner`, which would otherwise still *compile* off
//! Unix: they are abusive by construction and their only containment is the
//! cgroup controller they are written to provoke, so a host without it must not
//! run them. They exit [`HELPER_ERROR_EXIT_CODE`], never `0` — a helper that
//! "passed" without applying pressure would make an enforcement test prove
//! nothing.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Imports needed only by the Unix-only process-boundary guard below. Windows
// has no `pre_exec`/`setsid` equivalent, so leaving these unconditional is
// what made the whole crate fail to compile there.
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::process::Child;
#[cfg(unix)]
use std::time::Instant;

/// Exit code emitted when an abusive helper reaches its independent ceiling.
///
/// Enforcement tests must always reject this code: it proves the safety fence,
/// not the configured cgroup limit, stopped the helper.
pub const SAFETY_CEILING_EXIT_CODE: i32 = 86;

/// Exit code emitted when an abusive helper cannot allocate its bounded probe.
pub const HELPER_ERROR_EXIT_CODE: i32 = 87;

/// Maximum resident allocation attempted by `memory_hog` without cgroup help.
pub const MEMORY_HOG_HARD_CEILING_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum number of children created by `fork_bomb` without cgroup help.
pub const FORK_BOMB_HARD_CEILING_CHILDREN: u64 = 128;

/// Maximum wall time consumed by `cpu_burner` without cgroup help.
pub const CPU_BURNER_HARD_CEILING_MILLIS: u64 = 10_000;

/// Environment override used to lower the memory ceiling in regression tests.
pub const MEMORY_HOG_CEILING_ENV: &str = "AH_MEMORY_HOG_SAFETY_CEILING_BYTES";

/// Environment override used to lower the fork ceiling in regression tests.
pub const FORK_BOMB_CEILING_ENV: &str = "AH_FORK_BOMB_SAFETY_CEILING_CHILDREN";

/// Environment override used to lower the CPU ceiling in regression tests.
pub const CPU_BURNER_CEILING_ENV: &str = "AH_CPU_BURNER_SAFETY_CEILING_MILLIS";

/// Environment override used to shorten fork children in regression tests.
pub const FORK_BOMB_CHILD_LIFETIME_ENV: &str = "AH_FORK_BOMB_CHILD_LIFETIME_MILLIS";

static UNIQUE_LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Resolve an optional environment override without ever raising a hard cap.
pub fn downward_only_ceiling(env_name: &str, hard_ceiling: u64) -> Result<u64, String> {
    match std::env::var(env_name) {
        Ok(raw) => {
            let requested = raw.parse::<u64>().map_err(|error| {
                format!("{env_name} must be a positive integer, got {raw:?}: {error}")
            })?;
            if requested == 0 {
                return Err(format!("{env_name} must be greater than zero"));
            }
            Ok(requested.min(hard_ceiling))
        }
        Err(std::env::VarError::NotPresent) => Ok(hard_ceiling),
        Err(error) => Err(format!("failed to read {env_name}: {error}")),
    }
}

/// Remove recorder/interpose instrumentation that is unrelated to cgroup
/// enforcement and can otherwise multiply work during fork-pressure probes.
///
/// The Nix/runtime loader environment is deliberately preserved; only
/// per-session tracing and filesystem-interpose variables are removed.
pub fn isolate_irrelevant_instrumentation(command: &mut Command) -> Vec<OsString> {
    let removed: Vec<_> = std::env::vars_os()
        .filter_map(|(key, _)| {
            let name = key.to_string_lossy();
            let irrelevant = name.starts_with("AH_CMDTRACE_")
                || name.starts_with("AGENTHARBORFS_INTERPOSE_")
                || name.starts_with("STACKABLE_HOOKS_")
                || matches!(
                    name.as_ref(),
                    "AH_RECORDER_IPC_SOCKET"
                        | "AH_RECORDER_SOCKET"
                        | "AH_LOG_FILE"
                        | "LD_PRELOAD"
                        | "DYLD_INSERT_LIBRARIES"
                );
            irrelevant.then_some(key)
        })
        .collect();
    for key in &removed {
        command.env_remove(key);
    }
    removed
}

/// Persistent, unique full-output log for a single regression or E2E case.
pub struct TestLog {
    path: PathBuf,
    file: File,
    failure_reported: bool,
}

impl TestLog {
    /// Create a unique log beneath the active Cargo target directory.
    pub fn create(test_name: &str) -> io::Result<Self> {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| io::Error::other("cgroup test crate is outside the workspace"))?;
        let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
            Some(path) if Path::new(&path).is_absolute() => PathBuf::from(path),
            Some(path) => workspace_root.join(path),
            None => workspace_root.join("target"),
        };
        let log_dir = target_dir.join("test-logs/cgroup-enforcement");
        fs::create_dir_all(&log_dir)?;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let sequence = UNIQUE_LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = log_dir.join(format!(
            "{test_name}-{}-{nanos}-{sequence}.log",
            std::process::id()
        ));
        let file = File::create(&path)?;
        Ok(Self {
            path,
            file,
            failure_reported: false,
        })
    }

    /// Append diagnostics to the full-output log.
    pub fn record(&mut self, message: impl AsRef<str>) -> io::Result<()> {
        writeln!(self.file, "{}", message.as_ref())
    }

    /// Clone the log descriptor for child stdout/stderr redirection.
    pub fn clone_file(&self) -> io::Result<File> {
        self.file.try_clone()
    }

    /// Return the persistent log path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Flush and format the only diagnostic intended for test-runner output.
    pub fn failure_summary(&mut self) -> String {
        let _ = self.file.flush();
        let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        self.failure_reported = true;
        format!("log={} size={size} bytes", self.path.display())
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() && !self.failure_reported {
            let _ = self.file.flush();
            let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                io::stderr().lock(),
                "log={} size={size} bytes",
                self.path.display()
            );
        }
    }
}

/// Bounded escalation policy for an owned Unix process boundary.
#[derive(Clone, Copy, Debug)]
pub struct TerminationPolicy {
    /// Grace period after sending `SIGTERM` to the entire group.
    pub term_grace: Duration,
    /// Maximum reap interval after escalating the entire group to `SIGKILL`.
    pub kill_reap: Duration,
    /// Poll interval while waiting for process and group disappearance.
    pub poll_interval: Duration,
}

impl Default for TerminationPolicy {
    fn default() -> Self {
        Self {
            term_grace: Duration::from_millis(250),
            kill_reap: Duration::from_secs(2),
            poll_interval: Duration::from_millis(10),
        }
    }
}

/// Evidence returned after the complete process boundary has disappeared.
#[derive(Debug)]
pub struct CleanupOutcome {
    /// Exit status of the direct child that established the session.
    pub leader_status: ExitStatus,
    /// Number of reparented descendants reaped by the subreaper.
    pub reaped_descendants: usize,
    /// Whether cleanup had to escalate from `SIGTERM` to `SIGKILL`.
    pub escalated: bool,
}

/// Owns a child placed atomically in a fresh session and process group.
///
/// Linux subreaper mode makes orphaned grandchildren waitable by this process
/// instead of PID 1. The cached process-group ID remains valid even after the
/// direct child has exited, closing the parent-only-kill race that originally
/// leaked `memory_hog`.
///
/// Unix-only: the atomic session placement uses `pre_exec` + `setsid(2)` and
/// cleanup uses `kill(2)`/`waitpid(2)` on a negative PID.
#[cfg(unix)]
pub struct OwnedProcessGroup {
    child: Child,
    process_group: libc::pid_t,
    leader_status: Option<ExitStatus>,
    reaped_descendants: usize,
    armed: bool,
}

#[cfg(unix)]
impl OwnedProcessGroup {
    /// Spawn a command in a new session/process group and arm drop cleanup.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        enable_child_subreaper()?;
        // SAFETY: `setsid(2)` is async-signal-safe and the closure performs no
        // allocation or locking between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let child = command.spawn()?;
        let process_group = i32::try_from(child.id()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "child PID does not fit in pid_t",
            )
        })?;
        Ok(Self {
            child,
            process_group,
            leader_status: None,
            reaped_descendants: 0,
            armed: true,
        })
    }

    /// PID and PGID of the session leader.
    pub fn process_group(&self) -> libc::pid_t {
        self.process_group
    }

    /// Poll and cache the direct child's status.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.leader_status {
            return Ok(Some(status));
        }
        let status = self.child.try_wait()?;
        if let Some(status) = status {
            self.leader_status = Some(status);
        }
        Ok(status)
    }

    /// Wait for the direct child until a bounded deadline.
    pub fn wait_for_leader(
        &mut self,
        deadline: Instant,
        interrupted: impl Fn() -> bool,
    ) -> io::Result<ExitStatus> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            if interrupted() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "termination signal received while waiting for process boundary",
                ));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "process boundary leader did not exit before its deadline",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Terminate, reap, and positively confirm absence of the complete group.
    pub fn terminate_and_reap(&mut self, policy: TerminationPolicy) -> io::Result<CleanupOutcome> {
        if self.boundary_is_gone()? {
            return self.finish_cleanup(false);
        }

        signal_process_group(self.process_group, libc::SIGTERM)?;
        if self.wait_for_boundary(policy.term_grace, policy.poll_interval)? {
            return self.finish_cleanup(false);
        }

        signal_process_group(self.process_group, libc::SIGKILL)?;
        if self.wait_for_boundary(policy.kill_reap, policy.poll_interval)? {
            return self.finish_cleanup(true);
        }

        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "process group {} still exists after SIGKILL and {:?} reap interval",
                self.process_group, policy.kill_reap
            ),
        ))
    }

    fn wait_for_boundary(&mut self, limit: Duration, poll: Duration) -> io::Result<bool> {
        let deadline = Instant::now() + limit;
        loop {
            if self.boundary_is_gone()? {
                return Ok(true);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            std::thread::sleep(poll.min(deadline.saturating_duration_since(now)));
        }
    }

    fn boundary_is_gone(&mut self) -> io::Result<bool> {
        let leader_reaped = self.try_wait()?.is_some();
        if leader_reaped {
            self.reap_adopted_group_members()?;
        }
        Ok(leader_reaped && !process_group_exists(self.process_group)?)
    }

    fn reap_adopted_group_members(&mut self) -> io::Result<()> {
        loop {
            let mut status = 0;
            // SAFETY: the negative PID selects children in the owned process
            // group, and `status` points to writable stack storage.
            let waited = unsafe { libc::waitpid(-self.process_group, &mut status, libc::WNOHANG) };
            if waited > 0 {
                self.reaped_descendants += 1;
                continue;
            }
            if waited == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ECHILD) {
                return Ok(());
            }
            return Err(error);
        }
    }

    fn finish_cleanup(&mut self, escalated: bool) -> io::Result<CleanupOutcome> {
        let leader_status = self.leader_status.ok_or_else(|| {
            io::Error::other("process boundary disappeared before leader was reaped")
        })?;
        self.armed = false;
        Ok(CleanupOutcome {
            leader_status,
            reaped_descendants: self.reaped_descendants,
            escalated,
        })
    }
}

#[cfg(unix)]
impl Drop for OwnedProcessGroup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = self.terminate_and_reap(TerminationPolicy {
            term_grace: Duration::from_millis(50),
            kill_reap: Duration::from_secs(2),
            poll_interval: Duration::from_millis(10),
        });
        if self.armed {
            let _ = signal_process_group(self.process_group, libc::SIGKILL);
        }
    }
}

/// Become the subreaper for the boundary about to be spawned.
///
/// `PR_SET_CHILD_SUBREAPER` is a Linux-only `prctl(2)` operation
/// (<https://man7.org/linux/man-pages/man2/prctl.2.html>): it makes orphaned
/// descendants reparent to this process instead of PID 1, which is what lets
/// [`OwnedProcessGroup`] positively reap the whole boundary rather than merely
/// signal it. `libc::prctl` and `libc::PR_SET_CHILD_SUBREAPER` do not exist in
/// the libc bindings for other targets, so the call site has to be gated.
#[cfg(target_os = "linux")]
fn enable_child_subreaper() -> io::Result<()> {
    // SAFETY: `prctl` receives the documented integer-only
    // `PR_SET_CHILD_SUBREAPER` operation and no pointers.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Refuse to establish an owned boundary where no subreaper equivalent exists.
///
/// Non-Linux targets (macOS in particular) have no `PR_SET_CHILD_SUBREAPER`
/// analogue, so an orphaned grandchild reparents to PID 1 and
/// `waitpid(-pgid, ...)` reports `ECHILD` instead of the descendant. Returning
/// `Ok(())` here would leave [`OwnedProcessGroup`] silently claiming a
/// containment guarantee it cannot deliver, so this fails loudly instead. The
/// crate builds everywhere (the repo-wide clippy hook runs on macOS); only the
/// Linux-only guarantee is withheld.
///
/// Scoped to `unix` because its only caller, [`OwnedProcessGroup::spawn`], is
/// Unix-only; an unconditional definition would be dead code on Windows and
/// the repo lints with `-D warnings`.
#[cfg(all(unix, not(target_os = "linux")))]
fn enable_child_subreaper() -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "PR_SET_CHILD_SUBREAPER has no equivalent on this target; an owned \
         process boundary cannot reap reparented descendants here",
    ))
}

/// Probe whether any process (including a zombie) remains in a group.
///
/// Unix-only: Windows has no process groups addressable by a negative PID.
#[cfg(unix)]
pub fn process_group_exists(process_group: libc::pid_t) -> io::Result<bool> {
    // SAFETY: signal zero only probes the kernel process-group table.
    if unsafe { libc::kill(-process_group, 0) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        Some(libc::EPERM) => Ok(true),
        _ => Err(error),
    }
}

/// Probe whether a same-user PID still exists.
///
/// Unix-only: the probe is `kill(pid, 0)`.
#[cfg(unix)]
pub fn process_exists(pid: libc::pid_t) -> io::Result<bool> {
    // SAFETY: signal zero only probes the kernel process table.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        Some(libc::EPERM) => Ok(true),
        _ => Err(error),
    }
}

#[cfg(unix)]
fn signal_process_group(process_group: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    // SAFETY: negative PID addresses the owned process group.
    if unsafe { libc::kill(-process_group, signal) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

/// Parse the unified cgroup v2 path from `/proc/<pid>/cgroup`.
///
/// The `0::<path>` line is defined by the kernel's cgroup v2 interface
/// (<https://man7.org/linux/man-pages/man7/cgroups.7.html>, "/proc/[pid]/cgroup")
/// and its payload is always a POSIX absolute path — that is a property of the
/// text, not of the host doing the parsing. Absoluteness is therefore checked
/// against the wire format rather than with [`Path::is_absolute`], which is
/// host-dependent and reports `/user.slice/x.scope` as *relative* on Windows
/// (a drive prefix is required there). On Linux the two are equivalent, so this
/// is not a behaviour change for enforcement; it only stops the parser from
/// rejecting every valid input when the crate is compiled and unit-tested on a
/// non-Unix host.
pub fn parse_unified_cgroup_path(contents: &str) -> Result<PathBuf, String> {
    let path = contents
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or_else(|| "no unified cgroup v2 entry found".to_string())?;
    let parsed = Path::new(path);
    if !path.starts_with('/')
        || parsed.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::CurDir | Component::Prefix(_)
            )
        })
    {
        return Err(format!("invalid unified cgroup path {path:?}"));
    }
    Ok(parsed.to_path_buf())
}

/// Read the cgroup v2 path for a process.
///
/// Unix-only for its `libc::pid_t` signature; `/proc` itself is Linux-only and
/// the read simply fails at runtime elsewhere.
#[cfg(unix)]
pub fn process_cgroup_path(pid: libc::pid_t) -> Result<PathBuf, String> {
    let contents = fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .map_err(|error| format!("failed to read cgroup for PID {pid}: {error}"))?;
    parse_unified_cgroup_path(&contents)
}

/// Resolve a process's unified cgroup path beneath the host cgroup v2 mount.
#[cfg(unix)]
pub fn process_cgroup_full_path(pid: libc::pid_t) -> Result<PathBuf, String> {
    let relative = process_cgroup_path(pid)?;
    let suffix = relative
        .strip_prefix("/")
        .map_err(|error| format!("invalid cgroup path {}: {error}", relative.display()))?;
    fs::canonicalize(Path::new("/sys/fs/cgroup").join(suffix)).map_err(|error| {
        format!(
            "failed to resolve cgroup path {} for PID {pid}: {error}",
            relative.display()
        )
    })
}

/// Require an existing AH-owned direct child below a delegated outer root.
///
/// The systemd envelope itself is deliberately rejected, even if it exposes
/// plausible limit files or non-zero counters.
pub fn validate_ah_child_path(outer: &Path, candidate: &Path) -> Result<PathBuf, String> {
    let outer = fs::canonicalize(outer).map_err(|error| {
        format!(
            "failed to resolve outer cgroup {}: {error}",
            outer.display()
        )
    })?;
    let candidate = fs::canonicalize(candidate).map_err(|error| {
        format!(
            "failed to resolve reported AH child {}: {error}",
            candidate.display()
        )
    })?;
    let child_name = candidate
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| format!("AH child path {} has no UTF-8 leaf", candidate.display()))?;
    if candidate == outer
        || candidate.parent() != Some(outer.as_path())
        || !child_name.starts_with("sbx-")
    {
        return Err(format!(
            "reported cgroup {} is not a distinct AH-owned direct child of {}",
            candidate.display(),
            outer.display()
        ));
    }
    if !candidate.is_dir() {
        return Err(format!(
            "reported AH child {} is not a directory",
            candidate.display()
        ));
    }
    Ok(candidate)
}

/// Return process IDs currently belonging to a Unix process group.
#[cfg(unix)]
pub fn process_group_members(process_group: libc::pid_t) -> io::Result<Vec<libc::pid_t>> {
    let mut members = Vec::new();
    for entry in fs::read_dir("/proc")? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let pid = match entry.file_name().to_string_lossy().parse::<libc::pid_t>() {
            Ok(pid) => pid,
            Err(_) => continue,
        };
        let stat = match fs::read_to_string(entry.path().join("stat")) {
            Ok(stat) => stat,
            Err(_) => continue,
        };
        if parse_process_group_from_stat(&stat) == Some(process_group) {
            members.push(pid);
        }
    }
    Ok(members)
}

#[cfg(unix)]
fn parse_process_group_from_stat(stat: &str) -> Option<libc::pid_t> {
    // `/proc/<pid>/stat` encloses `comm` in parentheses and permits spaces in
    // it. Fields after the final ')' begin with state, ppid, then pgrp.
    let suffix = stat.rsplit_once(')')?.1.trim_start();
    suffix.split_whitespace().nth(2)?.parse().ok()
}

/// Find a named systemd scope among the members of an owned process group.
#[cfg(unix)]
pub fn find_scope_cgroup(
    process_group: libc::pid_t,
    expected_leaf: &OsStr,
) -> Result<Option<PathBuf>, String> {
    for pid in process_group_members(process_group)
        .map_err(|error| format!("failed to enumerate process group {process_group}: {error}"))?
    {
        let relative = match process_cgroup_path(pid) {
            Ok(relative) => relative,
            Err(_) => continue,
        };
        if relative.file_name() == Some(expected_leaf) {
            let full =
                Path::new("/sys/fs/cgroup").join(relative.strip_prefix("/").map_err(|error| {
                    format!("invalid cgroup path {}: {error}", relative.display())
                })?);
            return Ok(Some(full));
        }
    }
    Ok(None)
}

/// Parse a whitespace-separated cgroup counter file.
pub fn parse_keyed_u64(contents: &str, key: &str) -> Result<u64, String> {
    for line in contents.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() == Some(key) {
            let raw = fields.next().ok_or_else(|| format!("counter {key:?} has no value"))?;
            if fields.next().is_some() {
                return Err(format!("counter {key:?} has extra fields"));
            }
            return raw
                .parse::<u64>()
                .map_err(|error| format!("counter {key:?} has invalid value {raw:?}: {error}"));
        }
    }
    Err(format!("counter {key:?} not found"))
}

/// Read one numeric counter from a cgroup file.
pub fn read_keyed_u64(path: &Path, key: &str) -> Result<u64, String> {
    let contents = fs::read_to_string(path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    parse_keyed_u64(&contents, key)
}

/// Read and trim a cgroup control file.
pub fn read_control(path: &Path) -> Result<String, String> {
    fs::read_to_string(path)
        .map(|contents| contents.trim().to_string())
        .map_err(|error| format!("failed to read {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logged_test(name: &str, test: impl FnOnce(&mut TestLog) -> Result<(), String>) {
        let mut log = TestLog::create(name).expect("create unique full-output test log");
        if let Err(error) = test(&mut log) {
            let _ = log.record(format!("failure: {error}"));
            let summary = log.failure_summary();
            panic!("{summary}");
        }
    }

    #[test]
    fn downward_only_ceiling_never_raises_hard_limit() {
        logged_test("downward-only-ceiling-never-raises-hard-limit", |log| {
            let absent = downward_only_ceiling("AH_TEST_ABSENT_CEILING", 100)?;
            std::env::set_var("AH_TEST_DOWNWARD_CEILING", "1000");
            let raised = downward_only_ceiling("AH_TEST_DOWNWARD_CEILING", 100)?;
            std::env::set_var("AH_TEST_DOWNWARD_CEILING", "20");
            let lowered = downward_only_ceiling("AH_TEST_DOWNWARD_CEILING", 100)?;
            std::env::remove_var("AH_TEST_DOWNWARD_CEILING");
            log.record(format!("absent={absent} raised={raised} lowered={lowered}"))
                .map_err(|error| error.to_string())?;
            if (absent, raised, lowered) != (100, 100, 20) {
                return Err("downward-only ceiling contract was violated".to_string());
            }
            Ok(())
        });
    }

    #[test]
    fn unified_cgroup_parser_rejects_non_v2_and_traversal() {
        logged_test(
            "unified-cgroup-parser-rejects-non-v2-and-traversal",
            |log| {
                // The accepted case doubles as the host-independence guard: a
                // POSIX absolute cgroup path must parse on every host the
                // crate compiles for, including Windows, where
                // `Path::is_absolute` would reject it.
                let parsed = parse_unified_cgroup_path("0::/user.slice/test.scope\n")?;
                let legacy = parse_unified_cgroup_path("2:memory:/legacy\n");
                let traversal = parse_unified_cgroup_path("0::/user.slice/../escape\n");
                // A genuinely relative payload must still be refused, so the
                // absoluteness check cannot be dropped instead of corrected.
                let relative = parse_unified_cgroup_path("0::user.slice/test.scope\n");
                log.record(format!(
                    "parsed={} legacy={legacy:?} traversal={traversal:?} relative={relative:?}",
                    parsed.display()
                ))
                .map_err(|error| error.to_string())?;
                if parsed != Path::new("/user.slice/test.scope")
                    || legacy.is_ok()
                    || traversal.is_ok()
                    || relative.is_ok()
                {
                    return Err("unified cgroup parser accepted an invalid path".to_string());
                }
                Ok(())
            },
        );
    }

    #[test]
    fn keyed_counter_parser_requires_exact_numeric_value() {
        logged_test("keyed-counter-parser-requires-exact-numeric-value", |log| {
            let value = parse_keyed_u64("low 1\nhigh 7\nmax 3\n", "max")?;
            let malformed = parse_keyed_u64("max nope\n", "max");
            let missing = parse_keyed_u64("oom 0\n", "oom_kill");
            log.record(format!(
                "value={value} malformed={malformed:?} missing={missing:?}"
            ))
            .map_err(|error| error.to_string())?;
            if value != 3 || malformed.is_ok() || missing.is_ok() {
                return Err("cgroup counter parser accepted malformed input".to_string());
            }
            Ok(())
        });
    }
}
