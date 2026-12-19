// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hot upgrade under the default (`auto`) daemon placement hands over: the
//! successor runs in a transient user unit of its own, so it outlives its
//! predecessor's unit (`specs/Process-Memory-Bounds.md` § Placement, "The
//! successor"; issue
//! `2026-12-19-a-hot-upgrade-successor-started-inside-the-predecessors-own-unit-is-killed-when-the-predecessor-exits`).
//!
//! On nixos-ci-bare-001 (2026-12-19 06:38Z) the predecessor ran as the main
//! process of its own `ah-daemon-*.service` unit, and the successor ran inside
//! that unit's cgroup. When the predecessor exited after draining, the user
//! manager stopped the unit, and with it everything in its cgroup
//! (`KillMode=control-group`): the successor, which had already applied its
//! migrations, died about 100 ms before the unit deactivated, and no daemon
//! was left.
//!
//! The successor starts in the cgroup of the process that spawns it, the
//! activation coordinator (`ah server activate-installed-version`). The tests
//! record the cgroups of the coordinator and of the successor:
//!
//! - one runs the coordinator inside the predecessor's unit (in a child cgroup
//!   of it, as a process the daemon's delegated subtree holds would be), the
//!   field case. It fails while the successor is a plain child of the
//!   coordinator;
//! - the other runs the coordinator outside it, in this test's own cgroup.
//!   It shows whether the successor reaches the predecessor's unit by any
//!   route other than inheriting the coordinator's cgroup.
//!
//! # Mocks
//!
//! None. The daemons and the coordinator are this build's real `ah`, the units
//! are started by the real `systemd-run --user` and stopped by the real user
//! manager, and the cgroups are read from `/proc/<pid>/cgroup`. A host without
//! a user manager cannot run these tests: they fail rather than pass without
//! having checked anything, unless `AH_TEST_ALLOW_NO_USER_MANAGER` is set.

#![cfg(target_os = "linux")]

use ah_activation_store::{ActivationStore, VersionId};
use ah_cli::daemon::{DaemonPidFile, read_pid_file_opt};
use ah_process_output::ReliableOutput as _;
use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// How long a daemon start or a hand-over may take on a loaded host. Only a
/// bound: every wait ends as soon as what it waits for holds.
const BOUND: Duration = Duration::from_secs(180);

fn user_manager_answers() -> bool {
    Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The program `name` on `PATH`.
fn on_path(name: &str) -> PathBuf {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("no {name} on PATH"))
}

/// The cgroup `pid` is in, as `/proc/<pid>/cgroup` names it (cgroup v2:
/// `0::<path>`); empty once the process is gone.
fn cgroup_of(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .unwrap_or_default()
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .unwrap_or_default()
        .to_string()
}

/// The unit a cgroup path is in: its last `*.service` component.
fn unit_of(cgroup: &str) -> Option<String> {
    cgroup
        .split('/')
        .rev()
        .find(|part| part.ends_with(".service"))
        .map(|unit| unit.trim_end_matches(".service").to_string())
}

fn unit_property(unit: &str, property: &str) -> String {
    let output = Command::new("systemctl")
        .args(["--user", "show", "--value"])
        .arg(format!("--property={property}"))
        .arg(format!("{unit}.service"))
        .stdin(Stdio::null())
        .reliable_output()
        .expect("systemctl --user show");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Whether the user manager still runs `unit` (it is collected once it ends:
/// `--collect`).
fn unit_active(unit: &str) -> bool {
    matches!(
        unit_property(unit, "ActiveState").as_str(),
        "active" | "activating" | "deactivating" | "reloading"
    )
}

fn pid_running(pid: u32) -> bool {
    ah_server::pidfile::is_pid_alive(pid) && !ah_server::pidfile::is_zombie(pid)
}

/// The units this test started, or that the hand-over started, stopped when
/// the test ends whatever its outcome: a unit is outside the test run's
/// cgroup, so nothing else ends it.
#[derive(Default)]
struct Units(Vec<String>);

impl Units {
    fn add(&mut self, unit: String) {
        if !self.0.contains(&unit) {
            self.0.push(unit);
        }
    }
}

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

/// A test's isolated environment and log, in its own short `/tmp` root (Unix
/// socket paths must stay under `SUN_LEN`).
struct Env {
    root: PathBuf,
    pid_file: PathBuf,
    control_sock: PathBuf,
    activation_store: PathBuf,
    ah_bin: PathBuf,
    daemon_log: PathBuf,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Env {
    fn new(test_name: &str) -> Result<Self> {
        let root = PathBuf::from("/tmp").join(format!(
            "ahup-{}-{}",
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
        // `systemd-run --user` and `systemctl --user` reach the user manager
        // through `$XDG_RUNTIME_DIR/systemd/private` and `$XDG_RUNTIME_DIR/bus`,
        // whatever `DBUS_SESSION_BUS_ADDRESS` says. The test's own runtime
        // directory links to the real ones, so the daemons' runtime state
        // stays in it while their spawns still reach the manager (without
        // them `auto` falls back to a detached child).
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
        for name in ["bus", "systemd"] {
            std::os::unix::fs::symlink(runtime.join(name), root.join("run").join(name))?;
        }
        let log_path = root.join(format!("{test_name}.log"));
        Ok(Self {
            pid_file: root.join("ah-home").join("server.pid"),
            control_sock: root.join("run").join("ctl.sock"),
            activation_store: root.join("activation-store"),
            ah_bin: assert_cmd::cargo::cargo_bin!("ah").to_path_buf(),
            daemon_log: root.join("daemon.log"),
            log: std::fs::File::create(&log_path)?,
            log_path,
            root,
        })
    }

    /// The environment every `ah` process of the test runs with: its own
    /// home, state and sockets, its own daemon log (`AH_LOG_FILE`, which the
    /// test-suite wrapper otherwise sets run-wide), and the user manager's
    /// bus, through the runtime directory's links to it ([`Env::new`]).
    fn vars(&self) -> Vec<(OsString, OsString)> {
        let mut bus = OsString::from("unix:path=");
        bus.push(self.root.join("run/bus"));
        let r = |dir: &str| self.root.join(dir).into_os_string();
        [
            ("HOME", r("home")),
            ("AH_HOME", r("ah-home")),
            ("XDG_STATE_HOME", r("xdg-state")),
            ("XDG_DATA_HOME", r("xdg-data")),
            ("XDG_CONFIG_HOME", r("xdg-config")),
            ("XDG_CACHE_HOME", r("xdg-cache")),
            ("XDG_RUNTIME_DIR", r("run")),
            ("AH_SOCKET_DIR", r("run")),
            ("AH_RECORDINGS_DIR", r("recordings")),
            (
                "AH_DAEMON_DB_PATH",
                self.root.join("ah-home/daemon.sqlite").into_os_string(),
            ),
            ("AH_DAEMON_PID_FILE", self.pid_file.clone().into_os_string()),
            (
                "AH_DAEMON_CONTROL_SOCK",
                self.control_sock.clone().into_os_string(),
            ),
            (
                "AH_ACTIVATION_STORE",
                self.activation_store.clone().into_os_string(),
            ),
            ("AH_LOG_FILE", self.daemon_log.clone().into_os_string()),
            ("AH_FS_RECONCILE_ENABLED", "0".into()),
            ("AH_LEAK_GC_ENABLED", "0".into()),
            ("RUST_LOG", "info".into()),
            ("DBUS_SESSION_BUS_ADDRESS", bus),
            (
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            ),
        ]
        .into_iter()
        .map(|(key, value)| (OsString::from(key), value))
        .collect()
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

fn wait_for_pid_file(env: &Env, accept: impl Fn(&DaemonPidFile) -> bool) -> Result<DaemonPidFile> {
    let deadline = Instant::now() + BOUND;
    loop {
        if let Ok(Some(pid)) = read_pid_file_opt(&env.pid_file) {
            if accept(&pid) {
                return Ok(pid);
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out after {BOUND:?} waiting for {}; {}",
                env.pid_file.display(),
                env.hint()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Start the predecessor daemon `N` as the main process of a transient user
/// unit, `unit`, as an auto-placed daemon runs: a service whose cgroup is its
/// own and is delegated to it, stopped by the manager with everything in it
/// once its main process exits.
fn start_predecessor_unit(env: &Env, unit: &str) -> Result<()> {
    let mut args: Vec<OsString> = ["--user", "--quiet", "--collect"].map(OsString::from).into();
    args.push(format!("--unit={unit}").into());
    for property in [
        "Type=exec".to_string(),
        "Delegate=yes".to_string(),
        format!(
            "StandardOutput=append:{}",
            env.root.join("daemon-N.out.log").display()
        ),
        format!(
            "StandardError=append:{}",
            env.root.join("daemon-N.out.log").display()
        ),
    ] {
        args.push(format!("--property={property}").into());
    }
    for (key, value) in env.vars() {
        let mut setenv = OsString::from("--setenv=");
        setenv.push(key);
        setenv.push("=");
        setenv.push(value);
        args.push(setenv);
    }
    args.push("--setenv=AH_DAEMON_PAYLOAD_VERSION=N".into());
    args.push("--".into());
    // The manager's own environment may carry an `AH_BIN` naming the
    // installed `ah` (the Home Manager module exports one), which the daemon
    // would publish as its identity.
    args.push(on_path("env").into_os_string());
    args.push("-u".into());
    args.push("AH_BIN".into());
    args.push(env.ah_bin.clone().into_os_string());
    for arg in [
        "server",
        "start",
        "--no-access-point-loop",
        "--daemon-child",
        "--idle-timeout",
        "600",
        "--rest-port",
        "0",
        "--no-acp",
        "--no-recording",
    ] {
        args.push(arg.into());
    }
    args.push("--pid-file".into());
    args.push(env.pid_file.clone().into_os_string());
    args.push("--control-sock".into());
    args.push(env.control_sock.clone().into_os_string());
    let output = Command::new("systemd-run")
        .args(&args)
        .stdin(Stdio::null())
        .reliable_output()
        .context("running systemd-run")?;
    if !output.status.success() {
        bail!(
            "systemd-run could not start {unit}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

/// Run the activation coordinator. With `in_cgroup`, it first moves itself
/// into that cgroup (a directory under `/sys/fs/cgroup`), then runs `ah`.
/// Either way it records the cgroup `ah` runs in to `<root>/coordinator.cgroup`.
fn run_activation(
    env: &mut Env,
    root_np1: &Path,
    version: &VersionId,
    in_cgroup: Option<&Path>,
) -> Result<Output> {
    let join = match in_cgroup {
        Some(cgroup) => format!("echo $$ > '{}/cgroup.procs' && ", cgroup.display()),
        None => String::new(),
    };
    let script = format!(
        "{join}grep '^0::' /proc/self/cgroup > '{}' && exec \"$@\"",
        env.root.join("coordinator.cgroup").display()
    );
    let mut cmd = Command::new(on_path("sh"));
    cmd.arg("-c").arg(script).arg("sh").arg(&env.ah_bin);
    cmd.args([
        "server",
        "activate-installed-version",
        "--storage-mode",
        "managed",
        "--version-id",
        version.as_str(),
        "--runtime-channel",
        "test",
    ]);
    for (flag, value) in [
        ("--installed-version-dir", root_np1),
        ("--activation-store", env.activation_store.as_path()),
        ("--pid-file", env.pid_file.as_path()),
        ("--control-sock", env.control_sock.as_path()),
    ] {
        cmd.arg(flag).arg(value);
    }
    cmd.envs(env.vars())
        .env_remove("AH_BIN")
        .env_remove("TMUX")
        // The placement a host gets by default. Named, because a spawner
        // under the test harness that names none starts its daemon detached.
        .env("AH_DAEMON_PLACEMENT", "auto")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let output = cmd.reliable_output().context("running the activation")?;
    std::fs::write(env.root.join("activation.stdout.log"), &output.stdout)?;
    std::fs::write(env.root.join("activation.stderr.log"), &output.stderr)?;
    env.log(format!(
        "activation: {:?} after {:?}",
        output.status,
        started.elapsed()
    ));
    Ok(output)
}

fn require_user_manager() -> bool {
    if user_manager_answers() {
        return true;
    }
    assert!(
        std::env::var_os("AH_TEST_ALLOW_NO_USER_MANAGER").is_some(),
        "no systemd user manager answers `systemctl --user`, so a daemon's unit cannot be \
         started and nothing here can be checked; set AH_TEST_ALLOW_NO_USER_MANAGER to skip"
    );
    false
}

/// Hand `N` (in its own unit) over to `N+1` with the coordinator inside the
/// predecessor's unit or outside it, and check that the successor serves once
/// the predecessor's unit is gone, from a unit of its own.
fn hand_over_from_a_unit(test_name: &str, coordinator_in_predecessor_unit: bool) -> Result<()> {
    let mut env = Env::new(test_name)?;
    let mut units = Units::default();
    let store = ActivationStore::open(&env.activation_store)?;
    let version_n = VersionId::new("N")?;
    let version_np1 = VersionId::new("N-plus-1")?;
    stage_payload(&store, &version_n, &env.ah_bin)?;
    let root_np1 = stage_payload(&store, &version_np1, &env.ah_bin)?;
    store.activate_version(&version_n)?;

    let predecessor_unit = format!("ah-test-predecessor-{}", std::process::id());
    start_predecessor_unit(&env, &predecessor_unit)?;
    units.add(predecessor_unit.clone());
    let pid_n = wait_for_pid_file(&env, |pf| pf.version == "N")?;
    // The daemon may have moved into its unit's `daemon` leaf
    // (`ah_proc_contain::linux::delegation::enter_daemon_leaf`); what the
    // manager stops is the unit's whole cgroup.
    let daemon_cgroup = cgroup_of(pid_n.pid);
    let unit_component = format!("/{predecessor_unit}.service");
    let predecessor_cgroup = daemon_cgroup
        .find(&unit_component)
        .map(|at| daemon_cgroup[..at + unit_component.len()].to_string())
        .unwrap_or_default();
    env.log(format!(
        "predecessor pid {} in {daemon_cgroup}, unit cgroup {predecessor_cgroup}",
        pid_n.pid
    ));
    assert_eq!(
        unit_property(&predecessor_unit, "MainPID"),
        pid_n.pid.to_string(),
        "the predecessor is its unit's main process; {}",
        env.hint()
    );
    assert!(!predecessor_cgroup.is_empty(), "{}", env.hint());

    // In the field case the coordinator is a process of the predecessor's
    // unit: here in a child cgroup of it beside the daemon's leaf, where a
    // runner the daemon forks makes its subtree.
    let join = coordinator_in_predecessor_unit.then(|| {
        let dir = Path::new("/sys/fs/cgroup")
            .join(predecessor_cgroup.trim_start_matches('/'))
            .join("activation");
        std::fs::create_dir_all(&dir).expect("a child cgroup in the delegated unit");
        dir
    });
    let output = run_activation(&mut env, &root_np1, &version_np1, join.as_deref())?;
    let coordinator_cgroup =
        std::fs::read_to_string(env.root.join("coordinator.cgroup")).unwrap_or_default();
    let coordinator_cgroup = coordinator_cgroup.trim().trim_start_matches("0::").to_string();
    env.log(format!("coordinator ran in {coordinator_cgroup}"));
    // The route under test: the coordinator ran where the test put it.
    assert_eq!(
        coordinator_cgroup.starts_with(&format!("{predecessor_cgroup}/")),
        coordinator_in_predecessor_unit,
        "the coordinator ran in {coordinator_cgroup}, the predecessor's unit is \
         {predecessor_cgroup}; {}",
        env.hint()
    );

    // The predecessor drains and exits, and the manager stops its unit and
    // whatever is still in it.
    let deadline = Instant::now() + BOUND;
    while (pid_running(pid_n.pid) || unit_active(&predecessor_unit)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    env.log(format!("activation stderr:\n{stderr}"));
    // The successor finishes starting on its own: a coordinator inside the
    // predecessor's unit is stopped with it, before the takeover.
    let _ = wait_for_pid_file(&env, |pf| pf.pid != pid_n.pid && pid_running(pf.pid));
    // Some time for the manager to stop what is left, as it did on bare-001
    // about 100 ms after the successor's last line.
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        !pid_running(pid_n.pid) && !unit_active(&predecessor_unit),
        "the predecessor and its unit should be gone after the hand-over (pid {} running: \
         {}, unit {}); {}",
        pid_n.pid,
        pid_running(pid_n.pid),
        unit_property(&predecessor_unit, "ActiveState"),
        env.hint()
    );

    let successor = read_pid_file_opt(&env.pid_file)?;
    let successor_pid = successor.as_ref().map(|pf| pf.pid);
    let successor_cgroup = successor_pid.map(cgroup_of).unwrap_or_default();
    env.log(format!(
        "successor {successor_pid:?} in {successor_cgroup:?}"
    ));
    // Only a unit the hand-over started: the successor of an unfixed build
    // runs in the coordinator's cgroup, which may be the test run's own unit.
    if let Some(unit) = unit_of(&successor_cgroup).filter(|unit| unit.starts_with("ah-daemon-")) {
        units.add(unit);
    }
    if coordinator_in_predecessor_unit {
        // The manager stops everything in the unit, the coordinator too: only
        // the successor, in a unit of its own, is beyond its reach.
        use std::os::unix::process::ExitStatusExt as _;
        env.log(format!(
            "the coordinator in the predecessor's unit ended with {:?} (signal {:?})",
            output.status,
            output.status.signal()
        ));
    } else {
        assert!(
            output.status.success(),
            "the activation should hand over: {}; {}",
            stderr.lines().rev().take(6).collect::<Vec<_>>().join(" | "),
            env.hint()
        );
    }
    let successor = successor.with_context(|| format!("no PID file; {}", env.hint()))?;
    assert_ne!(successor.pid, pid_n.pid, "{}", env.hint());
    assert!(
        pid_running(successor.pid),
        "the successor pid {} must outlive the predecessor's unit and hold the PID file; {}",
        successor.pid,
        env.hint()
    );
    assert!(
        !successor_cgroup.starts_with(&format!("{predecessor_cgroup}/"))
            && successor_cgroup != predecessor_cgroup,
        "the successor runs in {successor_cgroup}, inside the predecessor's unit; {}",
        env.hint()
    );
    let successor_unit = unit_of(&successor_cgroup);
    assert!(
        successor_unit.as_deref().is_some_and(|unit| unit.starts_with("ah-daemon-")),
        "the successor is placed as a fresh daemon is, in an ah-daemon-* unit of its own; it \
         runs in {successor_cgroup}; {}",
        env.hint()
    );
    let successor_unit = successor_unit.unwrap_or_default();
    assert_eq!(
        unit_property(&successor_unit, "MainPID"),
        successor.pid.to_string(),
        "{}",
        env.hint()
    );
    assert_ne!(
        unit_property(&successor_unit, "MemoryMax"),
        "infinity",
        "the successor's unit carries the daemon's memory limit; {}",
        env.hint()
    );
    assert_eq!(
        store.current_version()?.as_ref(),
        Some(&version_np1),
        "the activation pointer names the successor's version; {}",
        env.hint()
    );
    // It still answers on the control socket it took over.
    assert!(
        std::os::unix::net::UnixStream::connect(&env.control_sock).is_ok(),
        "{}",
        env.hint()
    );
    Ok(())
}

/// The field case: the coordinator runs inside the predecessor's unit. The
/// successor must not die with that unit.
#[test]
#[serial_test::serial(daemon_hot_upgrade_unit_placement)]
fn a_successor_spawned_from_inside_the_predecessors_unit_outlives_it() -> Result<()> {
    if !require_user_manager() {
        return Ok(());
    }
    hand_over_from_a_unit(
        "a_successor_spawned_from_inside_the_predecessors_unit_outlives_it",
        true,
    )
}

/// The coordinator outside the predecessor's unit: the successor is placed in
/// a unit of its own as well, and is never found in the predecessor's.
#[test]
#[serial_test::serial(daemon_hot_upgrade_unit_placement)]
fn a_successor_spawned_from_outside_the_predecessors_unit_gets_its_own() -> Result<()> {
    if !require_user_manager() {
        return Ok(());
    }
    hand_over_from_a_unit(
        "a_successor_spawned_from_outside_the_predecessors_unit_gets_its_own",
        false,
    )
}
