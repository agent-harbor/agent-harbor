// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M4, deliverable 4:
//! `test_session_supervision_daemon_loss_runner_reconnects`. `SIGKILL` of
//! the daemon while a supervised runner is live does not kill the agent, and
//! the restarted daemon validates and adopts the same execution and epoch
//! without a recovery instruction (§4 step 3, §5 "Same current-epoch
//! execution reconnects during salvage", §9.2: the restarted daemon never
//! equates the loss of its in-memory handle with the loss of the runner).
//!
//! The launch is the real `ah claude --supervised --detach` through the
//! daemon (§3.2), whose runner is the main process of its own transient unit
//! `ah-runner-<id>-1.service`. The daemon is then killed by `SIGKILL` (its
//! unit's main process; the user manager then stops the rest of the
//! daemon's unit), and started again in the same namespace. The runner's
//! control link reconnects by itself; the new daemon reads the obligation
//! and the runner's manifest and validates the runner
//! (`RecordingAggregator::admit_runner`). The runner's control link was
//! handed the first daemon's task-executor socket, which goes with that
//! daemon's process; it reaches the successor on the daemon's stable
//! task-manager socket (`RecorderControlLink::spawn_supervised`).
//! Adoption is observed three ways:
//! a heartbeat of the runner is stored after the restart (the daemon stores
//! no report of a runner it refused), the daemon logs `execution_adopted`
//! for the session, and the obligation keeps its epoch and identity with no
//! recovery attempt recorded and no second agent started.
//!
//! The world (`common/supervised_daemon_world.rs`) is the real daemon,
//! launcher, runner and user manager. Stand-in, and why it is allowed: the
//! **agent** is a `sh` script behind the production `AH_CLAUDE_BINARY` seam,
//! because no provider is reachable from the test (no credentials, no
//! network). The only process the test signals is the daemon it started,
//! by the PID of its own unit's main process.

#![cfg(target_os = "linux")]

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/history_db.rs"]
mod history_db;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;
#[path = "common/supervised_daemon_world.rs"]
mod supervised_daemon_world;

use std::time::Duration;

use ah_process_output::ReliableOutput as _;
use failure_log::FailureLog;
use supervised_daemon_world::{
    PATIENCE, World, cgroup_of, require_user_manager, start_ticks, systemctl, unit_active,
    unit_main_pid, unit_property,
};

const SUITE: &str = "session-supervision-daemon-loss";
const NAME: &str = "test_session_supervision_daemon_loss_runner_reconnects";

/// How long the restarted daemon has to store a heartbeat of the adopted
/// runner: the runner reconnects within seconds and beats every 5 s.
const ADOPTION_PATIENCE: Duration = Duration::from_secs(90);

/// The obligation's `latest_heartbeat_at`, `NULL` when none is stored.
fn latest_heartbeat_at(world: &World, session: &str) -> String {
    world
        .ledger_texts(
            "SELECT latest_heartbeat_at FROM session_obligations WHERE session_id = ?",
            session,
        )
        .into_iter()
        .next()
        .unwrap_or_else(|| "NULL".into())
}

/// The runner manifest directory of the runner `pid`, as it resolves it
/// (`ah_core::task_manager_wire::runner_manifests_dir`): `runners` in
/// `AH_SOCKET_DIR`, else in `$XDG_RUNTIME_DIR/ah`, of its environment.
fn runner_manifests_dir_of(pid: u32) -> std::path::PathBuf {
    let environ = std::fs::read(format!("/proc/{pid}/environ")).expect("the runner's environment");
    let value = |name: &str| {
        let prefix = format!("{name}=");
        environ
            .split(|byte| *byte == 0)
            .find_map(|entry| entry.strip_prefix(prefix.as_bytes()))
            .map(|value| std::path::PathBuf::from(String::from_utf8_lossy(value).into_owned()))
    };
    value("AH_SOCKET_DIR")
        .or_else(|| value("XDG_RUNTIME_DIR").map(|dir| dir.join("ah")))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp/ah"))
        .join("runners")
}

/// What the runner and the daemon's namespace hold, for a failed
/// reconnection: the runner's log (its unit's output), the files of the
/// runners and socket directories, and the tail of every log file of the
/// daemon's home.
fn note_reconnect_diagnostics(
    world: &World,
    runners_dir: &std::path::Path,
    session: &str,
    log: &mut FailureLog,
) {
    let tail = |path: &std::path::Path| {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(200)..].join("\n")
    };
    let mut dirs = vec![
        runners_dir.to_path_buf(),
        world.world.ah_home().to_path_buf(),
    ];
    if let Some(parent) = runners_dir.parent() {
        dirs.push(parent.to_path_buf());
    }
    for dir in dirs {
        let entries: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .map(|entries| entries.filter_map(Result::ok).map(|entry| entry.path()).collect())
            .unwrap_or_default();
        log.note(&format!("--- {} ---\n{entries:#?}", dir.display()));
        for path in entries {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if (name.contains(session) && name.ends_with(".log")) || name.contains("daemon.log") {
                log.note(&format!(
                    "--- {} (tail) ---\n{}",
                    path.display(),
                    tail(&path)
                ));
            }
        }
    }
}

#[test]
fn test_session_supervision_daemon_loss_runner_reconnects() {
    let mut log = FailureLog::new(SUITE, NAME);
    require_user_manager();
    let mut world = World::new("ahdk");
    world.start_daemon(&mut log);

    // 1. A supervised launch through the daemon.
    let output = world
        .ah()
        .args(["claude", "--supervised", "--detach", "--no-sandbox"])
        .args(["--working-copy", "in-place", "--cwd"])
        .arg(&world.repo)
        .arg("say something")
        .reliable_output()
        .expect("run ah claude --supervised --detach");
    log.output("ah claude --supervised --detach", &output);
    assert!(
        output.status.success(),
        "the supervised launch failed; log: {}",
        log.path().display()
    );
    world.wait("the agent to start", PATIENCE, &mut log, || {
        world.started_agent().is_some()
    });
    let (session, agent_pid) = world.started_agent().expect("the agent started");
    let agent_start = start_ticks(agent_pid).expect("the agent's start time");
    let unit = format!("ah-runner-{session}-1");
    world.units.0.push(unit.clone());
    let runner_pid = unit_main_pid(&unit).unwrap_or_else(|| {
        panic!(
            "no unit {unit}.service has a main process; log: {}",
            log.path().display()
        )
    });
    let runner_start = start_ticks(runner_pid).expect("the runner's start time");
    log.note(&format!(
        "session {session}, runner {runner_pid} ({}), agent {agent_pid}",
        cgroup_of(runner_pid)
    ));
    let mut before = None;
    world.wait("the obligation to be live", PATIENCE, &mut log, || {
        before = world.obligation(&session);
        before.as_ref().is_some_and(|row| row.observed_execution == "live")
    });
    let before = before.expect("the obligation");
    log.note(&format!("obligation before the daemon's loss: {before:?}"));
    assert_eq!(
        (before.process_id, before.process_birth_identity.clone()),
        (
            Some(i64::from(runner_pid)),
            Some(format!("linux-starttime:{runner_start}"))
        ),
        "the obligation's identity is not the runner; log: {}",
        log.path().display()
    );

    // The runner's manifest names the execution it serves (write-ahead).
    let manifest_path = runner_manifests_dir_of(runner_pid).join(format!("{session}.json"));
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap_or_else(|error| {
            panic!(
                "no runner manifest at {} ({error}); log: {}",
                manifest_path.display(),
                log.path().display()
            )
        }))
        .expect("the manifest is JSON");
    log.note(&format!("runner manifest: {manifest:#}"));
    assert_eq!(
        (
            manifest["pid"].as_u64(),
            manifest["execution_epoch"].as_i64(),
            manifest["execution_id"].is_string()
        ),
        (
            Some(u64::from(runner_pid)),
            Some(before.execution_epoch),
            true
        ),
        "the manifest does not name the runner's execution; log: {}",
        log.path().display()
    );

    // The obligation's liveness time as the first daemon left it (set when
    // the launch went live; the first daemon's task executor socket, which
    // the runner is handed, stores no report: issue
    // `2026-12-05-a-daemon-launched-runners-reports-reach-a-socket-that-stores-none.org`).
    world.wait("a liveness time to be stored", PATIENCE, &mut log, || {
        latest_heartbeat_at(&world, &session) != "NULL"
    });
    let first_beat = latest_heartbeat_at(&world, &session);
    log.note(&format!(
        "liveness time before the daemon's loss: {first_beat}"
    ));

    // 2. SIGKILL the daemon: its unit's main process.
    let daemon_pid = unit_main_pid(&world.daemon_unit).expect("the daemon's pid");
    log.note(&format!("SIGKILL to the daemon {daemon_pid}"));
    // SAFETY: `kill(2)` with a PID and a signal number has no memory
    // preconditions; the PID is this test's daemon, read from its unit.
    let killed = unsafe {
        libc::kill(
            libc::pid_t::try_from(daemon_pid).expect("pid"),
            libc::SIGKILL,
        )
    };
    assert_eq!(
        killed,
        0,
        "SIGKILL the daemon: {}",
        std::io::Error::last_os_error()
    );
    world.wait("the daemon's unit to go", PATIENCE, &mut log, || {
        !unit_active(&world.daemon_unit)
            && matches!(
                unit_property(&world.daemon_unit, "ActiveState").as_str(),
                "inactive" | "failed" | ""
            )
    });
    if unit_property(&world.daemon_unit, "LoadState") != "not-found" {
        // A failed transient unit not yet collected keeps its name.
        let reset = systemctl(&["reset-failed"], &world.daemon_unit);
        log.output("systemctl reset-failed (daemon)", &reset);
    }
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        start_ticks(runner_pid),
        Some(runner_start),
        "the runner died with the daemon; log: {}",
        log.path().display()
    );
    assert_eq!(
        start_ticks(agent_pid),
        Some(agent_start),
        "the agent died with the daemon; log: {}",
        log.path().display()
    );
    assert!(
        unit_active(&unit),
        "{unit} ended with the daemon; log: {}",
        log.path().display()
    );

    // 3. The daemon starts again; the runner reconnects and is adopted.
    world.start_daemon(&mut log);
    let runners_dir = runner_manifests_dir_of(runner_pid);
    let deadline = std::time::Instant::now() + ADOPTION_PATIENCE;
    while latest_heartbeat_at(&world, &session) == first_beat {
        if std::time::Instant::now() >= deadline {
            note_reconnect_diagnostics(&world, &runners_dir, &session, &mut log);
            world.note_diagnostics(&mut log);
            panic!(
                "timed out waiting for a heartbeat stored by the restarted daemon; log: {}",
                log.path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let daemon_log =
        std::fs::read_to_string(world.world.ah_home().join("daemon.log")).unwrap_or_default();
    let adoption_lines: Vec<&str> = daemon_log
        .lines()
        .filter(|line| line.contains(&session) && line.contains("adopted"))
        .collect();
    log.note(&format!("adoption log lines: {adoption_lines:#?}"));
    assert!(
        adoption_lines.iter().any(|line| line.contains("execution_adopted")),
        "the restarted daemon did not log the adoption of {session}; log: {}",
        log.path().display()
    );
    assert!(
        !adoption_lines.iter().any(|line| line.contains("execution_not_adopted")),
        "the restarted daemon refused the runner; log: {}",
        log.path().display()
    );

    // The same execution and epoch, adopted without recovery.
    let after = world.obligation(&session).expect("the obligation");
    log.note(&format!("obligation after the restart: {after:?}"));
    assert_eq!(
        (
            after.observed_execution.as_str(),
            after.desired_progress.as_str(),
            after.execution_epoch,
            after.process_id,
            after.process_birth_identity.clone()
        ),
        (
            "live",
            "progressing",
            before.execution_epoch,
            before.process_id,
            before.process_birth_identity.clone()
        ),
        "the obligation names another execution after the restart; log: {}",
        log.path().display()
    );
    let attempts = world.ledger_texts(
        "SELECT CAST(COUNT(*) AS TEXT) FROM session_recovery_attempts WHERE session_id = ?",
        &session,
    );
    assert_eq!(
        attempts,
        vec!["0".to_string()],
        "a recovery attempt (and instruction) was recorded; log: {}",
        log.path().display()
    );
    assert_eq!(
        world.started_agents(),
        vec![(session.clone(), agent_pid)],
        "the agent was launched again; log: {}",
        log.path().display()
    );
    assert_eq!(
        (start_ticks(runner_pid), start_ticks(agent_pid)),
        (Some(runner_start), Some(agent_start)),
        "the runner or the agent changed; log: {}",
        log.path().display()
    );

    // The agent ends; its runner and the runner's unit go with it.
    std::fs::write(&world.stop, b"").expect("write the stop file");
    world.wait("the runner unit to end", PATIENCE, &mut log, || {
        !unit_active(&unit)
    });
}
