// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E testing infrastructure for ask-expert command integration.
//!
//! This crate provides comprehensive testing infrastructure for the `ah agent ask-expert`
//! command, including:
//!
//! - **Mock RPC Server**: A mock JSON-RPC server that simulates the Electron automation
//!   server, enabling CLI integration tests without a real browser.
//!
//! - **Mock Chat Service Adapter**: Simulates chat service responses with configurable
//!   content, delays, and error conditions.
//!
//! - **E2E Test Scenarios**: Pre-built scenarios for common use cases like successful
//!   queries, authentication failures, timeouts, and streaming.
//!
//! # Architecture
//!
//! The test infrastructure provides a mock server that communicates via stdio,
//! mimicking the real Electron RPC server protocol:
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                      E2E TEST ENVIRONMENT                               │
//! │                                                                         │
//! │  ┌───────────────────────────────────────────────────────────────────┐  │
//! │  │                       Test Harness                                │  │
//! │  │  • Sets up mock profiles directory                                │  │
//! │  │  • Spawns mock RPC server                                         │  │
//! │  │  • Sends JSON-RPC requests                                        │  │
//! │  │  • Verifies responses and streaming events                        │  │
//! │  └────────────────────────────┬──────────────────────────────────────┘  │
//! │                               │                                         │
//! │                               ▼                                         │
//! │  ┌───────────────────────────────────────────────────────────────────┐  │
//! │  │                    MockRpcServer                                  │  │
//! │  │  • Listens on stdin for JSON-RPC requests                        │  │
//! │  │  • Sends "ready" notification on startup                         │  │
//! │  │  • Responds with configured responses                            │  │
//! │  │  • Sends streaming notifications (text_delta, thinking_delta)    │  │
//! │  │  • Simulates delays for timeout testing                          │  │
//! │  └───────────────────────────────────────────────────────────────────┘  │
//! └─────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Usage
//!
//! ```
//! use ask_expert_integration::{TestHarness, ScenarioBuilder, MockRpcServerConfig};
//! use ask_expert_integration::scenarios::ExpectedOutcome;
//!
//! fn run_test() -> ask_expert_integration::Result<()> {
//!     // Create a test harness with mock profile
//!     let harness = TestHarness::setup()?;
//!
//!     // Build a scenario with success outcome
//!     let scenario = ScenarioBuilder::new("simple_test")
//!         .research_brief("What is the meaning of life?")
//!         .mock_config(MockRpcServerConfig::success("The answer is 42."))
//!         .expected_outcome(ExpectedOutcome::Success {
//!             contains: vec!["42".to_string()],
//!         })
//!         .build();
//!
//!     // Run scenario and verify outcome
//!     let result = harness.run_scenario(&scenario)?;
//!     harness.verify_result(&result, &scenario)?;
//!
//!     harness.cleanup()?;
//!     Ok(())
//! }
//! ```

pub mod mock_server;
pub mod scenarios;
pub mod test_harness;

use std::path::PathBuf;

// Re-export commonly used types
pub use mock_server::{
    JsonRpcRequest, MockResponse, MockRpcServer, MockRpcServerConfig, SimulatedSessionResult,
    simulate_rpc_session_capturing,
};
pub use scenarios::{Scenario, ScenarioBuilder};
pub use test_harness::{TestHarness, TestHarnessConfig};

/// Error types for ask-expert E2E testing.
#[derive(Debug, thiserror::Error)]
pub enum TestError {
    /// Failed to spawn or communicate with mock server.
    #[error("Mock server error: {0}")]
    MockServer(String),

    /// Failed to set up test environment (profiles, temp directories).
    #[error("Setup error: {0}")]
    Setup(String),

    /// Request/response protocol error.
    #[error("Protocol error: {0}")]
    Protocol(String),

    /// Timeout waiting for response or event.
    #[error("Timeout: {0}")]
    Timeout(String),

    /// Assertion or verification failure.
    #[error("Verification failed: {message}")]
    Verification { message: String },

    /// I/O error.
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    /// Generic error wrapper.
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

/// Result type for ask-expert E2E tests.
pub type Result<T> = std::result::Result<T, TestError>;

/// Configuration for E2E test runs.
#[derive(Debug, Clone)]
pub struct TestConfig {
    /// Working directory for temporary files.
    pub work_dir: PathBuf,

    /// Timeout for operations in seconds.
    pub timeout_secs: u64,

    /// Whether to enable verbose logging.
    pub verbose: bool,

    /// Whether to keep temporary files after test (for debugging).
    pub keep_files: bool,
}

impl Default for TestConfig {
    fn default() -> Self {
        Self {
            work_dir: std::env::temp_dir().join("ah-ask-expert-tests"),
            timeout_secs: 30,
            verbose: false,
            keep_files: false,
        }
    }
}

impl TestConfig {
    /// Create a new test configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the working directory.
    pub fn with_work_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.work_dir = dir.into();
        self
    }

    /// Set the timeout in seconds.
    pub fn with_timeout(mut self, secs: u64) -> Self {
        self.timeout_secs = secs;
        self
    }

    /// Enable verbose logging.
    pub fn verbose(mut self) -> Self {
        self.verbose = true;
        self
    }

    /// Keep temporary files after test.
    pub fn keep_files(mut self) -> Self {
        self.keep_files = true;
        self
    }
}

/// Initialize tracing for tests.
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
        let config = TestConfig::new()
            .with_work_dir("/tmp/test")
            .with_timeout(60)
            .verbose()
            .keep_files();

        assert_eq!(config.work_dir, PathBuf::from("/tmp/test"));
        assert_eq!(config.timeout_secs, 60);
        assert!(config.verbose);
        assert!(config.keep_files);
    }

    /// Verifies TestConfig default values are reasonable.
    #[test]
    fn test_config_defaults() {
        let config = TestConfig::default();

        assert!(config.work_dir.to_string_lossy().contains("ah-ask-expert-tests"));
        assert_eq!(config.timeout_secs, 30);
        assert!(!config.verbose);
        assert!(!config.keep_files);
    }
}
