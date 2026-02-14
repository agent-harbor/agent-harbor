// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test orchestrator for long-horizon task execution E2E tests.
//!
//! The `LongHorizonTestOrchestrator` manages the complete lifecycle of an E2E test:
//! 1. Sets up the test workspace with agent wrappers
//! 2. Starts the LLM API Proxy in coordinated mode
//! 3. Starts the REST API server
//! 4. Executes tasks with the agent-harbor executor
//! 5. Collects events and verifies outcomes
//! 6. Cleans up resources
//!
//! # Example
//!
//! ```no_run
//! use task_executor_integration::orchestrator::LongHorizonTestOrchestrator;
//! use std::path::Path;
//!
//! async fn run_test() -> anyhow::Result<()> {
//!     let mut orchestrator = LongHorizonTestOrchestrator::setup(
//!         Path::new("scenarios/simple-one-off.yaml")
//!     ).await?;
//!
//!     let result = orchestrator.run_task("Create hello.py").await?;
//!     orchestrator.verify(&result)?;
//!     orchestrator.cleanup().await?;
//!     Ok(())
//! }
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::process::Child;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::events::{EventCollector, TestEvent};
use crate::scenario::CoordinatedScenario;
use crate::wrapper;
use crate::{Result, TestConfig, TestError};

// Note: These constants will be used when full E2E orchestration is implemented.
// They are retained here to document the expected timeouts and retry behavior.

// /// Default timeout for spawning processes.
// const DEFAULT_SPAWN_TIMEOUT: Duration = Duration::from_secs(30);
//
// /// Default timeout for health checks.
// const DEFAULT_HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(10);
//
// /// Maximum retries for health checks.
// const HEALTH_CHECK_MAX_RETRIES: usize = 20;
//
// /// Interval between health check retries.
// const HEALTH_CHECK_RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Result of a task execution.
#[derive(Debug, Clone)]
pub struct TaskExecutionResult {
    /// Task ID assigned by the server.
    pub task_id: String,

    /// Events collected during execution.
    pub events: Vec<TestEvent>,

    /// Final outcome of the task (if any).
    pub outcome: Option<String>,

    /// Strategy selected by the startup agent (if any).
    pub strategy: Option<String>,

    /// Number of loop iterations (for loop-based execution).
    pub iterations: u32,

    /// Duration of the task execution.
    pub duration: Duration,
}

/// Test orchestrator for long-horizon E2E tests.
///
/// Manages the lifecycle of all components needed for testing:
/// - LLM API Proxy (in coordinated multi-role mode)
/// - REST API Server
/// - Agent wrapper scripts
/// - Event collection
pub struct LongHorizonTestOrchestrator {
    /// Test configuration.
    config: TestConfig,

    /// The loaded coordinated scenario.
    scenario: CoordinatedScenario,

    /// Working directory for the test workspace.
    workspace_dir: PathBuf,

    /// Directory containing agent wrapper scripts.
    wrapper_dir: PathBuf,

    /// Port for the LLM API Proxy.
    proxy_port: u16,

    /// Port for the REST API server.
    server_port: u16,

    /// Handle to the LLM API Proxy process.
    proxy_process: Option<Child>,

    /// Handle to the REST API server process.
    server_process: Option<Child>,

    /// Event collector for verification.
    event_collector: Arc<Mutex<EventCollector>>,
}

impl LongHorizonTestOrchestrator {
    /// Set up the E2E test environment with the given scenario.
    ///
    /// This method:
    /// 1. Loads and validates the coordinated scenario
    /// 2. Creates the test workspace directory
    /// 3. Installs agent wrapper scripts
    /// 4. Allocates ports for proxy and server
    /// 5. Starts the LLM API Proxy in coordinated mode
    /// 6. Starts the REST API server
    pub async fn setup(scenario_path: &Path) -> Result<Self> {
        Self::setup_with_config(TestConfig::new(scenario_path)).await
    }

    /// Set up with explicit configuration.
    pub async fn setup_with_config(config: TestConfig) -> Result<Self> {
        info!(
            "Setting up long-horizon test orchestrator with scenario: {}",
            config.scenario_path.display()
        );

        // Load and validate scenario
        let scenario = CoordinatedScenario::load(&config.scenario_path)?;
        scenario.validate()?;
        info!("Loaded scenario: {}", scenario.meta.name);

        // Create workspace directory
        let workspace_dir = config.workspace_dir.clone();
        std::fs::create_dir_all(&workspace_dir).map_err(|e| {
            TestError::Io(std::io::Error::new(
                e.kind(),
                format!("Failed to create workspace: {}", e),
            ))
        })?;

        // Create wrapper directory
        let wrapper_dir = workspace_dir.join("agent-wrappers");
        std::fs::create_dir_all(&wrapper_dir)?;

        // Allocate ports
        let proxy_port = allocate_port().await?;
        let server_port = allocate_port().await?;
        info!(
            "Allocated ports: proxy={}, server={}",
            proxy_port, server_port
        );

        let orchestrator = Self {
            config,
            scenario,
            workspace_dir,
            wrapper_dir,
            proxy_port,
            server_port,
            proxy_process: None,
            server_process: None,
            event_collector: Arc::new(Mutex::new(EventCollector::new())),
        };

        // Install wrapper scripts
        orchestrator.install_wrappers()?;

        // Start proxy (placeholder - would spawn real process)
        // orchestrator.start_proxy().await?;

        // Start server (placeholder - would spawn real process)
        // orchestrator.start_server().await?;

        Ok(orchestrator)
    }

    /// Install agent wrapper scripts in the wrapper directory.
    fn install_wrappers(&self) -> Result<()> {
        let proxy_url = format!("http://localhost:{}", self.proxy_port);
        wrapper::install_wrappers(&self.wrapper_dir, &proxy_url)?;
        info!(
            "Installed agent wrappers in: {}",
            self.wrapper_dir.display()
        );
        Ok(())
    }

    /// Build environment variables for child processes.
    ///
    /// Sets up PATH to include wrapper scripts and environment variables
    /// needed by the wrappers.
    pub fn build_wrapper_env(&self) -> HashMap<String, String> {
        let mut env = HashMap::new();

        // Add wrapper directory to PATH
        let current_path = std::env::var("PATH").unwrap_or_default();
        let new_path = format!("{}:{}", self.wrapper_dir.display(), current_path);
        env.insert("PATH".to_string(), new_path);

        // Set proxy URL for wrappers
        env.insert(
            "AH_E2E_PROXY_URL".to_string(),
            format!("http://localhost:{}", self.proxy_port),
        );

        // Set test API key
        env.insert("AH_E2E_API_KEY".to_string(), "test-key".to_string());

        // Enable debug output if verbose
        if self.config.verbose {
            env.insert("AH_E2E_DEBUG".to_string(), "1".to_string());
        }

        env
    }

    /// Execute a task with the given prompt.
    ///
    /// This method:
    /// 1. Creates a task via the REST API with agent-harbor executor
    /// 2. Collects SSE events during execution
    /// 3. Waits for task completion
    /// 4. Returns the collected results
    pub async fn run_task(&self, prompt: &str) -> Result<TaskExecutionResult> {
        info!("Running task with prompt: {}", prompt);
        let start_time = std::time::Instant::now();

        // For now, return a placeholder result
        // In full implementation, this would:
        // 1. POST to /tasks to create task with agent-harbor executor
        // 2. Subscribe to SSE events
        // 3. Collect events until completion
        // 4. Return collected results

        let task_id = uuid::Uuid::new_v4().to_string();
        let events = self.event_collector.lock().await.events().to_vec();

        Ok(TaskExecutionResult {
            task_id,
            events,
            outcome: None,
            strategy: None,
            iterations: 0,
            duration: start_time.elapsed(),
        })
    }

    /// Verify that the execution result matches expected outcomes.
    pub fn verify(&self, result: &TaskExecutionResult) -> Result<()> {
        info!("Verifying task execution result");

        // Verify expected events
        self.verify_expected_events(&result.events)?;

        // Verify expected outcome
        if let Some(expected_outcome) = &self.scenario.meta.expected_outcome {
            if let Some(actual_outcome) = &result.outcome {
                if actual_outcome != expected_outcome {
                    return Err(TestError::EventVerification {
                        message: format!(
                            "Expected outcome '{}', got '{}'",
                            expected_outcome, actual_outcome
                        ),
                    });
                }
            }
        }

        // Verify expected iterations
        if let Some(expected_iterations) = self.scenario.meta.expected_iterations {
            if result.iterations != expected_iterations {
                return Err(TestError::EventVerification {
                    message: format!(
                        "Expected {} iterations, got {}",
                        expected_iterations, result.iterations
                    ),
                });
            }
        }

        info!("Verification passed");
        Ok(())
    }

    /// Verify that expected events occurred in the collected events.
    fn verify_expected_events(&self, _actual_events: &[TestEvent]) -> Result<()> {
        // For each expected event, verify it occurred
        // This is a placeholder - full implementation would do proper matching
        for expected in &self.scenario.expected_events {
            debug!("Checking expected event: {}", expected.description());
            // TODO: Match against actual events
        }
        Ok(())
    }

    /// Clean up all resources.
    pub async fn cleanup(&mut self) -> Result<()> {
        info!("Cleaning up orchestrator resources");

        // Kill server process
        if let Some(mut server) = self.server_process.take() {
            debug!("Killing server process");
            let _ = server.kill().await;
        }

        // Kill proxy process
        if let Some(mut proxy) = self.proxy_process.take() {
            debug!("Killing proxy process");
            let _ = proxy.kill().await;
        }

        // Clean up workspace if not keeping
        if !self.config.keep_workspace {
            debug!(
                "Removing workspace directory: {}",
                self.workspace_dir.display()
            );
            let _ = std::fs::remove_dir_all(&self.workspace_dir);
        }

        info!("Cleanup complete");
        Ok(())
    }

    /// Get the proxy URL for this test.
    pub fn proxy_url(&self) -> String {
        format!("http://localhost:{}", self.proxy_port)
    }

    /// Get the server URL for this test.
    pub fn server_url(&self) -> String {
        format!("http://localhost:{}", self.server_port)
    }

    /// Get the workspace directory path.
    pub fn workspace_dir(&self) -> &Path {
        &self.workspace_dir
    }

    /// Get the loaded scenario.
    pub fn scenario(&self) -> &CoordinatedScenario {
        &self.scenario
    }
}

impl Drop for LongHorizonTestOrchestrator {
    fn drop(&mut self) {
        if self.proxy_process.is_some() || self.server_process.is_some() {
            warn!(
                "LongHorizonTestOrchestrator dropped with active processes. \
                 Call cleanup() explicitly in tests."
            );
        }
    }
}

/// Allocate an available port by binding to port 0.
async fn allocate_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(TestError::Io)?;

    let addr = listener.local_addr().map_err(TestError::Io)?;
    let port = addr.port();
    drop(listener);
    Ok(port)
}

// Note: wait_for_ready will be implemented when full E2E orchestration is added.
// It will perform HTTP health checks against the proxy/server endpoints.
// See the acp-client-runs-scenario crate for reference implementation.

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies port allocation returns valid port numbers.
    #[tokio::test]
    async fn test_port_allocation() {
        let port = allocate_port().await.expect("Should allocate port");
        assert!(port > 1024, "Port should be unprivileged");
    }

    /// Verifies wrapper environment variables are set correctly.
    #[tokio::test]
    async fn test_wrapper_env_building() {
        // Create a minimal orchestrator for testing
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let scenario_path = temp_dir.path().join("test.yaml");

        // Write minimal scenario
        std::fs::write(
            &scenario_path,
            r#"
meta:
  name: test
  description: test
roles:
  test_role:
    api_style: anthropic
    turns:
      - prompt_contains: "test"
        response:
          content: "test"
          stop_reason: end_turn
expected_events: []
"#,
        )
        .expect("write scenario");

        let config = TestConfig::new(&scenario_path).with_workspace_dir(temp_dir.path());

        let orchestrator =
            LongHorizonTestOrchestrator::setup_with_config(config).await.expect("setup");

        let env = orchestrator.build_wrapper_env();

        assert!(env.contains_key("PATH"));
        assert!(env.contains_key("AH_E2E_PROXY_URL"));
        assert!(env.contains_key("AH_E2E_API_KEY"));
        assert!(env["AH_E2E_PROXY_URL"].contains(&orchestrator.proxy_port.to_string()));
    }

    /// Verifies TaskExecutionResult fields are accessible.
    #[test]
    fn test_task_execution_result() {
        let result = TaskExecutionResult {
            task_id: "test-123".to_string(),
            events: vec![],
            outcome: Some("development_complete".to_string()),
            strategy: Some("ONE_OFF".to_string()),
            iterations: 1,
            duration: Duration::from_secs(5),
        };

        assert_eq!(result.task_id, "test-123");
        assert_eq!(result.outcome, Some("development_complete".to_string()));
        assert_eq!(result.strategy, Some("ONE_OFF".to_string()));
        assert_eq!(result.iterations, 1);
    }
}
