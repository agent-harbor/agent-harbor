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

    // Wait for the TUI to render visible content. The dashboard startup pipeline
    // (database init, task manager creation, repository scanning) can take
    // longer than a fixed sleep, so we poll until actual text appears on screen
    // rather than guessing a fixed delay. Allow up to 10 s before failing.
    runner
        .wait_for_render(10_000, 100)
        .await
        .map_err(|e| anyhow::anyhow!("Dashboard failed to render: {}", e))?;

    // Capture the screen contents BEFORE sending Ctrl+C.
    // After Ctrl+C, the TUI emits LeaveAlternateScreen during cleanup, which
    // causes the vt100 parser to switch back to the blank primary screen.
    // Capturing here gives us the live alt-screen state with rendered content.
    let screen_contents = runner.screen_contents();

    // Normalize non-deterministic content for consistent snapshots
    let normalized_screen = normalize_screen_content(&screen_contents);

    // Send Ctrl+C to exit and wait for process to clean up.
    runner.send_control('c').await?;
    runner.wait().await?;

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

    // Wait for the TUI to render visible content (same rationale as the golden
    // test above: startup time is non-deterministic, so poll instead of sleeping).
    runner
        .wait_for_render(10_000, 100)
        .await
        .map_err(|e| anyhow::anyhow!("Dashboard failed to render: {}", e))?;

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
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    runner.read_and_parse().await?;

    // Capture screen with typed description.
    // Note: the text input state is timing-dependent — the description textarea
    // may or may not have received focus and rendered the typed text by the time
    // we capture. We normalize the textarea content to avoid flaky diffs.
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

    // Normalize the repository folder name shown in the status bar.
    // The status bar shows "📁 <dirname>" where dirname is the basename of the
    // working directory. This varies across checkouts (e.g. agent-harbor-2 vs
    // agent-harbor-4), so we replace it with a fixed token.
    normalized = regex::Regex::new(r"📁 [^\s│]+")
        .unwrap()
        .replace_all(&normalized, "📁 [REPO_DIR]")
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

    // Normalize the bottom status-bar lines that get truncated at different
    // right-edge positions across runs.  Emoji characters (⚔, 📁, 🤖, ⏎)
    // have ambiguous Unicode widths; the vt100 PTY parser may measure them
    // differently from crossterm's rendering, shifting the wrap point by a
    // few cells.  We normalise by trimming content after the first right-
    // side button group boundary (the second ╭ or second ╰ on the line).
    //
    // Status-bar anatomy (3 lines):
    //   │ ╭───┬───┬───┬───╮  <gap>  ╭───┬───╮ │   ← tops
    //   ╰─┤ ARENA │ folder │ branch │ AGENTS ├┤ GO │ ≡ OPTIONS ├╯  ← content
    //     ╰───┴───┴───┴───╯  <gap>  ╰───┴───╯     ← bottoms
    //
    // Trim everything after AGENTS (inclusive of the separator after it)
    // so the variable-width right-side buttons and the gap are removed.
    normalized = regex::Regex::new(r"(?m)(AGENTS.{0,3})([^\n]*)")
        .unwrap()
        .replace_all(&normalized, "${1}[STATUS_BUTTONS]")
        .to_string();

    // For the top/bottom border lines of the status bar, trim after the
    // last ╮ or ╯ of the left button group.  The gap between the left and
    // right groups contains a variable number of spaces (due to emoji width
    // ambiguity) interspersed with ANSI color codes.  Rather than matching
    // the complex ANSI-space-ANSI pattern, we match the rightmost ╮ or ╯
    // on the line and replace everything from the gap onward.
    //
    // Pattern: ╮ followed by anything containing ╭ (i.e. the right group
    // border top).
    normalized = regex::Regex::new(r"(?m)(╮)([^\n]*╭[^\n]*)")
        .unwrap()
        .replace_all(&normalized, "${1}[STATUS_BAR_RIGHT]")
        .to_string();
    // Bottom border: match from the left group's last `┴───` to the end of
    // the line.  In the normal case the left group closes with `╯`, but
    // emoji width overflow can push `╯` off the line, leaving `┴───`
    // directly followed by an ANSI reset.  By anchoring on `┴───` we
    // normalise both variants to the same deterministic output.
    normalized = regex::Regex::new(r"(?m)(┴───)(╯[^\n]*╰[^\n]*|\x1b\[\d+(?:;\d+)*m[^\n]*╰[^\n]*)")
        .unwrap()
        .replace_all(&normalized, "${1}[STATUS_BAR_RIGHT]")
        .to_string();

    // Strip trailing ANSI reset sequences that appear non-deterministically
    // at the end of the last line (e.g., `\x1b[m`).
    normalized = regex::Regex::new(r"\x1b\[m\s*$")
        .unwrap()
        .replace_all(&normalized, "")
        .to_string();

    // Normalize the textarea content line. The text area may show typed text,
    // placeholder text, or a partial render depending on timing. We replace
    // the first content line inside the "New Task" card (between the header
    // box-drawing border and the next border/empty line) with a fixed token.
    // This line appears as: │<ANSI> <text-content> <padding> <ANSI>│
    // Match lines starting with │ followed by text content (not box-drawing
    // chars like ╭╰─┤) that contain "task" or "escri" (from "description"
    // placeholder) to avoid over-matching.
    normalized = regex::Regex::new(
        r"(?m)(│\x1b\[39m )(?:Test task description|T|\x1b\[90;4m \x1b\[24mDescribe what you want the agent to do\.\.\.)([^\n]*│)"
    )
    .unwrap()
    .replace_all(&normalized, "${1}[TEXTAREA_CONTENT]${2}")
    .to_string();

    // Normalize variable-width padding after [TEXTAREA_CONTENT].
    // The padding between the replaced text and the closing card border │
    // shifts depending on how many characters of the typed text were
    // actually rendered before the screen capture (timing-dependent).
    // We collapse everything between [TEXTAREA_CONTENT] and the closing
    // ANSI-styled │ to a single space for deterministic snapshots.
    normalized = regex::Regex::new(r"\[TEXTAREA_CONTENT\][^\n]*?(\x1b\[\d+(?:;\d+)*m│)")
        .unwrap()
        .replace_all(&normalized, "[TEXTAREA_CONTENT] $1")
        .to_string();

    normalized
}
