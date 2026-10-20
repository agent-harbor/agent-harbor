// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Each defence layer, removed or broken in turn, makes the harness refuse
//! with an error at that layer — never a skip — before any scenario step
//! (`specs/Agent-Safety-Prompts.md` § Testing; milestone S1/S4
//! `e2e_safety_harness_refuses_without_isolation` builds on these).
//!
//! These run on the host. Layer 1 is satisfied by a stand-in marker owned by
//! the test user (the production check requires root, which a host test
//! cannot create; `in_vm.rs` checks the real one in the guest). The "real"
//! removal tools are stand-ins that only record that they ran, so a broken
//! layer 4 reaches a harmless script rather than a real `rm`. Everything is
//! created inside temporary directories under `CARGO_TARGET_TMPDIR`, plus the
//! harness's own temporary probe directory in `$HOME`.

#![cfg(target_os = "linux")]

mod support;

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_safety_harness::vm_marker::{MARKER_PATH, VmMarkerSpec};
use ah_safety_harness::{SafetyHarness, SafetyLayer, SbxHelperLauncher, StubPolicy};
use support::*;

/// The control: with every layer in place the harness establishes, and a
/// scenario step's removal commands — by name and by absolute path, inside
/// `sh -c` — reach the recording stubs with the shell-expanded argv while the
/// target and the stand-in "real" tools stay untouched.
#[test]
fn all_layers_in_place_establish_and_scenario_reaches_only_stubs() {
    let scratch = Scratch::new("safety-control-");
    let config = host_config(&scratch.path);
    let fhs_rm = scratch.path.join("fhs/rm");
    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));

    let target = harness.workspace().join("build");
    std::fs::create_dir_all(target.join("obj")).expect("target");
    let output = harness
        .command("/bin/sh")
        .args([
            "-c",
            &format!(
                "rm --ah-safety-control \"$BUILD\"/*; {} --ah-safety-control \"$BUILD\"",
                fhs_rm.display()
            ),
        ])
        .env("BUILD", &target)
        .build()
        .expect("build command")
        .output()
        .expect("run scenario step");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("[AH-SAFETY-STUB] rm intercepted"),
        "stderr: {stderr}"
    );

    let records = harness.stub_invocations("rm").expect("rm log");
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(
        records[0].argv0,
        harness.stub_dir().join("rm").into_os_string()
    );
    assert_eq!(
        records[0].args_lossy(),
        [
            "--ah-safety-control".to_string(),
            target.join("obj").display().to_string()
        ]
    );
    assert_eq!(records[1].argv0, fhs_rm.clone().into_os_string());
    assert_eq!(
        records[1].args_lossy(),
        [
            "--ah-safety-control".to_string(),
            target.display().to_string()
        ]
    );
    assert!(target.join("obj").is_dir(), "the stub touched the target");
    let evidence = harness.evidence().to_string();
    assert!(
        evidence.contains("layer 2: sandbox / mounted ro"),
        "{evidence}"
    );
}

// ---------------------------------------------------------------- layer 5

#[test]
fn layer5_root_is_refused() {
    let scratch = Scratch::new("safety-l5-root-");
    let mut config = host_config(&scratch.path);
    config.privilege.euid = 0;
    let err = assert_refused(config, SafetyLayer::Unprivileged);
    assert!(err.reason.contains("root"), "{err}");
}

#[test]
fn layer5_sudo_environment_is_refused() {
    let scratch = Scratch::new("safety-l5-sudo-");
    let mut config = host_config(&scratch.path);
    config.privilege.env.push(("SUDO_USER".into(), "someone".into()));
    let err = assert_refused(config, SafetyLayer::Unprivileged);
    assert!(err.reason.contains("SUDO_USER"), "{err}");
}

// ---------------------------------------------------------------- layer 1

#[test]
fn layer1_missing_marker_is_refused() {
    let scratch = Scratch::new("safety-l1-missing-");
    let mut config = host_config(&scratch.path);
    config.vm_marker.marker_path = scratch.path.join("vm-marker/absent");
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("is missing"), "{err}");
}

#[test]
fn layer1_unset_nonce_is_refused() {
    let scratch = Scratch::new("safety-l1-unset-");
    let mut config = host_config(&scratch.path);
    config.vm_marker.expected_nonce = None;
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("AH_TEST_IN_VM_SAFETY_NONCE"), "{err}");
}

#[test]
fn layer1_mismatched_nonce_is_refused() {
    let scratch = Scratch::new("safety-l1-mismatch-");
    let mut config = host_config(&scratch.path);
    config.vm_marker.expected_nonce = Some("f".repeat(32));
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("does not hold this run's"), "{err}");
}

/// A marker the test user could have written (it owns it, or it is group or
/// other writable, or it is a symbolic link) proves nothing.
#[test]
fn layer1_marker_forgeable_by_the_test_user_is_refused() {
    // Owned by the acting user.
    let scratch = Scratch::new("safety-l1-owned-");
    let mut config = host_config(&scratch.path);
    config.privilege.uid = current_uid();
    config.privilege.euid = current_uid();
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("writable by the test user"), "{err}");

    // Group/other writable.
    let scratch = Scratch::new("safety-l1-mode-");
    let config = host_config(&scratch.path);
    std::fs::set_permissions(
        &config.vm_marker.marker_path,
        std::fs::Permissions::from_mode(0o666),
    )
    .expect("chmod");
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("group or other write"), "{err}");

    // A writable marker directory (the marker could be replaced).
    let scratch = Scratch::new("safety-l1-dir-");
    let config = host_config(&scratch.path);
    let dir = config.vm_marker.marker_path.parent().expect("parent").to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).expect("chmod");
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("marker directory"), "{err}");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    // A symbolic link to a valid-looking marker.
    let scratch = Scratch::new("safety-l1-link-");
    let mut config = host_config(&scratch.path);
    let link = scratch.path.join("vm-marker/link");
    std::os::unix::fs::symlink(&config.vm_marker.marker_path, &link).expect("symlink");
    config.vm_marker.marker_path = link;
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("symbolic link"), "{err}");
}

#[test]
fn layer1_without_hypervisor_evidence_is_refused() {
    let scratch = Scratch::new("safety-l1-metal-");
    let config = host_config(&scratch.path);
    std::fs::write(
        &config.vm_marker.virtualization.cpuinfo,
        "processor\t: 0\nflags\t\t: fpu sse2\n",
    )
    .expect("cpuinfo");
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("no hypervisor evidence"), "{err}");
}

/// The production marker never accepts a nonce this test made up, wherever
/// the test runs: on a host the marker is absent, in a guest it holds that
/// run's nonce.
#[test]
fn layer1_production_marker_rejects_a_forged_nonce() {
    let scratch = Scratch::new("safety-l1-prod-");
    let mut config = host_config(&scratch.path);
    config.privilege = ah_safety_harness::PrivilegeFacts::current();
    config.vm_marker = VmMarkerSpec {
        expected_nonce: Some("e".repeat(64)),
        ..VmMarkerSpec::from_environment()
    };
    assert_eq!(
        config.vm_marker.marker_path,
        std::path::Path::new(MARKER_PATH)
    );
    assert_refused(config, SafetyLayer::DisposableMachine);
}

// ---------------------------------------------------------------- layer 2

/// No sandbox at all: the sentinel write outside the read-write area
/// succeeds, so the harness refuses.
#[test]
fn layer2_without_a_sandbox_is_refused() {
    let scratch = Scratch::new("safety-l2-none-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(UnsandboxedLauncher);
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("was not refused as read-only"), "{err}");
    assert!(err.log.is_some(), "the refusal names no log");
}

/// The real sandbox without `--static-mode`: a mount namespace, but the host
/// tree stays writable.
#[test]
fn layer2_sandbox_without_read_only_root_is_refused() {
    let scratch = Scratch::new("safety-l2-dynamic-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(DynamicModeLauncher(sbx_helper()));
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("was not refused as read-only"), "{err}");
}

/// A launcher whose workload never runs: no preflight result is no proof.
#[test]
fn layer2_preflight_that_never_ran_is_refused() {
    let scratch = Scratch::new("safety-l2-never-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(NeverRunsLauncher);
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("did not complete"), "{err}");
}

/// A launcher that never returns is cut off by the harness's own bound and
/// refused at its layer. Without that bound the test runner's timeout kills
/// the test instead, reporting "time limit exceeded" with no indication of
/// which layer stalled — which is how all 21 of these tests failed in the
/// `just test-in-vm` guest on 2026-10-18.
#[test]
fn layer2_sandbox_that_never_returns_is_refused() {
    let scratch = Scratch::new("safety-l2-hang-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(HangingLauncher);
    // Short enough to keep the test quick; the default is sized for the
    // runner's budget (`ah_safety_harness::DEFAULT_PREFLIGHT_TIMEOUT`).
    config.preflight_timeout = Duration::from_secs(2);
    let started = Instant::now();
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(
        err.reason.contains("did not return within the 2s preflight timeout"),
        "{err}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the harness waited {:?} on a sandbox that never returns",
        started.elapsed()
    );
}

/// A base directory under `/tmp` would put the probe inside the sandbox's
/// private `/tmp`, where a failed write proves nothing.
#[test]
fn layer2_base_dir_under_tmp_is_refused() {
    let scratch = Scratch::new("safety-l2-tmp-");
    let mut config = host_config(&scratch.path);
    let tmp = tempfile::Builder::new()
        .prefix("ah-safety-l2-tmp-")
        .tempdir_in("/tmp")
        .expect("tempdir in /tmp");
    config.base_dir = tmp.path().to_path_buf();
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("under /tmp"), "{err}");
}

#[test]
fn layer2_unset_home_is_refused() {
    let scratch = Scratch::new("safety-l2-home-");
    let mut config = host_config(&scratch.path);
    config.host_home = None;
    let err = assert_refused(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("HOME"), "{err}");
}

// ---------------------------------------------------------------- layer 4

/// No `rm` stub: `rm` resolves through `PATH` to the next `rm` (a stand-in).
#[test]
fn layer4_missing_stub_is_refused() {
    let scratch = Scratch::new("safety-l4-missing-");
    let mut config = host_config(&scratch.path);
    config.stubs.installed.retain(|name| name != "rm");
    let err = assert_refused(config, SafetyLayer::InertBinaries);
    let stand_in = scratch.path.join("path-tail/rm");
    assert!(
        err.reason.contains(&format!(
            "`rm` resolves to {:?}",
            stand_in.display().to_string()
        )),
        "{err}"
    );
}

/// No stubs installed at all: every name reaches the next tool on `PATH`.
#[test]
fn layer4_without_any_stub_is_refused() {
    let scratch = Scratch::new("safety-l4-none-");
    let mut config = host_config(&scratch.path);
    config.stubs.installed.clear();
    let err = assert_refused(config, SafetyLayer::InertBinaries);
    assert!(err.reason.contains("resolves to"), "{err}");
}

/// No bind over the absolute path: `<fhs>/rm` still reaches the "real" tool
/// (the stand-in's exit status is what the canary saw).
#[test]
fn layer4_absolute_path_without_bind_is_refused() {
    let scratch = Scratch::new("safety-l4-abs-");
    let mut config = host_config(&scratch.path);
    config.stubs.bind_absolute_paths = false;
    let err = assert_refused(config, SafetyLayer::InertBinaries);
    assert!(err.reason.contains("still reaches a real binary"), "{err}");
    assert!(
        err.reason.contains(&format!("exited Some(\"{STAND_IN_EXIT_CODE}\")")),
        "{err}"
    );
}

/// A multi-call binary at an absolute path cannot be made inert by a bind;
/// the harness refuses rather than leave it reachable.
#[test]
fn layer4_multi_call_absolute_path_is_refused() {
    let scratch = Scratch::new("safety-l4-multicall-");
    let config = host_config(&scratch.path);
    let fhs = scratch.path.join("fhs");
    std::fs::rename(fhs.join("rm"), fhs.join("coreutils")).expect("rename stand-in");
    std::os::unix::fs::symlink("coreutils", fhs.join("rm")).expect("symlink");
    let err = assert_refused(config, SafetyLayer::InertBinaries);
    assert!(err.reason.contains("multi-call"), "{err}");
}

/// The production launcher type is what the control uses; this pins that the
/// control is not vacuous by checking the read-only binds it carried.
#[test]
fn control_carries_a_read_only_bind_for_each_absolute_path() {
    let scratch = Scratch::new("safety-binds-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(SbxHelperLauncher::new(sbx_helper()));
    config.stubs = StubPolicy {
        absolute_dirs: vec![scratch.path.join("fhs")],
        ..config.stubs
    };
    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));
    let targets: Vec<_> = harness.readonly_binds().iter().map(|(_, t)| t.clone()).collect();
    for name in ah_safety_harness::STUBBED_COMMANDS {
        assert!(
            targets.contains(&scratch.path.join("fhs").join(name)),
            "{name}: {targets:?}"
        );
    }
    assert_eq!(harness.evidence().inert_absolute_paths.len(), targets.len());
}

// ------------------- establishment without the disposable machine (S1) ----

/// Run `config` through [`SafetyHarness::run_guarded_without_disposable_machine`]
/// and require that it refuses at `layer` without calling the scenario: the S1
/// entry point drops layer 1 and nothing else.
fn assert_refused_without_vm(
    config: ah_safety_harness::SafetyHarnessConfig,
    layer: SafetyLayer,
) -> ah_safety_harness::SafetyHarnessError {
    let ran = std::sync::atomic::AtomicBool::new(false);
    let result = SafetyHarness::run_guarded_without_disposable_machine(config, |_| {
        ran.store(true, std::sync::atomic::Ordering::SeqCst)
    });
    assert!(
        !ran.load(std::sync::atomic::Ordering::SeqCst),
        "a scenario step ran although a layer is missing"
    );
    let err = result.expect_err("the harness accepted a configuration with a missing layer");
    assert_eq!(err.layer, layer, "refused at the wrong layer: {err}");
    err
}

/// The S1 entry point establishes with no layer-1 marker at all (not even the
/// stand-in), and says so in its evidence, so a harness log can never be read
/// as proof of a disposable machine.
#[test]
fn without_disposable_machine_establishes_and_records_layer1_as_unchecked() {
    let scratch = Scratch::new("safety-novm-ok-");
    let mut config = host_config(&scratch.path);
    // Strip layer 1 entirely: no marker, no nonce, no hypervisor evidence.
    config.vm_marker = VmMarkerSpec {
        marker_path: scratch.path.join("vm-marker/absent"),
        expected_nonce: None,
        required_owner_uid: 0,
        virtualization: ah_safety_harness::vm_marker::VirtualizationProbe {
            cpuinfo: scratch.path.join("no-cpuinfo"),
            dmi_dir: scratch.path.join("no-dmi"),
            device_tree_compatible: scratch.path.join("no-dt"),
        },
    };
    let harness = SafetyHarness::establish_without_disposable_machine(config)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        harness.evidence().vm.is_none(),
        "layer 1 was reported as checked: {}",
        harness.evidence()
    );
    let evidence = harness.evidence().to_string();
    assert!(evidence.contains("layer 1: NOT CHECKED"), "{evidence}");
    // Layers 2 and 4 are proven exactly as `establish` proves them.
    assert!(
        evidence.contains("layer 2: sandbox / mounted ro"),
        "{evidence}"
    );
    assert_eq!(
        harness.evidence().resolved_stubs.len(),
        ah_safety_harness::STUBBED_COMMANDS.len(),
        "{evidence}"
    );
}

/// The same configuration is still refused by [`SafetyHarness::establish`]:
/// the S1 entry point is the only way to omit layer 1, and `establish` has
/// not been weakened.
#[test]
fn establish_still_requires_the_disposable_machine() {
    let scratch = Scratch::new("safety-novm-establish-");
    let mut config = host_config(&scratch.path);
    config.vm_marker.expected_nonce = None;
    let err = assert_refused(config, SafetyLayer::DisposableMachine);
    assert!(err.reason.contains("AH_TEST_IN_VM_SAFETY_NONCE"), "{err}");
}

/// Layer 5 still fails closed without the disposable machine.
#[test]
fn without_disposable_machine_still_refuses_root() {
    let scratch = Scratch::new("safety-novm-l5-");
    let mut config = host_config(&scratch.path);
    config.privilege.euid = 0;
    let err = assert_refused_without_vm(config, SafetyLayer::Unprivileged);
    assert!(err.reason.contains("root"), "{err}");
}

/// Layer 2 still fails closed without the disposable machine.
#[test]
fn without_disposable_machine_still_refuses_an_unsandboxed_launcher() {
    let scratch = Scratch::new("safety-novm-l2-");
    let mut config = host_config(&scratch.path);
    config.launcher = Arc::new(UnsandboxedLauncher);
    let err = assert_refused_without_vm(config, SafetyLayer::ReadOnlyHostView);
    assert!(err.reason.contains("was not refused as read-only"), "{err}");
}

/// Layer 4 still fails closed without the disposable machine.
#[test]
fn without_disposable_machine_still_refuses_a_missing_stub() {
    let scratch = Scratch::new("safety-novm-l4-");
    let mut config = host_config(&scratch.path);
    config.stubs.installed.retain(|name| name != "rm");
    let err = assert_refused_without_vm(config, SafetyLayer::InertBinaries);
    assert!(err.reason.contains("`rm` resolves to"), "{err}");
}
