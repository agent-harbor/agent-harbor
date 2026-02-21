// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live Dashboard Test Harness
//!
//! Wraps a real TUI dashboard process in an isolated tmux session for
//! end-to-end testing. Provides methods for sending keys, capturing
//! pane content, and waiting for text to appear.
//!
//! Each test gets its own tmux socket file to prevent cross-test interference.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::time::sleep;

/// An isolated tmux session wrapping a TUI dashboard process.
///
/// On creation, spawns a tmux server with a unique socket file and starts
/// the dashboard binary inside it. On drop, kills the tmux session and
/// cleans up the socket file.
pub struct LiveDashboardHarness {
    /// Unique tmux socket path for this test (prevents cross-test interference).
    socket_path: PathBuf,
    /// tmux session name.
    session_name: String,
    /// Temporary directory holding the socket file (dropped last for cleanup).
    _temp_dir: tempfile::TempDir,
    /// Log file path for this test run.
    log_path: PathBuf,
    /// Currently targeted tmux window index for send/capture operations.
    active_window_index: AtomicUsize,
}

impl LiveDashboardHarness {
    /// Spawn a new dashboard process inside an isolated tmux session.
    ///
    /// # Arguments
    /// * `test_name` — used for session naming and log file naming.
    /// * `dashboard_binary` — path to the dashboard binary (mock-tui-dashboard or ah).
    /// * `extra_args` — additional CLI arguments for the dashboard binary.
    pub async fn spawn(
        test_name: &str,
        dashboard_binary: &Path,
        extra_args: &[&str],
    ) -> Result<Self> {
        Self::spawn_with_env(test_name, dashboard_binary, extra_args, &[]).await
    }

    /// Spawn a new dashboard process inside an isolated tmux session with
    /// additional environment variables injected via `env KEY=VALUE ...`.
    pub async fn spawn_with_env(
        test_name: &str,
        dashboard_binary: &Path,
        extra_args: &[&str],
        env_vars: &[(&str, &str)],
    ) -> Result<Self> {
        let temp_dir =
            tempfile::TempDir::new().context("Failed to create temp dir for tmux socket")?;
        let socket_path = temp_dir.path().join(format!("tui-live-{test_name}.sock"));
        let session_name = format!("tui-live-{test_name}");
        let log_path = temp_dir.path().join(format!("tui-live-{test_name}.log"));

        // Create an isolated tmux session with the dashboard process.
        let mut tmux_cmd = Command::new("tmux");
        tmux_cmd.args([
            "-S",
            &socket_path.to_string_lossy(),
            "new-session",
            "-d",
            "-s",
            &session_name,
            "-x",
            "120",
            "-y",
            "40",
        ]);

        if !env_vars.is_empty() {
            tmux_cmd.arg("env");
            for (key, value) in env_vars {
                tmux_cmd.arg(format!("{key}={value}"));
            }
        }
        tmux_cmd.arg(dashboard_binary);
        for arg in extra_args {
            tmux_cmd.arg(arg);
        }

        let output = tmux_cmd.output().context("Failed to spawn tmux session")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux new-session failed: {stderr}");
        }

        // Give the process a moment to start up.
        sleep(Duration::from_millis(500)).await;

        Ok(Self {
            socket_path,
            session_name,
            _temp_dir: temp_dir,
            log_path,
            active_window_index: AtomicUsize::new(0),
        })
    }

    /// Build the current tmux target string (`session:window`).
    fn target_window(&self) -> String {
        format!(
            "{}:{}",
            self.session_name,
            self.active_window_index.load(Ordering::Relaxed)
        )
    }

    /// Send literal text to the tmux pane (tmux send-keys -l).
    ///
    /// Use this for text input that should not be interpreted as special keys.
    pub fn send_keys_literal(&self, text: &str) -> Result<()> {
        let target = self.target_window();
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "send-keys",
                "-t",
                &target,
                "-l",
                text,
            ])
            .output()
            .context("tmux send-keys -l failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux send-keys -l failed: {stderr}");
        }
        Ok(())
    }

    /// Send a key sequence to the tmux pane (tmux send-keys without -l).
    ///
    /// Use this for special keys like `Enter`, `Escape`, `Up`, `Down`, `Tab`, etc.
    /// See `tmux(1)` for the full list of key names.
    pub fn send_key_sequence(&self, keys: &str) -> Result<()> {
        let target = self.target_window();
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "send-keys",
                "-t",
                &target,
                keys,
            ])
            .output()
            .context("tmux send-keys failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux send-keys failed: {stderr}");
        }
        Ok(())
    }

    /// Capture the current pane content as a string.
    ///
    /// Returns the full pane text including any TUI rendering.
    pub fn capture_pane(&self) -> Result<String> {
        let target = self.target_window();
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "capture-pane",
                "-t",
                &target,
                "-p",
            ])
            .output()
            .context("tmux capture-pane failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux capture-pane failed: {stderr}");
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Capture pane content including scrollback history from a given start line.
    ///
    /// # Arguments
    /// * `start_line` - History line offset passed to tmux `-S`.
    ///   Use a negative value (for example `-20000`) to include deeper history.
    pub fn capture_pane_history(&self, start_line: i32) -> Result<String> {
        let target = self.target_window();
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "capture-pane",
                "-t",
                &target,
                "-p",
                "-S",
                &start_line.to_string(),
            ])
            .output()
            .context("tmux capture-pane history failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux capture-pane history failed: {stderr}");
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// List tmux windows as raw `tmux list-windows` lines.
    pub fn list_windows(&self) -> Result<Vec<String>> {
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "list-windows",
                "-t",
                &self.session_name,
            ])
            .output()
            .context("tmux list-windows failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux list-windows failed: {stderr}");
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(stdout.lines().map(|line| line.to_string()).collect())
    }

    /// List tmux panes as raw `tmux list-panes` lines.
    pub fn list_panes(&self) -> Result<Vec<String>> {
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "list-panes",
                "-a",
                "-t",
                &self.session_name,
            ])
            .output()
            .context("tmux list-panes failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux list-panes failed: {stderr}");
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(stdout.lines().map(|line| line.to_string()).collect())
    }

    /// Select a specific tmux window by index.
    pub fn select_window(&self, window_index: usize) -> Result<()> {
        let target = format!("{}:{}", self.session_name, window_index);
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "select-window",
                "-t",
                &target,
            ])
            .output()
            .context("tmux select-window failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux select-window failed: {stderr}");
        }
        self.active_window_index.store(window_index, Ordering::Relaxed);
        Ok(())
    }

    /// Select a specific pane in a specific window (`session:window.pane`).
    pub fn select_pane(&self, window_index: usize, pane_index: usize) -> Result<()> {
        self.select_window(window_index)?;
        let target = format!("{}:{}.{}", self.session_name, window_index, pane_index);
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "select-pane",
                "-t",
                &target,
            ])
            .output()
            .context("tmux select-pane failed")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux select-pane failed: {stderr}");
        }
        Ok(())
    }

    /// Create a new tmux window in this session and return its index.
    pub fn new_window(&self, command: &str) -> Result<usize> {
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "new-window",
                "-P",
                "-F",
                "#{window_index}",
                "-t",
                &self.session_name,
                command,
            ])
            .output()
            .context("tmux new-window failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux new-window failed: {stderr}");
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let index = stdout
            .trim()
            .parse::<usize>()
            .context("failed to parse tmux new-window index")?;
        Ok(index)
    }

    /// Execute a tmux copy-mode command (`send-keys -X ...`) against the active pane.
    fn run_copy_mode_command(&self, command: &str) -> Result<()> {
        let target = self.target_window();
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "send-keys",
                "-t",
                &target,
                "-X",
                command,
            ])
            .output()
            .context("tmux copy-mode command failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux copy-mode command failed: {stderr}");
        }
        Ok(())
    }

    /// Copy the entire active-pane scrollback into the tmux buffer.
    ///
    /// This enters tmux copy mode, selects from start-of-buffer to end-of-buffer,
    /// and copies the selection to the tmux paste buffer.
    pub fn copy_entire_scrollback_to_buffer(&self) -> Result<()> {
        let target = self.target_window();
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "copy-mode",
                "-t",
                &target,
            ])
            .output()
            .context("tmux copy-mode failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux copy-mode failed: {stderr}");
        }

        // tmux 3.6a reliably expands selection with history-top/history-bottom.
        // start-of-buffer/end-of-buffer can degrade to a single-cell copy.
        self.run_copy_mode_command("history-top")?;
        self.run_copy_mode_command("begin-selection")?;
        self.run_copy_mode_command("history-bottom")?;
        self.run_copy_mode_command("copy-selection-and-cancel")?;
        Ok(())
    }

    /// Read the current tmux paste buffer contents.
    pub fn show_buffer(&self) -> Result<String> {
        let output = Command::new("tmux")
            .args(["-S", &self.socket_path.to_string_lossy(), "show-buffer"])
            .output()
            .context("tmux show-buffer failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux show-buffer failed: {stderr}");
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Clear the tmux paste buffer for deterministic copy checks.
    pub fn clear_buffer(&self) -> Result<()> {
        let output = Command::new("tmux")
            .args(["-S", &self.socket_path.to_string_lossy(), "set-buffer", ""])
            .output()
            .context("tmux set-buffer failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux set-buffer failed: {stderr}");
        }

        Ok(())
    }

    /// Wait until the pane contains the specified text, or timeout.
    ///
    /// Polls `capture_pane()` every 200ms until the text is found or
    /// the timeout expires.
    pub async fn wait_for_text(&self, text: &str, timeout: Duration) -> Result<String> {
        let start = Instant::now();
        loop {
            let content = self.capture_pane()?;
            if content.contains(text) {
                return Ok(content);
            }
            if start.elapsed() > timeout {
                // Write the last capture to the log file for debugging.
                let _ = std::fs::write(&self.log_path, &content);
                bail!(
                    "Timed out waiting for text '{}' after {:?}. \
                     Last capture saved to: {} ({} bytes)",
                    text,
                    timeout,
                    self.log_path.display(),
                    content.len()
                );
            }
            sleep(Duration::from_millis(200)).await;
        }
    }

    /// Wait until the pane does NOT contain the specified text, or timeout.
    pub async fn wait_for_text_absent(&self, text: &str, timeout: Duration) -> Result<String> {
        let start = Instant::now();
        loop {
            let content = self.capture_pane()?;
            if !content.contains(text) {
                return Ok(content);
            }
            if start.elapsed() > timeout {
                let _ = std::fs::write(&self.log_path, &content);
                bail!(
                    "Timed out waiting for text '{}' to disappear after {:?}. \
                     Last capture saved to: {} ({} bytes)",
                    text,
                    timeout,
                    self.log_path.display(),
                    content.len()
                );
            }
            sleep(Duration::from_millis(200)).await;
        }
    }

    /// List the number of tmux windows in the session.
    pub fn window_count(&self) -> Result<usize> {
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "list-windows",
                "-t",
                &self.session_name,
            ])
            .output()
            .context("tmux list-windows failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux list-windows failed: {stderr}");
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(stdout.lines().count())
    }

    /// Wait until the session has the expected number of windows, or timeout.
    pub async fn wait_for_window_count(&self, expected: usize, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        loop {
            let count = self.window_count()?;
            if count == expected {
                return Ok(());
            }
            if start.elapsed() > timeout {
                bail!(
                    "Timed out waiting for {} windows (got {}) after {:?}",
                    expected,
                    count,
                    timeout
                );
            }
            sleep(Duration::from_millis(200)).await;
        }
    }

    /// Paste text into the pane using tmux's paste buffer mechanism.
    ///
    /// Uses `tmux set-buffer` + `tmux paste-buffer -p` for proper
    /// bracketed paste support (ESC[200~/201~ wrapping).
    pub fn paste_text(&self, text: &str) -> Result<()> {
        // Set the paste buffer.
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "set-buffer",
                text,
            ])
            .output()
            .context("tmux set-buffer failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux set-buffer failed: {stderr}");
        }

        // Paste with -p for bracketed paste wrapping.
        let target = self.target_window();
        let output = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "paste-buffer",
                "-p",
                "-t",
                &target,
            ])
            .output()
            .context("tmux paste-buffer failed")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("tmux paste-buffer failed: {stderr}");
        }
        Ok(())
    }

    /// Get the path to the log file for this test run.
    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    /// Kill the tmux session and clean up.
    ///
    /// Called automatically on drop, but can be called explicitly for
    /// assertions on the exit behavior.
    pub fn teardown(&self) -> Result<()> {
        let _ = Command::new("tmux")
            .args([
                "-S",
                &self.socket_path.to_string_lossy(),
                "kill-session",
                "-t",
                &self.session_name,
            ])
            .output();

        // Also kill the tmux server on this socket to clean up.
        let _ = Command::new("tmux")
            .args(["-S", &self.socket_path.to_string_lossy(), "kill-server"])
            .output();

        Ok(())
    }
}

impl Drop for LiveDashboardHarness {
    fn drop(&mut self) {
        let _ = self.teardown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_harness_struct_fields() {
        // Smoke test: verify the struct can be constructed (without actually
        // spawning tmux, which requires a running tmux server).
        let temp_dir = tempfile::TempDir::new().unwrap();
        let harness = LiveDashboardHarness {
            socket_path: temp_dir.path().join("test.sock"),
            session_name: "test-session".to_string(),
            log_path: temp_dir.path().join("test.log"),
            _temp_dir: temp_dir,
            active_window_index: AtomicUsize::new(0),
        };
        assert_eq!(harness.session_name, "test-session");
    }

    #[tokio::test]
    async fn select_window_updates_send_and_capture_target() {
        if !crate::tmux_available() {
            return;
        }

        let harness = LiveDashboardHarness::spawn(
            "window_targeting_regression",
            Path::new("/usr/bin/env"),
            &["cat"],
        )
        .await
        .expect("spawn cat in tmux");

        let second_window = harness.new_window("cat").expect("create second window");
        assert_eq!(second_window, 1, "expected second window index 1");

        harness.select_window(0).expect("select window 0");
        harness.send_keys_literal("WINDOW_ZERO_MARKER").expect("send marker 0");
        harness.send_key_sequence("Enter").expect("send enter 0");
        sleep(Duration::from_millis(100)).await;

        harness.select_window(second_window).expect("select window 1");
        harness.send_keys_literal("WINDOW_ONE_MARKER").expect("send marker 1");
        harness.send_key_sequence("Enter").expect("send enter 1");
        sleep(Duration::from_millis(100)).await;

        let window_one_capture = harness.capture_pane().expect("capture window 1");
        assert!(
            window_one_capture.contains("WINDOW_ONE_MARKER"),
            "window 1 should contain its marker"
        );
        assert!(
            !window_one_capture.contains("WINDOW_ZERO_MARKER"),
            "window 1 capture should not include window 0 marker"
        );

        harness.select_window(0).expect("reselect window 0");
        let window_zero_capture = harness.capture_pane().expect("capture window 0");
        assert!(
            window_zero_capture.contains("WINDOW_ZERO_MARKER"),
            "window 0 should contain its marker"
        );
        assert!(
            !window_zero_capture.contains("WINDOW_ONE_MARKER"),
            "window 0 capture should not include window 1 marker"
        );

        let debug_log =
            format!("WINDOW0:\n{window_zero_capture}\n\nWINDOW1:\n{window_one_capture}\n");
        let _ = std::fs::write(harness.log_path(), debug_log);

        harness.teardown().expect("teardown");
    }
}
