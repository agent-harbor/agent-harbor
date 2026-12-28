// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live-Upgrades LU-M2: a daemon restart or a client of another build never
//! downgrades the host's current daemon, and a daemon started from inside an
//! agent session outlives that session (`specs/Live-Upgrades.md` § Daemon
//! replacement (LU-M2), § Who starts the runner, OD-6).
//!
//! Every daemon, recorder and supervisor here is the real `ah` binary; nothing
//! is mocked. The "older build" is the same binary behind a wrapper script,
//! which gives it another payload identity exactly as a Nix wrapper of
//! another store path does (`AH_BIN` names the wrapper). Each test runs in its
//! own short `/tmp` root with `HOME`, `AH_HOME` and every XDG directory
//! redirected into it, and prints that root on failure. Only processes the
//! test started, or that its own daemon PID file names, are signalled.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_activation_store::ActivationStore;
use ah_cli::daemon::{DaemonPidFile, read_pid_file_opt};
use anyhow::{Context, Result, bail};

struct Env {
    root: PathBuf,
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    activation_store: PathBuf,
    ah_bin: PathBuf,
    /// Set by [`Self::passed`]; until then the root is kept as evidence.
    passed: std::cell::Cell<bool>,
}

impl Env {
    fn new() -> Result<Self> {
        let root = PathBuf::from("/tmp").join(format!(
            "ahm2-{}-{}",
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
        Ok(Self {
            pid_file: root.join("ah-home").join("server.pid"),
            control_sock: root.join("run").join("ctl.sock"),
            task_manager_sock: root.join("run").join("tm.sock"),
            activation_store: root.join("activation-store"),
            ah_bin: assert_cmd::cargo::cargo_bin!("ah").to_path_buf(),
            passed: std::cell::Cell::new(false),
            root,
        })
    }

    /// The isolated environment, as `(key, value)` pairs, so the in-process
    /// client of [`older_client_does_not_downgrade_the_current_daemon`] can
    /// apply the same one.
    fn vars(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("HOME", self.root.join("home")),
            ("AH_HOME", self.root.join("ah-home")),
            ("XDG_STATE_HOME", self.root.join("xdg-state")),
            ("XDG_DATA_HOME", self.root.join("xdg-data")),
            ("XDG_CONFIG_HOME", self.root.join("xdg-config")),
            ("XDG_CACHE_HOME", self.root.join("xdg-cache")),
            ("XDG_RUNTIME_DIR", self.root.join("run")),
            ("AH_SOCKET_DIR", self.root.join("run")),
            ("AH_RECORDINGS_DIR", self.root.join("recordings")),
            (
                "AH_DAEMON_DB_PATH",
                self.root.join("ah-home").join("daemon.sqlite"),
            ),
            ("AH_DAEMON_PID_FILE", self.pid_file.clone()),
            ("AH_DAEMON_CONTROL_SOCK", self.control_sock.clone()),
            ("AH_TASK_MANAGER_SOCKET", self.task_manager_sock.clone()),
            ("AH_ACTIVATION_STORE", self.activation_store.clone()),
            ("AH_LOG_FILE", self.root.join("daemon.log")),
        ]
    }

    /// Variables a developer's own session or host would leak into the test:
    /// its `ah` (Home Manager's `AH_BIN`) and the runtime its package names
    /// (`AH_RUNTIME_ROOT` and what a launcher derives from it, which Home
    /// Manager also exports), and its recorder's daemon route.
    const SCRUBBED: [&'static str; 10] = [
        "AH_BIN",
        "AH_RUNTIME_ROOT",
        "AH_RUNTIME_ROOT_CHANNEL",
        "AH_LIB_DIR",
        "AH_SANDBOX_TOOLS_DIR",
        "AH_DAEMON_PAYLOAD_VERSION",
        "AH_DAEMON_SPAWN_SOCKET",
        "AH_DAEMON_SPAWN_OWNER_PID",
        "AH_DAEMON_SPAWN_PID_FILE",
        "AH_RECORDER_IPC_SOCKET",
    ];

    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        for (key, value) in self.vars() {
            cmd.env(key, value);
        }
        for key in Self::SCRUBBED {
            cmd.env_remove(key);
        }
        cmd.env("AH_FS_RECONCILE_ENABLED", "0")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("RUST_LOG", "info")
            .env_remove("TMUX")
            .stdin(Stdio::null());
        cmd
    }

    /// The test passed: its root may be removed.
    fn passed(&self) {
        self.passed.set(true);
    }

    fn hint(&self) -> String {
        format!("evidence dir: {}", self.root.display())
    }

    /// A wrapper script that runs this build under another identity, the way
    /// a Nix wrapper of an older store path does.
    fn older_build(&self) -> Result<PathBuf> {
        self.wrapper_in(&self.root.join("older"))
    }

    /// The current runtime root: `<root>/bin/ah` is a wrapper of this build,
    /// as a Nix package's `bin/ah` is.
    fn current_root(&self) -> PathBuf {
        self.root.join("current-root")
    }

    /// `<runtime_root>/bin/ah`: a wrapper that execs this build and, like the
    /// Nix wrapper, names itself in `AH_BIN` unless one is inherited.
    fn wrapper_in(&self, runtime_root: &Path) -> Result<PathBuf> {
        let dir = runtime_root.join("bin");
        std::fs::create_dir_all(&dir)?;
        let wrapper = dir.join("ah");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport AH_BIN=\"${{AH_BIN:-$0}}\"\nexport AH_RUNTIME_ROOT=\"${{AH_RUNTIME_ROOT:-{}}}\"\nexec '{}' \"$@\"\n",
                runtime_root.display(),
                self.ah_bin.display()
            ),
        )?;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))?;
        Ok(wrapper)
    }

    /// Make [`Self::current_root`] the activation store's current runtime
    /// root, for the daemon of this test's PID file. Returns its launcher.
    fn activate_current_root(&self) -> Result<PathBuf> {
        let launcher = self.wrapper_in(&self.current_root())?;
        let store = ActivationStore::open(&self.activation_store)?;
        let root = self.current_root();
        let mut metadata = BTreeMap::new();
        metadata.insert(
            ah_server::current_build::PID_FILE_METADATA_KEY.to_string(),
            self.pid_file.to_string_lossy().into_owned(),
        );
        store.activate_immutable_package_root("test", root, metadata)?;
        Ok(launcher)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // Evidence stays for a failing test; a passing one cleans up.
        if self.passed.get() {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// A process the test started, killed when it is dropped.
struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A daemon the test did not start itself but whose PID its own PID file
/// names; terminated when dropped.
struct DaemonPid(u32);

impl Drop for DaemonPid {
    fn drop(&mut self) {
        if pid_running(self.0) {
            let _ = Command::new("kill").arg(self.0.to_string()).status();
        }
    }
}

fn pid_running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn wait_for_pid_file(env: &Env, timeout: Duration) -> Result<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(Some(pid_file)) = read_pid_file_opt(&env.pid_file) {
            if pid_running(pid_file.pid) {
                return Ok(pid_file);
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "no live daemon published {} within {timeout:?}; {}",
                env.pid_file.display(),
                env.hint()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn spawn_daemon(env: &Env, program: &Path) -> Result<Owned> {
    spawn_daemon_with(env, env.command(program))
}

/// [`spawn_daemon`] from a prepared `cmd` (the program and environment), on
/// the test's own socket paths (see [`spawn_daemon_on`]).
fn spawn_daemon_with(env: &Env, cmd: Command) -> Result<Owned> {
    spawn_daemon_on(env, cmd, &Sockets::of(env))
}

/// The socket paths a daemon of the test binds, and the name its stdout and
/// stderr logs take under the test root.
struct Sockets {
    dir: PathBuf,
    control: PathBuf,
    task_manager: PathBuf,
    log_prefix: &'static str,
}

impl Sockets {
    /// The test's own paths, which every daemon but a displacing one binds.
    fn of(env: &Env) -> Self {
        Self {
            dir: env.root.join("run"),
            control: env.control_sock.clone(),
            task_manager: env.task_manager_sock.clone(),
            log_prefix: "daemon",
        }
    }

    /// Paths of its own under `run-<name>/`, for a second daemon on the
    /// test's PID file, with its logs as `<name>.stdout.log`.
    fn own(env: &Env, name: &'static str) -> Result<Self> {
        let dir = env.root.join(format!("run-{name}"));
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            control: dir.join("ctl.sock"),
            task_manager: dir.join("tm.sock"),
            dir,
            log_prefix: name,
        })
    }
}

/// [`spawn_daemon_with`] on the given `sockets`, which decide
/// `AH_SOCKET_DIR`, `XDG_RUNTIME_DIR`, `AH_DAEMON_CONTROL_SOCK` and
/// `AH_TASK_MANAGER_SOCKET` whatever `cmd` already sets them to.
fn spawn_daemon_on(env: &Env, mut cmd: Command, sockets: &Sockets) -> Result<Owned> {
    let log = |stream: &str| env.root.join(format!("{}.{stream}.log", sockets.log_prefix));
    cmd.env("AH_SOCKET_DIR", &sockets.dir)
        .env("XDG_RUNTIME_DIR", &sockets.dir)
        .env("AH_DAEMON_CONTROL_SOCK", &sockets.control)
        .env("AH_TASK_MANAGER_SOCKET", &sockets.task_manager);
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
    .arg(&sockets.control)
    .arg("--task-manager-sock")
    .arg(&sockets.task_manager)
    .arg("--recordings-dir")
    .arg(env.root.join("recordings"))
    .stdout(std::fs::File::create(log("stdout"))?)
    .stderr(std::fs::File::create(log("stderr"))?);
    Ok(Owned(cmd.spawn().context("spawning ah server start")?))
}

/// The in-process strict client of another build: the discovery an `ah
/// <agent>` launch of that build runs, with its spawn recipe and identity.
fn strict_options_of(env: &Env, executable: &Path) -> ah_server::client::EnsureDaemonOptions {
    let mut opts =
        ah_server::client::EnsureDaemonOptions::new(env.pid_file.clone(), env.control_sock.clone());
    opts.spawn_args = vec![
        executable.into(),
        "server".into(),
        "start".into(),
        "--no-access-point-loop".into(),
    ];
    opts.spawn_env = env
        .vars()
        .into_iter()
        .map(|(key, value)| (key.into(), value.into_os_string()))
        .chain([("AH_BIN".into(), executable.as_os_str().to_os_string())])
        .collect();
    opts.expected_version = Some(ah_cli::daemon::payload_version_for_executable(executable));
    opts.overall_timeout = Duration::from_secs(30);
    opts
}

/// A launch of an older build (its own payload identity, not under the
/// current runtime root) finds the current daemon running. It must use it,
/// not replace it with its own build: the downgrade observed on the fleet
/// (`issues/2026-11-02-an-agent-session-keeps-calling-the-ah-it-was-launched-with-after-the-host-upgrades.org`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(daemon_live_upgrade_m2_env)]
async fn older_client_does_not_downgrade_the_current_daemon() -> Result<()> {
    let env = Env::new()?;
    let launcher = env.activate_current_root()?;
    let _daemon = spawn_daemon(&env, &launcher)?;
    let before = wait_for_pid_file(&env, Duration::from_secs(60))?;

    // The client runs in this process: give it the test's environment.
    for (key, value) in env.vars() {
        std::env::set_var(key, value);
    }
    for key in Env::SCRUBBED {
        std::env::remove_var(key);
    }
    // An older build: this binary run directly, not the current root's.
    let opts = strict_options_of(&env, &env.ah_bin);
    assert_ne!(
        opts.expected_version.as_deref(),
        Some(before.version.as_str()),
        "the older build must have another identity for this test to mean anything"
    );
    let result = ah_server::client::ensure_daemon_running(opts).await;
    let after = read_pid_file_opt(&env.pid_file)?;
    let _cleanup = after.as_ref().filter(|pf| pf.pid != before.pid).map(|pf| DaemonPid(pf.pid));

    result.with_context(|| format!("the older client could not reach a daemon; {}", env.hint()))?;
    let after = after.context("no PID file after the older client ran")?;
    assert_eq!(
        (after.pid, after.version.as_str()),
        (before.pid, before.version.as_str()),
        "an older client replaced the current daemon; {}",
        env.hint()
    );
    assert!(
        pid_running(before.pid),
        "the current daemon is gone; {}",
        env.hint()
    );
    env.passed();
    Ok(())
}

/// The activated package only links the launcher of another one, as the fleet
/// servers' does
/// (`issues/2026-11-23-daemons-of-two-builds-keep-replacing-each-other-on-one-host.org`).
/// The hand-over's daemon runs with the activated root, which its runtime pin
/// links to; a client of another build keeps that daemon, both by the pointer
/// this build writes and by one that names the linking package (an older
/// build's activation); and activating the same package again keeps it too.
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(daemon_live_upgrade_m2_env)]
async fn the_daemon_of_a_package_that_links_its_launcher_is_kept() -> Result<()> {
    let env = Env::new()?;
    let store = env.root.canonicalize()?;
    let (package, linking) = (store.join("package-root"), store.join("linking-root"));
    let launcher = env.wrapper_in(&package)?;
    std::fs::create_dir_all(linking.join("bin"))?;
    let linked = linking.join("bin").join("ah");
    std::os::unix::fs::symlink(&launcher, &linked)?;
    let pin = env.root.join("gc-daemon");
    std::os::unix::fs::symlink(&linking, &pin)?;

    let older = env.older_build()?;
    let _older_daemon = spawn_daemon(&env, &older)?;
    let replaced = wait_for_pid_file(&env, Duration::from_secs(60))?;
    let activated = activate_pinned(&env, &linked, &linking, Some(&pin))?;
    let _cleanup = DaemonPid(activated.pid);
    assert_ne!(activated.pid, replaced.pid, "no hand-over; {}", env.hint());

    let store = ActivationStore::open(&env.activation_store)?;
    let current = store.current_runtime()?.context("no current pointer")?;
    assert_eq!(current.root, package, "{}", env.hint());

    for (key, value) in env.vars() {
        std::env::set_var(key, value);
    }
    for key in Env::SCRUBBED {
        std::env::remove_var(key);
    }
    for pointer_root in [&package, &linking] {
        store.activate_immutable_package_root("test", pointer_root, current.metadata.clone())?;
        ah_server::client::ensure_daemon_running(strict_options_of(&env, &env.ah_bin))
            .await
            .with_context(|| format!("no daemon reached; {}", env.hint()))?;
        let after = read_pid_file_opt(&env.pid_file)?.context("no PID file")?;
        let _replacement = (after.pid != activated.pid).then(|| DaemonPid(after.pid));
        assert_eq!(
            after.pid,
            activated.pid,
            "a client replaced the current daemon (pointer {}); {}",
            pointer_root.display(),
            env.hint()
        );
    }
    let again = activate_pinned(&env, &linked, &linking, Some(&pin))?;
    let _again = (again.pid != activated.pid).then(|| DaemonPid(again.pid));
    assert_eq!(again.pid, activated.pid, "{}", env.hint());
    env.passed();
    Ok(())
}

/// A daemon of an older build is still replaced, and the replacement is the
/// current build, started from its launcher with none of the spawning
/// build's runtime environment, even when the client itself is older still.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(daemon_live_upgrade_m2_env)]
async fn current_client_replaces_an_older_daemon() -> Result<()> {
    let env = Env::new()?;
    let launcher = env.activate_current_root()?;
    let older = env.older_build()?;
    let _daemon = spawn_daemon(&env, &older)?;
    let before = wait_for_pid_file(&env, Duration::from_secs(60))?;

    for (key, value) in env.vars() {
        std::env::set_var(key, value);
    }
    for key in Env::SCRUBBED {
        std::env::remove_var(key);
    }
    // A client of yet another build, with that build's runtime environment.
    let mut opts = strict_options_of(&env, &env.ah_bin);
    opts.spawn_env.extend([
        ("AH_DAEMON_PAYLOAD_VERSION".into(), "a-stale-stamp".into()),
        (
            "AH_RUNTIME_GC_ROOT".into(),
            env.root.join("gc-of-the-old-build").into_os_string(),
        ),
        (
            "AH_LIB_DIR".into(),
            env.root.join("old-ah-lib").into_os_string(),
        ),
    ]);
    let result = ah_server::client::ensure_daemon_running(opts).await;
    let after = read_pid_file_opt(&env.pid_file)?;
    let _cleanup = after.as_ref().filter(|pf| pf.pid != before.pid).map(|pf| DaemonPid(pf.pid));
    result.with_context(|| {
        format!(
            "the current client could not reach a daemon; {}",
            env.hint()
        )
    })?;
    let after = after.context("no PID file after the current client ran")?;
    assert_ne!(
        after.pid,
        before.pid,
        "the older daemon was kept; {}",
        env.hint()
    );
    assert_eq!(
        ah_server::current_build::payload_identity_executable(&after.version)
            .map(|path| path.canonicalize().unwrap_or(path)),
        Some(launcher.canonicalize()?),
        "the replacement is not the current build's launcher; {}",
        env.hint()
    );
    #[cfg(target_os = "linux")]
    {
        let environ = std::fs::read(format!("/proc/{}/environ", after.pid))?;
        let environ: Vec<String> = environ
            .split(|byte| *byte == 0)
            .map(|entry| String::from_utf8_lossy(entry).into_owned())
            .collect();
        for stale in ["AH_RUNTIME_GC_ROOT=", "AH_LIB_DIR="] {
            assert!(
                !environ.iter().any(|entry| entry.starts_with(stale) && entry.contains("old")),
                "the current build's daemon inherited {stale} of the old build: {environ:?}; {}",
                env.hint()
            );
        }
        let root = format!(
            "AH_RUNTIME_ROOT={}",
            env.current_root().canonicalize()?.display()
        );
        assert!(
            environ.contains(&root),
            "{root} missing: {environ:?}; {}",
            env.hint()
        );
    }
    env.passed();
    Ok(())
}

/// An `ah` command inside an agent's supervised command tree starts the
/// daemon (none is running). The daemon must survive the end of that tree:
/// the session's recorder, outside it, starts the daemon on the command's
/// behalf (OD-6). Before, the tree's subreaper adopted the daemon and retired
/// it with the session
/// (`issues/2026-11-03-a-daemon-auto-spawned-inside-an-agent-session-dies-when-that-session-ends.org`).
#[test]
fn daemon_spawned_in_an_agent_tree_outlives_the_session() -> Result<()> {
    let env = Env::new()?;
    let session_id = "lum2-tree";
    // The recorder must not start a daemon of its own first: only the
    // command inside the tree may, so the test exercises its spawn.
    let script = format!(
        "unset AH_DAEMON_CLIENT_NO_AUTOSPAWN; '{ah}' session list >'{out}' 2>&1; echo rc=$? >>'{out}'",
        ah = env.ah_bin.display(),
        out = env.root.join("inner.log").display()
    );
    let mut cmd = env.command(&env.ah_bin);
    cmd.env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
        .args([
            "agent",
            "record",
            "--headless",
            "--passthrough",
            "--session-id",
            session_id,
        ])
        .arg("--task-manager-socket")
        .arg(&env.task_manager_sock)
        .arg("--session-socket")
        .arg(env.root.join("run").join("session.sock"))
        .arg("--runner-manifest")
        .arg(env.root.join("runner.json"))
        .arg("--")
        .arg(&env.ah_bin)
        .args(["__ah-supervise-command-tree", "sh", "-c", &script])
        .stdout(std::fs::File::create(env.root.join("recorder.stdout.log"))?)
        .stderr(std::fs::File::create(env.root.join("recorder.stderr.log"))?);
    let mut recorder = Owned(cmd.spawn().context("spawning ah agent record")?);

    let daemon = wait_for_pid_file(&env, Duration::from_secs(90))?;
    let _cleanup = DaemonPid(daemon.pid);

    // The supervised command ends, its subreaper retires what it remembered
    // (graceful signal, then SIGKILL after
    // `ah_proc_contain::command_supervisor::GRACE`), and the recorder exits.
    let deadline = Instant::now() + Duration::from_secs(60);
    while matches!(recorder.0.try_wait(), Ok(None)) {
        if Instant::now() >= deadline {
            bail!("the recorder did not exit; {}", env.hint());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(4));
    let inner = std::fs::read_to_string(env.root.join("inner.log")).unwrap_or_default();
    assert!(
        inner.contains("rc=0"),
        "the command inside the tree did not reach a daemon: {inner:?}; {}",
        env.hint()
    );
    assert!(
        pid_running(daemon.pid),
        "the daemon started from inside the agent tree died with the session; inner: {:?}; {}",
        std::fs::read_to_string(env.root.join("inner.log")).unwrap_or_default(),
        env.hint()
    );
    env.passed();
    Ok(())
}

/// A daemon started through a wrapper (its identity names the wrapper, as the
/// activation's hand-over successor names the package's `bin/ah`) is the same
/// package as a client running the binary that wrapper execs under the same
/// runtime root (its identity names that binary, as `ah review` and every
/// client without `AH_BIN` do). The client must use the daemon. On
/// nixos-ci-bare-001 such a client replaced the hand-over successor with a
/// daemon of the very same package, ending its sessions for nothing
/// (`specs/Live-Upgrades.md` § Daemon identity).
#[cfg(target_os = "linux")]
#[test]
fn a_client_of_the_binary_a_wrapper_execs_keeps_that_wrappers_daemon() -> Result<()> {
    let env = Env::new()?;
    let outcome = strict_binary_client_against_wrapper_daemon(&env, &env.current_root())?;
    assert!(
        outcome.client_succeeded,
        "the client did not reach a daemon: {}; {}",
        outcome.client_stderr,
        env.hint()
    );
    assert_eq!(
        outcome.after,
        outcome.before,
        "a client of the wrapped binary replaced the wrapper's daemon of the same package; {}",
        env.hint()
    );
    let log = std::fs::read_to_string(env.root.join("daemon.log")).unwrap_or_default();
    assert!(
        log.contains("another launcher of this client's own package"),
        "the client kept the daemon without the same-package rule, so the test proves nothing; {}",
        env.hint()
    );
    env.passed();
    Ok(())
}

/// The same binary under another runtime root is another package (a Nix
/// package that wraps one unchanged binary with other libraries or sandbox
/// tools): its client still replaces the daemon, as the identity rule says
/// when no build is current.
#[cfg(target_os = "linux")]
#[test]
fn a_client_of_the_same_binary_from_another_package_replaces_the_daemon() -> Result<()> {
    let env = Env::new()?;
    let other_root = env.root.join("other-root");
    std::fs::create_dir_all(&other_root)?;
    let outcome = strict_binary_client_against_wrapper_daemon(&env, &other_root)?;
    assert!(
        outcome.client_succeeded,
        "the client did not reach a daemon: {}; {}",
        outcome.client_stderr,
        env.hint()
    );
    assert_ne!(
        outcome.after.0,
        outcome.before.0,
        "a client of another package of the same binary kept the daemon; {}",
        env.hint()
    );
    env.passed();
    Ok(())
}

/// What [`strict_binary_client_against_wrapper_daemon`] observed: the
/// daemon's `(pid, version)` before and after the client ran.
#[cfg(target_os = "linux")]
struct ClientOutcome {
    before: (u32, String),
    after: (u32, String),
    client_succeeded: bool,
    client_stderr: String,
}

/// Starts a daemon through a wrapper of this build under
/// [`Env::current_root`], then runs a strict client of the binary itself
/// (no `AH_BIN`, so its identity names the binary) with `AH_RUNTIME_ROOT` set
/// to `client_runtime_root`. Every daemon involved is stopped gracefully
/// before returning, so the client's sandbox job ends with it.
#[cfg(target_os = "linux")]
fn strict_binary_client_against_wrapper_daemon(
    env: &Env,
    client_runtime_root: &Path,
) -> Result<ClientOutcome> {
    let wrapper = env.wrapper_in(&env.current_root())?;
    let daemon = spawn_daemon(env, &wrapper)?;
    let before = wait_for_pid_file(env, Duration::from_secs(60))?;
    assert_ne!(
        before.version,
        ah_cli::daemon::payload_version_for_executable(&env.ah_bin),
        "the wrapper's daemon must publish another identity than the binary for this test to mean anything"
    );

    // A strict client: an observer such as `ah session list` never replaces
    // a daemon. A detached sandbox job ensures the daemon, then posts a job
    // that runs `true`; its success shows the client reached a daemon.
    let output = env
        .command(&env.ah_bin)
        .env("AH_RUNTIME_ROOT", client_runtime_root)
        .args(["sandbox", "--detach", "--ttl", "60", "--", "true"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .reliable_output()
        .context("running ah sandbox --detach")?;
    std::fs::write(env.root.join("client.stdout.log"), &output.stdout)?;
    std::fs::write(env.root.join("client.stderr.log"), &output.stderr)?;
    // Read without `?`: a replacement daemon is not this test's child, so it
    // must be stopped before any early return.
    let after = read_pid_file_opt(&env.pid_file);

    let replacement = after.as_ref().ok().and_then(Option::as_ref).map(|pf| pf.pid);
    for pid in replacement.into_iter().chain([before.pid]) {
        stop_gracefully(pid);
    }
    drop(daemon);
    let after = after?.context("no PID file after the client ran")?;
    Ok(ClientOutcome {
        before: (before.pid, before.version),
        after: (after.pid, after.version),
        client_succeeded: output.status.success() && !output.stdout.is_empty(),
        client_stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// SIGTERM `pid` (a daemon this test started or its PID file names) and wait
/// up to 30 s for it to exit, so it retires what it launched. A daemon that is
/// this test's own child stays a zombie until it is reaped, which counts as
/// exited.
#[cfg(target_os = "linux")]
fn stop_gracefully(pid: u32) {
    let alive = || {
        pid_running(pid)
            && std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
                // `pid (comm) state …`: the state follows the last `)`.
                stat.rsplit_once(')')
                    .is_none_or(|(_, rest)| !rest.trim_start().starts_with('Z'))
            })
    };
    if !alive() {
        return;
    }
    let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status();
    let deadline = Instant::now() + Duration::from_secs(30);
    while alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `home-switch` runs the activation on every switch, also when the pin did not
/// change. Activating the installed version the running daemon already runs
/// must leave that daemon alone: a hand-over there restarts the daemon for
/// nothing, on every switch.
#[test]
fn activating_the_version_the_daemon_runs_keeps_the_daemon() -> Result<()> {
    let env = Env::new()?;
    let launcher = env.wrapper_in(&env.current_root())?;
    let _daemon = spawn_daemon(&env, &launcher)?;
    let before = wait_for_pid_file(&env, Duration::from_secs(60))?;

    let output = env
        .command(&launcher)
        .args([
            "server",
            "activate-installed-version",
            "--storage-mode",
            "external-immutable",
        ])
        .arg("--installed-version-dir")
        .arg(env.current_root())
        .args(["--runtime-channel", "test", "--activation-store"])
        .arg(&env.activation_store)
        .arg("--pid-file")
        .arg(&env.pid_file)
        .reliable_output()
        .context("running activate-installed-version")?;
    std::fs::write(env.root.join("activation.stderr.log"), &output.stderr)?;
    assert!(
        output.status.success(),
        "activation failed: {}; {}",
        String::from_utf8_lossy(&output.stderr),
        env.hint()
    );
    let after = read_pid_file_opt(&env.pid_file)?.context("no PID file after the activation")?;
    let _cleanup = (after.pid != before.pid).then(|| DaemonPid(after.pid));
    assert_eq!(
        after.pid,
        before.pid,
        "activating the version the daemon already runs replaced the daemon; {}",
        env.hint()
    );
    assert!(
        pid_running(before.pid),
        "the daemon is gone; {}",
        env.hint()
    );
    let current = ah_server::current_build::CurrentBuild::read_store(&env.activation_store)
        .map_err(anyhow::Error::msg)?
        .context("the activation published no current pointer")?;
    assert_eq!(
        current.root(),
        env.current_root().canonicalize()?,
        "{}",
        env.hint()
    );
    env.passed();
    Ok(())
}

/// The activation of another installed version under the same running daemon
/// still hands over: the check keeps only a daemon that already runs what the
/// activation would start.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[test]
fn activating_another_version_still_hands_over() -> Result<()> {
    let env = Env::new()?;
    let running = env.wrapper_in(&env.current_root())?;
    let _daemon = spawn_daemon(&env, &running)?;
    let before = wait_for_pid_file(&env, Duration::from_secs(60))?;
    let other_root = env.root.join("other-root");
    let other = env.wrapper_in(&other_root)?;
    let after = activate(&env, &other, &other_root)?;
    let _cleanup = (after.pid != before.pid).then(|| DaemonPid(after.pid));
    assert_ne!(
        after.pid,
        before.pid,
        "the activation of another version kept the daemon; {}",
        env.hint()
    );
    env.passed();
    Ok(())
}

/// A daemon of the installed version that runs without the activation's
/// environment (no `AH_ACTIVATION_STORE`: started before the Home Manager
/// module was enabled) records no live reference and no GC root. The
/// activation hands it over, which repairs that, rather than keeping it.
#[cfg(target_os = "linux")]
#[test]
fn a_daemon_without_the_activation_environment_is_handed_over() -> Result<()> {
    let env = Env::new()?;
    let launcher = env.wrapper_in(&env.current_root())?;
    let mut cmd = env.command(&launcher);
    cmd.env_remove("AH_ACTIVATION_STORE");
    let _daemon = spawn_daemon_with(&env, cmd)?;
    let before = wait_for_pid_file(&env, Duration::from_secs(60))?;
    let after = activate(&env, &launcher, &env.current_root())?;
    let _cleanup = (after.pid != before.pid).then(|| DaemonPid(after.pid));
    assert_ne!(
        after.pid,
        before.pid,
        "a daemon without the activation environment was kept; {}",
        env.hint()
    );
    env.passed();
    Ok(())
}

#[cfg(not(target_os = "macos"))]
/// Run `ah server activate-installed-version` of `root` with `launcher`, and
/// return the PID file after it.
fn activate(env: &Env, launcher: &Path, root: &Path) -> Result<DaemonPidFile> {
    activate_pinned(env, launcher, root, None)
}

/// [`activate`] with a `--runtime-pin`.
#[cfg(not(target_os = "macos"))]
fn activate_pinned(
    env: &Env,
    launcher: &Path,
    root: &Path,
    pin: Option<&Path>,
) -> Result<DaemonPidFile> {
    let mut command = env.command(launcher);
    if let Some(pin) = pin {
        command.env("AH_RUNTIME_GC_ROOT", pin);
    }
    let output = command
        .args([
            "server",
            "activate-installed-version",
            "--storage-mode",
            "external-immutable",
        ])
        .arg("--installed-version-dir")
        .arg(root)
        .args(["--runtime-channel", "test", "--activation-store"])
        .arg(&env.activation_store)
        .arg("--pid-file")
        .arg(&env.pid_file)
        .reliable_output()
        .context("running activate-installed-version")?;
    std::fs::write(env.root.join("activation.stderr.log"), &output.stderr)?;
    if !output.status.success() {
        bail!(
            "activation failed: {}; {}",
            String::from_utf8_lossy(&output.stderr),
            env.hint()
        );
    }
    read_pid_file_opt(&env.pid_file)?.context("no PID file after the activation")
}

/// A daemon asked to stop exits even when one of its exit handlers never
/// returns. The shutdown watchdog fires at its deadline, and it must end the
/// process without running exit handlers again: a second `exit` blocks on the
/// lock the wedged one holds, and the daemon would live on with its PID file
/// and instance lock released.
#[test]
fn a_daemon_whose_exit_handler_hangs_still_exits() -> Result<()> {
    let env = Env::new()?;
    let mut cmd = env.command(&env.ah_bin);
    cmd.env("AH_DAEMON_TEST_HANG_IN_EXIT_HANDLER", "1")
        .env("AH_DAEMON_SHUTDOWN_DEADLINE_SECS", "3");
    let mut daemon = spawn_daemon_with(&env, cmd)?;
    let pid_file = wait_for_pid_file(&env, Duration::from_secs(60))?;
    let pid = daemon.0.id();
    assert_eq!(pid_file.pid, pid, "{}", env.hint());
    Command::new("kill").args(["-TERM", &pid.to_string()]).status()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut exited = None;
    while Instant::now() < deadline {
        if let Some(status) = daemon.0.try_wait()? {
            exited = Some(status);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        exited.is_some(),
        "the daemon did not exit within 30 s of SIGTERM with a hanging exit handler \
         (watchdog deadline 3 s); {}",
        env.hint()
    );
    // The watchdog ended it (not a crash), with the status of a shutdown the
    // daemon was asked for, and the hook really was armed.
    assert_eq!(
        exited.and_then(|status| status.code()),
        Some(0),
        "{}",
        env.hint()
    );
    let stderr = std::fs::read_to_string(env.root.join("daemon.stderr.log")).unwrap_or_default();
    assert!(
        stderr.contains("exceeded its drain deadline"),
        "the watchdog did not fire; {}",
        env.hint()
    );
    let log = std::fs::read_to_string(env.root.join("daemon.log")).unwrap_or_default();
    assert!(
        log.contains("registering an exit handler that never returns"),
        "the test hook was not armed, so the test proves nothing; {}",
        env.hint()
    );
    env.passed();
    Ok(())
}

/// Daemon A runs; its PID file and instance-lock file are removed and daemon
/// B starts on the same PID file, taking a lock of its own on the new lock
/// file. That is how primaries ended up running for hours beside their
/// successor on nixos-ci-bare-001
/// (issue `2026-11-04-replaced-primary-daemons-keep-running-for-hours`).
///
/// B binds sockets of its own. Those primaries also shared their socket
/// paths, but they were the user's own daemons, which still reclaim their
/// default paths; a daemon with a state root of its own, as every daemon of
/// this test is, refuses to take over a socket another process serves
/// (Auto-Daemonization.md § Sockets and ports; issue
/// `2026-11-18-the-displaced-daemon-tests-fail-because-the-second-daemon-now-refuses-to-take-over-a-served-socket`).
/// A notices the displacement by its PID file and lock alone
/// (Live-Upgrades.md § Daemon replacement, "A displaced daemon leaves").
/// Returns A, B's PID-file record, B, and B's sockets.
fn displace_a_daemon(
    env: &Env,
    a_env: &[(&str, &str)],
) -> Result<(Owned, DaemonPidFile, Owned, Sockets)> {
    // Longer than B's start, so B has taken the PID file over before A first
    // looks: A's exit must then leave it alone.
    let mut cmd = env.command(&env.ah_bin);
    cmd.env("AH_DAEMON_DISPLACEMENT_CHECK_SECS", "8");
    for (key, value) in a_env {
        cmd.env(key, value);
    }
    let a = spawn_daemon_with(env, cmd)?;
    let a_record = wait_for_pid_file(env, Duration::from_secs(60))?;
    std::fs::remove_file(ah_server::pidfile::instance_lock_path(&env.pid_file))?;
    std::fs::remove_file(&env.pid_file)?;
    let b_sockets = Sockets::own(env, "successor")?;
    let b = spawn_daemon_on(env, env.command(&env.ah_bin), &b_sockets)?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let b_record = loop {
        if let Ok(Some(record)) = read_pid_file_opt(&env.pid_file) {
            if record.pid != a_record.pid && pid_running(record.pid) {
                break record;
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "the second daemon did not publish the PID file; {}",
                env.hint()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    Ok((a, b_record, b, b_sockets))
}

/// Waits up to `timeout` for the test's own child `daemon` to exit.
fn exited_within(daemon: &mut Owned, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if matches!(daemon.0.try_wait(), Ok(Some(_))) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// A displaced daemon with no children leaves within seconds, and leaves its
/// successor's PID file alone, and a socket file at one of its own paths that
/// is no longer the inode it bound (Live-Upgrades.md § Daemon replacement, "A
/// displaced daemon leaves": its shutdown releases "the socket files only
/// while they are the inodes it bound").
#[test]
fn a_displaced_daemon_without_children_exits() -> Result<()> {
    let env = Env::new()?;
    let (mut a, b_record, _b, b_sockets) = displace_a_daemon(&env, &[])?;
    // Rebind A's control-socket path before A first looks (8 s), as a
    // successor that took the path over would.
    std::fs::remove_file(&env.control_sock)?;
    let rebound = std::os::unix::net::UnixListener::bind(&env.control_sock)?;
    assert!(
        exited_within(&mut a, Duration::from_secs(30)),
        "the displaced daemon is still running; {}",
        env.hint()
    );
    let after = read_pid_file_opt(&env.pid_file)?.context("the successor's PID file is gone")?;
    assert_eq!(
        after.pid,
        b_record.pid,
        "the PID file no longer names the successor; {}",
        env.hint()
    );
    assert!(
        pid_running(b_record.pid),
        "the successor died; {}",
        env.hint()
    );
    assert!(
        std::os::unix::net::UnixStream::connect(&b_sockets.control).is_ok(),
        "the successor's control socket is gone; {}",
        env.hint()
    );
    assert!(
        std::os::unix::net::UnixStream::connect(&env.control_sock).is_ok(),
        "the displaced daemon unlinked a socket file it no longer owned; {}",
        env.hint()
    );
    drop(rebound);
    env.passed();
    Ok(())
}

/// A displaced daemon that still has a child keeps running while the child
/// lives (a session it serves is not cut off), then leaves.
#[cfg(target_os = "linux")]
#[test]
fn a_displaced_daemon_waits_for_its_children() -> Result<()> {
    let env = Env::new()?;
    let (mut a, b_record, _b, _) = displace_a_daemon(&env, &[("AH_DAEMON_TEST_CHILD_SECS", "40")])?;
    assert!(
        !exited_within(&mut a, Duration::from_secs(4)),
        "the displaced daemon left while its child was still running; {}",
        env.hint()
    );
    assert!(
        exited_within(&mut a, Duration::from_secs(75)),
        "the displaced daemon did not leave after its child ended; {}",
        env.hint()
    );
    assert!(
        pid_running(b_record.pid),
        "the successor died; {}",
        env.hint()
    );
    env.passed();
    Ok(())
}

/// A daemon whose instance-lock file is only removed, with no daemon taking
/// its place, was not displaced: it stays, and takes the lock again.
#[test]
fn a_daemon_whose_lock_file_is_only_removed_stays() -> Result<()> {
    let env = Env::new()?;
    let mut cmd = env.command(&env.ah_bin);
    cmd.env("AH_DAEMON_DISPLACEMENT_CHECK_SECS", "1");
    let mut daemon = spawn_daemon_with(&env, cmd)?;
    let record = wait_for_pid_file(&env, Duration::from_secs(60))?;
    std::fs::remove_file(ah_server::pidfile::instance_lock_path(&env.pid_file))?;
    assert!(
        !exited_within(&mut daemon, Duration::from_secs(6)),
        "the only daemon left because its lock file was removed; {}",
        env.hint()
    );
    assert!(
        ah_server::pidfile::daemon_instance_running(&env.pid_file),
        "the daemon did not take its instance lock again; {}",
        env.hint()
    );
    assert_eq!(
        read_pid_file_opt(&env.pid_file)?.map(|pf| pf.pid),
        Some(record.pid)
    );
    env.passed();
    Ok(())
}

/// A daemon whose PID file another writer points at a different live process
/// (a build that takes no instance lock) leaves.
#[test]
fn a_daemon_whose_pid_file_names_another_live_process_leaves() -> Result<()> {
    let env = Env::new()?;
    let mut cmd = env.command(&env.ah_bin);
    cmd.env("AH_DAEMON_DISPLACEMENT_CHECK_SECS", "1");
    let mut daemon = spawn_daemon_with(&env, cmd)?;
    let record = wait_for_pid_file(&env, Duration::from_secs(60))?;
    let other = Owned(Command::new("sleep").arg("120").spawn()?);
    let mut rewritten = serde_json::to_value(&record)?;
    rewritten["pid"] = other.0.id().into();
    std::fs::write(&env.pid_file, serde_json::to_vec(&rewritten)?)?;
    assert!(
        exited_within(&mut daemon, Duration::from_secs(30)),
        "the daemon kept running while its PID file named another process; {}",
        env.hint()
    );
    assert_eq!(
        read_pid_file_opt(&env.pid_file)?.map(|pf| pf.pid),
        Some(other.0.id()),
        "the leaving daemon removed a PID file it no longer owned; {}",
        env.hint()
    );
    env.passed();
    Ok(())
}

/// Whether a daemon accepts connections on the task-manager socket at `path`
/// now (`ah_core::task_manager_wire::task_manager_socket_answers`).
#[cfg(not(target_os = "macos"))]
fn task_manager_socket_answers(path: &Path) -> bool {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(ah_core::task_manager_wire::task_manager_socket_answers(
            path,
            Duration::from_secs(10),
        ))
}

/// `specs/Auto-Daemonization.md` AD-AREQ10 on the Linux overlapping hand-over:
/// the successor is handed the predecessor's `task_manager_sock`, which for a
/// daemon that predates `$AH_HOME/run/` is `$AH_HOME/task-manager.sock`. A
/// successor that knows `run/` serves that path (older recorders compute it
/// and live sessions' recorders reconnect to it) and binds `run/` too, names
/// both in its PID file, and both answer.
///
/// The predecessor stands for a daemon that predates `run/`: started with
/// `AH_SOCKET_DIR` (which keeps a daemon to the one path it is given) and
/// `--task-manager-sock $AH_HOME/task-manager.sock`, it serves that path
/// alone and names it in `task_manager_sock`, as such a build does. The
/// activation, whose coordinator spawns the successor, runs without
/// `AH_SOCKET_DIR`, as an `AH_HOME` install does.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_successor_handed_the_transition_path_serves_it_and_binds_run() -> Result<()> {
    let env = Env::new()?;
    let ah_home = env.root.join("ah-home");
    let legacy = ah_home.join("task-manager.sock");
    let run = ah_home.join("run").join("task-manager").join("task-manager.sock");
    let running = env.wrapper_in(&env.current_root())?;
    let _daemon = spawn_daemon_on(
        &env,
        env.command(&running),
        &Sockets {
            dir: env.root.join("run"),
            control: env.control_sock.clone(),
            task_manager: legacy.clone(),
            log_prefix: "daemon",
        },
    )?;
    let before = wait_for_pid_file(&env, Duration::from_secs(60))?;
    assert_eq!(
        (
            before.task_manager_sock.as_deref(),
            before.task_manager_run_sock.as_deref()
        ),
        (Some(legacy.as_path()), None),
        "precondition: the predecessor serves the transition path alone; {}",
        env.hint()
    );
    assert!(
        !run.exists(),
        "precondition: no run/ socket; {}",
        env.hint()
    );

    let other_root = env.root.join("other-root");
    let other = env.wrapper_in(&other_root)?;
    let mut activation = env.command(&other);
    activation
        .env_remove("AH_SOCKET_DIR")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .args([
            "server",
            "activate-installed-version",
            "--storage-mode",
            "external-immutable",
        ])
        .arg("--installed-version-dir")
        .arg(&other_root)
        .args(["--runtime-channel", "test", "--activation-store"])
        .arg(&env.activation_store)
        .arg("--pid-file")
        .arg(&env.pid_file);
    let output = activation.reliable_output().context("running activate-installed-version")?;
    std::fs::write(env.root.join("activation.stderr.log"), &output.stderr)?;
    let after = read_pid_file_opt(&env.pid_file)?.context("no PID file after the activation")?;
    let _cleanup = (after.pid != before.pid).then(|| DaemonPid(after.pid));
    assert!(
        output.status.success(),
        "activation failed: {}; {}",
        String::from_utf8_lossy(&output.stderr),
        env.hint()
    );
    assert_ne!(after.pid, before.pid, "handed over; {}", env.hint());
    assert_eq!(
        after.task_manager_sock.as_deref(),
        Some(legacy.as_path()),
        "the transition path stays in task_manager_sock; {}",
        env.hint()
    );
    assert_eq!(
        after.task_manager_run_sock.as_deref(),
        Some(run.as_path()),
        "and run/ is added; {}",
        env.hint()
    );
    assert_eq!(
        (
            task_manager_socket_answers(&legacy),
            task_manager_socket_answers(&run)
        ),
        (true, true),
        "the successor answers on both; {}",
        env.hint()
    );
    {
        // The predecessor never created the leaf: the successor did, owner-only.
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(run.parent().expect("leaf"))?.permissions().mode();
        assert_eq!(
            mode & 0o7777,
            0o700,
            "the successor created the leaf 0700; {}",
            env.hint()
        );
    }
    env.passed();
    Ok(())
}

/// Activate another installed version for the daemon of `env`, with the
/// activation's environment as an `AH_HOME` install has it (no
/// `AH_SOCKET_DIR`, no `AH_TASK_MANAGER_SOCKET`), and return the PID file
/// after it.
#[cfg(not(target_os = "macos"))]
fn activate_as_ah_home_install(env: &Env, launcher: &Path, root: &Path) -> Result<DaemonPidFile> {
    let mut activation = env.command(launcher);
    activation
        .env_remove("AH_SOCKET_DIR")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .args([
            "server",
            "activate-installed-version",
            "--storage-mode",
            "external-immutable",
        ])
        .arg("--installed-version-dir")
        .arg(root)
        .args(["--runtime-channel", "test", "--activation-store"])
        .arg(&env.activation_store)
        .arg("--pid-file")
        .arg(&env.pid_file);
    let output = activation.reliable_output().context("running activate-installed-version")?;
    std::fs::write(env.root.join("activation.stderr.log"), &output.stderr)?;
    if !output.status.success() {
        bail!(
            "activation failed: {}; {}",
            String::from_utf8_lossy(&output.stderr),
            env.hint()
        );
    }
    read_pid_file_opt(&env.pid_file)?.context("no PID file after the activation")
}

/// AD-AREQ10 and `specs/Daemon-Hot-Upgrades.md` Phase 6: a leaving daemon
/// removes only its own socket inode, never `$AH_HOME/run/task-manager/`.
/// An `AH_HOME` daemon that serves both task-manager sockets is handed over
/// (Linux overlapping hand-over): the leaf survives the predecessor's exit,
/// still owner-only, and holds the successor's socket, a new inode that
/// answers. When the successor then stops, the leaf still survives and only
/// its socket is gone.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_leaving_daemon_removes_its_socket_but_never_the_run_directory() -> Result<()> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let env = Env::new()?;
    let ah_home = env.root.join("ah-home");
    let leaf = ah_home.join("run").join("task-manager");
    let run = leaf.join("task-manager.sock");
    let running = env.wrapper_in(&env.current_root())?;
    let log = |stream: &str| env.root.join(format!("daemon.{stream}.log"));
    let mut cmd = env.command(&running);
    cmd.env_remove("AH_SOCKET_DIR")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .args([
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
        .arg("--recordings-dir")
        .arg(env.root.join("recordings"))
        .stdout(std::fs::File::create(log("stdout"))?)
        .stderr(std::fs::File::create(log("stderr"))?);
    let mut daemon = Owned(cmd.spawn().context("spawning ah server start")?);
    let before = wait_for_pid_file(&env, Duration::from_secs(60))?;
    assert_eq!(
        before.task_manager_run_sock.as_deref(),
        Some(run.as_path()),
        "precondition: the predecessor serves run/task-manager/; {}",
        env.hint()
    );
    let before_inode = std::fs::metadata(&run)?.ino();

    let other_root = env.root.join("other-root");
    let other = env.wrapper_in(&other_root)?;
    let after = activate_as_ah_home_install(&env, &other, &other_root)?;
    let successor = DaemonPid(after.pid);
    assert_ne!(after.pid, before.pid, "handed over; {}", env.hint());
    // The predecessor is this test's child: it has left once it can be
    // reaped (until then `kill -0` still finds its zombie).
    let deadline = Instant::now() + Duration::from_secs(30);
    let exited = loop {
        match daemon.0.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => break false,
        }
    };
    assert!(exited, "the predecessor has left; {}", env.hint());
    let mode = std::fs::metadata(&leaf)?.permissions().mode() & 0o7777;
    let after_inode = std::fs::metadata(&run)?.ino();
    assert_eq!(
        mode,
        0o700,
        "the leaf survives the predecessor, owner-only; {}",
        env.hint()
    );
    assert_ne!(
        after_inode,
        before_inode,
        "the successor's own socket; {}",
        env.hint()
    );
    assert!(
        task_manager_socket_answers(&run),
        "and it answers; {}",
        env.hint()
    );

    stop_gracefully(successor.0);
    assert!(
        !pid_running(successor.0),
        "the successor stopped; {}",
        env.hint()
    );
    assert!(
        leaf.is_dir(),
        "the leaf survives the successor's exit too; {}",
        env.hint()
    );
    assert!(!run.exists(), "only its socket is gone; {}", env.hint());
    drop(successor);
    env.passed();
    Ok(())
}

/// AD-AREQ10, AQ7 (b) and the manager's ruling of 2026-11-25, in an
/// overlapping hand-over: a successor handed the transition path by a
/// predecessor that predates `run/`, which finds `run/task-manager/` left
/// `0755`, binds nothing there and does not tighten it, but still takes
/// over: it serves the transition path alone, publishes no
/// `task_manager_run_sock`, and names the directory and why in the PID
/// file's `task_manager_run_sock_problem`.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_successor_that_finds_a_loose_run_directory_serves_the_transition_path_and_reports()
-> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let env = Env::new()?;
    let ah_home = env.root.join("ah-home");
    let legacy = ah_home.join("task-manager.sock");
    let leaf = ah_home.join("run").join("task-manager");
    let running = env.wrapper_in(&env.current_root())?;
    let _daemon = spawn_daemon_on(
        &env,
        env.command(&running),
        &Sockets {
            dir: env.root.join("run"),
            control: env.control_sock.clone(),
            task_manager: legacy.clone(),
            log_prefix: "daemon",
        },
    )?;
    let before = wait_for_pid_file(&env, Duration::from_secs(60))?;
    std::fs::create_dir_all(&leaf)?;
    std::fs::set_permissions(&leaf, std::fs::Permissions::from_mode(0o755))?;

    let other_root = env.root.join("other-root");
    let other = env.wrapper_in(&other_root)?;
    let after = activate_as_ah_home_install(&env, &other, &other_root)?;
    let _cleanup = (after.pid != before.pid).then(|| DaemonPid(after.pid));
    assert_ne!(
        after.pid,
        before.pid,
        "the refusal does not fail the hand-over; {}",
        env.hint()
    );
    assert_eq!(
        after.task_manager_sock.as_deref(),
        Some(legacy.as_path()),
        "{}",
        env.hint()
    );
    assert_eq!(
        after.task_manager_run_sock,
        None,
        "no run/ socket; {}",
        env.hint()
    );
    let problem = after.task_manager_run_sock_problem.clone().unwrap_or_default();
    assert!(
        problem.contains(&leaf.display().to_string()) && problem.contains("755"),
        "the PID file names the directory and why: {problem:?}; {}",
        env.hint()
    );
    assert!(
        task_manager_socket_answers(&legacy),
        "the transition path answers; {}",
        env.hint()
    );
    assert_eq!(
        std::fs::metadata(&leaf)?.permissions().mode() & 0o7777,
        0o755,
        "refused, not tightened; {}",
        env.hint()
    );
    env.passed();
    Ok(())
}
