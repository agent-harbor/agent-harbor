// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native TUI Mode E2E Test Suite
//!
//! This crate provides end-to-end tests for the complete Native TUI mode pipeline:
//! - Shim injection (LD_PRELOAD/DYLD_INSERT_LIBRARIES)
//! - Command trace events (CommandStart, CommandChunk, CommandEnd, FileWrite)
//! - SSE event streaming
//! - Automatic snapshot creation with filtered snapshot policy
//! - Session forking with correct event timeline trimming
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────┐     ┌──────────────────────┐     ┌─────────────────┐
//! │  Test Program   │────▶│  CommandTraceBridge   │────▶│  SessionStore   │
//! │  (under shim)   │     │  (Unix socket)        │     │  (SSE events)   │
//! └─────────────────┘     └──────────────────────┘     └────────┬────────┘
//!                                                                │
//!                          ┌────────────────────────────────────┴┐
//!                          │                                     │
//!                          ▼                                     ▼
//! ┌─────────────────┐     ┌──────────────────────┐     ┌─────────────────┐
//! │  ShimEventAdapter│────▶│  ObservedEventTimeline│────▶│  FilteredPolicy │
//! │                 │     │                      │     │  (snapshot)     │
//! └─────────────────┘     └──────────────────────┘     └─────────────────┘
//! ```
//!
//! # Test Categories
//!
//! 1. **Shim to SSE Pipeline** - Verify events flow from shim through to SSE
//! 2. **Auto Snapshot from Shim** - Verify filtered snapshot policy integration
//! 3. **Session Forking with Shim Events** - Verify timeline trimming during fork

pub mod orchestrator;
pub mod sse_collector;

use std::env;
use std::path::PathBuf;

/// Returns the directory containing the test program binaries.
///
/// This is typically `target/debug` or `target/release` depending on build profile.
pub fn test_programs_dir() -> PathBuf {
    // Try to find the target directory relative to this crate
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let manifest_path = PathBuf::from(manifest_dir);

    // The manifest is at tests/e2e-tests/native-tui-mode/
    // We need to go up to the workspace root and then into the target dir.
    let workspace_root = manifest_path
        .parent() // e2e-tests
        .and_then(|p| p.parent()) // tests
        .and_then(|p| p.parent()); // workspace root

    // Honor CARGO_TARGET_DIR (relative values resolve against the workspace
    // root) so a relocated build directory is still found; fall back to
    // `<workspace>/target`.
    let target_base = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                Some(path)
            } else {
                workspace_root.map(|root| root.join(path))
            }
        }
        None => workspace_root.map(|root| root.join("target")),
    };

    if let Some(base) = target_base {
        // Check for release build first, then debug
        let release_dir = base.join("release");
        if release_dir.exists() {
            return release_dir;
        }

        let debug_dir = base.join("debug");
        if debug_dir.exists() {
            return debug_dir;
        }
    }

    // Fallback to a relative path that might work
    PathBuf::from("target/debug")
}

/// Set up PATH to include the test programs directory.
///
/// This should be called at the start of integration tests to ensure
/// test programs can be found by command tracing and other tools.
pub fn setup_test_path() {
    let programs_dir = test_programs_dir();
    let current_path = env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{}", programs_dir.display(), current_path);
    // SAFETY: This is test code that modifies environment variables.
    // It should not be used in production code.
    unsafe {
        env::set_var("PATH", new_path);
    }
}

/// Initialize tracing for tests.
///
/// This sets up tracing-subscriber with sensible defaults for test output.
/// Logs are filtered by the RUST_LOG environment variable if set,
/// otherwise defaults to info level.
pub fn init_test_tracing() {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

/// Platform detection utilities
pub mod platform {
    /// Returns true if running on Linux
    pub fn is_linux() -> bool {
        cfg!(target_os = "linux")
    }

    /// Returns true if running on macOS
    pub fn is_macos() -> bool {
        cfg!(target_os = "macos")
    }

    /// Returns true if running on Windows
    pub fn is_windows() -> bool {
        cfg!(target_os = "windows")
    }

    /// Returns true if the platform supports shim injection
    pub fn supports_shim_injection() -> bool {
        is_linux() || is_macos()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_programs_dir_returns_path() {
        let dir = test_programs_dir();
        assert!(!dir.as_os_str().is_empty());
    }

    #[test]
    fn test_platform_detection() {
        // At least one of the supported platforms should be detected.
        let is_supported = platform::is_linux() || platform::is_macos() || platform::is_windows();
        assert!(
            is_supported,
            "Expected to be running on Linux, macOS, or Windows"
        );
    }
}
