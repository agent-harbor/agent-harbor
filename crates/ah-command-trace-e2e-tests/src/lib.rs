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

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use platform::*;

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Once;

fn resolve_target_dir_env(base_dir: &std::path::Path, var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|val| !val.is_empty()).map(|val| {
        let path = PathBuf::from(val);
        if path.is_absolute() {
            path
        } else {
            base_dir.join(path)
        }
    })
}

fn shim_build_target_dir(workspace_root: &std::path::Path) -> PathBuf {
    let base_target = resolve_target_dir_env(workspace_root, "CARGO_TARGET_DIR")
        .or_else(|| resolve_target_dir_env(workspace_root, "AGENTFS_CARGO_TARGET_DIR"))
        .or_else(|| {
            let backstore_root = resolve_target_dir_env(workspace_root, "AGENTFS_BACKSTORE_ROOT")?;
            let branch_id = std::env::var_os("AGENTFS_BRANCH_ID").filter(|val| !val.is_empty())?;
            Some(backstore_root.join("wsbench-target").join(branch_id))
        })
        .unwrap_or_else(|| workspace_root.join("target"));

    // Some workspace providers (e.g. AgentFS) may present `workspace_root/target` as a non-dir
    // sentinel. Avoid choosing it as a parent when that happens.
    let base_target = if base_target.exists() && !base_target.is_dir() {
        std::env::temp_dir().join("ah-command-trace-shim-target")
    } else {
        base_target
    };

    base_target.join("ah-command-trace-shim-build")
}

fn candidate_target_dirs(profile: &str) -> Vec<PathBuf> {
    let mut target_dirs = Vec::new();

    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");

    if let Some(dir) = resolve_target_dir_env(&workspace_root, "CARGO_TARGET_DIR") {
        target_dirs.push(dir);
    }
    if let Some(dir) = resolve_target_dir_env(&workspace_root, "AGENTFS_CARGO_TARGET_DIR") {
        target_dirs.push(dir);
    }
    if let (Some(backstore_root), Some(branch_id)) = (
        resolve_target_dir_env(&workspace_root, "AGENTFS_BACKSTORE_ROOT"),
        std::env::var_os("AGENTFS_BRANCH_ID").filter(|val| !val.is_empty()),
    ) {
        target_dirs.push(backstore_root.join("wsbench-target").join(branch_id));
    }

    // Avoid deadlocks from invoking `cargo build` within a `cargo test` run by building shim
    // artifacts into a dedicated target directory.
    target_dirs.push(shim_build_target_dir(&workspace_root));
    target_dirs.push(workspace_root.join("target"));

    let mut deduped = Vec::new();
    for dir in target_dirs {
        if !deduped.iter().any(|existing: &PathBuf| existing == &dir) {
            deduped.push(dir);
        }
    }

    deduped.into_iter().map(|dir| dir.join(profile).join("deps")).collect()
}

fn ensure_shim_built(profile: &str) {
    static BUILD_ONCE: Once = Once::new();
    BUILD_ONCE.call_once(|| {
        if locate_shim_artifact(profile, false).is_some() {
            return;
        }

        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let mut cmd = Command::new(cargo);
        cmd.current_dir(&workspace_root)
            .args(["build", "-p", "ah-command-trace-shim"]);

        if profile == "release" {
            cmd.arg("--release");
        }

        cmd.env("CARGO_TARGET_DIR", shim_build_target_dir(&workspace_root));

        let status = cmd
            .status()
            .expect("failed to invoke cargo build for ah-command-trace-shim");
        if !status.success() {
            panic!("failed to build ah-command-trace-shim");
        }
    });
}

fn locate_shim_artifact(profile: &str, attempt_build: bool) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    const DYLIB_EXT: &str = "dylib";
    #[cfg(target_os = "linux")]
    const DYLIB_EXT: &str = "so";

    #[cfg(target_os = "macos")]
    const SHIM_PREFIX: &str = "libah_command_trace_shim";
    #[cfg(target_os = "linux")]
    const SHIM_PREFIX: &str = "libah_command_trace_shim";

    let direct_name = format!("{SHIM_PREFIX}.{DYLIB_EXT}");
    for deps_dir in candidate_target_dirs(profile) {
        let direct = deps_dir.join(&direct_name);
        if direct.is_file() {
            return Some(direct);
        }

        let Ok(read_dir) = std::fs::read_dir(&deps_dir) else {
            continue;
        };

        let mut candidates: Vec<PathBuf> = read_dir
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(OsStr::to_str)
                    .map(|name| name.starts_with(SHIM_PREFIX) && name.ends_with(DYLIB_EXT))
                    .unwrap_or(false)
            })
            .collect();

        candidates.sort();
        if let Some(path) = candidates.into_iter().find(|p| p.is_file()) {
            return Some(path);
        }
    }

    if attempt_build {
        ensure_shim_built(profile);
        return locate_shim_artifact(profile, false);
    }

    None
}

/// Find the path to the built shim library
pub fn find_shim_path() -> PathBuf {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    if let Some(path) = locate_shim_artifact(&profile, true) {
        return path;
    }

    panic!(
        "unable to locate ah-command-trace shim artifact; searched deps under: {}",
        candidate_target_dirs(&profile)
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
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

/// Execute a test scenario with shim disabled
pub async fn execute_test_scenario_disabled(
    command: &str,
    args: &[&str],
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    // Run without shim injection, explicitly disabling it
    let output = tokio::process::Command::new(command)
        .args(args)
        .env("AH_CMDTRACE_ENABLED", "0")
        .output()
        .await?;

    Ok(output)
}
