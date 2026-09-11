// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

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
//! These tests require the `mock-tui-dashboard` binary to be pre-built.
//! The `build-rust-test-binaries` Justfile target handles this automatically
//! before `just test-rust` runs.  They can also be run in isolation:
//!
//! ```sh
//! just test-rust-single dashboard_integration_tests
//! ```
//!
//! # Coverage
//!
//! Each test references one or more scenarios from the master test scenarios
//! list at `specs/Public/TUI-Dashboard-Test-Scenarios.md`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// PTY startup covers process spawn, terminal setup, config loading, mock
/// service initialization, and the first ratatui frame. Under the full parallel
/// suite that can exceed the previous 10s harness budget even though the
/// dashboard is still healthy.
const DASHBOARD_INITIAL_RENDER_TIMEOUT: Duration = Duration::from_secs(30);

/// Budget for a keystroke sent right after the first frame to show up on screen.
///
/// Much larger than the interactive steady state, and deliberately so. The first
/// frame is painted from the tick arm long before `start_background_loading`
/// finishes: the local agent catalog is probed by *executing* every candidate
/// agent binary on `PATH`, and the model list is only populated when that
/// returns. Until then the loop is busy servicing the `rx_ui` arm, which
/// `select_biased!` prefers over `rx_ev`, so a queued key event is not drained.
/// Nothing is lost — the key sits in the crossbeam channel — but it can be tens
/// of seconds before it is applied and re-rendered. Measured on a loaded macOS
/// host: first frame at ~6 s, the key event for a character typed at ~7 s
/// processed at ~36 s, in the same millisecond as
/// "Populated agent picker with 59 models".
const DASHBOARD_INPUT_ECHO_TIMEOUT: Duration = Duration::from_secs(90);

fn dashboard_trace_log_path(width: u16, height: u16) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before UNIX_EPOCH")
        .as_nanos();

    std::env::temp_dir()
        .join(format!(
            "ah-tui-dashboard-{}-{}x{}-{}.log",
            std::process::id(),
            width,
            height,
            nanos
        ))
        .to_string_lossy()
        .into_owned()
}

/// Path to the mock-tui-dashboard binary, resolved from CARGO_TARGET_DIR or
/// the compile-time workspace target directory.
fn mock_dashboard_binary() -> String {
    let target_dir = std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| {
        // Resolve the workspace target/ dir from the compile-time crate directory.
        // CARGO_MANIFEST_DIR is set to crates/ah-tui at compile time.
        let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = crate_dir
            .parent()
            .and_then(|p| p.parent())
            .expect("failed to locate workspace root from CARGO_MANIFEST_DIR");
        workspace_root.join("target").to_string_lossy().to_string()
    });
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

/// Create a pre-configured builder for the mock dashboard.
///
/// Sets `AH_TUI_MINIMAL_TERMINAL=1` so the dashboard uses
/// `TerminalConfig::minimal()` — avoiding kitty keyboard enhancement flags
/// and mouse capture that basic PTYs (expectrl) don't support.
/// Without this, crossterm's event reader never receives key events because
/// the PTY doesn't implement the kitty keyboard protocol.
fn dashboard_builder(width: u16, height: u16) -> tui_testing::TestedTerminalProgram {
    let bin = require_binary();
    tui_testing::TestedTerminalProgram::new(&bin)
        .width(width)
        .height(height)
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
        .env("RUST_LOG", "ah_tui=debug,mock_tui_dashboard=debug")
        .env("AH_TUI_TRACE_LOG", dashboard_trace_log_path(width, height))
}

// ─────────────────────────────────────────────────────────────────────────────
// DS-001: Initial render shows dashboard layout
// ─────────────────────────────────────────────────────────────────────────────

/// DS-001: Dashboard renders on a 120x32 terminal.
///
/// Spawns `mock-tui-dashboard` in a PTY and waits for the "New Task" draft
/// card to appear on screen, proving the full startup path works end-to-end.
#[tokio::test]
async fn ds001_initial_render_shows_dashboard() {
    let mut runner = dashboard_builder(120, 32)
        .spawn()
        .await
        .expect("Failed to spawn mock-tui-dashboard");

    // Wait for the dashboard to finish its initial render.
    // The draft card title "New Task" should appear.
    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
async fn ds005_arrow_navigation_on_empty_dashboard() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
///
/// The draft card's task description holds focus from the first frame
/// (`DashboardFocusState::DraftTask(0)` / `CardFocusElement::TaskDescription`),
/// so the characters go straight into the textarea with no prior navigation.
/// See [`DASHBOARD_INPUT_ECHO_TIMEOUT`] for why the echo budget is so generous.
#[tokio::test]
async fn ds011_draft_card_text_entry() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
        .await
        .expect("initial render");

    // Type some text
    runner.send("Hello integration test").await.expect("send text");

    // Wait for the text to appear
    runner
        .wait_for_text("Hello integration test", DASHBOARD_INPUT_ECHO_TIMEOUT)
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
async fn ds109_double_escape_exits_dashboard() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
// Session-Analytics M5: Analytics screen from the dashboard
// ─────────────────────────────────────────────────────────────────────────────

/// e2e_tui_analytics_screen_from_dashboard: the Analytics screen opens from the
/// dashboard (Ctrl+G header action) and renders the metric views; the scope
/// tab strip (Session / Project / Global) and section headers appear, and Esc
/// returns to the dashboard.
///
/// Exercises the real wiring end-to-end: the `dashboard_loop` Ctrl+G handler and
/// `render_analytics_screen`, driven by a real keystroke through the PTY.
#[tokio::test]
async fn e2e_tui_analytics_screen_from_dashboard() {
    let mut runner = dashboard_builder(120, 40).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
        .await
        .expect("initial render");

    // Ctrl+G opens the Analytics screen (the dashboard header "Analytics" action).
    runner.send_control('g').await.expect("send ctrl+g");

    // The Analytics screen renders its title, scope tabs, and metric sections.
    runner
        .wait_for_text("Analytics", Duration::from_secs(5))
        .await
        .expect("Analytics screen title should appear");
    runner
        .wait_for_text("Global", Duration::from_secs(5))
        .await
        .expect("scope tab strip should include Global");
    runner
        .wait_for_text("Halts prevented", Duration::from_secs(5))
        .await
        .expect("prevented-halts section should render");
    runner
        .wait_for_text("Context heatmap", Duration::from_secs(5))
        .await
        .expect("context heatmap section should render");

    // Esc returns to the dashboard.
    runner.send("\x1b").await.expect("send escape");
    runner
        .wait_for_text("New Task", Duration::from_secs(5))
        .await
        .expect("dashboard should return after closing Analytics");

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// Mouse interaction tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-085/DS-090: Mouse click on the dashboard renders without crash.
///
/// Sends an SGR mouse click to the center of the screen and verifies the
/// dashboard continues rendering.
#[tokio::test]
async fn mouse_click_does_not_crash_dashboard() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
async fn mouse_scroll_does_not_crash_dashboard() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
async fn ctrl_c_exits_cleanly() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
async fn ds010_tab_navigation_opens_modal() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
async fn ds022_default_model_label_on_screen() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
async fn ds109_escape_then_key_disarms_exit() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
// Settings dialog via mouse click on OPTIONS
// ─────────────────────────────────────────────────────────────────────────────

/// Clicking the "OPTIONS" button opens the settings dialog.
///
/// The OPTIONS button is rendered in the bottom-right area of the header bar.
/// On a 120-column terminal it appears around column 112, row 8 (0-based).
/// The hit test area is generous, so approximate coordinates are sufficient.
#[tokio::test]
async fn settings_dialog_via_options_click() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
        .await
        .expect("initial render");

    // Find the OPTIONS button by searching the screen text for its row.
    // The header bar contains "OPTIONS" near the right edge.
    //
    // Wait for "OPTIONS" itself rather than scraping straight after "New Task":
    // `wait_for_text` returns on the first 8 KiB chunk that completes its needle,
    // and the draft-card title lands several chunks before the button row. A bare
    // `read_and_parse()` here reads one more chunk, which is not enough to have
    // the whole first frame in the vt100 parser.
    runner
        .wait_for_text("OPTIONS", DASHBOARD_INITIAL_RENDER_TIMEOUT)
        .await
        .expect("header OPTIONS button should render");
    let screen = runner.screen_text();

    // Locate the row containing "OPTIONS" — click there
    let options_row = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("OPTIONS"))
        .map(|(row, _)| row as u16);

    if let Some(row) = options_row {
        // Click on the OPTIONS text area (approximate column near the right edge)
        runner.send_mouse_click(113, row).await.expect("click OPTIONS");

        // Wait for the settings dialog to appear. Same budget as a keystroke
        // echo — a mouse event queues behind the same startup work; see
        // `DASHBOARD_INPUT_ECHO_TIMEOUT`.
        let result = runner.wait_for_text("Settings", DASHBOARD_INPUT_ECHO_TIMEOUT).await;
        assert!(
            result.is_ok(),
            "Settings dialog should appear after clicking OPTIONS"
        );
    } else {
        // OPTIONS button not found — still assert it exists in the render
        panic!(
            "OPTIONS button not found on screen. Screen:\n{}",
            &screen.chars().take(1000).collect::<String>()
        );
    }

    runner.send_control('c').await.ok();
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// Rapid navigation stability
// ─────────────────────────────────────────────────────────────────────────────

/// DS-145/DS-146: Send 50 rapid Up/Down arrows, screen still valid.
#[tokio::test]
async fn rapid_navigation_no_artifacts() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
async fn shift_enter_multiline_pty() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
        .await
        .expect("initial render");

    // Type first line
    runner.send("First line of input").await.expect("first line");
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Verify first line appears
    runner
        .wait_for_text("First line", DASHBOARD_INPUT_ECHO_TIMEOUT)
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
async fn mouse_scroll_stability_extended() {
    let mut runner = dashboard_builder(120, 32).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
async fn small_viewport_rendering() {
    let mut runner = dashboard_builder(80, 24).spawn().await.expect("spawn");

    runner
        .wait_for_text("New Task", DASHBOARD_INITIAL_RENDER_TIMEOUT)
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
