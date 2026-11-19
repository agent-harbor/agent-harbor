// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §5, M3 verification entry
//! `test_session_supervision_oom_claim_requires_evidence`: an OOM is claimed
//! only from authoritative evidence, and the evidence's source is recorded.
//! A zero exit is neither OOM nor crash evidence and proves no recovery cause:
//! its recovery classification is not yet specified.
//!
//! Real boundaries: every termination classified here is one the operating
//! system reported for a process this test started (a `sleep` it killed with
//! `SIGKILL`, a shell that exited 137 or 1, a shell that raised `SIGSEGV`),
//! and cgroup evidence is read by the production `memory.events` reader from
//! files in a temporary directory laid out as the kernel lays out a cgroup v2
//! directory. When this host mounts cgroup v2 and delegates the memory
//! controller to the test's own cgroup, the reader also parses the kernel's
//! real `memory.events` of that cgroup.
//!
//! Not real, and why: the test cannot make the kernel OOM-kill a process
//! (that needs a memory limit on a cgroup it may not create on a shared host),
//! so the OOM-kill counters are written into the temporary `memory.events`.
//! The kernel's OOM-kill record, a systemd `oom-kill` service result, a
//! Windows Job Object memory-limit notification and a provider's statement
//! are records the classifier receives as values; their producers are the
//! production OOM evidence collection, which no milestone deliverable owns
//! yet (milestone M3, Outstanding Tasks).

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_domain_types::RecoveryCause;
use ah_domain_types::session_supervision::{
    CrashEvidence, JobObjectMemoryLimit, OomEvidenceSource, ProcessTermination, RecoveryEvidence,
    RecoveryEvidenceClass, RecoveryEvidenceRecord, TerminationObservation, TerminationSignal,
    classify_termination,
};
use ah_session_supervision::{
    CgroupOomWatch, MEMORY_EVENTS_FILE, MemoryEventsError, parse_memory_events, read_memory_events,
};

/// The unique log of one test run; failures are collected and reported with
/// the log's path and size rather than inline.
struct Log {
    path: PathBuf,
    lines: Vec<String>,
    failures: Vec<String>,
}

impl Log {
    fn new(test_name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision");
        fs::create_dir_all(&root).expect("create the test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after the epoch")
            .as_nanos();
        Self {
            path: root.join(format!("{test_name}-{}-{nonce}.log", std::process::id())),
            lines: vec![format!("test={test_name}")],
            failures: Vec::new(),
        }
    }

    fn line(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
    }

    fn check(&mut self, ok: bool, what: impl Into<String>) {
        let what = what.into();
        self.lines.push(format!("{} {what}", if ok { "ok" } else { "FAIL" }));
        if !ok {
            self.failures.push(what);
        }
    }

    fn finish(self) {
        let mut body = self.lines.join("\n");
        body.push('\n');
        fs::write(&self.path, &body).expect("write the test log");
        if !self.failures.is_empty() {
            panic!(
                "{} check(s) failed, first: {}; log {} ({} bytes)",
                self.failures.len(),
                self.failures[0],
                self.path.display(),
                body.len()
            );
        }
    }
}

/// Run `program args`, a child of this test, and return how it ended.
fn terminated(program: &str, args: &[&str]) -> ProcessTermination {
    let status = Command::new(program)
        .args(args)
        .status()
        .unwrap_or_else(|error| panic!("run {program}: {error}"));
    ProcessTermination::from_exit_status(status).expect("a reaped child has a status")
}

/// Start `sleep`, kill exactly that child with `SIGKILL`, and return its
/// pid and how the kernel reported its end.
fn killed_sleep() -> (u32, ProcessTermination) {
    let mut child = Command::new("sleep").arg("30").spawn().expect("start sleep");
    let pid = child.id();
    child.kill().expect("kill the sleep this test started");
    let status = child.wait().expect("reap the killed sleep");
    (
        pid,
        ProcessTermination::from_exit_status(status).expect("a reaped child has a status"),
    )
}

/// A cgroup v2 directory with a `memory.events` file in the kernel's layout.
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

fn observation(
    pid: Option<u32>,
    termination: ProcessTermination,
    oom_evidence: Vec<OomEvidenceSource>,
) -> TerminationObservation {
    TerminationObservation {
        pid,
        termination: Some(termination),
        oom_evidence,
        panic: None,
    }
}

/// One classification and what it must be.
fn expect(
    log: &mut Log,
    case: &str,
    evidence: &RecoveryEvidence,
    class: RecoveryEvidenceClass,
    cause: RecoveryCause,
) {
    log.line(format!(
        "{case}: {}",
        serde_json::to_string(evidence).expect("evidence serializes")
    ));
    log.check(
        evidence.class() == class,
        format!("{case}: class {:?}, expected {class:?}", evidence.class()),
    );
    log.check(
        evidence.recovery_cause() == Some(cause),
        format!(
            "{case}: cause {:?}, expected {cause:?}",
            evidence.recovery_cause()
        ),
    );
    if cause != RecoveryCause::ConfirmedOom {
        log.check(
            evidence.oom_source().is_none(),
            format!("{case}: no OOM source may be recorded"),
        );
    }
}

#[test]
fn test_session_supervision_oom_claim_requires_evidence() {
    let mut log = Log::new("test_session_supervision_oom_claim_requires_evidence");
    let cgroup = tempfile::tempdir().expect("create a cgroup-shaped directory");
    let cgroup_dir = cgroup.path().join("agent-harbor.slice/session-1.scope");
    fs::create_dir_all(&cgroup_dir).expect("create the session cgroup directory");

    // The real terminations this test's own children reported.
    let (pid, sigkill) = killed_sleep();
    log.line(format!("killed sleep pid={pid}: {sigkill:?}"));
    log.check(
        sigkill
            == ProcessTermination::Signaled {
                signal: TerminationSignal::Kill,
                core_dumped: false,
            },
        "the kernel reports the killed child as ended by SIGKILL",
    );
    let exit_137 = terminated("sh", &["-c", "exit 137"]);
    log.check(
        exit_137 == ProcessTermination::Exited { code: 137 },
        format!("sh exit 137 reported as {exit_137:?}"),
    );
    let exit_1 = terminated("sh", &["-c", "exit 1"]);
    let segv = terminated("sh", &["-c", "kill -SEGV $$"]);
    log.line(format!("sh raising SIGSEGV: {segv:?}"));
    let exit_0 = terminated("sh", &["-c", "exit 0"]);

    // --- SIGKILL / 137 without kernel evidence: generic termination -------
    write_memory_events(&cgroup_dir, 0, 0, 0);
    let watch = CgroupOomWatch::capture(&cgroup_dir).expect("read the baseline counters");
    let unchanged = watch.evidence().expect("read the counters again");
    for (case, termination, oom_evidence) in [
        ("SIGKILL without evidence", sigkill, vec![]),
        ("exit 137 without evidence", exit_137, vec![]),
        (
            "SIGKILL with unchanged cgroup counters",
            sigkill,
            vec![unchanged.clone()],
        ),
        (
            "SIGKILL with a systemd result that is not oom-kill",
            sigkill,
            vec![OomEvidenceSource::SystemdServiceResult {
                unit: "ah-session-1.scope".to_string(),
                result: "signal".to_string(),
            }],
        ),
        (
            "SIGKILL with a kernel record of another pid",
            sigkill,
            vec![OomEvidenceSource::KernelOomKill {
                victim_pid: pid.wrapping_add(1),
                boot_id: "boot-a".to_string(),
                record: "Out of memory: Killed process".to_string(),
            }],
        ),
    ] {
        let evidence = classify_termination(&observation(Some(pid), termination, oom_evidence));
        expect(
            &mut log,
            case,
            &evidence,
            RecoveryEvidenceClass::VanishedProcess,
            RecoveryCause::UnexpectedTermination,
        );
    }

    // `memory.max` reached (`oom`) without a kill is not an OOM kill.
    write_memory_events(&cgroup_dir, 0, 0, 0);
    let watch = CgroupOomWatch::capture(&cgroup_dir).expect("baseline");
    write_memory_events(&cgroup_dir, 4, 0, 0);
    let pressure_only = watch.evidence().expect("after");
    expect(
        &mut log,
        "SIGKILL after memory.max without an oom_kill",
        &classify_termination(&observation(Some(pid), sigkill, vec![pressure_only])),
        RecoveryEvidenceClass::VanishedProcess,
        RecoveryCause::UnexpectedTermination,
    );

    // --- cgroup evidence proves OOM and records its source ----------------
    write_memory_events(&cgroup_dir, 0, 2, 0);
    let watch = CgroupOomWatch::capture(&cgroup_dir).expect("baseline");
    log.check(
        watch.baseline().oom_kill == 2,
        "the baseline holds the counter before the execution",
    );
    write_memory_events(&cgroup_dir, 1, 3, 0);
    let oom_kill = watch.evidence().expect("after");
    let expected_cgroup = OomEvidenceSource::CgroupMemoryEvents {
        cgroup: cgroup_dir.display().to_string(),
        oom_kill_before: 2,
        oom_kill_after: 3,
        oom_group_kill_before: 0,
        oom_group_kill_after: 0,
    };
    log.check(
        oom_kill == expected_cgroup,
        format!("cgroup evidence {oom_kill:?}"),
    );
    let mut confirmed = 0;
    for (case, termination) in [("SIGKILL", sigkill), ("exit 137", exit_137)] {
        let case = format!("{case} with an oom_kill increase");
        let evidence =
            classify_termination(&observation(Some(pid), termination, vec![oom_kill.clone()]));
        expect(
            &mut log,
            &case,
            &evidence,
            RecoveryEvidenceClass::ConfirmedOom,
            RecoveryCause::ConfirmedOom,
        );
        log.check(
            evidence.oom_source() == Some(&expected_cgroup),
            format!("{case}: the recorded source is the cgroup reading"),
        );
        if evidence.recovery_cause() == Some(RecoveryCause::ConfirmedOom) {
            confirmed += 1;
        }
    }
    // An OOM kill of some other process of the subtree does not explain an
    // agent that exited by itself: it is the crash its exit status shows.
    let evidence = classify_termination(&observation(Some(pid), exit_1, vec![oom_kill.clone()]));
    expect(
        &mut log,
        "exit 1 with an oom_kill increase",
        &evidence,
        RecoveryEvidenceClass::Crash,
        RecoveryCause::AgentCrash,
    );
    // A group kill takes the whole cgroup, the execution included.
    write_memory_events(&cgroup_dir, 0, 0, 0);
    let watch = CgroupOomWatch::capture(&cgroup_dir).expect("baseline");
    write_memory_events(&cgroup_dir, 1, 0, 1);
    let group_kill = watch.evidence().expect("after");
    let evidence = classify_termination(&observation(Some(pid), exit_1, vec![group_kill.clone()]));
    expect(
        &mut log,
        "oom_group_kill increase",
        &evidence,
        RecoveryEvidenceClass::ConfirmedOom,
        RecoveryCause::ConfirmedOom,
    );
    if evidence.oom_source() == Some(&group_kill) {
        confirmed += 1;
    }

    // --- every other authoritative source, each recorded as itself --------
    let sources = [
        OomEvidenceSource::KernelOomKill {
            victim_pid: pid,
            boot_id: "boot-a".to_string(),
            record: format!("oom-kill:task_memcg=/session-1.scope,pid={pid}"),
        },
        OomEvidenceSource::SystemdServiceResult {
            unit: "ah-session-1.service".to_string(),
            result: "oom-kill".to_string(),
        },
        OomEvidenceSource::WindowsJobObject {
            job: "ah-session-1".to_string(),
            limit: JobObjectMemoryLimit::JobMemoryLimit,
        },
        OomEvidenceSource::WindowsJobObject {
            job: "ah-session-1".to_string(),
            limit: JobObjectMemoryLimit::ProcessMemoryLimit,
        },
        OomEvidenceSource::Provider {
            provider: "cloud-codex".to_string(),
            remote_identity: "job-1".to_string(),
            provider_reason: "out_of_memory".to_string(),
        },
    ];
    for source in &sources {
        let case = format!("{source:?}");
        let evidence = classify_termination(&observation(Some(pid), sigkill, vec![source.clone()]));
        expect(
            &mut log,
            &case,
            &evidence,
            RecoveryEvidenceClass::ConfirmedOom,
            RecoveryCause::ConfirmedOom,
        );
        log.check(
            evidence.oom_source() == Some(source),
            format!("{case}: source recorded"),
        );
        if evidence.oom_source() == Some(source) {
            confirmed += 1;
        }
    }
    // Vacuity guard: every authoritative arm above selected OOM policy.
    log.check(
        confirmed == 3 + sources.len(),
        format!(
            "{confirmed} confirmed OOM classifications, expected {}",
            3 + sources.len()
        ),
    );

    // --- crashes are crashes, a clean exit is no OOM and no completion -----
    expect(
        &mut log,
        "sh raising SIGSEGV",
        &classify_termination(&observation(Some(pid), segv, vec![])),
        RecoveryEvidenceClass::Crash,
        RecoveryCause::AgentCrash,
    );
    expect(
        &mut log,
        "exit 139 (128 + SIGSEGV)",
        &classify_termination(&observation(
            None,
            ProcessTermination::Exited { code: 139 },
            vec![],
        )),
        RecoveryEvidenceClass::Crash,
        RecoveryCause::AgentCrash,
    );
    let abnormal = classify_termination(&observation(None, exit_1, vec![]));
    log.check(
        matches!(
            abnormal.record(),
            RecoveryEvidenceRecord::Crash {
                crash: CrashEvidence::AbnormalExit { code: 1 }
            }
        ),
        "exit 1 is an abnormal process result",
    );
    // Exit 0 is neither OOM nor crash evidence, not even with an `oom_kill`
    // increase in its cgroup (a tool the agent ran may have been the victim),
    // and it proves no recovery cause: how a zero exit without proof is
    // recovered is an open decision of the specification (M3 Outstanding
    // Tasks), so it is its own class, not a §5 row.
    log.check(
        exit_0 == ProcessTermination::Exited { code: 0 },
        format!("sh exit 0 reported as {exit_0:?}"),
    );
    for (case, oom_evidence) in [
        ("exit 0", vec![]),
        ("exit 0 with an oom_kill increase", vec![oom_kill.clone()]),
    ] {
        let zero = classify_termination(&observation(Some(pid), exit_0, oom_evidence));
        log.line(format!(
            "{case}: {}",
            serde_json::to_string(&zero).expect("evidence serializes")
        ));
        log.check(
            zero.class() == RecoveryEvidenceClass::ZeroExitWithoutProof
                && zero.record()
                    == &RecoveryEvidenceRecord::ZeroExitWithoutProof {
                        termination: ProcessTermination::Exited { code: 0 },
                    },
            format!(
                "{case}: class {:?}, expected ZeroExitWithoutProof",
                zero.class()
            ),
        );
        log.check(
            zero.recovery_cause().is_none(),
            format!("{case}: cause {:?}, expected none", zero.recovery_cause()),
        );
        log.check(
            zero.oom_source().is_none()
                && !matches!(
                    zero.class(),
                    RecoveryEvidenceClass::ConfirmedOom | RecoveryEvidenceClass::Crash
                ),
            format!("{case}: neither OOM nor crash evidence"),
        );
        log.check(
            !zero.class().is_terminal_candidate(),
            format!("{case}: not a terminal candidate"),
        );
    }
    log.check(
        RecoveryEvidence::new(RecoveryEvidenceRecord::ZeroExitWithoutProof {
            termination: exit_1,
        })
        .is_err(),
        "a zero-exit record of a non-zero status is refused",
    );

    // --- a restored record cannot claim OOM without the evidence ----------
    let roundtrip: RecoveryEvidence = serde_json::from_str(
        &serde_json::to_string(&classify_termination(&observation(
            Some(pid),
            sigkill,
            vec![oom_kill.clone()],
        )))
        .expect("serialize"),
    )
    .expect("a confirmed OOM with its source deserializes");
    log.check(
        roundtrip.oom_source() == Some(&expected_cgroup),
        "the source survives a round trip",
    );
    let forged = serde_json::json!({
        "class": "confirmed_oom",
        "source": {
            "source": "cgroup_memory_events",
            "cgroup": cgroup_dir.display().to_string(),
            "oom_kill_before": 3,
            "oom_kill_after": 3,
            "oom_group_kill_before": 0,
            "oom_group_kill_after": 0
        },
        "pid": pid,
        "termination": {"kind": "signaled", "signal": {"name": "kill"}, "core_dumped": false}
    });
    log.check(
        serde_json::from_value::<RecoveryEvidence>(forged).is_err(),
        "a stored OOM whose counters did not move is refused",
    );
    let forged_exit = serde_json::json!({
        "class": "confirmed_oom",
        "source": {"source": "systemd_service_result", "unit": "u", "result": "exit-code"},
        "pid": null,
        "termination": {"kind": "exited", "code": 137}
    });
    log.check(
        serde_json::from_value::<RecoveryEvidence>(forged_exit).is_err(),
        "a stored OOM from a non-OOM service result is refused",
    );

    // --- the reader refuses what is not a memory controller's file --------
    log.check(
        matches!(
            parse_memory_events("low 0\nhigh 0\nmax 0\noom 0\n"),
            Err(MemoryEventsError::MissingKey("oom_kill"))
        ),
        "a file without oom_kill is refused",
    );
    log.check(
        matches!(
            parse_memory_events("oom 0\noom_kill x\n"),
            Err(MemoryEventsError::Malformed { .. })
        ),
        "a malformed counter is refused",
    );
    log.check(
        parse_memory_events("oom 1\noom_kill 2\n")
            .map(|events| events.oom_group_kill)
            .ok()
            == Some(0),
        "a kernel without oom_group_kill reads it as zero",
    );
    log.check(
        matches!(
            read_memory_events(&cgroup.path().join("missing")),
            Err(MemoryEventsError::Io { .. })
        ),
        "a missing cgroup is an I/O error, not an empty reading",
    );
    // --- the kernel's own file, where this host has one ----------------
    #[cfg(target_os = "linux")]
    {
        // The cgroup a process runs in is found by the containment crate's
        // `/proc/<pid>/cgroup` reader, the one production code uses.
        let own = ah_proc_contain::linux::own_cgroup_dir()
            .filter(|dir| dir.join(MEMORY_EVENTS_FILE).is_file());
        match own {
            Some(dir) => {
                let real = read_memory_events(&dir);
                log.line(format!(
                    "kernel memory.events of {}: {real:?}",
                    dir.display()
                ));
                log.check(real.is_ok(), "the kernel's own memory.events parses");
            }
            None => log.line(
                "this host delegates no memory controller to the test's cgroup; the kernel's \
                 own file was not read (the temporary layout above is the evidence)",
            ),
        }
    }

    log.finish();
}
