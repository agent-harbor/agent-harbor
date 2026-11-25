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
