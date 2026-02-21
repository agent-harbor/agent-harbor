// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live TUI Agent Test Suite
//!
//! This crate provides integration tests that interact with a real TUI dashboard
//! process through tmux. Unlike the headless ViewModel tests, these tests exercise
//! the full rendering pipeline, PTY forwarding, and terminal emulation.
//!
//! # Architecture
//!
//! ```text
//! ┌──────────────┐     ┌──────────────────────┐     ┌─────────────────────┐
//! │  Test Code   │────▶│  LiveDashboardHarness │────▶│  tmux session       │
//! │  (assertions)│     │  (send-keys, capture) │     │  (isolated socket)  │
//! └──────────────┘     └──────────────────────┘     └─────────┬───────────┘
//!                                                              │
//!                                                              ▼
//!                                                    ┌─────────────────────┐
//!                                                    │  Dashboard binary   │
//!                                                    │  (mock-tui or real) │
//!                                                    └─────────────────────┘
//! ```
//!
//! # Test Categories
//!
//! 1. **Scrolling** — grid keyboard scroll, agent pane mouse scroll
//! 2. **Keyboard** — F1 return, Tab forwarding, arrow forwarding, Esc exit
//! 3. **Paste** — large paste, multiline paste, dashboard textarea paste
//! 4. **Highlight/Copy** — click-drag copy, copy mode exit
//! 5. **Arena** — two mock agents, keep winner, stop both
//!
//! # Running
//!
//! ```bash
//! just test-tui-live-agents
//! ```
//!
//! By default, tests use the `mock-tui-dashboard` binary for deterministic behavior.
//! Set `ANTHROPIC_API_KEY` or `OPENAI_API_KEY` for real agent tests.

pub mod authenticated;
pub mod harness;

/// Check if tmux is available on the system.
pub fn tmux_available() -> bool {
    std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Check if the mock-tui-dashboard binary is available.
pub fn mock_dashboard_available() -> bool {
    let binary = dashboard_binary_path();
    binary.exists()
}

fn workspace_target_debug_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent() // tests/e2e-tests
        .and_then(|p| p.parent()) // tests
        .and_then(|p| p.parent()) // workspace root
        .expect("Failed to find workspace root")
        .join("target")
        .join("debug")
}

/// Get the path to the dashboard binary to use for tests.
///
/// Prefers `mock-tui-dashboard` (deterministic, fast startup).
/// Falls back to `ah` binary in the same target directory.
pub fn dashboard_binary_path() -> std::path::PathBuf {
    let mock_path = workspace_target_debug_dir().join("mock-tui-dashboard");

    if mock_path.exists() {
        return mock_path;
    }

    // Fall back to `ah` binary in the same target directory.
    real_dashboard_binary_path()
}

/// Get the path to the real `ah` dashboard binary (non-mock).
pub fn real_dashboard_binary_path() -> std::path::PathBuf {
    workspace_target_debug_dir().join("ah")
}
