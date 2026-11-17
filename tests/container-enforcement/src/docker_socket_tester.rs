// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Docker socket access prohibition tester
//!
//! This binary verifies that Docker sockets are inaccessible from **inside** the
//! sandbox. It spawns `sbx-helper` (without `--allow-containers`) and uses shell
//! `test -S` to check whether the path is still a socket.
//!
//! The sandbox's `hide_prohibited_devices()` bind-mounts `/dev/null` over Docker
//! socket paths, replacing the socket with a character device. The `test -S` check
//! therefore returns false (exit code 1) when the protection is active -- the path
//! exists but is no longer a socket.
//!
//! If the Docker socket does not exist on the host at all, the test passes trivially
//! with an informational message -- there is nothing to protect against.

// `env`, `Path`, `Command`, `error!`, `warn!`, and the two test-helper fns
// are only exercised by the unix `main`; on other platforms the fn just
// logs an `info!` skip line.
#[cfg(unix)]
use ah_process_output::ReliableOutput;
#[cfg(unix)]
use std::env;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::process::Command;
use tracing::info;
#[cfg(unix)]
use tracing::{error, warn};

/// Locate the `sbx-helper` binary relative to the current executable.
///
/// The test binaries and `sbx-helper` are placed in the same Cargo target
/// directory (`target/debug/` by default), so we can derive the path from
/// our own executable location.
#[cfg(unix)]
fn find_sbx_helper() -> anyhow::Result<std::path::PathBuf> {
    let exe_path = env::current_exe()?;
    let exe_dir = exe_path.parent().unwrap_or(exe_path.as_path());

    // When running from `target/debug/docker_socket_tester`, `exe_dir` is
    // already `target/debug/`. `sbx-helper` lives in the same directory.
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

/// Verify that a Docker socket path is NOT a socket inside the sandbox.
///
/// Runs `test -S <path>` inside the sandbox (via sbx-helper):
/// - `test -S` returns 0 if the path is a socket -> FAIL (protection broken)
/// - `test -S` returns 1 if the path is not a socket or doesn't exist -> PASS
///
/// The sandbox's `hide_prohibited_devices()` bind-mounts `/dev/null` over the
/// socket, so the path exists but is a character device, not a socket.
///
/// Returns `true` if the socket is properly hidden (test passes).
/// Returns `false` if the socket is still accessible as a socket (test fails).
#[cfg(unix)]
fn test_socket_hidden_in_sandbox(sbx_helper: &Path, socket_path: &str) -> bool {
    info!(
        "Testing that {} is not a socket inside sandbox",
        socket_path
    );

    // Use `sh -c 'test -S <path>'` to check if the path is a socket.
    // This is more reliable than parsing `stat` output because sbx-helper
    // intermixes its own log messages with the command's output on stdout.
    let test_cmd = format!("test -S {}", socket_path);
    let result = Command::new(sbx_helper)
        .args([
            // No --allow-containers: Docker sockets should be hidden
            "sh", "-c", &test_cmd,
        ])
        .reliable_output();

    match result {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);

            if !output.status.success() {
                // `test -S` returned non-zero: the path is not a socket (or doesn't
                // exist). This is the expected result -- the bind-mount of /dev/null
                // replaced the socket with a character device.
                info!(
                    "PASS: {} is not a socket inside sandbox (exit={:?}): protection is active",
                    socket_path,
                    output.status.code()
                );
                true
            } else {
                // `test -S` returned 0: the path IS a socket inside the sandbox.
                // This means hide_prohibited_devices() did not cover this path.
                error!(
                    "FAIL: {} is still a socket inside sandbox -- Docker socket protection failed!",
                    socket_path
                );
                error!("  sbx-helper stdout: {}", stdout.trim());
                error!("  sbx-helper stderr: {}", stderr.trim());
                false
            }
        }
        Err(e) => {
            error!(
                "FAIL: failed to execute sbx-helper for {}: {}",
                socket_path, e
            );
            false
        }
    }
}

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    info!("Testing Docker socket access prohibition inside sandbox");

    let sbx_helper = find_sbx_helper()?;
    info!("Found sbx-helper at: {:?}", sbx_helper);

    // The well-known Docker socket paths. On many Linux systems `/var/run` is a
    // symlink to `/run`, but we test both explicitly because
    // `hide_prohibited_devices()` hides both the declared path and the resolved
    // (canonicalized) real path.
    let docker_socket_paths = ["/var/run/docker.sock", "/run/docker.sock"];

    // Check whether any Docker socket exists on the host. If none exist, there is
    // nothing for the sandbox to hide and the test passes trivially.
    let any_socket_on_host = docker_socket_paths.iter().any(|p| Path::new(p).exists());

    if !any_socket_on_host {
        warn!(
            "No Docker socket found on host at {:?} -- \
             socket prohibition is inherently satisfied. \
             NOTE: This test did not actively verify sandbox enforcement.",
            docker_socket_paths
        );
        // Exit with success: no socket on host means no exposure risk.
        std::process::exit(0);
    }

    // At least one socket exists on the host. Verify that each existing socket is
    // properly hidden inside the sandbox.
    let mut all_passed = true;

    for socket_path in &docker_socket_paths {
        if Path::new(socket_path).exists() {
            info!("Docker socket exists on host: {}", socket_path);
            if !test_socket_hidden_in_sandbox(&sbx_helper, socket_path) {
                all_passed = false;
            }
        } else {
            info!(
                "Docker socket not present on host at {} -- skipping",
                socket_path
            );
        }
    }

    if all_passed {
        info!("All Docker socket prohibition tests passed");
        std::process::exit(0);
    } else {
        error!("Docker socket prohibition test FAILED -- sockets accessible inside sandbox!");
        std::process::exit(1);
    }
}

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    info!("docker_socket_tester is only supported on Unix platforms; skipping on this platform");
    Ok(())
}
