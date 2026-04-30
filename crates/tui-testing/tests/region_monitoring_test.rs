// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `TuiTestRunner::region_text()` and
//! `wait_for_region_change()`.
//!
//! These tests spawn the `mock-session-viewer` binary inside a PTY and use the
//! region monitoring API to detect snapshot counter changes and verify that `▶`
//! indicators appear at the expected gutter positions.

use std::time::Duration;
use tui_testing::TestedTerminalProgram;

/// Resolve the path to the `mock-session-viewer` binary.
fn mock_viewer_binary() -> String {
    let target_dir = std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| {
        let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = crate_dir
            .parent()
            .and_then(|p| p.parent())
            .expect("failed to locate workspace root from CARGO_MANIFEST_DIR");
        workspace_root.join("target").to_string_lossy().to_string()
    });
    format!("{}/debug/mock-session-viewer", target_dir)
}

/// Check whether the mock-session-viewer binary exists; panic with a helpful
/// message if not.
fn require_binary() -> String {
    let path = mock_viewer_binary();
    assert!(
        std::path::Path::new(&path).exists(),
        "mock-session-viewer binary not found at {}. \
         Build it with `cargo build -p mock-session-viewer` first.",
        path,
    );
    path
}

/// Create a pre-configured builder for the mock session viewer.
///
/// Sets `AH_TUI_MINIMAL_TERMINAL=1` so the program avoids kitty keyboard
/// enhancement flags that basic PTYs (expectrl) don't support.
fn viewer_builder(width: u16, height: u16, snapshot_interval_ms: u64) -> TestedTerminalProgram {
    let bin = require_binary();
    TestedTerminalProgram::new(&bin)
        .width(width)
        .height(height)
        .arg("--snapshot-interval")
        .arg(snapshot_interval_ms.to_string())
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
}

/// Verify that `wait_for_text` detects the initial "Snapshots: 0" status bar
/// and that `region_text` can read the status bar content.
#[tokio::test]
async fn initial_render_shows_snapshot_counter() {
    let mut runner = viewer_builder(80, 24, 60_000) // very long interval — no auto-snapshots
        .spawn()
        .await
        .expect("Failed to spawn mock-session-viewer");

    // Wait for initial render
    runner
        .wait_for_text("Snapshots: 0", Duration::from_secs(10))
        .await
        .expect("Should display 'Snapshots: 0' in the status bar");

    // Read the status bar region (bottom row)
    let status_text = runner.region_text(0, 23, 80, 1);
    assert!(
        status_text.contains("Snapshots: 0"),
        "Status bar region should contain 'Snapshots: 0', got: {:?}",
        status_text,
    );

    // Clean exit
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

/// Verify that `wait_for_region_change` detects the status bar updating from
/// "Snapshots: 0" to "Snapshots: 1" when the first snapshot fires.
#[tokio::test]
async fn region_change_detects_snapshot_counter_increment() {
    let mut runner = viewer_builder(80, 24, 1000) // 1-second interval
        .spawn()
        .await
        .expect("Failed to spawn mock-session-viewer");

    // Wait for initial render
    runner
        .wait_for_text("Snapshots: 0", Duration::from_secs(10))
        .await
        .expect("Initial render with Snapshots: 0");

    // Monitor the status bar region for a change
    let new_status = runner
        .wait_for_region_change(0, 23, 80, 1, Duration::from_secs(5))
        .await
        .expect("Status bar should change when snapshot counter increments");

    assert!(
        new_status.contains("Snapshots: 1"),
        "After first snapshot, status bar should show 'Snapshots: 1', got: {:?}",
        new_status,
    );

    // Clean exit
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

/// Verify that `▶` indicators appear in the gutter at the expected lines
/// after two snapshots fire.
#[tokio::test]
async fn gutter_indicators_appear_at_expected_lines() {
    let mut runner = viewer_builder(80, 24, 1000) // 1-second interval
        .spawn()
        .await
        .expect("Failed to spawn mock-session-viewer");

    // Wait for initial render
    runner
        .wait_for_text("Snapshots: 0", Duration::from_secs(10))
        .await
        .expect("Initial render");

    // Wait for first snapshot
    runner
        .wait_for_text("Snapshots: 1", Duration::from_secs(5))
        .await
        .expect("First snapshot should fire");

    // Wait for second snapshot
    runner
        .wait_for_text("Snapshots: 2", Duration::from_secs(5))
        .await
        .expect("Second snapshot should fire");

    // Read the gutter column (first 2 chars of each row).
    // The main content area is rows 0..23 (row 23 is the status bar).
    // Indicator lines are at content rows 5 and 12.
    let gutter = runner.region_text(0, 0, 2, 23);
    let gutter_lines: Vec<&str> = gutter.lines().collect();

    // Check that row 5 has the ▶ indicator
    assert!(
        gutter_lines[5].contains('▶'),
        "Gutter row 5 should contain ▶ indicator, got: {:?}",
        gutter_lines[5],
    );

    // Check that row 12 has the ▶ indicator
    assert!(
        gutter_lines[12].contains('▶'),
        "Gutter row 12 should contain ▶ indicator, got: {:?}",
        gutter_lines[12],
    );

    // Check that row 0 does NOT have an indicator
    assert!(
        !gutter_lines[0].contains('▶'),
        "Gutter row 0 should not contain ▶ indicator, got: {:?}",
        gutter_lines[0],
    );

    // Clean exit
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}

/// Capture golden screenshots using `insta` after each snapshot increment.
#[tokio::test]
async fn golden_screenshots_at_snapshot_increments() {
    let mut runner = viewer_builder(80, 24, 1000)
        .spawn()
        .await
        .expect("Failed to spawn mock-session-viewer");

    // Wait for initial render
    runner
        .wait_for_text("Snapshots: 0", Duration::from_secs(10))
        .await
        .expect("Initial render");

    // Drain output to get a stable frame before capturing.
    runner.drain_output(30).await.expect("drain");
    let initial_screen = runner.screen_text();
    insta::assert_snapshot!("mock_session_viewer_initial", initial_screen);

    // Wait for first snapshot
    runner
        .wait_for_text("Snapshots: 1", Duration::from_secs(5))
        .await
        .expect("First snapshot");

    runner.drain_output(30).await.expect("drain");
    let after_first = runner.screen_text();
    insta::assert_snapshot!("mock_session_viewer_after_snapshot_1", after_first);

    // Wait for second snapshot
    runner
        .wait_for_text("Snapshots: 2", Duration::from_secs(5))
        .await
        .expect("Second snapshot");

    runner.drain_output(30).await.expect("drain");
    let after_second = runner.screen_text();
    insta::assert_snapshot!("mock_session_viewer_after_snapshot_2", after_second);

    // Clean exit
    runner.send_control('c').await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
}
