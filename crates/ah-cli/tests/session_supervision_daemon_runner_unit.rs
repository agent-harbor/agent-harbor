// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §3.2 rule 3 and milestone M4 (deliverable 1):
//! the runner of a session the daemon launches is a transient systemd user
//! service of its own, not the daemon's child in the daemon's unit
//! (`specs/Live-Upgrades.md` § Who starts the runner, rules 1 and 2).
//!
//! The daemon is the real `ah server start` of this build, hosted in a
//! transient user service the test starts with `Delegate=yes`, as the CLI's
//! autostart registration and the NixOS and Home Manager modules host it, so
//! stopping it is the user manager's real stop of a unit
//! (`KillMode=control-group`). The launch is the real supervised launch,
//! `ah claude --supervised --detach`, which asks that daemon
//! (`LaunchSupervisedSession`); the daemon commits the obligation and starts
//! the runner. The test then checks:
//!
//! 1. the runner's main process is in the unit
//!    `ah-runner-<session id>-1.service` (its `/proc/<pid>/cgroup`), a
//!    service whose `Delegate` the user manager reports `yes`;
//! 2. the agent runs in the session cgroup inside that unit, beside the
//!    runner's own leaf;
//! 3. a value of the daemon's environment, with a line break in it, reached
//!    the runner unchanged (its `/proc/<pid>/environ`) through the file
//!    the daemon wrote, which is gone, and appears nowhere in
//!    `systemctl --user show` of the unit, whose command line names the
//!    environment mode and not the value;
//! 4. stopping the daemon's unit, and starting the daemon again, leaves the
//!    runner and the agent running with the same identities.
//!
//! Stand-in, and why it is allowed: the **agent** is a `sh` script behind
//! the production `AH_CLAUDE_BINARY` seam, because no provider is reachable
//! from the test (no credentials, no network); it records its session id and
//! pid and stays alive until the test writes its stop file. Everything else
//! is the real binary: the daemon, the launcher, the runner, the user
//! manager. The test fails with the remedy when no systemd user manager
//! answers. It stops only the units it started, by their exact names.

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

use std::path::Path;
use std::time::Duration;

use ah_process_output::ReliableOutput as _;
use failure_log::FailureLog;
use supervised_daemon_world::{
    PATIENCE, PROBE, World, cgroup_of, require_user_manager, start_ticks, systemctl, unit_active,
    unit_main_pid, unit_property, wait_for,
};

const SUITE: &str = "session-supervision-daemon-runner-unit";
const NAME: &str = "test_session_supervision_daemon_started_runner_is_its_own_unit";

#[test]
fn test_session_supervision_daemon_started_runner_is_its_own_unit() {
    let mut log = FailureLog::new(SUITE, NAME);
    require_user_manager();
    let mut world = World::new("ahsu");
    world.start_daemon(&mut log);

    // The real supervised launch, through the daemon this world runs.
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
    wait_for("the agent to start", PATIENCE, &mut log, || {
        world.started_agent().is_some()
    });
    let (session, agent_pid) = world.started_agent().expect("the agent started");
    log.note(&format!("session {session}, agent pid {agent_pid}"));
    let unit = format!("ah-runner-{session}-1");
    world.units.0.push(unit.clone());

    // 1. The runner is the main process of a delegated unit of its own.
    let runner_pid = unit_main_pid(&unit).unwrap_or_else(|| {
        panic!(
            "no unit {unit}.service has a main process; log: {}",
            log.path().display()
        )
    });
    let runner_start = start_ticks(runner_pid).expect("the runner's start time");
    let runner_cgroup = cgroup_of(runner_pid);
    log.note(&format!("runner {runner_pid} cgroup {runner_cgroup}"));
    let unit_segment = format!("/{unit}.service/");
    assert!(
        runner_cgroup.contains(&unit_segment),
        "the runner's cgroup {runner_cgroup} is not inside {unit}.service; log: {}",
        log.path().display()
    );
    assert!(
        !runner_cgroup.contains(&format!("/{}.service", world.daemon_unit)),
        "the runner is in the daemon's unit: {runner_cgroup}"
    );
    assert_eq!(
        unit_property(&unit, "Delegate"),
        "yes",
        "Delegate of {unit}"
    );
    assert_eq!(unit_property(&unit, "Type"), "exec", "Type of {unit}");

    // 2. The agent runs in the session cgroup inside the runner's unit,
    // beside the runner's own leaf.
    let unit_root =
        &runner_cgroup[..runner_cgroup.find(&unit_segment).expect("segment") + unit_segment.len()];
    let agent_cgroup = cgroup_of(agent_pid);
    log.note(&format!("agent {agent_pid} cgroup {agent_cgroup}"));
    assert!(
        agent_cgroup.starts_with(unit_root) && agent_cgroup != runner_cgroup,
        "the agent's cgroup {agent_cgroup} is not a session cgroup inside {unit_root} (the \
         runner is in {runner_cgroup}); log: {}",
        log.path().display()
    );
    let session_cgroup = Path::new("/sys/fs/cgroup").join(agent_cgroup.trim_start_matches('/'));
    let members = std::fs::read_to_string(session_cgroup.join("cgroup.procs")).unwrap_or_default();
    assert!(
        !members.lines().any(|member| member.trim() == runner_pid.to_string()),
        "the runner shares its agent's session cgroup"
    );

    // 3. The environment went through the file, not the unit's properties.
    let environ = std::fs::read(format!("/proc/{runner_pid}/environ")).expect("runner environ");
    let expected = format!("{PROBE}={}", world.probe_value).into_bytes();
    assert!(
        environ.split(|byte| *byte == 0).any(|entry| entry == expected.as_slice()),
        "the runner's environment lacks {PROBE} with its line break; log: {}",
        log.path().display()
    );
    let env_file = world.world.ah_home().join("s").join("runners").join(format!("{unit}.env"));
    assert!(
        !env_file.exists(),
        "the runner's environment file {} is still there",
        env_file.display()
    );
    let shown = systemctl(&["show"], &unit);
    let shown_text = String::from_utf8_lossy(&shown.stdout).into_owned();
    log.note(&format!("systemctl --user show {unit}:\n{shown_text}"));
    assert!(shown.status.success(), "systemctl show {unit} failed");
    let token = world.probe_value.rsplit(' ').next().expect("token");
    assert!(
        !shown_text.contains(token) && !shown_text.contains(PROBE),
        "the unit's properties show the launch environment; log: {}",
        log.path().display()
    );
    assert!(
        shown_text.lines().any(|line| line.starts_with("ExecStart=")
            && line.contains(ah_proc_contain::runner_env::ARGUMENT)),
        "the unit's command does not take its environment from the file"
    );

    // 4. Stopping the daemon's unit, and starting the daemon again, leaves the
    // runner and its agent running.
    world.stop_daemon(&mut log);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        start_ticks(runner_pid),
        Some(runner_start),
        "the runner ended with the daemon's unit; log: {}",
        log.path().display()
    );
    assert!(unit_active(&unit), "{unit} stopped with the daemon's unit");
    assert!(
        start_ticks(agent_pid).is_some(),
        "the agent ended with the daemon's unit"
    );
    world.start_daemon(&mut log);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        start_ticks(runner_pid),
        Some(runner_start),
        "the runner ended when the daemon started again; log: {}",
        log.path().display()
    );
    assert!(
        unit_active(&unit),
        "{unit} stopped when the daemon started again"
    );
    world.stop_daemon(&mut log);

    // The agent ends; its runner and the runner's unit go with it.
    std::fs::write(&world.stop, b"").expect("write the stop file");
    wait_for("the runner unit to end", PATIENCE, &mut log, || {
        !unit_active(&unit)
    });
}
