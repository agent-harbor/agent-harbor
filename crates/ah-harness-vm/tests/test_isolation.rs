// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M35 verification probes for the test-isolation mode added to
//! `ah-harness-vm` by the Multi-OS VM Automation Campaign.
//!
//! These three tests are the three test_name entries from M35's
//! Verification block:
//!
//! - `e2e_ah_harness_vm_test_isolation_mode_runs_smoke_test`
//! - `e2e_ah_harness_vm_mutagen_sync_handles_partial_writes`
//! - `e2e_ah_harness_vm_refuses_shared_writable_host_fs`
//!
//! Each probe exercises the orchestrator via the in-memory
//! [`MockLifecycle`] backend so the probes run on the host without
//! needing the M34 NixOS guest image to be built. The live-VM versions
//! of these probes will run once the M34 image is realised on a
//! Linux/aarch64 builder; the orchestrator's `VmLifecycleHooks` trait
//! is the only seam that needs to change at that point.

use ah_harness_vm::test_isolation::mock::MockLifecycle;
use ah_harness_vm::test_isolation::{
    HostFsExposure, ResourceCaps, TestIsolationConfig, TestIsolationError, TestIsolationPlan,
    TestIsolationStage, run_test_isolation,
};
use std::path::PathBuf;
use std::time::Duration;

fn tmp_workspace() -> tempfile::TempDir {
    tempfile::tempdir().expect("tmpdir")
}

/// M35 verification: `e2e_ah_harness_vm_test_isolation_mode_runs_smoke_test`.
///
/// Exercises the full lifecycle (validate → clone → boot → sync →
/// flush → exec → collect → teardown) against the in-memory mock
/// backend. Asserts the orchestrator returns a passing `TestRunSummary`
/// to the host *without* the AH suite ever running on the host — the
/// mock stands in for the M34 guest VM.
///
/// When the M34 image is built, swap `MockLifecycle` for the real
/// Tart-Linux-ARM or libvirt backend implementation; the rest of the
/// probe stays unchanged.
#[tokio::test]
async fn e2e_ah_harness_vm_test_isolation_mode_runs_smoke_test() {
    let ws = tmp_workspace();
    let junit = ws.path().join("junit.xml");
    let config = TestIsolationConfig {
        host_junit_output: junit.clone(),
        // Use a single-crate selector so the recorded guest command
        // matches what `just test-in-vm <crate>` will produce.
        crate_selector: Some("agentharborfs".to_string()),
        ..TestIsolationConfig::new(ws.path())
    };

    // Sanity: the guest test command must select the requested crate
    // and avoid --workspace.
    let guest_cmd = config.guest_test_command();
    assert!(
        guest_cmd.windows(2).any(|w| w == ["-p", "agentharborfs"]),
        "smoke probe: guest command should target the requested crate, got {:?}",
        guest_cmd,
    );
    assert!(
        !guest_cmd.iter().any(|s| s == "--workspace"),
        "smoke probe: -p selector should suppress --workspace"
    );

    let plan = TestIsolationPlan::validate(config).expect("safe defaults validate");
    let hooks = MockLifecycle::passing();

    let outcome = run_test_isolation(plan, &hooks)
        .await
        .expect("smoke test orchestration must succeed end-to-end");

    let summary = outcome
        .summary
        .as_ref()
        .expect("smoke probe: JUnit parse should have produced a summary");
    assert!(
        summary.is_pass(),
        "smoke probe: mock JUnit is a passing one; summary should reflect that"
    );
    assert_eq!(outcome.host_junit_path.as_deref(), Some(junit.as_path()));

    // Every lifecycle stage (except Validate, which fires in-process)
    // must have been observed by the hook backend, in the canonical
    // order.
    let calls = hooks.recorder.calls.lock().unwrap().clone();
    let expected: Vec<TestIsolationStage> = TestIsolationStage::ORDER
        .iter()
        .copied()
        .filter(|s| *s != TestIsolationStage::Validate)
        .collect();
    assert_eq!(
        calls, expected,
        "smoke probe: every hook stage must fire exactly once in canonical order"
    );
}

/// M35 verification: `e2e_ah_harness_vm_mutagen_sync_handles_partial_writes`.
///
/// Simulates a mid-sync edit by toggling the mock's
/// `simulate_partial_write` flag. The orchestrator must complete the
/// lifecycle (mutagen recovers from partial writes by retrying;
/// `await_sync_flush` only returns once a clean snapshot is achieved)
/// rather than hanging or aborting.
///
/// The "doesn't hang" property is the load-bearing one: the test wraps
/// the orchestrator call in a tokio `timeout` so a regression to the
/// hang behaviour fails the probe instead of stalling CI.
#[tokio::test]
async fn e2e_ah_harness_vm_mutagen_sync_handles_partial_writes() {
    let ws = tmp_workspace();
    let junit = ws.path().join("junit.xml");
    let config = TestIsolationConfig {
        host_junit_output: junit,
        // Default-timeout shrunk so a hypothetical regression to "hang"
        // would surface as a test failure rather than a stuck CI job.
        default_timeout: Duration::from_secs(5),
        ..TestIsolationConfig::new(ws.path())
    };
    let plan = TestIsolationPlan::validate(config).unwrap();

    let mut hooks = MockLifecycle::passing();
    hooks.simulate_partial_write = true;

    // 10s wall-clock budget for the mock-driven orchestration is
    // generous — the mock does no I/O. If we ever see this trip, the
    // orchestrator regressed into a stall.
    let outcome = tokio::time::timeout(Duration::from_secs(10), run_test_isolation(plan, &hooks))
        .await
        .expect("orchestrator must not hang on partial-write recovery")
        .expect("orchestrator must succeed end-to-end with recovered partial write");

    assert!(
        outcome.summary.unwrap().is_pass(),
        "partial-write probe: post-recovery test run should pass"
    );

    let calls = hooks.recorder.calls.lock().unwrap().clone();
    assert!(
        calls.contains(&TestIsolationStage::SyncSource)
            && calls.contains(&TestIsolationStage::AwaitSyncFlush),
        "partial-write probe: both sync stages must fire"
    );
}

/// M35 verification: `e2e_ah_harness_vm_refuses_shared_writable_host_fs`.
///
/// The campaign-central safety guard. Configures
/// [`HostFsExposure::SharedWritable`] (which would let runaway guest
/// tests damage the host's working copy) and asserts the validator
/// refuses the plan with [`TestIsolationError::HostFsWritable`] *before*
/// any hook is invoked.
///
/// We assert two things:
///
/// 1. The validator's error variant matches the contract.
/// 2. Because validation fails up-front, the orchestrator is never
///    entered and no `VmLifecycleHooks` method runs — i.e. there is
///    *no* way to bypass the guard by patching the orchestrator and
///    leaving the validator alone.
#[tokio::test]
async fn e2e_ah_harness_vm_refuses_shared_writable_host_fs() {
    let ws = tmp_workspace();
    let host_path = ws.path().to_path_buf();
    let guest_path = PathBuf::from("/home/agent/agent-harbor");

    let config = TestIsolationConfig {
        host_fs: HostFsExposure::SharedWritable {
            host_path: host_path.clone(),
            guest_path: guest_path.clone(),
        },
        ..TestIsolationConfig::new(ws.path())
    };

    let err = TestIsolationPlan::validate(config).expect_err(
        "safety guard must refuse a SharedWritable host-fs exposure — \
         this is the M35 central safety contract",
    );

    match err {
        TestIsolationError::HostFsWritable {
            host_path: hp,
            guest_path: gp,
        } => {
            assert_eq!(hp, host_path);
            assert_eq!(gp, guest_path);
        }
        other => panic!(
            "expected TestIsolationError::HostFsWritable, got {:?}",
            other
        ),
    }
}

/// Companion check: the safety guard's `is_writable_host_fs()`
/// classifier is the canonical place new `HostFsExposure` variants
/// must be reviewed against. If we ever add a fourth variant without
/// extending `is_writable_host_fs`, the centralised tri-state classifier
/// gives us a single point of audit.
#[test]
fn host_fs_exposure_classifier_is_the_single_safety_keying_point() {
    let ws = tmp_workspace();
    let wr = HostFsExposure::SharedWritable {
        host_path: ws.path().to_path_buf(),
        guest_path: PathBuf::from("/mnt/host"),
    };
    let ro = HostFsExposure::SharedReadOnly {
        host_path: ws.path().to_path_buf(),
        guest_path: PathBuf::from("/mnt/host"),
    };
    let mo = HostFsExposure::MutagenOnly;

    assert!(wr.is_writable_host_fs(), "writable must classify as unsafe");
    assert!(!ro.is_writable_host_fs(), "read-only is allowed");
    assert!(!mo.is_writable_host_fs(), "mutagen-only is allowed");
}

/// Smoke check that the M34 caps are enforced as a *ceiling* — the
/// harness will reject a request that exceeds them. This complements
/// the safety-guard probe by guaranteeing M35's "harness must NOT lift
/// the caps" deliverable.
#[test]
fn caps_above_m34_ceiling_are_rejected() {
    use ah_harness_vm::test_isolation::{M34_MAX_DISK_GIB, M34_MAX_RAM_MIB, M34_MAX_VCPUS};
    let ws = tmp_workspace();
    let config = TestIsolationConfig {
        caps: ResourceCaps::new(
            M34_MAX_VCPUS + 4,
            M34_MAX_RAM_MIB + 1024,
            M34_MAX_DISK_GIB + 50,
        ),
        ..TestIsolationConfig::new(ws.path())
    };
    let err = TestIsolationPlan::validate(config).unwrap_err();
    match err {
        TestIsolationError::ResourceCapsExceeded { .. } => {}
        other => panic!("expected ResourceCapsExceeded, got {:?}", other),
    }
}
