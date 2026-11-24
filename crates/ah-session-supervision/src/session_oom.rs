// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production collection of the authoritative OOM evidence of a supervised
//! Linux execution (Agent Session Supervision §5, "Recovery classification";
//! milestone M4).
//!
//! The session cgroup is the one the containment controller creates
//! (`ah_proc_contain::linux::SessionContainer::with_cgroup`). At launch,
//! before the execution's root is started, [`SessionOomCollector::capture`]
//! takes the baseline of its `memory.events` (`oom_kill`, `oom_group_kill`;
//! <https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-interface-files>).
//! When the execution ends, or is found lost, [`SessionOomCollector::collect`]
//! reads the counters again and records both readings, and, only when a
//! counter moved, looks for the kernel's OOM-kill record of a process in that
//! cgroup. Everything collected goes to `classify_termination` with its
//! source, which decides whether it attributes the termination; a termination
//! with none of it stays the generic unexpected termination.
//!
//! # The three sources on Linux
//!
//! - **The session cgroup's counters**: always, when the memory controller is
//!   enabled for the session cgroup (it has a `memory.events` file).
//!   The counters only grow and the session cgroup holds one execution after
//!   another, so the evidence is the delta from the baseline of *this*
//!   execution, never an absolute value.
//! - **The kernel record naming the pid**: the `oom-kill:` line the OOM
//!   killer logs (`mm/oom_kill.c`, `dump_oom_victim`... `task_memcg=<cgroup>,
//!   task=<comm>,pid=<pid>`), accepted only for this session cgroup and only
//!   after the launch. It is read from `/dev/kmsg` when that is readable
//!   (`kernel.dmesg_restrict=0`, or `CAP_SYSLOG`), otherwise from the system
//!   journal's kernel transport (`journalctl -k`), which a user can read only
//!   as a member of `systemd-journal`, `adm` or `wheel` (depending on the
//!   host's journal ACLs). Without either, it is not available without
//!   privileges, [`KernelLogAccess::Unavailable`] says why, and the counters
//!   remain the evidence. The pid is the kernel's (initial PID namespace)
//!   pid, so the record names the execution only for a supervisor in that
//!   namespace.
//! - **The systemd service result** (`Result=oom-kill`): systemd reports it
//!   per unit, and a session cgroup is a child of the supervisor's delegated
//!   unit, not a unit of its own, so it does not apply to these executions
//!   ([`ServiceResult::NotApplicable`]). It applies where a session runs as
//!   its own unit, which no launch path does today.

use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_domain_types::session_supervision::{
    OomEvidenceSource, ProcessTermination, RecoveryEvidence, TerminationObservation,
    TerminationSignal, classify_termination,
};
use ah_proc_contain::ContainError;
use ah_proc_contain::bounded_output::output_within;
use ah_proc_contain::linux::session::cgroup_relative_path;
use ah_proc_contain::linux::{RootTermination, SessionContainedProcess, SessionContainer};
use serde::{Deserialize, Serialize};

use crate::oom_evidence::{CgroupOomWatch, MemoryEventsError, read_memory_events};

/// How long [`SessionOomCollector::collect`] waits for the kernel record to
/// reach the log once the counters show a kill (journald forwards kernel
/// messages asynchronously).
pub const KERNEL_RECORD_WAIT: Duration = Duration::from_secs(3);

/// How long one `journalctl` read may take.
const JOURNAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the kernel record was looked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KernelLogAccess {
    /// Not looked for: the counters did not move, so no OOM kill happened in
    /// the session cgroup and no record can name its process.
    NotConsulted,
    /// Read from `/dev/kmsg`.
    DevKmsg,
    /// Read from the system journal's kernel transport.
    Journal,
    /// Neither could be read without privileges.
    Unavailable { reason: String },
}

/// Whether a systemd service result applies to the execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServiceResult {
    /// The session cgroup is not a unit; see the module docs.
    NotApplicable,
}

/// What one collection found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectedOomEvidence {
    /// Every candidate source, for `classify_termination`.
    pub sources: Vec<OomEvidenceSource>,
    /// Why the counters could not be read again, when they could not.
    pub cgroup_read_error: Option<String>,
    pub kernel_log: KernelLogAccess,
    pub service_result: ServiceResult,
}

/// The baseline of one execution's session cgroup, taken at launch.
///
/// Serializable so that a supervisor that lost its memory can collect the
/// evidence of a lost execution against the baseline it recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOomCollector {
    watch: CgroupOomWatch,
    /// The cgroup as the kernel log names it (`/user.slice/…`).
    cgroup_relative: String,
    /// The host boot the baseline was taken in.
    boot_id: String,
    /// `CLOCK_MONOTONIC` and wall-clock time at the baseline, microseconds.
    monotonic_us: u64,
    realtime_us: u64,
}

/// Why a baseline could not be taken.
#[derive(Debug)]
pub enum CaptureError {
    /// The session cgroup has no readable `memory.events` (no memory
    /// controller for it): no cgroup OOM evidence can exist.
    MemoryEvents(MemoryEventsError),
    /// The directory is not under the cgroup v2 mount.
    NotACgroup(String),
    /// The boot id could not be read.
    BootId(io::Error),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MemoryEvents(error) => write!(f, "no session cgroup OOM counters: {error}"),
            Self::NotACgroup(dir) => write!(f, "{dir} is not under /sys/fs/cgroup"),
            Self::BootId(error) => write!(f, "cannot read the boot id: {error}"),
        }
    }
}

impl std::error::Error for CaptureError {}

pub(crate) fn boot_id() -> io::Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim().to_string())
}

fn monotonic_us() -> u64 {
    // SAFETY: zeroed timespec is a valid out-parameter for clock_gettime(2).
    let mut now: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: clock_gettime(2) with a valid clock and pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    (now.tv_sec as u64)
        .saturating_mul(1_000_000)
        .saturating_add(now.tv_nsec as u64 / 1_000)
}

fn realtime_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as u64)
}

impl SessionOomCollector {
    /// Take the baseline of `cgroup_dir`'s `memory.events`.
    ///
    /// # Errors
    ///
    /// [`CaptureError`] when there are no counters to watch.
    pub fn capture(cgroup_dir: &Path) -> Result<Self, CaptureError> {
        let cgroup_relative = cgroup_relative_path(cgroup_dir)
            .ok_or_else(|| CaptureError::NotACgroup(cgroup_dir.display().to_string()))?;
        Ok(Self {
            watch: CgroupOomWatch::capture(cgroup_dir).map_err(CaptureError::MemoryEvents)?,
            cgroup_relative,
            boot_id: boot_id().map_err(CaptureError::BootId)?,
            monotonic_us: monotonic_us(),
            realtime_us: realtime_us(),
        })
    }

    /// The watched counters and their baseline.
    #[must_use]
    pub fn watch(&self) -> &CgroupOomWatch {
        &self.watch
    }

    /// Read the counters again and, when they moved, the kernel record;
    /// see the [module docs](self). `pid` is the execution's root.
    #[must_use]
    pub fn collect(&self, pid: Option<u32>) -> CollectedOomEvidence {
        let mut collected = CollectedOomEvidence {
            sources: Vec::new(),
            cgroup_read_error: None,
            kernel_log: KernelLogAccess::NotConsulted,
            service_result: ServiceResult::NotApplicable,
        };
        let after = match read_memory_events(self.watch.cgroup_dir()) {
            Ok(after) => after,
            Err(error) => {
                collected.cgroup_read_error = Some(error.to_string());
                return collected;
            }
        };
        let baseline = self.watch.baseline();
        let moved =
            after.oom_kill > baseline.oom_kill || after.oom_group_kill > baseline.oom_group_kill;
        collected.sources.push(self.watch.evidence_from(after));
        if moved {
            let (records, access) = self.kernel_records(pid);
            collected.sources.extend(records);
            collected.kernel_log = access;
        }
        collected
    }

    /// The kernel's `oom-kill:` records for this session cgroup since the
    /// baseline. Waits up to [`KERNEL_RECORD_WAIT`] for one to appear.
    fn kernel_records(&self, pid: Option<u32>) -> (Vec<OomEvidenceSource>, KernelLogAccess) {
        match boot_id() {
            Ok(now) if now == self.boot_id => {}
            Ok(_) => {
                return (
                    Vec::new(),
                    KernelLogAccess::Unavailable {
                        reason: "the host rebooted since the baseline; its kernel log is gone"
                            .into(),
                    },
                );
            }
            Err(error) => {
                return (
                    Vec::new(),
                    KernelLogAccess::Unavailable {
                        reason: format!("cannot read the boot id: {error}"),
                    },
                );
            }
        }
        let deadline = Instant::now() + KERNEL_RECORD_WAIT;
        loop {
            let (lines, access) = match self.kernel_lines() {
                Ok(read) => read,
                Err(reason) => return (Vec::new(), KernelLogAccess::Unavailable { reason }),
            };
            let records: Vec<OomEvidenceSource> = lines
                .iter()
                .filter_map(|line| {
                    let (memcg, victim) = parse_oom_kill_record(line)?;
                    (memcg == self.cgroup_relative).then(|| OomEvidenceSource::KernelOomKill {
                        victim_pid: victim,
                        boot_id: self.boot_id.clone(),
                        record: line.clone(),
                    })
                })
                .collect();
            let names_pid = records.iter().any(|record| {
                matches!(record, OomEvidenceSource::KernelOomKill { victim_pid, .. } if Some(*victim_pid) == pid)
            });
            if names_pid || Instant::now() >= deadline {
                return (records, access);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn kernel_lines(&self) -> Result<(Vec<String>, KernelLogAccess), String> {
        match read_kmsg(self.monotonic_us) {
            Ok(lines) => Ok((lines, KernelLogAccess::DevKmsg)),
            Err(kmsg) => match read_journal(self.realtime_us) {
                Ok(lines) => Ok((lines, KernelLogAccess::Journal)),
                Err(journal) => Err(format!("/dev/kmsg: {kmsg}; journal: {journal}")),
            },
        }
    }
}

/// The kernel's `oom-kill:` line, as `(task_memcg, pid)`.
///
/// Format (`mm/oom_kill.c`, `dump_oom_victim`): `oom-kill:constraint=…,
/// nodemask=…,cpuset=…,mems_allowed=…,oom_memcg=…,task_memcg=<cgroup>,
/// task=<comm>,pid=<pid>,uid=<uid>`.
#[must_use]
pub fn parse_oom_kill_record(line: &str) -> Option<(String, u32)> {
    let fields = line.trim().strip_prefix("oom-kill:")?;
    let mut memcg = None;
    let mut pid = None;
    for field in fields.split(',') {
        match field.split_once('=') {
            Some(("task_memcg", value)) => memcg = Some(value.to_string()),
            Some(("pid", value)) => pid = value.parse().ok(),
            _ => {}
        }
    }
    Some((memcg?, pid?))
}

/// The messages in `/dev/kmsg` logged at or after `since_us` (its
/// timestamps are microseconds of the monotonic clock;
/// <https://www.kernel.org/doc/Documentation/ABI/testing/dev-kmsg>).
fn read_kmsg(since_us: u64) -> io::Result<Vec<String>> {
    let mut kmsg =
        OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg")?;
    let mut lines = Vec::new();
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        match kmsg.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                let record = String::from_utf8_lossy(&buffer[..read]);
                let Some((header, message)) = record.split_once(';') else {
                    continue;
                };
                let stamp: u64 =
                    header.split(',').nth(2).and_then(|ts| ts.parse().ok()).unwrap_or(0);
                if stamp + 1_000_000 >= since_us {
                    lines.push(message.lines().next().unwrap_or_default().to_string());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            // A record was overwritten while being read; continue with the next.
            Err(error) if error.raw_os_error() == Some(libc::EPIPE) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(lines)
}

/// The journal's kernel messages of this boot since `since_us`.
fn read_journal(since_us: u64) -> Result<Vec<String>, String> {
    let mut command = Command::new("journalctl");
    command.args([
        "--dmesg",
        "--quiet",
        "--no-pager",
        "--output=json",
        "--output-fields=MESSAGE",
        &format!("--since=@{}", (since_us / 1_000_000).saturating_sub(1)),
    ]);
    let output = output_within(command, JOURNAL_TIMEOUT).map_err(|error| error.to_string())?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(format!(
            "journalctl failed ({}): {}",
            output.status,
            stderr.trim()
        ));
    }
    if stderr.contains("insufficient permissions")
        || stderr.contains("not seeing messages from other users and the system")
    {
        return Err(format!(
            "the system journal is not readable by this user: {}",
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let entry: serde_json::Value = serde_json::from_str(line).ok()?;
            match entry.get("MESSAGE")? {
                serde_json::Value::String(text) => Some(text.clone()),
                // A message that is not valid UTF-8 is an array of bytes.
                serde_json::Value::Array(bytes) => Some(
                    String::from_utf8_lossy(
                        &bytes
                            .iter()
                            .filter_map(|byte| byte.as_u64().map(|b| b as u8))
                            .collect::<Vec<_>>(),
                    )
                    .into_owned(),
                ),
                _ => None,
            }
        })
        .collect())
}

/// The domain form of a root's termination.
#[must_use]
pub fn process_termination(root: RootTermination) -> ProcessTermination {
    match root {
        RootTermination::Exited(code) => ProcessTermination::Exited { code },
        RootTermination::Signaled {
            signal,
            core_dumped,
        } => ProcessTermination::Signaled {
            signal: TerminationSignal::from_raw(signal),
            core_dumped,
        },
    }
}

/// An execution started in its session cgroup with its OOM baseline.
#[derive(Debug)]
pub struct SupervisedExecution {
    pub process: SessionContainedProcess,
    /// The baseline, or why there is none (no session cgroup, no memory
    /// controller for it).
    pub oom: Result<SessionOomCollector, String>,
}

/// Take the OOM baseline of the session cgroup, then start `cmd` in it.
/// The process-group tier has no cgroup and so no baseline.
///
/// The previous execution is confirmed gone *before* the baseline is taken:
/// a member of it OOM-killed between a baseline and a later confirmation
/// would otherwise move the counters this execution is judged by, and its
/// kill would be attributed to this execution.
///
/// # Errors
///
/// The containment controller's refusal or spawn failure.
pub fn launch_session_execution(
    container: &SessionContainer,
    cmd: Command,
) -> Result<SupervisedExecution, ContainError> {
    container.require_previous_gone()?;
    let oom = match container.cgroup_dir() {
        Some(dir) => SessionOomCollector::capture(dir).map_err(|error| error.to_string()),
        None => Err("the session has no cgroup (process-group containment)".to_string()),
    };
    let process = container.spawn_owned(cmd)?;
    Ok(SupervisedExecution { process, oom })
}

/// A launch whose root another spawner starts (the runner's PTY layer):
/// the previous execution is confirmed gone and the OOM baseline is taken,
/// and the root is still to be started with [`Self::join_target`] and then
/// adopted ([`Self::adopt`]). See
/// `ah_proc_contain::linux::SessionContainer::adopt_spawned_root`.
#[derive(Debug)]
pub struct PreparedSessionLaunch {
    oom: Result<SessionOomCollector, String>,
    join_target: std::path::PathBuf,
}

/// Confirm the previous execution of `container` gone, then take the OOM
/// baseline of its session cgroup, for a root another spawner will start
/// (the order and its reason are [`launch_session_execution`]'s).
///
/// # Errors
///
/// The controller's refusal, or [`ContainError::NotSupported`] for the
/// process-group tier, whose roots must be this controller's own children.
pub fn prepare_session_launch(
    container: &SessionContainer,
) -> Result<PreparedSessionLaunch, ContainError> {
    let Some(join_target) = container.join_target() else {
        return Err(ContainError::not_supported(
            "a root started elsewhere needs the session cgroup tier",
        ));
    };
    container.require_previous_gone()?;
    let oom = match container.cgroup_dir() {
        Some(dir) => SessionOomCollector::capture(dir).map_err(|error| error.to_string()),
        None => Err("the session has no cgroup".to_string()),
    };
    Ok(PreparedSessionLaunch { oom, join_target })
}

impl PreparedSessionLaunch {
    /// The session cgroup's `cgroup.procs`, which the root joins before it
    /// executes anything (`ah_proc_contain::session_join`).
    #[must_use]
    pub fn join_target(&self) -> &Path {
        &self.join_target
    }

    /// The baseline, or why there is none.
    pub fn oom(&self) -> &Result<SessionOomCollector, String> {
        &self.oom
    }

    /// Take over the root `pid` the other spawner started.
    ///
    /// # Errors
    ///
    /// The controller's refusal (see `adopt_spawned_root`).
    pub fn adopt(
        self,
        container: &SessionContainer,
        pid: u32,
    ) -> Result<SupervisedExecution, ContainError> {
        let process = container.adopt_spawned_root(pid)?;
        Ok(SupervisedExecution {
            process,
            oom: self.oom,
        })
    }
}

/// What a runner records of its execution's containment in its manifest
/// (Agent Session Supervision §3, "process-tree containment identity"), so
/// that a supervisor that lost its memory can tell the execution, fence it
/// and collect its OOM evidence against the baseline taken at launch.
/// Secret-free: paths, numbers and the baseline's counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionContainmentRecord {
    /// The session cgroup.
    pub cgroup: std::path::PathBuf,
    /// The root's PID and start time (`proc(5)` field 22, clock ticks since
    /// boot): its birth identity.
    pub root_pid: u32,
    pub root_start_ticks: u64,
    /// The host boot the root was started in.
    pub boot_id: String,
    /// The OOM baseline taken at launch, when there is one.
    pub oom_baseline: Option<SessionOomCollector>,
    /// Why there is none, when there is none.
    pub oom_baseline_unavailable: Option<String>,
}

/// The evidence of an execution's end, as a runner records it in its
/// manifest: the classification and what it was made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionEndRecord {
    pub observation: TerminationObservation,
    pub evidence: RecoveryEvidence,
    /// Where the kernel record was looked for, when OOM evidence was
    /// collected.
    pub kernel_log: Option<KernelLogAccess>,
    /// Why the counters could not be read again, when they could not.
    pub cgroup_read_error: Option<String>,
}

impl ExecutionEndRecord {
    fn from_parts(
        observation: TerminationObservation,
        collected: Option<CollectedOomEvidence>,
    ) -> Self {
        let evidence = classify_termination(&observation);
        Self {
            observation,
            evidence,
            kernel_log: collected.as_ref().map(|c| c.kernel_log.clone()),
            cgroup_read_error: collected.and_then(|c| c.cgroup_read_error),
        }
    }
}

impl ExecutionContainmentRecord {
    /// The end of the execution this record names, observed by a supervisor
    /// that did not see it end: `termination` is the status some other
    /// record holds, or `None` for a lost execution, and the OOM evidence is
    /// collected against the recorded baseline.
    #[must_use]
    pub fn observe_end(&self, termination: Option<ProcessTermination>) -> ExecutionEndRecord {
        let pid = Some(self.root_pid);
        let collected = self.oom_baseline.as_ref().map(|collector| collector.collect(pid));
        let observation = TerminationObservation {
            pid,
            termination,
            oom_evidence: collected.as_ref().map(|c| c.sources.clone()).unwrap_or_default(),
            panic: None,
        };
        ExecutionEndRecord::from_parts(observation, collected)
    }
}

impl SupervisedExecution {
    /// What the runner records of this execution in its manifest.
    ///
    /// # Errors
    ///
    /// The process-group tier has no session cgroup to record, and the boot
    /// id may be unreadable.
    pub fn containment_record(&self) -> Result<ExecutionContainmentRecord, String> {
        let cgroup = self
            .process
            .cgroup_dir()
            .ok_or("the execution has no session cgroup")?
            .to_path_buf();
        Ok(ExecutionContainmentRecord {
            cgroup,
            root_pid: self.process.root_pid(),
            root_start_ticks: self.process.root_start_time(),
            boot_id: boot_id().map_err(|error| format!("cannot read the boot id: {error}"))?,
            oom_baseline: self.oom.as_ref().ok().cloned(),
            oom_baseline_unavailable: self.oom.as_ref().err().cloned(),
        })
    }

    /// [`Self::observe_end`], classified, in the form the runner records.
    #[must_use]
    pub fn end_record(&self) -> ExecutionEndRecord {
        let (observation, collected) = self.observe_end();
        ExecutionEndRecord::from_parts(observation, collected)
    }

    /// What is known of the execution's end: the root's status (`None` when
    /// it has not ended or was lost) and the collected OOM evidence.
    #[must_use]
    pub fn observe_end(&self) -> (TerminationObservation, Option<CollectedOomEvidence>) {
        let pid = Some(self.process.root_pid());
        let termination = self.process.root_termination().map(process_termination);
        let collected = self.oom.as_ref().ok().map(|collector| collector.collect(pid));
        let observation = TerminationObservation {
            pid,
            termination,
            oom_evidence: collected.as_ref().map(|c| c.sources.clone()).unwrap_or_default(),
            panic: None,
        };
        (observation, collected)
    }

    /// [`Self::observe_end`] classified by `classify_termination`.
    #[must_use]
    pub fn classify_end(&self) -> (RecoveryEvidence, Option<CollectedOomEvidence>) {
        let (observation, collected) = self.observe_end();
        (classify_termination(&observation), collected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernel_oom_kill_line_names_the_cgroup_and_the_pid() {
        let line = "oom-kill:constraint=CONSTRAINT_MEMCG,nodemask=(null),cpuset=/,mems_allowed=0,\
                    oom_memcg=/user.slice/a/s,task_memcg=/user.slice/a/s,task=sh,pid=4242,uid=1012";
        assert_eq!(
            parse_oom_kill_record(line),
            Some(("/user.slice/a/s".to_string(), 4242))
        );
        assert_eq!(
            parse_oom_kill_record("Memory cgroup out of memory: Killed process 4242 (sh)"),
            None
        );
        assert_eq!(parse_oom_kill_record("oom-kill:task=sh,pid=1"), None);
    }
}
