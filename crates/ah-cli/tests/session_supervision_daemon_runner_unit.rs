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
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput as _;
use failure_log::FailureLog;
use scratch_home::ScratchWorld;

const SUITE: &str = "session-supervision-daemon-runner-unit";
const NAME: &str = "test_session_supervision_daemon_started_runner_is_its_own_unit";

/// How long a step may take on a loaded host (a cold debug daemon takes tens
/// of seconds to start).
const PATIENCE: Duration = Duration::from_secs(240);

/// The daemon's environment variable whose value the runner must receive
/// unchanged. Not an `AH_` name, so nothing the launch scrubs by prefix
/// takes it.
const PROBE: &str = "SUPERVISION_RUNNER_ENV_PROBE";

/// The units this test started, stopped by exact name when it ends.
struct Units(Vec<String>);

impl Drop for Units {
    fn drop(&mut self) {
        for unit in &self.0 {
            let _ = Command::new("systemctl")
                .args(["--user", "stop", "--quiet"])
                .arg(format!("{unit}.service"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

struct World {
    // Units first: they are stopped before the world's directories go.
    units: Units,
    world: ScratchWorld,
    repo: PathBuf,
    agent: PathBuf,
    started: PathBuf,
    stop: PathBuf,
    daemon_unit: String,
    probe_value: String,
}

impl World {
    fn new() -> Self {
        let world = ScratchWorld::new("ahsu").expect("scratch world");
        let root = world.path().to_path_buf();
        std::fs::write(world.ah_home().join("config.toml"), "").expect("empty config");
        let repo = root.join("repo");
        init_repo(&repo);
        let started = root.join("started");
        let stop = root.join("stop");
        let agent = root.join("bin").join("claude");
        std::fs::create_dir_all(agent.parent().expect("bin")).expect("bin dir");
        ah_test_process_tree::write_executable(
            &agent,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
                 printf '%s %s\\n' \"$AH_SESSION_ID\" \"$$\" >> '{started}'\n\
                 i=0\n\
                 while [ ! -e '{stop}' ] && [ $i -lt 1500 ]; do sleep 0.2; i=$((i+1)); done\n\
                 exit 0\n",
                started = started.display(),
                stop = stop.display(),
            ),
        )
        .expect("write the stand-in agent");
        let token = format!(
            "probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        );
        Self {
            units: Units(Vec::new()),
            daemon_unit: format!("ah-test-daemon-{}", std::process::id()),
            probe_value: format!("first line\nsecond line {token}"),
            world,
            repo,
            agent,
            started,
            stop,
        }
    }

    /// `ah` of this world: its daemon namespace and its stand-in agent, with
    /// no `AH_*` of an enclosing session.
    fn ah(&self) -> Command {
        let mut command = self.world.command(env!("CARGO_BIN_EXE_ah"));
        command
            .env("AH_CLAUDE_BINARY", &self.agent)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_LOG_LEVEL", "info")
            .env(PROBE, &self.probe_value)
            .current_dir(&self.repo)
            .stdin(Stdio::null());
        let set_here: Vec<OsString> =
            command.get_envs().map(|(name, _)| name.to_os_string()).collect();
        for (name, _) in std::env::vars_os() {
            let name_text = name.to_string_lossy();
            let inherited_session = name_text.starts_with("AH_")
                || ah_proc_contain::runner_env::is_service_manager_unit_variable(&name);
            if inherited_session && !set_here.contains(&name) {
                command.env_remove(&name);
            }
        }
        command
    }

    /// The complete environment [`Self::ah`] gives a process.
    fn ah_environment(&self) -> Vec<(OsString, OsString)> {
        let command = self.ah();
        let mut environment: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        for (name, value) in command.get_envs() {
            environment.retain(|(existing, _)| existing != name);
            if let Some(value) = value {
                environment.push((name.to_os_string(), value.to_os_string()));
            }
        }
        environment
    }

    /// Start the daemon as the transient user service `self.daemon_unit`,
    /// and wait until it serves.
    fn start_daemon(&mut self, log: &mut FailureLog) {
        let env_file = self.world.path().join("daemon.env");
        let _ = std::fs::remove_file(&env_file);
        ah_proc_contain::runner_env::write_file(&env_file, &self.ah_environment())
            .expect("write the daemon's environment file");
        let out = self.world.path().join("daemon.out");
        let ah = Path::new(env!("CARGO_BIN_EXE_ah"));
        let output = Command::new("systemd-run")
            .args(["--user", "--quiet", "--collect", "--property=Type=exec"])
            .arg(format!("--unit={}", self.daemon_unit))
            .arg("--property=Delegate=yes")
            .arg(format!(
                "--working-directory={}",
                self.world.path().display()
            ))
            .arg(format!(
                "--property=StandardOutput=append:{}",
                out.display()
            ))
            .arg(format!("--property=StandardError=append:{}", out.display()))
            .arg("--")
            .arg(ah)
            .arg(ah_proc_contain::runner_env::ARGUMENT)
            .arg(&env_file)
            .arg(ah)
            .args(["server", "start", "--no-access-point-loop", "--acp-uds"])
            .arg(self.world.path().join("acp.sock"))
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run systemd-run for the daemon");
        log.output("systemd-run (daemon)", &output);
        assert!(
            output.status.success(),
            "the daemon unit did not start; log: {}",
            log.path().display()
        );
        if !self.units.0.contains(&self.daemon_unit) {
            self.units.0.push(self.daemon_unit.clone());
        }
        // Served by a daemon of this unit: the pid file of an earlier start
        // names a daemon that is gone.
        let pid_file = self.world.ah_home().join("server.pid");
        let in_unit = format!("/{}.service", self.daemon_unit);
        wait_for("the daemon to serve", PATIENCE, log, || {
            ah_cli::daemon::read_pid_file_opt(&pid_file)
                .ok()
                .flatten()
                .is_some_and(|record| {
                    record.rest.is_some() && cgroup_of(record.pid).contains(&in_unit)
                })
        });
    }

    fn stop_daemon(&self, log: &mut FailureLog) {
        let output = systemctl(&["stop"], &self.daemon_unit);
        log.output("systemctl stop (daemon)", &output);
        wait_for("the daemon unit to stop", PATIENCE, log, || {
            !unit_active(&self.daemon_unit)
        });
    }

    /// The session id and the agent's pid the stand-in recorded.
    fn started_agent(&self) -> Option<(String, u32)> {
        let text = std::fs::read_to_string(&self.started).ok()?;
        let line = text.lines().next()?;
        let (session, pid) = line.split_once(' ')?;
        Some((session.to_string(), pid.trim().parse().ok()?))
    }
}

#[test]
fn test_session_supervision_daemon_started_runner_is_its_own_unit() {
    let mut log = FailureLog::new(SUITE, NAME);
    assert!(
        ah_proc_contain::runner_env::user_manager_reachable(),
        "no systemd user manager answers (`systemctl --user show-environment`); run this test \
         in a login session with `systemd --user` (or enable lingering: `loginctl \
         enable-linger`)"
    );
    let mut world = World::new();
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

fn init_repo(repo: &Path) {
    std::fs::create_dir_all(repo).expect("repo dir");
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(repo)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    }
}

fn wait_for(what: &str, timeout: Duration, log: &mut FailureLog, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ready() {
        if Instant::now() >= deadline {
            log.note(&format!("timed out waiting for {what}"));
            panic!(
                "timed out waiting for {what}; log: {}",
                log.path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn systemctl(args: &[&str], unit: &str) -> Output {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .arg(format!("{unit}.service"))
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run systemctl")
}

fn unit_property(unit: &str, property: &str) -> String {
    let output = systemctl(
        &["show", &format!("--property={property}"), "--value"],
        unit,
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn unit_main_pid(unit: &str) -> Option<u32> {
    unit_property(unit, "MainPID").parse().ok().filter(|pid| *pid != 0)
}

fn unit_active(unit: &str) -> bool {
    systemctl(&["is-active", "--quiet"], unit).status.success()
}

/// The cgroup v2 path of `pid` (`/proc/<pid>/cgroup`, its `0::` line).
fn cgroup_of(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .unwrap_or_default()
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .unwrap_or_default()
        .to_string()
}

/// The start time of `pid` (`/proc/<pid>/stat` field 22), `None` once it is
/// gone or a zombie.
fn start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_name = &stat[stat.rfind(')')? + 1..];
    let mut fields = after_name.split_whitespace();
    if fields.next()? == "Z" {
        return None;
    }
    fields.nth(18)?.parse().ok()
}
