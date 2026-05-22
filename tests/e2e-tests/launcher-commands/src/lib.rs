// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test utilities for launcher command integration tests.
//!
//! These tests exercise the direct agent launcher CLI commands (`ah codex`,
//! `ah claude`, etc.) as real processes, verifying that the full CLI pipeline
//! produces the expected side effects when backed by the LLM mock server.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};

/// Timeout for waiting for the LLM API Proxy port announcement.
const PORT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Prefix used by the proxy when announcing its listening port.
const PORT_ANNOUNCEMENT_PREFIX: &str = "[llm-api-proxy] Server listening on port ";

/// Health check timeout per attempt.
const HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Max health check retries.
const HEALTH_CHECK_MAX_RETRIES: usize = 10;

/// Interval between health check retries.
const HEALTH_CHECK_RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Resolve the `llm-api-proxy` binary from the workspace build output.
pub fn resolve_llm_api_proxy_bin() -> PathBuf {
    if let Ok(bin) = std::env::var("LLM_API_PROXY_BIN") {
        return PathBuf::from(bin);
    }

    let binary_name = if cfg!(windows) {
        "llm-api-proxy.exe"
    } else {
        "llm-api-proxy"
    };

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.ancestors().find(|p| p.join("Justfile").exists()) {
        let debug_bin = repo_root.join("target").join("debug").join(binary_name);
        if debug_bin.exists() {
            return debug_bin;
        }

        let release_bin = repo_root.join("target").join("release").join(binary_name);
        if release_bin.exists() {
            return release_bin;
        }
    }

    PathBuf::from("llm-api-proxy")
}

/// Resolve the `ah` binary from the workspace build output.
///
/// Resolution order:
/// 1. `AH_BIN` environment variable (explicit override)
/// 2. `CARGO_BIN_EXE_ah` (set by cargo for workspace binaries in integration tests)
/// 3. PATH lookup for `ah` in the target directory
/// 4. Fallback to bare `ah` (relies on PATH)
pub fn resolve_ah_bin() -> PathBuf {
    if let Ok(bin) = std::env::var("AH_BIN") {
        return PathBuf::from(bin);
    }

    // Cargo sets CARGO_BIN_EXE_<name> for binaries in the same workspace
    if let Ok(bin) = std::env::var("CARGO_BIN_EXE_ah") {
        return PathBuf::from(bin);
    }

    let binary_name = if cfg!(windows) { "ah.exe" } else { "ah" };

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.ancestors().find(|p| p.join("Justfile").exists()) {
        let debug_bin = repo_root.join("target").join("debug").join(binary_name);
        if debug_bin.exists() {
            return debug_bin;
        }

        let release_bin = repo_root.join("target").join("release").join(binary_name);
        if release_bin.exists() {
            return release_bin;
        }
    }

    // Fall back to PATH, which works inside nix develop shells
    PathBuf::from("ah")
}

/// Resolve the scenario file path relative to the repo root.
pub fn resolve_scenario_file(relative_path: &str) -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.ancestors().find(|p| p.join("Justfile").exists()) {
        repo_root.join(relative_path)
    } else {
        PathBuf::from(relative_path)
    }
}

/// Handle for a running LLM API Proxy test server process.
///
/// Spawns `llm-api-proxy test-server` with dynamic port allocation and
/// provides the discovered port for use in test CLI invocations.
pub struct ProxyHandle {
    child: Option<tokio::process::Child>,
    port: u16,
}

impl ProxyHandle {
    /// Spawn the LLM API Proxy in test-server mode with dynamic port allocation.
    ///
    /// Reads stdout to discover the OS-assigned port from the proxy's announcement line.
    pub async fn spawn(scenario_file: &Path, agent_type: &str, working_dir: &Path) -> Result<Self> {
        let bin = resolve_llm_api_proxy_bin();

        let mut cmd = tokio::process::Command::new(&bin);
        cmd.arg("test-server")
            .arg("--port")
            .arg("0")
            .arg("--scenario-file")
            .arg(scenario_file)
            .arg("--agent-type")
            .arg(agent_type);

        // Set up a temp dir for agent requests to avoid writing into the repo.
        let agent_requests_dir = working_dir.join("llm-api-proxy-agent-requests");
        cmd.env("LLM_API_PROXY_AGENT_REQUESTS_DIR", &agent_requests_dir);

        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        // Backstop cleanup: if the handle is dropped without an explicit
        // kill() (e.g. a test panics before its cleanup runs), tokio
        // terminates the child. Windows has no signal-based shutdown, so the
        // drop path is the only cross-platform safety net for the child.
        cmd.kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn llm-api-proxy at {:?}", bin))?;

        // Read stdout to discover the port
        let stdout = child.stdout.take().context("Failed to capture proxy stdout")?;

        let port = tokio::time::timeout(PORT_DISCOVERY_TIMEOUT, async {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let mut reader = BufReader::new(stdout).lines();
            while let Some(line) = reader.next_line().await? {
                if let Some(port_str) = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX) {
                    let port: u16 = port_str
                        .trim()
                        .parse()
                        .with_context(|| format!("Failed to parse port from: {}", line))?;
                    return Ok(port);
                }
            }
            anyhow::bail!("Proxy exited without port announcement")
        })
        .await
        .context("Timeout waiting for proxy port announcement")??;

        let handle = Self {
            child: Some(child),
            port,
        };

        // Wait for health check
        handle.wait_ready().await?;

        Ok(handle)
    }

    /// Get the port the proxy is listening on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Get the base URL.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Wait for the proxy to respond to health checks.
    async fn wait_ready(&self) -> Result<()> {
        let client =
            reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build()?;

        let health_url = format!("{}/health", self.base_url());

        for attempt in 1..=HEALTH_CHECK_MAX_RETRIES {
            match tokio::time::timeout(HEALTH_CHECK_TIMEOUT, client.get(&health_url).send()).await {
                Ok(Ok(resp)) if resp.status().is_success() => return Ok(()),
                _ => {
                    if attempt < HEALTH_CHECK_MAX_RETRIES {
                        tokio::time::sleep(HEALTH_CHECK_RETRY_INTERVAL).await;
                    }
                }
            }
        }
        anyhow::bail!(
            "Proxy health check failed after {} attempts",
            HEALTH_CHECK_MAX_RETRIES
        )
    }

    /// Kill the proxy process.
    ///
    /// On Unix a graceful `SIGTERM` is attempted first so the proxy can flush
    /// and shut down cleanly. On Windows there is no `SIGTERM`, and if the
    /// proxy ignores `SIGTERM` on Unix, the process is force-killed. Either
    /// way the child is awaited to completion so it cannot linger as an
    /// orphan — an orphaned `test-server` keeps inherited stdio handles open
    /// and wedges the test runner.
    pub async fn kill(&mut self) -> Result<()> {
        if let Some(mut child) = self.child.take() {
            // Try a graceful shutdown first so the proxy can flush.
            #[cfg(unix)]
            {
                if let Some(pid) = child.id() {
                    use nix::sys::signal::{Signal, kill};
                    use nix::unistd::Pid;
                    let _ = kill(Pid::from_raw(pid as i32), Signal::SIGTERM);
                }
            }

            // On Windows, terminate the whole process tree. There is no
            // SIGTERM, and the proxy can spawn helper children that
            // `child.kill()` (TerminateProcess on the direct child only)
            // would leave orphaned, holding inherited stdio handles open and
            // stalling test-runner exit. `taskkill /T` walks the tree.
            #[cfg(windows)]
            {
                if let Some(pid) = child.id() {
                    let _ = std::process::Command::new("taskkill")
                        .args(["/PID", &pid.to_string(), "/T", "/F"])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }

            if tokio::time::timeout(Duration::from_secs(5), child.wait())
                .await
                .is_err()
            {
                // Graceful shutdown did not complete in time — force-kill the
                // direct child and reap it so it cannot linger as an orphan.
                let _ = child.kill().await;
            }
        }
        Ok(())
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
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
