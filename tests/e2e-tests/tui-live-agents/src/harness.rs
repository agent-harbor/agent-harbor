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
        let temp_dir =
            tempfile::TempDir::new().context("Failed to create temp dir for tmux socket")?;
        let socket_path = temp_dir.path().join(format!("tui-live-{test_name}.sock"));
        let session_name = format!("tui-live-{test_name}");
        let log_path = temp_dir.path().join(format!("tui-live-{test_name}.log"));

        // Build the command string for tmux.
        let mut cmd_parts = vec![dashboard_binary.to_string_lossy().to_string()];
        for arg in extra_args {
            cmd_parts.push((*arg).to_string());
        }
        let shell_cmd = cmd_parts.join(" ");

        // Create an isolated tmux session with the dashboard process.
        let output = Command::new("tmux")
            .args([
                "-L",
                &socket_path.to_string_lossy(),
                "new-session",
                "-d",
                "-s",
                &session_name,
                "-x",
                "120",
                "-y",
                "40",
                &shell_cmd,
            ])
            .output()
            .context("Failed to spawn tmux session")?;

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
        })
    }

    /// Send literal text to the tmux pane (tmux send-keys -l).
    ///
    /// Use this for text input that should not be interpreted as special keys.
    pub fn send_keys_literal(&self, text: &str) -> Result<()> {
        let output = Command::new("tmux")
            .args([
                "-L",
                &self.socket_path.to_string_lossy(),
                "send-keys",
                "-t",
                &format!("{}:0", self.session_name),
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
        let output = Command::new("tmux")
            .args([
                "-L",
                &self.socket_path.to_string_lossy(),
                "send-keys",
                "-t",
                &format!("{}:0", self.session_name),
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
        let output = Command::new("tmux")
            .args([
                "-L",
                &self.socket_path.to_string_lossy(),
                "capture-pane",
                "-t",
                &format!("{}:0", self.session_name),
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
                "-L",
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
                "-L",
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
        let output = Command::new("tmux")
            .args([
                "-L",
                &self.socket_path.to_string_lossy(),
                "paste-buffer",
                "-p",
                "-t",
                &format!("{}:0", self.session_name),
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
                "-L",
                &self.socket_path.to_string_lossy(),
                "kill-session",
                "-t",
                &self.session_name,
            ])
            .output();

        // Also kill the tmux server on this socket to clean up.
        let _ = Command::new("tmux")
            .args(["-L", &self.socket_path.to_string_lossy(), "kill-server"])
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
        };
        assert_eq!(harness.session_name, "test-session");
    }
}
