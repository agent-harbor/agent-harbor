// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process orchestrator: manages LLM API Proxy subprocess for E2E testing.
//!
//! This module provides `ProxyHandle` which manages the lifecycle of the LLM API Proxy
//! process running in test-server mode. It scans stdout for the port announcement,
//! performs async health checks, and kills the process on drop.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

/// Timeout for waiting for the port announcement when using dynamic port allocation.
const PORT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Prefix used by the proxy when announcing its listening port.
const PORT_ANNOUNCEMENT_PREFIX: &str = "[llm-api-proxy] Server listening on port ";

/// Default interval between health check retries.
const HEALTH_CHECK_RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Maximum number of health check retries.
const HEALTH_CHECK_MAX_RETRIES: usize = 10;

/// Handle to a running LLM API Proxy process.
///
/// Manages the lifecycle of the proxy. When dropped, kills the process.
pub struct ProxyHandle {
    child: Option<Child>,
    /// Actual port the proxy bound to (discovered from stdout or health checks).
    pub port: u16,
}

impl ProxyHandle {
    /// Start the LLM API Proxy in test-server mode with a scenario file.
    ///
    /// Spawns the binary with `test-server --port 0 --scenario-file <path>
    /// --agent-type mock-agent --backend-style anthropic`. Port 0 triggers
    /// dynamic allocation; the actual port is read from stdout.
    pub async fn start(scenario_path: &Path) -> Result<Self> {
        let binary = find_proxy_binary()?;
        let port: u16 = 0; // dynamic allocation

        info!("Starting proxy: {} test-server", binary.display());

        let mut cmd = Command::new(&binary);
        cmd.arg("test-server")
            .arg("--port")
            .arg(port.to_string())
            .arg("--scenario-file")
            .arg(scenario_path)
            .arg("--agent-type")
            .arg("mock-agent")
            .arg("--backend-style")
            .arg("anthropic")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to start proxy: {}", binary.display()))?;

        let pid = child.id();
        debug!("Proxy process spawned with PID: {:?}", pid);

        // Discover the actual port from stdout.
        let stdout = child
            .stdout
            .take()
            .context("Failed to capture proxy stdout for port discovery")?;

        let actual_port = timeout(PORT_DISCOVERY_TIMEOUT, discover_port(stdout))
            .await
            .context("Timeout waiting for proxy port announcement")?
            .context("Failed to discover proxy port from stdout")?;

        info!(
            "Proxy listening on dynamically assigned port {}",
            actual_port
        );

        Ok(Self {
            child: Some(child),
            port: actual_port,
        })
    }

    /// Get the base URL for the proxy.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Wait for the proxy to become ready via HTTP health checks.
    pub async fn wait_ready(&mut self) -> Result<()> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .context("Failed to build HTTP client")?;

        let health_url = format!("http://127.0.0.1:{}/health", self.port);

        for attempt in 1..=HEALTH_CHECK_MAX_RETRIES {
            debug!(
                "Health check attempt {}/{}",
                attempt, HEALTH_CHECK_MAX_RETRIES
            );

            // Check if process died.
            if let Some(ref mut child) = self.child {
                if let Ok(Some(status)) = child.try_wait() {
                    anyhow::bail!("Proxy exited prematurely with status: {status}");
                }
            }

            match client.get(&health_url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    info!("Proxy health check passed on attempt {}", attempt);
                    return Ok(());
                }
                Ok(resp) => {
                    debug!(
                        "Health check returned non-success status: {}",
                        resp.status()
                    );
                }
                Err(e) => {
                    debug!("Health check request failed: {}", e);
                }
            }

            if attempt < HEALTH_CHECK_MAX_RETRIES {
                sleep(HEALTH_CHECK_RETRY_INTERVAL).await;
            }
        }

        anyhow::bail!(
            "Proxy health check failed after {} attempts on port {}",
            HEALTH_CHECK_MAX_RETRIES,
            self.port
        )
    }

    /// Kill the proxy process explicitly.
    pub async fn kill(&mut self) -> Result<()> {
        if let Some(mut child) = self.child.take() {
            debug!("Killing proxy process");
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        Ok(())
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            warn!("ProxyHandle dropped without explicit cleanup, killing process");
            let _ = child.start_kill();
        }
    }
}

/// Read stdout lines looking for the port announcement.
async fn discover_port(stdout: tokio::process::ChildStdout) -> Result<u16> {
    let mut reader = BufReader::new(stdout).lines();

    while let Some(line) = reader.next_line().await? {
        debug!("Proxy stdout: {}", line);

        if let Some(port_str) = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX) {
            let port: u16 = port_str
                .trim()
                .parse()
                .with_context(|| format!("Failed to parse port from: {}", line))?;
            return Ok(port);
        }
    }

    anyhow::bail!(
        "Proxy process ended without printing port announcement (expected prefix '{}')",
        PORT_ANNOUNCEMENT_PREFIX
    )
}

/// Locate the llm-api-proxy binary.
fn find_proxy_binary() -> Result<PathBuf> {
    // Check environment variable first.
    if let Ok(path) = std::env::var("LLM_API_PROXY_BIN") {
        return Ok(PathBuf::from(path));
    }

    // Check target/debug relative to repo root.
    let candidates = ["target/debug/llm-api-proxy", "target/release/llm-api-proxy"];

    for candidate in &candidates {
        let path = PathBuf::from(candidate);
        if path.exists() {
            return Ok(path);
        }
    }

    // Fallback to PATH.
    which::which("llm-api-proxy")
        .context("llm-api-proxy binary not found. Build with: cargo build -p llm-api-proxy")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_port_announcement_parsing() {
        let line = format!("{}54321", PORT_ANNOUNCEMENT_PREFIX);
        let port_str = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX).unwrap();
        let port: u16 = port_str.parse().unwrap();
        assert_eq!(port, 54321);
    }

    #[test]
    fn test_find_proxy_binary_env_override() {
        // When env var is set, it should be used directly.
        std::env::set_var("LLM_API_PROXY_BIN", "/tmp/test-proxy");
        let result = find_proxy_binary().unwrap();
        assert_eq!(result, PathBuf::from("/tmp/test-proxy"));
        std::env::remove_var("LLM_API_PROXY_BIN");
    }
}
