// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RA-M8 (`specs/Auto-Daemonization.md` § "Work that runs once per host", R5
//! and R10): an `ah` process other than the daemon sizes its Tokio runtime by
//! its command, not one worker per CPU.
//!
//! The real `ah` binary, in a scratch home. `ah agent notification-hook`
//! reads its hook payload from stdin before it does anything else, so with
//! stdin held open the process waits with its runtime built, and its worker
//! threads (named `ah-worker-N`, `ah_hub_metrics::runtime`) are counted in
//! `/proc/<pid>/task/*/comm`. Closing stdin lets it answer `{}` and exit.
//! Nothing is mocked.
//!
//! @tag integration

#![cfg(target_os = "linux")]

#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use std::io::Write as _;
use std::process::Stdio;
use std::time::{Duration, Instant};

use ah_process_output::ReliableWaitWithOutput as _;

/// The runtime's worker threads of `pid`, by name.
fn workers(pid: u32) -> usize {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return 0;
    };
    tasks
        .flatten()
        .filter(|task| {
            std::fs::read_to_string(task.path().join("comm"))
                .is_ok_and(|comm| comm.starts_with(ah_hub_metrics::runtime::WORKER_PREFIX))
        })
        .count()
}

/// The worker count of a waiting `ah agent notification-hook`, with
/// `TOKIO_WORKER_THREADS` set to `env` (removed when `None`).
fn hook_workers(world: &scratch_home::ScratchWorld, env: Option<&str>) -> usize {
    let mut command = world.command(env!("CARGO_BIN_EXE_ah"));
    command
        .args(["agent", "notification-hook", "--format", "codex"])
        .env_remove(ah_hub_metrics::runtime::WORKER_THREADS_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(value) = env {
        command.env(ah_hub_metrics::runtime::WORKER_THREADS_ENV, value);
    }
    let mut child = command.spawn().expect("spawn ah");
    // Tokio starts every worker when the runtime is built, before the
    // command runs; wait for them, then for the count to hold still.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut seen = 0;
    while Instant::now() < deadline {
        let now = workers(child.id());
        if now > 0 && now == seen {
            break;
        }
        seen = now;
        std::thread::sleep(Duration::from_millis(250));
    }
    // Let it answer and exit.
    drop(child.stdin.take().map(|mut stdin| stdin.write_all(b"{}")));
    let output = child.reliable_wait_with_output().expect("wait");
    assert!(
        output.status.success(),
        "the hook exits 0 (stderr: {})",
        String::from_utf8_lossy(&output.stderr)
    );
    seen
}

/// A short-lived command runs on the small runtime, whatever the host's CPU
/// count, and `TOKIO_WORKER_THREADS` still overrides it (the fallback).
///
/// @spec specs/Auto-Daemonization.md#work-that-runs-once-per-host
#[test]
fn a_short_lived_command_runs_on_a_small_runtime() {
    let world = scratch_home::ScratchWorld::new("ahrt").expect("scratch world");
    assert_eq!(
        hook_workers(&world, None),
        ah_cli::RuntimeSize::SMALL_WORKERS,
        "a short-lived command's runtime"
    );
    assert_eq!(
        hook_workers(&world, Some("5")),
        5,
        "TOKIO_WORKER_THREADS overrides the size"
    );
}
