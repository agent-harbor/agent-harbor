// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for the command trace shim
//!
//! This crate provides utilities for testing the shim in real interposition scenarios.
//! It includes platform-specific loaders and test helpers.

#[cfg(target_os = "macos")]
pub mod platform;

#[cfg(target_os = "linux")]
pub mod platform;

#[cfg(target_os = "windows")]
pub mod platform;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
pub use platform::*;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

/// Ensure the shim cdylib has been built before we try to load it.
fn ensure_shim_built() {
    static BUILD_ONCE: Once = Once::new();
    BUILD_ONCE.call_once(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let status = Command::new(cargo)
            .args(["build", "-p", "ah-command-trace-shim"])
            .status()
            .expect("failed to invoke cargo build for ah-command-trace-shim");
        if !status.success() {
            panic!("failed to build ah-command-trace-shim");
        }
    });
}

fn target_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        roots.push(PathBuf::from(target_dir));
    }

    roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("target"));

    roots.sort();
    roots.dedup();
    roots
}

fn find_shim_in_root(root: &Path, profile: &str) -> Option<PathBuf> {
    let deps_dir = root.join(profile).join("deps");
    if !deps_dir.exists() {
        return None;
    }

    // Shared naming rule (see `ah_command_trace_proto::shim_artifact`). Besides
    // de-duplicating the per-platform `cfg` ladder this fixes a Windows-only
    // mis-selection: the old prefix test also matched the DIFFERENT
    // `ah_command_trace_shim_static.dll` (SBI-M1) that lands in the same `deps/`.
    ah_command_trace_proto::shim_artifact::find_in_dir(&deps_dir)
}

fn locate_shim_artifact(profile: &str) -> PathBuf {
    let roots = target_search_roots();

    for root in &roots {
        if let Some(path) = find_shim_in_root(root, profile) {
            return path;
        }
    }

    // Only build if we couldn't find an existing artifact in any target dir.
    ensure_shim_built();

    for root in &roots {
        if let Some(path) = find_shim_in_root(root, profile) {
            return path;
        }
    }

    panic!(
        "unable to locate ah-command-trace shim artifact for profile '{}' in target roots {:?}",
        profile, roots
    );
}

/// Find the path to the built shim library.
///
/// `AH_CMDTRACE_SHIM` first: the nextest setup script
/// `scripts/build-cmdtrace-shim-for-tests.sh` builds the shim for every test
/// of this package (`.config/nextest.toml`) and exports its path. The shim
/// is another package's cdylib, which `cargo nextest run -p` of this crate
/// does not rebuild, so the search of the target directory below may find an
/// artifact older than the shim's sources; it remains only for runs without
/// the setup script (a plain `cargo test`, or Windows, where the script does
/// not run).
pub fn find_shim_path() -> PathBuf {
    if let Some(path) = std::env::var_os("AH_CMDTRACE_SHIM").filter(|path| !path.is_empty()) {
        return PathBuf::from(path);
    }
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    locate_shim_artifact(&profile)
}

/// Execute a test scenario using the helper binary with shim injection
///
/// This function handles the common setup and execution of test scenarios:
/// - Sets up environment variables for interposition
/// - Runs the helper binary with the specified command and arguments
/// - Returns the exit status (success/failure)
/// - Cleans up environment variables
pub async fn execute_test_scenario(
    socket_path: &str,
    command: &str,
    args: &[&str],
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    let shim_path = find_shim_path();

    // Make sure the test process doesn't try to handshake
    std::env::remove_var("AH_CMDTRACE_SOCKET");
    std::env::remove_var("AH_CMDTRACE_LOG");

    // Execute the helper binary with shim injection
    let output = inject_shim_and_run(&shim_path, socket_path, command, args).await?;

    // Clean up environment variables from test process
    std::env::remove_var("AH_CMDTRACE_SOCKET");
    std::env::remove_var("AH_CMDTRACE_LOG");

    Ok(output)
}

/// Execute a test scenario without shim injection.
///
/// The shim self-disables when `AH_CMDTRACE_SOCKET` is unset, so this helper
/// simply runs the command with no socket configured and no preload.
pub async fn execute_test_scenario_disabled(
    command: &str,
    args: &[&str],
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    let output = tokio::process::Command::new(command)
        .args(args)
        .env_remove("AH_CMDTRACE_SOCKET")
        .output()
        .await?;

    Ok(output)
}
