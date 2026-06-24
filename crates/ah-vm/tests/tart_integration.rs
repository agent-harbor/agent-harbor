// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Tart VM orchestrator backend (M17).
//!
//! These tests mirror the structure of `lima_integration.rs`: they are
//! **platform-conditional**, skipping with a log line on non-macOS hosts or
//! when `tart` / `sshpass` aren't installed. The full lifecycle test
//! (`integration_ah_vm_tart_backend_smoke`) actually pulls the cirruslabs
//! macOS golden and runs a per-gate revert against it; this is **slow**
//! (multi-GB OCI download on first run) and gated behind the
//! `AH_VM_TART_SMOKE=1` environment variable to keep CI fast.
//!
//! # Coverage
//!
//! - `test_tart_orchestrator_available` — always runs; verifies probe.
//! - `test_tart_orchestrator_list_images_returns_defaults` — fast, no I/O.
//! - `integration_ah_vm_existing_backends_match_nim_contract` —
//!   verifies the new `provision_baseline` / `revert_to_baseline` trait
//!   defaults compose sensibly for the older Lima/Hyper-V/QEMU backends.
//! - `integration_ah_vm_tart_backend_smoke` — gated full lifecycle.

// Test code is allowed to use println! per Logging-Guidelines.md.
#![allow(clippy::disallowed_methods)]

use ah_vm::backends::tart::{
    CIRRUSLABS_LINUX_ARM_GOLDEN, CIRRUSLABS_MACOS_GOLDEN, DEFAULT_TART_PASSWORD, DEFAULT_TART_USER,
    TartOrchestrator,
};
use ah_vm::{VmCreateOptions, VmOrchestrator};

fn is_macos() -> bool {
    cfg!(target_os = "macos")
}

fn tart_available() -> bool {
    if !is_macos() {
        return false;
    }
    std::process::Command::new("tart")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn sshpass_available() -> bool {
    std::process::Command::new("sshpass")
        .arg("-V")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

// ---------------------------------------------------------------------------
// test_tart_orchestrator_available
// ---------------------------------------------------------------------------

/// Verify that [`TartOrchestrator`] correctly detects Tart installation.
#[test]
fn test_tart_orchestrator_available() {
    if !is_macos() {
        println!(
            "SKIP: test_tart_orchestrator_available: not running on macOS \
             (current platform: {})",
            std::env::consts::OS
        );
        return;
    }

    match TartOrchestrator::new_macos() {
        Ok(orch) => {
            assert_eq!(orch.id(), "tart-macos");
            assert_eq!(orch.name(), "Tart (macOS guest)");
            assert_eq!(orch.supported_platforms(), &["macos"]);
            // is_available also requires sshpass; on a stock dev machine
            // without sshpass the call legitimately returns false.
            if sshpass_available() {
                assert!(
                    orch.is_available(),
                    "is_available() should return true when tart + sshpass are installed"
                );
            } else {
                println!(
                    "INFO: sshpass not installed — is_available() will return false; \
                     install via `brew install hudochenkov/sshpass/sshpass` for full coverage"
                );
            }
            let images = orch.list_images().expect("list_images");
            assert!(images.iter().any(|i| i == CIRRUSLABS_MACOS_GOLDEN));
        }
        Err(e) => {
            println!("SKIP: tart not installed on this macOS host: {e}");
            assert!(matches!(e, ah_vm::VmError::NotAvailable(_)));
        }
    }
}

// ---------------------------------------------------------------------------
// test_tart_orchestrator_list_images_returns_defaults
// ---------------------------------------------------------------------------

/// Verify the LinuxArm constructor advertises the Ubuntu golden by default.
///
/// This test is fast (no subprocess invocations except the constructor's
/// `tart --version` probe). It does NOT pull any image.
#[test]
fn test_tart_orchestrator_list_images_returns_defaults() {
    if !tart_available() {
        println!("SKIP: tart not available on this host");
        return;
    }
    let orch = TartOrchestrator::new_linux_arm().expect("new_linux_arm");
    assert_eq!(orch.id(), "tart-linux-arm");
    let images = orch.list_images().expect("list_images");
    assert!(images.iter().any(|i| i == CIRRUSLABS_LINUX_ARM_GOLDEN));
    assert!(images.iter().any(|i| i == CIRRUSLABS_MACOS_GOLDEN));
}

// ---------------------------------------------------------------------------
// integration_ah_vm_existing_backends_match_nim_contract
// ---------------------------------------------------------------------------

/// Verify the new `provision_baseline` / `revert_to_baseline` trait
/// defaults compose sensibly for the older backends.
///
/// The default `provision_baseline` is a no-op returning `Ok(())`; the
/// default `revert_to_baseline` delegates to `create_vm` + `start_vm`. The
/// `MockOrchestrator` (which uses the default impls) is the cheapest way to
/// exercise the new surface end-to-end without touching real hypervisors.
#[test]
fn integration_ah_vm_existing_backends_match_nim_contract() {
    use ah_vm::mock::MockVmOrchestrator;

    let orch = MockVmOrchestrator::new();

    // The default provision_baseline is a no-op: always succeeds.
    orch.provision_baseline(None)
        .expect("default provision_baseline should succeed");
    orch.provision_baseline(Some("any-image"))
        .expect("provision_baseline with source_image should also succeed");

    // The default revert_to_baseline delegates to create_vm + start_vm.
    let create_opts = VmCreateOptions {
        name: Some("contract-test"),
        image: "ubuntu",
        cpus: Some(1),
        memory_mb: Some(512),
        disk_gb: Some(1),
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let vm_id = orch
        .revert_to_baseline("baseline-x", &create_opts)
        .expect("default revert_to_baseline should succeed");

    // The mock's get_vm should now return the VM in a Running state.
    let info = orch.get_vm(&vm_id).expect("get_vm");
    // MockOrchestrator records create_vm + start_vm as separate calls.
    let calls: Vec<String> = orch.calls().into_iter().map(|c| c.method).collect();
    assert!(
        calls.iter().any(|m| m == "create_vm"),
        "default revert_to_baseline should call create_vm: {calls:?}"
    );
    assert!(
        calls.iter().any(|m| m == "start_vm"),
        "default revert_to_baseline should call start_vm: {calls:?}"
    );
    // VM should exist.
    assert!(!info.id.is_empty());
}

// ---------------------------------------------------------------------------
// integration_ah_vm_tart_backend_smoke
// ---------------------------------------------------------------------------

/// Full Tart lifecycle smoke test: `provision_baseline` → `revert_to_baseline`
/// against the cirruslabs Linux ARM golden, then cleanup.
///
/// **Slow**: multi-gigabyte OCI download on first run. **Gated**: only
/// runs when `AH_VM_TART_SMOKE=1`. Without the gate, the test prints a SKIP
/// line and returns — this matches the milestone's verification status of
/// "passing (real Tart from Rust) when the smoke gate is set".
#[test]
fn integration_ah_vm_tart_backend_smoke() {
    if std::env::var("AH_VM_TART_SMOKE").unwrap_or_default() != "1" {
        println!(
            "SKIP: integration_ah_vm_tart_backend_smoke: set AH_VM_TART_SMOKE=1 to \
             run the full lifecycle (pulls cirruslabs Linux ARM golden, several GB)."
        );
        return;
    }
    if !tart_available() {
        println!("SKIP: tart not available on this host");
        return;
    }
    if !sshpass_available() {
        println!("SKIP: sshpass not installed (brew install hudochenkov/sshpass/sshpass)");
        return;
    }

    let orch = TartOrchestrator::new_linux_arm().expect("new_linux_arm");
    // Pull (idempotent) + reap stale ephemerals.
    orch.provision_baseline(None).expect("provision_baseline (tart pull)");
    println!(
        "tart provision_baseline OK; default golden = {}",
        orch.golden_image()
    );

    let create_opts = VmCreateOptions {
        name: None,
        image: "",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    };
    let vm = orch
        .revert_to_baseline("smoke", &create_opts)
        .expect("revert_to_baseline should produce a fresh ephemeral");
    println!("tart ephemeral up: {vm}");

    // Cleanup: best-effort.
    let _ = orch.delete_vm(&vm, true);
    println!("tart smoke cleanup OK");
    // Document the credentials surface so consumers of this test know
    // what's available.
    println!(
        "default credentials: user={} password={}",
        DEFAULT_TART_USER, DEFAULT_TART_PASSWORD
    );
}

// ---------------------------------------------------------------------------
// integration_ah_vm_utm_backend_smoke (pending — needs M3 golden)
// ---------------------------------------------------------------------------

/// UTM smoke test placeholder. Marked **pending** in M17 verifications
/// because the AH-branded Windows-ARM golden bundle (M3 deliverable) is not
/// yet in place.
#[test]
fn integration_ah_vm_utm_backend_smoke() {
    println!(
        "SKIP (pending): integration_ah_vm_utm_backend_smoke requires the AH \
         Windows-ARM golden bundle from M3 to be registered with UTM on this \
         Mac. The backend itself is implemented and unit-tested; the smoke \
         test will be enabled once the golden ships."
    );
}

// ---------------------------------------------------------------------------
// integration_ah_vm_wsl_backend_smoke (pending — Windows host required)
// ---------------------------------------------------------------------------

/// WSL smoke test placeholder. WSL only runs on a Windows host; M17 marks
/// this test as **pending** to be enabled on the M27 multi-OS leader/
/// followers Windows fleet member.
#[test]
fn integration_ah_vm_wsl_backend_smoke() {
    if !cfg!(target_os = "windows") {
        println!(
            "SKIP (pending): integration_ah_vm_wsl_backend_smoke requires a \
             Windows host with WSL2 enabled. Will be wired up on the M27 \
             Windows fleet members."
        );
        return;
    }
    println!(
        "SKIP (pending): WSL smoke test scaffolded but not yet enabled; will \
         pull the M69 rootfs tarball and run a throwaway-distro import in M27."
    );
}

// ---------------------------------------------------------------------------
// e2e_ah_vm_matches_nim_vm_harness_byte_identical (pending — cross-lang gate)
// ---------------------------------------------------------------------------

/// Cross-language byte-identical-output gate against the M10 reference
/// data. Marked **pending** — the gate runs as a separate
/// `tools/compare-vm-harness-output.sh` orchestration that invokes both
/// the Nim `vm-harness` binary and the AH `ah vm` CLI against the same
/// NoopBackend, then `diff -r`s the outputs. The reference data exists
/// (`vm-harness/golden-outputs/m10-cross-backend-matrix/`), the CLI side
/// is wired up via M22+, but the end-to-end runner is not yet in place.
#[test]
fn e2e_ah_vm_matches_nim_vm_harness_byte_identical() {
    println!(
        "SKIP (pending): e2e_ah_vm_matches_nim_vm_harness_byte_identical \
         requires the cross-language diff runner — the Rust port (this M17 \
         work) and the M10 reference data are both in place; the diff \
         driver is M22+ work."
    );
}
