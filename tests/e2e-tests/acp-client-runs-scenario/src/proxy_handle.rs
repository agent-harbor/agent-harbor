// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process handle for the LLM API Proxy test server.
//!
//! This module provides `ProxyHandle` which manages the lifecycle of the LLM API Proxy
//! process running in test-server mode. It includes health checking, cleanup, and
//! automatic process termination when the handle is dropped.
//!
//! # Dynamic Port Allocation
//!
//! When spawning with port 0, the proxy will bind to an OS-assigned port and print
//! the actual port to stdout. The `ProxyHandle` will scan stdout for this announcement
//! and store the actual port. This eliminates race conditions when multiple tests
//! run in parallel.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

/// Default timeout for health check requests (5 seconds)
const HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Default interval between health check retries (500ms)
const HEALTH_CHECK_RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Maximum number of health check retries (10 attempts)
const HEALTH_CHECK_MAX_RETRIES: usize = 10;

/// Timeout for waiting for the port announcement when using dynamic port allocation
const PORT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Prefix used by the proxy when announcing its listening port.
/// The full line format is: `[llm-api-proxy] Server listening on port {PORT}`
pub const PORT_ANNOUNCEMENT_PREFIX: &str = "[llm-api-proxy] Server listening on port ";

/// Handle to a running LLM API Proxy test server process
///
/// This handle manages the lifecycle of the proxy process, including health checks
/// and cleanup. When dropped, it will attempt to kill the process.
#[derive(Clone)]
pub struct ProxyHandle {
    /// Shared state for the proxy process
    inner: Arc<Mutex<ProxyHandleInner>>,

    /// Process ID (cached for logging, stored outside Mutex for LocalSet compatibility)
    pid: Option<u32>,

    /// Port the proxy is listening on (actual port after binding)
    port: u16,

    /// Path to the scenario file being used
    scenario_file: PathBuf,

    /// Path to the LLM-proxy expected-events notification socket, when the
    /// proxy was launched with `--notification-socket` (used by the proxy ->
    /// AHR tool-event bridge, Agent-Test-Matrix-Completion M4). `None` when the
    /// proxy was launched without a notification socket.
    notification_socket_path: Option<PathBuf>,
}

struct ProxyHandleInner {
    /// The child process
    child: Option<Child>,

    /// Whether the proxy has been verified as ready
    ready: bool,
}

impl ProxyHandle {
    /// Spawn the LLM API Proxy in test-server mode.
    ///
    /// # Dynamic Port Allocation
    ///
    /// If `port` is 0, the proxy will bind to an OS-assigned port. This method
    /// will read stdout to discover the actual port from the proxy's announcement
    /// line (prefixed with [`PORT_ANNOUNCEMENT_PREFIX`]).
    ///
    /// # Arguments
    /// * `command` - The configured command to spawn
    /// * `port` - Port the proxy should listen on (0 for dynamic allocation)
    /// * `scenario_file` - Path to the scenario file
    ///
    /// # Returns
    /// A `ProxyHandle` that manages the process lifecycle, with the actual port
    /// (which may differ from the requested port if 0 was passed).
    pub async fn spawn(mut command: Command, port: u16, scenario_file: PathBuf) -> Result<Self> {
        debug!("Spawning proxy process: {:?}", command);

        // Configure stdout/stderr capture for logging
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());

        // Spawn the process
        let mut child = command.spawn().context("Failed to spawn proxy process")?;

        let pid = child.id();
        debug!("Proxy process spawned with PID: {:?}", pid);

        // Determine actual port - either from port announcement (if port=0) or use provided port
        let actual_port = if port == 0 {
            // Take stdout for reading the port announcement
            let stdout = child
                .stdout
                .take()
                .context("Failed to capture proxy stdout for port discovery")?;

            // Discover port from stdout (with timeout)
            let discovered_port = timeout(PORT_DISCOVERY_TIMEOUT, Self::discover_port(stdout))
                .await
                .context("Timeout waiting for proxy port announcement")?
                .context("Failed to discover proxy port from stdout")?;

            info!(
                "Discovered proxy listening on dynamically assigned port {}",
                discovered_port
            );
            discovered_port
        } else {
            // When the port is fixed we never read the proxy's stdout, but the
            // pipe is still buffered by the OS. Drain it to keep the proxy from
            // blocking on its writes when it produces a lot of log output.
            if let Some(stdout) = child.stdout.take() {
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stdout).lines();
                    while let Ok(Some(line)) = reader.next_line().await {
                        debug!("proxy stdout: {}", line);
                    }
                });
            }
            port
        };

        // Drain stderr so the proxy never blocks on a full stderr pipe. Without
        // this the proxy hangs after writing ~64 KB of debug output (which adds
        // up quickly under RUST_LOG=debug), and downstream requests never get a
        // response. Match agent_handle's behavior and forward each line to
        // tracing for diagnostics.
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    debug!("proxy stderr: {}", line);
                }
            });
        }

        let inner = Arc::new(Mutex::new(ProxyHandleInner {
            child: Some(child),
            ready: false,
        }));

        Ok(Self {
            inner,
            pid,
            port: actual_port,
            scenario_file,
            notification_socket_path: None,
        })
    }

    /// Record the LLM-proxy notification socket path the proxy was launched
    /// with, so callers can wire it into the proxy -> AHR tool-event bridge
    /// (Agent-Test-Matrix-Completion M4).
    pub fn set_notification_socket_path(&mut self, path: Option<PathBuf>) {
        self.notification_socket_path = path;
    }

    /// Read stdout lines looking for the port announcement.
    ///
    /// Scans each line for [`PORT_ANNOUNCEMENT_PREFIX`] and parses the port number.
    /// This is robust against other log lines appearing before the announcement.
    /// After finding the port, the remaining stdout output is drained on a
    /// background task so the proxy never blocks on a full pipe.
    async fn discover_port(stdout: tokio::process::ChildStdout) -> Result<u16> {
        let mut reader = BufReader::new(stdout).lines();

        while let Some(line) = reader.next_line().await? {
            debug!("Proxy stdout: {}", line);

            if let Some(port_str) = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX) {
                let port: u16 = port_str
                    .trim()
                    .parse()
                    .with_context(|| format!("Failed to parse port from: {}", line))?;
                tokio::spawn(async move {
                    while let Ok(Some(line)) = reader.next_line().await {
                        debug!("proxy stdout: {}", line);
                    }
                });
                return Ok(port);
            }
        }

        anyhow::bail!(
            "Proxy process ended without printing port announcement (expected line starting with '{}')",
            PORT_ANNOUNCEMENT_PREFIX
        )
    }

    /// Get the process ID of the proxy
    pub fn pid(&self) -> u32 {
        // PID is cached at spawn time and stored outside the Mutex
        // This allows access from LocalSet contexts without block_in_place
        self.pid.unwrap_or(0)
    }

    /// Get the port the proxy is listening on
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Get the path to the scenario file
    pub fn scenario_file(&self) -> &PathBuf {
        &self.scenario_file
    }

    /// Get the path to the LLM-proxy notification socket, if the proxy was
    /// launched with `--notification-socket` (proxy -> AHR tool-event bridge,
    /// Agent-Test-Matrix-Completion M4).
    pub fn notification_socket_path(&self) -> Option<&Path> {
        self.notification_socket_path.as_deref()
    }

    /// Wait for the proxy to be ready (health check)
    ///
    /// This method performs HTTP health checks against the proxy's health endpoint
    /// until it responds successfully or the maximum retry count is reached.
    pub async fn wait_ready(&self) -> Result<()> {
        let mut inner = self.inner.lock().await;

        // Check if already ready
        if inner.ready {
            debug!("Proxy already marked as ready");
            return Ok(());
        }

        // Perform health checks
        info!("Performing health checks for proxy on port {}", self.port);

        for attempt in 1..=HEALTH_CHECK_MAX_RETRIES {
            debug!(
                "Health check attempt {}/{}",
                attempt, HEALTH_CHECK_MAX_RETRIES
            );

            // Check if process is still running
            if let Some(ref mut child) = inner.child {
                if let Ok(Some(status)) = child.try_wait() {
                    anyhow::bail!("Proxy process exited prematurely with status: {:?}", status);
                }
            }

            // Try to connect to the health endpoint.
            // Use 127.0.0.1 instead of localhost to avoid DNS resolution delays
            // on macOS where localhost may resolve to IPv6 first.
            let health_url = format!("http://127.0.0.1:{}/health", self.port);
            let health_check = timeout(HEALTH_CHECK_TIMEOUT, async {
                // Use a minimal reqwest client configured for HTTP-only health checks.
                // This avoids the slow TLS certificate loading that happens with
                // reqwest::Client::new() on macOS.
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(2))
                    .build()
                    .expect("Failed to build HTTP client");
                client.get(&health_url).send().await
            });

            match health_check.await {
                Ok(Ok(response)) if response.status().is_success() => {
                    info!("Proxy health check passed on attempt {}", attempt);
                    inner.ready = true;
                    return Ok(());
                }
                Ok(Ok(response)) => {
                    debug!(
                        "Health check returned non-success status: {}",
                        response.status()
                    );
                }
                Ok(Err(e)) => {
                    debug!("Health check request failed: {}", e);
                }
                Err(_) => {
                    debug!("Health check timed out");
                }
            }

            // Wait before retrying
            if attempt < HEALTH_CHECK_MAX_RETRIES {
                sleep(HEALTH_CHECK_RETRY_INTERVAL).await;
            }
        }

        anyhow::bail!(
            "Proxy health check failed after {} attempts",
            HEALTH_CHECK_MAX_RETRIES
        )
    }

    /// Check if the proxy process is still running
    pub async fn is_running(&self) -> bool {
        let mut inner = self.inner.lock().await;
        if let Some(ref mut child) = inner.child {
            child.try_wait().ok().and_then(|status| status).is_none()
        } else {
            false
        }
    }

    /// Kill the proxy process
    ///
    /// This method sends a SIGTERM (or equivalent on Windows) to the process
    /// and waits for it to exit.
    pub async fn kill(&self) -> Result<()> {
        let mut inner = self.inner.lock().await;

        if let Some(mut child) = inner.child.take() {
            let pid = child.id();
            debug!("Killing proxy process PID: {:?}", pid);

            // Try graceful shutdown first
            #[cfg(unix)]
            {
                if let Some(pid) = pid {
                    use nix::sys::signal::{Signal, kill};
                    use nix::unistd::Pid;
                    let _ = kill(Pid::from_raw(pid as i32), Signal::SIGTERM);
                }
            }

            // On Windows, terminate the whole process tree — the proxy can
            // spawn helper children (e.g. command-trace / TLS-MITM helpers)
            // that `child.kill()` (TerminateProcess on the direct child)
            // would leave orphaned, holding inherited pipe handles open and
            // stalling test-process exit. `taskkill /T /F` walks the tree.
            #[cfg(windows)]
            {
                if let Some(pid) = pid {
                    let _ = std::process::Command::new("taskkill")
                        .args(["/PID", &pid.to_string(), "/T", "/F"])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }

            // Wait for process to exit (with timeout)
            let wait_result = timeout(Duration::from_secs(5), child.wait()).await;

            match wait_result {
                Ok(Ok(status)) => {
                    debug!("Proxy process exited with status: {:?}", status);
                    Ok(())
                }
                Ok(Err(e)) => {
                    warn!("Error waiting for proxy process: {}", e);
                    Err(e.into())
                }
                Err(_) => {
                    warn!("Timeout waiting for proxy to exit, sending SIGKILL");
                    let _ = child.kill().await;
                    Ok(())
                }
            }
        } else {
            debug!("Proxy process already killed");
            Ok(())
        }
    }

    /// Get the base URL for the proxy.
    ///
    /// Uses 127.0.0.1 instead of localhost to avoid DNS resolution delays
    /// on macOS where localhost may resolve to IPv6 first.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Get the health check URL for the proxy
    pub fn health_url(&self) -> String {
        format!("{}/health", self.base_url())
    }
}

// Implement Drop to ensure cleanup
impl Drop for ProxyHandleInner {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            warn!("ProxyHandle dropped without explicit cleanup, killing process");
            // Kill the whole process tree on Windows — see the rationale in
            // `kill()`. Prevents proxy helper children from orphaning.
            #[cfg(windows)]
            if let Some(pid) = child.id() {
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            let _ = child.start_kill();
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                    Err(_) => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies URL format types compile correctly for proxy handle.
    #[test]
    fn test_proxy_handle_construction() {
        // We can't easily test actual process spawning in unit tests,
        // but we can test the structure
        let port = 18081;

        // Just verify the types compile
        let _base_url_format = format!("http://localhost:{}", port);
        let _health_url_format = format!("http://localhost:{}/health", port);
    }

    /// Tests health check URL appends /health to base URL correctly.
    /// Uses 127.0.0.1 to match the actual implementation which avoids DNS delays.
    #[test]
    fn test_health_check_url_generation() {
        // Test URL generation logic (uses 127.0.0.1 to avoid DNS resolution delays)
        let port = 18081;
        let base_url = format!("http://127.0.0.1:{}", port);
        let health_url = format!("{}/health", base_url);

        assert_eq!(base_url, "http://127.0.0.1:18081");
        assert_eq!(health_url, "http://127.0.0.1:18081/health");
    }

    /// Tests that port announcement prefix is correctly formatted.
    #[test]
    fn test_port_announcement_prefix() {
        let line = format!("{}12345", PORT_ANNOUNCEMENT_PREFIX);
        assert_eq!(line, "[llm-api-proxy] Server listening on port 12345");

        // Verify we can parse it back
        let port_str = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX).unwrap();
        let port: u16 = port_str.parse().unwrap();
        assert_eq!(port, 12345);
    }
}
