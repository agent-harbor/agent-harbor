// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §5 ("Recovery classification and continuation
//! input": the OOM row, its rule that only evidence attributed to the
//! execution counts, and its Implementation paragraph), with §3.4 and §9.2:
//! the OOM evidence a supervisor that lost its memory collects for an
//! execution from what the runner recorded in its manifest, the session
//! cgroup and the OOM baseline taken at launch
//! (`ExecutionContainmentRecord::observe_end` against the recorded
//! `SessionOomCollector`).
//!
//! 1. **Unchanged counters.** The counters are read again and recorded, and
//!    the kernel's `oom-kill:` record is looked for "only when a counter
//!    moved" (§5, Implementation). Counters that an earlier execution of the
//!    same session cgroup left non-zero, and that did not move since this
//!    execution's baseline, leave the kernel log unconsulted, and a SIGKILL
//!    from outside stays the generic unexpected termination.
//! 2. **Another boot.** A baseline taken in another boot is never matched
//!    against this boot's kernel log ("A host boot change is durable evidence
//!    of restart, not of OOM"; §9.2: the boot identity tells a host restart
//!    from a daemon restart). The collection says why the log was not used,
//!    and no kernel record becomes evidence, although the counters at the
//!    recorded path moved.
//!
//! Real boundaries: the manifest's execution is read by the supervisor's
//! production reader (`runner_stop::recorded_execution_of`), the counters by
//! the production `memory.events` reader, and the termination of case 1 is
//! the one the operating system reported for a process this test started
//! and killed.
//!
//! Not real, and why: the session cgroup is a temporary directory laid out
//! as the kernel lays out a cgroup v2 directory, because this test may not
//! create a cgroup or make the kernel OOM-kill a process on a shared host
//! (`session_supervision_oom_collection.rs` does both where a delegated
//! systemd scope exists). The baseline is written into the manifest as the
//! runner serializes it (`containment.execution.oom_baseline`), since only a
//! directory under the cgroup v2 mount yields one through
//! `SessionOomCollector::capture`. On its passing path neither test reads
//! `/dev/kmsg` or the journal.
//!
//! Each test writes its own log under
//! `target/test-logs/ah-session-supervision/oom-evidence-contracts/`; a
//! failure names the file and its size.

#![cfg(target_os = "linux")]

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_domain_types::RecoveryCause;
use ah_domain_types::session_supervision::{
    OomEvidenceSource, ProcessTermination, RecoveryEvidenceClass, TerminationSignal,
};
use ah_session_supervision::runner_stop::recorded_execution_of;
use ah_session_supervision::session_oom::{ExecutionContainmentRecord, KernelLogAccess};
use ah_session_supervision::{CgroupOomWatch, MEMORY_EVENTS_FILE};

/// A boot id no host has: the nil UUID (the kernel's boot id is a random
/// version 4 UUID).
const ANOTHER_BOOT: &str = "00000000-0000-0000-0000-000000000000";

/// The session cgroup as the kernel's `oom-kill:` record names it
/// (`task_memcg=`, the path under the cgroup v2 mount). No cgroup of this
/// host has this path, so no kernel record can name it.
const CGROUP_RELATIVE: &str = "/ah-oom-evidence-contracts.slice/ah-runner-s1-7/session";

/// The root PID of a lost execution recorded in another boot. Collecting
/// its evidence never reads `/proc` for it.
const LOST_ROOT_PID: u32 = 4_000_000;

/// The unique log of one test run: each test records what it observed here,
/// and a failure names the file and its size instead of printing it.
struct TestLog(PathBuf);

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision/oom-evidence-contracts");
        fs::create_dir_all(&directory).expect("create test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        fs::write(&path, format!("test={name}\n")).expect("create test log");
        Self(path)
    }

    fn record(&self, message: impl AsRef<str>) {
        let mut file = OpenOptions::new().append(true).open(&self.0).expect("open test log");
        writeln!(file, "{}", message.as_ref()).expect("append test log");
    }

    fn hint(&self) -> String {
        let size = fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.0.display())
    }

    /// Record the outcome; with failures, record each and fail naming the
    /// log.
    fn finish(&self, failures: &[String]) {
        if failures.is_empty() {
            self.record("status=passed");
            return;
        }
        for failure in failures {
            self.record(format!("FAIL: {failure}"));
        }
        panic!(
            "{} failure(s), first: {}; {}",
            failures.len(),
            failures[0],
            self.hint()
        );
    }
}

/// This host's boot id (`/proc/sys/kernel/random/boot_id`), as a runner
/// records it.
fn this_boot() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .expect("read this host's boot id")
        .trim()
        .to_string()
}

/// The start time of `pid` (`proc(5)` field 22, clock ticks since boot), as
/// a runner records its execution's root.
fn start_ticks(pid: u32) -> u64 {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).expect("read the root's stat");
    let (_, fields) = stat.rsplit_once(')').expect("a stat line");
    // The fields after the command name start with field 3 (the state).
    fields
        .split_whitespace()
        .nth(19)
        .and_then(|ticks| ticks.parse().ok())
        .expect("the root's start time")
}

/// A session cgroup beside the runner's leaf in its subtree
/// (`ah-runner-<session>-<pid>/session`), laid out as the kernel lays out a
/// cgroup v2 directory as far as the OOM evidence reads it.
fn session_cgroup(root: &Path) -> PathBuf {
    let dir = root.join("ah-runner-s1-7").join("session");
    fs::create_dir_all(&dir).expect("create the session cgroup directory");
    dir
}

/// Write `dir`'s `memory.events` in the kernel's layout.
fn write_memory_events(dir: &Path, oom: u64, oom_kill: u64, oom_group_kill: u64) {
    fs::write(
        dir.join(MEMORY_EVENTS_FILE),
        format!(
            "low 0\nhigh 0\nmax {oom}\noom {oom}\noom_kill {oom_kill}\noom_group_kill \
             {oom_group_kill}\n"
        ),
    )
    .expect("write memory.events");
}

/// The execution a runner records in its manifest once its agent runs
/// (`containment.execution`, as `crates/ah-tui/src/record/session_containment.rs`
/// writes it), with the OOM baseline of `cgroup` taken now and serialized as
/// the runner serializes a `SessionOomCollector`, read back by the
/// supervisor's reader of a runner manifest.
fn recorded_execution(
    cgroup: &Path,
    root_pid: u32,
    root_start_ticks: u64,
    boot_id: &str,
) -> ExecutionContainmentRecord {
    let watch = CgroupOomWatch::capture(cgroup).expect("read the baseline counters");
    let containment = serde_json::json!({
        "status": "running",
        "execution": {
            "cgroup": cgroup,
            "root_pid": root_pid,
            "root_start_ticks": root_start_ticks,
            "boot_id": boot_id,
            "oom_baseline": {
                "watch": watch,
                "cgroup_relative": CGROUP_RELATIVE,
                "boot_id": boot_id,
                // Where a kernel-log search starts; read only once a counter
                // moved, for a baseline of this boot.
                "monotonic_us": 0,
                "realtime_us": 0,
            },
            "oom_baseline_unavailable": null,
        },
    });
    recorded_execution_of(Some(&containment))
        .expect("the manifest's execution is well-formed")
        .expect("the manifest records an execution")
}

/// Counters that did not move since this execution's baseline leave the
/// kernel log unconsulted, even where an earlier execution of the same
/// session cgroup was OOM-killed (non-zero baseline), and a SIGKILL from
/// outside stays the generic unexpected termination.
///
/// Spec: §5, Implementation ("reads it again when the execution ends or is
/// lost, and, only when a counter moved, reads the kernel's `oom-kill:`
/// record"); `session_oom` module docs (the evidence is the delta from the
/// baseline of this execution, never an absolute value);
/// `KernelLogAccess::NotConsulted`.
///
/// Kills `session_oom.rs:209:28: replace > with >= in
/// SessionOomCollector::collect`: with `>=` an `oom_kill` equal to its
/// baseline reads as moved, so the collection looks for the kernel record
/// and reports where it looked (`DevKmsg` or `Journal` after the
/// `KERNEL_RECORD_WAIT` of 3 s, or `Unavailable`) instead of `NotConsulted`.
/// The equal, non-zero `oom_group_kill` also kills `>` to `>=` and to `==`
/// at 209:72. On the code as written neither counter exceeds its baseline,
/// so no kernel log is read.
#[test]
fn test_session_supervision_unchanged_oom_counters_do_not_consult_the_kernel_log() {
    let log = TestLog::new(
        "test_session_supervision_unchanged_oom_counters_do_not_consult_the_kernel_log",
    );
    let root = tempfile::tempdir().expect("create a cgroup-shaped directory");
    let cgroup = session_cgroup(root.path());
    // An earlier execution of this session cgroup was OOM-killed: this
    // execution's baseline is not zero.
    write_memory_events(&cgroup, 3, 2, 1);

    // The execution's root: a `sleep` this test starts, records as the
    // runner does, and kills with SIGKILL from outside.
    let mut execution_root = Command::new("sleep").arg("30").spawn().expect("start sleep");
    let pid = execution_root.id();
    let record = recorded_execution(&cgroup, pid, start_ticks(pid), &this_boot());
    execution_root.kill().expect("SIGKILL the sleep this test started");
    let status = execution_root.wait().expect("reap the killed sleep");
    let termination =
        ProcessTermination::from_exit_status(status).expect("a reaped child has a status");

    let end = record.observe_end(Some(termination));
    log.record(format!("record: {record:?}"));
    log.record(format!("end: {end:?}"));

    let mut failures = Vec::new();
    let sigkill = ProcessTermination::Signaled {
        signal: TerminationSignal::Kill,
        core_dumped: false,
    };
    if termination != sigkill {
        failures.push(format!("the kernel reported {termination:?}, not SIGKILL"));
    }
    let unchanged = OomEvidenceSource::CgroupMemoryEvents {
        cgroup: cgroup.display().to_string(),
        oom_kill_before: 2,
        oom_kill_after: 2,
        oom_group_kill_before: 1,
        oom_group_kill_after: 1,
    };
    if end.observation.oom_evidence != [unchanged] {
        failures.push(format!(
            "the evidence is not the unchanged reading alone: {:?}",
            end.observation.oom_evidence
        ));
    }
    if end.cgroup_read_error.is_some() {
        failures.push(format!(
            "the counters were not read again: {:?}",
            end.cgroup_read_error
        ));
    }
    if end.kernel_log != Some(KernelLogAccess::NotConsulted) {
        failures.push(format!(
            "the kernel log was consulted although no counter moved: {:?}",
            end.kernel_log
        ));
    }
    if end.evidence.class() != RecoveryEvidenceClass::VanishedProcess
        || end.evidence.recovery_cause() != Some(RecoveryCause::UnexpectedTermination)
        || end.evidence.oom_source().is_some()
    {
        failures.push(format!(
            "SIGKILL with unchanged counters classified {:?} / {:?}, source {:?}",
            end.evidence.class(),
            end.evidence.recovery_cause(),
            end.evidence.oom_source()
        ));
    }
    log.finish(&failures);
}

/// A baseline taken in another boot is never matched against this boot's
/// kernel log: once a counter at the recorded path moved, the collection
/// reports the log unavailable because the host rebooted, takes no kernel
/// record as evidence, and claims no OOM for the lost execution.
///
/// Spec: §5 ("A host boot change is durable evidence of restart, not of
/// OOM"; only evidence attributed to the execution counts); §9.2 (the boot
/// identity tells a host restart from a daemon restart); `session_oom`
/// module docs (the kernel record is accepted only for this session cgroup
/// and only after the launch).
///
/// Kills `session_oom.rs:223:28: replace == with != in
/// SessionOomCollector::kernel_records`: with `!=` the boot check is
/// inverted, so a baseline of another boot reads this boot's `/dev/kmsg` or
/// journal (`DevKmsg` or `Journal` after the `KERNEL_RECORD_WAIT` of 3 s, or,
/// where neither can be read, `Unavailable` with the logs' own errors)
/// instead of being refused for the reboot. On the code as written the boot
/// ids differ, so no kernel log is read.
#[test]
fn test_session_supervision_oom_baseline_of_another_boot_takes_no_kernel_record() {
    let log = TestLog::new(
        "test_session_supervision_oom_baseline_of_another_boot_takes_no_kernel_record",
    );
    let current = this_boot();
    let root = tempfile::tempdir().expect("create a cgroup-shaped directory");
    let cgroup = session_cgroup(root.path());
    write_memory_events(&cgroup, 0, 0, 0);
    // The runner recorded this execution, and took its baseline, in another
    // boot; the execution was lost with that boot.
    let record = recorded_execution(&cgroup, LOST_ROOT_PID, 1, ANOTHER_BOOT);
    // In this boot a process at the recorded path was OOM-killed: a counter
    // moved, so the kernel record is a candidate source.
    write_memory_events(&cgroup, 1, 1, 0);

    let end = record.observe_end(None);
    log.record(format!("this boot: {current}"));
    log.record(format!("record: {record:?}"));
    log.record(format!("end: {end:?}"));

    let mut failures = Vec::new();
    if current == ANOTHER_BOOT {
        failures.push("this host's boot id is the test's other boot".to_string());
    }
    // Vacuity guard: the counters moved, so only the boot keeps the kernel
    // log out; and no kernel record joined the evidence.
    let moved = OomEvidenceSource::CgroupMemoryEvents {
        cgroup: cgroup.display().to_string(),
        oom_kill_before: 0,
        oom_kill_after: 1,
        oom_group_kill_before: 0,
        oom_group_kill_after: 0,
    };
    if end.observation.oom_evidence != [moved] {
        failures.push(format!(
            "the evidence is not the moved reading alone: {:?}",
            end.observation.oom_evidence
        ));
    }
    match &end.kernel_log {
        Some(KernelLogAccess::Unavailable { reason }) if reason.contains("rebooted") => {}
        other => failures.push(format!(
            "this boot's kernel log was not refused for a baseline of another boot: {other:?}"
        )),
    }
    if end.evidence.class() != RecoveryEvidenceClass::VanishedProcess
        || end.evidence.oom_source().is_some()
    {
        failures.push(format!(
            "a lost execution of another boot classified {:?}, source {:?}",
            end.evidence.class(),
            end.evidence.oom_source()
        ));
    }
    log.finish(&failures);
}
