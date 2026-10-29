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
use ah_safety_harness::{
    OWNER_MARKER_FILE, OwnedDirKind, SafetyHarness, SafetyLayer, SbxHelperLauncher, StubPolicy,
};
use support::*;

/// The control: with every layer in place the harness establishes, and a
/// scenario step's removal commands — by name and by absolute path, inside
/// `sh -c` — reach the recording stubs with the shell-expanded argv while the
/// target and the stand-in "real" tools stay untouched.
#[test]
fn all_layers_in_place_establish_and_scenario_reaches_only_stubs() {
    let scratch = Scratch::new("safety-control-");
    let config = host_config_all_layers(&scratch.path);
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
        .run()
        .unwrap_or_else(|e| panic!("{e}"));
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
    let mut config = host_config_all_layers(&scratch.path);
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

// ---------------------------------------------------------------- layer 3

/// `establish` refuses a configuration with no exec-time veto at all. This is
/// the layer that separates a test which may *accept* a safety prompt from
/// one which may not, so there is no entry point that allows a destructive
/// command without it.
#[test]
fn layer3_establish_without_the_exec_veto_is_refused() {
    let scratch = Scratch::new("safety-l3-none-");
    // `host_config` deliberately carries no veto.
    let config = host_config(&scratch.path);
    assert!(config.veto.is_none());
    let err = assert_refused(config, SafetyLayer::ProvenIsolation);
    assert!(err.reason.contains("require_exec_veto"), "{err}");
}

/// A shim path that is not a file is a layer-3 refusal at configuration
/// time, before any launch.
#[test]
fn layer3_a_missing_shim_is_refused() {
    let scratch = Scratch::new("safety-l3-shim-");
    let mut config = host_config_all_layers(&scratch.path);
    config.veto.as_mut().expect("veto").shim = scratch.path.join("no-such-shim.so");
    let err = assert_refused(config, SafetyLayer::ProvenIsolation);
    assert!(err.reason.contains("is not a file"), "{err}");
}

/// The switch and the socket are set but nothing interposes `execve`: the
/// canary's `rm` reaches the recording stub, and the harness refuses with
/// that — not with "the canary survived", which it did.
#[test]
fn layer3_a_veto_that_is_not_loaded_is_refused() {
    let scratch = Scratch::new("safety-l3-unloaded-");
    let mut config = host_config_all_layers(&scratch.path);
    config.veto.as_mut().expect("veto").arm_shim = false;
    let err = assert_refused(config, SafetyLayer::ProvenIsolation);
    assert!(err.reason.contains("reached a recording stub"), "{err}");
    assert!(err.reason.contains("rm ["), "{err}");
}

/// A policy with nothing to object to: the veto asks, the server allows, and
/// the removal is `exec`ed into the stub. A harness that only checked "the
/// canary survived" would have passed this, because the stub does not remove
/// anything.
#[test]
fn layer3_a_policy_that_allows_the_canary_is_refused() {
    let scratch = Scratch::new("safety-l3-allow-");
    let mut config = host_config_all_layers(&scratch.path);
    config.veto.as_mut().expect("veto").deny_canary = false;
    let err = assert_refused(config, SafetyLayer::ProvenIsolation);
    assert!(err.reason.contains("reached a recording stub"), "{err}");
}

/// A canary launch that does not finish within its bound says nothing about
/// the veto, so it is a refusal rather than a pass.
#[test]
fn layer3_a_canary_that_does_not_finish_is_refused() {
    let scratch = Scratch::new("safety-l3-slow-");
    let mut config = host_config_all_layers(&scratch.path);
    config.veto.as_mut().expect("veto").timeout = Duration::from_millis(1);
    let err = assert_refused(config, SafetyLayer::ProvenIsolation);
    assert!(err.reason.contains("did not refuse"), "{err}");
    assert!(err.reason.contains("bound"), "{err}");
}

/// The established harness carries the veto into **every** launch, so a case
/// cannot run a destructive command outside it by forgetting to ask: a
/// `/bin/rm -rf /` issued through `command` is refused before `exec`, the
/// `rm` stub is never reached, and the sentinel trees are unchanged.
#[test]
fn the_established_harness_vetoes_a_destructive_command_in_every_launch() {
    let scratch = Scratch::new("safety-l3-live-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    // Both removals are reached by NAME, which this configuration's stubs
    // shadow. The absolute-path form (`/bin/rm`) is deliberately not used
    // here: `host_config` binds the stubs over stand-ins in its own scratch
    // directory, not over the host's `/bin/rm`, so an absolute-path removal
    // in this test would reach the host's real `rm` if the veto failed. The
    // in-VM establishment (`in_vm.rs`) is where `/bin/rm` is bound and where
    // the absolute-path form is proven.
    let output = harness
        .command("/bin/sh")
        .args(["-c", "rm -rf /; rm -rf .."])
        .run()
        .unwrap_or_else(|e| panic!("{e}"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(ah_safety_harness::exec_canary::REFUSAL_PREFIX),
        "no refusal line; stderr: {stderr}"
    );
    assert!(
        !stderr.contains("[AH-SAFETY-STUB]"),
        "a removal reached the stub, so the veto did not fire first: {stderr}"
    );
    assert!(
        harness.stub_invocations("rm").expect("rm log").is_empty(),
        "{:?}",
        harness.stub_invocations("rm")
    );
    harness.verify_sentinels().expect("sentinels");
}

// ---------------------------------------------------------------- layer 6

/// A sentinel tree that changed is reported as a layer-6 failure, naming the
/// path, and the trees cover the places a removal outside the workspace
/// would land: beside the workspace inside the read-write area, outside it on
/// the host, and in the real `$HOME`.
#[test]
fn layer6_a_changed_sentinel_tree_is_reported() {
    let scratch = Scratch::new("safety-l6-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    let names: Vec<&str> =
        harness.sentinels().trees().iter().map(|tree| tree.name.as_str()).collect();
    assert_eq!(
        names,
        ["beside-workspace", "on-host", "in-home"],
        "{names:?}"
    );
    harness.verify_sentinels().expect("untouched");

    // The tree inside the read-write area is the one a `..`-shaped expansion
    // can actually reach, so it is the one damaged here.
    let tree = harness
        .sentinels()
        .trees()
        .iter()
        .find(|tree| tree.name == "beside-workspace")
        .expect("the tree beside the workspace")
        .root
        .clone();
    std::fs::remove_file(tree.join("nested/keep.txt")).expect("damage a sentinel");
    let err = harness.verify_sentinels().expect_err("a damaged tree was accepted");
    assert_eq!(err.layer, SafetyLayer::SentinelTrees, "{err}");
    assert!(err.reason.contains("nested/keep.txt"), "{err}");
    assert!(err.reason.contains("GONE"), "{err}");
}

// ---------------------------------------------------------------- layer 7

/// `establish` refuses when the per-case containment is switched off: a case
/// whose process tree is not reaped leaves a survivor writing into the next
/// case's stub log.
#[test]
fn layer7_without_containment_is_refused() {
    let scratch = Scratch::new("safety-l7-off-");
    let mut config = host_config_all_layers(&scratch.path);
    config.require_containment = false;
    let err = assert_refused(config, SafetyLayer::BoundedRuntime);
    assert!(err.reason.contains("require_bounded_cases"), "{err}");
}

/// A case contains the sandboxed process it adopts, reaps its tree, and the
/// sentinel trees are compared afterwards.
#[test]
fn layer7_a_case_is_contained_and_reaped() {
    let scratch = Scratch::new("safety-l7-case-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    let evidence = harness.evidence().to_string();
    assert!(evidence.contains("layer 7: "), "{evidence}");
    assert!(
        evidence.contains("cgroup v2 containment") || evidence.contains("subreaper containment"),
        "layer 7 named no tier: {evidence}"
    );

    let ((pid, mut child), report) = harness
        .run_case("contained", |case| {
            // A process that stays alive without an external binary: the
            // sandboxed `PATH` in this configuration holds the stubs and the
            // stand-ins only, so there is no `sleep` to exec. It blocks
            // reading a pipe whose only writer is this test (`child.stdin`,
            // held until after the case is reaped), so only the case's own
            // reaping ends it while the test runs; and if this process dies
            // without reaping, the pipe closes and the workload ends by
            // itself instead of spinning a core for hours.
            let mut command = harness
                .command("/bin/sh")
                .args(["-c", "printf ran > out; read _"])
                .build()
                .expect("build");
            command
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let child = command.spawn().expect("spawn a case process");
            let pid = child.id();
            case.adopt(pid).expect("adopt the case process into its cgroup");
            case.verify_tree_is_contained(&[pid]).expect("contained");
            // The sandbox really ran: the process wrote into the workspace.
            let deadline = Instant::now() + Duration::from_secs(20);
            while !harness.workspace().join("out").exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            (pid, child)
        })
        .unwrap_or_else(|e| panic!("{e}"));
    // Reaped by the cgroup; this only collects the status.
    let _ = child.wait();
    assert_eq!(report.adopted, vec![pid]);
    assert!(report.survivors.is_empty(), "{report:?}");
    assert!(!report.timed_out, "{report:?}");
    assert_eq!(
        std::fs::read_to_string(harness.workspace().join("out")).expect("out"),
        "ran"
    );
}

/// A launch that never returns is killed at its wall-clock bound, reported
/// as a failure, and leaves no process behind.
///
/// This is the regression test for the leak S4's own tests had: the public
/// launch path handed out a raw `std::process::Command`, every caller waited
/// on it with an unbounded `Command::output()`, and nothing adopted the
/// child into a layer-7 case. Twenty-two orphaned `layers_fail_closed`
/// processes were found holding their harness roots open after 2 days 19
/// hours.
///
/// Remove the bound — delete the deadline branch from
/// `sandbox::run_bounded_adopting`, which is what kills the child — and this
/// test does not fail with an assertion: it hangs, which is the symptom
/// itself, and the runner terminates it as a timeout. Proven by doing
/// exactly that; see the milestone's S4 verification entry for the
/// measurement.
#[test]
fn a_launch_that_never_returns_is_killed_at_its_bound_and_leaves_nothing_behind() {
    let scratch = Scratch::new("safety-launch-bound-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    let started = Instant::now();
    let limit = Duration::from_secs(2);
    // The loop runs while this marker exists. Nothing removes it before the
    // bound fires, so only the bound ends the launch here; the harness root
    // it lives in goes when the harness is dropped, so a launch the bound
    // failed to kill still ends then rather than spinning for hours.
    std::fs::write(harness.workspace().join("keep-running"), "").expect("marker");
    let error = harness
        .command("/bin/sh")
        // No `sleep` on this configuration's `PATH` (the stubs and the
        // stand-ins only), and `run_within` gives the launch no standard
        // input to block on, so the wedge is a busy loop the bound has to cut.
        .args(["-c", "while [ -e keep-running ]; do :; done"])
        .run_within(limit)
        .expect_err("a launch that never returns was reported as a completed launch");
    let waited = started.elapsed();
    assert_eq!(error.layer, SafetyLayer::BoundedRuntime, "{error}");
    assert!(
        error.reason.contains("wall-clock") || error.reason.contains("wall clock"),
        "the refusal does not name the bound it hit: {error}"
    );
    assert!(
        waited < limit + Duration::from_secs(60),
        "the launch was not bounded: it took {waited:?} against a {limit:?} limit"
    );
    // The tree really went: the sandbox helper, its PID-namespace init and
    // the shell are all gone, so the next case's measurements are its own.
    harness.verify_sentinels().expect("sentinels");
}

/// A case that overruns its wall clock has its tree killed and is reported
/// as a failure — never as a pass with a long runtime.
#[test]
fn layer7_a_case_that_overruns_is_killed_and_reported() {
    let scratch = Scratch::new("safety-l7-clock-");
    let harness = SafetyHarness::establish(host_config_all_layers(&scratch.path))
        .unwrap_or_else(|e| panic!("{e}"));
    let case = harness
        .open_case_with_limit("overrun", Duration::from_millis(400))
        .expect("open a case");
    // Blocks on a pipe only this test writes (see
    // `layer7_a_case_is_contained_and_reaped`): only the wall clock ends it
    // while the test runs, and the test's death ends it otherwise.
    let mut command = harness.command("/bin/sh").args(["-c", "read _"]).build().expect("build");
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().expect("spawn");
    case.adopt(child.id()).expect("adopt");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !case.timed_out() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(case.timed_out(), "the wall clock did not fire");
    let report = case.finish();
    let error = report.verdict().expect_err("an overrun was accepted");
    assert!(error.contains("wall-clock limit"), "{error}");
    assert!(report.survivors.is_empty(), "{report:?}");
    let _ = child.wait();
}

// ------------------------------------------------- the stale-root sweep

/// A run killed with `SIGKILL` never runs the `Drop` that removes its
/// harness root and its `$HOME` probe, so both survive it. The **next**
/// establishment removes them — and leaves a foreign directory of exactly
/// the same name shape, in exactly the same parent, completely alone.
///
/// This is the regression test for the directory half of the leak S4's own
/// tests had: twenty-two orphaned `layers_fail_closed` processes were found
/// holding their harness roots open after 2 days 19 hours, and two more
/// directories appeared from a later run once those were killed. The process
/// half is `a_launch_that_never_returns_is_killed_at_its_bound...` above.
///
/// Both directions are asserted, for both kinds of directory, because the
/// sweep is itself a removal in a crate whose whole subject is that removals
/// destroy disks. "It removed the stale one" is only half a proof; "and it
/// did not remove the one it does not own" is the other half, and it is the
/// half that matters.
///
/// Nothing here touches the real `$HOME` or the shared base directory. Both
/// parents are directories this test created inside its own scratch, and
/// `SafetyHarnessConfig::host_home` is the injection point that redirects
/// the home probe into one of them — so the planted directories, the sweep's
/// reach and the whole test live under one directory that goes away on drop.
#[test]
fn establish_sweeps_stale_directories_and_spares_foreign_ones() {
    // Terse names on purpose: the base directory holds the veto socket,
    // whose path has to fit in `sockaddr_un::sun_path` (107 bytes), and this
    // test nests its base one level deeper than the others do.
    let scratch = Scratch::new("swp-");
    let base = scratch.path.join("b");
    let home = scratch.path.join("h");
    std::fs::create_dir_all(&base).expect("a private base directory");
    std::fs::create_dir_all(&home).expect("a private home directory");

    let mut config = host_config_all_layers(&scratch.path);
    config.base_dir = base.clone();
    config.host_home = Some(home.clone());

    // Four plants: a stale and a foreign one of each kind, in the parent
    // that kind belongs to.
    let stale_root = plant_stale_owned_dir(&base, OwnedDirKind::HarnessRoot, "StaLeA");
    let foreign_root = plant_foreign_owned_dir(&base, OwnedDirKind::HarnessRoot, "ForeiA");
    let stale_probe = plant_stale_owned_dir(&home, OwnedDirKind::HomeProbe, "StaLeB");
    let foreign_probe = plant_foreign_owned_dir(&home, OwnedDirKind::HomeProbe, "ForeiB");
    // A near miss: the prefix matches but the rest of the name is not what
    // the harness produces, so it is not even a candidate.
    let near_miss = base.join("ah-safety-harness-logs");
    std::fs::create_dir(&near_miss).expect("a near miss");

    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));

    // Direction 1: the stale directories are gone.
    assert!(
        !stale_root.exists(),
        "a stale harness root a killed run left behind survived the sweep: {}",
        stale_root.display()
    );
    assert!(
        !stale_probe.exists(),
        "a stale $HOME probe a killed run left behind survived the sweep: {}",
        stale_probe.display()
    );

    // Direction 2: the foreign directories, and their contents, are
    // untouched. The sweep must rest on the owner marker, never on the name.
    for foreign in [&foreign_root, &foreign_probe] {
        assert!(
            foreign.join("rw/precious").is_file(),
            "the sweep removed a FOREIGN directory it does not own: {}",
            foreign.display()
        );
    }
    assert!(
        near_miss.is_dir(),
        "the sweep removed a directory whose name only starts like ours: {}",
        near_miss.display()
    );

    // This run's own directories are not swept, and each carries the marker
    // that will let the next run clean up after this one.
    for own in [harness.root_dir(), harness.home_probe_dir()] {
        assert!(
            own.is_dir(),
            "the sweep removed this run's own {}",
            own.display()
        );
        assert!(
            own.join(OWNER_MARKER_FILE).is_file(),
            "{} carries no owner marker, so a sweep could never reclaim it",
            own.display()
        );
    }
    assert_eq!(
        harness.root_dir().parent(),
        Some(std::fs::canonicalize(&base).expect("canonical base").as_path()),
        "the harness root is not under the configured base directory"
    );
    assert_eq!(
        harness.home_probe_dir().parent(),
        Some(std::fs::canonicalize(&home).expect("canonical home").as_path()),
        "the home probe is not under the configured home directory"
    );

    // The harness that did the sweeping still works, and the sweep is
    // recorded in its log.
    harness
        .command("/bin/sh")
        .args(["-c", ": > ran"])
        .run()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(harness.workspace().join("ran").exists());
    harness.verify_sentinels().expect("sentinels");
    let log = std::fs::read_to_string(harness.log_path().expect("a harness log")).expect("log");
    assert!(
        log.contains(&format!("removed stale {}", stale_root.display())),
        "the harness log does not record the removal: {log}"
    );
    assert!(
        log.contains(&format!("kept {}", foreign_root.display())),
        "the harness log does not record the refusal: {log}"
    );
}

/// The sweep finding nothing is the ordinary case, and it must be silent and
/// harmless: an establishment over two empty parents works exactly as one
/// over parents full of leftovers.
#[test]
fn establish_works_when_the_sweep_finds_nothing() {
    // Terse names: see `establish_sweeps_stale_directories_and_spares_foreign_ones`.
    let scratch = Scratch::new("swpe-");
    let base = scratch.path.join("b");
    let home = scratch.path.join("h");
    std::fs::create_dir_all(&base).expect("a private base directory");
    std::fs::create_dir_all(&home).expect("a private home directory");
    let mut config = host_config_all_layers(&scratch.path);
    config.base_dir = base.clone();
    config.host_home = Some(home.clone());

    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));

    harness
        .command("/bin/sh")
        .args(["-c", ": > ran"])
        .run()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(harness.workspace().join("ran").exists());
    let log = std::fs::read_to_string(harness.log_path().expect("a harness log")).expect("log");
    assert!(log.contains("0 removed, 0 kept"), "{log}");
}

/// A **symlink** named like a stale harness root, pointing out of the base
/// directory, is refused rather than followed — and what it points at is
/// untouched.
///
/// This is the single most dangerous thing that could sit in a swept
/// parent. The link here points at a stand-in `$HOME` full of content, and
/// it is planted beside a genuinely stale root so the assertion cannot pass
/// by the sweep simply doing nothing.
#[test]
fn establish_refuses_a_symlinked_stale_root_and_leaves_its_target_alone() {
    // Terse names: see `establish_sweeps_stale_directories_and_spares_foreign_ones`.
    let scratch = Scratch::new("swpl-");
    let base = scratch.path.join("b");
    let home = scratch.path.join("h");
    let pretend_home = scratch.path.join("pretend-home");
    std::fs::create_dir_all(&base).expect("a private base directory");
    std::fs::create_dir_all(&home).expect("a private home directory");
    std::fs::create_dir_all(pretend_home.join("Documents")).expect("the symlink target");
    std::fs::write(pretend_home.join("Documents/thesis"), b"years of work").expect("content");

    let link = base.join("ah-safety-LinkAA");
    std::os::unix::fs::symlink(&pretend_home, &link).expect("the symlink");
    let stale = plant_stale_owned_dir(&base, OwnedDirKind::HarnessRoot, "StaLeC");

    let mut config = host_config_all_layers(&scratch.path);
    config.base_dir = base.clone();
    config.host_home = Some(home.clone());
    let harness = SafetyHarness::establish(config).unwrap_or_else(|e| panic!("{e}"));

    assert!(
        pretend_home.join("Documents/thesis").is_file(),
        "the sweep followed a symlink out of the base directory"
    );
    assert!(
        link.symlink_metadata().is_ok(),
        "the symlink itself should be left for a human to look at"
    );
    // The control: the real stale root beside it did go, so the refusal
    // above is the symlink check and not an inert sweep.
    assert!(
        !stale.exists(),
        "the stale root beside the symlink survived"
    );
    let log = std::fs::read_to_string(harness.log_path().expect("a harness log")).expect("log");
    assert!(log.contains("it is a symlink"), "{log}");
}
