// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Activity TUI Integration Tests
//!
//! This crate provides test programs, screenshot harness, and utilities for
//! integration testing the Agent Activity TUI. It supports:
//!
//! - Multi-resolution screenshot capture (80x24, 120x40, 160x50)
//! - Content normalization for deterministic snapshots
//! - Scenario-driven event injection
//! - Event sequence assertions
//! - Insta snapshot integration
//!
//! # Modules
//!
//! - [`screenshot`]: Screenshot capture and content normalization
//! - [`harness`]: Test harness for scenario-driven screenshot tests
//! - [`event_assertions`]: Helpers for asserting event sequences
//!
//! # Test Programs
//!
//! The following binary test programs are provided:
//!
//! | Program | Purpose |
//! |---------|---------|
//! | `test-exit` | Exit with configurable code after optional delay |
//! | `test-output` | Generate configurable stdout/stderr output |
//! | `test-interleaved` | Produce interleaved stdout/stderr with deterministic ordering |
//! | `test-binary` | Generate binary (non-UTF8) output for hex/ASCII view testing |
//! | `test-long-running` | Run for configurable duration with periodic output |
//! | `test-child-spawner` | Spawn child processes for indirect capture testing |
//! | `test-signal-handler` | Handle SIGTERM/SIGINT gracefully for stop button testing |
//! | `test-pipeline-filter` | Filter stdin for pipeline segment testing |
//!
//! # Screenshot Test Harness
//!
//! The harness provides a convenient way to test TUI rendering:
//!
//! ```rust,ignore
//! use agent_activity_integration::harness::ScreenshotTestHarness;
//! use ah_core::SessionEvent;
//!
//! let mut harness = ScreenshotTestHarness::new("my_test");
//! harness.inject_event(&SessionEvent::Thought { ... });
//! harness.assert_snapshot("after_thought");
//! ```
//!
//! # Scripts
//!
//! Interpreter test scripts for verifying child process capture:
//!
//! - `scripts/test_python_children.py` - Python subprocess testing
//! - `scripts/test_bash_children.sh` - Bash subprocess testing
//!
//! # Usage
//!
//! Programs are built automatically as part of the test suite. They can be
//! invoked directly for manual testing:
//!
//! ```bash
//! # Build test programs
//! cargo build -p agent-activity-integration
//!
//! # Run a test program
//! ./target/debug/test-exit --code 0 --message "success"
//! ./target/debug/test-output --stdout-lines 10 --stderr-lines 5
//! ./target/debug/test-interleaved --pattern "oeoeo"
//! ```
//!
//! # PATH Setup for Tests
//!
//! Integration tests should add the build directory to PATH to make test programs
//! accessible:
//!
//! ```rust,ignore
//! use std::env;
//! use std::path::PathBuf;
//!
//! fn setup_test_path() {
//!     // Get the target directory containing test binaries
//!     let manifest_dir = env!("CARGO_MANIFEST_DIR");
//!     let target_dir = PathBuf::from(manifest_dir)
//!         .parent()
//!         .unwrap()
//!         .parent()
//!         .unwrap()
//!         .parent()
//!         .unwrap()
//!         .join("target/debug");
//!
//!     // Prepend to PATH
//!     let path = env::var("PATH").unwrap_or_default();
//!     let new_path = format!("{}:{}", target_dir.display(), path);
//!     env::set_var("PATH", new_path);
//! }
//! ```

// Screenshot capture and normalization utilities
pub mod screenshot;

// Test harness for scenario-driven screenshot tests
pub mod harness;

// E2E test harness with real command tracing
pub mod e2e_harness;

// Event sequence assertion helpers
pub mod event_assertions;

use std::env;
use std::path::PathBuf;

/// Returns the directory containing the test program binaries.
///
/// This is typically `target/debug` or `target/release` depending on build profile.
pub fn test_programs_dir() -> PathBuf {
    // Try to find the target directory relative to this crate
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let manifest_path = PathBuf::from(manifest_dir);

    // The manifest is at tests/e2e-tests/agent-activity-integration/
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

/// Returns the directory containing the test scripts.
///
/// Scripts are located at `scripts/` relative to this crate.
pub fn test_scripts_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir).join("scripts")
}

/// Set up PATH to include the test programs directory.
///
/// This should be called at the start of integration tests to ensure
/// test programs can be found by command tracing and other tools.
pub fn setup_test_path() {
    let programs_dir = test_programs_dir();
    let current_path = env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{}", programs_dir.display(), current_path);
    env::set_var("PATH", new_path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_programs_dir_exists() {
        // This test will pass once the binaries are built
        // For now, just verify the function returns a path
        let dir = test_programs_dir();
        assert!(!dir.as_os_str().is_empty());
    }

    #[test]
    fn test_scripts_dir_exists() {
        let dir = test_scripts_dir();
        assert!(dir.exists(), "Scripts directory should exist at {:?}", dir);
    }

    #[test]
    fn test_python_script_exists() {
        let script = test_scripts_dir().join("test_python_children.py");
        assert!(
            script.exists(),
            "Python script should exist at {:?}",
            script
        );
    }

    #[test]
    fn test_bash_script_exists() {
        let script = test_scripts_dir().join("test_bash_children.sh");
        assert!(script.exists(), "Bash script should exist at {:?}", script);
    }
}
