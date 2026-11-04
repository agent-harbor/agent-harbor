// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! `ah server autostart enable` on a Linux host whose per-user daemon is
//! already running (Auto-Daemonization.md § "The instance lock: one daemon per
//! PID file", § "Toggling afterwards"; CLI/server.md § `ah server start`):
//!
//! * `test_login_unit_beside_a_running_daemon_ends_without_a_restart` — an
//!   on-demand daemon is running; `ah server autostart enable` writes the
//!   `systemd --user` unit and starts it. The unit's own `ExecStart`, run
//!   with the unit's own environment, must end with a status the unit counts
//!   as success, so `Restart=on-failure` does not start it again every few
//!   seconds, and the running daemon must be left alone.
//!
//! `systemctl` and `loginctl` are stand-ins that only record their arguments.
//! The real ones would register and start the unit in the developer's own
//! user manager, beside the developer's own daemon; what is under test is the
//! unit `enable` writes and what its `ExecStart` does, which the real `ah`
//! does here. Running `ExecStart` directly stands in for systemd starting it:
//! the exit status is what `Restart=on-failure` reads (systemd.service(5),
//! <https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Restart=>).

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_core::resident::autostart::{
    parse_linux_unit_argv, parse_linux_unit_environment, parse_linux_unit_success_exit_statuses,
};
use anyhow::{Context, Result};

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    ChildGuard, TestLog, UserHost, canonical_root, signal_daemon_stop, spawn_user_daemon,
};

const SUITE: &str = "autostart-beside-running-daemon-e2e";

/// How long the unit's process may take to give up on the held instance lock.
/// The daemon waits five seconds for it; the rest is startup.
const UNIT_EXIT_TIMEOUT: Duration = Duration::from_secs(60);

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_login_unit_beside_a_running_daemon_ends_without_a_restart() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_login_unit_beside_a_running_daemon_ends_without_a_restart",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let user = UserHost::new(&root)?;
    let config_home = root.join("user-config");
    let bin = root.join("supervisor-bin");
    let calls = root.join("supervisor-calls.log");
    write_supervisor_shims(&bin, &calls)?;
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // The on-demand daemon a recent `ah` command left running.
    let _daemon = spawn_user_daemon(&user, &mut log).await?;
    let daemon_pid = user.daemon_pid().context("the on-demand daemon must be running")?;
    let pid_file_before = std::fs::read_to_string(&user.pid_file).context("read the PID file")?;

    let output = user
        .command()
        // The engine resolves the real user's home from the passwd database,
        // past `$HOME`; without this it would write the unit into the
        // developer's own `~/.config/systemd/user`.
        .env(ah_core::AH_TEST_HOME_ENV, &user.home)
        .env("XDG_CONFIG_HOME", &config_home)
        .env("PATH", &path)
        .args(["server", "autostart", "enable", "--json"])
        .output()
        .context("run ah server autostart enable")?;
    log.record(format!(
        "$ ah server autostart enable --json\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "autostart enable must succeed; {}",
        log.context()
    );
    let supervisor_calls = std::fs::read_to_string(&calls).unwrap_or_default();
    log.record(format!("supervisor calls:\n{supervisor_calls}"));
    assert!(
        supervisor_calls.contains("systemctl --user start agent-harbor-daemon.service"),
        "enable starts the unit in the running session (the case under test); calls:\n\
         {supervisor_calls}\n{}",
        log.context()
    );

    let unit_path = config_home.join("systemd/user/agent-harbor-daemon.service");
    let unit = std::fs::read_to_string(&unit_path)
        .with_context(|| format!("read {}; {}", unit_path.display(), log.context()))?;
    log.record(format!("--- {} ---\n{unit}", unit_path.display()));
    assert!(
        unit.lines().any(|line| line.trim() == "Restart=on-failure"),
        "the unit restarts its daemon after a failure; {}",
        log.context()
    );
    let argv = parse_linux_unit_argv(&unit).context("the unit has an ExecStart")?;
    let environment = parse_linux_unit_environment(&unit);

    // What systemd runs: the unit's argv and Environment= lines over the user
    // manager's own environment, here the test's HOME and PATH.
    let unit_stderr = root.join("unit-stderr.log");
    let started = Instant::now();
    // Killed on drop, so a failed poll or assertion leaves no process behind.
    let mut unit_process = ChildGuard(Some(
        Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .env("HOME", &user.home)
            .env("PATH", &path)
            .env("AH_INVOCATION_LOG", &user.invocations)
            .envs(environment.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::null())
            .stdout(log.stdio()?)
            .stderr(std::fs::File::create(&unit_stderr).context("create the unit's stderr log")?)
            .spawn()
            .context("run the unit's ExecStart")?,
    ));
    let status = loop {
        let child = unit_process.0.as_mut().context("the unit's process is held")?;
        if let Some(status) = child.try_wait().context("poll the unit's process")? {
            break status;
        }
        if started.elapsed() > UNIT_EXIT_TIMEOUT {
            anyhow::bail!(
                "the unit's process was still running after {UNIT_EXIT_TIMEOUT:?} beside the \
                 running daemon; {}",
                log.context()
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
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

    let success_statuses = parse_linux_unit_success_exit_statuses(&unit);
    let code = status.code();
    assert!(
        code == Some(0) || code.is_some_and(|code| success_statuses.contains(&code)),
        "beside a running daemon the unit's process must end with a status the unit counts as \
         success (0 or SuccessExitStatus={success_statuses:?}), or Restart=on-failure starts it \
         again every few seconds; it exited {status:?}; {}",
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

    let _ = signal_daemon_stop(&user);
    Ok(())
}
