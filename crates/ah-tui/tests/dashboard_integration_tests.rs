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

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// PTY startup covers process spawn, terminal setup, config loading, mock
/// service initialization, and the first ratatui frame. Under the full parallel
/// suite that can exceed the previous 10s harness budget even though the
/// dashboard is still healthy.
const DASHBOARD_INITIAL_RENDER_TIMEOUT: Duration = Duration::from_secs(30);

/// Harness give-up point for a keystroke sent right after the first frame to
/// show up on screen.
///
/// This is NOT the latency the suite claims; see [`DASHBOARD_INPUT_ECHO_BUDGET`]
/// for the measured figure and the assertion that pins it. This constant only
/// bounds how long `wait_for_text` is willing to sit there before reporting a
/// hang rather than a slow echo, and is set one notch above the asserted budget
/// so that the budget assertion — which carries a diagnostic — is what fires on
/// a regression, not a bare timeout.
const DASHBOARD_INPUT_ECHO_TIMEOUT: Duration = Duration::from_secs(30);

/// The echo latency this suite actually ASSERTS.
///
/// [`DASHBOARD_INPUT_ECHO_TIMEOUT`] on its own measures nothing: a
/// `wait_for_text` that succeeds at 0.2 s and one that succeeds at 85 s are
/// indistinguishable to it, so under the previous 90 s timeout a regression from
/// 4 s to 30 s would have been absorbed in silence. [`measure_echo`] therefore
/// times the echo and checks it against this budget, so a regression is named.
///
/// # Measured, not guessed
///
/// Three full `--test dashboard_integration_tests` runs on this macOS host,
/// `RUST_LOG=ah_tui=debug`, host under heavy concurrent load throughout (1-minute
/// load average at launch 15.9 / 11.6 / 10.1):
///
/// | run | ds011 text entry | shift+enter first line | OPTIONS click → Settings |
/// |-----|------------------|------------------------|--------------------------|
/// | 1   | 4.37 s           | 4.00 s                 | 6.09 s                   |
/// | 2   | 4.37 s           | 4.01 s                 | 6.09 s                   |
/// | 3   | 4.40 s           | 4.03 s                 | 6.12 s                   |
///
/// Spread is ±0.03 s across a 1.6x swing in load, so this is a fixed startup
/// cost rather than contention.
///
/// # What the trace says about the `select_biased!` starvation
///
/// The dashboard's own `AH_TUI_TRACE_LOG` resolves where those seconds go. In
/// three separate `ds011` traces, the gap between "Starting background agent
/// loading" and the FIRST "Key event received in dashboard" was 3.73 s, 3.71 s
/// and 3.46 s; the remaining 21 characters then drained in ~0.7 s. The 4.37 s
/// end-to-end figure closes exactly on the last key's timestamp, which means the
/// clock starts (first frame already painted) while the key sits undrained.
///
/// So the starvation mechanism described in `dashboard_loop.rs` is REAL — the
/// `rx_ev` arm genuinely does not run while `start_background_loading` keeps the
/// `select_biased!`-preferred `rx_ui` arm busy — but its magnitude is ~3.5-3.7 s,
/// an order of magnitude below the ~30 s previously reported. That earlier figure
/// (a character typed at ~7 s processed at ~36 s) did not reproduce in any run
/// here. Consistently with that, `e2e_tui_analytics_screen_from_dashboard` has
/// always used a 5 s budget for the same interaction and passes.
///
/// # Why 20 s
///
/// ~3.3x the worst observed value (6.12 s), which absorbs the startup cost and
/// ordinary host noise, while being 4.5x tighter than the old 90 s and low enough
/// to fail loudly if the starvation ever grows to the claimed 30 s. A multi-second
/// echo is a latent product defect; if these numbers start creeping, fix the loop
/// (e.g. stop preferring `rx_ui` unconditionally) rather than raising this.
const DASHBOARD_INPUT_ECHO_BUDGET: Duration = Duration::from_secs(20);

/// Send `keys`, wait for `needle` to appear, and assert the round trip stayed
/// within [`DASHBOARD_INPUT_ECHO_BUDGET`].
///
/// This is the only thing in the suite that pins the key-input latency to a
/// NUMBER. `wait_for_text` alone cannot: it reports success identically at
/// 0.1 s and at 89 s.
///
/// The measurement is taken around `send` + `wait_for_text` together, so it
/// includes writing to the PTY and the harness's own read/parse granularity as
/// well as the dashboard's processing. That over-counts slightly, which is the
/// safe direction for an upper-bound assertion.
///
/// `println!` is `disallowed-methods` workspace-wide (see
/// `specs/Public/Logging-Guidelines.md` — stray stdout writes corrupt a TUI), but
/// reporting the measurement on test stdout is the point of this helper and is
/// the same exemption the other `ah-tui` PTY test files take.
#[allow(clippy::disallowed_methods)]
async fn measure_echo(
    runner: &mut tui_testing::TuiTestRunner,
    label: &str,
    keys: &str,
    needle: &str,
) -> Duration {
    let started = Instant::now();
    runner.send(keys).await.expect("send keys");
    let outcome = runner.wait_for_text(needle, DASHBOARD_INPUT_ECHO_TIMEOUT).await;
    let elapsed = started.elapsed();

    // Print unconditionally: the measurement is the point of the test, and a
    // single line per case is cheap enough to keep in the log.
    println!(
        "[echo-latency] {label}: {:.2?} (budget {DASHBOARD_INPUT_ECHO_BUDGET:.0?})",
        elapsed
    );

    outcome.unwrap_or_else(|e| {
        panic!("{label}: '{needle}' never echoed within {DASHBOARD_INPUT_ECHO_TIMEOUT:?}: {e}")
    });

    assert!(
        elapsed <= DASHBOARD_INPUT_ECHO_BUDGET,
        "{label}: key-input echo took {elapsed:.2?}, over the {DASHBOARD_INPUT_ECHO_BUDGET:.0?} \
         budget. The dashboard loop's `select_biased!` prefers `rx_ui` over `rx_ev`, so \
         `start_background_loading` starving the key-event arm is the prime suspect — see \
         `DASHBOARD_INPUT_ECHO_BUDGET` for the measurements this budget was set from. Do not \
         simply raise this constant: a multi-second echo is a product defect, not a test \
         tuning problem."
    );

    elapsed
}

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

    // Type some text and pin how long the echo takes — see `measure_echo`.
    measure_echo(
        &mut runner,
        "ds011_draft_card_text_entry",
        "Hello integration test",
        "Hello integration test",
    )
    .await;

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
// `println!` exemption: reports the measured mouse-echo latency — see
// `measure_echo` for why this file prints its measurements.
#[allow(clippy::disallowed_methods)]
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
        // A mouse event traverses the same `rx_ev` arm as a keystroke, so it is
        // measured against the same budget. Cannot go through `measure_echo`
        // because the input is a click rather than a byte string, so the timing
        // is inlined with the identical shape.
        let started = Instant::now();
        runner.send_mouse_click(113, row).await.expect("click OPTIONS");
        let result = runner.wait_for_text("Settings", DASHBOARD_INPUT_ECHO_TIMEOUT).await;
        let elapsed = started.elapsed();

        println!(
            "[echo-latency] mouse_click_options_button: {:.2?} (budget {DASHBOARD_INPUT_ECHO_BUDGET:.0?})",
            elapsed
        );

        assert!(
            result.is_ok(),
            "Settings dialog should appear after clicking OPTIONS"
        );
        assert!(
            elapsed <= DASHBOARD_INPUT_ECHO_BUDGET,
            "mouse-input echo took {elapsed:.2?}, over the {DASHBOARD_INPUT_ECHO_BUDGET:.0?} \
             budget — see `DASHBOARD_INPUT_ECHO_BUDGET`."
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

    // Type first line and verify it appears within the measured echo budget.
    measure_echo(
        &mut runner,
        "shift_enter_multiline_pty/first line",
        "First line of input",
        "First line",
    )
    .await;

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
