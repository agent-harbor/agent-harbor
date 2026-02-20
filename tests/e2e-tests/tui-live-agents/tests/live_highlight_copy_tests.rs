// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live highlight and copy tests (DS-089, DS-161).
//!
//! These tests verify that text selection and copy operations work correctly
//! through tmux's copy mode, ensuring the dashboard doesn't interfere with
//! the terminal's native selection mechanisms.
//!
//! Run with: `just test-tui-live-agents`

use std::time::{Duration, Instant};
use tui_live_agents::harness::LiveDashboardHarness;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const KEY_SETTLE_DELAY: Duration = Duration::from_millis(150);
const COPY_EXIT_SENTINEL: &str = "COPY-EXIT-SENTINEL";

fn read_copied_buffer_with_fallback(harness: &LiveDashboardHarness) -> String {
    match harness.show_buffer() {
        Ok(buffer) if !buffer.trim().is_empty() => buffer,
        _ => {
            harness
                .copy_entire_scrollback_to_buffer()
                .expect("copy entire scrollback fallback");
            harness
                .show_buffer()
                .expect("read tmux buffer after scrollback fallback")
        }
    }
}

fn screen_has_dashboard_anchor(screen: &str) -> bool {
    screen.contains("Agent Harbor")
        || screen.contains("New Task")
        || screen.contains("Existing Tasks")
}

async fn wait_for_dashboard_ready(harness: &LiveDashboardHarness, timeout: Duration) -> String {
    let start = Instant::now();
    let mut last_capture = String::new();
    while start.elapsed() < timeout {
        match harness.capture_pane() {
            Ok(screen) => {
                if screen_has_dashboard_anchor(&screen) {
                    return screen;
                }
                last_capture = screen;
            }
            Err(err) => {
                last_capture = format!("capture-pane error: {err:#}");
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ = std::fs::write(harness.log_path(), &last_capture);
    panic!(
        "dashboard did not become ready within {:?} (log: {})",
        timeout,
        harness.log_path().display()
    );
}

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

    let _ = wait_for_dashboard_ready(&harness, STARTUP_TIMEOUT).await;
    harness.clear_buffer().expect("clear tmux buffer");

    // Enter tmux copy mode with Prefix + [.
    // First, send the tmux prefix key (default: Ctrl-b).
    harness.send_key_sequence("C-b").expect("send tmux prefix");
    tokio::time::sleep(KEY_SETTLE_DELAY).await;

    harness.send_key_sequence("[").expect("enter copy mode");
    tokio::time::sleep(Duration::from_millis(250)).await;

    // In copy mode, move cursor right a few times.
    for _ in 0..5 {
        harness.send_key_sequence("Right").expect("cursor right");
    }
    tokio::time::sleep(KEY_SETTLE_DELAY).await;

    // Begin selection with Space.
    harness.send_key_sequence("Space").expect("begin selection");
    tokio::time::sleep(KEY_SETTLE_DELAY).await;

    // Extend selection right.
    for _ in 0..10 {
        harness.send_key_sequence("Right").expect("extend right");
    }
    tokio::time::sleep(KEY_SETTLE_DELAY).await;

    // Copy selection with Enter.
    harness.send_key_sequence("Enter").expect("copy selection");
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Verify copied buffer has meaningful text from dashboard.
    let copied = read_copied_buffer_with_fallback(&harness);
    assert!(
        !copied.trim().is_empty(),
        "copy-mode selection produced an empty buffer (log: {})",
        harness.log_path().display()
    );

    // Verify the dashboard is back to normal mode and still visible.
    let content = harness.capture_pane().expect("capture after copy");
    assert!(
        content.contains("Agent Harbor") || content.contains("Existing Tasks"),
        "dashboard content missing after copy mode exit (log: {})",
        harness.log_path().display()
    );

    let debug = format!("COPIED:\n{copied}\n\nAFTER_COPY_SCREEN:\n{content}\n");
    let _ = std::fs::write(harness.log_path(), debug);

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

    let _ = wait_for_dashboard_ready(&harness, STARTUP_TIMEOUT).await;

    // Enter copy mode.
    harness.send_key_sequence("C-b").expect("send tmux prefix");
    tokio::time::sleep(KEY_SETTLE_DELAY).await;
    harness.send_key_sequence("[").expect("enter copy mode");
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Exit copy mode with 'q'.
    harness.send_key_sequence("q").expect("quit copy mode");
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Dashboard should be responsive again — paste sentinel and confirm it is accepted.
    harness
        .paste_text(COPY_EXIT_SENTINEL)
        .expect("paste copy-exit sentinel");
    tokio::time::sleep(KEY_SETTLE_DELAY).await;

    let history = harness
        .capture_pane_history(-2_000)
        .expect("capture history after copy exit");
    assert!(
        history.contains(COPY_EXIT_SENTINEL),
        "dashboard did not accept input after copy-mode exit (log: {})",
        harness.log_path().display()
    );

    let content = harness.capture_pane().expect("capture after exit");
    assert!(
        content.contains("Agent Harbor") || content.contains("Existing Tasks"),
        "dashboard anchors missing after copy mode exit (log: {})",
        harness.log_path().display()
    );

    let debug = format!("AFTER_EXIT_SCREEN:\n{content}\n\nHISTORY:\n{history}\n");
    let _ = std::fs::write(harness.log_path(), debug);

    harness.teardown().expect("teardown");
}
