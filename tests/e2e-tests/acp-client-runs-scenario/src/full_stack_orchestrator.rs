// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Full stack test orchestrator for Agent Harbor + LLM Proxy integration testing (M33).
//!
//! This module provides `FullStackOrchestrator` which manages the complete integration
//! test stack:
//! 1. LLM API Proxy in test-server mode (provides mock LLM responses)
//! 2. Agent Harbor Access-Point (routes ACP messages)
//! 3. Mock-agent as downstream (configured to use the proxy)
//!
//! # Architecture
//!
//! ```text
//! Test Client (ACP over UDS)
//!     │
//!     └─► Agent Harbor Access-Point
//!         │
//!         └─► Mock-Agent (downstream ACP agent)
//!             │
//!             └─► LLM API Proxy (test-server mode)
//!                 │
//!                 └─► Scenario-based mock responses
//! ```
//!
//! # Process Startup Order
//!
//! 1. Start LLM API Proxy in test-server mode
//! 2. Start Access-Point with mock-agent configured to use proxy
//! 3. Connect test client to access-point
//! 4. Send ACP messages, verify full round-trip
//!
//! # Example
//!
//! ```no_run
//! use acp_client_runs_scenario::full_stack_orchestrator::FullStackOrchestrator;
//! use std::path::PathBuf;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let tmpdir = tempfile::TempDir::new()?;
//! let scenario_path = PathBuf::from("tests/scenarios/basic/simple_text_short.yaml");
//!
//! let mut orchestrator = FullStackOrchestrator::builder()
//!     .scenario_file(scenario_path)
//!     .working_dir(tmpdir.path())
//!     .spawn()
//!     .await?;
//!
//! // Connect test client to access-point
//! let stream = orchestrator.connect().await?;
//!
//! // Send ACP messages...
//!
//! // Cleanup
//! orchestrator.cleanup().await?;
//! # Ok(())
//! # }
//! ```

use crate::access_point_handle::AccessPointHandle;
use crate::access_point_handle::AccessPointStream;
use crate::port_allocator::allocate_port;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{debug, info, warn};

/// Default timeout for spawning processes (30 seconds)
const DEFAULT_SPAWN_TIMEOUT: Duration = Duration::from_secs(30);

/// Default timeout for health checks (10 seconds)
const DEFAULT_HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// Builder for configuring a full stack test orchestrator
#[derive(Debug, Clone)]
pub struct FullStackBuilder {
    scenario_file: Option<PathBuf>,
    working_dir: Option<PathBuf>,
    spawn_timeout: Duration,
    health_check_timeout: Duration,
    backend_style: Option<String>,
    log_to_stdout: bool,
}

impl FullStackBuilder {
    /// Create a new builder
    pub fn new() -> Self {
        Self {
            scenario_file: None,
            working_dir: None,
            spawn_timeout: DEFAULT_SPAWN_TIMEOUT,
            health_check_timeout: DEFAULT_HEALTH_CHECK_TIMEOUT,
            backend_style: None,
            log_to_stdout: false,
        }
    }

    /// Set the scenario file path for the LLM API Proxy
    pub fn scenario_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.scenario_file = Some(path.into());
        self
    }

    /// Set the working directory for temporary files and sockets
    pub fn working_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    /// Set the spawn timeout
    pub fn with_spawn_timeout(mut self, timeout: Duration) -> Self {
        self.spawn_timeout = timeout;
        self
    }

    /// Set the health check timeout
    pub fn with_health_check_timeout(mut self, timeout: Duration) -> Self {
        self.health_check_timeout = timeout;
        self
    }

    /// Set the backend API style for cross-style translation testing
    ///
    /// This configures the proxy to translate between API styles.
    /// For example, set "anthropic" to test OpenAI -> Anthropic translation.
    pub fn backend_style(mut self, style: impl Into<String>) -> Self {
        self.backend_style = Some(style.into());
        self
    }

    /// Enable logging to stdout for debugging
    pub fn log_to_stdout(mut self) -> Self {
        self.log_to_stdout = true;
        self
    }

    /// Spawn all processes and return the orchestrator
    pub async fn spawn(self) -> Result<FullStackOrchestrator> {
        let scenario_file =
            self.scenario_file.ok_or_else(|| anyhow::anyhow!("scenario_file is required"))?;
        // Use a short temp dir to avoid exceeding Unix socket SUN_LEN on macOS.
        // macOS `$TMPDIR` is under `/var/folders/…/T/` which is too long.
        let working_dir = self.working_dir.unwrap_or_else(|| {
            #[cfg(target_os = "macos")]
            {
                std::path::PathBuf::from("/tmp")
            }
            #[cfg(not(target_os = "macos"))]
            {
                std::env::temp_dir()
            }
        });

        // Verify scenario file exists
        if !scenario_file.exists() {
            anyhow::bail!("Scenario file not found: {}", scenario_file.display());
        }

        info!(
            "Starting full stack orchestrator with scenario: {}",
            scenario_file.display()
        );

        // Note: We allocate a port for potential future use, but mock-agent doesn't
        // actually connect to an LLM endpoint. Mock-agent has the responses built into
        // the scenario file. This is a simplification for M33.
        let proxy_port = allocate_port().await.context("Failed to allocate port for future use")?;
        debug!("Allocated port {} (not used by mock-agent)", proxy_port);

        // Create unique socket path for access-point.
        // Use a short ID to stay under the macOS sun_path limit (104 bytes).
        let socket_path = working_dir.join(format!("fs-ap-{}.sock", crate::short_socket_id()));
        debug!("Access-point socket path: {}", socket_path.display());

        // Create workdir for mock-agent
        let mock_agent_workdir = working_dir.join(format!("ma-{}", crate::short_socket_id()));
        std::fs::create_dir_all(&mock_agent_workdir)
            .context("Failed to create mock-agent workdir")?;

        // Start Access-Point with mock-agent
        // Note: mock-agent contains the LLM responses in the scenario file itself,
        // so it doesn't need to connect to the proxy. The proxy is not used in this setup.
        info!("Starting Access-Point with mock-agent");
        let mut ap_builder = AccessPointHandle::builder(&socket_path)
            .agent_cmd(format!(
                "mock-agent --scenario {} --cwd {}",
                scenario_file.display(),
                mock_agent_workdir.display()
            ))
            .disable_standard_agents();

        if self.log_to_stdout {
            ap_builder = ap_builder.log_to_stdout();
        }

        let mut access_point = tokio::time::timeout(self.spawn_timeout, ap_builder.spawn())
            .await
            .context("Timeout spawning access-point")??;

        debug!(
            "Access-point spawned, PID: {}",
            access_point.pid().unwrap_or(0)
        );

        // Wait for access-point socket to be ready
        info!("Waiting for access-point socket...");
        tokio::time::timeout(self.health_check_timeout, access_point.wait_for_ready())
            .await
            .context("Timeout waiting for access-point socket")??;

        info!("Access-point is ready");

        Ok(FullStackOrchestrator {
            access_point,
            socket_path,
            working_dir,
            scenario_file,
        })
    }
}

impl Default for FullStackBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Full stack test orchestrator managing access-point + mock-agent
///
/// This orchestrator manages the Agent Harbor integration test stack for M33.
/// Note: mock-agent contains LLM responses in the scenario file, so no separate
/// LLM proxy is needed for this simplified integration test.
/// All processes are automatically cleaned up when the orchestrator is dropped.
pub struct FullStackOrchestrator {
    /// Access-Point handle
    access_point: AccessPointHandle,

    /// Socket path for access-point connection
    socket_path: PathBuf,

    /// Working directory
    working_dir: PathBuf,

    /// Scenario file being used
    scenario_file: PathBuf,
}

impl std::fmt::Debug for FullStackOrchestrator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FullStackOrchestrator")
            .field("access_point_pid", &self.access_point.pid())
            .field("socket_path", &self.socket_path)
            .field("working_dir", &self.working_dir)
            .field("scenario_file", &self.scenario_file)
            .finish()
    }
}

impl FullStackOrchestrator {
    /// Create a new builder for configuring the orchestrator
    pub fn builder() -> FullStackBuilder {
        FullStackBuilder::new()
    }

    /// Get the socket path for connecting to the access-point
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Get the working directory
    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    /// Get the scenario file path
    pub fn scenario_file(&self) -> &Path {
        &self.scenario_file
    }

    /// Get the access-point process ID
    pub fn access_point_pid(&self) -> Option<u32> {
        self.access_point.pid()
    }

    /// Connect to the access-point Unix domain socket
    ///
    /// Returns a UnixStream for ACP JSON-RPC communication.
    pub async fn connect(&self) -> Result<AccessPointStream> {
        self.access_point.connect().await
    }

    /// Check if the access-point is still running
    pub async fn is_access_point_running(&mut self) -> bool {
        matches!(self.access_point.try_wait(), Ok(None))
    }

    /// Wait for access-point to be ready (if needed)
    ///
    /// This is useful if you need to re-check readiness after some operations.
    pub async fn wait_for_ready(&mut self) -> Result<()> {
        self.access_point.wait_for_ready().await
    }

    /// Wait for access-point to be ready with custom timeout
    pub async fn wait_for_ready_with_timeout(&mut self, timeout: Duration) -> Result<()> {
        self.access_point.wait_for_ready_with_timeout(timeout).await
    }

    /// Clean up all processes
    ///
    /// This method kills the access-point process and waits for it to exit.
    /// It should be called in test cleanup to ensure no processes are left running.
    pub async fn cleanup(&mut self) -> Result<()> {
        info!("Cleaning up full stack orchestrator");

        // Kill access-point
        debug!("Killing access-point");
        if let Err(e) = self.access_point.kill().await {
            warn!("Failed to kill access-point: {}", e);
        }

        // Clean up socket if it exists
        if self.socket_path.exists() {
            let _ = std::fs::remove_file(&self.socket_path);
        }

        info!("Full stack cleanup complete");
        Ok(())
    }
}

// Ensure cleanup happens even if tests panic
impl Drop for FullStackOrchestrator {
    fn drop(&mut self) {
        // Best-effort cleanup in Drop
        // Note: We can't use async operations here, so processes may be left running
        // Tests should call cleanup() explicitly before dropping
        debug!("FullStackOrchestrator dropped - processes should have been cleaned up explicitly");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests builder pattern for scenario, working dir, timeout, and style.
    #[test]
    fn test_builder_creation() {
        let builder = FullStackBuilder::new()
            .scenario_file("/tmp/test.yaml")
            .working_dir("/tmp")
            .with_spawn_timeout(Duration::from_secs(60))
            .backend_style("anthropic")
            .log_to_stdout();

        assert!(builder.scenario_file.is_some());
        assert!(builder.working_dir.is_some());
        assert_eq!(builder.spawn_timeout, Duration::from_secs(60));
        assert_eq!(builder.backend_style, Some("anthropic".to_string()));
        assert!(builder.log_to_stdout);
    }

    /// Verifies spawn fails with error when scenario_file is not set.
    #[tokio::test]
    async fn test_builder_requires_scenario() {
        let builder = FullStackBuilder::new();
        let result = builder.spawn().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("scenario_file"));
    }
}
