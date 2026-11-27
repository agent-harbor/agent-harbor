// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! The per-user startup service on Linux, run the way `systemd --user` runs it
//! (Auto-Daemonization.md § "Toggling afterwards", § "The instance lock: one
//! daemon per PID file"; CLI/server.md § `ah server start`, § `ah server
//! autostart`). The unit is always installed; the "run at startup" setting
//! (`daemon.autostart`) decides what its `ExecStart` does:
//!
//! * `test_login_unit_beside_a_running_daemon_ends_without_a_restart` — an
//!   on-demand daemon is running; `ah server autostart enable` writes the
//!   unit and, because a daemon is already serving, does not start it. The
//!   unit's own `ExecStart`, run with the unit's own environment, must end
//!   with a status the unit counts as success, so `Restart=on-failure` does
//!   not start it again every few seconds, and the running daemon must be
//!   left alone.
//! * `test_startup_service_with_run_at_startup_off_exits_cleanly` — the
//!   setting is off (`ah server autostart disable`); the toggle removes the
//!   unit (one "Start at startup" toggle, operator 2026-11-18), and the
//!   `ExecStart` it had (what an installer-owned unit, which `disable` leaves
//!   in place, still runs) exits 0 at once without starting a daemon, so
//!   nothing enrolls until the user runs an `ah` command.
//! * `test_startup_service_with_run_at_startup_on_stays_up` — the setting is
//!   on (`ah server autostart enable`); the unit's `ExecStart` brings up a
//!   daemon that publishes its PID file and keeps running.
//! * `test_startup_service_with_an_unloadable_config_exits_cleanly` — the
//!   configuration that holds the setting cannot be loaded; the service reads
//!   that as "off" and exits 0, so a supervisor that restarts failures does
//!   not retry a start only the user can fix.
//!
//! `systemctl` and `loginctl` are stand-ins that only record their arguments.
//! The real ones would register and start the unit in the developer's own
//! user manager, beside the developer's own daemon; what is under test is the
//! unit `enable` writes and what its `ExecStart` does, which the real `ah`
//! does here. Running `ExecStart` directly stands in for systemd starting it:
//! the exit status is what `Restart=on-failure` reads (systemd.service(5),
//! <https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Restart=>).

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use ah_core::resident::autostart::{
    parse_linux_unit_argv, parse_linux_unit_environment, parse_linux_unit_success_exit_statuses,
};
use anyhow::{Context, Result};

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    ChildGuard, READY_TIMEOUT, TestLog, UserHost, canonical_root, signal_daemon_stop,
    spawn_user_daemon, wait_for_pid_file,
};

const SUITE: &str = "autostart-beside-running-daemon-e2e";

/// How long the unit's process may take to end. Beside a running daemon it
/// waits five seconds for the instance lock; the rest is startup.
const UNIT_EXIT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a daemon started by the unit must keep running, after it
/// published its PID file, to count as staying up.
const STAYS_UP_FOR: Duration = Duration::from_secs(3);

/// Write record-only stand-ins for the supervisor commands `enable` runs.
fn write_supervisor_shims(bin: &Path, calls: &Path) -> Result<()> {
    std::fs::create_dir_all(bin).context("create the shim directory")?;
    for shim in ["systemctl", "loginctl"] {
        ah_test_process_tree::write_executable(
            bin.join(shim),
            format!(
                "#!/bin/sh\nprintf '{shim} %s\\n' \"$*\" >> \"{}\"\nexit 0\n",
                calls.display()
            ),
        )
        .with_context(|| format!("write the {shim} stand-in"))?;
    }
    Ok(())
}

/// One isolated user: its profile, its own `XDG_CONFIG_HOME` under the test
/// home (where the unit is written: under `_AH_TEST_HOME` the engine follows the
/// test home and ignores any inherited `XDG_CONFIG_HOME`; exporting the
/// matching value keeps the daemon's own environment off the developer's) and
/// record-only supervisor stand-ins first on `PATH`.
struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    user: UserHost,
    config_home: PathBuf,
    calls: PathBuf,
    path: String,
}

impl Fixture {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir().context("create tempdir")?;
        let root = canonical_root(&tmp)?;
        let user = UserHost::new(&root)?;
        let config_home = user.home.join(".config");
        let bin = root.join("supervisor-bin");
        let calls = root.join("supervisor-calls.log");
        write_supervisor_shims(&bin, &calls)?;
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Ok(Self {
            _tmp: tmp,
            root,
            user,
            config_home,
            calls,
            path,
        })
    }

    /// Run `ah server autostart <verb> --json` against the isolated profile.
    fn autostart(&self, verb: &str, log: &mut TestLog) -> Result<serde_json::Value> {
        let output = self
            .user
            .command()
            // The engine resolves the real user's home from the passwd
            // database, past `$HOME`; without this it would write the unit
            // into the developer's own `~/.config/systemd/user`.
            .env(ah_core::AH_TEST_HOME_ENV, &self.user.home)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("PATH", &self.path)
            .args(["server", "autostart", verb, "--json"])
            .reliable_output()
            .with_context(|| format!("run ah server autostart {verb}"))?;
        log.record(format!(
            "$ ah server autostart {verb} --json\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        anyhow::ensure!(
            output.status.success(),
            "autostart {verb} must succeed; {}",
            log.context()
        );
        serde_json::from_slice(&output.stdout)
            .with_context(|| format!("decode the JSON answer of autostart {verb}"))
    }

    fn supervisor_calls(&self, log: &mut TestLog) -> String {
        let calls = std::fs::read_to_string(&self.calls).unwrap_or_default();
        log.record(format!("supervisor calls:\n{calls}"));
        calls
    }

    fn unit_path(&self) -> PathBuf {
        self.config_home.join("systemd/user/agent-harbor-daemon.service")
    }

    fn read_unit(&self, log: &mut TestLog) -> Result<String> {
        let unit_path = self.unit_path();
        let unit = std::fs::read_to_string(&unit_path)
            .with_context(|| format!("read {}; {}", unit_path.display(), log.context()))?;
        log.record(format!("--- {} ---\n{unit}", unit_path.display()));
        Ok(unit)
    }

    /// Start the unit's `ExecStart` the way systemd does: the unit's argv and
    /// `Environment=` lines over the user manager's own environment, here the
    /// test's HOME and PATH. Killed on drop.
    fn start_unit(&self, unit: &str, stderr: &Path) -> Result<ChildGuard> {
        let argv = parse_linux_unit_argv(unit).context("the unit has an ExecStart")?;
        let environment = parse_linux_unit_environment(unit);
        Ok(ChildGuard(Some(
            Command::new(&argv[0])
                .args(&argv[1..])
                .env_clear()
                .env("HOME", &self.user.home)
                .env("PATH", &self.path)
                .env("AH_INVOCATION_LOG", &self.user.invocations)
                .envs(environment.iter().map(|(key, value)| (key, value)))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(stderr).context("create the unit's stderr log")?)
                .spawn()
                .context("run the unit's ExecStart")?,
        )))
    }
}

/// Wait for the unit's process to end, failing after [`UNIT_EXIT_TIMEOUT`].
async fn wait_for_exit(unit_process: &mut ChildGuard, log: &TestLog) -> Result<ExitStatus> {
    let started = Instant::now();
    loop {
        let child = unit_process.0.as_mut().context("the unit's process is held")?;
        if let Some(status) = child.try_wait().context("poll the unit's process")? {
            return Ok(status);
        }
        if started.elapsed() > UNIT_EXIT_TIMEOUT {
            anyhow::bail!(
                "the unit's process was still running after {UNIT_EXIT_TIMEOUT:?}; {}",
                log.context()
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The status the unit counts as success: 0 or one of `SuccessExitStatus=`.
fn unit_counts_as_success(unit: &str, status: ExitStatus) -> bool {
    let success_statuses = parse_linux_unit_success_exit_statuses(unit);
    let code = status.code();
    code == Some(0) || code.is_some_and(|code| success_statuses.contains(&code))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_login_unit_beside_a_running_daemon_ends_without_a_restart() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_login_unit_beside_a_running_daemon_ends_without_a_restart",
    )?;
    let fixture = Fixture::new()?;
    let user = &fixture.user;

    // The on-demand daemon a recent `ah` command left running.
    let _daemon = spawn_user_daemon(user, &mut log).await?;
    let daemon_pid = user.daemon_pid().context("the on-demand daemon must be running")?;
    let pid_file_before = std::fs::read_to_string(&user.pid_file).context("read the PID file")?;

    let report = fixture.autostart("enable", &mut log)?;
    assert_eq!(
        report["run_at_startup"].as_bool(),
        Some(true),
        "enable turns the run-at-startup setting on; {}",
        log.context()
    );
    let supervisor_calls = fixture.supervisor_calls(&mut log);
    assert!(
        !supervisor_calls.contains("systemctl --user start"),
        "a daemon is already serving, so enable must not start the unit beside it; calls:\n\
         {supervisor_calls}\n{}",
        log.context()
    );

    let unit = fixture.read_unit(&mut log)?;
    assert!(
        unit.lines().any(|line| line.trim() == "Restart=on-failure"),
        "the unit restarts its daemon after a failure; {}",
        log.context()
    );

    // What systemd runs at the next login, beside the daemon that is serving.
    let unit_stderr = fixture.root.join("unit-stderr.log");
    let mut unit_process = fixture.start_unit(&unit, &unit_stderr)?;
    let status = wait_for_exit(&mut unit_process, &log).await?;
    let stderr = std::fs::read_to_string(&unit_stderr).unwrap_or_default();
    log.record(format!(
        "unit ExecStart exited: {status:?}\n--- stderr ---\n{stderr}"
    ));
    assert!(
        stderr.contains("another daemon is already running"),
        "the unit's process must have stopped because the running daemon holds the instance \
         lock; {}",
        log.context()
    );
    assert!(
        unit_counts_as_success(&unit, status),
        "beside a running daemon the unit's process must end with a status the unit counts as \
         success (0 or SuccessExitStatus=), or Restart=on-failure starts it again every few \
         seconds; it exited {status:?}; {}",
        log.context()
    );
    // And specifically 0: launchd has no SuccessExitStatus=, so the
    // LaunchAgent's `KeepAlive = { SuccessfulExit = false; }` restarts any
    // non-zero exit. The startup service (`--at-startup`) therefore ends with
    // success beside a serving daemon, unlike an on-demand start (status 3).
    assert_eq!(
        status.code(),
        Some(0),
        "the startup service exits 0 beside a running daemon; it exited {status:?}; {}",
        log.context()
    );

    assert_eq!(
        user.daemon_pid(),
        Some(daemon_pid),
        "the running daemon must be left alone; {}",
        log.context()
    );
    assert_eq!(
        std::fs::read_to_string(&user.pid_file).context("read the PID file")?,
        pid_file_before,
        "the running daemon's PID file must be untouched; {}",
        log.context()
    );

    let _ = signal_daemon_stop(user);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_startup_service_with_run_at_startup_off_exits_cleanly() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_startup_service_with_run_at_startup_off_exits_cleanly",
    )?;
    let fixture = Fixture::new()?;
    let user = &fixture.user;

    // Installed with the setting on, then turned off: the gesture the decision
    // names, separate from installing the unit.
    fixture.autostart("enable", &mut log)?;
    // The unit as `enable` wrote it: what an installer-owned unit would still
    // run after `disable`, which leaves such a unit alone.
    let unit = fixture.read_unit(&mut log)?;
    // `enable` started no daemon here: the `systemctl` stand-in records only.
    let disabled = fixture.autostart("disable", &mut log)?;
    assert_eq!(
        disabled["run_at_startup"].as_bool(),
        Some(false),
        "disable turns the run-at-startup setting off; {}",
        log.context()
    );
    assert_eq!(
        disabled["mode_status"]["enabled"].as_bool(),
        Some(false),
        "with the setting off the mode is not in effect; {}",
        log.context()
    );
    assert!(
        !fixture.unit_path().exists(),
        "turning \"Start at startup\" off removes the daemon's login registration; {}",
        log.context()
    );
    let supervisor_calls = fixture.supervisor_calls(&mut log);
    assert!(
        !supervisor_calls.contains("systemctl --user stop"),
        "disable stops nothing that is running; calls:\n{supervisor_calls}\n{}",
        log.context()
    );
    assert!(
        user.daemon_pid().is_none(),
        "the fixture starts with no daemon; {}",
        log.context()
    );

    // What systemd runs at the next login for a unit that is still there.
    let unit_stderr = fixture.root.join("unit-stderr.log");
    let mut unit_process = fixture.start_unit(&unit, &unit_stderr)?;
    let status = wait_for_exit(&mut unit_process, &log).await?;
    let stderr = std::fs::read_to_string(&unit_stderr).unwrap_or_default();
    log.record(format!(
        "unit ExecStart exited: {status:?}\n--- stderr ---\n{stderr}"
    ));
    assert_eq!(
        status.code(),
        Some(0),
        "with run at startup off the service must exit 0, so the unit ends inactive and \
         Restart=on-failure does not start it again; it exited {status:?}; {}",
        log.context()
    );
    assert!(
        stderr.contains("run at startup is off"),
        "the service says why it did not start a daemon; {}",
        log.context()
    );
    assert!(
        !user.pid_file.exists() && user.daemon_pid().is_none(),
        "no daemon may start, so nothing enrolls until the user runs an `ah` command; {}",
        log.context()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_startup_service_with_an_unloadable_config_exits_cleanly() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_startup_service_with_an_unloadable_config_exits_cleanly",
    )?;
    let fixture = Fixture::new()?;
    let user = &fixture.user;

    // Run at startup on, then a value the typed configuration refuses, which
    // fails the whole configuration load (a malformed file would only be
    // dropped with a warning, leaving the setting merely absent).
    fixture.autostart("enable", &mut log)?;
    let config_path = user.ah_home.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).context("read the configuration")?;
    config.insert_str(0, "command-execution-shell = 5\n");
    std::fs::write(&config_path, &config).context("break the configuration")?;
    log.record(format!("--- config.toml ---\n{config}"));

    let unit = fixture.read_unit(&mut log)?;
    let unit_stderr = fixture.root.join("unit-stderr.log");
    let mut unit_process = fixture.start_unit(&unit, &unit_stderr)?;
    let status = wait_for_exit(&mut unit_process, &log).await?;
    let stderr = std::fs::read_to_string(&unit_stderr).unwrap_or_default();
    log.record(format!(
        "unit ExecStart exited: {status:?}\n--- stderr ---\n{stderr}"
    ));
    assert_eq!(
        status.code(),
        Some(0),
        "an unloadable configuration leaves the setting unknown, which the service reads as \
         off: it must exit 0, or launchd's KeepAlive {{SuccessfulExit=false}} retries it \
         forever; it exited {status:?}; {}",
        log.context()
    );
    assert!(
        stderr.contains("configuration could not be loaded"),
        "the service says why it did not start a daemon; {}",
        log.context()
    );
    assert!(
        !user.pid_file.exists() && user.daemon_pid().is_none(),
        "no daemon may start; {}",
        log.context()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_startup_service_with_run_at_startup_on_stays_up() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_startup_service_with_run_at_startup_on_stays_up",
    )?;
    let fixture = Fixture::new()?;
    let user = &fixture.user;

    let enabled = fixture.autostart("enable", &mut log)?;
    assert_eq!(
        enabled["run_at_startup"].as_bool(),
        Some(true),
        "enable turns the run-at-startup setting on; {}",
        log.context()
    );
    let config = std::fs::read_to_string(user.ah_home.join("config.toml"))
        .context("enable records the setting in the user's configuration")?;
    log.record(format!("--- config.toml ---\n{config}"));
    let parsed: toml::Value = toml::from_str(&config).context("parse the user configuration")?;
    assert_eq!(
        parsed.get("daemon").and_then(|daemon| daemon.get("autostart")),
        Some(&toml::Value::Boolean(true)),
        "enable records `daemon.autostart = true` as a boolean; {}",
        log.context()
    );
    let supervisor_calls = fixture.supervisor_calls(&mut log);
    assert!(
        supervisor_calls.contains("systemctl --user start agent-harbor-daemon.service"),
        "with no daemon running, enable starts the unit now; calls:\n{supervisor_calls}\n{}",
        log.context()
    );

    let unit = fixture.read_unit(&mut log)?;
    let unit_stderr = fixture.root.join("unit-stderr.log");
    let mut unit_process = fixture.start_unit(&unit, &unit_stderr)?;
    let pid_file = wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false).await;
    let stderr = std::fs::read_to_string(&unit_stderr).unwrap_or_default();
    log.record(format!("pid file: {pid_file:?}\n--- stderr ---\n{stderr}"));
    let pid_file = pid_file.with_context(|| {
        format!(
            "with run at startup on the service must start a daemon that publishes {}; {}",
            user.pid_file.display(),
            log.context()
        )
    })?;
    let unit_pid = unit_process.0.as_ref().context("the unit's process is held")?.id();
    assert_eq!(
        pid_file.pid,
        unit_pid,
        "the daemon serving is the unit's own process; {}",
        log.context()
    );
    tokio::time::sleep(STAYS_UP_FOR).await;
    let child = unit_process.0.as_mut().context("the unit's process is held")?;
    assert!(
        child.try_wait().context("poll the unit's process")?.is_none(),
        "the daemon the service started must stay up; {}",
        log.context()
    );

    let _ = signal_daemon_stop(user);
    let status = wait_for_exit(&mut unit_process, &log).await?;
    log.record(format!("daemon exited after SIGTERM: {status:?}"));
    Ok(())
}
