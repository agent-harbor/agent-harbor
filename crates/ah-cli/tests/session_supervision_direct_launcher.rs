// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M4, deliverable 2: a direct `ah <agent>` launch
//! routed through the daemon's supervised launch (§3.2;
//! `ah <agent> --supervised`, or `supervision.launch = true`).
//!
//! - `test_session_supervision_direct_launcher_detach_keeps_runner`: the
//!   initiating `ah claude --supervised`, run in the foreground on a
//!   terminal, asks the daemon for the session and becomes its viewer (the
//!   same process, exec'd into `ah session attach --launched <id>`). Closing
//!   its terminal (`SIGHUP`, what the kernel sends when a pane closes) ends
//!   only the viewer (Live-Upgrades.md § What the foreground viewer still
//!   owes, OD-1): the runner's unit keeps the same main process, the agent
//!   keeps running, and the obligation stays `live` and `progressing` under
//!   the same epoch and identity. A second client (`ah session attach <id>`)
//!   then attaches to the same execution: it draws the marker the agent
//!   printed with its own pid. Input is not checked: the daemon's task runs
//!   the agent single-turn, without a terminal (`claude --print`), so no
//!   keystroke reaches it (an open question of M4 deliverable 2).
//! - `test_session_supervision_direct_launch_records_a_managed_obligation`:
//!   `ah claude --supervised --detach` records a `managed` obligation that is
//!   `live`, whose verified identity is the runner the daemon started, the
//!   main process of its own unit `ah-runner-<id>-1.service`; the same launch
//!   without `--supervised` (the unmanaged default, §3.2 "The CLI") claims
//!   no ledger row (deliverable 2: "Until a surface is routed it stays
//!   unmanaged ... and claims no ledger row"); and a supervised launch whose
//!   configuration grants the Manager an auto-answer category
//!   (`[manager] auto-answer`), which the request cannot carry yet, is
//!   refused before anything starts instead of running without it.
//!
//! The world (`common/supervised_daemon_world.rs`) is the real daemon of this
//! build hosted in a delegated transient user service, the real launcher,
//! runner, viewer and user manager. Stand-in, and why it is allowed: the
//! **agent** is a `sh` script behind the production `AH_CLAUDE_BINARY` seam,
//! because no provider is reachable from the test (no credentials, no
//! network). The ledger is read from the daemon's own `daemon.sqlite` with
//! the key the namespace injects, as any process of the user outside a
//! sandbox may. The tests fail with the remedy when no systemd user manager
//! answers, and stop only the units they started, by their exact names.

#![cfg(target_os = "linux")]

#[path = "common/attached_viewer.rs"]
mod attached_viewer;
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

use std::path::PathBuf;
use std::time::Duration;

use ah_process_output::ReliableOutput as _;
use attached_viewer::Viewer;
use failure_log::FailureLog;
use supervised_daemon_world::{
    ObligationRow, PATIENCE, World, cgroup_of, cmdline_of, require_user_manager, start_ticks,
    unit_active, unit_main_pid,
};

const SUITE: &str = "session-supervision-direct-launcher";

/// What the stand-in agent prints once it runs, for a viewer to draw.
const READY: &str = "DIRECT-LAUNCH-AGENT-READY";

/// The runtime directory the viewers look for session sockets under: the
/// user's own, since the daemon's runner units are the user manager's.
fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", nix::unistd::getuid())))
}

/// The session id a detached launch prints: the supervised launch prints
/// the bare id, the unsupervised one a `session   <id>` line among others.
fn printed_session(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    lines
        .iter()
        .find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("session")).then(|| words.next()).flatten()
        })
        .or_else(|| lines.first().copied())
        .unwrap_or_default()
        .to_string()
}

/// The obligation of `session`, waiting until it is `live` (the daemon
/// answers a supervised launch only then, so it should be at once).
fn live_obligation(world: &World, session: &str, log: &mut FailureLog) -> ObligationRow {
    let mut last = None;
    world.wait("the obligation to be live", PATIENCE, log, || {
        last = world.obligation(session);
        last.as_ref().is_some_and(|row| row.observed_execution == "live")
    });
    let row = last.expect("an obligation");
    log.note(&format!("obligation of {session}: {row:?}"));
    row
}

#[test]
fn test_session_supervision_direct_launcher_detach_keeps_runner() {
    const NAME: &str = "test_session_supervision_direct_launcher_detach_keeps_runner";
    let mut log = FailureLog::new(SUITE, NAME);
    require_user_manager();
    let mut world = World::new("ahdl");
    // The agent prints a marker naming its own pid, so a viewer that draws
    // it shows this execution and no other, and runs until the stop file
    // exists. Its record (`agent.stderr`, copied into the failure log on a
    // failure) says whether it had a terminal and why it ended.
    let trace = world.world.path().join("agent.stderr");
    world.write_agent(&format!(
        "exec 2>>'{trace}'\n\
         trap 'echo SIGTERM >&2; exit 143' TERM\n\
         trap 'echo SIGHUP >&2; exit 129' HUP\n\
         echo \"tty: $(tty)\" >&2\n\
         echo \"{READY}-$$\"\n\
         i=0\n\
         while [ ! -e '{stop}' ] && [ $i -lt 1500 ]; do sleep 0.2; i=$((i+1)); done\n\
         echo 'stop file' >&2\n\
         exit 0\n",
        trace = trace.display(),
        stop = world.stop.display(),
    ));
    world.start_daemon(&mut log);

    // The real foreground launch, on a terminal of its own.
    let mut launch = world.ah();
    launch
        .args(["claude", "--supervised", "--no-sandbox"])
        .args(["--working-copy", "in-place", "--cwd"])
        .arg(&world.repo)
        .arg("say something");
    let mut first = Viewer::on_pty(launch, &world.world.path().join("launcher.stderr"));
    let launcher_pid = first.pid();
    world.wait("the agent to start", PATIENCE, &mut log, || {
        world.started_agent().is_some()
    });
    let (session, agent_pid) = world.started_agent().expect("the agent started");
    let unit = format!("ah-runner-{session}-1");
    world.units.0.push(unit.clone());
    log.note(&format!(
        "session {session}, agent pid {agent_pid}, launcher {launcher_pid}"
    ));

    // The launcher became the session's viewer, in the same process.
    world.wait(
        "the launcher to become the viewer",
        PATIENCE,
        &mut log,
        || cmdline_of(launcher_pid).contains(&format!("session attach --launched {session}")),
    );
    let marker = format!("{READY}-{agent_pid}");
    world.wait(
        "the first viewer to draw the agent",
        PATIENCE,
        &mut log,
        || first.screen_text().contains(&marker) || !first.still_running(),
    );
    if !first.screen_text().contains(&marker) {
        world.note_diagnostics(&mut log);
        log.note(&format!("first viewer's screen:\n{}", first.screen_text()));
        for (what, sql) in [
            ("session status", "SELECT status FROM sessions WHERE id = ?"),
            (
                "direct session origin",
                "SELECT origin_device_id FROM direct_sessions WHERE session_id = ?",
            ),
            (
                "attach decisions",
                "SELECT decision || ':' || reason_code || ':' || verb FROM policy_decision_log \
                 ORDER BY decided_at DESC LIMIT 5",
            ),
        ] {
            let texts = world.ledger_texts(sql, &session);
            log.note(&format!("{what}: {texts:?}"));
        }
        let show = world
            .ah()
            .args(["session", "show", &session, "--json"])
            .reliable_output()
            .expect("run ah session show");
        log.output("ah session show --json", &show);
        panic!(
            "the viewer ended before it drew the agent; log: {}",
            log.path().display()
        );
    }

    let runner_pid = unit_main_pid(&unit).unwrap_or_else(|| {
        panic!(
            "no unit {unit}.service has a main process; log: {}",
            log.path().display()
        )
    });
    let runner_start = start_ticks(runner_pid).expect("the runner's start time");
    assert!(
        cgroup_of(runner_pid).contains(&format!("/{unit}.service/")),
        "the runner is not in its own unit: {}; log: {}",
        cgroup_of(runner_pid),
        log.path().display()
    );
    let before = live_obligation(&world, &session, &mut log);
    assert_eq!(
        before.management_mode,
        "managed",
        "log: {}",
        log.path().display()
    );

    // Close the initiating terminal: only the viewer ends.
    first.hang_up();
    let status = first.exit_code(Duration::from_secs(60));
    log.note(&format!("first viewer exit after SIGHUP: {status:?}"));
    assert!(
        status.is_some(),
        "the viewer did not end when its terminal hung up; log: {}",
        log.path().display()
    );
    drop(first);
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        unit_active(&unit),
        "{unit} ended with the viewer; log: {}",
        log.path().display()
    );
    assert_eq!(
        unit_main_pid(&unit),
        Some(runner_pid),
        "the runner of {unit} changed; log: {}",
        log.path().display()
    );
    assert_eq!(
        start_ticks(runner_pid),
        Some(runner_start),
        "the runner ended with the viewer; log: {}",
        log.path().display()
    );
    assert!(
        start_ticks(agent_pid).is_some(),
        "the agent ended with the viewer; log: {}",
        log.path().display()
    );
    let after = world.obligation(&session).expect("the obligation is still there");
    log.note(&format!("obligation after the viewer closed: {after:?}"));
    assert_eq!(
        (
            after.observed_execution.as_str(),
            after.desired_progress.as_str()
        ),
        ("live", "progressing"),
        "the obligation stopped progressing when the viewer closed; log: {}",
        log.path().display()
    );
    assert_eq!(
        (after.execution_epoch, after.process_id),
        (before.execution_epoch, before.process_id),
        "the obligation names another execution; log: {}",
        log.path().display()
    );

    // A second client attaches to the same execution: it draws the marker
    // that names the agent process the first viewer showed.
    let second = Viewer::start_as(&world.world, &runtime_dir(), &session, 5_000, false);
    world.wait(
        "the second viewer to draw the agent",
        PATIENCE,
        &mut log,
        || second.screen_text().contains(&marker),
    );
    assert_eq!(
        world.started_agents(),
        vec![(session.clone(), agent_pid)],
        "the session was launched again; log: {}",
        log.path().display()
    );

    // The agent ends; its runner and the runner's unit go with it.
    std::fs::write(&world.stop, b"").expect("write the stop file");
    world.wait("the runner unit to end", PATIENCE, &mut log, || {
        !unit_active(&unit)
    });
    drop(second);
}

/// Ends the stand-in agents and waits, for a bounded time, until the
/// detached runners named in it are gone, when it is dropped: also when the
/// test fails, and before the world (declared earlier) stops its daemon unit.
/// A detached runner of an unmanaged launch is not in any unit the world
/// stops, and one that loses its daemon starts another, which would outlive
/// the test and recreate the world's directory.
struct EndAgents {
    stop: PathBuf,
    runners: Vec<u32>,
}

impl Drop for EndAgents {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.stop, b"");
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while self.runners.iter().any(|pid| start_ticks(*pid).is_some())
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// `ah claude [--supervised] --detach` in the world's repository.
fn detached_launch(world: &World, supervised: bool) -> std::process::Output {
    let mut command = world.ah();
    command.arg("claude");
    if supervised {
        command.arg("--supervised");
    }
    command
        .args([
            "--detach",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--cwd",
        ])
        .arg(&world.repo)
        .arg("say something")
        .reliable_output()
        .expect("run ah claude --detach")
}

#[test]
fn test_session_supervision_direct_launch_records_a_managed_obligation() {
    const NAME: &str = "test_session_supervision_direct_launch_records_a_managed_obligation";
    let mut log = FailureLog::new(SUITE, NAME);
    require_user_manager();
    let mut world = World::new("ahdo");
    let mut end_agents = EndAgents {
        stop: world.stop.clone(),
        runners: Vec::new(),
    };
    world.start_daemon(&mut log);

    // 1. The supervised launch.
    let output = detached_launch(&world, true);
    log.output("ah claude --supervised --detach", &output);
    assert!(
        output.status.success(),
        "the supervised launch failed; log: {}",
        log.path().display()
    );
    let session = printed_session(&output);
    assert!(
        !session.is_empty(),
        "no session id printed; log: {}",
        log.path().display()
    );
    let unit = format!("ah-runner-{session}-1");
    world.units.0.push(unit.clone());
    world.wait("the supervised agent to start", PATIENCE, &mut log, || {
        world.agent_of(&session).is_some()
    });

    let runner_pid = unit_main_pid(&unit).unwrap_or_else(|| {
        panic!(
            "no unit {unit}.service has a main process; log: {}",
            log.path().display()
        )
    });
    let runner_start = start_ticks(runner_pid).expect("the runner's start time");
    let runner_cgroup = cgroup_of(runner_pid);
    log.note(&format!("runner {runner_pid} cgroup {runner_cgroup}"));
    assert!(
        runner_cgroup.contains(&format!("/{unit}.service/"))
            && !runner_cgroup.contains(&format!("/{}.service", world.daemon_unit)),
        "the runner is not in a unit of its own: {runner_cgroup}; log: {}",
        log.path().display()
    );

    let obligation = live_obligation(&world, &session, &mut log);
    assert_eq!(
        obligation.management_mode,
        "managed",
        "log: {}",
        log.path().display()
    );
    assert_eq!(
        (
            obligation.start_phase.as_str(),
            obligation.desired_progress.as_str()
        ),
        ("live", "progressing"),
        "log: {}",
        log.path().display()
    );
    assert_eq!(
        (
            obligation.process_id,
            obligation.process_birth_identity.as_deref()
        ),
        (
            Some(i64::from(runner_pid)),
            Some(format!("linux-starttime:{runner_start}").as_str())
        ),
        "the obligation's identity is not the runner of {unit}; log: {}",
        log.path().display()
    );

    // 2. The same launch without `--supervised` stays unmanaged: it runs, and
    // claims no ledger row.
    let output = detached_launch(&world, false);
    log.output("ah claude --detach", &output);
    assert!(
        output.status.success(),
        "the unmanaged launch failed; log: {}",
        log.path().display()
    );
    let unmanaged = printed_session(&output);
    assert!(
        !unmanaged.is_empty() && unmanaged != session,
        "the unmanaged launch printed {unmanaged:?}; log: {}",
        log.path().display()
    );
    world.units.0.push(format!("ah-runner-{unmanaged}"));
    // The unmanaged launch's runner, as the launch names it (`detached: pid
    // N`), so the test can wait for it to end before it stops the daemon: a
    // runner that loses its daemon starts another one, which would outlive
    // the test.
    let unmanaged_runner: Option<u32> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.trim().strip_prefix("detached: pid "))
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
    log.note(&format!("unmanaged runner {unmanaged_runner:?}"));
    end_agents.runners.extend(unmanaged_runner);
    world.wait("the unmanaged agent to start", PATIENCE, &mut log, || {
        world.agent_of(&unmanaged).is_some()
    });
    // Give a late writer (the runner's registration with the daemon) time to
    // claim a row, if anything would.
    std::thread::sleep(Duration::from_secs(3));
    let claimed = world.obligation(&unmanaged);
    log.note(&format!(
        "obligation of the unmanaged {unmanaged}: {claimed:?}"
    ));
    assert_eq!(
        claimed,
        None,
        "an unmanaged direct launch claimed a ledger row; log: {}",
        log.path().display()
    );

    // 3. A setting the launch resolves from its configuration, which the
    // request cannot carry yet (the Manager's auto-answer grant, here from the
    // repository layer), refuses the supervised launch before anything
    // starts, as the flag does; it is not dropped. (`AH_AUTO_ANSWER` cannot
    // be used: any value of it fails every configuration load,
    // `issues/2026-12-04-ah-auto-answer-in-the-environment-fails-every-configuration-load.org`.)
    let agents_before = world.started_agents().len();
    let layer = world.repo.join(".agents");
    std::fs::create_dir_all(&layer).expect("repository configuration directory");
    std::fs::write(
        layer.join("config.toml"),
        "[manager]\nauto-answer = [\"questions\"]\n",
    )
    .expect("write the repository configuration");
    let output = detached_launch(&world, true);
    log.output(
        "ah claude --supervised --detach ([manager] auto-answer)",
        &output,
    );
    if output.status.success() {
        // Not refused after all: stop the runner unit it started too.
        world.units.0.push(format!("ah-runner-{}-1", printed_session(&output)));
    }
    assert!(
        !output.status.success()
            && String::from_utf8_lossy(&output.stderr).contains("auto-answer grant"),
        "a supervised launch dropped the configured auto-answer grant; log: {}",
        log.path().display()
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        world.started_agents().len(),
        agents_before,
        "the refused launch started an agent; log: {}",
        log.path().display()
    );

    std::fs::write(&world.stop, b"").expect("write the stop file");
    world.wait(
        "the supervised runner unit to end",
        PATIENCE,
        &mut log,
        || !unit_active(&unit),
    );
    world.wait("the unmanaged runner to end", PATIENCE, &mut log, || {
        unmanaged_runner.is_none_or(|pid| start_ticks(pid).is_none())
    });
}
