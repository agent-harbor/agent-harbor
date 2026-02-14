// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E testing infrastructure for long-horizon task execution verification.
//!
//! This crate provides comprehensive test harness for verifying the Task Executor
//! Integration (M7), which allows testing of:
//!
//! - Strategy selection by the Start-Up Agent (ONE-OFF, PLANNING, RESEARCH, etc.)
//! - Multi-agent orchestration loops with coordinated scenarios
//! - Native vs Agent Harbor executor comparison
//! - Full loop iteration testing
//!
//! # Architecture
//!
//! The test infrastructure uses agent wrapper scripts to intercept agent invocations
//! and redirect them to an LLM API Proxy configured with coordinated scenario files.
//! This enables deterministic testing of multi-agent systems where each agent role
//! follows a scripted response sequence.
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                      E2E TEST ENVIRONMENT                               │
//! │                                                                          │
//! │  ┌──────────────────────────────────────────────────────────────────┐   │
//! │  │                    LongHorizonTestOrchestrator                    │   │
//! │  │  • Sets up test workspace                                         │   │
//! │  │  • Configures PATH with agent wrappers                            │   │
//! │  │  • Launches LLM API Proxy with coordinated scenarios              │   │
//! │  │  • Starts REST API server                                         │   │
//! │  │  • Collects events and verifies outcomes                          │   │
//! │  └───────────────────────────────┬──────────────────────────────────┘   │
//! │                                  │                                       │
//! │          ┌───────────────────────┴───────────────────────┐              │
//! │          │                                                │              │
//! │          ▼                                                ▼              │
//! │  ┌────────────────┐                            ┌──────────────────────┐ │
//! │  │ Agent Wrapper  │  ───────────────────────▶  │  LLM API Proxy       │ │
//! │  │ (intercepts)   │        LLM API calls       │  (multi-role mode)   │ │
//! │  │                │  ◀───────────────────────  │                      │ │
//! │  │ Redirects to   │      Scripted responses    │  Routes by role      │ │
//! │  │ proxy          │                            └──────────────────────┘ │
//! │  └────────────────┘                                                      │
//! └─────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Modules
//!
//! - [`scenario`]: Coordinated scenario file parsing for multi-role testing
//! - [`orchestrator`]: Test orchestrator managing the complete E2E lifecycle
//! - [`wrapper`]: Agent wrapper script generation and installation
//! - [`events`]: Event collection and verification utilities
//!
//! # Example
//!
//! ```no_run
//! use task_executor_integration::orchestrator::LongHorizonTestOrchestrator;
//! use std::path::Path;
//!
//! async fn run_test() -> anyhow::Result<()> {
//!     // Set up the test environment with a coordinated scenario
//!     let mut orchestrator = LongHorizonTestOrchestrator::setup(
//!         Path::new("scenarios/simple-one-off.yaml")
//!     ).await?;
//!
//!     // Execute a task and collect results
//!     let result = orchestrator.run_task(
//!         "Create a hello.py file with a greet function"
//!     ).await?;
//!
//!     // Verify the execution matched expectations
//!     orchestrator.verify(&result)?;
//!
//!     // Clean up
//!     orchestrator.cleanup().await?;
//!     Ok(())
//! }
//! ```

pub mod events;
pub mod orchestrator;
pub mod scenario;
pub mod wrapper;

use std::path::PathBuf;

/// Test harness error types for long-horizon E2E testing.
#[derive(Debug, thiserror::Error)]
pub enum TestError {
    /// Failed to load or parse a coordinated scenario file.
    #[error("Scenario loading failed: {0}")]
    ScenarioLoad(String),

    /// Failed to spawn or communicate with an agent process.
    #[error("Agent error: {0}")]
    Agent(String),

    /// Failed to spawn or communicate with the LLM API Proxy.
    #[error("Proxy error: {0}")]
    Proxy(String),

    /// Failed to spawn or communicate with the REST API server.
    #[error("Server error: {0}")]
    Server(String),

    /// Event verification failed - expected events did not match actual.
    #[error("Event verification failed: {message}")]
    EventVerification { message: String },

    /// Strategy selection did not match expected strategy.
    #[error("Strategy mismatch: expected {expected}, got {actual}")]
    StrategyMismatch { expected: String, actual: String },

    /// Timeout waiting for an operation to complete.
    #[error("Timeout: {0}")]
    Timeout(String),

    /// I/O error during test execution.
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    /// Generic error wrapper.
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

/// Result type for long-horizon E2E tests.
pub type Result<T> = std::result::Result<T, TestError>;

/// Configuration for long-horizon E2E tests.
#[derive(Debug, Clone)]
pub struct TestConfig {
    /// Path to the coordinated scenario file.
    pub scenario_path: PathBuf,

    /// Working directory for the test workspace.
    pub workspace_dir: PathBuf,

    /// Timeout for individual operations in seconds.
    pub timeout_secs: u64,

    /// Whether to enable verbose logging.
    pub verbose: bool,

    /// Whether to keep workspace files after test completion (for debugging).
    pub keep_workspace: bool,
}

impl Default for TestConfig {
    fn default() -> Self {
        Self {
            scenario_path: PathBuf::new(),
            workspace_dir: std::env::temp_dir().join("ah-e2e-long-horizon"),
            timeout_secs: 120,
            verbose: false,
            keep_workspace: false,
        }
    }
}

impl TestConfig {
    /// Create a new test configuration with the given scenario path.
    pub fn new(scenario_path: impl Into<PathBuf>) -> Self {
        Self {
            scenario_path: scenario_path.into(),
            ..Default::default()
        }
    }

    /// Set the workspace directory.
    pub fn with_workspace_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.workspace_dir = dir.into();
        self
    }

    /// Set the operation timeout in seconds.
    pub fn with_timeout(mut self, secs: u64) -> Self {
        self.timeout_secs = secs;
        self
    }

    /// Enable verbose logging.
    pub fn verbose(mut self) -> Self {
        self.verbose = true;
        self
    }

    /// Keep workspace files after test completion.
    pub fn keep_workspace(mut self) -> Self {
        self.keep_workspace = true;
        self
    }
}

/// Initialize tracing for tests with configurable verbosity.
pub fn init_test_tracing() {
    use tracing_subscriber::{EnvFilter, FmtSubscriber};

    let subscriber = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .finish();

    let _ = tracing::subscriber::set_global_default(subscriber);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies TestConfig builder sets fields correctly.
    #[test]
    fn test_config_builder() {
        let config = TestConfig::new("test.yaml")
            .with_workspace_dir("/tmp/test")
            .with_timeout(60)
            .verbose()
            .keep_workspace();

        assert_eq!(config.scenario_path, PathBuf::from("test.yaml"));
        assert_eq!(config.workspace_dir, PathBuf::from("/tmp/test"));
        assert_eq!(config.timeout_secs, 60);
        assert!(config.verbose);
        assert!(config.keep_workspace);
    }

    /// Verifies TestConfig default values are reasonable.
    #[test]
    fn test_config_defaults() {
        let config = TestConfig::default();

        assert!(config.scenario_path.as_os_str().is_empty());
        assert!(config.workspace_dir.to_string_lossy().contains("ah-e2e-long-horizon"));
        assert_eq!(config.timeout_secs, 120);
        assert!(!config.verbose);
        assert!(!config.keep_workspace);
    }
}
