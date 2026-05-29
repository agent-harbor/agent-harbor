// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for the sandbox-modes matrix tests.
//!
//! See [`tests/claude_sandbox_modes.rs`](../tests/claude_sandbox_modes.rs)
//! for the actual test cells.

use std::path::PathBuf;

/// Resolve the `ah` binary built by the workspace.
///
/// Resolution order mirrors the helper used in the `launcher-commands-e2e`
/// crate so the tests pick up the artifact `cargo build` produced for this
/// workspace regardless of how the developer invoked the test runner.
pub fn resolve_ah_bin() -> PathBuf {
    if let Ok(bin) = std::env::var("AH_BIN") {
        return PathBuf::from(bin);
    }
    if let Ok(bin) = std::env::var("CARGO_BIN_EXE_ah") {
        return PathBuf::from(bin);
    }

    let binary_name = if cfg!(windows) { "ah.exe" } else { "ah" };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.ancestors().find(|p| p.join("Justfile").exists()) {
        let debug_bin = repo_root.join("target").join("debug").join(binary_name);
        if debug_bin.exists() {
            return debug_bin;
        }
        let release_bin = repo_root.join("target").join("release").join(binary_name);
        if release_bin.exists() {
            return release_bin;
        }
    }
    PathBuf::from("ah")
}

/// Resolve the `claude-uid-check-shim` binary built by this crate.
///
/// Cargo provides `CARGO_BIN_EXE_<bin-name>` for binaries declared in the
/// same package when running integration tests; we prefer that so we
/// always exercise the artifact that was just compiled.
pub fn resolve_shim_bin() -> PathBuf {
    if let Ok(bin) = std::env::var("CARGO_BIN_EXE_claude-uid-check-shim") {
        return PathBuf::from(bin);
    }
    // Fall back to the workspace target dir.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.ancestors().find(|p| p.join("Justfile").exists()) {
        let debug_bin = repo_root.join("target").join("debug").join("claude-uid-check-shim");
        if debug_bin.exists() {
            return debug_bin;
        }
    }
    PathBuf::from("claude-uid-check-shim")
}
