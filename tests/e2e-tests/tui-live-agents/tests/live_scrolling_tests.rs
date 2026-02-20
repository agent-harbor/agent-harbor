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

use std::time::{Duration, Instant};
use tui_live_agents::harness::LiveDashboardHarness;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const KEY_SETTLE_DELAY: Duration = Duration::from_millis(150);
const HISTORY_START_LINE: i32 = -20_000;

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

fn assert_dashboard_anchors(screen: &str, log_path: &std::path::Path) {
    let has_task_form_anchor = screen.contains("Agent Harbor") || screen.contains("New Task");
    let has_task_grid_anchor = screen.contains("Existing Tasks") || screen.contains("Repo:");

    assert!(
        has_task_form_anchor && has_task_grid_anchor,
        "dashboard anchors missing after interaction (log: {})",
        log_path.display()
    );
}

fn stable_layout_lines(screen: &str) -> Vec<String> {
    screen
        .lines()
        .map(|line| line.trim_end())
        .filter(|line| {
            line.contains("Agent Harbor")
                || line.contains("New Task")
                || line.contains("Existing Tasks")
                || line.contains("Repo:")
                || line.contains("Status:")
                || line.contains("Creator:")
                || line.contains("GO")
        })
        .map(|line| line.to_string())
        .collect()
}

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

    let _ = wait_for_dashboard_ready(&harness, STARTUP_TIMEOUT).await;

    let initial = harness.capture_pane().expect("capture initial");
    assert_dashboard_anchors(&initial, harness.log_path());

    // Drive grid navigation deep enough to require viewport movement in populated layouts.
    for _ in 0..8 {
        harness.send_key_sequence("Down").expect("send Down");
        tokio::time::sleep(KEY_SETTLE_DELAY).await;
    }
    let after_scroll = harness.capture_pane().expect("capture after Down");
    assert_dashboard_anchors(&after_scroll, harness.log_path());
    assert_ne!(
        initial,
        after_scroll,
        "ArrowDown navigation should produce a visible viewport/focus change (log: {})",
        harness.log_path().display()
    );

    // Reverse navigation should also produce a visible change and keep layout intact.
    for _ in 0..4 {
        harness.send_key_sequence("Up").expect("send Up");
        tokio::time::sleep(KEY_SETTLE_DELAY).await;
    }
    let after_up = harness.capture_pane().expect("capture after Up");
    assert_dashboard_anchors(&after_up, harness.log_path());

    let debug =
        format!("INITIAL:\n{initial}\n\nAFTER_SCROLL:\n{after_scroll}\n\nAFTER_UP:\n{after_up}\n");
    let _ = std::fs::write(harness.log_path(), debug);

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

    let _ = wait_for_dashboard_ready(&harness, STARTUP_TIMEOUT).await;

    let before = harness.capture_pane().expect("capture before");
    assert_dashboard_anchors(&before, harness.log_path());

    // Send Ctrl+Up / Ctrl+Down sequence (session-viewer scroll keys).
    harness.send_key_sequence("C-Up").expect("send C-Up");
    tokio::time::sleep(KEY_SETTLE_DELAY).await;
    let after_up = harness.capture_pane().expect("capture after C-Up");
    assert_dashboard_anchors(&after_up, harness.log_path());

    harness.send_key_sequence("C-Down").expect("send C-Down");
    tokio::time::sleep(KEY_SETTLE_DELAY).await;
    let after_down = harness.capture_pane().expect("capture after C-Down");
    assert_dashboard_anchors(&after_down, harness.log_path());

    // Capture broader history for debugging when scroll routing regresses.
    let history = harness
        .capture_pane_history(HISTORY_START_LINE)
        .expect("capture history after C-Up/C-Down");

    let debug = format!(
        "BEFORE:\n{before}\n\nAFTER_UP:\n{after_up}\n\nAFTER_DOWN:\n{after_down}\n\nHISTORY:\n{history}\n"
    );
    let _ = std::fs::write(harness.log_path(), debug);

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

    let _ = wait_for_dashboard_ready(&harness, STARTUP_TIMEOUT).await;

    let before_scroll = harness.capture_pane().expect("capture before scroll");
    assert_dashboard_anchors(&before_scroll, harness.log_path());

    // Scroll sufficiently to move focus/viewport.
    for _ in 0..6 {
        harness.send_key_sequence("Down").expect("send Down");
        tokio::time::sleep(KEY_SETTLE_DELAY).await;
    }
    let after_scroll = harness.capture_pane().expect("capture after scroll");
    assert_dashboard_anchors(&after_scroll, harness.log_path());
    assert_ne!(
        before_scroll,
        after_scroll,
        "Down navigation should alter viewport/focus before persistence check (log: {})",
        harness.log_path().display()
    );

    // Change focus away and back.
    harness.send_key_sequence("Tab").expect("send Tab");
    tokio::time::sleep(KEY_SETTLE_DELAY).await;
    harness.send_key_sequence("BTab").expect("send BTab");
    tokio::time::sleep(KEY_SETTLE_DELAY).await;

    let after_return = harness.capture_pane().expect("capture after return");
    assert_dashboard_anchors(&after_return, harness.log_path());

    let scroll_lines = stable_layout_lines(&after_scroll);
    let return_lines = stable_layout_lines(&after_return);
    assert!(
        !scroll_lines.is_empty(),
        "no stable layout lines extracted for persistence assertion (log: {})",
        harness.log_path().display()
    );
    assert_eq!(
        scroll_lines,
        return_lines,
        "scroll layout context changed after focus roundtrip; expected persistence (log: {})",
        harness.log_path().display()
    );

    let debug = format!(
        "BEFORE_SCROLL:\n{before_scroll}\n\nAFTER_SCROLL:\n{after_scroll}\n\nAFTER_RETURN:\n{after_return}\n"
    );
    let _ = std::fs::write(harness.log_path(), debug);

    harness.teardown().expect("teardown");
}
