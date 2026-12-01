// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures for the safety-harness tests. Everything they create is
//! inside a temporary directory under `CARGO_TARGET_TMPDIR`.
//!
//! The stand-ins and broken launchers themselves live in
//! `ah_safety_harness::fixtures`, because milestone S4's
//! `e2e_safety_harness_refuses_without_isolation` (in another crate) breaks
//! the same layers the same way and must not have its own copy.

#![allow(dead_code)] // Each test binary uses a different subset.

use std::path::{Path, PathBuf};

// Each test binary uses a different subset of these, and `dead_code` does
// not cover a re-export nobody in *this* binary names.
#[allow(unused_imports)]
pub use ah_safety_harness::fixtures::{
    HangingLauncher, NeverRunsLauncher, STAND_IN_ACTING_UID, STAND_IN_EXIT_CODE, STAND_IN_NONCE,
    UnsandboxedLauncher, assert_refuses_before_any_step, current_uid, stand_in_privilege,
    stand_in_tools, stand_in_vm_marker,
};
// The launchers that break a layer are per-platform, because the sandboxes
// are: `--static-mode` missing on Linux, a weakened Seatbelt rule on macOS.
// The `stale` sweep's planters are Linux-only with the sweep.
#[cfg(target_os = "linux")]
#[allow(unused_imports)]
pub use ah_safety_harness::fixtures::{
    DynamicModeLauncher, plant_foreign_owned_dir, plant_stale_owned_dir,
};
#[cfg(target_os = "macos")]
#[allow(unused_imports)]
pub use ah_safety_harness::fixtures::{PermissiveSeatbeltLauncher, Weakened};
use ah_safety_harness::{SafetyHarnessConfig, SafetyHarnessError, SafetyLayer};

/// Base directory for harness roots: outside `/tmp`, as the harness requires.
pub fn base_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

/// A canonical scratch directory for fixtures.
pub struct Scratch {
    inner: ah_safety_harness::fixtures::Scratch,
    pub path: PathBuf,
}

impl Scratch {
    pub fn new(prefix: &str) -> Self {
        let inner = ah_safety_harness::fixtures::Scratch::new_in(base_dir(), prefix);
        let path = inner.path.clone();
        Self { inner, path }
    }
}

#[cfg(target_os = "linux")]
pub fn sbx_helper() -> PathBuf {
    ah_safety_harness::resolve_sbx_helper().expect("resolve sbx-helper")
}

/// A configuration with layers 2, 4 and 5 real and layer 1 standing in.
pub fn host_config(scratch: &Path) -> SafetyHarnessConfig {
    ah_safety_harness::fixtures::stand_in_config(base_dir(), scratch)
}

/// [`host_config`] plus layer 3's exec-veto preflight and layer 7's per-case
/// containment, which is what `SafetyHarness::establish` requires.
///
/// Kept apart from [`host_config`] so the tests that break layers 1, 2, 4 and
/// 5 — all of which refuse *before* layer 3 — do not pay for a trace server
/// and a shim they never reach, and so a test that needs the veto has to say
/// so.
pub fn host_config_all_layers(scratch: &Path) -> SafetyHarnessConfig {
    ah_safety_harness::fixtures::stand_in_config_all_layers(base_dir(), scratch)
}

/// Run `config` and require that it refuses at `layer` without ever calling
/// the scenario.
pub fn assert_refused(config: SafetyHarnessConfig, layer: SafetyLayer) -> SafetyHarnessError {
    assert_refuses_before_any_step(config, layer)
}
