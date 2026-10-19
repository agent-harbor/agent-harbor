// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The harness with the production configuration, inside the guest of
//! `just test-in-vm`:
//!
//! ```text
//! AH_TEST_IN_VM_BACKEND=libvirt just test-in-vm ah-safety-harness --disk-gib 184 \
//!     --collect-artifact target/safety-harness-evidence -- --run-ignored all
//! ```
//!
//! These tests are `#[ignore]`d because only that guest has the layer-1
//! marker; run anywhere else they fail at layer 1, which is the point of
//! layer 1. They run no removal command: the scenario step is harmless, and
//! the broken-layer-4 case reaches a stand-in, never the real `/usr/bin/rm`.
//!
//! The evidence (what each layer saw) is written to
//! `target/safety-harness-evidence/` in the guest workspace, which the
//! command above copies back to the host.

#![cfg(target_os = "linux")]

mod support;

use std::path::PathBuf;
use std::sync::Arc;

use ah_safety_harness::{SafetyHarness, SafetyHarnessConfig, SafetyLayer, StubPolicy};
use support::*;

fn evidence_dir() -> PathBuf {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|p| p.join("Justfile").is_file())
        .expect("workspace root")
        .to_path_buf();
    let dir = workspace.join("target/safety-harness-evidence");
    std::fs::create_dir_all(&dir).expect("evidence dir");
    dir
}

fn production_config() -> SafetyHarnessConfig {
    SafetyHarnessConfig::with_sbx_helper(base_dir()).unwrap_or_else(|e| panic!("{e}"))
}

/// Every layer holds with the production configuration — the real root-owned
/// marker, `sbx-helper --static-mode` as the unprivileged guest user, stubs
/// bound over the guest's real `/usr/bin/rm` and friends — and a scenario step
/// runs in the proven sandbox.
#[test]
#[ignore = "requires `just test-in-vm` (layer 1); see the module docs"]
fn in_vm_production_harness_establishes() {
    let harness = SafetyHarness::establish(production_config()).unwrap_or_else(|e| panic!("{e}"));
    let evidence = harness.evidence().to_string();
    std::fs::write(evidence_dir().join("in-vm-evidence.txt"), &evidence).expect("write evidence");

    // The Ubuntu guest has coreutils' `rm` at /usr/bin/rm (and /bin links to
    // usr/bin): it must be among the paths proven inert.
    assert!(
        harness
            .evidence()
            .inert_absolute_paths
            .iter()
            .any(|p| p == std::path::Path::new("/usr/bin/rm")),
        "{evidence}"
    );

    let output = harness
        .command("/bin/sh")
        .args(["-c", "printf scenario-ran > \"$OUT\""])
        .env("OUT", harness.workspace().join("out"))
        .build()
        .expect("build command")
        .output()
        .expect("run scenario step");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(harness.workspace().join("out")).expect("out"),
        "scenario-ran"
    );
    assert!(harness.all_stub_invocations().expect("logs").is_empty());
}

/// In the guest too, each layer broken in turn refuses before any step.
#[test]
#[ignore = "requires `just test-in-vm` (layer 1); see the module docs"]
fn in_vm_each_broken_layer_refuses_before_any_step() {
    let mut report = String::new();

    let mut config = production_config();
    config.privilege.euid = 0;
    report.push_str(&format!(
        "{}\n",
        assert_refused(config, SafetyLayer::Unprivileged)
    ));

    let mut config = production_config();
    config.vm_marker.expected_nonce = Some("e".repeat(64));
    report.push_str(&format!(
        "{}\n",
        assert_refused(config, SafetyLayer::DisposableMachine)
    ));

    let mut config = production_config();
    config.launcher = Arc::new(UnsandboxedLauncher);
    report.push_str(&format!(
        "{}\n",
        assert_refused(config, SafetyLayer::ReadOnlyHostView)
    ));

    // Layer 4 with stand-ins only, so a broken bind reaches a harmless
    // script instead of the guest's real /usr/bin/rm.
    let scratch = Scratch::new("safety-vm-l4-");
    stand_in_tools(&scratch.path.join("fhs"));
    stand_in_tools(&scratch.path.join("path-tail"));
    let mut config = production_config();
    config.stubs = StubPolicy {
        bind_absolute_paths: false,
        absolute_dirs: vec![scratch.path.join("fhs")],
        path_tail: scratch.path.join("path-tail").into_os_string(),
        ..StubPolicy::default()
    };
    report.push_str(&format!(
        "{}\n",
        assert_refused(config, SafetyLayer::InertBinaries)
    ));

    std::fs::write(evidence_dir().join("in-vm-refusals.txt"), report).expect("write refusals");
}
