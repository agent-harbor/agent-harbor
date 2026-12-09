// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hot-upgrade hand-over under load: `ah server activate-installed-version`
//! against a live daemon whose drain is slow, never finishes, or whose
//! successor is slow to prepare.
//!
//! Regression coverage for issue
//! `2026-10-28-hot-upgrade-handover-times-out-under-load`: on a busy host the
//! coordinator killed a successor that had already asked the predecessor to
//! drain, leaving the predecessor running with its listeners closed and no
//! PID file, and the predecessor's own shutdown had no bound.
//!
//! "Load" is modelled with test hooks rather than real sessions, so the tests
//! are deterministic and cheap:
//! - `AH_DAEMON_TEST_SHUTDOWN_STALL_MS` / `_PHASE` stall the predecessor's
//!   shutdown before or after it releases its PID file;
//! - `AH_DAEMON_SHUTDOWN_DEADLINE_SECS=0` disables the predecessor's shutdown
//!   watchdog, modelling a predecessor build without one (84e80e76d and the
//!   releases before it);
//! - `AH_DAEMON_TEST_UPGRADE_PREPARE_DELAY_MS` delays the successor before
//!   commit, modelling a slow cold start;
//! - `AH_DAEMON_UPGRADE_FAULT=drain-signal` makes the successor's drain signal
//!   fail as `kill()` does with `EPERM`, the predecessor still alive;
//! - `AH_DAEMON_UPGRADE_FAULT=commit-unrecorded` makes every hand-over record
//!   the successor writes after a delivered drain signal fail, so the record
//!   stays `signalling` (in doubt).
//!
//! Every test runs in its own short `/tmp` root (Unix socket paths must stay
//! under `SUN_LEN`) with `HOME`, `AH_HOME` and every XDG directory redirected
//! into it, writes its own log there, and prints that path on failure. Every
//! `ah` process it starts (the daemons, the coordinator and the successor the
//! coordinator spawns) logs to `daemon.log` in that root through `AH_LOG_FILE`,
//! which the test sets itself: the test-suite wrapper exports a run-wide
//! `AH_LOG_FILE` (`scripts/run-test-suite.sh`), and an inherited value would
//! send the daemon log to a file shared by every test of the run. Only
//! processes the test started (directly, or through the activation command it
//! ran) are ever signalled.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::io::Write as _;
#[cfg(not(target_os = "macos"))]
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(not(target_os = "macos"))]
use ah_activation_store::{ActivationStore, VersionId};
use ah_cli::daemon::{DaemonPidFile, read_pid_file_opt};
use anyhow::{Context, Result, bail};

#[cfg(target_os = "macos")]
#[path = "common/in_place_handover.rs"]
mod in_place_handover;

/// How long a daemon start or an in-place exec may take on a loaded macOS host
/// before a test of the in-place hand-over gives up: a daemon start there can
/// take two minutes (issue
/// `2026-11-23-daemon-startup-takes-minutes-on-a-loaded-macos-host-and-daemon-tests-time-out`).
/// Only a bound: every wait ends as soon as what it waits for holds.
#[cfg(target_os = "macos")]
const IN_PLACE_BOUND: Duration = Duration::from_secs(300);

/// Per-test isolated environment plus its log.
struct Env {
    root: PathBuf,
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    acp_sock: PathBuf,
    activation_store: PathBuf,
    ah_bin: PathBuf,
    /// The log every `ah` process of this test writes (`AH_LOG_FILE`).
    daemon_log: PathBuf,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Env {
    fn new(test_name: &str) -> Result<Self> {
        let root = PathBuf::from("/tmp").join(format!(
            "ahho-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        for dir in [
            "home",
            "ah-home",
            "run",
            "recordings",
            "xdg-state",
            "xdg-data",
            "xdg-config",
            "xdg-cache",
        ] {
            std::fs::create_dir_all(root.join(dir))?;
        }
        let log_path = root.join(format!("{test_name}.log"));
        let log = std::fs::File::create(&log_path)?;
        Ok(Self {
            pid_file: root.join("ah-home").join("server.pid"),
            control_sock: root.join("run").join("ctl.sock"),
            task_manager_sock: root.join("run").join("tm.sock"),
            acp_sock: root.join("run").join("acp.sock"),
            activation_store: root.join("activation-store"),
            ah_bin: assert_cmd::cargo::cargo_bin!("ah").to_path_buf(),
            daemon_log: root.join("daemon.log"),
            root,
            log_path,
            log,
        })
    }

    fn command(&self) -> Command {
        self.command_for(&self.ah_bin)
    }

    /// [`Self::command`] running `program` (an app bundle's daemon binary, or
    /// this build's `ah`).
    fn command_for(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env("HOME", self.root.join("home"))
            .env("AH_HOME", self.root.join("ah-home"))
            .env("XDG_STATE_HOME", self.root.join("xdg-state"))
            .env("XDG_DATA_HOME", self.root.join("xdg-data"))
            .env("XDG_CONFIG_HOME", self.root.join("xdg-config"))
            .env("XDG_CACHE_HOME", self.root.join("xdg-cache"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("AH_SOCKET_DIR", self.root.join("run"))
            .env("AH_RECORDINGS_DIR", self.root.join("recordings"))
            .env(
                "AH_DAEMON_DB_PATH",
                self.root.join("ah-home").join("daemon.sqlite"),
            )
            .env("AH_DAEMON_PID_FILE", &self.pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", &self.control_sock)
            .env("AH_ACTIVATION_STORE", &self.activation_store)
            // The daemon log, private to this test. `AH_LOG_FILE` overrides
            // the standard log path (`ah_logging::AH_LOG_FILE_ENV`), and the
            // test-suite wrapper sets a run-wide one that every test would
            // otherwise share. A hot-upgrade successor gets this same path as
            // its `--log-file` (`daemon::upgrade::successor_log_path`).
            .env("AH_LOG_FILE", &self.daemon_log)
            // Keep the daemon away from host-wide resources.
            .env("AH_FS_RECONCILE_ENABLED", "0")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("RUST_LOG", "info")
            .env_remove("TMUX")
            // The Home Manager module exports a session-wide `AH_BIN` naming the
            // installed `ah`; inherited, it would be the identity every daemon
            // of this test publishes (`identity_executable`).
            .env_remove("AH_BIN")
            .stdin(Stdio::null());
        cmd
    }

    fn log(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", line.as_ref());
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        format!(
            "log: {} ({size} bytes); daemon log: {}; evidence dir: {}",
            self.log_path.display(),
            self.daemon_log.display(),
            self.root.display()
        )
    }
}

/// A daemon process this test started directly.
struct Daemon {
    child: Child,
    #[cfg(not(target_os = "macos"))]
    label: String,
}

impl Daemon {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.running() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn spawn_daemon(env: &Env, version: &str, extra_env: &[(&str, &str)]) -> Result<Daemon> {
    spawn_daemon_stamped(env, Some(version), version, extra_env)
}

/// [`spawn_daemon`], with `AH_DAEMON_PAYLOAD_VERSION` set to `stamp`, or removed
/// when it is `None` (as the daemon a recorder respawns gets it: the recorder
/// passes its own environment, which has no stamp). `label` names its logs.
fn spawn_daemon_stamped(
    env: &Env,
    stamp: Option<&str>,
    label: &str,
    extra_env: &[(&str, &str)],
) -> Result<Daemon> {
    spawn_daemon_running(env, &env.ah_bin, stamp, label, extra_env)
}

/// [`spawn_daemon_stamped`], running `program`.
fn spawn_daemon_running(
    env: &Env,
    program: &Path,
    stamp: Option<&str>,
    label: &str,
    extra_env: &[(&str, &str)],
) -> Result<Daemon> {
    let mut cmd = env.command_for(program);
    match stamp {
        Some(stamp) => cmd.env("AH_DAEMON_PAYLOAD_VERSION", stamp),
        None => cmd.env_remove("AH_DAEMON_PAYLOAD_VERSION"),
    };
    cmd.args([
        "server",
        "start",
        "--no-access-point-loop",
        "--daemon-child",
        "--idle-timeout",
        "600",
        "--rest-port",
        "0",
        "--pid-file",
    ])
    .arg(&env.pid_file)
    .arg("--control-sock")
    .arg(&env.control_sock)
    .arg("--task-manager-sock")
    .arg(&env.task_manager_sock)
    .arg("--acp-sock")
    .arg(&env.acp_sock)
    .arg("--recordings-dir")
    .arg(env.root.join("recordings"));
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    cmd.stdout(std::fs::File::create(
        env.root.join(format!("daemon-{label}.stdout.log")),
    )?);
    cmd.stderr(std::fs::File::create(
        env.root.join(format!("daemon-{label}.stderr.log")),
    )?);
    let child = cmd.spawn().context("spawning ah server start")?;
    Ok(Daemon {
        child,
        #[cfg(not(target_os = "macos"))]
        label: label.to_string(),
    })
}

fn wait_for_pid_file(
    env: &Env,
    timeout: Duration,
    accept: impl Fn(&DaemonPidFile) -> bool,
) -> Result<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(Some(pid)) = read_pid_file_opt(&env.pid_file) {
            if accept(&pid) {
                return Ok(pid);
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out after {timeout:?} waiting for {}; {}",
                env.pid_file.display(),
                env.hint()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(not(target_os = "macos"))]
fn stage_payload(store: &ActivationStore, version: &VersionId, ah_bin: &Path) -> Result<PathBuf> {
    let staged = store.stage_version(version.clone())?;
    std::fs::create_dir_all(staged.path().join("bin"))?;
    std::fs::create_dir_all(staged.path().join("share/agent-harbor/ah-lib"))?;
    std::os::unix::fs::symlink(ah_bin, staged.path().join("bin/ah"))?;
    std::fs::write(
        staged.path().join("share/agent-harbor/ah-lib/version"),
        format!("{version}\n"),
    )?;
    Ok(staged.commit()?)
}

#[cfg(not(target_os = "macos"))]
fn run_activation(
    env: &mut Env,
    root: &Path,
    version: &VersionId,
    extra_env: &[(&str, &str)],
    label: &str,
) -> Result<(Output, Duration)> {
    let mut args: Vec<OsString> = [
        "server",
        "activate-installed-version",
        "--storage-mode",
        "managed",
        "--version-id",
        version.as_str(),
        "--runtime-channel",
        "test",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    for (flag, value) in [
        ("--installed-version-dir", root),
        ("--activation-store", env.activation_store.as_path()),
        ("--pid-file", env.pid_file.as_path()),
        ("--control-sock", env.control_sock.as_path()),
    ] {
        args.push(flag.into());
        args.push(value.as_os_str().to_os_string());
    }
    run_activation_with(env, args, extra_env, label)
}

/// Run `ah` with `args` (an activation), with `extra_env`, recording its output
/// under `label` and how long it took.
fn run_activation_with(
    env: &mut Env,
    args: Vec<OsString>,
    extra_env: &[(&str, &str)],
    label: &str,
) -> Result<(Output, Duration)> {
    let mut cmd = env.command();
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    let started = Instant::now();
    let output = cmd.reliable_output().context("running activate-installed-version")?;
    let elapsed = started.elapsed();
    std::fs::write(env.root.join(format!("{label}.stdout.log")), &output.stdout)?;
    std::fs::write(env.root.join(format!("{label}.stderr.log")), &output.stderr)?;
    env.log(format!(
        "{label}: status {:?} after {elapsed:?}; stderr tail: {}",
        output.status,
        tail(&String::from_utf8_lossy(&output.stderr), 1200)
    ));
    Ok((output, elapsed))
}

fn tail(text: &str, max: usize) -> &str {
    let start = text.len().saturating_sub(max);
    let start = (start..text.len()).find(|i| text.is_char_boundary(*i)).unwrap_or(text.len());
    &text[start..]
}

fn pid_running(pid: u32) -> bool {
    ah_server::pidfile::is_pid_alive(pid) && !ah_server::pidfile::is_zombie(pid)
}

#[cfg(not(target_os = "macos"))]
/// After any hand-over: either a running daemon owns the PID file and no
/// other daemon of this test is running, or no daemon is running at all.
/// Never a running daemon without a PID file.
fn assert_pid_file_invariant(env: &Env, own_daemons: &mut [&mut Daemon], extra_pids: &[u32]) {
    let named = read_pid_file_opt(&env.pid_file).ok().flatten();
    let named_running = named.as_ref().filter(|pf| pid_running(pf.pid)).map(|pf| pf.pid);
    if let Some(pf) = named.as_ref() {
        assert!(
            named_running.is_some(),
            "PID file names pid {} which is not running; {}",
            pf.pid,
            env.hint()
        );
    }
    for daemon in own_daemons.iter_mut() {
        if daemon.running() {
            assert_eq!(
                named_running,
                Some(daemon.pid()),
                "daemon {} (pid {}) is running but the PID file names {:?}; {}",
                daemon.label,
                daemon.pid(),
                named.as_ref().map(|pf| pf.pid),
                env.hint()
            );
        }
    }
    for pid in extra_pids {
        if pid_running(*pid) {
            assert_eq!(
                named_running,
                Some(*pid),
                "daemon pid {pid} is running but the PID file names {:?}; {}",
                named.as_ref().map(|pf| pf.pid),
                env.hint()
            );
        }
    }
}

/// Stop the successor the activation spawned (identified only through this
/// test's private PID file) and wait for it to exit.
fn stop_successor(env: &Env, successor_pid: u32) {
    if read_pid_file_opt(&env.pid_file)
        .ok()
        .flatten()
        .is_some_and(|pf| pf.pid == successor_pid)
    {
        unsafe { libc::kill(successor_pid as libc::pid_t, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(30);
        while pid_running(successor_pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        if pid_running(successor_pid) {
            unsafe { libc::kill(successor_pid as libc::pid_t, libc::SIGKILL) };
        }
    }
}

#[cfg(not(target_os = "macos"))]
struct Scenario {
    env: Env,
    store: ActivationStore,
    version_n: VersionId,
    version_np1: VersionId,
    root_n: PathBuf,
    root_np1: PathBuf,
    daemon_n: Daemon,
    pid_n: DaemonPidFile,
}

#[cfg(not(target_os = "macos"))]
/// A live daemon "N" with the given extra environment, an activation store
/// whose current version is N, and a staged N+1 that runs this build.
fn start_scenario(test_name: &str, predecessor_env: &[(&str, &str)]) -> Result<Scenario> {
    let mut env = Env::new(test_name)?;
    env.log(format!(
        "test {test_name}; predecessor env {predecessor_env:?}"
    ));
    let store = ActivationStore::open(&env.activation_store)?;
    let version_n = VersionId::new("N")?;
    let version_np1 = VersionId::new("N-plus-1")?;
    let root_n = stage_payload(&store, &version_n, &env.ah_bin)?;
    let root_np1 = stage_payload(&store, &version_np1, &env.ah_bin)?;
    store.activate_version(&version_n)?;
    let mut daemon_n = spawn_daemon(&env, "N", predecessor_env)?;
    let pid_n = wait_for_pid_file(&env, Duration::from_secs(120), |pf| pf.version == "N")?;
    assert_eq!(pid_n.pid, daemon_n.pid(), "{}", env.hint());
    assert!(daemon_n.running(), "{}", env.hint());
    env.log(format!("daemon N serving as pid {}", pid_n.pid));
    Ok(Scenario {
        env,
        store,
        version_n,
        version_np1,
        root_n,
        root_np1,
        daemon_n,
        pid_n,
    })
}

/// The PID file's `version` is the payload identity every strict client of
/// this build computes for itself (`payload_version_for_executable` of its own
/// executable) and compares with `Exact` before it uses a daemon
/// (`ah_server::client::ensure_daemon_running`). A successor that published
/// anything else -- it used to publish the installed-version directory's name,
/// `N-plus-1` here -- is replaced by the very next `ah <agent>` launch, a
/// disruptive restart right after a hot upgrade that marks every live session
/// stopped (issue
/// `2026-11-03-first-launch-after-a-hot-upgrade-replaces-the-upgraded-daemon`).
fn assert_publishes_this_builds_identity(env: &Env, pid_file: &DaemonPidFile) {
    let expected = ah_cli::daemon::payload_version_for_executable(&env.ah_bin);
    assert_eq!(
        pid_file.version,
        expected,
        "the daemon must publish the payload identity its clients compute, or the first strict \
         `ah` command replaces it; {}",
        env.hint()
    );
}

#[cfg(not(target_os = "macos"))]
/// Common checks for a hand-over that must succeed.
fn assert_handover_succeeded(s: &mut Scenario, output: &Output) -> Result<DaemonPidFile> {
    assert!(
        output.status.success(),
        "activation failed: {}; {}",
        tail(&String::from_utf8_lossy(&output.stderr), 2000),
        s.env.hint()
    );
    let successor = read_pid_file_opt(&s.env.pid_file)?
        .with_context(|| format!("no PID file after a successful hand-over; {}", s.env.hint()))?;
    assert_publishes_this_builds_identity(&s.env, &successor);
    assert_ne!(successor.pid, s.pid_n.pid, "{}", s.env.hint());
    assert!(pid_running(successor.pid), "{}", s.env.hint());
    assert_eq!(
        s.store.current_version()?.as_ref(),
        Some(&s.version_np1),
        "a completed hand-over publishes N+1; {}",
        s.env.hint()
    );
    Ok(successor)
}

/// The defect itself: the predecessor drains for longer than the
/// coordinator's budget. The coordinator must not kill a successor that has
/// already asked the predecessor to drain; the hand-over completes once the
/// predecessor lets go. The predecessor has no shutdown watchdog here, as in
/// the 84e80e76d build the fleet manager was replacing.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn handover_completes_when_the_predecessor_drains_longer_than_the_prepare_budget() -> Result<()> {
    let mut s = start_scenario(
        "handover_completes_when_the_predecessor_drains_longer_than_the_prepare_budget",
        &[
            ("AH_DAEMON_SHUTDOWN_DEADLINE_SECS", "0"),
            ("AH_DAEMON_TEST_SHUTDOWN_STALL_MS", "8000"),
            ("AH_DAEMON_TEST_SHUTDOWN_STALL_PHASE", "before-pid-release"),
        ],
    )?;
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    let (output, elapsed) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[
            ("AH_DAEMON_ACTIVATION_PREPARE_TIMEOUT_SECS", "3"),
            ("AH_DAEMON_UPGRADE_DRAIN_TIMEOUT_SECS", "60"),
        ],
        "activation",
    )?;
    let successor = assert_handover_succeeded(&mut s, &output)?;
    assert!(
        elapsed >= Duration::from_secs(5),
        "the hand-over should have outlasted the 3 s prepare budget while the predecessor drained (took {elapsed:?}); {}",
        s.env.hint()
    );
    let status = s.daemon_n.wait_exit(Duration::from_secs(30));
    // Its exit status is not asserted: on SIGTERM the REST server can finish
    // its own graceful shutdown before the daemon's signal arm runs, which
    // reports "REST server exited unexpectedly" (pre-existing, unrelated).
    assert!(
        status.is_some(),
        "the predecessor should finish its own (slow) drain and exit, got {status:?}; {}",
        s.env.hint()
    );
    assert_pid_file_invariant(&s.env, &mut [&mut s.daemon_n], &[successor.pid]);
    stop_successor(&s.env, successor.pid);
    Ok(())
}

/// A daemon its spawner did not stamp with `AH_DAEMON_PAYLOAD_VERSION` -- the
/// one a recorder respawns when its daemon went away
/// (`ah_tui::record::daemon_spawn_args_for_recording` passes the recorder's own
/// environment) -- publishes the identity of its own executable, not the bare
/// crate version. With the crate version, the next `ah <agent>` launch of the
/// very same build replaced it, and the replacement marked every live session
/// stopped (issue
/// `2026-11-03-first-launch-after-a-hot-upgrade-replaces-the-upgraded-daemon`).
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn unstamped_daemon_publishes_its_executable_identity() -> Result<()> {
    let env = Env::new("unstamped_daemon_publishes_its_executable_identity")?;
    let mut daemon = spawn_daemon_stamped(&env, None, "unstamped", &[])?;
    let pid_file = wait_for_pid_file(&env, Duration::from_secs(120), |pf| pf.pid == daemon.pid())?;
    assert_publishes_this_builds_identity(&env, &pid_file);
    assert!(daemon.running(), "{}", env.hint());
    stop_successor(&env, pid_file.pid);
    Ok(())
}

/// The Nix shape of an installed version: `bin/ah` is a wrapper script that
/// exports `AH_BIN=<itself>` and execs the real binary
/// (`nix/lib/agent-harbor-wrapper.nix`), and every client of that build
/// identifies itself by `AH_BIN`. The successor must publish the identity of
/// that wrapper, not of the binary it runs (`.ah-wrapped`), and not of the
/// `AH_BIN` the coordinator inherited from an older shell (here the N
/// generation's binary).
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn successor_behind_a_wrapper_publishes_the_identity_its_clients_compute() -> Result<()> {
    let mut s = start_scenario(
        "successor_behind_a_wrapper_publishes_the_identity_its_clients_compute",
        &[],
    )?;
    let version_wrapped = VersionId::new("N-plus-1-wrapped")?;
    let staged = s.store.stage_version(version_wrapped.clone())?;
    std::fs::create_dir_all(staged.path().join("bin"))?;
    std::fs::create_dir_all(staged.path().join("share/agent-harbor/ah-lib"))?;
    let wrapper = staged.path().join("bin/ah");
    // Like the Nix wrapper, it keeps an inherited `AH_BIN` and otherwise names
    // itself.
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexport AH_BIN=\"${{AH_BIN:-$0}}\"\nexec {} \"$@\"\n",
            s.env.ah_bin.display()
        ),
    )?;
    std::fs::set_permissions(
        &wrapper,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )?;
    std::fs::write(
        staged.path().join("share/agent-harbor/ah-lib/version"),
        format!("{version_wrapped}\n"),
    )?;
    let root_wrapped = staged.commit()?;
    let wrapper = root_wrapped.join("bin/ah");
    let stale_ah_bin = s.env.ah_bin.display().to_string();
    let (output, _) = run_activation(
        &mut s.env,
        &root_wrapped,
        &version_wrapped,
        &[("AH_BIN", stale_ah_bin.as_str())],
        "activation",
    )?;
    assert!(
        output.status.success(),
        "activation failed: {}; {}",
        tail(&String::from_utf8_lossy(&output.stderr), 2000),
        s.env.hint()
    );
    let successor = read_pid_file_opt(&s.env.pid_file)?
        .with_context(|| format!("no PID file after a successful hand-over; {}", s.env.hint()))?;
    assert_ne!(successor.pid, s.pid_n.pid, "{}", s.env.hint());
    assert_eq!(
        successor.version,
        ah_cli::daemon::payload_version_for_executable(&wrapper),
        "a successor behind a wrapper must publish the identity of the wrapper its clients name \
         in AH_BIN; {}",
        s.env.hint()
    );
    stop_successor(&s.env, successor.pid);
    Ok(())
}

/// A predecessor that never finishes draining (no watchdog, stalled before it
/// releases its PID file) is forced out at the successor's drain deadline, and
/// the hand-over completes instead of leaving a half-shut-down daemon.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn handover_forces_out_a_predecessor_that_never_finishes_draining() -> Result<()> {
    let mut s = start_scenario(
        "handover_forces_out_a_predecessor_that_never_finishes_draining",
        &[
            ("AH_DAEMON_SHUTDOWN_DEADLINE_SECS", "0"),
            ("AH_DAEMON_TEST_SHUTDOWN_STALL_MS", "600000"),
            ("AH_DAEMON_TEST_SHUTDOWN_STALL_PHASE", "before-pid-release"),
        ],
    )?;
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    let (output, _) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[
            ("AH_DAEMON_ACTIVATION_PREPARE_TIMEOUT_SECS", "3"),
            ("AH_DAEMON_UPGRADE_DRAIN_TIMEOUT_SECS", "4"),
        ],
        "activation",
    )?;
    let successor = assert_handover_succeeded(&mut s, &output)?;
    let status = s.daemon_n.wait_exit(Duration::from_secs(15));
    assert_eq!(
        status.and_then(|st| st.signal()),
        Some(libc::SIGKILL),
        "the stalled predecessor should have been force-terminated, got {status:?}; {}",
        s.env.hint()
    );
    assert_pid_file_invariant(&s.env, &mut [&mut s.daemon_n], &[successor.pid]);
    stop_successor(&s.env, successor.pid);
    Ok(())
}

/// The state the fleet host was left in: the predecessor removed its PID
/// file and released its instance lock but did not exit (runtime teardown
/// stuck). The successor takes over without waiting for the exit, and the
/// lingering process is forced out at the drain deadline, so no daemon is left
/// running without a PID file.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn handover_takes_over_from_a_predecessor_lingering_after_releasing_its_pid_file() -> Result<()> {
    let mut s = start_scenario(
        "handover_takes_over_from_a_predecessor_lingering_after_releasing_its_pid_file",
        &[
            ("AH_DAEMON_SHUTDOWN_DEADLINE_SECS", "0"),
            ("AH_DAEMON_TEST_SHUTDOWN_STALL_MS", "600000"),
            ("AH_DAEMON_TEST_SHUTDOWN_STALL_PHASE", "after-pid-release"),
        ],
    )?;
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    let (output, _) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[("AH_DAEMON_UPGRADE_DRAIN_TIMEOUT_SECS", "6")],
        "activation",
    )?;
    let successor = assert_handover_succeeded(&mut s, &output)?;
    let status = s.daemon_n.wait_exit(Duration::from_secs(30));
    assert_eq!(
        status.and_then(|st| st.signal()),
        Some(libc::SIGKILL),
        "the lingering predecessor should have been force-terminated at the drain deadline, got {status:?}; {}",
        s.env.hint()
    );
    assert_pid_file_invariant(&s.env, &mut [&mut s.daemon_n], &[successor.pid]);
    stop_successor(&s.env, successor.pid);
    Ok(())
}

/// A successor too slow to prepare is abandoned before commit: the
/// predecessor is never signalled and keeps serving with its PID file and
/// sockets intact, and the activation pointer stays on N.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn slow_successor_prepare_rolls_back_with_the_predecessor_untouched() -> Result<()> {
    let mut s = start_scenario(
        "slow_successor_prepare_rolls_back_with_the_predecessor_untouched",
        &[],
    )?;
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    let (output, elapsed) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[
            ("AH_DAEMON_ACTIVATION_PREPARE_TIMEOUT_SECS", "3"),
            ("AH_DAEMON_TEST_UPGRADE_PREPARE_DELAY_MS", "600000"),
        ],
        "activation",
    )?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !output.status.success(),
        "activation unexpectedly succeeded; {}",
        s.env.hint()
    );
    assert!(
        stderr.contains("did not finish preparing")
            && stderr.contains("rolled back before the predecessor was signalled")
            && stderr.contains(&format!(
                "predecessor daemon pid {} still owns the PID file",
                s.pid_n.pid
            )),
        "the failure should name the stalled phase and the intact predecessor: {}; {}",
        tail(&stderr, 2000),
        s.env.hint()
    );
    assert!(
        elapsed < Duration::from_secs(60),
        "the prepare deadline should bound the rollback (took {elapsed:?}); {}",
        s.env.hint()
    );
    // The predecessor was never signalled and still serves.
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        s.daemon_n.running(),
        "predecessor stopped; {}",
        s.env.hint()
    );
    let after = read_pid_file_opt(&s.env.pid_file)?
        .with_context(|| format!("PID file missing after rollback; {}", s.env.hint()))?;
    assert_eq!(after.pid, s.pid_n.pid, "{}", s.env.hint());
    std::os::unix::net::UnixStream::connect(&s.env.control_sock).with_context(|| {
        format!(
            "the predecessor's control socket should still accept; {}",
            s.env.hint()
        )
    })?;
    assert_eq!(
        s.store.current_version()?.as_ref(),
        Some(&s.version_n),
        "the activation pointer must stay on N; {}",
        s.env.hint()
    );
    assert_eq!(
        s.store.current_root()?.as_ref(),
        Some(&s.root_n),
        "{}",
        s.env.hint()
    );
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(
        s.env.pid_file.with_extension("pid.handover"),
    )?)?;
    assert_eq!(
        record["phase"],
        "aborted",
        "hand-over record: {record}; {}",
        s.env.hint()
    );
    assert_pid_file_invariant(&s.env, &mut [&mut s.daemon_n], &[]);
    Ok(())
}

/// The successor's drain signal fails (`kill()` returning `EPERM`) while the
/// predecessor is alive. The predecessor was never asked to drain, so the
/// hand-over must end before commit: the predecessor keeps its PID file and
/// keeps serving, the activation pointer stays on N, and the coordinator says
/// so. Before the fix the successor recorded `committed` before signalling,
/// so the coordinator, polling the record, published N+1 while N went on
/// serving and reported that N "was told to drain". The fault holds the
/// window open for a second so that it is observed deterministically.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn failed_drain_signal_leaves_the_predecessor_serving_and_the_pointer_unchanged() -> Result<()> {
    let mut s = start_scenario(
        "failed_drain_signal_leaves_the_predecessor_serving_and_the_pointer_unchanged",
        &[],
    )?;
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    let (output, elapsed) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[("AH_DAEMON_UPGRADE_FAULT", "drain-signal")],
        "activation",
    )?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !output.status.success(),
        "activation unexpectedly succeeded; {}",
        s.env.hint()
    );
    assert!(
        elapsed < Duration::from_secs(60),
        "a failed signal should end the activation promptly (took {elapsed:?}); {}",
        s.env.hint()
    );
    let predecessor_intact = format!(
        "predecessor daemon pid {} still owns the PID file",
        s.pid_n.pid
    );
    for needed in [
        "the predecessor was never signalled",
        "last phase failed-before-commit",
        "signalling old daemon pid",
        predecessor_intact.as_str(),
        "the activation pointer was not changed",
    ] {
        assert!(
            stderr.contains(needed),
            "the report should say {needed:?}: {}; {}",
            tail(&stderr, 2000),
            s.env.hint()
        );
    }
    for falsehood in [
        "was told to drain",
        "already names",
        "committed the hand-over",
    ] {
        assert!(
            !stderr.contains(falsehood),
            "the report must not claim {falsehood:?} for a predecessor that was never signalled: {}; {}",
            tail(&stderr, 2000),
            s.env.hint()
        );
    }
    if let Some(successor_pid) = successor_pid_from(&stderr) {
        assert!(
            !pid_running(successor_pid),
            "the successor should have exited; {}",
            s.env.hint()
        );
    }
    // The predecessor was never signalled: it keeps its PID file and serves.
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        s.daemon_n.running(),
        "predecessor stopped; {}",
        s.env.hint()
    );
    let after = read_pid_file_opt(&s.env.pid_file)?
        .with_context(|| format!("PID file missing after a failed signal; {}", s.env.hint()))?;
    assert_eq!(after.pid, s.pid_n.pid, "{}", s.env.hint());
    assert_eq!(after.version, "N", "{}", s.env.hint());
    std::os::unix::net::UnixStream::connect(&s.env.control_sock).with_context(|| {
        format!(
            "the predecessor's control socket should still accept; {}",
            s.env.hint()
        )
    })?;
    assert_eq!(
        s.store.current_version()?.as_ref(),
        Some(&s.version_n),
        "the activation pointer must stay on N when the predecessor was never signalled; {}",
        s.env.hint()
    );
    assert_eq!(
        s.store.current_root()?.as_ref(),
        Some(&s.root_n),
        "{}",
        s.env.hint()
    );
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(
        s.env.pid_file.with_extension("pid.handover"),
    )?)?;
    assert_eq!(
        record["phase"],
        "failed-before-commit",
        "hand-over record: {record}; {}",
        s.env.hint()
    );
    assert_pid_file_invariant(&s.env, &mut [&mut s.daemon_n], &[]);
    Ok(())
}

/// The predecessor's own SIGTERM drain is bounded and reported: a stalled
/// shutdown step is cut off at the watchdog deadline, the PID file and sockets
/// are released, and the stalled phase is named in the daemon log.
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn sigterm_drain_is_bounded_by_the_shutdown_watchdog() -> Result<()> {
    let mut env = Env::new("sigterm_drain_is_bounded_by_the_shutdown_watchdog")?;
    let mut daemon = spawn_daemon(
        &env,
        "N",
        &[
            ("AH_DAEMON_SHUTDOWN_DEADLINE_SECS", "2"),
            ("AH_DAEMON_TEST_SHUTDOWN_STALL_MS", "600000"),
            ("AH_DAEMON_TEST_SHUTDOWN_STALL_PHASE", "before-pid-release"),
        ],
    )?;
    wait_for_pid_file(&env, Duration::from_secs(120), |pf| pf.pid == daemon.pid())?;
    let started = Instant::now();
    unsafe { libc::kill(daemon.pid() as libc::pid_t, libc::SIGTERM) };
    let status = daemon.wait_exit(Duration::from_secs(30));
    let elapsed = started.elapsed();
    env.log(format!("daemon exit {status:?} after {elapsed:?}"));
    assert!(
        status.is_some_and(|st| st.success()),
        "the watchdog should end the stalled shutdown with status 0, got {status:?}; {}",
        env.hint()
    );
    assert!(
        elapsed < Duration::from_secs(20),
        "shutdown took {elapsed:?} despite a 2 s deadline; {}",
        env.hint()
    );
    assert!(
        !env.pid_file.exists(),
        "PID file left behind; {}",
        env.hint()
    );
    assert!(
        !env.control_sock.exists(),
        "control socket left behind; {}",
        env.hint()
    );
    // The report goes to stderr directly and to the daemon log.
    let stderr = std::fs::read_to_string(env.root.join("daemon-N.stderr.log")).unwrap_or_default();
    assert!(
        stderr.contains("exceeded its drain deadline")
            && stderr.contains("test-stall-before-pid-release"),
        "the watchdog should report the stalled phase on stderr; {}",
        env.hint()
    );
    let daemon_log = std::fs::read_to_string(&env.daemon_log).unwrap_or_default();
    assert!(
        daemon_log.contains("exceeded its drain deadline")
            && daemon_log.contains("stalled_phase")
            && daemon_log.contains("test-stall-before-pid-release"),
        "the watchdog should report the stalled phase in the daemon log; {}",
        env.hint()
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
/// What a successor that opened the shared daemon database would change in
/// it: the applied migrations (`ah_schema_migrations`, written when the open
/// migrates), the replica registry (`server_nodes`, keyed by node id, which
/// embeds the writer's pid) and the durable salvage-window extension the
/// `--upgrade-from` path publishes. Heartbeat columns the live predecessor
/// keeps updating are left out, so the fingerprint is stable while it serves.
fn database_fingerprint(env: &Env) -> Result<Vec<String>> {
    let db_path = env.root.join("ah-home").join("daemon.sqlite");
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening {}; {}", db_path.display(), env.hint()))?;
    conn.busy_timeout(Duration::from_secs(10))?;
    let mut rows = Vec::new();
    for (label, sql) in [
        ("migration", "SELECT * FROM ah_schema_migrations ORDER BY 1"),
        (
            "server_node",
            "SELECT node_id, version FROM server_nodes ORDER BY 1",
        ),
        (
            "salvage_extension",
            "SELECT * FROM salvage_window_extensions ORDER BY 1",
        ),
    ] {
        let mut stmt = conn.prepare(sql).with_context(|| format!("preparing {sql}"))?;
        let columns = stmt.column_count();
        let mut query = stmt.query([])?;
        while let Some(row) = query.next()? {
            let mut cells = Vec::with_capacity(columns);
            for i in 0..columns {
                let value: rusqlite::types::Value = row.get(i)?;
                cells.push(format!("{value:?}"));
            }
            rows.push(format!("{label}: {}", cells.join(" | ")));
        }
    }
    Ok(rows)
}

/// DBISO-AREQ1: a hand-over rolled back before commit must leave the shared
/// database exactly as the predecessor's build left it. Opening the database
/// migrates it, and a migration the successor's build adds is one the
/// predecessor's build refuses on its next start, so the successor must not
/// open it (nor publish the salvage extension through it) before commit.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn rolled_back_handover_leaves_the_shared_database_untouched() -> Result<()> {
    let mut s = start_scenario(
        "rolled_back_handover_leaves_the_shared_database_untouched",
        &[],
    )?;
    let before = database_fingerprint(&s.env)?;
    assert!(
        before.iter().any(|row| row.starts_with("migration: ")),
        "the predecessor should have migrated the database at start: {before:#?}; {}",
        s.env.hint()
    );
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    let (output, _) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[
            ("AH_DAEMON_ACTIVATION_PREPARE_TIMEOUT_SECS", "5"),
            ("AH_DAEMON_TEST_UPGRADE_PREPARE_DELAY_MS", "600000"),
        ],
        "activation",
    )?;
    assert!(
        !output.status.success(),
        "activation unexpectedly succeeded; {}",
        s.env.hint()
    );
    assert!(
        s.daemon_n.running(),
        "predecessor stopped; {}",
        s.env.hint()
    );
    let after = database_fingerprint(&s.env)?;
    s.env.log(format!(
        "database before: {before:#?}\ndatabase after: {after:#?}"
    ));
    assert_eq!(
        before,
        after,
        "a rolled-back hand-over changed the shared database (migrations, server_nodes or the salvage extension); {}",
        s.env.hint()
    );
    assert_pid_file_invariant(&s.env, &mut [&mut s.daemon_n], &[]);
    Ok(())
}

/// A recorded session runner, started the way a terminal launch starts one
/// (`ah agent record --headless --passthrough` against the daemon's task
/// manager socket; it is the test's child, not the daemon's).
struct Runner {
    child: Child,
    stop_file: PathBuf,
}

impl Runner {
    fn spawn(env: &Env, session_id: &str) -> Result<Self> {
        let stop_file = env.root.join(format!("{session_id}.stop"));
        let script = format!(
            "printf '{session_id}:pre\\n'; \
             while [ ! -f '{}' ]; do printf '{session_id}:tick\\n'; sleep 0.2; done; \
             printf '{session_id}:post\\n'",
            stop_file.display()
        );
        let mut cmd = env.command();
        cmd.env("AH_DAEMON_PAYLOAD_VERSION", "N")
            .env("AH_RUNNER_VERSION", "N")
            // Never start a daemon of its own: the session must reach the
            // successor through the hand-over, not through a fresh daemon.
            .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
            .args([
                "agent",
                "record",
                "--headless",
                "--passthrough",
                "--session-id",
                session_id,
                "--task-manager-socket",
            ])
            .arg(&env.task_manager_sock)
            .arg("--session-socket")
            .arg(env.root.join("run").join(format!("{session_id}.sock")))
            .arg("--runner-manifest")
            .arg(env.root.join(format!("{session_id}.runner.json")))
            .arg("--")
            .args(["bash", "-c", &script])
            .stdout(std::fs::File::create(
                env.root.join(format!("{session_id}.stdout.log")),
            )?)
            .stderr(std::fs::File::create(
                env.root.join(format!("{session_id}.stderr.log")),
            )?);
        let child = cmd.spawn().context("spawning ah agent record")?;
        Ok(Self { child, stop_file })
    }

    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.stop_file, b"stop");
        if self.running() {
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.running() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            if self.running() {
                let _ = self.child.kill();
            }
        }
        let _ = self.child.wait();
    }
}

fn wait_for_session_events(
    env: &Env,
    session_id: &str,
    expected: usize,
    timeout: Duration,
) -> Result<Vec<ah_rest_api_contract::SessionEvent>> {
    let path =
        ah_rest_server::ahr_events::events_ahr_path(&env.root.join("recordings"), session_id);
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(events) = ah_rest_server::ahr_events::reconstruct_session_events(&path) {
            if events.len() >= expected {
                return Ok(events);
            }
        }
        if Instant::now() >= deadline {
            let got = ah_rest_server::ahr_events::reconstruct_session_events(&path)
                .map(|events| events.len())
                .unwrap_or(0);
            bail!(
                "timed out after {timeout:?} waiting for {expected} events of {session_id} in {}; got {got}; {}",
                path.display(),
                env.hint()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The predecessor's force-termination (SIGKILL past the drain deadline) must
/// not end a live recorded session: the runner is not in the daemon's process
/// group and is not bound to the daemon's lifetime, keeps running through the
/// hand-over, and its recorder reconnects to the successor, which records the
/// session's end. (Sessions the daemon itself spawns through its REST executor
/// are bound to the daemon's lifetime by design and end with any daemon exit,
/// graceful or not; see the issue file.)
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn session_runner_survives_the_predecessors_force_termination_and_reconnects() -> Result<()> {
    let session_id = "ho-survivor";
    let mut s = start_scenario(
        "session_runner_survives_the_predecessors_force_termination_and_reconnects",
        &[
            ("AH_DAEMON_SHUTDOWN_DEADLINE_SECS", "0"),
            ("AH_DAEMON_TEST_SHUTDOWN_STALL_MS", "600000"),
            ("AH_DAEMON_TEST_SHUTDOWN_STALL_PHASE", "before-pid-release"),
        ],
    )?;
    let mut runner = Runner::spawn(&s.env, session_id)?;
    let before = wait_for_session_events(&s.env, session_id, 1, Duration::from_secs(60))?;
    s.env.log(format!("events before the hand-over: {before:?}"));
    assert!(runner.running(), "runner exited early; {}", s.env.hint());

    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    let (output, _) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[("AH_DAEMON_UPGRADE_DRAIN_TIMEOUT_SECS", "4")],
        "activation",
    )?;
    let successor = assert_handover_succeeded(&mut s, &output)?;
    let status = s.daemon_n.wait_exit(Duration::from_secs(15));
    assert_eq!(
        status.and_then(|st| st.signal()),
        Some(libc::SIGKILL),
        "the stalled predecessor should have been force-terminated, got {status:?}; {}",
        s.env.hint()
    );
    // Well past the recorder's 250 ms parent-lifetime poll.
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        runner.running(),
        "the session runner died with the force-terminated predecessor; {}",
        s.env.hint()
    );

    std::fs::write(&runner.stop_file, b"stop")?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let exit = loop {
        if let Some(st) = runner.child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            bail!("runner did not exit after its stop file; {}", s.env.hint());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        exit.success(),
        "runner exited with {exit}; {}",
        s.env.hint()
    );
    // The terminal event is produced after the takeover, so it can only have
    // been recorded by the successor the recorder reconnected to.
    let after = wait_for_session_events(
        &s.env,
        session_id,
        before.len() + 1,
        Duration::from_secs(30),
    )?;
    s.env.log(format!("events after the hand-over: {after:?}"));
    assert_pid_file_invariant(&s.env, &mut [&mut s.daemon_n], &[successor.pid]);
    stop_successor(&s.env, successor.pid);
    Ok(())
}

/// Successor-side regression for issue
/// `2026-10-29-hot-upgrade-successor-stuck-starting` (defect A): a committed
/// successor that is still starting when the coordinator's takeover backstop
/// expires. The coordinator must report the state truthfully — the successor
/// is running, holds the instance lock, and is in a named startup step; no
/// "no daemon is running" — and the activation pointer must already name N+1
/// (published at commit), so when the successor finishes, the running daemon
/// and the pointer agree.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn committed_successor_still_starting_at_the_backstop_is_reported_and_owns_the_activation()
-> Result<()> {
    let mut s = start_scenario(
        "committed_successor_still_starting_at_the_backstop_is_reported_and_owns_the_activation",
        &[],
    )?;
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    let (output, elapsed) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[
            // The backstop counts from the spawn and is never shorter than
            // the prepare budget, so both are short here; committing takes
            // the successor about a second.
            ("AH_DAEMON_ACTIVATION_PREPARE_TIMEOUT_SECS", "6"),
            ("AH_DAEMON_ACTIVATION_TAKEOVER_TIMEOUT_SECS", "6"),
            // Models a cold start that outlasts the backstop.
            ("AH_DAEMON_UPGRADE_REBIND_DELAY_MS", "25000"),
        ],
        "activation",
    )?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !output.status.success(),
        "the activation should report the backstop; {}",
        s.env.hint()
    );
    assert!(
        elapsed < Duration::from_secs(20),
        "the coordinator should stop waiting at its 6 s backstop, not when the successor finishes (took {elapsed:?}); {}",
        s.env.hint()
    );
    let successor_pid = successor_pid_from(&stderr).with_context(|| {
        format!(
            "no successor pid in: {}; {}",
            tail(&stderr, 2000),
            s.env.hint()
        )
    })?;
    for needed in [
        "is still running",
        "It was left running to finish the takeover",
        "last phase starting (startup step: test hook: delaying the rebind",
        "the activation pointer already names",
        "is held, so `ah` commands wait for the successor",
        "Follow its progress in",
    ] {
        assert!(
            stderr.contains(needed),
            "the report should say {needed:?}: {}; {}",
            tail(&stderr, 2000),
            s.env.hint()
        );
    }
    for contradiction in ["no daemon is running", "activation pointer was not changed"] {
        assert!(
            !stderr.contains(contradiction),
            "the report must not claim {contradiction:?} while the successor runs: {}; {}",
            tail(&stderr, 2000),
            s.env.hint()
        );
    }
    // The state the report describes, checked directly.
    assert!(
        pid_running(successor_pid),
        "successor pid {successor_pid} should still be running; {}",
        s.env.hint()
    );
    assert!(
        ah_server::pidfile::daemon_instance_running(&s.env.pid_file),
        "the starting successor should hold the instance lock; {}",
        s.env.hint()
    );
    assert_eq!(
        s.store.current_version()?.as_ref(),
        Some(&s.version_np1),
        "the activation pointer must name N+1 once the successor committed; {}",
        s.env.hint()
    );
    // The successor finishes on its own and agrees with the pointer.
    let successor = wait_for_pid_file(&s.env, Duration::from_secs(90), |pf| {
        pf.pid == successor_pid
    })?;
    assert_publishes_this_builds_identity(&s.env, &successor);
    assert_eq!(
        s.store.current_version()?.as_ref(),
        Some(&s.version_np1),
        "{}",
        s.env.hint()
    );
    assert_pid_file_invariant(&s.env, &mut [&mut s.daemon_n], &[successor.pid]);
    stop_successor(&s.env, successor.pid);
    Ok(())
}

/// The drain signal is delivered but the successor cannot record `committed`
/// (nor any later phase), so the hand-over record stays `signalling` while
/// the predecessor drains and the successor takes over. The coordinator must
/// read the predecessor letting go of its PID file as proof that the signal
/// was delivered: it publishes the activation pointer and reports the
/// still-starting successor as committed. Otherwise, at its backstop, it
/// reported the hand-over as undecided with the pointer still on N while N
/// had exited and N+1 was taking over — the running daemon and the pointer
/// naming different versions, which c3a569ec1 had ruled out.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn unrecorded_commit_is_proven_by_the_predecessor_letting_go() -> Result<()> {
    let mut s = start_scenario(
        "unrecorded_commit_is_proven_by_the_predecessor_letting_go",
        &[],
    )?;
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    let (output, elapsed) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[
            ("AH_DAEMON_UPGRADE_FAULT", "commit-unrecorded"),
            ("AH_DAEMON_ACTIVATION_PREPARE_TIMEOUT_SECS", "6"),
            ("AH_DAEMON_ACTIVATION_TAKEOVER_TIMEOUT_SECS", "6"),
            // Keeps the successor starting past the backstop, so the
            // coordinator has to decide from the record and the predecessor
            // alone, not from a completed takeover.
            ("AH_DAEMON_UPGRADE_REBIND_DELAY_MS", "25000"),
        ],
        "activation",
    )?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !output.status.success(),
        "the activation should report the backstop; {}",
        s.env.hint()
    );
    assert!(
        elapsed < Duration::from_secs(20),
        "the coordinator should stop waiting at its 6 s backstop (took {elapsed:?}); {}",
        s.env.hint()
    );
    let successor_pid = successor_pid_from(&stderr).with_context(|| {
        format!(
            "no successor pid in: {}; {}",
            tail(&stderr, 2000),
            s.env.hint()
        )
    })?;
    for needed in [
        "It was left running to finish the takeover",
        "last phase signalling",
        "the activation pointer already names",
    ] {
        assert!(
            stderr.contains(needed),
            "the report should say {needed:?}: {}; {}",
            tail(&stderr, 2000),
            s.env.hint()
        );
    }
    for contradiction in [
        "has not recorded whether its drain signal",
        "activation pointer was not changed",
        "no daemon is running",
    ] {
        assert!(
            !stderr.contains(contradiction),
            "the report must not claim {contradiction:?} once the predecessor let go: {}; {}",
            tail(&stderr, 2000),
            s.env.hint()
        );
    }
    assert_eq!(
        s.store.current_version()?.as_ref(),
        Some(&s.version_np1),
        "the predecessor let go, so the activation is the successor's and the pointer must name N+1; {}",
        s.env.hint()
    );
    // The fault really kept the record in doubt throughout.
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(
        s.env.pid_file.with_extension("pid.handover"),
    )?)?;
    assert_eq!(
        record["phase"],
        "signalling",
        "hand-over record: {record}; {}",
        s.env.hint()
    );
    let successor = wait_for_pid_file(&s.env, Duration::from_secs(90), |pf| {
        pf.pid == successor_pid
    })?;
    assert_publishes_this_builds_identity(&s.env, &successor);
    assert_eq!(
        s.store.current_version()?.as_ref(),
        Some(&s.version_np1),
        "{}",
        s.env.hint()
    );
    assert_pid_file_invariant(&s.env, &mut [&mut s.daemon_n], &[successor.pid]);
    stop_successor(&s.env, successor.pid);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
/// The pid of the successor named in an activation report.
fn successor_pid_from(stderr: &str) -> Option<u32> {
    let rest = stderr.split("successor daemon pid ").nth(1)?;
    rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// A fake `zfs` and `mount` for the resource reconciler, so a test can give it
/// a ledger and a slow substrate without touching the host's pools or mounts:
/// every call costs `latency_s` (a loaded pool's control-plane latency) and is
/// logged with its wall-clock time; every named dataset or snapshot is absent;
/// a whole-pool listing and the mount table are empty.
/// A fake `zfs` and `mount` in `dir`, logging every `zfs` call to the returned
/// log. `dir` is chosen before the predecessor starts, because the successor
/// runs with the predecessor's `PATH` (specs/Live-Upgrades.md OD-18).
fn fake_substrate_bin(dir: &Path, latency_s: &str) -> Result<(PathBuf, PathBuf)> {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = dir.to_path_buf();
    std::fs::create_dir_all(&dir)?;
    let log = dir.join("fake-zfs-calls.log");
    // The wall-clock time of each call, in seconds with a fraction: GNU
    // `date` has `%N`; macOS's does not, and its Perl has `Time::HiRes`.
    let now = if cfg!(target_os = "macos") {
        "/usr/bin/perl -MTime::HiRes=time -e 'printf \"%.6f\", time'"
    } else {
        "date +%s.%N"
    };
    let zfs = format!(
        r#"#!/bin/sh
echo "$({now}) $*" >> '{log}'
sleep {latency_s}
case "$1" in
  list)
    case " $* " in *" -d 0 "*) echo fxpool; exit 0 ;; esac
    shift
    missing=0
    while [ $# -gt 0 ]; do
      case "$1" in
        -o|-t|-d|-s|-S) shift 2 ;;
        -*) shift ;;
        *) echo "cannot open '$1': dataset does not exist" >&2; missing=1; shift ;;
      esac
    done
    exit $missing ;;
  get)
    for last in "$@"; do :; done
    echo "cannot open '$last': dataset does not exist" >&2; exit 1 ;;
  *) echo "fake zfs: unsupported: $*" >&2; exit 2 ;;
esac
"#,
        log = log.display()
    );
    for (name, body) in [("zfs", zfs.as_str()), ("mount", "#!/bin/sh\nexit 0\n")] {
        let path = dir.join(name);
        std::fs::write(&path, body)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok((dir, log))
}

/// Add `count` running ZFS branch intents on the fake pool to the daemon
/// ledger, as a busy host accumulates one per session branch.
fn seed_ledger(env: &Env, count: usize) -> Result<Vec<String>> {
    let db_url = format!(
        "sqlite:{}",
        env.root.join("ah-home").join("daemon.sqlite").display()
    );
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let db = ah_local_db::Database::open(&db_url, &Default::default()).await?;
        let store = ah_local_db::ResourceIntentStore::new(db.pool());
        let mut names = Vec::with_capacity(count);
        for i in 0..count {
            let branch = format!("fxbr{i:05}");
            let planned = format!("fxpool/ws-ah_branch_{branch}");
            store.ensure_branch(&branch).await?;
            let intent = store
                .commit_intent(&ah_local_db::ResourceIntentPlan {
                    branch_id: branch.clone(),
                    provider: ah_local_db::ResourceProvider::Zfs,
                    resource_kind: "clone".to_string(),
                    planned_name: planned.clone(),
                    idempotency_token: format!("zfs:clone:fxpool/ws:{branch}"),
                })
                .await?;
            store.record_identity(&intent.id, &planned).await?;
            names.push(planned);
        }
        db.close().await;
        Ok::<_, anyhow::Error>(names)
    })
}

/// Startup regression for issue
/// `2026-10-29-hot-upgrade-successor-stuck-starting` (defect B): the
/// successor's PID file must not wait for the resource reconciler's per-row
/// work. With 120 ledger rows on a substrate answering in 0.1 s the startup
/// passes alone take about 50 s (four probes per row); the hand-over must still
/// complete well before that (the bound is 40 s; it takes 1 to 5 s), and the
/// probes must still happen, after the PID file. The second check is the
/// load-independent one: with the passes awaited before the PID file (the
/// defect), every probe of a ledger target precedes the takeover and none
/// follows it, however slow the host is. The time bound stays generous so a
/// loaded host does not fail the fixed build.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn successor_publishes_its_pid_file_without_waiting_for_ledger_reconciliation() -> Result<()> {
    const ROWS: usize = 120;
    // The successor inherits the predecessor's `PATH`, so the fake substrate
    // is on it from the start (empty until it is written below; the
    // predecessor runs no reconciler).
    let fake_dir = std::env::temp_dir().join(format!(
        "ahho-fake-substrate-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let path = format!(
        "{}:{}",
        fake_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut s = start_scenario(
        "successor_publishes_its_pid_file_without_waiting_for_ledger_reconciliation",
        &[("PATH", path.as_str())],
    )?;
    let targets = seed_ledger(&s.env, ROWS)?;
    let (_fake_bin, zfs_log) = fake_substrate_bin(&fake_dir, "0.1")?;
    let snapshots_socket = s.env.root.join("run").join("no-snapshots-daemon.sock");
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    let (output, elapsed) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[
            // The successor runs the reconciler, against the fake substrate
            // only: its own deployment id, pool and privileged-daemon socket.
            ("AH_FS_RECONCILE_ENABLED", "1"),
            ("PATH", path.as_str()),
            ("AH_ZFS_BASE_DATASET", "fxpool/ws"),
            ("AH_DEPLOYMENT_ID", "ahho-fixture"),
            (
                "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
                snapshots_socket.to_str().context("socket path")?,
            ),
        ],
        "activation",
    )?;
    let took_over_at = std::time::SystemTime::now();
    let successor = assert_handover_succeeded(&mut s, &output)?;
    assert!(
        elapsed < Duration::from_secs(40),
        "the hand-over took {elapsed:?}: the successor's PID file waited for per-row reconciliation; {}",
        s.env.hint()
    );
    // The reconciler still does its work, in the background, after the PID
    // file: a ledger target is probed after the takeover.
    let took_over_secs = took_over_at
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or_default();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let calls = std::fs::read_to_string(&zfs_log).unwrap_or_default();
        let probed_after = calls.lines().any(|line| {
            let mut fields = line.splitn(2, ' ');
            let at = fields.next().and_then(|t| t.parse::<f64>().ok()).unwrap_or(0.0);
            let args = fields.next().unwrap_or("");
            at > took_over_secs && targets.iter().any(|t| args.contains(t.as_str()))
        });
        if probed_after {
            break;
        }
        if Instant::now() >= deadline {
            bail!(
                "the resource reconciler never probed a ledger target after the takeover ({} calls logged in {}); {}",
                calls.lines().count(),
                zfs_log.display(),
                s.env.hint()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_pid_file_invariant(&s.env, &mut [&mut s.daemon_n], &[successor.pid]);
    stop_successor(&s.env, successor.pid);
    Ok(())
}

/// The payload identity fingerprints the host tools the daemon's `PATH`
/// resolves. An activation hook runs with another `PATH` than the shells the
/// sessions run in (Home Manager's activation, a systemd unit), so a successor
/// that took the coordinator's `PATH` published another identity than its
/// predecessor, and the next strict launch replaced it. The successor takes
/// the predecessor's `PATH` instead (specs/Live-Upgrades.md OD-18), read from
/// `/proc/<pid>/environ`.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn successor_inherits_the_predecessors_path() -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    // A host tool only the predecessor's `PATH` resolves.
    let tool = match std::env::consts::ARCH {
        "aarch64" => "qemu-system-aarch64",
        _ => "qemu-system-x86_64",
    };
    let tools = std::env::temp_dir().join(format!("ahho-tools-{}", std::process::id()));
    std::fs::create_dir_all(&tools)?;
    let fake_tool = tools.join(tool);
    std::fs::write(&fake_tool, "#!/bin/sh\nexit 0\n")?;
    std::fs::set_permissions(&fake_tool, std::fs::Permissions::from_mode(0o755))?;
    let base_path = std::env::var("PATH").unwrap_or_default();
    let predecessor_path = format!("{}:{base_path}", tools.display());

    let mut s = start_scenario(
        "successor_inherits_the_predecessors_path",
        &[("PATH", predecessor_path.as_str())],
    )?;
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    // The coordinator runs with the plain `PATH`, as an activation hook does.
    let (output, _) = run_activation(
        &mut s.env,
        &root_np1,
        &version_np1,
        &[("PATH", base_path.as_str())],
        "activation",
    )?;
    assert!(
        output.status.success(),
        "activation failed: {}; {}",
        tail(&String::from_utf8_lossy(&output.stderr), 2000),
        s.env.hint()
    );
    let successor = read_pid_file_opt(&s.env.pid_file)?
        .with_context(|| format!("no PID file after the hand-over; {}", s.env.hint()))?;
    let resolved = format!("{tool}={}", fake_tool.canonicalize()?.display());
    let fingerprint = successor.version.split_once("|runtime-tools:").map(|(_, tools)| tools);
    let inherited =
        fingerprint.is_some_and(|tools| tools.split(',').any(|entry| entry == resolved));
    stop_successor(&s.env, successor.pid);
    let _ = std::fs::remove_dir_all(&tools);
    assert!(
        inherited,
        "the successor's identity does not resolve {tool} from the predecessor's PATH: {:?}; {}",
        successor.version,
        s.env.hint()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// The same guarantees through the in-place hand-over (macOS)
// ---------------------------------------------------------------------------
//
// On macOS an activation hands the daemon over by exec in place
// (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)", operator
// decision 2026-11-20): the daemon drains, keeps its listening sockets and PID
// file, and execs the new build under its own pid. The daemon of these tests
// runs from an app bundle's daemon binary, which the test updates in place
// before the public activation (`common/in_place_handover.rs`).

/// A live daemon "N" running from an app bundle's daemon binary under this
/// test's root, with the given extra environment.
#[cfg(target_os = "macos")]
fn start_in_place_scenario(
    test_name: &str,
    daemon_env: &[(&str, &str)],
) -> Result<(Env, Daemon, DaemonPidFile)> {
    let mut env = Env::new(test_name)?;
    env.log(format!("test {test_name}; daemon env {daemon_env:?}"));
    let bundle_bin = in_place_handover::bundle_daemon_bin(&env.root);
    in_place_handover::update_bundle_in_place(&bundle_bin);
    in_place_handover::warm(&bundle_bin);
    in_place_handover::warm(&env.ah_bin);
    // A loaded host can take minutes to start the new image; the hand-over
    // must not fall back for that (the default is the daemon discovery
    // timeout, 120 s).
    let mut daemon_env = daemon_env.to_vec();
    daemon_env.push(("AH_DAEMON_EXEC_READY_TIMEOUT_SECS", "600"));
    let mut daemon = spawn_daemon_running(&env, &bundle_bin, Some("N"), "N", &daemon_env)?;
    let pid = daemon.pid();
    let pid_n = wait_for_pid_file(&env, IN_PLACE_BOUND, |pf| {
        pf.pid == pid && pf.version == "N"
    })?;
    assert!(daemon.running(), "{}", env.hint());
    env.log(format!("daemon N serving as pid {pid}"));
    Ok((env, daemon, pid_n))
}

/// Update the bundle's daemon binary in place and run the public macOS
/// activation of it, which asks the daemon to exec it in place.
#[cfg(target_os = "macos")]
fn hand_over_in_place(env: &mut Env, label: &str) -> Result<(Output, Duration)> {
    let bundle_bin = in_place_handover::bundle_daemon_bin(&env.root);
    in_place_handover::update_bundle_in_place(&bundle_bin);
    in_place_handover::warm(&bundle_bin);
    let args = in_place_handover::bundle_activation_args(
        &bundle_bin,
        &env.activation_store,
        &env.pid_file,
    );
    run_activation_with(env, args, &[], label)
}

/// Whether the runner of `session_id` logged that its control link to the task
/// manager was re-established (`ah_tui::recorder_control_link`: a link that is
/// lost reconnects), in this test's shared log.
#[cfg(target_os = "macos")]
fn recorder_link_reestablished(env: &Env, session_id: &str) -> bool {
    std::fs::read_to_string(&env.daemon_log)
        .unwrap_or_default()
        .lines()
        .any(|line| {
            line.contains("recorder control link re-established") && line.contains(session_id)
        })
}

/// After an in-place hand-over: the PID file the new image republished names
/// the daemon's pid, which still runs, and the bundle's (new) binary as its
/// identity; no other process took the daemon's place.
#[cfg(target_os = "macos")]
fn assert_handed_over_in_place(
    env: &Env,
    daemon: &mut Daemon,
    before: &DaemonPidFile,
    output: &Output,
) -> Result<DaemonPidFile> {
    assert!(
        output.status.success(),
        "activation failed: {}; {}",
        tail(&String::from_utf8_lossy(&output.stderr), 2000),
        env.hint()
    );
    let bundle_bin = in_place_handover::bundle_daemon_bin(&env.root);
    let after = wait_for_pid_file(env, IN_PLACE_BOUND, |pf| {
        in_place_handover::republished_by_the_bundle_image(pf, before, &bundle_bin)
    })?;
    assert!(
        daemon.running() && pid_running(after.pid),
        "the daemon process (the job) still runs after the exec; {}",
        env.hint()
    );
    assert_eq!(
        ah_server::exec_handover::read_exec_record(&env.pid_file).map(|record| record.stage),
        Some(ah_server::exec_handover::ExecStage::Serving),
        "{}",
        env.hint()
    );
    Ok(after)
}

/// `session_runner_survives_the_predecessors_force_termination_and_reconnects`
/// through the in-place hand-over: a live recorded session keeps running
/// while its daemon execs the new build (no process ends; the runner is not
/// the daemon's child), and its recorder reconnects to the new image, which
/// records the session's end.
#[cfg(target_os = "macos")]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn session_runner_survives_the_in_place_handover_and_reconnects() -> Result<()> {
    let session_id = "ip-survivor";
    let (mut env, mut daemon, pid_n) = start_in_place_scenario(
        "session_runner_survives_the_in_place_handover_and_reconnects",
        &[],
    )?;
    let mut runner = Runner::spawn(&env, session_id)?;
    let before = wait_for_session_events(&env, session_id, 1, IN_PLACE_BOUND)?;
    env.log(format!("events before the hand-over: {before:?}"));
    assert!(runner.running(), "runner exited early; {}", env.hint());

    let (output, _) = hand_over_in_place(&mut env, "activation")?;
    let after_pf = assert_handed_over_in_place(&env, &mut daemon, &pid_n, &output)?;
    env.log(format!("the new image serves: {after_pf:?}"));
    // Well past the recorder's 250 ms parent-lifetime poll, as the
    // overlapping counterpart waits: an observation window, not a wait for
    // readiness.
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        runner.running(),
        "the session runner died with the in-place hand-over; {}",
        env.hint()
    );

    std::fs::write(&runner.stop_file, b"stop")?;
    let deadline = Instant::now() + IN_PLACE_BOUND;
    let exit = loop {
        if let Some(st) = runner.child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            bail!("runner did not exit after its stop file; {}", env.hint());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(exit.success(), "runner exited with {exit}; {}", env.hint());
    // The terminal event is produced after the exec, so it can only have been
    // recorded by the new image the recorder reconnected to.
    let after = wait_for_session_events(&env, session_id, before.len() + 1, IN_PLACE_BOUND)?;
    env.log(format!("events after the hand-over: {after:?}"));
    // The runner's connection ended at the exec and was made again to the new
    // image (the spec's answer: accepted connections end at the exec), and
    // nothing of the session was lost: exactly its start and its end.
    assert!(
        recorder_link_reestablished(&env, session_id),
        "the runner's control link was not re-established to the exec'd image; {}",
        env.hint()
    );
    // Every event but the recorder's monitoring capability profile (an
    // `Orchestration` event of kind `monitoring_capabilities` it records at
    // the start) is a status, and the statuses are exactly start and end.
    let statuses: Vec<_> = after
        .iter()
        .filter(|event| {
            !matches!(event, ah_rest_api_contract::SessionEvent::Orchestration(o)
                if o.kind
                    == ah_rest_api_contract::llm_traffic_sources::KIND_MONITORING_CAPABILITIES
                        .as_bytes())
        })
        .map(|event| match event {
            ah_rest_api_contract::SessionEvent::Status(status) => Some(status.status.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        statuses,
        vec![
            Some(ah_rest_api_contract::SessionStatus::Running),
            Some(ah_rest_api_contract::SessionStatus::Completed)
        ],
        "the session's events across the exec are exactly its start and its end: {after:?}; {}",
        env.hint()
    );
    let named = read_pid_file_opt(&env.pid_file)?
        .with_context(|| format!("no PID file after the hand-over; {}", env.hint()))?;
    assert_eq!(named.pid, daemon.pid(), "{}", env.hint());
    assert!(daemon.running(), "{}", env.hint());
    drop(daemon);
    let _ = std::fs::remove_dir_all(&env.root);
    Ok(())
}

/// `successor_publishes_its_pid_file_without_waiting_for_ledger_reconciliation`
/// through the in-place hand-over (issue
/// `2026-10-29-hot-upgrade-successor-stuck-starting`, defect B): the image
/// exec'd in place republishes its PID file, and records the hand-over
/// `serving`, without waiting for the resource reconciler's per-row work, which
/// still happens, after it.
///
/// The exec carries the daemon's environment into the new image, so the
/// reconciler and the fake substrate are the daemon's from its start (with an
/// empty ledger; its startup passes finish before the ledger is seeded). With
/// 120 ledger rows on a substrate answering in 2 s, the startup passes alone
/// take about 16 minutes (four probes per row); the hand-over must finish well
/// before that (the bound is 400 s, sized for a loaded macOS host where a
/// daemon start alone can take two minutes, as the overlapping test sizes 40 s
/// against 50 s on Linux), and a ledger target must be probed after it. The
/// second check is the load-independent one: with the passes awaited before
/// the PID file (the defect), every probe of a ledger target precedes the
/// hand-over's end and none follows it.
#[cfg(target_os = "macos")]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn in_place_image_publishes_its_pid_file_without_waiting_for_ledger_reconciliation() -> Result<()> {
    const ROWS: usize = 120;
    const LATENCY_S: &str = "2";
    const BOUND: Duration = Duration::from_secs(400);
    let test_name =
        "in_place_image_publishes_its_pid_file_without_waiting_for_ledger_reconciliation";
    let fake_dir = std::env::temp_dir().join(format!(
        "ahho-fake-substrate-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let (_fake_bin, zfs_log) = fake_substrate_bin(&fake_dir, LATENCY_S)?;
    let path = format!(
        "{}:{}",
        fake_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    // The socket of no privileged snapshots daemon, under a short path.
    let snapshots_socket = PathBuf::from("/tmp").join(format!(
        "ahho-nosnap-{}-{}.sock",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros()
            % 1_000_000_000
    ));
    let snapshots_socket = snapshots_socket.to_str().context("socket path")?.to_string();
    // The daemon runs the reconciler against the fake substrate only: its own
    // deployment id, pool and privileged-daemon socket.
    let (mut env, mut daemon, pid_n) = start_in_place_scenario(
        test_name,
        &[
            ("PATH", path.as_str()),
            ("AH_FS_RECONCILE_ENABLED", "1"),
            ("AH_ZFS_BASE_DATASET", "fxpool/ws"),
            ("AH_DEPLOYMENT_ID", "ahho-fixture"),
            ("AH_FS_SNAPSHOTS_DAEMON_SOCKET", snapshots_socket.as_str()),
        ],
    )?;
    // The first image's startup passes, over the empty ledger, are done
    // before the ledger is seeded: the probes of ledger targets are all the
    // new image's.
    let deadline = Instant::now() + IN_PLACE_BOUND;
    while !std::fs::read_to_string(&env.daemon_log)
        .unwrap_or_default()
        .contains("cleanup-candidate publish complete")
    {
        if Instant::now() >= deadline {
            bail!(
                "the first image's reconciler startup passes did not finish; {}",
                env.hint()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let targets = seed_ledger(&env, ROWS)?;
    let (output, elapsed) = hand_over_in_place(&mut env, "activation")?;
    let took_over_at = std::time::SystemTime::now();
    assert_handed_over_in_place(&env, &mut daemon, &pid_n, &output)?;
    assert!(
        elapsed < BOUND,
        "the hand-over took {elapsed:?}: the new image's PID file waited for per-row reconciliation; {}",
        env.hint()
    );
    // The reconciler still does its work, in the background, after the PID
    // file: a ledger target is probed after the hand-over.
    let took_over_secs = took_over_at
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or_default();
    let deadline = Instant::now() + IN_PLACE_BOUND;
    loop {
        let calls = std::fs::read_to_string(&zfs_log).unwrap_or_default();
        let probed_after = calls.lines().any(|line| {
            let mut fields = line.splitn(2, ' ');
            let at = fields.next().and_then(|t| t.parse::<f64>().ok()).unwrap_or(0.0);
            let args = fields.next().unwrap_or("");
            at > took_over_secs && targets.iter().any(|t| args.contains(t.as_str()))
        });
        if probed_after {
            break;
        }
        if Instant::now() >= deadline {
            bail!(
                "the resource reconciler never probed a ledger target after the hand-over ({} calls logged in {}); {}",
                calls.lines().count(),
                zfs_log.display(),
                env.hint()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let named = read_pid_file_opt(&env.pid_file)?
        .with_context(|| format!("no PID file after the hand-over; {}", env.hint()))?;
    assert_eq!(named.pid, daemon.pid(), "{}", env.hint());
    assert!(daemon.running(), "{}", env.hint());
    drop(daemon);
    let _ = std::fs::remove_dir_all(&fake_dir);
    let _ = std::fs::remove_dir_all(&env.root);
    Ok(())
}

/// The hand-over record's phase, read as JSON from `<pid file>.handover`.
#[cfg(not(target_os = "macos"))]
fn handover_phase(env: &Env) -> Option<String> {
    let raw = std::fs::read(env.pid_file.with_extension("pid.handover")).ok()?;
    let record: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    record.get("phase")?.as_str().map(str::to_string)
}

/// The per-user startup service never becomes a second candidate daemon in
/// the middle of a hand-over (`specs/Auto-Daemonization.md` § Toggling
/// afterwards, "A hand-over in progress"; amended 2026-12-08). A NixOS switch
/// starts the service while its activation hands the running daemon over; on
/// gpu-server-002 (2026-12-07) the service waited on the instance lock and
/// took it the moment the failing successor let go.
///
/// Here the successor commits and then fails its start 4 s later
/// (`AH_DAEMON_UPGRADE_FAULT=exit-after-commit`). The startup service
/// (`ah server start --at-startup`, run at startup on) is started while the
/// record names that live successor. It must exit with status 0 at once and
/// say why, and start nothing: no daemon serves after the failed hand-over
/// until something starts one.
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn the_startup_service_exits_rather_than_become_a_second_daemon_during_a_hand_over() -> Result<()> {
    let mut s = start_scenario(
        "the_startup_service_exits_rather_than_become_a_second_daemon_during_a_hand_over",
        &[],
    )?;
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    std::fs::write(
        s.env.root.join("ah-home").join("config.toml"),
        "[daemon]\nautostart = true\n",
    )?;

    // The activation, in the background: its successor commits, then fails.
    let mut activation = s.env.command();
    activation
        .args([
            "server",
            "activate-installed-version",
            "--storage-mode",
            "managed",
            "--version-id",
            version_np1.as_str(),
            "--runtime-channel",
            "test",
            "--installed-version-dir",
        ])
        .arg(&root_np1)
        .arg("--activation-store")
        .arg(&s.env.activation_store)
        .arg("--pid-file")
        .arg(&s.env.pid_file)
        .arg("--control-sock")
        .arg(&s.env.control_sock)
        .env("AH_DAEMON_UPGRADE_FAULT", "exit-after-commit")
        .env("AH_DAEMON_TEST_EXIT_AFTER_COMMIT_MS", "4000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let activation = std::thread::spawn(move || activation.reliable_output());

    // Wait until the successor has committed.
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if matches!(
            handover_phase(&s.env).as_deref(),
            Some("committed" | "draining" | "starting")
        ) {
            break;
        }
        if Instant::now() >= deadline {
            bail!("the successor never committed; {}", s.env.hint());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    s.env.log(format!("committed: phase {:?}", handover_phase(&s.env)));

    // The startup service, as the unit runs it, while the hand-over is under
    // way. Its own environment: no fault.
    let started = Instant::now();
    let mut service = s.env.command();
    service
        .args(["server", "start", "--no-access-point-loop", "--at-startup"])
        .stdout(std::fs::File::create(
            s.env.root.join("startup-service.stdout.log"),
        )?)
        .stderr(std::fs::File::create(
            s.env.root.join("startup-service.stderr.log"),
        )?);
    let mut service = Daemon {
        child: service.spawn().context("spawn the startup service")?,
        label: "startup-service".to_string(),
    };
    let service_pid = service.pid();
    let exited = service.wait_exit(Duration::from_secs(15));
    let took = started.elapsed();
    let said =
        std::fs::read_to_string(s.env.root.join("startup-service.stderr.log")).unwrap_or_default();
    s.env.log(format!(
        "startup service pid {service_pid}: exit {exited:?} after {took:?}; stderr: {}",
        tail(&said, 2000)
    ));

    let output = activation.join().expect("join the activation")?;
    s.env.log(format!(
        "activation: {:?}; stderr: {}",
        output.status,
        tail(&String::from_utf8_lossy(&output.stderr), 2000)
    ));

    assert!(
        exited.is_some_and(|status| status.success()),
        "the startup service must exit with status 0 during a hand-over, not wait to become a \
         daemon (exit {exited:?} after {took:?}); {}",
        s.env.hint()
    );
    assert!(
        took < Duration::from_secs(4),
        "the startup service must not wait on the hand-over's lock (took {took:?}); {}",
        s.env.hint()
    );
    assert!(
        said.contains("hand-over"),
        "the startup service must say that a hand-over is in progress: {said}; {}",
        s.env.hint()
    );
    assert!(
        !output.status.success(),
        "the hand-over was made to fail after commit; {}",
        s.env.hint()
    );
    assert_eq!(
        handover_phase(&s.env).as_deref(),
        Some("failed-after-commit"),
        "{}",
        s.env.hint()
    );
    let serving = read_pid_file_opt(&s.env.pid_file)?;
    assert!(
        serving.as_ref().is_none_or(|pf| pf.pid != service_pid),
        "the startup service must not have become the daemon (PID file {serving:?}); {}",
        s.env.hint()
    );
    Ok(())
}

/// The other order of the same race (seen in the NixOS VM test of the failed
/// hand-over): the switch starts the startup service a moment before its
/// activation hands the daemon over, so the service finds the serving
/// daemon's instance lock held and no hand-over record yet. It must not wait
/// on that lock: waiting, it took the lock from the predecessor draining for
/// the hand-over, ahead of the successor, and the activation failed with the
/// PID file "taken over by unexpected pid". It exits with status 0 at once
/// (`specs/Auto-Daemonization.md` § Toggling afterwards, "A hand-over in
/// progress"), and the hand-over proceeds without it.
#[cfg(not(target_os = "macos"))]
#[test]
#[serial_test::serial(daemon_hot_upgrade_handover)]
fn the_startup_service_does_not_wait_on_a_serving_daemons_lock_while_a_hand_over_begins()
-> Result<()> {
    let mut s = start_scenario(
        "the_startup_service_does_not_wait_on_a_serving_daemons_lock_while_a_hand_over_begins",
        &[],
    )?;
    let (root_np1, version_np1) = (s.root_np1.clone(), s.version_np1.clone());
    std::fs::write(
        s.env.root.join("ah-home").join("config.toml"),
        "[daemon]\nautostart = true\n",
    )?;

    // The startup service first, beside the serving daemon N.
    let started = Instant::now();
    let mut service = s.env.command();
    service
        .args(["server", "start", "--no-access-point-loop", "--at-startup"])
        .stdout(std::fs::File::create(
            s.env.root.join("startup-service.stdout.log"),
        )?)
        .stderr(std::fs::File::create(
            s.env.root.join("startup-service.stderr.log"),
        )?);
    let mut service = Daemon {
        child: service.spawn().context("spawn the startup service")?,
        label: "startup-service".to_string(),
    };
    let service_pid = service.pid();

    // The activation right behind it; its successor serves.
    let (output, _) = run_activation(&mut s.env, &root_np1, &version_np1, &[], "activation")?;
    let exited = service.wait_exit(Duration::from_secs(15));
    let took = started.elapsed();
    let said =
        std::fs::read_to_string(s.env.root.join("startup-service.stderr.log")).unwrap_or_default();
    s.env.log(format!(
        "startup service pid {service_pid}: exit {exited:?} after {took:?}; stderr: {}",
        tail(&said, 2000)
    ));

    let successor = assert_handover_succeeded(&mut s, &output)?;
    assert_ne!(
        successor.pid,
        service_pid,
        "the startup service must not become the daemon; {}",
        s.env.hint()
    );
    assert!(
        exited.is_some_and(|status| status.success()),
        "the startup service beside a serving daemon must exit with status 0 (exit {exited:?}); \
         {}",
        s.env.hint()
    );
    Ok(())
}
