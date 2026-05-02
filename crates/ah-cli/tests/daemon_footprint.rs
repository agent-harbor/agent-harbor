// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M11 acceptance test for `ah daemon footprint`.
//!
//! Coverage:
//! - K1 — `--json` output has the expected `{cold, warm, post_load}` shape
//!   with `rss_bytes`, `fds`, `threads`, `idle_cpu_pct` keys.
//! - K2 — JSON round-trips through `serde_json::from_str::<FootprintReport>`.

#![cfg(unix)]

use std::time::Duration;

use ah_cli::daemon_footprint::{FootprintArgs, FootprintReport};
use ah_daemon::client::INPROC_ENV_VAR;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn footprint_command_emits_valid_json() {
    let prev_inproc = std::env::var(INPROC_ENV_VAR).ok();
    let prev_pid = std::env::var("AH_DAEMON_PID_FILE").ok();
    let prev_ctrl = std::env::var("AH_DAEMON_CONTROL_SOCK").ok();
    let prev_tm = std::env::var("AH_TASK_MANAGER_SOCK").ok();
    // SAFETY: this test is `#[serial_test::serial]` so no other thread
    // mutates the environment concurrently.
    unsafe {
        std::env::set_var(INPROC_ENV_VAR, "1");
        std::env::remove_var("AH_DAEMON_PID_FILE");
        std::env::remove_var("AH_DAEMON_CONTROL_SOCK");
        std::env::remove_var("AH_TASK_MANAGER_SOCK");
    }

    let tmp = tempfile::tempdir().expect("tmpdir");
    let output_path = tmp.path().join("footprint.json");

    let args = FootprintArgs {
        json: true,
        output: Some(output_path.clone()),
        load_sessions: 2,
    };

    let result = tokio::time::timeout(Duration::from_secs(30), args.run()).await;

    // Restore env BEFORE asserting so a panic doesn't leak state.
    unsafe {
        match prev_inproc {
            Some(v) => std::env::set_var(INPROC_ENV_VAR, v),
            None => std::env::remove_var(INPROC_ENV_VAR),
        }
        match prev_pid {
            Some(v) => std::env::set_var("AH_DAEMON_PID_FILE", v),
            None => std::env::remove_var("AH_DAEMON_PID_FILE"),
        }
        match prev_ctrl {
            Some(v) => std::env::set_var("AH_DAEMON_CONTROL_SOCK", v),
            None => std::env::remove_var("AH_DAEMON_CONTROL_SOCK"),
        }
        match prev_tm {
            Some(v) => std::env::set_var("AH_TASK_MANAGER_SOCK", v),
            None => std::env::remove_var("AH_TASK_MANAGER_SOCK"),
        }
    }

    let outcome = result.expect("footprint command timed out");
    outcome.expect("footprint command failed");

    let raw = std::fs::read_to_string(&output_path).expect("read footprint output");
    assert!(!raw.is_empty(), "footprint output should not be empty");

    let report: FootprintReport =
        serde_json::from_str(&raw).expect("footprint output round-trips through serde");

    let phases = [
        ("cold", &report.cold),
        ("warm", &report.warm),
        ("post_load", &report.post_load),
    ];

    for (label, phase) in phases {
        assert!(
            phase.rss_bytes > 1024 * 1024,
            "{label}: rss_bytes ({} B) should be > 1 MiB",
            phase.rss_bytes
        );
        assert!(
            phase.rss_bytes < 1024 * 1024 * 1024,
            "{label}: rss_bytes ({} B) should be < 1 GiB",
            phase.rss_bytes
        );
        assert!(
            phase.threads >= 1,
            "{label}: threads ({}) should be >= 1",
            phase.threads
        );
        assert!(
            phase.idle_cpu_pct >= 0.0,
            "{label}: idle_cpu_pct ({}) should be >= 0",
            phase.idle_cpu_pct
        );
        assert!(
            phase.idle_cpu_pct < 50.0,
            "{label}: idle_cpu_pct ({}) should be < 50% on a CI-friendly idle",
            phase.idle_cpu_pct
        );
    }

    // FDs are populated on Linux via /proc; on other Unixes the count
    // can legitimately be 0 because we haven't wired up libproc.
    #[cfg(target_os = "linux")]
    {
        for (label, phase) in phases {
            assert!(
                phase.fds > 0,
                "{label}: fds ({}) should be > 0 on Linux",
                phase.fds
            );
        }
    }

    // K2: re-serialize and re-parse to confirm full round-trip stability.
    let reserialized = serde_json::to_string(&report).expect("serialize report");
    let reparsed: FootprintReport =
        serde_json::from_str(&reserialized).expect("re-parse serialized report");
    assert_eq!(
        reparsed, report,
        "FootprintReport should round-trip through serde"
    );
}
