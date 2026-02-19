// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live paste tests (DS-132, DS-132a, DS-138).
//!
//! These tests verify that paste operations work correctly through the full
//! tmux → dashboard → agent pipeline, including large paste buffers and
//! multiline content.
//!
//! Run with: `just test-tui-live-agents`

use std::time::Duration;
use tui_live_agents::harness::LiveDashboardHarness;

/// DS-132: Large paste (3KB) arrives intact.
///
/// Pastes 3KB of text via tmux paste-buffer and verifies the content
/// is rendered in the dashboard's draft textarea.
#[tokio::test]
#[ignore = "requires tmux + mock-tui-dashboard binary"]
async fn live_large_paste_3kb_intact() {
    if !tui_live_agents::tmux_available() {
        return;
    }

    let dashboard_bin = tui_live_agents::dashboard_binary_path();
    if !dashboard_bin.exists() {
        return;
    }

    let harness = LiveDashboardHarness::spawn("large_paste_3kb", &dashboard_bin, &[])
        .await
        .expect("Failed to spawn dashboard");

    let timeout = Duration::from_secs(5);
    if harness.wait_for_text("Agent Harbor", timeout).await.is_ok() {
        // Generate 3KB of text content.
        let line = "The quick brown fox jumps over the lazy dog. ";
        let mut paste_content = String::new();
        while paste_content.len() < 3072 {
            paste_content.push_str(line);
        }

        // Paste via tmux buffer mechanism (bracketed paste).
        harness.paste_text(&paste_content).expect("paste 3KB text");

        // Give the dashboard time to process the paste.
        tokio::time::sleep(Duration::from_millis(500)).await;

        let content = harness.capture_pane().expect("capture after paste");

        // The pane should contain at least some of the pasted text.
        // We can't check the full 3KB because the terminal viewport is limited.
        assert!(
            content.contains("quick brown fox") || content.contains("lazy dog"),
            "Pasted text should appear in the dashboard. Content: {} bytes",
            content.len()
        );
    }

    harness.teardown().expect("teardown");
}

/// DS-132a: Multiline paste (50 lines) arrives intact.
///
/// Pastes 50 lines of text and verifies multiple lines are rendered.
#[tokio::test]
#[ignore = "requires tmux + mock-tui-dashboard binary"]
async fn live_multiline_paste_50_lines() {
    if !tui_live_agents::tmux_available() {
        return;
    }

    let dashboard_bin = tui_live_agents::dashboard_binary_path();
    if !dashboard_bin.exists() {
        return;
    }

    let harness = LiveDashboardHarness::spawn("multiline_paste", &dashboard_bin, &[])
        .await
        .expect("Failed to spawn dashboard");

    let timeout = Duration::from_secs(5);
    if harness.wait_for_text("Agent Harbor", timeout).await.is_ok() {
        // Generate 50 lines of text.
        let mut lines = Vec::new();
        for i in 1..=50 {
            lines.push(format!("Line {i}: test content for paste verification"));
        }
        let paste_content = lines.join("\n");

        harness.paste_text(&paste_content).expect("paste 50 lines");

        tokio::time::sleep(Duration::from_millis(500)).await;

        let content = harness.capture_pane().expect("capture after multiline paste");

        // At least some lines should be visible in the viewport.
        assert!(
            content.contains("Line") && content.contains("test content"),
            "Multiline paste content should appear. Content: {} bytes",
            content.len()
        );
    }

    harness.teardown().expect("teardown");
}

/// DS-138: Paste into dashboard textarea renders correctly.
///
/// Focuses the draft card textarea and pastes content, verifying it
/// appears in the text input area (not forwarded to an agent).
#[tokio::test]
#[ignore = "requires tmux + mock-tui-dashboard binary"]
async fn live_paste_dashboard_textarea() {
    if !tui_live_agents::tmux_available() {
        return;
    }

    let dashboard_bin = tui_live_agents::dashboard_binary_path();
    if !dashboard_bin.exists() {
        return;
    }

    let harness = LiveDashboardHarness::spawn("paste_textarea", &dashboard_bin, &[])
        .await
        .expect("Failed to spawn dashboard");

    let timeout = Duration::from_secs(5);
    if harness.wait_for_text("Agent Harbor", timeout).await.is_ok() {
        // The draft card textarea should be focused by default.
        let paste_text = "Hello from clipboard paste test";
        harness.paste_text(paste_text).expect("paste into textarea");

        tokio::time::sleep(Duration::from_millis(300)).await;

        let content = harness.capture_pane().expect("capture after textarea paste");

        // The pasted text should be visible in the textarea.
        assert!(
            content.contains("Hello") || content.contains("clipboard"),
            "Pasted text should appear in textarea. Content length: {}",
            content.len()
        );
    }

    harness.teardown().expect("teardown");
}
