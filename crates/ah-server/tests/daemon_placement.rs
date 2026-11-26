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
    production_spawn(&opts, None).expect("the spawn");
    let pid = started_pid(dir.path());
    let unit = ah_server::daemon_placement::unit_name(&opts.pid_file_path, std::process::id());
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
