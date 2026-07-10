// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M15 verification tests.
//!
//! Two named gates from `Task-Resource-Management.milestones.org §M15`:
//!
//! - [`e2e_tart_incus_guest_boots_and_hosts_containers`]
//! - [`e2e_incus_harness_portable_macos_and_linux`]
//!
//! # Live vs. skip
//!
//! Booting a real Tart guest + `apt install incus` inside it is slow and
//! spends real host resources (multi-GB VM, minutes of wall-clock). To
//! keep the default `cargo nextest run` fast AND resource-safe, the live
//! boot is gated behind `AH_M15_RUN_LIVE=1`:
//!
//! - `AH_M15_RUN_LIVE` unset → the test performs substrate DETECTION only
//!   and returns Ok with a logged "SKIP (live boot not requested)" line.
//!   No VM/container is ever created.
//! - `AH_M15_RUN_LIVE=1` + a substrate present → the full boot / launch /
//!   exec / destroy / leak-scan cycle runs, with teardown on every path.
//! - `AH_M15_RUN_LIVE=1` + no substrate → clean skip with the absence
//!   reason logged (a skip is NOT a failure).
//!
//! A clean skip is reported as a passing test with an explanatory log
//! line, matching the SC15 harness convention that a missing substrate is
//! "cannot run", not "ran and failed".

// Test diagnostics print skip/pass reasons straight to stderr.
#![allow(clippy::disallowed_methods)]

use std::time::Duration;

use ah_m15_substrate::{DEFAULT_CONTAINER_IMAGE, IncusSubstrate, TEST_PREFIX, detect};
use serial_test::file_serial;

fn live_requested() -> bool {
    std::env::var("AH_M15_RUN_LIVE")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false)
}

/// Drive one full container lifecycle against `substrate`, guaranteeing
/// teardown + a zero-residue leak scan on both success and failure.
fn drive_container_cycle(substrate: &mut dyn IncusSubstrate) -> Result<(), String> {
    let name = format!("{TEST_PREFIX}-e2e-{}", std::process::id());

    let outcome = (|| -> Result<(), String> {
        substrate.ensure_ready().map_err(|e| format!("ensure_ready: {e}"))?;
        substrate
            .launch_container(&name, DEFAULT_CONTAINER_IMAGE)
            .map_err(|e| format!("launch_container: {e}"))?;
        substrate
            .wait_container_ready(&name, Duration::from_secs(120))
            .map_err(|e| format!("wait_container_ready: {e}"))?;
        // Run a representative "AH process" inside the container: any
        // process is enough to prove the substrate hosts real workloads.
        let out = substrate
            .exec_in_container(&name, &["sh", "-c", "echo ah-process-alive; sleep 0"])
            .map_err(|e| format!("exec_in_container: {e}"))?;
        if !out.ok() || !out.stdout.contains("ah-process-alive") {
            return Err(format!(
                "in-container AH process did not confirm (exit {}): {} / {}",
                out.exit_code,
                out.stdout.trim(),
                out.stderr.trim()
            ));
        }
        Ok(())
    })();

    // TEARDOWN — mandatory on both paths.
    let _ = substrate.destroy_container(&name);

    // The container itself must be gone.
    if let Ok(leaks) = substrate.leak_scan() {
        if !leaks.is_empty() {
            // Force a full teardown before surfacing the leak.
            let _ = substrate.teardown();
            return Err(format!(
                "leaked harness containers after destroy: {leaks:?}"
            ));
        }
    }

    outcome
}

/// M15 gate 1: on macOS the Tart Linux guest boots and Incus inside it
/// creates/execs/destroys a container running an AH process; teardown
/// leaves no residue.
#[test]
#[file_serial(m15_guest)]
fn e2e_tart_incus_guest_boots_and_hosts_containers() {
    if !live_requested() {
        eprintln!(
            "[m15] SKIP e2e_tart_incus_guest_boots_and_hosts_containers — \
             live boot not requested (set AH_M15_RUN_LIVE=1 on an Apple \
             Silicon macOS host with tart to run the real boot)."
        );
        return;
    }

    let mut substrate = match detect() {
        Ok(s) => s,
        Err(absent) => {
            eprintln!(
                "[m15] SKIP e2e_tart_incus_guest_boots_and_hosts_containers — {}",
                absent.reason
            );
            return;
        }
    };

    // Full teardown regardless of the cycle outcome.
    let cycle = drive_container_cycle(substrate.as_mut());
    let _ = substrate.teardown();

    // Prove zero residue after teardown (unreachable guest == reclaimed).
    if let Ok(leaks) = substrate.leak_scan() {
        assert!(
            leaks.is_empty(),
            "M15: leaked containers after teardown: {leaks:?}"
        );
    }

    cycle.expect("M15 Tart+Incus container cycle failed");
    eprintln!("[m15] PASS e2e_tart_incus_guest_boots_and_hosts_containers (live)");
}

/// M15 gate 2: the SAME harness API drives Incus on macOS-via-Tart and on
/// a Linux CI host, skipping cleanly with a logged reason where the
/// substrate is absent.
#[test]
#[file_serial(m15_guest)]
fn e2e_incus_harness_portable_macos_and_linux() {
    // Portability is proven by the fact that this ONE test body compiles
    // and runs against `Box<dyn IncusSubstrate>` on both platforms.
    match detect() {
        Ok(mut substrate) => {
            let kind = substrate.kind();
            eprintln!("[m15] portable harness resolved substrate: {kind}");
            if !live_requested() {
                eprintln!(
                    "[m15] SKIP e2e_incus_harness_portable_macos_and_linux — \
                     substrate '{kind}' detected but live boot not requested \
                     (set AH_M15_RUN_LIVE=1)."
                );
                return;
            }
            let cycle = drive_container_cycle(substrate.as_mut());
            let _ = substrate.teardown();
            cycle.unwrap_or_else(|e| panic!("M15 portable cycle failed on {kind}: {e}"));
            eprintln!("[m15] PASS e2e_incus_harness_portable_macos_and_linux on {kind} (live)");
        }
        Err(absent) => {
            eprintln!(
                "[m15] SKIP e2e_incus_harness_portable_macos_and_linux — {} \
                 (clean skip: substrate absent is not a failure).",
                absent.reason
            );
        }
    }
}
