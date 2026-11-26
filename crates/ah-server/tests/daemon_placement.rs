// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PMB-AREQ4 (`specs/Process-Memory-Bounds.md` § Placement): on Linux the
//! daemon an on-demand spawn starts runs in a cgroup of its own, carrying its
//! memory limit, not in its spawner's; with the placement off, or where no
//! user manager answers, it is the detached child of before.
//!
//! The spawn under test is the production one (`production_spawn`), with the
//! real `systemd-run --user` and user manager. The daemon is a stand-in: a
//! shell that records its pid and environment and sleeps. What is placed is
//! the process the spawn starts, whatever it runs, so the stand-in observes
//! the placement as the daemon would, without the daemon's start-up cost; it
//! never publishes a PID file, and the test ends it itself.
//!
//! On a host without a user manager the unit cases cannot start a unit; the
//! test then checks that `auto` still starts the child, in this cgroup.

#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput as _;
use ah_server::client::{EnsureDaemonOptions, production_spawn};

const GIB: u64 = 1024 * 1024 * 1024;

fn user_manager_answers() -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn sh() -> PathBuf {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join("sh"))
        .find(|candidate| candidate.is_file())
        .expect("a sh on PATH")
}

/// A spawn of the stand-in daemon, which writes `<dir>/started` (its pid)
/// and `<dir>/environ` (its environment) and then sleeps.
fn spawn_options(dir: &Path, env: &[(&str, &str)]) -> EnsureDaemonOptions {
    let script = format!(
        "env > {dir}/environ.tmp && mv {dir}/environ.tmp {dir}/environ && echo $$ > {dir}/started.tmp && mv {dir}/started.tmp {dir}/started && exec sleep 120",
        dir = dir.display()
    );
    let mut opts = EnsureDaemonOptions::new(dir.join("server.pid"), dir.join("control.sock"));
    opts.spawn_args = vec![
        sh().into_os_string(),
        OsString::from("-c"),
        OsString::from(script),
    ];
    opts.spawn_env = env
        .iter()
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .collect();
    opts
}

fn started_pid(dir: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(text) = std::fs::read_to_string(dir.join("started")) {
            return text.trim().parse().expect("a pid");
        }
        assert!(
            Instant::now() < deadline,
            "the stand-in daemon never started"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn cgroup(pid: &str) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup")).expect("a cgroup")
}

fn unit_property(unit: &str, property: &str) -> String {
    let output = std::process::Command::new("systemctl")
        .args(["--user", "show", "--value", "-p", property])
        .arg(format!("{unit}.service"))
        .reliable_output()
        .expect("systemctl");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn end(pid: u32) {
    // SAFETY: signalling a pid this test started.
    unsafe {
        libc::kill(pid as i32, libc::SIGTERM);
    }
}

/// PMB-AREQ4: the daemon is in a cgroup of its own, its unit's `MemoryMax`
/// is a quarter above its cap, and its guard is told the cap in bytes.
/// Before PMB-AREQ4 the daemon was this process's detached child, in this
/// process's cgroup.
#[test]
fn pmb_areq4_an_on_demand_daemon_runs_in_its_own_cgroup_with_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    let opts = spawn_options(
        dir.path(),
        &[
            ("AH_DAEMON_PLACEMENT", "auto"),
            ("AH_MEMORY_CAP_DAEMON", "1GiB"),
        ],
    );
    if !user_manager_answers() {
        production_spawn(&opts, None).expect("the fallback spawn");
        let pid = started_pid(dir.path());
        assert_eq!(
            cgroup(&pid.to_string()),
            cgroup("self"),
            "no user manager: the detached child"
        );
        end(pid);
        return;
    }
    let unit = match production_spawn(&opts, None).expect("the spawn") {
        Some(ah_server::client::SpawnedDaemon::Unit(started)) => started.unit,
        _ => panic!("the daemon was not started in a unit"),
    };
    let pid = started_pid(dir.path());
    let placed = cgroup(&pid.to_string());
    let memory_max = unit_property(&unit, "MemoryMax");
    let swap_max = unit_property(&unit, "MemorySwapMax");
    let environ = std::fs::read_to_string(dir.path().join("environ")).unwrap_or_default();
    ah_server::spawn::stop_user_unit(&unit);
    assert_ne!(
        placed,
        cgroup("self"),
        "the daemon is in its spawner's cgroup"
    );
    assert!(
        placed.contains(&format!("/{unit}.service")),
        "not in its unit: {placed}"
    );
    assert_eq!(memory_max, (GIB + GIB / 4).to_string());
    assert_eq!(swap_max, "0");
    assert!(
        environ.lines().any(|line| line == format!("AH_MEMORY_CAP_DAEMON={GIB}")),
        "the daemon's guard is not told its cap in bytes"
    );
}

/// `AH_DAEMON_PLACEMENT=detached` keeps the detached child of before.
#[test]
fn a_detached_placement_starts_the_child_in_the_spawners_cgroup() {
    let dir = tempfile::tempdir().unwrap();
    let opts = spawn_options(dir.path(), &[("AH_DAEMON_PLACEMENT", "detached")]);
    production_spawn(&opts, None).expect("the spawn");
    let pid = started_pid(dir.path());
    let placed = cgroup(&pid.to_string());
    end(pid);
    assert_eq!(placed, cgroup("self"));
}

/// A spawn of a stand-in daemon that runs `body` (a shell script) after
/// recording its start in `<dir>/starts`, and the time `ensure_daemon_running`
/// took to give up on it.
fn ensure_a_daemon_that(dir: &Path, placement: &str, body: &str) -> (anyhow::Error, Duration) {
    let script = format!("echo start >> {dir}/starts; {body}", dir = dir.display());
    let mut opts = EnsureDaemonOptions::new(dir.join("server.pid"), dir.join("control.sock"));
    opts.spawn_args = vec![
        sh().into_os_string(),
        OsString::from("-c"),
        OsString::from(script),
    ];
    opts.spawn_env = vec![(
        OsString::from("AH_DAEMON_PLACEMENT"),
        OsString::from(placement),
    )];
    opts.overall_timeout = Duration::from_secs(120);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let started = Instant::now();
    let error = match runtime.block_on(ah_server::client::ensure_daemon_running(opts)) {
        Ok(_) => panic!("a daemon that never starts was reported running"),
        Err(error) => error,
    };
    (error, started.elapsed())
}

fn starts(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("starts"))
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

/// AH-MEM-CAP MEM7: a daemon started in a user unit that dies during
/// initialisation is respawned, five times at most, and the spawn fails
/// promptly naming how its unit ended. Before, the client saw no death (no
/// readiness pipe crosses `systemd-run`) and waited for the PID file until
/// the 120 s discovery deadline, with the spawn lock held, never respawning
/// (133 s on nixos-ci-bare-003, 2026-11-26, against 23 s detached).
#[test]
fn a_unit_daemon_that_dies_during_initialisation_is_respawned_and_reported_promptly() {
    if !user_manager_answers() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // A second into its initialisation, as a daemon that fails to open its
    // database or bind its sockets does.
    let (error, took) = ensure_a_daemon_that(dir.path(), "unit", "sleep 1; exit 3");
    let message = format!("{error:#}");
    assert!(
        took < Duration::from_secs(60),
        "gave up only after {took:?}: {message}"
    );
    assert_eq!(
        starts(dir.path()),
        5,
        "the daemon was not respawned five times: {message}"
    );
    assert!(message.contains("after 5 attempt(s)"), "{message}");
    assert!(
        message.contains(".service ended"),
        "the unit's end is not reported: {message}"
    );
}

/// A daemon that ends before the user manager can name its unit's main
/// process is a death during initialisation too: respawned, not a unit that
/// could not be started (which `auto` would answer with a detached child).
#[test]
fn a_unit_daemon_that_ends_as_it_starts_is_respawned() {
    if !user_manager_answers() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (error, took) = ensure_a_daemon_that(dir.path(), "unit", "exit 3");
    let message = format!("{error:#}");
    assert!(
        took < Duration::from_secs(60),
        "gave up only after {took:?}: {message}"
    );
    assert_eq!(starts(dir.path()), 5, "{message}");
    assert!(message.contains("after 5 attempt(s)"), "{message}");
}

/// A daemon that published its PID file and then died before its control
/// socket accepted a connection is a death too, not a daemon to wait for.
#[test]
fn a_unit_daemon_that_dies_after_its_pid_file_is_respawned() {
    if !user_manager_answers() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let body = format!(
        "echo $$ > {}/server.pid; sleep 1; exit 3",
        dir.path().display()
    );
    let (error, took) = ensure_a_daemon_that(dir.path(), "unit", &body);
    let message = format!("{error:#}");
    assert!(
        took < Duration::from_secs(60),
        "gave up only after {took:?}: {message}"
    );
    assert_eq!(starts(dir.path()), 5, "{message}");
}

/// The same death without a unit (the detached child's readiness pipe) is
/// reported as promptly: the reference both unit cases are held to.
#[test]
fn a_detached_daemon_that_dies_during_initialisation_is_reported_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let (error, took) = ensure_a_daemon_that(dir.path(), "detached", "exit 3");
    let message = format!("{error:#}");
    assert!(
        took < Duration::from_secs(60),
        "gave up only after {took:?}: {message}"
    );
    assert_eq!(starts(dir.path()), 5, "{message}");
}

/// AH-MEM-CAP MEM8 (session-migration, nixos-ci-bare-003, 2026-11-26): the
/// daemon a spawner starts again after the first died during initialisation
/// gets the environment the first one got: the state paths the spawner set
/// (`AH_DAEMON_DB_PATH`, `AH_HOME`), given in the spawn's own environment and
/// in the spawner's. A respawn there outlived its test and opened another
/// database than the test's. It also runs in a unit of its own: the first
/// one's name is not taken over.
#[test]
fn a_respawned_unit_daemon_keeps_the_spawners_state_paths_and_a_unit_of_its_own() {
    if !user_manager_answers() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display().to_string();
    let db = format!("{d}/x.db");
    let home = format!("{d}/home");
    // SAFETY: nextest runs each test in a process of its own, and nothing
    // else in this one reads the environment concurrently.
    unsafe { std::env::set_var("AH_HOME", &home) };
    // Each start records itself; the first dies a second into its start, the
    // second records its environment and unit and then waits to be stopped.
    let script = format!(
        "n=$(cat {d}/starts 2>/dev/null | wc -l); echo start >> {d}/starts; \
         cat /proc/self/cgroup > {d}/cgroup.$n; \
         if [ \"$n\" = 0 ]; then sleep 1; exit 3; fi; \
         env > {d}/environ.tmp && mv {d}/environ.tmp {d}/environ; \
         cp {d}/cgroup.$n {d}/cgroup; exec sleep 30"
    );
    let mut opts = EnsureDaemonOptions::new(
        dir.path().join("server.pid"),
        dir.path().join("control.sock"),
    );
    opts.spawn_args = vec![
        sh().into_os_string(),
        OsString::from("-c"),
        OsString::from(script),
    ];
    opts.spawn_env = vec![
        (
            OsString::from("AH_DAEMON_PLACEMENT"),
            OsString::from("unit"),
        ),
        (OsString::from("AH_DAEMON_DB_PATH"), OsString::from(&db)),
    ];
    // The second daemon never publishes a PID file: the spawn gives up, which
    // is not what is checked here.
    opts.overall_timeout = Duration::from_secs(8);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let _ = runtime.block_on(ah_server::client::ensure_daemon_running(opts));
    let environ = std::fs::read_to_string(dir.path().join("environ")).unwrap_or_default();
    let cgroup = std::fs::read_to_string(dir.path().join("cgroup")).unwrap_or_default();
    let first_cgroup = std::fs::read_to_string(dir.path().join("cgroup.0")).unwrap_or_default();
    // Stop whatever the second start left running.
    if let Some(unit) = cgroup.lines().find_map(|line| {
        line.rsplit('/')
            .next()
            .and_then(|leaf| leaf.strip_suffix(".service"))
            .map(str::to_string)
    }) {
        ah_server::spawn::stop_user_unit(&unit);
    }
    assert_eq!(starts(dir.path()), 2, "the daemon was not started twice");
    assert!(
        environ.lines().any(|line| line == format!("AH_DAEMON_DB_PATH={db}")),
        "the respawned daemon lost the spawn's AH_DAEMON_DB_PATH:\n{environ}"
    );
    assert!(
        environ.lines().any(|line| line == format!("AH_HOME={home}")),
        "the respawned daemon lost the spawner's AH_HOME:\n{environ}"
    );
    assert!(
        first_cgroup.contains("/ah-daemon-") && cgroup.contains("/ah-daemon-"),
        "a daemon was not started in a unit: {first_cgroup} / {cgroup}"
    );
    assert_ne!(
        cgroup, first_cgroup,
        "the respawned daemon runs in the first daemon's unit"
    );
}

/// Seconds since the epoch, as the stand-in daemons stamp their starts.
fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// The start times the stand-in daemons logged in `log`.
fn start_times(log: &Path) -> Vec<f64> {
    std::fs::read_to_string(log.join("starts"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

/// Runs a discovery of a stand-in daemon whose home is `<root>/ah-home`: it
/// logs its start (in `log`, outside the root), recreates its home as a
/// daemon does, and dies 0.3 s later. Once the third has exited, the root is
/// removed during the respawn's backoff, as a test that ended drops its
/// temporary root. Returns when the removal happened.
fn discover_while_the_root_is_removed(placement: &str) -> (tempfile::TempDir, PathBuf, f64) {
    let log = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap().keep();
    let home = root.join("ah-home");
    std::fs::create_dir_all(&home).unwrap();
    let l = log.path().display().to_string();
    let script = format!(
        "n=$(cat {l}/starts 2>/dev/null | wc -l); date +%s.%N >> {l}/starts; \
         mkdir -p {home}; sleep 0.3; touch {l}/exit.$n; exit 3",
        home = home.display()
    );
    let mut opts = EnsureDaemonOptions::new(home.join("server.pid"), home.join("control.sock"));
    opts.spawn_args = vec![
        sh().into_os_string(),
        OsString::from("-c"),
        OsString::from(script),
    ];
    opts.spawn_env = vec![(
        OsString::from("AH_DAEMON_PLACEMENT"),
        OsString::from(placement),
    )];
    opts.overall_timeout = Duration::from_secs(60);
    let removed_at = std::sync::Arc::new(std::sync::Mutex::new(None));
    let remover = {
        let (log, root, removed_at) = (log.path().to_path_buf(), root.clone(), removed_at.clone());
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !log.join("exit.2").exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            // In the 400 ms backoff before the fourth start.
            std::thread::sleep(Duration::from_millis(150));
            std::fs::remove_dir_all(&root).expect("remove the root");
            *removed_at.lock().unwrap() = Some(now_secs());
        })
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = runtime.block_on(ah_server::client::ensure_daemon_running(opts));
    remover.join().unwrap();
    assert!(
        result.is_err(),
        "a daemon that always dies was reported running"
    );
    // Anything the discovery left behind has time to start, and to rebuild.
    std::thread::sleep(Duration::from_secs(2));
    let removed_at = removed_at.lock().unwrap().expect("the root was removed");
    (log, root, removed_at)
}

/// AH-MEM-CAP MEM8 (session-migration, nixos-ci-bare-003, 2026-11-26): once
/// the daemon's home is removed while its start is being retried (its test
/// ended and dropped the temporary root), nothing is started again and the
/// root is not rebuilt. Before, the respawn after the backoff found no home,
/// took it for a fresh one, and its daemon rebuilt the root and came up on
/// the test's database path 0.3 s after the test had removed it.
///
/// The default placement, as there: the unit's environment file cannot be
/// written into the removed home, so `auto` falls back to a detached child,
/// which is what rebuilt the root (`unit` would fail the spawn instead).
#[test]
fn an_auto_placed_daemon_whose_home_is_removed_while_it_is_retried_is_not_started_again() {
    if !user_manager_answers() {
        return;
    }
    let (log, root, removed_at) = discover_while_the_root_is_removed("auto");
    let late: Vec<f64> =
        start_times(log.path()).into_iter().filter(|at| *at > removed_at).collect();
    assert!(
        late.is_empty(),
        "daemons were started after the root was removed: {late:?}"
    );
    assert!(
        !root.exists(),
        "the removed root was rebuilt: {}",
        root.display()
    );
}

/// The same for a detached daemon.
#[test]
fn a_detached_daemon_whose_home_is_removed_while_it_is_retried_is_not_started_again() {
    let (log, root, removed_at) = discover_while_the_root_is_removed("detached");
    let late: Vec<f64> =
        start_times(log.path()).into_iter().filter(|at| *at > removed_at).collect();
    assert!(
        late.is_empty(),
        "daemons were started after the root was removed: {late:?}"
    );
    assert!(
        !root.exists(),
        "the removed root was rebuilt: {}",
        root.display()
    );
}

/// A discovery whose deadline ends while it is still respawning a daemon that
/// keeps dying stops there: nothing is started after it returned.
#[test]
fn nothing_is_started_after_a_discovery_gave_up() {
    if !user_manager_answers() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display().to_string();
    let script = format!("date +%s.%N >> {d}/starts; sleep 0.5; exit 3");
    let mut opts = EnsureDaemonOptions::new(
        dir.path().join("server.pid"),
        dir.path().join("control.sock"),
    );
    opts.spawn_args = vec![
        sh().into_os_string(),
        OsString::from("-c"),
        OsString::from(script),
    ];
    opts.spawn_env = vec![(
        OsString::from("AH_DAEMON_PLACEMENT"),
        OsString::from("unit"),
    )];
    // Shorter than five attempts of 0.5 s each with their backoff.
    opts.overall_timeout = Duration::from_millis(1500);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let result = runtime.block_on(ah_server::client::ensure_daemon_running(opts));
    let returned_at = now_secs();
    assert!(result.is_err());
    std::thread::sleep(Duration::from_secs(3));
    let late: Vec<f64> =
        start_times(dir.path()).into_iter().filter(|at| *at > returned_at).collect();
    assert!(
        late.is_empty(),
        "daemons were started after the discovery gave up: {late:?}"
    );
}
