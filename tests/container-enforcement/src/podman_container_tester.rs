// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Podman container tester
//!
//! This binary tests two complementary scenarios for podman inside the sandbox:
//!
//! 1. **Positive test** (`--allow-containers`): A busybox container should run
//!    successfully when container device access is enabled.
//! 2. **Negative test** (no `--allow-containers`): A podman command should *fail*
//!    because `/dev/fuse` is hidden by `hide_prohibited_devices()`, preventing
//!    podman from setting up overlay filesystems.
//!
//! If podman is not installed on the host, both tests are skipped with a clear
//! message -- they never silently pass.

use ah_process_output::ReliableOutput;
use std::env;
use std::path::PathBuf;
use std::process::Command;
use tracing::{error, info, warn};

/// Locate the `sbx-helper` binary relative to the current executable.
fn find_sbx_helper() -> anyhow::Result<PathBuf> {
    let exe_path = env::current_exe()?;
    let exe_dir = exe_path.parent().unwrap_or(exe_path.as_path());

    // sbx-helper lives in the same directory as this binary (target/debug/).
    let sbx_helper = exe_dir.join("sbx-helper");
    if sbx_helper.exists() {
        return Ok(sbx_helper);
    }

    // Fallback: honor CARGO_TARGET_DIR so a relocated build directory is still
    // searched under `<target>/debug`.
    let target_dir_helper = std::env::var_os("CARGO_TARGET_DIR")
        .map(|dir| std::path::PathBuf::from(dir).join("debug").join("sbx-helper"));
    if let Some(candidate) = &target_dir_helper {
        if candidate.exists() {
            return Ok(candidate.clone());
        }
    }

    anyhow::bail!(
        "sbx-helper binary not found. Searched: {:?} and {:?}. Build with: cargo build --bin sbx-helper",
        exe_dir.join("sbx-helper"),
        target_dir_helper
    );
}

/// Check whether podman is available on the host.
fn is_podman_installed() -> bool {
    Command::new("podman")
        .arg("--version")
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// **Positive test**: Run a busybox container with `--allow-containers`.
///
/// Expected outcome: the container runs, prints the greeting, and exits 0.
fn test_podman_with_allow_containers(sbx_helper: &PathBuf) -> bool {
    info!("=== Positive test: podman with --allow-containers ===");

    let result = Command::new(sbx_helper)
        .args([
            "--allow-containers", // Enable container device access
            "--debug",
            "podman",
            "run",
            "--rm",
            "docker.io/library/busybox:latest",
            "echo",
            "Hello from container in sandbox!",
        ])
        .reliable_output();

    match result {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);

            if output.status.success() && stdout.contains("Hello from container in sandbox!") {
                info!("PASS: Podman container executed successfully within sandbox");
                info!("  stderr: {}", stderr.trim());
                true
            } else if output.status.success() {
                error!("FAIL: sbx-helper exited 0 but expected output not found");
                error!("  stdout: {}", stdout.trim());
                error!("  stderr: {}", stderr.trim());
                false
            } else {
                error!(
                    "FAIL: sbx-helper exited with code {:?}",
                    output.status.code()
                );
                error!("  stdout: {}", stdout.trim());
                error!("  stderr: {}", stderr.trim());
                false
            }
        }
        Err(e) => {
            error!("FAIL: failed to execute sbx-helper: {}", e);
            false
        }
    }
}

/// **Negative test**: Run a podman command WITHOUT `--allow-containers`.
///
/// Expected outcome: the command fails because `/dev/fuse` is hidden by
/// `hide_prohibited_devices()`, so podman cannot set up overlay filesystems.
/// The exit code must be non-zero.
fn test_podman_without_allow_containers(sbx_helper: &PathBuf) -> bool {
    info!("=== Negative test: podman WITHOUT --allow-containers ===");

    let result = Command::new(sbx_helper)
        .args([
            // Deliberately omitting --allow-containers
            "--debug",
            "podman",
            "run",
            "--rm",
            "docker.io/library/busybox:latest",
            "echo",
            "This should not appear",
        ])
        .reliable_output();

    match result {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);

            if !output.status.success() {
                info!(
                    "PASS: podman correctly failed without --allow-containers (exit={:?})",
                    output.status.code()
                );
                info!("  stdout: {}", stdout.trim());
                info!("  stderr: {}", stderr.trim());
                true
            } else {
                // podman succeeded even without container device access -- this is a
                // security violation.
                error!(
                    "FAIL: podman succeeded WITHOUT --allow-containers -- /dev/fuse protection is not working!"
                );
                error!("  stdout: {}", stdout.trim());
                error!("  stderr: {}", stderr.trim());
                false
            }
        }
        Err(e) => {
            error!("FAIL: failed to execute sbx-helper: {}", e);
            false
        }
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    info!("Testing podman container execution in sandbox");

    let sbx_helper = find_sbx_helper()?;
    info!("Found sbx-helper at: {:?}", sbx_helper);

    // Check whether podman is available. If not, skip with a clear message.
    if !is_podman_installed() {
        warn!("SKIPPED: podman not installed -- cannot run podman container tests");
        // Exit 0 because this is a skip, not a failure. The warning makes the
        // skip visible in logs so it is never confused with a silent pass.
        std::process::exit(0);
    }

    let mut all_passed = true;

    // Positive test: container should work with --allow-containers
    if !test_podman_with_allow_containers(&sbx_helper) {
        all_passed = false;
    }

    // Negative test: container should FAIL without --allow-containers
    if !test_podman_without_allow_containers(&sbx_helper) {
        all_passed = false;
    }

    if all_passed {
        info!("All podman container tests passed");
        std::process::exit(0);
    } else {
        error!("Some podman container tests FAILED");
        std::process::exit(1);
    }
}
