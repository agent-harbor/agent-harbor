// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RA-M8 (`specs/Auto-Daemonization.md` § "Work that runs once per host",
//! R8): a launch does no work its session does not use.
//!
//! The real `ah claude --non-interactive` (a recorded, headless launch) in a
//! scratch world with a daemon of its own, around a stand-in Claude Code that
//! answers `--version` and logs each probe with the command line of the
//! process that ran it. Nothing is mocked. Two observations:
//!
//! - A launch's log has no `applied SQLite schema migration` line. The
//!   recorder used to build an in-memory database and run every migration on
//!   it (98 on 2026-11-25, 0.55-0.72 s per launch), and logged each.
//! - The launch's own processes (the launcher and the runner it re-executes)
//!   probe `--version` once with no answer kept on the host, and not at all
//!   with one. The daemon's agent catalog probes once when the daemon starts,
//!   which is not per launch; the daemon is started before the measured
//!   launches, and its probes are told apart by their parent's command line.
//!   With the cache turned off (`AH_VERSION_PROBE_CACHE=0`) the same launch
//!   probes several times, which shows the count sees them.
//!
//! @tag integration

#![cfg(target_os = "linux")]

#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use ah_process_output::ReliableOutput as _;

/// What loading each migration logs (`ah_db_migrations::runner`).
const MIGRATION_APPLIED: &str = "applied SQLite schema migration";

/// A stand-in Claude Code: `--version` answers like Claude Code and appends
/// the probing process's command line to `probes`; anything else exits 0.
fn stand_in(dir: &Path) -> (PathBuf, PathBuf) {
    let probes = dir.join("probes.log");
    let script = dir.join("claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \" $* \" in *\" --version \"*)\n  tr '\\0' ' ' < /proc/$PPID/cmdline \
             >> '{probes}'; echo >> '{probes}'\n  echo '2.1.300 (Claude Code)'; exit 0;;\nesac\n\
             exit 0\n",
            probes = probes.display()
        ),
    )
    .expect("write the stand-in");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    (script, probes)
}

/// The probes so far whose parent is not the daemon, and all of them.
fn probes(log: &Path) -> (usize, usize) {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    let launch = lines.iter().filter(|line| !line.contains("daemon serve")).count();
    (launch, lines.len())
}

struct Launch {
    output: std::process::Output,
    log: String,
}

/// One `ah claude --non-interactive` launch in `world`, logging to `log`.
fn launch(
    world: &scratch_home::ScratchWorld,
    workspace: &Path,
    agent: &Path,
    log: &Path,
    cache_off: bool,
) -> Launch {
    let mut command = world.command(env!("CARGO_BIN_EXE_ah"));
    command
        .current_dir(workspace)
        .args([
            "claude",
            "--non-interactive",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "hi",
        ])
        .env("AH_CLAUDE_BINARY", agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_LEAK_GC_ENABLED", "0")
        .env("AH_LOG_FILE", log)
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("IN_AGENT_SHELL")
        .env_remove(ah_agents::version_probe_cache::CACHE_ENV)
        .stdin(Stdio::null());
    if cache_off {
        command.env(ah_agents::version_probe_cache::CACHE_ENV, "0");
    }
    let output = command.reliable_output().expect("run ah claude");
    Launch {
        output,
        log: std::fs::read_to_string(log).unwrap_or_default(),
    }
}

/// RA-M8: an `ah claude` launch with a stand-in agent logs no applied
/// migration and runs the stand-in's `--version` at most once.
///
/// @spec specs/Auto-Daemonization.md#work-that-runs-once-per-host
#[test]
fn a_recording_launch_runs_no_migrations() {
    let world = scratch_home::ScratchWorld::new("ahrl").expect("scratch world");
    let workspace = world.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&workspace)
        .status()
        .expect("git init");
    assert!(status.success());
    let (agent, probe_log) = stand_in(world.path());
    let cache = world.path().join("xdg-cache").join("agent-harbor").join("version-probes");
    let describe = |what: &str, launch: &Launch| {
        format!(
            "{what}: status {}, stderr {}, probes {:?}",
            launch.output.status,
            String::from_utf8_lossy(&launch.output.stderr),
            std::fs::read_to_string(&probe_log).unwrap_or_default()
        )
    };

    // The first launch starts the world's daemon (whose catalog probes once,
    // and whose own database's migrations go to this launch's log).
    let warm_up = launch(
        &world,
        &workspace,
        &agent,
        &world.path().join("warm-up.log"),
        false,
    );
    assert!(
        warm_up.output.status.success(),
        "{}",
        describe("warm-up", &warm_up)
    );

    // With nothing kept on the host: one probe, no migration.
    let _ = std::fs::remove_dir_all(&cache);
    let _ = std::fs::remove_file(&probe_log);
    let first = launch(
        &world,
        &workspace,
        &agent,
        &world.path().join("first.log"),
        false,
    );
    assert!(
        first.output.status.success(),
        "{}",
        describe("first", &first)
    );
    assert!(!first.log.is_empty(), "the launch logs to its file");
    assert_eq!(
        first.log.matches(MIGRATION_APPLIED).count(),
        0,
        "the launch builds no database; {}",
        describe("first", &first)
    );
    assert_eq!(probes(&probe_log).0, 1, "{}", describe("first", &first));

    // With the answer kept: no probe at all.
    let _ = std::fs::remove_file(&probe_log);
    let second = launch(
        &world,
        &workspace,
        &agent,
        &world.path().join("second.log"),
        false,
    );
    assert!(
        second.output.status.success(),
        "{}",
        describe("second", &second)
    );
    assert_eq!(probes(&probe_log).0, 0, "{}", describe("second", &second));

    // The control: without the cache, the same launch probes more than once.
    let _ = std::fs::remove_file(&probe_log);
    let uncached = launch(
        &world,
        &workspace,
        &agent,
        &world.path().join("uncached.log"),
        true,
    );
    assert!(
        uncached.output.status.success(),
        "{}",
        describe("uncached", &uncached)
    );
    assert!(
        probes(&probe_log).0 > 1,
        "{}",
        describe("uncached", &uncached)
    );
}
