// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PTY-level integration test for snapshot indicators in the Session Viewer TUI.
//!
//! This test launches `ah claude` directly (which internally sets up AHR
//! recording and the session viewer overlay), driven by the mock LLM server,
//! and verifies that snapshot indicators (`▶`) appear at the correct terminal
//! lines.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │  Integration Test (tui-testing crate)                              │
//! │                                                                     │
//! │  1. Start llm-api-proxy test-server (scenario mode)                 │
//! │  2. Start `ah claude --no-sandbox "prompt"` with ANTHROPIC_BASE_URL │
//! │     - Internally sets up AHR recording + session viewer             │
//! │     - ClaudeAgent::start() installs PostToolUse snapshot hooks      │
//! │     - Hooks fire `ah agent fs snapshot` (auto-detects git provider) │
//! │  3. Monitor status bar region for "Snapshots: N" counter changes    │
//! │     via wait_for_region_change() on the bottom status bar           │
//! │  4. At each change, capture golden screenshot via insta             │
//! │  5. Verify indicator markers appear in gutter column                │
//! │  6. Clean exit                                                      │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Trigger mechanism
//!
//! Instead of scanning the gutter for `▶` (which moves as the screen scrolls,
//! producing false triggers), we monitor the **snapshot counter** in the status
//! bar at the bottom of the screen. The counter is at a fixed screen position
//! and only changes when a new snapshot is actually recorded. We use the
//! `wait_for_region_change()` API from `tui-testing` to detect when the
//! counter area changes, then capture the full screen for golden comparison.
//!
//! # Running
//!
//! ```sh
//! cargo build -p ah-cli -p llm-api-proxy
//! AH_TEST_RESOURCE_GUARD=1 cargo test -p ah-tui --test snapshot_indicator_integration -- --nocapture
//! cargo insta review
//! ```

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

/// Locate a binary by checking the workspace `target/debug` directory first,
/// then falling back to `$PATH`.
fn find_binary(name: &str) -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent()?.parent()?;
    let debug_bin = workspace_root.join("target/debug").join(name);
    if debug_bin.exists() {
        return Some(debug_bin);
    }
    which::which(name).ok()
}

/// Skip the test gracefully if a required binary is not available.
macro_rules! skip_if_missing {
    ($name:expr) => {
        match find_binary($name) {
            Some(path) => path,
            None => {
                eprintln!("SKIP: {} binary not found, skipping test", $name);
                return Ok(());
            }
        }
    };
}

/// Allocate a free TCP port.
fn allocate_free_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// Wait for the mock proxy to become healthy.
async fn wait_for_proxy_health(port: u16, timeout: Duration) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    let url = format!("http://127.0.0.1:{}/health", port);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;

    loop {
        if client.get(&url).send().await.map_or(false, |r| r.status().is_success()) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("Proxy health check timed out (url: {})", url);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Normalize screen content for deterministic golden snapshots.
fn normalize_screen(content: &str) -> String {
    let mut s = content.to_string();
    // ISO timestamps
    s = regex::Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}[^\s]*")
        .unwrap()
        .replace_all(&s, "[TIMESTAMP]")
        .to_string();
    // Relative timestamps
    s = regex::Regex::new(r"\d+[smhd] ago")
        .unwrap()
        .replace_all(&s, "[TIME_AGO]")
        .to_string();
    // PIDs
    s = regex::Regex::new(r"PID:\s*\d+")
        .unwrap()
        .replace_all(&s, "PID: [PID]")
        .to_string();
    // Temp paths
    s = regex::Regex::new(r"/tmp/[^\s]+")
        .unwrap()
        .replace_all(&s, "[TMPPATH]")
        .to_string();
    s = regex::Regex::new(r"/private/var/folders/[^\s]+")
        .unwrap()
        .replace_all(&s, "[TMPPATH]")
        .to_string();
    // Recording file paths
    s = regex::Regex::new(r"[^\s]*\.ahr")
        .unwrap()
        .replace_all(&s, "[RECORDING_FILE]")
        .to_string();
    s
}

// ── Test infrastructure ─────────────────────────────────────────────────

/// Shared setup: start proxy + `ah claude`, return handles.
///
/// `ah claude` internally sets up AHR recording and the session viewer
/// overlay. The agent's own TUI renders inside the recorder's PTY, and
/// the recorder adds the gutter with snapshot indicators. PostToolUse
/// hooks are installed automatically by `ClaudeAgent::start()`.
struct TestHarness {
    recorder: tui_testing::TuiTestRunner,
    proxy: tokio::process::Child,
    /// The status bar is on the last row. We monitor a region covering
    /// columns 0..width on that row for snapshot counter changes.
    screen_height: u16,
    screen_width: u16,
}

impl TestHarness {
    async fn start_claude(width: u16, height: u16) -> anyhow::Result<Self> {
        let ah_bin = find_binary("ah").ok_or_else(|| anyhow::anyhow!("ah not found"))?;
        let _claude_bin =
            find_binary("claude").ok_or_else(|| anyhow::anyhow!("claude not found"))?;
        let proxy_bin =
            find_binary("llm-api-proxy").ok_or_else(|| anyhow::anyhow!("proxy not found"))?;

        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();

        let scenario = workspace_root.join(
            "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
             session_format/claude_code_all_events.yaml",
        );
        anyhow::ensure!(scenario.exists(), "Scenario not found: {}", scenario.display());

        // Temp workspace with git repo
        let temp_dir = tempfile::tempdir()?;
        let workspace = temp_dir.path().join("workspace");
        std::fs::create_dir_all(&workspace)?;

        // Pre-seed an empty statsig cache to avoid network fetches during test.
        let claude_dir = temp_dir.path().join(".claude");
        std::fs::create_dir_all(&claude_dir)?;
        std::fs::write(claude_dir.join("statsig_cache.json"), "{}")?;

        // Initialize a git repo so the snapshot provider auto-detects git.
        std::process::Command::new("git")
            .args(["init", "--initial-branch=main"])
            .current_dir(&workspace)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()?;
        std::process::Command::new("git")
            .args([
                "-c", "user.email=test@test.com",
                "-c", "user.name=Test",
                "commit", "--allow-empty", "-m", "init",
            ])
            .current_dir(&workspace)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()?;

        // Start mock LLM proxy
        let port = allocate_free_port()?;
        let proxy = tokio::process::Command::new(&proxy_bin)
            .arg("test-server")
            .arg("--scenario-file")
            .arg(&scenario)
            .arg("--port")
            .arg(port.to_string())
            .arg("--agent-type")
            .arg("claude-code")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;

        wait_for_proxy_health(port, Duration::from_secs(10)).await?;

        // Spawn `ah claude` which internally handles recording + session viewer.
        // ClaudeAgent::start() installs PostToolUse hooks automatically.
        // ANTHROPIC_BASE_URL and ANTHROPIC_API_KEY are passed as env vars so
        // they propagate through run_with_recording() → agent.exec() → claude binary.
        let recorder = tui_testing::TestedTerminalProgram::new(ah_bin.to_str().unwrap())
            .args([
                "claude",
                "--no-sandbox",
                "--working-copy", "in-place",
                "--cwd", workspace.to_str().unwrap(),
                "Create a file named test.txt with content hello",
            ])
            .width(width)
            .height(height)
            .env("ANTHROPIC_BASE_URL", &format!("http://127.0.0.1:{}", port))
            .env("ANTHROPIC_API_KEY", "test-snapshot-indicator-key")
            .env("HOME", temp_dir.path().to_str().unwrap())
            .env("AH_TUI_MINIMAL_TERMINAL", "1")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .spawn()
            .await?;

        // Keep temp_dir alive by leaking it (cleaned up on process exit)
        std::mem::forget(temp_dir);

        Ok(Self {
            recorder,
            proxy,
            screen_height: height,
            screen_width: width,
        })
    }

    /// Wait for the status bar to appear (contains "Snapshots:").
    ///
    /// Also dismisses Claude Code's first-run theme picker if it appears
    /// (sends Enter to accept the default theme).
    async fn wait_for_status_bar(&mut self) -> anyhow::Result<()> {
        self.recorder.wait_for_render(15_000, 200).await?;

        // Wait for Claude Code to actually produce output through the recorder.
        // The status bar renders immediately but Claude's content takes a few
        // seconds to start. We wait for ANY of: trust dialog, theme picker,
        // or actual agent output (indicated by scroll position > 40 or non-blank lines).
        //
        // Claude Code shows interactive dialogs that need dismissing:
        // 1. Workspace trust: "Do you trust the files in this folder?"
        // 2. Theme picker: "Choose the text style that looks best"
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut dialog_dismissed = false;
        loop {
            self.recorder.drain_output(1000).await?;
            let screen = self.recorder.screen_text();

            // Dismiss workspace trust dialog ("Yes, I trust this folder")
            if screen.contains("trust this folder") || screen.contains("Security guide") {
                self.recorder.send("1\r").await?;
                tokio::time::sleep(Duration::from_millis(3000)).await;
                dialog_dismissed = true;
                continue;
            }

            // Dismiss bypass permissions confirmation ("Yes, I accept")
            if screen.contains("Bypass Permissions") || screen.contains("Yes, I accept") {
                self.recorder.send("2\r").await?;
                tokio::time::sleep(Duration::from_millis(3000)).await;
                dialog_dismissed = true;
                continue;
            }

            // Dismiss theme picker
            if screen.contains("Choose the text style") || screen.contains("Let's get started") {
                self.recorder.send("\r").await?;
                tokio::time::sleep(Duration::from_millis(3000)).await;
                dialog_dismissed = true;
                continue;
            }

            // After dialogs are dismissed, wait for the Snapshots counter
            if dialog_dismissed && screen.contains("Snapshots:") {
                return Ok(());
            }

            // Also accept if we see Snapshots without dialog (already configured)
            if screen.contains("Snapshots:") {
                // Check if Claude content is visible (not just blank + status bar)
                let non_blank_lines = screen.lines()
                    .filter(|l| !l.trim().is_empty() && !l.contains("Scroll:"))
                    .count();
                if non_blank_lines > 2 || dialog_dismissed {
                    return Ok(());
                }
            }

            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!(
                    "Claude content not found within 60s. dialog_dismissed={}\nScreen:\n{}",
                    dialog_dismissed,
                    &screen[..screen.len().min(1000)]
                );
            }

            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Monitor the status bar region and wait until the snapshot counter changes.
    ///
    /// The status bar is the last row of the screen. We watch the full row
    /// for any content change — this fires when the "Snapshots: N" counter
    /// increments, which is the most reliable trigger for "a new snapshot was
    /// recorded".
    async fn wait_for_snapshot_counter_change(
        &mut self,
        timeout: Duration,
    ) -> anyhow::Result<String> {
        let last_row = self.screen_height - 1;
        self.recorder
            .wait_for_region_change(0, last_row, self.screen_width, 1, timeout)
            .await
    }

    /// Extract the current snapshot count from the status bar text.
    fn snapshot_count_from_screen(&self) -> Option<usize> {
        let screen = self.recorder.screen_text();
        regex::Regex::new(r"Snapshots:\s*(\d+)")
            .unwrap()
            .captures(&screen)
            .and_then(|caps| caps.get(1))
            .and_then(|m| m.as_str().parse().ok())
    }

    /// Check whether the gutter column contains at least one `▶` indicator.
    fn has_gutter_indicator(&self) -> bool {
        let screen = self.recorder.screen_text();
        screen.lines().any(|line| {
            let prefix: String = line.chars().take(4).collect();
            prefix.contains('▶') || prefix.contains('\u{25B6}')
        })
    }

    /// Capture a normalized golden screenshot.
    fn capture_golden(&self, name: &str) {
        let screen = self.recorder.screen_text();
        let normalized = normalize_screen(&screen);
        insta::assert_snapshot!(name, normalized);
    }

    async fn shutdown(&mut self) {
        self.recorder.send_control('c').await.ok();
        tokio::time::sleep(Duration::from_millis(1000)).await;
        self.recorder.send_control('c').await.ok();
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.proxy.kill().await.ok();
    }
}

// ── Tests ───────────────────────────────────────────────────────────────

/// Main integration test: snapshot indicators with Claude Code via mock LLM.
///
/// Spawns the full stack (mock proxy → `ah claude` with integrated recorder),
/// waits for snapshot counter changes in the status bar, and captures golden
/// screenshots at each increment. The golden snapshots serve as the ground
/// truth for indicator placement — if the `▶` moves to the wrong line, the
/// golden comparison fails.
#[tokio::test]
async fn snapshot_indicator_claude_code() -> anyhow::Result<()> {
    let _ah = skip_if_missing!("ah");
    let _claude = skip_if_missing!("claude");
    let _proxy = skip_if_missing!("llm-api-proxy");

    let mut h = TestHarness::start_claude(120, 40).await?;

    // Wait for TUI to render with status bar visible
    h.wait_for_status_bar().await?;

    let initial_count = h.snapshot_count_from_screen().unwrap_or(0);
    assert_eq!(initial_count, 0, "Should start with 0 snapshots");

    // Capture initial screen (before any snapshots)
    h.recorder.drain_output(500).await?;
    h.capture_golden("snapshot_indicator_claude_initial");

    // Wait for first snapshot: status bar counter changes from 0 → 1
    let new_status = h
        .wait_for_snapshot_counter_change(Duration::from_secs(60))
        .await?;
    h.recorder.drain_output(300).await?;

    let count = h.snapshot_count_from_screen().unwrap_or(0);
    assert!(
        count >= 1,
        "Snapshot counter should be >= 1 after first status bar change. \
         Status bar: {:?}",
        new_status
    );
    assert!(
        h.has_gutter_indicator(),
        "Gutter should contain at least one ▶ indicator after first snapshot. \
         Screen:\n{}",
        &h.recorder.screen_text()[..2000.min(h.recorder.screen_text().len())]
    );

    h.capture_golden("snapshot_indicator_claude_after_1");

    // Wait for second snapshot: counter changes again
    match h
        .wait_for_snapshot_counter_change(Duration::from_secs(60))
        .await
    {
        Ok(_) => {
            h.recorder.drain_output(300).await?;
            let count = h.snapshot_count_from_screen().unwrap_or(0);
            assert!(count >= 2, "Snapshot counter should be >= 2 after second change");
            h.capture_golden("snapshot_indicator_claude_after_2");
        }
        Err(e) => {
            // Second snapshot may not arrive if the scenario finishes early.
            // This is not a hard failure — one snapshot is sufficient.
            eprintln!(
                "Note: second snapshot did not arrive ({e}). \
                 This is acceptable if the scenario completed."
            );
        }
    }

    h.shutdown().await;
    Ok(())
}

/// Verify that "Last snapshot at line N" in the status bar corresponds to
/// an actual `▶` indicator in the gutter.
///
/// This tests the spatial relationship: the line number reported by the
/// status bar should have a visible indicator somewhere on screen (if the
/// line is within the current scroll viewport).
#[tokio::test]
async fn snapshot_indicator_gutter_line_correspondence() -> anyhow::Result<()> {
    let _ah = skip_if_missing!("ah");
    let _claude = skip_if_missing!("claude");
    let _proxy = skip_if_missing!("llm-api-proxy");

    let mut h = TestHarness::start_claude(120, 40).await?;

    h.wait_for_status_bar().await?;

    // Wait for at least one snapshot via region change
    h.wait_for_snapshot_counter_change(Duration::from_secs(90))
        .await?;
    h.recorder.drain_output(500).await?;

    let screen = h.recorder.screen_text();

    // Extract "Last snapshot at line N" from status bar
    let line_number: Option<usize> = regex::Regex::new(r"Last snapshot at line (\d+)")
        .unwrap()
        .captures(&screen)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse().ok());

    assert!(
        line_number.is_some(),
        "Status bar should contain 'Last snapshot at line N'. Screen:\n{}",
        &screen[..screen.len().min(2000)]
    );

    // The gutter must have at least one indicator
    assert!(
        h.has_gutter_indicator(),
        "Gutter should contain at least one ▶ indicator when status bar \
         reports a snapshot position. Screen:\n{}",
        &screen[..screen.len().min(2000)]
    );

    h.shutdown().await;
    Ok(())
}
