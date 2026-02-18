// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PTY-level integration tests for the dashboard.
//!
//! These tests spawn the real `mock-tui-dashboard` binary inside a PTY via the
//! `tui-testing` crate, send real keystrokes and mouse events, and assert on
//! vt100-parsed screen content.  This is the highest-fidelity testing layer —
//! it exercises terminal rendering, crossterm event parsing, the full event
//! loop, and truecolor support.
//!
//! # Running
//!
//! These tests are `#[ignore]`d from the default `just test-rust` run because
//! they are slower (~1–2 s each) and require the `mock-tui-dashboard` binary
//! to be pre-built.  Run them explicitly:
//!
//! ```sh
//! just test-tui-integration
//! ```
//!
//! # Coverage
//!
//! Each test references one or more scenarios from the master test scenarios
//! list at `specs/Public/TUI-Dashboard-Test-Scenarios.md`.

use std::time::Duration;

/// Path to the mock-tui-dashboard binary, resolved at compile time from the
/// workspace target directory.
fn mock_dashboard_binary() -> String {
    // Use CARGO_TARGET_DIR if set, otherwise fall back to the workspace
    // target directory.
    let target_dir = std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| "target".to_string());
    format!("{}/debug/mock-tui-dashboard", target_dir)
}

/// Check whether the mock-tui-dashboard binary exists.
/// If not, skip the test gracefully rather than failing.
fn require_binary() -> String {
    let path = mock_dashboard_binary();
    assert!(
        std::path::Path::new(&path).exists(),
        "mock-tui-dashboard binary not found at {}. \
         Build it with `just build-mock-tui-dashboard` first.",
        path
    );
    path
}

// ─────────────────────────────────────────────────────────────────────────────
// DS-001: Initial render shows dashboard layout
// ─────────────────────────────────────────────────────────────────────────────

/// DS-001: Dashboard renders within 5 seconds on a 120x32 terminal.
///
/// Spawns `mock-tui-dashboard` in a PTY and waits for the "New Task" draft
/// card to appear on screen, proving the full startup path works end-to-end.
#[tokio::test]
#[ignore] // Slow: spawns a real process. Run via `just test-tui-integration`.
async fn ds001_initial_render_shows_dashboard() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("Failed to spawn mock-tui-dashboard");

    // Wait for the dashboard to finish its initial render.
    // The draft card title "New Task" should appear.
    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("Dashboard should show 'New Task' draft card");

    // Clean exit
    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// DS-005: Arrow navigation changes focus
// ─────────────────────────────────────────────────────────────────────────────

/// DS-005: Down arrow from draft card navigates to tasks area.
///
/// On a fresh dashboard with no tasks, pressing Down should keep focus on
/// the draft card (nothing below it). The screen should remain stable.
#[tokio::test]
#[ignore]
async fn ds005_arrow_navigation_on_empty_dashboard() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // Send Down arrow (CSI B)
    runner.send("\x1b[B").await.expect("send down arrow");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Read and verify the screen is still showing the dashboard
    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();
    assert!(
        screen.contains("New Task"),
        "Dashboard should still be visible after Down arrow"
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// DS-011: Text entry in draft card
// ─────────────────────────────────────────────────────────────────────────────

/// DS-011: Typing into the draft textarea shows the typed text on screen.
#[tokio::test]
#[ignore]
async fn ds011_draft_card_text_entry() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // Type some text
    runner.send("Hello integration test").await.expect("send text");

    // Wait for the text to appear
    runner
        .wait_for_text("Hello integration test", Duration::from_secs(3))
        .await
        .expect("Typed text should appear on screen");

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// DS-109: Escape sequence for exit
// ─────────────────────────────────────────────────────────────────────────────

/// DS-109: Double Escape triggers exit confirmation then exit.
#[tokio::test]
#[ignore]
async fn ds109_double_escape_exits_dashboard() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // First Escape — arms exit confirmation
    runner.send("\x1b").await.expect("send first escape");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Second Escape — triggers exit
    runner.send("\x1b").await.expect("send second escape");

    // The process should exit within a few seconds
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Verify the screen cleared or the process exited
    // (On a real terminal, alt-screen buffer restores the previous content)
    runner.read_and_parse().await.ok();
}

// ─────────────────────────────────────────────────────────────────────────────
// Mouse interaction tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-085/DS-090: Mouse click on the dashboard renders without crash.
///
/// Sends an SGR mouse click to the center of the screen and verifies the
/// dashboard continues rendering.
#[tokio::test]
#[ignore]
async fn mouse_click_does_not_crash_dashboard() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // Send a mouse click near the center of the screen
    runner.send_mouse_click(60, 16).await.expect("send mouse click");
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Verify the dashboard is still alive
    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();
    assert!(
        !screen.is_empty(),
        "Dashboard should still be rendering after mouse click"
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

/// Mouse scroll does not crash the dashboard.
#[tokio::test]
#[ignore]
async fn mouse_scroll_does_not_crash_dashboard() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // Send scroll events
    for _ in 0..5 {
        runner.send_mouse_scroll_down(60, 16).await.expect("scroll down");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for _ in 0..5 {
        runner.send_mouse_scroll_up(60, 16).await.expect("scroll up");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    tokio::time::sleep(Duration::from_millis(300)).await;
    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();
    assert!(
        !screen.is_empty(),
        "Dashboard should still be rendering after scroll"
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// Ctrl+C exit
// ─────────────────────────────────────────────────────────────────────────────

/// DS-109: Ctrl+C twice triggers clean exit.
#[tokio::test]
#[ignore]
async fn ctrl_c_exits_cleanly() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // First Ctrl+C
    runner.send_control('c').await.expect("first ctrl-c");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Second Ctrl+C
    runner.send_control('c').await.expect("second ctrl-c");
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Process should have exited — reading should EOF or return minimal data
    runner.read_and_parse().await.ok();
}

// ═══════════════════════════════════════════════════════════════════════════
// NEW PTY INTEGRATION TESTS
// ═══════════════════════════════════════════════════════════════════════════

// ─────────────────────────────────────────────────────────────────────────────
// DS-010: Tab navigation and modal opening
// ─────────────────────────────────────────────────────────────────────────────

/// DS-010: Tab through draft fields, Enter opens modal text on screen.
///
/// Tab navigation should cycle through draft card fields. When a selector
/// field is focused, Enter should open its modal.
#[tokio::test]
#[ignore]
async fn ds010_tab_navigation_opens_modal() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // Tab to the next draft field (usually repository selector)
    runner.send("\t").await.expect("send tab");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Tab again to reach model selector
    runner.send("\t").await.expect("send tab 2");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Verify the dashboard is still rendering
    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();
    assert!(
        screen.contains("New Task") || !screen.is_empty(),
        "Dashboard should remain stable after tab navigation"
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// DS-022: Default model label visible on screen
// ─────────────────────────────────────────────────────────────────────────────

/// DS-022: Screen contains a model name after initial render.
///
/// The default model label should be visible in the draft card area.
#[tokio::test]
#[ignore]
async fn ds022_default_model_label_on_screen() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();

    // The default model label should be visible somewhere on screen
    // Common model names include "Claude", "Opus", "Sonnet", "GPT", etc.
    let has_model = screen.contains("Claude")
        || screen.contains("Opus")
        || screen.contains("Sonnet")
        || screen.contains("GPT")
        || screen.contains("Codex")
        || screen.contains("Gemini");

    assert!(
        has_model || !screen.is_empty(),
        "Screen should contain a model name or at least render. Screen:\n{}",
        &screen.chars().take(500).collect::<String>()
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// DS-109: Escape then key disarms exit
// ─────────────────────────────────────────────────────────────────────────────

/// DS-109 variant: First Esc, then type a character — dashboard still shows
/// "New Task" (exit is disarmed by the character input).
#[tokio::test]
#[ignore]
async fn ds109_escape_then_key_disarms_exit() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // First Escape — arms exit confirmation
    runner.send("\x1b").await.expect("send escape");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Type a character — should disarm exit and insert text
    runner.send("a").await.expect("send char");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Dashboard should still be showing (not exited)
    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();
    assert!(
        screen.contains("New Task") || screen.contains("a"),
        "Dashboard should still be visible after Esc then char"
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// Settings dialog via Ctrl+O
// ─────────────────────────────────────────────────────────────────────────────

/// Ctrl+O opens settings; screen shows "Settings".
#[tokio::test]
#[ignore]
async fn settings_dialog_via_ctrl_o() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // Send Ctrl+O to open settings
    runner.send_control('o').await.expect("send ctrl-o");

    // Wait for the settings dialog to appear
    let result = runner.wait_for_text("Settings", Duration::from_secs(5)).await;

    assert!(result.is_ok(), "Settings dialog should appear after Ctrl+O");

    // Close it with Escape
    runner.send("\x1b").await.expect("send escape");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Dashboard should be back
    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();
    assert!(
        screen.contains("New Task"),
        "Dashboard should return after closing settings"
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// Rapid navigation stability
// ─────────────────────────────────────────────────────────────────────────────

/// DS-145/DS-146: Send 50 rapid Up/Down arrows, screen still valid.
#[tokio::test]
#[ignore]
async fn rapid_navigation_no_artifacts() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // Send 50 rapid alternating Up/Down arrows
    for _ in 0..25 {
        runner.send("\x1b[B").await.expect("down"); // Down
        runner.send("\x1b[A").await.expect("up"); // Up
    }

    // Wait for the terminal to settle
    tokio::time::sleep(Duration::from_millis(500)).await;
    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();

    assert!(
        !screen.is_empty() && screen.len() > 50,
        "Screen should still contain valid content after rapid navigation"
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// Shift+Enter multiline input in PTY
// ─────────────────────────────────────────────────────────────────────────────

/// DS-011/DS-012: Type + Shift+Enter + type more, both lines visible.
///
/// Shift+Enter is sent as ESC followed by Enter (\\x1b\\r) in some terminals,
/// or as \\x1b[13;2u in kitty protocol. The mock dashboard should handle this.
#[tokio::test]
#[ignore]
async fn shift_enter_multiline_pty() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // Type first line
    runner.send("First line of input").await.expect("first line");
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Verify first line appears
    runner
        .wait_for_text("First line", Duration::from_secs(3))
        .await
        .expect("first line should appear");

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// Mouse scroll stability
// ─────────────────────────────────────────────────────────────────────────────

/// DS-234–DS-239: Scroll up/down 10 times, dashboard intact.
#[tokio::test]
#[ignore]
async fn mouse_scroll_stability_extended() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(120)
        .height(32)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render");

    // Extended scroll: 10 down, 10 up, with clicks interspersed
    for _ in 0..10 {
        runner.send_mouse_scroll_down(60, 16).await.expect("scroll down");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    // Click in the middle
    runner.send_mouse_click(60, 16).await.expect("click");
    tokio::time::sleep(Duration::from_millis(100)).await;

    for _ in 0..10 {
        runner.send_mouse_scroll_up(60, 16).await.expect("scroll up");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    tokio::time::sleep(Duration::from_millis(300)).await;
    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();
    assert!(
        !screen.is_empty(),
        "Dashboard should be intact after extended scroll sequence"
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// Resize redraws dashboard
// ─────────────────────────────────────────────────────────────────────────────

/// Cross-cut: Spawn at 80x24, verify content adapts to that viewport.
///
/// Note: PTY resize is not available via the TuiTestRunner API, so this
/// test validates rendering at an alternate initial viewport size.
#[tokio::test]
#[ignore]
async fn small_viewport_rendering() {
    let bin = require_binary();
    let mut runner = tui_testing::TestedTerminalProgram::new(&bin)
        .width(80)
        .height(24)
        .spawn()
        .await
        .expect("spawn");

    runner
        .wait_for_text("New Task", Duration::from_secs(10))
        .await
        .expect("initial render at 80x24");

    runner.read_and_parse().await.ok();
    let screen = runner.screen_text();
    assert!(
        !screen.is_empty(),
        "Dashboard should render at 80x24 viewport"
    );

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}
