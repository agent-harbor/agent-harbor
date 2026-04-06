// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process orchestrator: manages LLM API Proxy subprocess and in-process REST server
//! for E2E testing.
//!
//! This module provides:
//! - `ProxyHandle`: manages the lifecycle of the LLM API Proxy process running in
//!   test-server mode.
//! - `UltimateTestOrchestrator`: coordinates an in-process REST server (with default
//!   LLM provider URL pointing at the proxy), the proxy subprocess, and a seeded
//!   workspace copied from a fixture directory.

use anyhow::{Context, Result};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::AbortHandle;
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

// =============================================================================
// UltimateTestOrchestrator
// =============================================================================

/// Full test orchestrator: proxy + in-process REST server + seeded workspace.
///
/// Coordinates the lifecycle of:
/// 1. An LLM API Proxy subprocess (via `ProxyHandle`) serving scenario responses
/// 2. An in-process REST server with `default_llm_provider_url` pointing at the proxy
/// 3. A temporary workspace directory seeded from a fixture and git-initialized
///
/// The orchestrator does NOT start real QUIC-enrolled executors; the REST server
/// uses `MockHostRegistry` internally. Real executor enrollment is tested separately.
pub struct UltimateTestOrchestrator {
    /// Handle to the LLM API Proxy subprocess.
    pub proxy: ProxyHandle,
    /// Address the in-process REST server is listening on.
    pub server_addr: SocketAddr,
    /// Abort handles for the REST server and its background tasks.
    pub server_abort_handles: Vec<AbortHandle>,
    /// Path to the temporary workspace (seeded from fixture, git-initialized).
    pub workspace_dir: PathBuf,
    /// Temp directory handle — kept alive so the directory is not deleted.
    _temp_dir: tempfile::TempDir,
}

impl UltimateTestOrchestrator {
    /// Start the full test infrastructure.
    ///
    /// 1. Starts the LLM API Proxy with the given scenario file
    /// 2. Starts an in-process REST server with `default_llm_provider_url` set
    /// 3. Copies the workspace fixture to a temp directory and initializes git
    pub async fn start(scenario_path: &Path, workspace_fixture: &Path) -> Result<Self> {
        // 1. Start LLM API Proxy
        let mut proxy = ProxyHandle::start(scenario_path).await?;
        proxy.wait_ready().await?;
        let proxy_url = proxy.url();
        info!("Proxy ready at {}", proxy_url);

        // 2. Start in-process REST server with default LLM provider URL
        let (server_addr, abort_handles) = start_rest_server_with_llm_default(&proxy_url).await?;
        info!("REST server listening on {}", server_addr);

        // 3. Copy workspace fixture to temp dir and initialize git
        let temp_dir =
            tempfile::TempDir::new().context("Failed to create temp dir for workspace")?;
        let workspace_dir = temp_dir.path().join("workspace");
        copy_workspace_fixture(workspace_fixture, &workspace_dir)?;
        info!("Workspace seeded at {}", workspace_dir.display());

        Ok(Self {
            proxy,
            server_addr,
            server_abort_handles: abort_handles,
            workspace_dir,
            _temp_dir: temp_dir,
        })
    }

    /// Get the base URL for the REST server.
    pub fn server_url(&self) -> String {
        format!("http://{}", self.server_addr)
    }

    /// Get the base URL for the LLM API Proxy.
    pub fn proxy_url(&self) -> String {
        self.proxy.url()
    }

    /// Shut down all managed processes and tasks.
    pub async fn cleanup(&mut self) {
        let _ = self.proxy.kill().await;
        for handle in &self.server_abort_handles {
            handle.abort();
        }
        info!("UltimateTestOrchestrator cleaned up");
    }
}

impl Drop for UltimateTestOrchestrator {
    fn drop(&mut self) {
        for handle in &self.server_abort_handles {
            handle.abort();
        }
        // ProxyHandle has its own Drop impl that kills the child process.
    }
}

/// Start an in-process REST server with `default_llm_provider_url` configured.
///
/// This is a variant of the `start_rest_server()` in `full_e2e.rs` that also
/// sets the default LLM provider URL so that all agent-harbor tasks route their
/// LLM calls through the proxy.
async fn start_rest_server_with_llm_default(
    default_llm_provider_url: &str,
) -> Result<(SocketAddr, Vec<AbortHandle>)> {
    use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};

    let unique_db_path = std::env::temp_dir().join(format!(
        "ah_unified_e2e_{}.sqlite",
        uuid::Uuid::new_v4().as_simple()
    ));

    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: unique_db_path.to_string_lossy().to_string(),
        ..Default::default()
    };

    // Set the default LLM provider URL so tasks automatically use the proxy.
    config.execution.default_llm_provider_url = Some(default_llm_provider_url.to_string());

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("Failed to create server dependencies")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();

    let server = Server::with_state(config, state).await.context("Failed to create server")?;

    let bound_server = server.bind().await.context("Failed to bind server")?;
    let bind_addr = bound_server.local_addr();

    info!("REST server (with LLM default) bound to {}", bind_addr);

    let server_handle = tokio::spawn(async move {
        if let Err(e) = bound_server.serve().await {
            warn!("REST server error: {}", e);
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());

    // Brief pause for server to accept connections.
    sleep(Duration::from_millis(100)).await;

    Ok((bind_addr, bg_abort_handles))
}

/// Copy a workspace fixture directory to a target path and initialize a git repo.
///
/// Recursively copies all files and directories from `fixture_src` to `target_dir`,
/// then runs `git init` and creates an initial empty commit so the workspace is
/// a valid git repository (required by `RepoConfig`).
fn copy_workspace_fixture(fixture_src: &Path, target_dir: &Path) -> Result<()> {
    anyhow::ensure!(
        fixture_src.is_dir(),
        "Fixture source is not a directory: {}",
        fixture_src.display()
    );

    copy_dir_recursive(fixture_src, target_dir)
        .with_context(|| format!("Failed to copy fixture from {}", fixture_src.display()))?;

    // Initialize git repo.
    let git_init = std::process::Command::new("git")
        .args(["init", "--initial-branch", "main"])
        .current_dir(target_dir)
        .output()
        .context("Failed to run git init in workspace")?;
    anyhow::ensure!(
        git_init.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&git_init.stderr)
    );

    // Stage all files and create initial commit.
    let git_add = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(target_dir)
        .output()
        .context("Failed to run git add in workspace")?;
    anyhow::ensure!(
        git_add.status.success(),
        "git add failed: {}",
        String::from_utf8_lossy(&git_add.stderr)
    );

    let git_commit = std::process::Command::new("git")
        .args([
            "-c",
            "user.email=test@e2e.test",
            "-c",
            "user.name=E2E Test",
            "commit",
            "--allow-empty",
            "-m",
            "Initial workspace from fixture",
        ])
        .current_dir(target_dir)
        .output()
        .context("Failed to run git commit in workspace")?;
    anyhow::ensure!(
        git_commit.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&git_commit.stderr)
    );

    debug!(
        "Workspace fixture copied and git-initialized at {}",
        target_dir.display()
    );
    Ok(())
}

/// Recursively copy a directory tree.
fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)
        .with_context(|| format!("Failed to create directory: {}", dst.display()))?;

    for entry in std::fs::read_dir(src)
        .with_context(|| format!("Failed to read directory: {}", src.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());

        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path).with_context(|| {
                format!(
                    "Failed to copy {} -> {}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }

    Ok(())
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
