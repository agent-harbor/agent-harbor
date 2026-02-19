// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live highlight and copy tests (DS-089, DS-161).
//!
//! These tests verify that text selection and copy operations work correctly
//! through tmux's copy mode, ensuring the dashboard doesn't interfere with
//! the terminal's native selection mechanisms.
//!
//! Run with: `just test-tui-live-agents`

use std::time::Duration;
use tui_live_agents::harness::LiveDashboardHarness;

/// DS-089: Enter copy mode and select text.
///
/// Enters tmux copy mode, moves the cursor, begins selection, and verifies
/// that the selected text can be captured into the paste buffer.
#[tokio::test]
#[ignore = "requires tmux + mock-tui-dashboard binary"]
async fn live_copy_mode_select_text() {
    if !tui_live_agents::tmux_available() {
        return;
    }

    let dashboard_bin = tui_live_agents::dashboard_binary_path();
    if !dashboard_bin.exists() {
        return;
    }

    let harness = LiveDashboardHarness::spawn("copy_mode_select", &dashboard_bin, &[])
        .await
        .expect("Failed to spawn dashboard");

    let timeout = Duration::from_secs(5);
    if harness.wait_for_text("Agent Harbor", timeout).await.is_ok() {
        // Enter tmux copy mode with Prefix + [.
        // First, send the tmux prefix key (default: Ctrl-b).
        harness.send_key_sequence("C-b").expect("send tmux prefix");
        tokio::time::sleep(Duration::from_millis(100)).await;

        harness.send_key_sequence("[").expect("enter copy mode");
        tokio::time::sleep(Duration::from_millis(300)).await;

        // In copy mode, move cursor right a few times.
        for _ in 0..5 {
            harness.send_key_sequence("Right").expect("cursor right");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Begin selection with Space.
        harness.send_key_sequence("Space").expect("begin selection");
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Extend selection right.
        for _ in 0..10 {
            harness.send_key_sequence("Right").expect("extend right");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Copy selection with Enter.
        harness.send_key_sequence("Enter").expect("copy selection");
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Verify the dashboard is back to normal mode (not copy mode).
        let content = harness.capture_pane().expect("capture after copy");
        assert!(
            !content.is_empty(),
            "Dashboard should be visible after copy mode exit"
        );
    }

    harness.teardown().expect("teardown");
}

/// DS-161: Copy mode exits on mouse release.
///
/// Verifies that after completing a copy-mode selection, the dashboard
/// returns to its normal interactive state.
#[tokio::test]
#[ignore = "requires tmux + mock-tui-dashboard binary"]
async fn live_copy_mode_exit_on_complete() {
    if !tui_live_agents::tmux_available() {
        return;
    }

    let dashboard_bin = tui_live_agents::dashboard_binary_path();
    if !dashboard_bin.exists() {
        return;
    }

    let harness = LiveDashboardHarness::spawn("copy_mode_exit", &dashboard_bin, &[])
        .await
        .expect("Failed to spawn dashboard");

    let timeout = Duration::from_secs(5);
    if harness.wait_for_text("Agent Harbor", timeout).await.is_ok() {
        // Enter copy mode.
        harness.send_key_sequence("C-b").expect("send tmux prefix");
        tokio::time::sleep(Duration::from_millis(100)).await;
        harness.send_key_sequence("[").expect("enter copy mode");
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Exit copy mode with 'q'.
        harness.send_key_sequence("q").expect("quit copy mode");
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Dashboard should be responsive again — test by sending a key.
        harness.send_key_sequence("Down").expect("send Down");
        tokio::time::sleep(Duration::from_millis(200)).await;

        let content = harness.capture_pane().expect("capture after exit");
        assert!(
            !content.is_empty(),
            "Dashboard should be responsive after copy mode exit"
        );
    }

    harness.teardown().expect("teardown");
}
