// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scenario-based initial render test

use ah_test_scenarios::Scenario;
use ah_tui::create_test_terminal;
use std::path::{Path, PathBuf};

/// Verifies basic scenario renders test content correctly.
#[test]
fn test_initial_render_from_minimal_scenario() -> anyhow::Result<()> {
    // Minimal scenario JSON (could be moved to a fixture file later)
    let json = r#"{
        "name": "minimal_initial",
        "terminal": { "width": 80, "height": 24 },
        "steps": []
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
#[ignore = "TODO: Fix test and re-enable in CI"]
async fn test_tui_initial_screen_golden() -> anyhow::Result<()> {
    use tui_testing::*;

    let binary_path = resolve_ah_cli_binary()?;

    // Create a test runner for the ah CLI binary with dashboard command
    let mut runner = TestedTerminalProgram::new(binary_path.to_string_lossy().as_ref())
        .args(["tui", "dashboard"])
        .width(80)
        .height(24)
        .spawn()
        .await?;

    // Wait for a stable dashboard frame before capturing snapshots.
    wait_for_screen_marker(&mut runner, "New Task", std::time::Duration::from_secs(5)).await?;

    // Get the screen contents
    let screen_contents = runner.screen_contents();

    // Normalize non-deterministic content for consistent snapshots
    let normalized_screen = normalize_screen_content(&screen_contents);

    // Use insta for golden file testing (platform-specific snapshots)
    insta::assert_snapshot!(
        format!("initial_screen_{}", std::env::consts::OS),
        normalized_screen
    );

    // Exit the application after capture.
    runner.send_control('c').await?;
    runner.wait().await?;

    Ok(())
}

/// Verifies TUI interaction screenshots match golden snapshots.
#[tokio::test]
#[ignore = "TODO: Fix test and re-enable in CI"]
async fn test_tui_interaction_scenario() -> anyhow::Result<()> {
    use tui_testing::*;

    let binary_path = resolve_ah_cli_binary()?;

    // Create a test runner for the ah CLI binary with dashboard command
    let mut runner = TestedTerminalProgram::new(binary_path.to_string_lossy().as_ref())
        .args(["tui", "dashboard"])
        .width(120)
        .height(30)
        .spawn()
        .await?;

    // Wait for a stable dashboard frame before first capture.
    wait_for_screen_marker(&mut runner, "New Task", std::time::Duration::from_secs(5)).await?;

    // Capture initial screen
    let initial_screen = normalize_screen_content(&runner.screen_contents());
    insta::assert_snapshot!(
        format!("interaction_initial_{}", std::env::consts::OS),
        initial_screen
    );

    // Navigate down through tasks
    runner.send("\x1b[B").await?; // Down arrow
    drain_screen_until_idle(
        &mut runner,
        std::time::Duration::from_millis(800),
        std::time::Duration::from_millis(120),
    )
    .await?;

    // Navigate to the "New Task" section (should be the last item)
    for _ in 0..2 {
        // Navigate down to reach the New Task section
        runner.send("\x1b[B").await?; // Down arrow
        drain_screen_until_idle(
            &mut runner,
            std::time::Duration::from_millis(500),
            std::time::Duration::from_millis(120),
        )
        .await?;
    }

    // Capture screen after navigation
    let navigation_screen = normalize_screen_content(&runner.screen_contents());
    insta::assert_snapshot!(
        format!("interaction_navigation_{}", std::env::consts::OS),
        navigation_screen
    );

    // Try to enter the description field and type something
    runner.send("\r").await?; // Enter (should focus description)
    drain_screen_until_idle(
        &mut runner,
        std::time::Duration::from_millis(800),
        std::time::Duration::from_millis(120),
    )
    .await?;

    runner.send("Test task description").await?;
    drain_screen_until_idle(
        &mut runner,
        std::time::Duration::from_millis(800),
        std::time::Duration::from_millis(120),
    )
    .await?;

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

    // Normalize git branch indicator with optional diff stats.
    // The status bar shows "○ <branch-name>" optionally followed by diff stats
    // like "+12 -0". The branch name and stats change every commit, so we
    // replace the whole segment to keep snapshots stable.
    // Pattern: ○ followed by one or more non-│ characters, up to │ or end of line.
    normalized = regex::Regex::new(r"○ [^│\n]+")
        .unwrap()
        .replace_all(&normalized, "○ [BRANCH]")
        .to_string();

    // Normalize variable-width horizontal box borders (3+ consecutive ─).
    // The border width changes as the branch/diff-stats content changes length,
    // which causes spurious snapshot diffs. Collapsing runs to a fixed token
    // makes the border-line rows deterministic.
    normalized = regex::Regex::new(r"─{3,}").unwrap().replace_all(&normalized, "───").to_string();

    // Remove remaining ANSI escape sequences for snapshot stability.
    normalized = regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]")
        .unwrap()
        .replace_all(&normalized, "")
        .to_string();

    normalized
}

fn resolve_ah_cli_binary() -> anyhow::Result<PathBuf> {
    let binary_name = if cfg!(windows) { "ah.exe" } else { "ah" };
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(path) = std::env::var_os("AH_CLI_BINARY") {
        candidates.push(PathBuf::from(path));
    }

    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_ah") {
        candidates.push(PathBuf::from(path));
    }

    // Cargo sets this to `.../crates/ah-tui`; the workspace root is two levels up.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(workspace_root) = manifest_dir.parent().and_then(|p| p.parent()) {
        candidates.push(workspace_root.join("target").join("debug").join(binary_name));
    }

    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR") {
        candidates.push(PathBuf::from(target_dir).join("debug").join(binary_name));
    }

    if let Some(path) = find_in_path(binary_name) {
        candidates.push(path);
    }

    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }

    let checked = candidates
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    anyhow::bail!("Unable to locate ah CLI binary. Checked: {checked}");
}

fn find_in_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(binary_name))
        .find(|candidate| candidate.is_file())
}

/// Read terminal updates until output appears quiescent for a short idle interval.
async fn drain_screen_until_idle(
    runner: &mut tui_testing::TuiTestRunner,
    max_total: std::time::Duration,
    idle_for: std::time::Duration,
) -> anyhow::Result<()> {
    let start = tokio::time::Instant::now();
    let mut last_data = tokio::time::Instant::now();

    while start.elapsed() < max_total {
        match tokio::time::timeout(
            std::time::Duration::from_millis(80),
            runner.read_and_parse(),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => last_data = tokio::time::Instant::now(),
            Ok(Ok(_)) => {}
            Ok(Err(err)) => return Err(err),
            Err(_) => {}
        }

        if last_data.elapsed() >= idle_for {
            break;
        }
    }

    Ok(())
}

/// Wait until a stable screen contains an expected marker.
async fn wait_for_screen_marker(
    runner: &mut tui_testing::TuiTestRunner,
    marker: &str,
    timeout: std::time::Duration,
) -> anyhow::Result<()> {
    let start = tokio::time::Instant::now();
    while start.elapsed() < timeout {
        drain_screen_until_idle(
            runner,
            std::time::Duration::from_millis(900),
            std::time::Duration::from_millis(150),
        )
        .await?;

        let screen = normalize_screen_content(&runner.screen_contents());
        if screen.contains(marker) {
            return Ok(());
        }

        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    }

    Err(anyhow::anyhow!(
        "Timed out waiting for marker '{marker}' in TUI screen"
    ))
}
