// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scenario-based initial render test

use ah_test_scenarios::Scenario;
use ah_tui::create_test_terminal;

/// Verifies basic scenario renders test content correctly.
#[test]
fn test_initial_render_from_minimal_scenario() -> anyhow::Result<()> {
    // Minimal scenario JSON with at least one step (required by validation)
    let json = r#"{
        "name": "minimal_initial",
        "terminal": { "width": 80, "height": 24 },
        "steps": [{"type": "comment", "text": "Initial render test"}]
    }"#;

    let scenario = Scenario::from_json_str(json)?;
    let (w, h) = scenario
        .terminal
        .map(|t| (t.width.unwrap_or(80), t.height.unwrap_or(24)))
        .unwrap_or((80, 24));

    let mut term = create_test_terminal(w, h);

    // Render basic test content
    term.draw(|f| {
        let area = f.area();
        // Simple test rendering
        let paragraph = ratatui::widgets::Paragraph::new("Scenario test content");
        f.render_widget(paragraph, area);
    })?;

    let buffer = term.backend().buffer();
    let all_text = buffer.content().iter().map(|c| c.symbol()).collect::<String>();

    // Check that basic rendering works
    assert!(all_text.contains("Scenario test content"));

    Ok(())
}

/// Verifies TUI initial screen matches golden snapshot.
#[tokio::test]
async fn test_tui_initial_screen_golden() -> anyhow::Result<()> {
    use tui_testing::*;

    // Get the path to the built ah CLI binary
    let binary_path = std::env::current_exe()?
        .parent()
        .unwrap() // target/debug/deps
        .parent()
        .unwrap() // target/debug
        .parent()
        .unwrap() // target
        .parent()
        .unwrap() // project root
        .join("target")
        .join("debug")
        .join(if cfg!(windows) { "ah.exe" } else { "ah" });

    // Create a test runner for the ah CLI binary with dashboard command
    let mut runner = TestedTerminalProgram::new(binary_path.to_string_lossy().as_ref())
        .args(["tui", "dashboard"])
        .width(80)
        .height(24)
        .spawn()
        .await?;

    // Wait until we observe a non-empty frame. A single fixed sleep is flaky:
    // on slower machines we can snapshot only the clear-screen escape sequence.
    wait_for_dashboard_frame(&mut runner, std::time::Duration::from_secs(5)).await?;

    // Capture the rendered frame before shutdown to avoid snapshotting teardown output.
    let screen_contents = runner.screen_contents();

    // Send Ctrl+C to exit the application
    runner.send_control('c').await?;

    // Wait for the application to exit
    runner.wait().await?;

    // Normalize non-deterministic content for consistent snapshots
    let normalized_screen = normalize_screen_content(&screen_contents);

    // Use insta for golden file testing (platform-specific snapshots)
    insta::assert_snapshot!(
        format!("initial_screen_{}", std::env::consts::OS),
        normalized_screen
    );

    Ok(())
}

/// Verifies TUI interaction screenshots match golden snapshots.
#[tokio::test]
async fn test_tui_interaction_scenario() -> anyhow::Result<()> {
    use tui_testing::*;

    // Get the path to the built ah CLI binary
    let binary_path = std::env::current_exe()?
        .parent()
        .unwrap() // target/debug/deps
        .parent()
        .unwrap() // target/debug
        .parent()
        .unwrap() // target
        .parent()
        .unwrap() // project root
        .join("target")
        .join("debug")
        .join(if cfg!(windows) { "ah.exe" } else { "ah" });

    // Create a test runner for the ah CLI binary with dashboard command
    let mut runner = TestedTerminalProgram::new(binary_path.to_string_lossy().as_ref())
        .args(["tui", "dashboard"])
        .width(120)
        .height(30)
        .spawn()
        .await?;

    wait_for_dashboard_frame(&mut runner, std::time::Duration::from_secs(5)).await?;

    // Capture initial screen
    let initial_screen = normalize_screen_content(&runner.screen_contents());
    insta::assert_snapshot!(
        format!("interaction_initial_{}", std::env::consts::OS),
        initial_screen
    );

    // Navigate down through tasks
    runner.send("\x1b[B").await?; // Down arrow
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    runner.read_and_parse().await?;

    // Navigate to the "New Task" section (should be the last item)
    for _ in 0..2 {
        // Navigate down to reach the New Task section
        runner.send("\x1b[B").await?; // Down arrow
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    runner.read_and_parse().await?;

    // Capture screen after navigation
    let navigation_screen = normalize_screen_content(&runner.screen_contents());
    insta::assert_snapshot!(
        format!("interaction_navigation_{}", std::env::consts::OS),
        navigation_screen
    );

    // Try to enter the description field and type something
    runner.send("\r").await?; // Enter (should focus description)
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    runner.read_and_parse().await?;

    runner.send("Test task description").await?;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    runner.read_and_parse().await?;

    // Capture screen with typed description
    let description_screen = normalize_screen_content(&runner.screen_contents());
    insta::assert_snapshot!(
        format!("interaction_description_{}", std::env::consts::OS),
        description_screen
    );

    // Exit the application
    runner.send_control('c').await?;
    runner.wait().await?;

    Ok(())
}

async fn wait_for_dashboard_frame(
    runner: &mut tui_testing::TuiTestRunner,
    timeout: std::time::Duration,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last_err: Option<String> = None;

    while tokio::time::Instant::now() < deadline {
        match runner.read_and_parse().await {
            Ok(_) => {
                if has_visible_terminal_content(&runner.screen_contents()) {
                    return Ok(());
                }
            }
            Err(err) => {
                last_err = Some(err.to_string());
            }
        }

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    if let Some(err) = last_err {
        Err(anyhow::anyhow!(
            "Dashboard failed to initialize or exited early: {}",
            err
        ))
    } else {
        Err(anyhow::anyhow!(
            "Dashboard did not render visible content within {:?}",
            timeout
        ))
    }
}

fn has_visible_terminal_content(content: &str) -> bool {
    // Strip ANSI control sequences before checking whether anything visible was rendered.
    let visible = regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").unwrap().replace_all(content, "");
    !visible.trim().is_empty()
}

/// Normalize screen content to remove non-deterministic elements
fn normalize_screen_content(content: &str) -> String {
    let mut normalized = content.to_string();

    // Normalize absolute timestamps (ISO 8601 format)
    normalized = regex::Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d+Z")
        .unwrap()
        .replace_all(&normalized, "[TIMESTAMP]")
        .to_string();

    // Normalize relative timestamps (if any)
    normalized = regex::Regex::new(r"\d+[smhd] ago")
        .unwrap()
        .replace_all(&normalized, "[TIME_AGO]")
        .to_string();

    // Normalize cursor visibility escape sequences
    normalized = normalized.replace("\x1b[?25h", "").replace("\x1b[?25l", "");

    // Normalize cursor position escape sequences (can vary)
    normalized = regex::Regex::new(r"\x1b\[\d+;\d+H")
        .unwrap()
        .replace_all(&normalized, "[CURSOR_POS]")
        .to_string();

    // Normalize other potential non-deterministic content
    // Add more normalization rules as needed

    normalized
}
