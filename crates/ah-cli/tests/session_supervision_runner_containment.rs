// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §5 and milestone M4 (deliverable 12, with
//! deliverable 5's containment): the real runner, `ah agent record`, creates
//! the session cgroup its agent runs in, records the OOM baseline and the
//! execution's identity in its manifest before and after the agent starts,
//! and, when the agent ends, records the classified end with its evidence.
//!
//! Nothing is mocked: the runner is the built `ah`, started as the process
//! of a transient systemd user scope with `Delegate=yes` and a memory limit
//! (`MemoryMax=400M`, no swap), as `specs/Live-Upgrades.md` § Who starts the
//! runner starts it in its own unit. The agents are real `sh` processes; the
//! OOM kill is the kernel's. Every process the test kills is in that scope:
//! the runner kills its own session cgroup, and the test signals only the
//! runner it started and writes only the recorded session cgroup's
//! `cgroup.kill`. The test fails with the remedy when no delegated user scope
//! can be had.
//!
//! Cases:
//!
//! 1. **OOM.** An agent that grows past the scope's limit is killed by the
//!    kernel. The manifest says `ended`, the end is `ConfirmedOom` from the
//!    session cgroup's counters (0 to at least 1), the session cgroup was
//!    retired and removed.
//! 2. **Kill from outside.** An agent that `SIGKILL`s itself: the generic
//!    unexpected termination, counters unchanged.
//! 3. **Lost runner.** While a sleeping agent runs, the manifest already
//!    holds the baseline and the root's identity, which names a process in
//!    the session cgroup. The runner is then `SIGKILL`ed (its agent ends
//!    with it: the PTY hangs up); a supervisor that has only the manifest
//!    observes the lost execution from it
//!    (`ExecutionContainmentRecord::observe_end`): no status and no OOM; the
//!    counters are unchanged from the recorded baseline, or unreadable once
//!    the manager has removed the ended unit's cgroup; and it fences what is
//!    left through the recorded session cgroup.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_domain_types::RecoveryCause;
use ah_domain_types::session_supervision::{OomEvidenceSource, RecoveryEvidenceClass};
use ah_proc_contain::contract::TestLog;
use ah_session_supervision::session_oom::{ExecutionContainmentRecord, ExecutionEndRecord};

const NAME: &str = "test_session_supervision_runner_session_cgroup_collects_oom_evidence";

/// A child process that is killed and reaped when dropped (the runner and
/// its scope wrapper).
struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    root: tempfile::TempDir,
    ah: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("scratch root");
        for dir in [
            "home",
            "ah-home",
            "run",
            "recordings",
            "state",
            "data",
            "config",
            "cache",
        ] {
            std::fs::create_dir_all(root.path().join(dir)).expect("scratch dir");
        }
        Self {
            root,
            ah: assert_cmd::cargo::cargo_bin!("ah").to_path_buf(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// `ah agent record` for `session`, as the process of its own delegated
    /// scope, running `script` as its agent.
    fn runner(&self, session: &str, script: &str, log: &mut TestLog) -> (Owned, PathBuf) {
        let manifest = self.path(&format!("{session}.json"));
        // The script goes through a file: the runner expands `$NAME` in the
        // command line it is given.
        let script_file = self.path(&format!("{session}.sh"));
        std::fs::write(&script_file, script).expect("agent script");
        let mut command = Command::new("systemd-run");
        command.args([
            "--user",
            "--scope",
            "--quiet",
            "-p",
            "Delegate=yes",
            "-p",
            "MemoryMax=400M",
            "-p",
            "MemorySwapMax=0",
            "-p",
            "TasksMax=512",
            "--",
        ]);
        command
            .arg(&self.ah)
            .args(["agent", "record", "--headless", "--session-id", session])
            .arg("--runner-manifest")
            .arg(&manifest)
            .arg("--out-file")
            .arg(self.path(&format!("{session}.ahr")))
            .arg("--")
            .arg("sh")
            .arg(&script_file);
        for (key, dir) in [
            ("HOME", "home"),
            ("AH_HOME", "ah-home"),
            // Not XDG_RUNTIME_DIR: systemd-run and the runner's
            // `systemctl --user` reach the user manager through it.
            ("AH_SOCKET_DIR", "run"),
            ("AH_RECORDINGS_DIR", "recordings"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
        ] {
            command.env(key, self.path(dir));
        }
        for key in [
            "AH_BIN",
            "AH_RUNTIME_ROOT",
            "AH_TASK_MANAGER_SOCKET",
            "AH_DAEMON_CONTROL_SOCK",
            "AH_SESSION_ID",
            "AH_AGENT_FILE",
        ] {
            command.env_remove(key);
        }
        command
            .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
            .env("AH_LOG_FILE", self.path(&format!("{session}.log")))
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(self.path(&format!("{session}.stdout"))).expect("stdout"))
            .stderr(
                std::fs::File::create(self.path(&format!("{session}.stderr"))).expect("stderr"),
            );
        log.record(format!("runner: {command:?}"));
        let child = command.spawn().unwrap_or_else(|error| {
            panic!(
                "cannot run systemd-run ({error}): this test needs a systemd user manager that \
                 delegates scopes (`systemctl --user status`)"
            )
        });
        (Owned(child), manifest)
    }
}

fn read_containment(manifest: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read(manifest).ok()?;
    let manifest: serde_json::Value = serde_json::from_slice(&text).ok()?;
    manifest.get("containment").cloned()
}

fn wait_status(manifest: &Path, wanted: &str, timeout: Duration) -> Option<serde_json::Value> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(containment) = read_containment(manifest) {
            if containment["status"] == wanted {
                return Some(containment);
            }
        }
        if Instant::now() >= deadline {
            return read_containment(manifest);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_exit(runner: &mut Owned, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(Some(status)) = runner.0.try_wait() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The runner's stderr and the tail of its log, into the test log: the
/// scratch root goes when the test ends.
fn record_runner_output(fixture: &Fixture, log: &mut TestLog, session: &str) {
    for suffix in ["stderr", "stdout", "log"] {
        let text = std::fs::read_to_string(fixture.path(&format!("{session}.{suffix}")))
            .unwrap_or_default();
        let tail: Vec<&str> = text.lines().rev().take(60).collect();
        log.record(format!(
            "--- {session}.{suffix} (last {} lines) ---\n{}",
            tail.len(),
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        ));
    }
}

fn counters(source: &OomEvidenceSource) -> Option<(u64, u64)> {
    match source {
        OomEvidenceSource::CgroupMemoryEvents {
            oom_kill_before,
            oom_kill_after,
            ..
        } => Some((*oom_kill_before, *oom_kill_after)),
        _ => None,
    }
}

fn cgroup_counters(end: &ExecutionEndRecord) -> Option<(u64, u64)> {
    end.observation.oom_evidence.iter().find_map(counters)
}

/// Cases 1 and 2: the runner ends by itself; its manifest holds the end.
fn ended_case(
    fixture: &Fixture,
    log: &mut TestLog,
    failures: &mut Vec<String>,
    session: &str,
    script: &str,
) -> Option<ExecutionEndRecord> {
    let (mut runner, manifest) = fixture.runner(session, script, log);
    let exit = wait_exit(&mut runner, Duration::from_secs(180));
    log.record(format!("{session}: runner exit {exit:?}"));
    record_runner_output(fixture, log, session);
    let Some(containment) = read_containment(&manifest) else {
        failures.push(format!(
            "{session}: no containment in the manifest {} (runner log {})",
            manifest.display(),
            fixture.path(&format!("{session}.log")).display()
        ));
        return None;
    };
    log.record(format!("{session}: containment {containment:#}"));
    if containment["status"] != "ended" {
        failures.push(format!(
            "{session}: status {:?}, not ended",
            containment["status"]
        ));
        return None;
    }
    let execution: Option<ExecutionContainmentRecord> =
        serde_json::from_value(containment["execution"].clone()).ok();
    match &execution {
        Some(execution) if execution.root_pid > 1 && execution.oom_baseline.is_some() => {
            if !execution.cgroup.ends_with("session") {
                failures.push(format!("{session}: session cgroup {:?}", execution.cgroup));
            }
            if execution.cgroup.exists() {
                failures.push(format!("{session}: the session cgroup was not removed"));
            }
        }
        other => failures.push(format!("{session}: execution record {other:?}")),
    }
    if containment["retired"] != true || containment["removed"] != true {
        failures.push(format!(
            "{session}: retired {:?} removed {:?}",
            containment["retired"], containment["removed"]
        ));
    }
    match serde_json::from_value::<ExecutionEndRecord>(containment["end"].clone()) {
        Ok(end) => Some(end),
        Err(error) => {
            failures.push(format!("{session}: the end record does not parse: {error}"));
            None
        }
    }
}

#[test]
fn test_session_supervision_runner_session_cgroup_collects_oom_evidence() {
    let mut log = TestLog::new(NAME).expect("test log");
    let fixture = Fixture::new();
    let mut failures = Vec::new();

    // 1. A real kernel OOM kill of the agent.
    if let Some(end) = ended_case(
        &fixture,
        &mut log,
        &mut failures,
        "m4p2-oom",
        r#"x=$(head -c 1000000000 /dev/zero | tr '\0' a); echo "${#x}""#,
    ) {
        log.record(format!(
            "oom: {:?} {:?}",
            end.evidence.class(),
            end.evidence.oom_source()
        ));
        if end.evidence.recovery_cause() != Some(RecoveryCause::ConfirmedOom) {
            failures.push(format!(
                "oom: classified {:?} / {:?}",
                end.evidence.class(),
                end.evidence.recovery_cause()
            ));
        }
        match end.evidence.oom_source().and_then(counters) {
            Some((0, after)) if after >= 1 => {}
            other => failures.push(format!(
                "oom: the source is not the counters 0 -> n: {other:?}"
            )),
        }
    }

    // 2. SIGKILL, no OOM.
    if let Some(end) = ended_case(&fixture, &mut log, &mut failures, "m4p2-kill", "kill -9 $$") {
        log.record(format!(
            "kill: {:?} counters {:?}",
            end.evidence.class(),
            cgroup_counters(&end)
        ));
        if end.evidence.recovery_cause() != Some(RecoveryCause::UnexpectedTermination)
            || end.evidence.oom_source().is_some()
        {
            failures.push(format!(
                "kill: classified {:?} / {:?}",
                end.evidence.class(),
                end.evidence.recovery_cause()
            ));
        }
        match cgroup_counters(&end) {
            Some((before, after)) if before == after => {}
            other => failures.push(format!("kill: counters moved or missing: {other:?}")),
        }
    }

    // 3. The runner is lost while its agent runs.
    let (mut runner, manifest) = fixture.runner("m4p2-lost", "exec sleep 600", &mut log);
    let running = wait_status(&manifest, "running", Duration::from_secs(60));
    log.record(format!("lost: containment while running {running:#?}"));
    record_runner_output(&fixture, &mut log, "m4p2-lost");
    let record: Option<ExecutionContainmentRecord> = running
        .as_ref()
        .filter(|containment| containment["status"] == "running" && containment["joined"] == true)
        .and_then(|containment| serde_json::from_value(containment["execution"].clone()).ok());
    match record {
        None => failures.push(format!(
            "lost: no running execution in the manifest: {running:?}"
        )),
        Some(record) => {
            let relative = record
                .cgroup
                .strip_prefix("/sys/fs/cgroup")
                .map(|path| format!("0::/{}", path.display()))
                .unwrap_or_default();
            let in_cgroup = std::fs::read_to_string(format!("/proc/{}/cgroup", record.root_pid))
                .is_ok_and(|text| text.lines().any(|line| line == relative));
            if !in_cgroup || record.oom_baseline.is_none() {
                failures.push(format!(
                    "lost: the recorded root {} is not in {} or has no baseline",
                    record.root_pid,
                    record.cgroup.display()
                ));
            }
            // The runner dies without observing anything.
            let _ = runner.0.kill();
            let _ = runner.0.wait();
            let end = record.observe_end(None);
            log.record(format!(
                "lost: observed {:?} counters {:?}",
                end.evidence.class(),
                cgroup_counters(&end)
            ));
            if end.evidence.class() != RecoveryEvidenceClass::VanishedProcess
                || end.evidence.oom_source().is_some()
            {
                failures.push(format!("lost: observed {:?}", end.evidence.class()));
            }
            // The runner's unit ends with its last process, and the manager
            // removes its cgroup: the counters are then unchanged if read in
            // time, or unreadable, and never an OOM.
            match (cgroup_counters(&end), &end.cgroup_read_error) {
                (Some((before, after)), None) if before == after => {}
                (None, Some(reason)) => {
                    log.record(format!("lost: the session cgroup is gone: {reason}"));
                }
                other => failures.push(format!("lost: counters moved or missing: {other:?}")),
            }
            // Fence it through the recorded session cgroup (the test's own
            // delegated scope), and see it gone.
            let _ = std::fs::write(record.cgroup.join("cgroup.kill"), "1");
            let deadline = Instant::now() + Duration::from_secs(20);
            while std::fs::metadata(format!("/proc/{}", record.root_pid)).is_ok()
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            if std::fs::metadata(format!("/proc/{}", record.root_pid)).is_ok() {
                failures.push("lost: the agent survived its session cgroup's kill".into());
            }
        }
    }

    for failure in &failures {
        log.record(format!("failure: {failure}"));
    }
    assert!(
        failures.is_empty(),
        "runner containment failures (log {}):\n{}",
        log.path().display(),
        failures.join("\n")
    );
}
