// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M11 acceptance test for `ah daemon footprint`.
//!
//! Coverage:
//! - K1 — `--json` output has the expected `{cold, warm, post_load}` shape
//!   with `rss_bytes`, `fds`, `threads`, `idle_cpu_pct` keys.
//! - K2 — JSON round-trips through `serde_json::from_str::<FootprintReport>`.

#![cfg(unix)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::time::Duration;

use ah_cli::daemon::footprint::{FootprintArgs, FootprintReport};
use ah_server::client::INPROC_ENV_VAR;

/// Build (once per test binary) a fully-migrated daemon SQLite DB and return
/// its path. The expensive part of a daemon cold start is the first-ever run
/// of the ~60 idempotent sqlx migration statements against a *fresh* DB; each
/// `ALTER` is fsync-bound and balloons to seconds under I/O contention. A
/// production daemon pays that cost exactly once because its DB persists; the
/// tests otherwise pay it on every run because they use a fresh DB.
///
/// We pre-build a migrated template here and copy it per-test. The daemon
/// still performs its real startup — open the DB, run the now-idempotent
/// migrate check (a fast no-op on an already-migrated DB), bind its sockets,
/// write the PID file — so no behavioral assertion is weakened; only the
/// one-time migration cost is removed, mirroring a real persistent daemon's
/// normal restart.
fn seeded_daemon_db() -> &'static std::path::Path {
    use std::sync::OnceLock;
    static TEMPLATE: OnceLock<tempfile::NamedTempFile> = OnceLock::new();
    TEMPLATE
        .get_or_init(|| {
            // Build the template on a dedicated OS thread: this initializer can
            // be reached from within a `#[tokio::test]` runtime, and creating a
            // new runtime + `block_on` from a runtime thread panics. A separate
            // thread gives the blocking build a clean, runtime-free context.
            std::thread::spawn(|| {
                let f = tempfile::NamedTempFile::new().expect("daemon db template");
                let url = format!("sqlite:{}", f.path().display());
                let rt =
                    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async {
                    let db = ah_local_db::Database::open(&url, &Default::default())
                        .await
                        .expect("migrate template");
                    db.close().await;
                });
                f
            })
            .join()
            .expect("build daemon db template")
        })
        .path()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn footprint_command_emits_valid_json() {
    let _env = env_snapshot::EnvSnapshot::take();
    let prev_inproc = std::env::var(INPROC_ENV_VAR).ok();
    let prev_pid = std::env::var("AH_DAEMON_PID_FILE").ok();
    let prev_ctrl = std::env::var("AH_DAEMON_CONTROL_SOCK").ok();
    let prev_tm = std::env::var("AH_TASK_MANAGER_SOCK").ok();
    let prev_db = std::env::var("AH_DAEMON_DB_PATH").ok();
    // Seed the daemon DB from the migrated template and route the daemon at it
    // (honored by `default_daemon_db_path`, inherited by the footprint
    // subprocess) so cold start skips the one-time migration cost. Kept alive
    // for the whole flow.
    let daemon_db = tempfile::NamedTempFile::new().expect("per-test daemon db");
    std::fs::copy(seeded_daemon_db(), daemon_db.path()).expect("copy seeded daemon db");
    // SAFETY: this test is `#[serial_test::serial]` so no other thread
    // mutates the environment concurrently.
    let prev_phase = std::env::var("AH_FOOTPRINT_PHASE_TIMEOUT_SECS").ok();
    unsafe {
        std::env::set_var(INPROC_ENV_VAR, "1");
        std::env::remove_var("AH_DAEMON_PID_FILE");
        std::env::remove_var("AH_DAEMON_CONTROL_SOCK");
        std::env::remove_var("AH_TASK_MANAGER_SOCK");
        std::env::set_var("AH_DAEMON_DB_PATH", daemon_db.path());
        // The daemon cold-start (sqlx migrations + socket binds) is ~7 s on
        // an idle host but stretches to tens of seconds under full
        // `just test-rust` parallelism. The footprint command bounds each
        // phase wait by a 20 s default that is too tight under that load, so
        // raise it for this test via the env override. This is a readiness
        // bound, not a behavioral assertion.
        std::env::set_var("AH_FOOTPRINT_PHASE_TIMEOUT_SECS", "110");
    }

    let tmp = tempfile::tempdir().expect("tmpdir");
    let output_path = tmp.path().join("footprint.json");

    let args = FootprintArgs {
        json: true,
        output: Some(output_path.clone()),
        load_sessions: 2,
    };

    // Load-tolerant outer bound. The footprint flow cold-starts a daemon
    // (sqlx migrations + socket binds; ~7 s idle, tens of seconds under full
    // `just test-rust` load — see the per-phase env override above) and then
    // takes three ~2 s CPU-sample windows across cold/warm/post_load. This is
    // a readiness/whole-flow bound, not a behavioral assertion. It sits just
    // above the per-phase budget so the inner wait surfaces a precise error
    // first if the daemon genuinely never comes up.
    //
    // NOTE: must stay below this binary's nextest kill ceiling. The
    // `daemon_footprint` binary needs an extended nextest timeout group for
    // a 120 s budget to be reachable (see the report); on the bare default
    // profile (30 s × 2 = 60 s) it would be SIGKILLed first.
    let result = tokio::time::timeout(Duration::from_secs(120), args.run()).await;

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
        match prev_phase {
            Some(v) => std::env::set_var("AH_FOOTPRINT_PHASE_TIMEOUT_SECS", v),
            None => std::env::remove_var("AH_FOOTPRINT_PHASE_TIMEOUT_SECS"),
        }
        match prev_db {
            Some(v) => std::env::set_var("AH_DAEMON_DB_PATH", v),
            None => std::env::remove_var("AH_DAEMON_DB_PATH"),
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
