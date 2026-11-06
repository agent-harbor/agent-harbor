// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live-Upgrades LU-M4: viewers upgrade in place behind an "upgrading"
//! placeholder (`specs/Live-Upgrades-M4-Design.md`).
//!
//! These tests are written before the path they exercise exists, so each is
//! `#[ignore]`d with the reason. An ignored test is not a passing test: the
//! suite reports them as ignored, and LU-M4 is not done until they run and pass
//! with the ignore removed.

#![cfg(target_os = "linux")]

#[test]
#[ignore = "LU-M4 not implemented: viewer upgrade by execve (design § Hand-over)"]
fn viewer_upgrade_in_place_tmux() {
    panic!("LU-M4: the tmux in-place viewer upgrade is not implemented");
}

#[test]
#[ignore = "LU-M4 not implemented: viewer upgrade by execve on the native multiplexer"]
fn viewer_upgrade_in_place_native() {
    panic!("LU-M4: the native in-place viewer upgrade is not implemented");
}

#[test]
#[ignore = "LU-M4 not implemented: --check-viewer fallback (design § Hand-over, step 6)"]
fn viewer_upgrade_falls_back_to_previous_build() {
    panic!("LU-M4: the fallback to the previous build is not implemented");
}

#[test]
#[ignore = "LU-M4 not implemented: respawn on tmux (design § Respawn)"]
fn crashed_viewer_is_respawned_in_place_tmux() {
    panic!("LU-M4: the tmux respawn is not implemented");
}

#[test]
#[ignore = "LU-M4 not implemented: respawn on the native multiplexer (design § Respawn)"]
fn crashed_viewer_is_respawned_in_place_native() {
    panic!("LU-M4: the native respawn is not implemented");
}

#[test]
#[ignore = "LU-M4 not implemented: rollback environment (design § Rollback constraint)"]
fn rollback_launch_has_no_shim_environment() {
    panic!("LU-M4: the rollback launch environment is not implemented");
}
