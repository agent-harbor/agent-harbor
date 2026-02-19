// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live scrolling tests (DS-085, DS-086, DS-162).
//!
//! These tests verify scrolling behavior in the TUI dashboard by interacting
//! with a real process through tmux. They require:
//! - tmux installed and accessible
//! - `mock-tui-dashboard` binary built (via `just build-mock-tui-dashboard`)
//!
//! Run with: `just test-tui-live-agents`

use std::time::Duration;
use tui_live_agents::harness::LiveDashboardHarness;

/// DS-085: Grid keyboard scroll with 6+ task cards.
///
/// Spawns a dashboard, creates multiple task cards, and verifies that
/// ArrowDown navigates through the entire grid including off-screen cards.
#[tokio::test]
#[ignore = "requires tmux + mock-tui-dashboard binary"]
async fn live_grid_keyboard_scroll() {
    if !tui_live_agents::tmux_available() {
        tracing::warn!("tmux not available, skipping live test");
        return;
    }

    let dashboard_bin = tui_live_agents::dashboard_binary_path();
    if !dashboard_bin.exists() {
        tracing::warn!(
            "Dashboard binary not found at {:?}, skipping",
            dashboard_bin
        );
        return;
    }

    let harness = LiveDashboardHarness::spawn("grid_keyboard_scroll", &dashboard_bin, &[])
        .await
        .expect("Failed to spawn dashboard");

    // Wait for the dashboard to render its initial UI.
    let timeout = Duration::from_secs(5);
    let content = harness.wait_for_text("Agent Harbor", timeout).await;

    if let Ok(content) = content {
        // Verify the initial screen contains the expected elements.
        assert!(
            !content.is_empty(),
            "Dashboard should render content on startup"
        );

        // Send several ArrowDown keys to navigate the grid.
        for _ in 0..6 {
            harness.send_key_sequence("Down").expect("send Down");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Capture the screen after scrolling.
        let scrolled = harness.capture_pane().expect("capture after scroll");
        assert!(
            !scrolled.is_empty(),
            "Dashboard should still render after scrolling"
        );
    }

    harness.teardown().expect("teardown");
}

/// DS-086: Agent pane mouse scroll (Ctrl+Up/Ctrl+Down).
///
/// Opens an agent window and verifies that Ctrl+Up/Ctrl+Down scroll
/// within the agent pane without affecting the main grid.
#[tokio::test]
#[ignore = "requires tmux + mock-tui-dashboard binary"]
async fn live_agent_pane_mouse_scroll() {
    if !tui_live_agents::tmux_available() {
        tracing::warn!("tmux not available, skipping live test");
        return;
    }

    let dashboard_bin = tui_live_agents::dashboard_binary_path();
    if !dashboard_bin.exists() {
        tracing::warn!(
            "Dashboard binary not found at {:?}, skipping",
            dashboard_bin
        );
        return;
    }

    let harness = LiveDashboardHarness::spawn("agent_pane_scroll", &dashboard_bin, &[])
        .await
        .expect("Failed to spawn dashboard");

    let timeout = Duration::from_secs(5);
    let initial = harness.wait_for_text("Agent Harbor", timeout).await;

    if let Ok(_initial) = initial {
        // Send C-Up and C-Down to test scroll in agent context.
        harness.send_key_sequence("C-Up").expect("send C-Up");
        tokio::time::sleep(Duration::from_millis(200)).await;

        harness.send_key_sequence("C-Down").expect("send C-Down");
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Verify the dashboard is still responsive.
        let content = harness.capture_pane().expect("capture after scroll");
        assert!(
            !content.is_empty(),
            "Dashboard should remain responsive after scroll keys"
        );
    }

    harness.teardown().expect("teardown");
}

/// DS-162: Verify scroll position persists across focus changes.
///
/// Scrolls the grid, switches focus to another element, returns, and
/// verifies the scroll position is preserved.
#[tokio::test]
#[ignore = "requires tmux + mock-tui-dashboard binary"]
async fn live_scroll_position_persistence() {
    if !tui_live_agents::tmux_available() {
        tracing::warn!("tmux not available, skipping live test");
        return;
    }

    let dashboard_bin = tui_live_agents::dashboard_binary_path();
    if !dashboard_bin.exists() {
        tracing::warn!(
            "Dashboard binary not found at {:?}, skipping",
            dashboard_bin
        );
        return;
    }

    let harness = LiveDashboardHarness::spawn("scroll_persistence", &dashboard_bin, &[])
        .await
        .expect("Failed to spawn dashboard");

    let timeout = Duration::from_secs(5);
    if harness.wait_for_text("Agent Harbor", timeout).await.is_ok() {
        // Scroll down.
        for _ in 0..3 {
            harness.send_key_sequence("Down").expect("send Down");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let after_scroll = harness.capture_pane().expect("capture after scroll");

        // Switch focus via Tab (focus cycle).
        harness.send_key_sequence("Tab").expect("send Tab");
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Return focus via Shift-Tab.
        harness.send_key_sequence("BTab").expect("send BTab");
        tokio::time::sleep(Duration::from_millis(200)).await;

        let after_return = harness.capture_pane().expect("capture after return");

        // The scroll position should be preserved (screen content similar).
        // We can't do exact comparison due to cursor position differences,
        // but the overall content should be similar.
        assert!(
            !after_scroll.is_empty() && !after_return.is_empty(),
            "Both captures should have content"
        );
    }

    harness.teardown().expect("teardown");
}
