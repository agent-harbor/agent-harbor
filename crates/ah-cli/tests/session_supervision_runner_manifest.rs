// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M4, deliverable 4: the runner manifest is
//! write-ahead, owner-only and secret-free, a supervisor that lost its memory
//! validates a runner against it and the obligation's published identity
//! (refusing a reused PID, a stale epoch, another boot, another execution and
//! a manifest others can read), and it holds enough stable identity to fence
//! the execution after the loss (§4 steps 3 and 6, §9.2).
//!
//! Nothing is mocked. The runner is the built `ah agent record`, started as
//! the process of a transient systemd user scope with `Delegate=yes` (as
//! `specs/Live-Upgrades.md` § Who starts the runner starts it in its own
//! unit), with the supervision flags the daemon's launch passes
//! (`--execution-epoch`, `--execution-id`). The agent is a real `sh` script
//! whose first action copies the manifest, so the copy shows what the
//! manifest held before the agent ran. A secret is put on the agent's
//! command line and in the runner's environment, and must not reach the
//! manifest. The obligation side of the validation is the
//! `RecordedRunnerExecution` the daemon builds from the ledger row
//! (`RecordedRunnerExecution::from_obligation`), written out here from the
//! runner's real identity; `test_session_supervision_daemon_loss_runner_reconnects`
//! drives the same validation from the real ledger. Every process signalled
//! is in the test's own scope: the fence writes the recorded session
//! cgroup's `cgroup.kill`. The test fails with the remedy when no delegated
//! user scope can be had.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_proc_contain::contract::TestLog;
use ah_session_supervision::recorded_execution::{FenceOutcome, RecordedExecutionState};
use ah_session_supervision::runner_adoption::{
    AdoptionRefusal, LINUX_STARTTIME_PREFIX, RecordedRunnerExecution, RunnerManifest,
    read_runner_manifest, validate_runner_adoption,
};
use ah_session_supervision::session_oom::ExecutionContainmentRecord;

const NAME: &str = "test_session_supervision_runner_manifest_secure_and_adoptable";
const SESSION: &str = "m4d4-manifest";
const EPOCH: u64 = 4;
const EXECUTION_ID: &str = "exec-m4d4-manifest";
/// Put on the agent's command line as an inline key, which the manifest must
/// not carry.
const ARGUMENT_SECRET: &str = "sk-ant-api03-argumentsecretvalue0123456789";
/// Put in the runner's environment, which the manifest must not carry.
const ENVIRONMENT_SECRET: &str = "sk-ant-api03-environmentsecretvalue987654";

/// A child process that is killed and reaped when dropped.
struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_name = &stat[stat.rfind(')')? + 1..];
    let mut fields = after_name.split_whitespace();
    if fields.next()? == "Z" {
        return None;
    }
    fields.nth(18)?.parse().ok()
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .expect("boot id")
        .trim()
        .to_string()
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn wait_until(timeout: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !ready() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// Write `manifest` (owner-only) at `path`, for a refusal case.
fn write_variant(path: &Path, manifest: &serde_json::Value, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::remove_file(path);
    std::fs::write(path, serde_json::to_vec(manifest).expect("json")).expect("variant");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[test]
fn test_session_supervision_runner_manifest_secure_and_adoptable() {
    let mut log = TestLog::new(NAME).expect("test log");
    let root = tempfile::tempdir().expect("scratch root");
    let path = |name: &str| -> PathBuf { root.path().join(name) };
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
        std::fs::create_dir_all(path(dir)).expect("scratch dir");
    }
    let ah = assert_cmd::cargo::cargo_bin!("ah").to_path_buf();
    let manifest_path = path("runners").join(format!("{SESSION}.json"));
    let snapshot = path("manifest-before-agent.json");
    let stop = path("stop");
    // The agent's first action: copy the manifest as it is when the agent
    // starts. Then it waits for the stop file (or the fence).
    let script = path("agent.sh");
    std::fs::write(
        &script,
        format!(
            "cp '{manifest}' '{snapshot}'\n\
             i=0\n\
             while [ ! -e '{stop}' ] && [ $i -lt 3000 ]; do sleep 0.2; i=$((i+1)); done\n",
            manifest = manifest_path.display(),
            snapshot = snapshot.display(),
            stop = stop.display(),
        ),
    )
    .expect("agent script");

    let mut command = Command::new("systemd-run");
    command.args([
        "--user",
        "--scope",
        "--quiet",
        "-p",
        "Delegate=yes",
        "-p",
        "TasksMax=512",
        "--",
    ]);
    command
        .arg(&ah)
        .args(["agent", "record", "--headless", "--session-id", SESSION])
        .arg("--runner-manifest")
        .arg(&manifest_path)
        .arg("--out-file")
        .arg(path(&format!("{SESSION}.ahr")))
        .args(["--execution-epoch", &EPOCH.to_string()])
        .args(["--execution-id", EXECUTION_ID])
        .arg("--")
        .arg("sh")
        .arg(&script)
        .args(["--api-key", ARGUMENT_SECRET, "say hello"]);
    for (key, dir) in [
        ("HOME", "home"),
        ("AH_HOME", "ah-home"),
        ("AH_SOCKET_DIR", "run"),
        ("AH_RECORDINGS_DIR", "recordings"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_CACHE_HOME", "cache"),
    ] {
        command.env(key, path(dir));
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
        .env("ANTHROPIC_API_KEY", ENVIRONMENT_SECRET)
        .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
        .env("AH_LOG_FILE", path("runner.log"))
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(path("runner.stdout")).expect("stdout"))
        .stderr(std::fs::File::create(path("runner.stderr")).expect("stderr"));
    log.record(format!("runner: {command:?}"));
    let runner = Owned(command.spawn().unwrap_or_else(|error| {
        panic!(
            "cannot run systemd-run ({error}): this test needs a systemd user manager that \
             delegates scopes (`systemctl --user status`)"
        )
    }));
    let runner_pid = runner.0.id();

    let running = wait_until(Duration::from_secs(120), || {
        snapshot.exists()
            && read_json(&manifest_path)
                .is_some_and(|manifest| manifest["containment"]["status"] == "running")
    });
    for name in ["runner.stderr", "runner.log"] {
        let text = std::fs::read_to_string(path(name)).unwrap_or_default();
        let tail: Vec<&str> = text.lines().rev().take(60).collect();
        log.record(format!(
            "--- {name} ---\n{}",
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        ));
    }
    assert!(
        running,
        "the runner's agent did not start in its session cgroup; log {}",
        log.path().display()
    );
    let mut failures: Vec<String> = Vec::new();
    let runner_start = start_ticks(runner_pid).expect("the runner's start time");
    let boot = boot_id();

    // 1. Write-ahead: what the manifest held when the agent's first command
    // ran names the runner, its boot, the session, the epoch and the
    // execution, and the session cgroup prepared for the agent.
    let before = read_json(&snapshot).expect("the agent's copy of the manifest");
    log.record(format!("manifest when the agent started: {before:#}"));
    for (field, expected) in [
        ("pid", serde_json::json!(runner_pid)),
        ("process_start_ticks", serde_json::json!(runner_start)),
        ("host_boot_id", serde_json::json!(boot)),
        ("session_id", serde_json::json!(SESSION)),
        ("execution_epoch", serde_json::json!(EPOCH)),
        ("execution_id", serde_json::json!(EXECUTION_ID)),
    ] {
        if before[field] != expected {
            failures.push(format!(
                "write-ahead: {field} was {:?} when the agent started, not {expected}",
                before[field]
            ));
        }
    }
    // The runner records `running` once it has adopted the agent's PID,
    // which may be before or after the agent's first command; either way the
    // session cgroup was recorded before the agent ran.
    let status = before["containment"]["status"].as_str().unwrap_or_default();
    let cgroup = match status {
        "prepared" => &before["containment"]["cgroup"],
        _ => &before["containment"]["execution"]["cgroup"],
    };
    if !matches!(status, "prepared" | "running") || cgroup.is_null() {
        failures.push(format!(
            "write-ahead: the containment was {:?} when the agent started, not a prepared \
             session cgroup",
            before["containment"]
        ));
    }

    // 2. Owner-only and secret-free, and every identity adoption needs.
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let metadata = std::fs::symlink_metadata(&manifest_path).expect("manifest metadata");
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        if metadata.permissions().mode() & 0o777 != 0o600 || metadata.uid() != uid {
            failures.push(format!(
                "the manifest has mode {:o} and owner {}, not 600 and {uid}",
                metadata.permissions().mode() & 0o777,
                metadata.uid()
            ));
        }
    }
    let text = std::fs::read_to_string(&manifest_path).expect("manifest text");
    log.record(format!("manifest while running: {text}"));
    for secret in [ARGUMENT_SECRET, ENVIRONMENT_SECRET] {
        if text.contains(secret) {
            failures.push(format!("the manifest carries the secret {secret}"));
        }
    }
    let live = read_json(&manifest_path).expect("manifest");
    let executable = std::fs::canonicalize(&ah).expect("ah path");
    for (field, expected) in [
        ("substrate", serde_json::json!({ "kind": "local_process" })),
        (
            "executable",
            serde_json::json!(executable.to_string_lossy()),
        ),
    ] {
        if live[field] != expected {
            failures.push(format!("{field} is {:?}, not {expected}", live[field]));
        }
    }
    for field in [
        "session_socket",
        "task_manager_socket",
        "payload_version",
        "runner_protocol_version",
    ] {
        if live.get(field).is_none() {
            failures.push(format!("the manifest has no {field}"));
        }
    }

    // 3. Validation against the obligation's published identity.
    let manifest = read_runner_manifest(&manifest_path).expect("read the manifest");
    let recorded = RecordedRunnerExecution {
        session_id: SESSION.to_string(),
        execution_epoch: EPOCH,
        execution_id: EXECUTION_ID.to_string(),
        process_id: i64::from(runner_pid),
        process_birth_identity: format!("{LINUX_STARTTIME_PREFIX}{runner_start}"),
        host_boot_id: boot.clone(),
    };
    match validate_runner_adoption(&manifest, &recorded, Some(runner_pid)) {
        Ok(adoptable) => {
            log.record(format!("adoptable: {adoptable:?}"));
            if !matches!(
                adoptable.containment,
                Some(RecordedExecutionState::Running { .. })
            ) {
                failures.push(format!(
                    "the adopted execution is {:?}, not running",
                    adoptable.containment
                ));
            }
        }
        Err(refusal) => failures.push(format!("the live runner is refused: {refusal}")),
    }
    // One refusal case: its name, the validation's result, and the predicate
    // the refusal must satisfy.
    type RefusalCase<'a, T> = (
        &'a str,
        Result<T, AdoptionRefusal>,
        fn(&AdoptionRefusal) -> bool,
    );
    let refusals: Vec<RefusalCase<'_, _>> = vec![
        (
            "a stale epoch",
            validate_runner_adoption(
                &manifest,
                &RecordedRunnerExecution {
                    execution_epoch: EPOCH + 1,
                    ..recorded.clone()
                },
                Some(runner_pid),
            ),
            |refusal| {
                matches!(
                    refusal,
                    AdoptionRefusal::StaleEpoch {
                        manifest: EPOCH,
                        ..
                    }
                )
            },
        ),
        (
            "another execution",
            validate_runner_adoption(
                &manifest,
                &RecordedRunnerExecution {
                    execution_id: "exec-another".into(),
                    ..recorded.clone()
                },
                Some(runner_pid),
            ),
            |refusal| matches!(refusal, AdoptionRefusal::OtherExecution { .. }),
        ),
        (
            "a published identity of another start",
            validate_runner_adoption(
                &manifest,
                &RecordedRunnerExecution {
                    process_birth_identity: format!("{LINUX_STARTTIME_PREFIX}{}", runner_start + 1),
                    ..recorded.clone()
                },
                Some(runner_pid),
            ),
            |refusal| matches!(refusal, AdoptionRefusal::NotTheRecordedRunner { .. }),
        ),
        (
            "another boot",
            validate_runner_adoption(
                &manifest,
                &RecordedRunnerExecution {
                    host_boot_id: "00000000-0000-0000-0000-000000000000".into(),
                    ..recorded.clone()
                },
                Some(runner_pid),
            ),
            |refusal| matches!(refusal, AdoptionRefusal::OtherBoot { .. }),
        ),
        (
            "another session",
            validate_runner_adoption(
                &manifest,
                &RecordedRunnerExecution {
                    session_id: "m4d4-other".into(),
                    ..recorded.clone()
                },
                Some(runner_pid),
            ),
            |refusal| matches!(refusal, AdoptionRefusal::OtherSession { .. }),
        ),
        (
            "another process on the connection",
            validate_runner_adoption(&manifest, &recorded, Some(std::process::id())),
            |refusal| matches!(refusal, AdoptionRefusal::OtherPeer { .. }),
        ),
    ];
    for (case, verdict, expected) in refusals {
        log.record(format!("{case}: {verdict:?}"));
        match verdict {
            Err(refusal) if expected(&refusal) => {}
            other => failures.push(format!("{case}: {other:?}")),
        }
    }

    // PID reuse: a manifest (and obligation) naming a live process's PID
    // with a start time it does not have, as when the runner died and the
    // PID went to another process.
    let reuser = Owned(
        Command::new("sleep")
            .arg("120")
            .stdin(Stdio::null())
            .spawn()
            .expect("start a process whose PID stands for a reused one"),
    );
    let reuser_pid = reuser.0.id();
    let reuser_start = start_ticks(reuser_pid).expect("its start time");
    let mut reused = live.clone();
    reused["pid"] = serde_json::json!(reuser_pid);
    reused["process_start_ticks"] = serde_json::json!(reuser_start + 1);
    let reused_path = path("reused.json");
    write_variant(&reused_path, &reused, 0o600);
    let verdict = read_runner_manifest(&reused_path).and_then(|reused_manifest| {
        validate_runner_adoption(
            &reused_manifest,
            &RecordedRunnerExecution {
                process_id: i64::from(reuser_pid),
                process_birth_identity: format!("{LINUX_STARTTIME_PREFIX}{}", reuser_start + 1),
                ..recorded.clone()
            },
            None,
        )
    });
    log.record(format!("a reused PID: {verdict:?}"));
    match verdict {
        Err(AdoptionRefusal::PidReused { found, .. }) if found == reuser_start => {}
        other => failures.push(format!("a reused PID: {other:?}")),
    }
    drop(reuser);

    // A manifest others can read is not the runner's own.
    let open_path = path("open.json");
    write_variant(&open_path, &live, 0o644);
    match read_runner_manifest(&open_path) {
        Err(AdoptionRefusal::ManifestNotOwnerOnly(_)) => {}
        other => failures.push(format!("a manifest others can read: {other:?}")),
    }

    // 4. STONITH after memory loss: from the manifest alone, fence the exact
    // tree of the agent's execution and confirm it gone.
    let fresh: RunnerManifest = read_runner_manifest(&manifest_path).expect("read again");
    let record: Option<ExecutionContainmentRecord> = fresh
        .containment
        .as_ref()
        .and_then(|containment| serde_json::from_value(containment["execution"].clone()).ok());
    match record {
        None => failures.push("the manifest records no execution to fence".into()),
        Some(record) => {
            let agent_pid = record.root_pid;
            let fenced = record.fence(Duration::from_secs(30));
            log.record(format!("fence of agent {agent_pid}: {fenced:?}"));
            match fenced {
                Ok(FenceOutcome::ConfirmedGone {
                    signalled: true, ..
                }) => {}
                other => failures.push(format!("the fence: {other:?}")),
            }
            if start_ticks(agent_pid).is_some_and(|start| start == record.root_start_ticks) {
                failures.push(format!("the agent {agent_pid} survived the fence"));
            }
        }
    }

    let _ = std::fs::write(&stop, b"");
    drop(runner);
    for failure in &failures {
        log.record(format!("failure: {failure}"));
    }
    assert!(
        failures.is_empty(),
        "runner manifest failures (log {}):\n{}",
        log.path().display(),
        failures.join("\n")
    );
}
