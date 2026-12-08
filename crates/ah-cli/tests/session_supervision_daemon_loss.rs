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
//! and the runner's manifest at the path the obligation records and
//! validates the runner (`RecordingAggregator::admit_runner`). Agent Session
//! Supervision §4, operator decision 2026-12-06, each requirement observed:
//!
//! 1. the obligation's `runner_manifest_id` is the manifest's path, keyed by
//!    the session and not under a directory named after a daemon's process;
//!    the restarted daemon adopts through it; and the manifest is still there
//!    after its runner exits;
//! 2. the first daemon stores the runner's heartbeat
//!    (`latest_heartbeat_json`), and after the `SIGKILL` the runner reaches
//!    the restarted daemon on the daemon's stable task-manager socket, which
//!    stores its next heartbeat (it stores none of a runner it refused);
//! 3. the obligation's `daemon_boot_id` changes and one `session_supervision`
//!    event of phase `execution_adopted` is in the session's durable events.
//!
//! The obligation keeps its epoch and identity, no recovery attempt is
//! recorded and no second agent is started.
//!
//! The world (`common/supervised_daemon_world.rs`) is the real daemon,
//! launcher, runner and user manager. Stand-in, and why it is allowed: the
//! **agent** is a `sh` script behind the production `AH_CLAUDE_BINARY` seam,
//! because no provider is reachable from the test (no credentials, no
//! network). The only process the test signals is the daemon it started,
//! by the PID of its own unit's main process.
//!
//! The same binary holds the M4 rehydration tests of the adopted runner's
//! controls (see the section comment below), among them pause and resume
//! (Agent Session Supervision §4, "Pausing and resuming a daemon-launched
//! session", operator decisions 2026-12-08). The only cgroup those tests
//! cause to be frozen is the session cgroup of the session they launched,
//! and the only processes they cause to be stopped are that session's agent
//! tree, frozen or stopped by the daemon under test; the test process is
//! never part of it. One more environment setting, and why it is allowed:
//! `test_session_supervision_pause_without_session_cgroup_stops_the_tree`
//! gives its daemon and CLI an `XDG_RUNTIME_DIR` and
//! `DBUS_SESSION_BUS_ADDRESS` that reach no user manager, which is how a
//! host without one looks to the daemon; the production fallback then runs
//! the agent without a session cgroup, and the pause uses the process-tree
//! mechanism. Nothing is mocked: it is the real daemon, runner and fallback.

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
    PATIENCE, World, cgroup_of, cmdline_of, require_user_manager, start_ticks, systemctl,
    unit_active, unit_main_pid, unit_property,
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

    // The runner's manifest names the execution it serves (write-ahead), at
    // the path the obligation records (requirement 1).
    let recorded_manifest = world
        .ledger_texts(
            "SELECT runner_manifest_id FROM session_obligations WHERE session_id = ?",
            &session,
        )
        .into_iter()
        .next()
        .unwrap_or_default();
    log.note(&format!("runner_manifest_id: {recorded_manifest}"));
    let manifest_path = std::path::PathBuf::from(&recorded_manifest);
    assert!(
        manifest_path.is_absolute()
            && manifest_path.file_name() == Some(std::ffi::OsStr::new(&format!("{session}.json")))
            && !recorded_manifest.contains(&format!("-{}-", world_daemon_pid(&world)))
            && !recorded_manifest.contains("/ah-rest-"),
        "the obligation's runner_manifest_id {recorded_manifest:?} is not the session's stable \
         manifest path; log: {}",
        log.path().display()
    );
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
    // The address the runner reconnects to (requirement 2) is the daemon's
    // stable socket, which no path of the daemon's process names.
    let daemon_socket = manifest["daemon_socket"].as_str().unwrap_or_default();
    assert!(
        std::path::Path::new(daemon_socket).is_absolute()
            && !daemon_socket.contains(&format!("-{}-", world_daemon_pid(&world)))
            && !daemon_socket.contains("/ah-rest-"),
        "the manifest's daemon_socket {daemon_socket:?} is not the daemon's stable socket; log: {}",
        log.path().display()
    );

    // The first daemon stores the runner's heartbeat (requirement 2, §3.3).
    world.wait(
        "the first daemon to store a runner report",
        PATIENCE,
        &mut log,
        || column(&world, "latest_heartbeat_json", &session) != "NULL",
    );
    let first_report = column(&world, "latest_heartbeat_json", &session);
    let first_beat = latest_heartbeat_at(&world, &session);
    let first_boot = column(&world, "daemon_boot_id", &session);
    log.note(&format!(
        "before the daemon's loss: report {first_report} at {first_beat}, daemon {first_boot}"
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
    // What the first daemon stored last, read once it is dead: only the
    // restarted daemon can move it.
    let beat_at_loss = latest_heartbeat_at(&world, &session);
    log.note(&format!(
        "liveness time at the daemon's loss: {beat_at_loss}"
    ));
    world.start_daemon(&mut log);
    let deadline = std::time::Instant::now() + ADOPTION_PATIENCE;
    while latest_heartbeat_at(&world, &session) == beat_at_loss {
        if std::time::Instant::now() >= deadline {
            if let Some(dir) = manifest_path.parent() {
                note_reconnect_diagnostics(&world, dir, &session, &mut log);
            }
            world.note_diagnostics(&mut log);
            panic!(
                "timed out waiting for a heartbeat stored by the restarted daemon; log: {}",
                log.path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    // The adoption record (requirement 3): the new daemon's boot id and one
    // `execution_adopted` event, in the ledger.
    let new_boot = column(&world, "daemon_boot_id", &session);
    let events = world.ledger_texts(
        "SELECT payload FROM session_events WHERE session_id = ? AND kind = 'session_supervision'",
        &session,
    );
    log.note(&format!(
        "daemon_boot_id {first_boot} -> {new_boot}; events {events:#?}"
    ));
    assert!(
        new_boot != first_boot && new_boot.starts_with("daemon-boot:"),
        "the obligation's daemon_boot_id did not move to the adopting daemon; log: {}",
        log.path().display()
    );
    let adopted: Vec<serde_json::Value> = events
        .iter()
        .filter_map(|payload| serde_json::from_str(payload).ok())
        .filter(|event: &serde_json::Value| event["phase"] == "execution_adopted")
        .collect();
    assert!(
        adopted.len() == 1
            && adopted[0]["type"] == "session_supervision"
            && adopted[0]["currentEpoch"].as_i64() == Some(before.execution_epoch),
        "not one execution_adopted event of the epoch: {events:?}; log: {}",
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

    // The agent ends; its runner and the runner's unit go with it, and the
    // manifest stays for rehydration to consume (requirement 1).
    std::fs::write(&world.stop, b"").expect("write the stop file");
    world.wait("the runner unit to end", PATIENCE, &mut log, || {
        !unit_active(&unit)
    });
    assert!(
        manifest_path.exists(),
        "the manifest {} went with its runner; log: {}",
        manifest_path.display(),
        log.path().display()
    );
}

/// The first column `column` of the session's obligation, as text.
fn column(world: &World, column: &str, session: &str) -> String {
    world
        .ledger_texts(
            &format!("SELECT {column} FROM session_obligations WHERE session_id = ?"),
            session,
        )
        .into_iter()
        .next()
        .unwrap_or_else(|| "NULL".into())
}

/// The PID of the world's daemon now, or 0.
fn world_daemon_pid(world: &World) -> u32 {
    unit_main_pid(&world.daemon_unit).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// M4 rehydration: the controls of an adopted runner.
//
// The tests below each start from the state the test above ends in before its
// agent is told to stop: a supervised session whose runner survived the
// daemon's `SIGKILL` and was adopted by the restarted daemon (§4 step 3,
// operator decision 2026-12-06). Each then drives one control through the
// restarted daemon's REST service, as a client does, and observes its effect
// on the real processes: REST input reaches the agent, a PTY subscriber gets
// the agent's output, pause and resume freeze and thaw the agent's session
// cgroup with everything in it, stop and
// cancel end the runner's exact tree, and a viewer that detaches stops
// nothing. Agent Session Supervision M4: "Rehydrate RunningAgent/TaskExecutor
// projections from an adopted runner so REST input, PTY subscription,
// pause/resume, and stop/cancel work; viewer detach remains distinct from
// terminal control."
//
// The stand-in agent (the same seam as above, for the same reason) runs under
// the runner's PTY: it records every line it reads from its terminal and
// answers it on its terminal, and writes a tick to a file five times a second
// so that a paused agent can be told from a running one by what it does, not
// only by its process state. Its reader is a second process of its tree, so
// the stop tests can see that the whole tree went, not only the agent's main
// process. A helper it starts in the background ticks to a file of its own,
// as a build the agent started would work on, so the pause tests can see
// that the whole tree stops, not only the agent's main process.
// ---------------------------------------------------------------------------

/// What the rehydration tests drive: a session whose runner the restarted
/// daemon adopted.
struct Adopted {
    session: String,
    task: String,
    unit: String,
    runner_pid: u32,
    runner_start: u64,
    agent_pid: u32,
    agent_start: u64,
    /// The agent's terminal reader, the second process of its tree.
    reader_pid: u32,
    /// The helper the agent started in the background, a third process of
    /// its tree.
    helper_pid: u32,
    execution_epoch: i64,
    rest: String,
    /// The lines the agent read from its terminal, one per line.
    inputs: std::path::PathBuf,
    /// One line per tick of the agent's main loop.
    ticks: std::path::PathBuf,
    /// One line per tick of the helper the agent started.
    helper_ticks: std::path::PathBuf,
}

/// The files the stand-in agent of the rehydration tests writes.
struct AgentFiles {
    /// The lines the agent read from its terminal.
    inputs: std::path::PathBuf,
    /// One line per tick of the agent's main loop.
    ticks: std::path::PathBuf,
    /// One line per tick of a helper the agent started in the background,
    /// as an agent starts a build: a process of its tree other than itself.
    helper_ticks: std::path::PathBuf,
}

/// Replace the world's stand-in agent with the one the rehydration tests
/// drive (see the section comment above) and return the files it writes.
fn write_interactive_agent(world: &World) -> AgentFiles {
    let root = world.world.path();
    let inputs = root.join("inputs");
    let ticks = root.join("ticks");
    let helper_ticks = root.join("helper-ticks");
    let helper = root.join("helper");
    let reader = root.join("reader");
    let diag = root.join("agent-terminal");
    // Its standard input is not its terminal: a task's Claude runs in print
    // mode, whose launcher hands it the prompt on standard input
    // (`wrap_command_with_prompt_stdin`). Its terminal is the runner's PTY,
    // its controlling terminal, which it opens as `/dev/tty`; the input the
    // runner types into the PTY arrives there, and what it writes there is
    // the PTY's output. A background list of a non-interactive shell reads
    // `/dev/null` unless its input is redirected explicitly (POSIX
    // "Asynchronous Lists"), so the reader gets the terminal on descriptor 3.
    world.write_agent(&format!(
        "if exec 3<>/dev/tty; then echo tty >> '{diag}'; else echo no-tty >> '{diag}'; fi\n\
         ( while IFS= read -r line <&3; do\n\
             printf '%s\\n' \"$line\" >> '{inputs}'\n\
             printf 'agent-got:%s\\r\\n' \"$line\" >&3\n\
           done; echo reader-ended >> '{diag}' ) &\n\
         printf '%s\\n' \"$!\" > '{reader}'\n\
         ( j=0; while [ ! -e '{stop}' ] && [ $j -lt 3000 ]; do\n\
             printf 'h\\n' >> '{helper_ticks}'\n\
             sleep 0.2\n\
             j=$((j+1))\n\
           done ) &\n\
         printf '%s\\n' \"$!\" > '{helper}'\n\
         i=0\n\
         while [ ! -e '{stop}' ] && [ $i -lt 3000 ]; do\n\
           printf 't\\n' >> '{ticks}'\n\
           sleep 0.2\n\
           i=$((i+1))\n\
         done\n\
         exit 0\n",
        diag = diag.display(),
        inputs = inputs.display(),
        reader = reader.display(),
        ticks = ticks.display(),
        helper_ticks = helper_ticks.display(),
        helper = helper.display(),
        stop = world.stop.display(),
    ));
    AgentFiles {
        inputs,
        ticks,
        helper_ticks,
    }
}

/// Launch a supervised session, `SIGKILL` the daemon, start it again and
/// wait until it has adopted the surviving runner: it stored a heartbeat of
/// the runner and recorded itself as the obligation's daemon.
fn adopt_after_daemon_loss(world: &mut World, log: &mut FailureLog) -> Adopted {
    let AgentFiles {
        inputs,
        ticks,
        helper_ticks,
    } = write_interactive_agent(world);
    world.start_daemon(log);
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
    let reader_file = world.world.path().join("reader");
    world.wait("the agent and its reader to start", PATIENCE, log, || {
        world.started_agent().is_some() && read_pid(&reader_file).is_some()
    });
    let (session, agent_pid) = world.started_agent().expect("the agent started");
    let agent_start = start_ticks(agent_pid).expect("the agent's start time");
    let reader_pid = read_pid(&reader_file).expect("the reader's pid");
    let helper_file = world.world.path().join("helper");
    world.wait("the agent's helper to start", PATIENCE, log, || {
        read_pid(&helper_file).is_some()
    });
    let helper_pid = read_pid(&helper_file).expect("the helper's pid");
    log.note(&format!(
        "at start: agents {:?}, agent terminal {:?}, reader alive {}",
        world.started_agents(),
        std::fs::read_to_string(world.world.path().join("agent-terminal")),
        start_ticks(reader_pid).is_some()
    ));
    let unit = format!("ah-runner-{session}-1");
    world.units.0.push(unit.clone());
    let runner_pid = unit_main_pid(&unit).unwrap_or_else(|| {
        panic!(
            "no unit {unit}.service has a main process; log: {}",
            log.path().display()
        )
    });
    let runner_start = start_ticks(runner_pid).expect("the runner's start time");
    let mut before = None;
    world.wait("the obligation to be live", PATIENCE, log, || {
        before = world.obligation(&session);
        before.as_ref().is_some_and(|row| row.observed_execution == "live")
    });
    let before = before.expect("the obligation");
    world.wait(
        "the first daemon to store a runner report",
        PATIENCE,
        log,
        || column(world, "latest_heartbeat_json", &session) != "NULL",
    );
    let first_boot = column(world, "daemon_boot_id", &session);
    let task = world
        .ledger_texts("SELECT task_id FROM sessions WHERE id = ?", &session)
        .into_iter()
        .next()
        .unwrap_or_default();
    log.note(&format!(
        "session {session}, task {task}, runner {runner_pid}, agent {agent_pid}, reader \
         {reader_pid}, obligation {before:?}"
    ));

    // SIGKILL the daemon: its unit's main process, as above.
    let daemon_pid = unit_main_pid(&world.daemon_unit).expect("the daemon's pid");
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
    world.wait("the daemon's unit to go", PATIENCE, log, || {
        !unit_active(&world.daemon_unit)
            && matches!(
                unit_property(&world.daemon_unit, "ActiveState").as_str(),
                "inactive" | "failed" | ""
            )
    });
    if unit_property(&world.daemon_unit, "LoadState") != "not-found" {
        let reset = systemctl(&["reset-failed"], &world.daemon_unit);
        log.output("systemctl reset-failed (daemon)", &reset);
    }
    let beat_at_loss = latest_heartbeat_at(world, &session);
    world.start_daemon(log);
    let deadline = std::time::Instant::now() + ADOPTION_PATIENCE;
    while latest_heartbeat_at(world, &session) == beat_at_loss
        || column(world, "daemon_boot_id", &session) == first_boot
    {
        if std::time::Instant::now() >= deadline {
            world.note_diagnostics(log);
            panic!(
                "timed out waiting for the restarted daemon to adopt the runner; log: {}",
                log.path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let survived = start_ticks(runner_pid) == Some(runner_start)
        && start_ticks(agent_pid) == Some(agent_start)
        && start_ticks(reader_pid).is_some();
    if !survived {
        log.note(&format!(
            "after the restart: runner {:?} (was {runner_start}), agent {:?} (was {agent_start}), \
             reader {:?}; agents started {:?}; agent terminal {:?}; unit active {}",
            start_ticks(runner_pid),
            start_ticks(agent_pid),
            start_ticks(reader_pid),
            world.started_agents(),
            std::fs::read_to_string(world.world.path().join("agent-terminal")),
            unit_active(&unit),
        ));
        world.note_diagnostics(log);
    }
    assert!(
        survived,
        "the runner, the agent or its reader changed across the daemon's loss; log: {}",
        log.path().display()
    );
    let rest = rest_base(world);
    log.note(&format!("adopted; REST at {rest}"));
    Adopted {
        session,
        task,
        unit,
        runner_pid,
        runner_start,
        agent_pid,
        agent_start,
        reader_pid,
        helper_pid,
        execution_epoch: before.execution_epoch,
        rest,
        inputs,
        ticks,
        helper_ticks,
    }
}

/// A PID a stand-in wrote to `path`, once it has.
fn read_pid(path: &std::path::Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// The base URL of the world's daemon's REST service, from its pid file.
fn rest_base(world: &World) -> String {
    let record = ah_cli::daemon::read_pid_file_opt(&world.world.ah_home().join("server.pid"))
        .ok()
        .flatten()
        .expect("the daemon's pid file");
    let rest = record.rest.expect("the daemon serves REST");
    format!("http://{}:{}", rest.host, rest.port)
}

/// The state letter of `pid` (`/proc/<pid>/stat` field 3), `None` once it is
/// gone.
fn process_state(pid: u32) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat[stat.rfind(')')? + 1..].split_whitespace().next()?.chars().next()
}

/// Every process of `unit`'s cgroup subtree, one line each: PID, state,
/// process group, session and command line, for a failure's log.
fn unit_tree(unit: &str) -> String {
    let control_group = unit_property(unit, "ControlGroup");
    let root = std::path::Path::new("/sys/fs/cgroup").join(control_group.trim_start_matches('/'));
    let mut lines = Vec::new();
    let mut dirs = vec![root];
    while let Some(dir) = dirs.pop() {
        for pid in std::fs::read_to_string(dir.join("cgroup.procs")).unwrap_or_default().lines() {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let fields: Vec<&str> = stat
                .rfind(')')
                .map(|end| stat[end + 1..].split_whitespace().collect())
                .unwrap_or_default();
            lines.push(format!(
                "{} {} state={} ppid={} pgid={} sid={} {}",
                dir.display(),
                pid,
                fields.first().unwrap_or(&"?"),
                fields.get(1).unwrap_or(&"?"),
                fields.get(2).unwrap_or(&"?"),
                fields.get(3).unwrap_or(&"?"),
                pid.parse().map(cmdline_of).unwrap_or_default()
            ));
        }
        if let Ok(entries) = std::fs::read_dir(&dir) {
            dirs.extend(entries.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.is_dir()));
        }
    }
    lines.join("\n")
}

/// How many lines `path` holds.
fn line_count(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path)
        .map(|text| text.lines().count())
        .unwrap_or_default()
}

/// The session's row status in the daemon's ledger.
fn session_status(world: &World, session: &str) -> String {
    world
        .ledger_texts("SELECT status FROM sessions WHERE id = ?", session)
        .into_iter()
        .next()
        .unwrap_or_else(|| "NULL".into())
}

/// One request to the restarted daemon's REST service; its status and body.
fn rest_call(method: reqwest::Method, url: &str, body: Option<serde_json::Value>) -> (u16, String) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let mut request =
            reqwest::Client::new().request(method, url).timeout(Duration::from_secs(120));
        if let Some(body) = body {
            request = request.json(&body);
        }
        match request.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                (status, response.text().await.unwrap_or_default())
            }
            Err(error) => (0, format!("<{error}>")),
        }
    })
}

/// Send `line` as the operator's REST input (`POST /sessions/{id}/input`, a
/// `prompt`), and wait until the agent read it from its terminal.
fn input_reaches_agent(world: &World, adopted: &Adopted, line: &str, log: &mut FailureLog) {
    let (status, body) = rest_call(
        reqwest::Method::POST,
        &format!("{}/api/v1/sessions/{}/input", adopted.rest, adopted.session),
        Some(serde_json::json!({"kind": "prompt", "payload": line})),
    );
    log.note(&format!("POST input {line:?}: {status} {body}"));
    assert_eq!(
        status,
        200,
        "the adopted session refused REST input: {body}; log: {}",
        log.path().display()
    );
    world.wait("the agent to read the REST input", PATIENCE, log, || {
        std::fs::read_to_string(&adopted.inputs)
            .unwrap_or_default()
            .lines()
            .any(|read| read.trim_end_matches('\r') == line)
    });
}

/// A viewer of the session's PTY (`GET /sessions/{id}/pty`, server-sent
/// events) that reads until the decoded terminal output holds `needle`,
/// calling `poke` once it is subscribed, and then detaches by dropping the
/// connection. Returns whether the needle was seen.
fn pty_viewer_sees(
    adopted: &Adopted,
    needle: &str,
    timeout: Duration,
    poke: impl FnOnce() + Send,
) -> (bool, String) {
    use base64::Engine as _;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let url = format!("{}/api/v1/sessions/{}/pty", adopted.rest, adopted.session);
        let mut response = match reqwest::Client::new().get(&url).send().await {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => {
                let status = response.status();
                return (
                    false,
                    format!(
                        "GET pty: {status} {}",
                        response.text().await.unwrap_or_default()
                    ),
                );
            }
            Err(error) => return (false, format!("GET pty: {error}")),
        };
        // The poke is a blocking client of its own (`rest_call`), so it
        // runs off this runtime's thread.
        std::thread::scope(|scope| {
            scope.spawn(poke).join().expect("the poke panicked");
        });
        let deadline = tokio::time::Instant::now() + timeout;
        let mut pending = String::new();
        let mut terminal = Vec::new();
        loop {
            let chunk = match tokio::time::timeout_at(deadline, response.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                _ => break,
            };
            pending.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(end) = pending.find('\n') {
                let line: String = pending.drain(..=end).collect();
                let Some(data) = line.trim_end().strip_prefix("data:") else {
                    continue;
                };
                let Ok(event) = serde_json::from_str::<serde_json::Value>(data.trim()) else {
                    continue;
                };
                if event["type"] == "terminal" {
                    if let Some(bytes) = event["data"].as_str().and_then(|data| {
                        base64::engine::general_purpose::STANDARD.decode(data).ok()
                    }) {
                        terminal.extend_from_slice(&bytes);
                    }
                }
            }
            if String::from_utf8_lossy(&terminal).contains(needle) {
                return (true, String::from_utf8_lossy(&terminal).into_owned());
            }
        }
        (false, String::from_utf8_lossy(&terminal).into_owned())
        // The response is dropped here: the viewer detaches.
    })
}

/// The adopted runner's whole tree (the runner, the agent and the agent's
/// reader) is still the one that was adopted.
fn tree_alive(adopted: &Adopted) -> bool {
    start_ticks(adopted.runner_pid) == Some(adopted.runner_start)
        && start_ticks(adopted.agent_pid) == Some(adopted.agent_start)
        && start_ticks(adopted.reader_pid).is_some()
        && unit_active(&adopted.unit)
}

/// The adopted runner's whole tree is gone and its unit is no longer active.
fn tree_gone(adopted: &Adopted) -> bool {
    start_ticks(adopted.runner_pid) != Some(adopted.runner_start)
        && start_ticks(adopted.agent_pid) != Some(adopted.agent_start)
        && start_ticks(adopted.reader_pid).is_none()
        && !unit_active(&adopted.unit)
}

/// REST input reaches the adopted runner's agent through its terminal.
#[test]
fn test_session_supervision_adopted_runner_takes_rest_input() {
    let mut log = FailureLog::new(
        SUITE,
        "test_session_supervision_adopted_runner_takes_rest_input",
    );
    require_user_manager();
    let mut world = World::new("ahri");
    let adopted = adopt_after_daemon_loss(&mut world, &mut log);
    input_reaches_agent(&world, &adopted, "rest-input-after-adoption", &mut log);
    assert!(
        tree_alive(&adopted),
        "the input changed the adopted execution; log: {}",
        log.path().display()
    );
    assert_eq!(
        world.started_agents().len(),
        1,
        "the input launched another agent instead of reaching the adopted one; log: {}",
        log.path().display()
    );
}

/// A PTY subscriber of the restarted daemon gets the adopted agent's output.
#[test]
fn test_session_supervision_adopted_runner_streams_pty() {
    let mut log = FailureLog::new(SUITE, "test_session_supervision_adopted_runner_streams_pty");
    require_user_manager();
    let mut world = World::new("ahrp");
    let adopted = adopt_after_daemon_loss(&mut world, &mut log);
    let line = "pty-probe-after-adoption";
    let (seen, terminal) =
        pty_viewer_sees(&adopted, &format!("agent-got:{line}"), PATIENCE, || {
            let (status, body) = rest_call(
                reqwest::Method::POST,
                &format!("{}/api/v1/sessions/{}/input", adopted.rest, adopted.session),
                Some(serde_json::json!({"kind": "prompt", "payload": line})),
            );
            assert_eq!(status, 200, "REST input refused: {body}");
        });
    log.note(&format!("terminal output the viewer saw: {terminal:?}"));
    assert!(
        seen,
        "the PTY subscriber did not get the adopted agent's answer; log: {}",
        log.path().display()
    );
}

/// Whether the kernel reports the cgroup `pid` is in frozen (`frozen 1` in
/// its `cgroup.events`); `None` when it cannot be read.
fn cgroup_frozen(pid: u32) -> Option<bool> {
    let cgroup = cgroup_of(pid);
    if cgroup.is_empty() {
        return None;
    }
    let events = std::fs::read_to_string(
        std::path::Path::new("/sys/fs/cgroup")
            .join(cgroup.trim_start_matches('/'))
            .join("cgroup.events"),
    )
    .ok()?;
    events
        .lines()
        .find_map(|line| line.trim().strip_prefix("frozen "))
        .map(|value| value.trim() == "1")
}

/// Pause freezes the adopted session's cgroup and resume thaws it, through
/// the task's lifecycle routes (Agent Session Supervision §4, "Pausing and
/// resuming a daemon-launched session", operator decision 2026-12-08). Each
/// part of the decision's observation, on the real processes:
///
/// - the pause answers `200` only once the kernel reports the agent's
///   session cgroup frozen: `frozen 1` is read right after the answer, with
///   no wait, and the session is `paused`;
/// - while paused, the agent's tree makes no progress: neither the agent's
///   own ticks nor those of the helper it started advance;
/// - nothing outside the session cgroup is frozen: the runner's cgroup is
///   not, the runner keeps sending heartbeats the daemon stores, and the
///   daemon keeps serving;
/// - the resume answers `200` once the cgroup is thawed, the session is
///   `running`, both the agent and its helper go on, and the execution is the
///   one that was adopted.
#[test]
fn test_session_supervision_adopted_runner_pauses_and_resumes() {
    let mut log = FailureLog::new(
        SUITE,
        "test_session_supervision_adopted_runner_pauses_and_resumes",
    );
    require_user_manager();
    let mut world = World::new("ahrr");
    let adopted = adopt_after_daemon_loss(&mut world, &mut log);
    world.wait("the agent's helper to tick", PATIENCE, &mut log, || {
        line_count(&adopted.helper_ticks) > 2
    });
    log.note(&format!(
        "agent cgroup {}, runner cgroup {}",
        cgroup_of(adopted.agent_pid),
        cgroup_of(adopted.runner_pid)
    ));
    assert_ne!(
        cgroup_of(adopted.agent_pid),
        cgroup_of(adopted.runner_pid),
        "the agent is not in a session cgroup of its own; log: {}",
        log.path().display()
    );

    let (status, body) = rest_call(
        reqwest::Method::POST,
        &format!("{}/api/v1/tasks/{}/pause", adopted.rest, adopted.task),
        Some(serde_json::json!({})),
    );
    // Read at once: the answer must come only after the kernel's.
    let frozen_at_answer = (
        cgroup_frozen(adopted.agent_pid),
        cgroup_frozen(adopted.reader_pid),
    );
    log.note(&format!(
        "POST pause: {status} {body}; frozen at the answer {frozen_at_answer:?}"
    ));
    assert_eq!(
        status,
        200,
        "pause failed: {body}; log: {}",
        log.path().display()
    );
    if frozen_at_answer != (Some(true), Some(true)) {
        log.note(&format!(
            "the runner's tree after the pause:\n{}",
            unit_tree(&adopted.unit)
        ));
        world.note_diagnostics(&mut log);
    }
    assert_eq!(
        frozen_at_answer,
        (Some(true), Some(true)),
        "the pause was answered before the kernel reported the session cgroup frozen; log: {}",
        log.path().display()
    );
    assert_eq!(
        (
            pause_mechanism_answered(&body),
            column(&world, "pause_mechanism", &adopted.session)
        ),
        (
            Some("cgroup-freeze".to_string()),
            "cgroup-freeze".to_string()
        ),
        "the answer or the recorded paused state does not name the cgroup freeze: {body}; log: {}",
        log.path().display()
    );
    assert_eq!(
        session_status(&world, &adopted.session),
        "paused",
        "the frozen session is not recorded paused; log: {}",
        log.path().display()
    );
    let paused_at = (
        line_count(&adopted.ticks),
        line_count(&adopted.helper_ticks),
    );
    // Long enough for the runner to beat (every 5 s) while its agent is
    // frozen.
    let beat_at_pause = latest_heartbeat_at(&world, &adopted.session);
    world.wait(
        "the runner to beat while its session is frozen",
        Duration::from_secs(60),
        &mut log,
        || latest_heartbeat_at(&world, &adopted.session) != beat_at_pause,
    );
    std::thread::sleep(Duration::from_secs(2));
    let still = (
        line_count(&adopted.ticks),
        line_count(&adopted.helper_ticks),
    );
    log.note(&format!(
        "ticks (agent, helper) at the pause {paused_at:?}, later {still:?}; runner frozen {:?}, \
         runner state {:?}",
        cgroup_frozen(adopted.runner_pid),
        process_state(adopted.runner_pid)
    ));
    assert_eq!(
        still,
        paused_at,
        "the paused agent or its helper kept running; log: {}",
        log.path().display()
    );
    assert_eq!(
        (
            cgroup_frozen(adopted.runner_pid),
            start_ticks(adopted.runner_pid) == Some(adopted.runner_start),
            unit_active(&world.daemon_unit),
            session_status(&world, &adopted.session),
        ),
        (Some(false), true, true, "paused".to_string()),
        "the pause reached outside the session cgroup, or the session is not paused; log: {}",
        log.path().display()
    );

    let (status, body) = rest_call(
        reqwest::Method::POST,
        &format!("{}/api/v1/tasks/{}/resume", adopted.rest, adopted.task),
        Some(serde_json::json!({})),
    );
    let frozen_at_resume = cgroup_frozen(adopted.agent_pid);
    log.note(&format!(
        "POST resume: {status} {body}; frozen at the answer {frozen_at_resume:?}"
    ));
    assert_eq!(
        status,
        200,
        "resume failed: {body}; log: {}",
        log.path().display()
    );
    assert_eq!(
        frozen_at_resume,
        Some(false),
        "the resume was answered before the kernel reported the session cgroup thawed; log: {}",
        log.path().display()
    );
    world.wait(
        "the agent and its helper to tick again",
        PATIENCE,
        &mut log,
        || {
            line_count(&adopted.ticks) > still.0 + 3
                && line_count(&adopted.helper_ticks) > still.1 + 3
        },
    );
    assert_eq!(
        (
            session_status(&world, &adopted.session),
            column(&world, "pause_mechanism", &adopted.session)
        ),
        ("running".to_string(), "NULL".to_string()),
        "the resumed session is not running, or still records a pause mechanism; log: {}",
        log.path().display()
    );
    assert!(
        tree_alive(&adopted) && world.started_agents().len() == 1,
        "pause and resume replaced the adopted execution; log: {}",
        log.path().display()
    );
}

/// The `pauseMechanism` the pause answer names for its (only) affected
/// session.
fn pause_mechanism_answered(body: &str) -> Option<String> {
    let answer: serde_json::Value = serde_json::from_str(body).ok()?;
    answer["affectedSessions"][0]["pauseMechanism"].as_str().map(str::to_string)
}

/// Every process of the tree rooted at `root`: its process group and every
/// descendant of it, with its state letter, read from one listing of
/// `/proc`. A descendant is attributed only through a parent no younger
/// than itself, so a recycled PID is not taken for a member.
fn tree_states(root: u32) -> Vec<(u32, char)> {
    struct Entry {
        pid: u32,
        ppid: u32,
        pgid: u32,
        start: u64,
        state: char,
    }
    let entries: Vec<Entry> = std::fs::read_dir("/proc")
        .map(|dir| {
            dir.filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
                .filter_map(|pid| {
                    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                    let fields: Vec<&str> =
                        stat[stat.rfind(')')? + 1..].split_whitespace().collect();
                    Some(Entry {
                        pid,
                        state: fields.first()?.chars().next()?,
                        ppid: fields.get(1)?.parse().ok()?,
                        pgid: fields.get(2)?.parse().ok()?,
                        start: fields.get(19)?.parse().ok()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let mut members: Vec<(u32, u64)> = entries
        .iter()
        .filter(|entry| entry.pid == root || entry.pgid == root)
        .map(|entry| (entry.pid, entry.start))
        .collect();
    let mut frontier = members.clone();
    while let Some((parent, parent_start)) = frontier.pop() {
        for child in entries.iter().filter(|e| e.ppid == parent && e.start >= parent_start) {
            if !members.iter().any(|(pid, _)| *pid == child.pid) {
                members.push((child.pid, child.start));
                frontier.push((child.pid, child.start));
            }
        }
    }
    entries
        .iter()
        .filter(|entry| members.iter().any(|(pid, _)| *pid == entry.pid))
        .map(|entry| (entry.pid, entry.state))
        .collect()
}

/// A daemon-launched session whose runner has no session cgroup is paused
/// by stopping its exact process tree with signals (Agent Session
/// Supervision §4, "Pausing and resuming a daemon-launched session", the
/// process-tree mechanism, operator decision 2026-12-08). Each part of the
/// decision's observation, on the real processes:
///
/// - the pause answers `200` only once every process of the agent's tree is
///   stopped: the agent, its terminal reader, the helper it started and
///   every other member of its process group and its descendants read `T`
///   right after the answer, with no wait; the answer and the recorded
///   paused state name `signal-stop`, and the session is `paused`;
/// - while paused, the tree makes no progress: neither the agent's ticks nor
///   its helper's advance;
/// - nothing outside the tree is stopped: the runner (the agent's parent)
///   and the daemon keep running;
/// - the resume answers `200` once no member reads `T` any more, the session
///   is `running` with no pause mechanism recorded, both the agent and its
///   helper go on, and the execution is the one that was paused.
///
/// The session gets no session cgroup the way a host without a reachable
/// systemd user manager gives it none: the daemon and the CLI run with
/// `XDG_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS` naming a directory of
/// the test's own that holds no user manager's socket, so `systemctl --user`
/// answers no one. The daemon then starts the runner as its own child
/// (`specs/Live-Upgrades.md` § Who starts the runner, rule 3), and the
/// runner, which cannot read whether its unit is delegated, runs the agent
/// without a session cgroup, records why in its manifest, and records the
/// agent's process tree. This is the production fallback path, not a
/// stand-in; the daemon itself is still started in a unit of the real user
/// manager by this test.
///
/// A pause that no mechanism can perform is not driven here: every process
/// of the tree is this user's, so no signal to it can be refused, and the
/// daemon's bound cannot be shortened from outside. The refusal and its undo
/// are covered on real processes by `ah_proc_contain`'s
/// `a_process_tree_is_stopped_and_continued_by_signals` (a zero bound) and
/// `a_member_that_cannot_stop_is_never_answered_paused` (a member thread that
/// cannot act on `SIGSTOP` within the bound).
#[test]
fn test_session_supervision_pause_without_session_cgroup_stops_the_tree() {
    let mut log = FailureLog::new(
        SUITE,
        "test_session_supervision_pause_without_session_cgroup_stops_the_tree",
    );
    require_user_manager();
    let mut world = World::new("ahrn");
    let no_manager = world.world.path().join("no-user-manager");
    std::fs::create_dir_all(&no_manager).expect("the directory without a user manager");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&no_manager, std::fs::Permissions::from_mode(0o700))
            .expect("mode");
    }
    world.extra_env = vec![
        (
            "XDG_RUNTIME_DIR".into(),
            no_manager.clone().into_os_string(),
        ),
        (
            "DBUS_SESSION_BUS_ADDRESS".into(),
            format!("unix:path={}", no_manager.join("bus").display()).into(),
        ),
    ];
    let files = write_interactive_agent(&world);
    world.start_daemon(&mut log);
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
    let reader_file = world.world.path().join("reader");
    let helper_file = world.world.path().join("helper");
    world.wait(
        "the agent and its helper to tick",
        PATIENCE,
        &mut log,
        || {
            world.started_agent().is_some()
                && read_pid(&reader_file).is_some()
                && read_pid(&helper_file).is_some()
                && line_count(&files.helper_ticks) > 2
        },
    );
    let (session, agent_pid) = world.started_agent().expect("the agent started");
    let agent_start = start_ticks(agent_pid).expect("the agent's start time");
    let reader_pid = read_pid(&reader_file).expect("the reader's pid");
    let helper_pid = read_pid(&helper_file).expect("the helper's pid");
    world.wait("the obligation to be live", PATIENCE, &mut log, || {
        world.obligation(&session).is_some_and(|row| row.observed_execution == "live")
    });
    let manifest_path = std::path::PathBuf::from(column(&world, "runner_manifest_id", &session));
    let mut manifest = serde_json::Value::Null;
    world.wait(
        "the runner to record its agent's process tree",
        PATIENCE,
        &mut log,
        || {
            manifest = std::fs::read(&manifest_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .unwrap_or_default();
            manifest["containment"]["process_tree"]["root_pid"].is_u64()
        },
    );
    let containment = manifest["containment"].clone();
    let root = u32::try_from(containment["process_tree"]["root_pid"].as_u64().unwrap_or(0))
        .expect("root pid");
    let runner_pid = u32::try_from(manifest["pid"].as_u64().unwrap_or(0)).expect("runner pid");
    let runner_start = start_ticks(runner_pid);
    log.note(&format!(
        "session {session}, agent {agent_pid} (reader {reader_pid}, helper {helper_pid}) in {}, \
         runner {runner_pid}, containment {containment:#}, tree {:?}",
        cgroup_of(agent_pid),
        tree_states(root)
    ));
    assert_eq!(
        containment["status"].as_str(),
        Some("unavailable"),
        "the runner has a session cgroup after all; log: {}",
        log.path().display()
    );
    let members = tree_states(root);
    assert!(
        [agent_pid, reader_pid, helper_pid]
            .iter()
            .all(|pid| members.iter().any(|(member, _)| member == pid))
            && !members.iter().any(|(member, _)| *member == runner_pid),
        "the recorded tree is not the agent's: {members:?}; log: {}",
        log.path().display()
    );
    let task = world
        .ledger_texts("SELECT task_id FROM sessions WHERE id = ?", &session)
        .into_iter()
        .next()
        .unwrap_or_default();
    let rest = rest_base(&world);

    let (status, body) = rest_call(
        reqwest::Method::POST,
        &format!("{rest}/api/v1/tasks/{task}/pause"),
        Some(serde_json::json!({})),
    );
    // Read at once: the answer must come only after every member stopped.
    let named_at_answer: Vec<Option<char>> = [agent_pid, reader_pid, helper_pid]
        .iter()
        .map(|pid| process_state(*pid))
        .collect();
    let tree_at_answer = tree_states(root);
    log.note(&format!(
        "POST pause: {status} {body}; agent, reader, helper {named_at_answer:?}; tree \
         {tree_at_answer:?}; runner {:?}",
        process_state(runner_pid)
    ));
    assert_eq!(
        status,
        200,
        "the pause of a session without a session cgroup failed: {body}; log: {}",
        log.path().display()
    );
    assert!(
        named_at_answer == vec![Some('T'); 3]
            && tree_at_answer.iter().all(|(_, state)| matches!(state, 'T' | 'Z')),
        "the pause was answered while a process of the tree still ran: agent, reader, helper \
         {named_at_answer:?}, tree {tree_at_answer:?}; log: {}",
        log.path().display()
    );
    assert_eq!(
        (
            pause_mechanism_answered(&body),
            column(&world, "pause_mechanism", &session),
            session_status(&world, &session)
        ),
        (
            Some("signal-stop".to_string()),
            "signal-stop".to_string(),
            "paused".to_string()
        ),
        "the answer or the recorded paused state does not name the signal stop: {body}; log: {}",
        log.path().display()
    );
    let paused_at = (line_count(&files.ticks), line_count(&files.helper_ticks));
    std::thread::sleep(Duration::from_secs(3));
    let still = (line_count(&files.ticks), line_count(&files.helper_ticks));
    log.note(&format!(
        "ticks (agent, helper) at the pause {paused_at:?}, 3 s later {still:?}; runner state {:?}",
        process_state(runner_pid)
    ));
    assert_eq!(
        still,
        paused_at,
        "the paused agent or its helper kept running; log: {}",
        log.path().display()
    );
    assert!(
        start_ticks(runner_pid) == runner_start
            && process_state(runner_pid).is_some_and(|state| state != 'T')
            && unit_active(&world.daemon_unit),
        "the pause reached the runner or the daemon; log: {}",
        log.path().display()
    );

    let (status, body) = rest_call(
        reqwest::Method::POST,
        &format!("{rest}/api/v1/tasks/{task}/resume"),
        Some(serde_json::json!({})),
    );
    let tree_at_resume = tree_states(root);
    log.note(&format!(
        "POST resume: {status} {body}; tree {tree_at_resume:?}"
    ));
    assert_eq!(
        status,
        200,
        "resume failed: {body}; log: {}",
        log.path().display()
    );
    assert!(
        !tree_at_resume.is_empty() && tree_at_resume.iter().all(|(_, state)| *state != 'T'),
        "the resume was answered while a process of the tree was still stopped: \
         {tree_at_resume:?}; log: {}",
        log.path().display()
    );
    world.wait(
        "the agent and its helper to tick again",
        PATIENCE,
        &mut log,
        || line_count(&files.ticks) > still.0 + 3 && line_count(&files.helper_ticks) > still.1 + 3,
    );
    assert_eq!(
        (
            session_status(&world, &session),
            column(&world, "pause_mechanism", &session),
            start_ticks(agent_pid) == Some(agent_start),
            world.started_agents().len()
        ),
        ("running".to_string(), "NULL".to_string(), true, 1),
        "the resumed session is not running, still records a pause mechanism, or its execution \
         was replaced; log: {}",
        log.path().display()
    );
    let _ = std::fs::write(&world.stop, b"");
}

/// What stop and cancel of an adopted runner must leave: the runner's exact
/// tree gone when the request returns, the session's row `row_status`, the
/// epoch unchanged, no recovery attempt and no second agent. (The latest
/// runner report is logged, not asserted: no production path commits a
/// terminal obligation yet, M5.)
fn assert_ended_exactly(world: &World, adopted: &Adopted, row_status: &str, log: &mut FailureLog) {
    assert!(
        tree_gone(adopted),
        "the request returned before the adopted runner's tree was gone (runner {:?}, agent {:?}, \
         reader {:?}, unit active {}); log: {}",
        start_ticks(adopted.runner_pid),
        start_ticks(adopted.agent_pid),
        start_ticks(adopted.reader_pid),
        unit_active(&adopted.unit),
        log.path().display()
    );
    assert!(
        unit_active(&world.daemon_unit),
        "the daemon went with the session's tree; log: {}",
        log.path().display()
    );
    world.wait("the session row to settle", PATIENCE, log, || {
        session_status(world, &adopted.session) == row_status
    });
    let after = world.obligation(&adopted.session).expect("the obligation");
    let report = column(world, "latest_heartbeat_json", &adopted.session);
    log.note(&format!(
        "obligation after the end: {after:?}; latest report {report}"
    ));
    assert_eq!(
        after.execution_epoch,
        adopted.execution_epoch,
        "the end moved the obligation's epoch; log: {}",
        log.path().display()
    );
    let attempts = world.ledger_texts(
        "SELECT CAST(COUNT(*) AS TEXT) FROM session_recovery_attempts WHERE session_id = ?",
        &adopted.session,
    );
    assert_eq!(
        attempts,
        vec!["0".to_string()],
        "the end started a recovery; log: {}",
        log.path().display()
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        world.started_agents().len(),
        1,
        "another agent was started after the end; log: {}",
        log.path().display()
    );
}

/// `POST /sessions/{id}/stop` ends the adopted runner's exact tree before it
/// answers, and the session is `stopped`.
#[test]
fn test_session_supervision_adopted_runner_stops_its_exact_tree() {
    let mut log = FailureLog::new(
        SUITE,
        "test_session_supervision_adopted_runner_stops_its_exact_tree",
    );
    require_user_manager();
    let mut world = World::new("ahrs");
    let adopted = adopt_after_daemon_loss(&mut world, &mut log);
    let (status, body) = rest_call(
        reqwest::Method::POST,
        &format!("{}/api/v1/sessions/{}/stop", adopted.rest, adopted.session),
        None,
    );
    log.note(&format!("POST stop: {status} {body}"));
    assert!(
        (200..300).contains(&status),
        "stop failed: {status} {body}; log: {}",
        log.path().display()
    );
    assert_ended_exactly(&world, &adopted, "stopped", &mut log);
}

/// `DELETE /tasks/{id}` (cancel) ends the adopted runner's exact tree before
/// it answers, and the session is `cancelled`.
#[test]
fn test_session_supervision_adopted_runner_cancels_its_exact_tree() {
    let mut log = FailureLog::new(
        SUITE,
        "test_session_supervision_adopted_runner_cancels_its_exact_tree",
    );
    require_user_manager();
    let mut world = World::new("ahrc");
    let adopted = adopt_after_daemon_loss(&mut world, &mut log);
    let (status, body) = rest_call(
        reqwest::Method::DELETE,
        &format!("{}/api/v1/tasks/{}", adopted.rest, adopted.task),
        None,
    );
    log.note(&format!("DELETE task: {status} {body}"));
    assert!(
        (200..300).contains(&status),
        "cancel failed: {status} {body}; log: {}",
        log.path().display()
    );
    assert_ended_exactly(&world, &adopted, "cancelled", &mut log);
}

/// How long a stop or cancel of a frozen session may take: well under the
/// runner unit's stop timeout (systemd's default `TimeoutStopSec=` of 90 s),
/// so an answer that only came after the user manager escalated to `SIGKILL`
/// over processes that cannot act on `SIGTERM` while frozen fails.
const FROZEN_END_BOUND: Duration = Duration::from_secs(45);

/// Pause the adopted session, require the kernel to report its session
/// cgroup frozen, then end it with `end` (a stop or a cancel) and require the
/// same as the stop and cancel tests, plus: the request answers within
/// [`FROZEN_END_BOUND`], the helper the agent started is gone too, and
/// nothing is left frozen (the session cgroup is removed, or reports
/// `frozen 0`). The frozen tree is not thawed first: thawing would let the
/// agent run work after the operator asked it to stop.
fn end_frozen_session(
    world: &World,
    adopted: &Adopted,
    end: (reqwest::Method, String),
    row_status: &str,
    log: &mut FailureLog,
) {
    world.wait("the agent's helper to tick", PATIENCE, log, || {
        line_count(&adopted.helper_ticks) > 2
    });
    let session_cgroup = std::path::Path::new("/sys/fs/cgroup")
        .join(cgroup_of(adopted.agent_pid).trim_start_matches('/'));
    let (status, body) = rest_call(
        reqwest::Method::POST,
        &format!("{}/api/v1/tasks/{}/pause", adopted.rest, adopted.task),
        Some(serde_json::json!({})),
    );
    log.note(&format!("POST pause: {status} {body}"));
    assert_eq!(
        (
            status,
            cgroup_frozen(adopted.agent_pid),
            cgroup_frozen(adopted.helper_pid)
        ),
        (200, Some(true), Some(true)),
        "the session was not frozen before its end: {body}; log: {}",
        log.path().display()
    );
    let ticks_frozen = (
        line_count(&adopted.ticks),
        line_count(&adopted.helper_ticks),
    );

    let started = std::time::Instant::now();
    let (method, url) = end;
    let (status, body) = rest_call(method.clone(), &url, None);
    let took = started.elapsed();
    log.note(&format!("{method} {url}: {status} {body} after {took:?}"));
    assert!(
        (200..300).contains(&status),
        "ending the frozen session failed: {status} {body}; log: {}",
        log.path().display()
    );
    assert!(
        took < FROZEN_END_BOUND,
        "ending the frozen session took {took:?}, not under {FROZEN_END_BOUND:?}; log: {}",
        log.path().display()
    );
    assert_ended_exactly(world, adopted, row_status, log);
    let events = std::fs::read_to_string(session_cgroup.join("cgroup.events")).ok();
    log.note(&format!(
        "session cgroup {} after the end: {events:?}",
        session_cgroup.display()
    ));
    assert!(
        start_ticks(adopted.helper_pid).is_none()
            && events
                .as_deref()
                .is_none_or(|events| !events.lines().any(|line| line.trim() == "frozen 1")),
        "the frozen session's helper outlived its end, or its cgroup is left frozen; log: {}",
        log.path().display()
    );
    // Nothing of the tree ran between the freeze and its end: it was killed
    // frozen, not thawed first.
    assert_eq!(
        (
            line_count(&adopted.ticks),
            line_count(&adopted.helper_ticks)
        ),
        ticks_frozen,
        "the frozen tree ran again before it was ended; log: {}",
        log.path().display()
    );
}

/// `POST /sessions/{id}/stop` of a paused (frozen) adopted session ends its
/// exact tree, frozen, before it answers and well under the unit's stop
/// timeout, and leaves nothing frozen.
#[test]
fn test_session_supervision_adopted_runner_stops_while_paused() {
    let mut log = FailureLog::new(
        SUITE,
        "test_session_supervision_adopted_runner_stops_while_paused",
    );
    require_user_manager();
    let mut world = World::new("ahps");
    let adopted = adopt_after_daemon_loss(&mut world, &mut log);
    let url = format!("{}/api/v1/sessions/{}/stop", adopted.rest, adopted.session);
    end_frozen_session(
        &world,
        &adopted,
        (reqwest::Method::POST, url),
        "stopped",
        &mut log,
    );
}

/// `DELETE /tasks/{id}` (cancel) of a paused (frozen) adopted session ends
/// its exact tree as the stop does.
#[test]
fn test_session_supervision_adopted_runner_cancels_while_paused() {
    let mut log = FailureLog::new(
        SUITE,
        "test_session_supervision_adopted_runner_cancels_while_paused",
    );
    require_user_manager();
    let mut world = World::new("ahpc");
    let adopted = adopt_after_daemon_loss(&mut world, &mut log);
    let url = format!("{}/api/v1/tasks/{}", adopted.rest, adopted.task);
    end_frozen_session(
        &world,
        &adopted,
        (reqwest::Method::DELETE, url),
        "cancelled",
        &mut log,
    );
}

/// A viewer that detaches from the adopted session's terminal stops nothing:
/// the runner, its agent and the session keep running, and the terminal
/// still takes input.
#[test]
fn test_session_supervision_adopted_runner_survives_viewer_detach() {
    let mut log = FailureLog::new(
        SUITE,
        "test_session_supervision_adopted_runner_survives_viewer_detach",
    );
    require_user_manager();
    let mut world = World::new("ahrv");
    let adopted = adopt_after_daemon_loss(&mut world, &mut log);
    let line = "viewer-before-detach";
    let (seen, _) = pty_viewer_sees(&adopted, &format!("agent-got:{line}"), PATIENCE, || {
        let (status, body) = rest_call(
            reqwest::Method::POST,
            &format!("{}/api/v1/sessions/{}/input", adopted.rest, adopted.session),
            Some(serde_json::json!({"kind": "prompt", "payload": line})),
        );
        assert_eq!(status, 200, "REST input refused: {body}");
    });
    assert!(
        seen,
        "the viewer saw no output before it detached; log: {}",
        log.path().display()
    );
    // The viewer has detached (its connection is closed).
    std::thread::sleep(Duration::from_secs(5));
    assert!(
        tree_alive(&adopted),
        "the viewer's detach ended the adopted execution; log: {}",
        log.path().display()
    );
    assert_eq!(
        session_status(&world, &adopted.session),
        "running",
        "the viewer's detach changed the session; log: {}",
        log.path().display()
    );
    // Terminal control is not the viewer's: it still reaches the agent.
    input_reaches_agent(&world, &adopted, "input-after-viewer-detach", &mut log);
}
