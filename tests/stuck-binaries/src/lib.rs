// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test binaries for stuck command scenarios in anti-halting E2E tests.
//!
//! This crate provides a collection of binary fixtures that simulate various types
//! of command hangs for testing the anti-halting system's detection and recovery
//! capabilities in end-to-end scenarios.
//!
//! # Available Binaries
//!
//! | Binary | Description | Expected Classification |
//! |--------|-------------|------------------------|
//! | `stuck_stdin` | Waits for stdin input | Interactive |
//! | `stuck_password` | Simulates password prompt | Interactive |
//! | `stuck_npm_init` | Simulates `npm init` without `-y` | Interactive |
//! | `stuck_deadlock` | Creates mutex deadlock | DeadlockOrContention |
//! | `stuck_network` | TCP connect to non-routable IP | Network |
//! | `stuck_busyloop` | Infinite CPU loop | BusyLoop |
//! | `stuck_fifo` | Reads from FIFO with no writer | FileIO |
//! | `stuck_resource` | Simulates resource exhaustion | ResourceWait |
//! | `stuck_output_flood` | Produces excessive output | BusyLoop (output overflow) |
//! | `stuck_agent_loop` | Repeatedly fails with same error | Pattern-based detection |
//!
//! # Ready Signaling
//!
//! All binaries use the ready signaling protocol from `ah-hang-diag-fixtures`:
//! - Print "READY\n" to stdout when entering the stuck state
//! - Optionally write to `READY_FILE` environment variable path
//!
//! # Usage in E2E Tests
//!
//! These binaries are designed to be executed by the E2E test infrastructure
//! to verify that:
//! 1. The anti-halting system correctly detects each hang type
//! 2. The correct classification is assigned
//! 3. Appropriate feedback is generated for the agent
//! 4. The agent receives and can act on the feedback
//!
//! # Reusing ah-hang-diag-fixtures
//!
//! This crate builds on top of `ah-hang-diag-fixtures` for core functionality:
//! - Ready signaling protocol
//! - Common hang patterns (stdin blocking, deadlock, network, busyloop)
//!
//! The additional binaries in this crate focus on E2E scenario-specific behaviors
//! like simulated prompts, output patterns, and agent loop detection.

// Deny unsafe unwrap/expect patterns for safety (following anti-halting conventions)
#![deny(clippy::unwrap_used, clippy::expect_used)]

// Re-export the ready signaling utilities from ah-hang-diag-fixtures
pub use ah_hang_diag_fixtures::{READY_FILE_ENV, READY_SIGNAL, signal_ready};

/// List of all available stuck binary names.
///
/// These are the names that can be used to spawn the binaries.
pub const STUCK_BINARY_NAMES: &[&str] = &[
    "stuck_stdin",
    "stuck_password",
    "stuck_npm_init",
    "stuck_deadlock",
    "stuck_network",
    "stuck_busyloop",
    "stuck_fifo",
    "stuck_resource",
    "stuck_output_flood",
    "stuck_agent_loop",
];

/// Expected classification for each stuck binary.
///
/// Maps binary names to their expected `BlockedCategory` classification.
/// This is used by E2E tests to verify classification accuracy.
pub fn expected_classification(binary_name: &str) -> &'static str {
    match binary_name {
        "stuck_stdin" => "Interactive",
        "stuck_password" => "Interactive",
        "stuck_npm_init" => "Interactive",
        "stuck_deadlock" => "DeadlockOrContention",
        "stuck_network" => "Network",
        "stuck_busyloop" => "BusyLoop",
        "stuck_fifo" => "FileIO",
        "stuck_resource" => "ResourceWait",
        "stuck_output_flood" => "BusyLoop", // Detected via output guard
        "stuck_agent_loop" => "Unknown",    // Pattern-based, not syscall-based
        _ => "Unknown",
    }
}

/// Expected feedback patterns for each stuck binary.
///
/// Returns patterns that should appear in the anti-halting feedback
/// message for each binary type.
pub fn expected_feedback_patterns(binary_name: &str) -> Vec<&'static str> {
    match binary_name {
        "stuck_stdin" => vec!["[AH-ANTI-HALT]", "waiting for input", "Interactive"],
        "stuck_password" => vec!["[AH-ANTI-HALT]", "password", "Interactive"],
        "stuck_npm_init" => {
            vec!["[AH-ANTI-HALT]", "Interactive", "npm init -y"]
        }
        "stuck_deadlock" => vec!["[AH-ANTI-HALT]", "deadlock", "DeadlockOrContention"],
        "stuck_network" => vec!["[AH-ANTI-HALT]", "Network", "timeout"],
        "stuck_busyloop" => vec!["[AH-ANTI-HALT]", "BusyLoop", "CPU"],
        "stuck_fifo" => vec!["[AH-ANTI-HALT]", "FileIO", "FIFO"],
        "stuck_resource" => vec!["[AH-ANTI-HALT]", "ResourceWait"],
        "stuck_output_flood" => vec!["[AH-ANTI-HALT]", "output", "truncated"],
        "stuck_agent_loop" => vec!["[AH-ANTI-HALT]", "repeated", "loop"],
        _ => vec!["[AH-ANTI-HALT]"],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_stuck_binary_names_count() {
        assert_eq!(STUCK_BINARY_NAMES.len(), 10);
    }

    #[test]
    fn test_all_binaries_have_classification() {
        for name in STUCK_BINARY_NAMES {
            let classification = expected_classification(name);
            assert!(
                !classification.is_empty(),
                "Binary {} should have a classification",
                name
            );
        }
    }

    #[test]
    fn test_all_binaries_have_feedback_patterns() {
        for name in STUCK_BINARY_NAMES {
            let patterns = expected_feedback_patterns(name);
            assert!(
                !patterns.is_empty(),
                "Binary {} should have feedback patterns",
                name
            );
            // All should include the anti-halt marker
            assert!(
                patterns.contains(&"[AH-ANTI-HALT]"),
                "Binary {} feedback should include [AH-ANTI-HALT] marker",
                name
            );
        }
    }
}
