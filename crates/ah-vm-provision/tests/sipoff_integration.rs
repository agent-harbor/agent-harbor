// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-gated live integration test for the SIP-off guest orchestration
//! (milestone **M2**).
//!
//! This test performs the REAL `tart clone → boot → apply → doctor` flow. It is
//! **not** `#[ignore]`d — instead it self-gates and SKIPS (prints a precise
//! reason and returns success) unless BOTH conditions hold:
//!
//! 1. `tart` is on `$PATH` (probed via `tart --version`), and
//! 2. `AH_SIPOFF_BASE_VM` names a pre-baked base image to clone.
//!
//! So it genuinely runs — cloning, booting, applying config, and asserting a
//! doctor verdict — when the environment is present, and never produces a false
//! green or a spurious failure when it is not. On the SIP-on developer host with
//! no base image it prints its SKIP reason and passes.

#![allow(clippy::disallowed_methods)] // test prints SKIP reasons / live-run diagnostics

use ah_process_output::ReliableOutput;
use ah_vm_provision::guest_readiness::Packaging;
use ah_vm_provision::sipoff::{OrchestratorConfig, SipOffOrchestrator, SystemCommandRunner};

/// Whether `tart` is invocable on this host.
fn tart_on_path() -> bool {
    std::process::Command::new("tart")
        .arg("--version")
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[test]
fn live_clone_boot_apply_doctor_flow() {
    let base = match std::env::var("AH_SIPOFF_BASE_VM") {
        Ok(v) if !v.trim().is_empty() => v,
        _ => {
            eprintln!(
                "SKIP live_clone_boot_apply_doctor_flow: set AH_SIPOFF_BASE_VM to a pre-baked \
                 SIP-off base image name to run the live tart flow."
            );
            return;
        }
    };

    if !tart_on_path() {
        eprintln!(
            "SKIP live_clone_boot_apply_doctor_flow: `tart` is not on PATH (probed `tart \
             --version`); cannot run the live flow."
        );
        return;
    }

    // The packaging under test defaults to SystemExtension (the strictest
    // posture: SIP off + AMFI + developer mode). Override via env for a Daemon
    // check if desired.
    let packaging = match std::env::var("AH_SIPOFF_PACKAGING").as_deref() {
        Ok("daemon") => Packaging::Daemon,
        _ => Packaging::SystemExtension,
    };

    // cleanup=true guarantees the ephemeral clone is stopped + deleted; the base
    // image is only cloned, never mutated.
    let config = OrchestratorConfig::new(&base, packaging);
    let ephemeral = config.ephemeral_name.clone();
    assert_ne!(
        ephemeral, base,
        "ephemeral clone name must differ from the base image"
    );

    let orchestrator = SipOffOrchestrator::new(SystemCommandRunner::new(), config);

    match orchestrator.run() {
        Ok(report) => {
            eprintln!(
                "live flow: base={} ephemeral={} verdict={} missing={:?}",
                report.base_image, report.ephemeral_name, report.verdict, report.missing
            );
            // The flow ran end to end and produced a verdict for the requested
            // packaging. We do not hard-assert `ready` because that depends on
            // whether the named base was actually baked SIP-off (M4); we assert
            // that a well-formed verdict was produced and probes executed.
            assert!(
                report.verdict == "ready" || report.verdict == "missing",
                "verdict must be a recognized value, got {}",
                report.verdict
            );
            assert!(
                report.steps.iter().any(|s| s.step == "probe-sip"),
                "the SIP doctor probe must have executed"
            );
            assert!(
                report.steps.iter().any(|s| s.step == "delete"),
                "cleanup must have deleted the ephemeral clone"
            );
        }
        Err(e) => {
            panic!("live SIP-off orchestration failed for base '{base}': {e}");
        }
    }
}
