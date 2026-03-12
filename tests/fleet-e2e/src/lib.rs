// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet E2E Test Infrastructure
//!
//! This crate provides comprehensive test infrastructure for validating the complete
//! multi-OS fleet execution flow from REST API task creation through leader execution
//! and follower synchronization to aggregated results.
//!
//! # Architecture Overview
//!
//! The test infrastructure consists of several key components:
//!
//! - [`FleetTestOrchestrator`]: Manages access point + multiple executors lifecycle
//! - [`MockScenarioExecutor`]: Executes test scenarios with deterministic responses
//! - [`FleetEventCollector`]: Collects SSE events from REST API
//! - [`FleetEventMatcher`]: Pattern-based event stream assertions
//!
//! # Execution Modes
//!
//! Tests can run in three modes:
//!
//! - **Mock mode** (default): Uses mock executors that respond locally
//! - **Container mode**: Uses Docker containers as executors
//! - **VM mode**: Uses real VMs as executors
//!
//! # Environment Variables
//!
//! - `AH_FLEET_E2E_TESTS=1`: Enable fleet E2E tests (mock mode)
//! - `AH_FLEET_E2E_MODE=mock|container|vm`: Execution mode
//! - `AH_CONTAINER_TESTS=1`: Enable container tests (requires Docker)
//! - `AH_FLEET_VM_E2E_TESTS=1`: Enable VM tests (requires VM infrastructure)
//! - `AH_FLEET_E2E_LOG_DIR`: Directory for test logs (optional)
//!
//! # Example
//!
//! ```no_run
//! use fleet_e2e::{FleetTestOrchestrator, FleetTestConfig, ExecutionMode};
//!
//! #[tokio::test]
//! async fn test_fleet_task_execution() {
//!     let config = FleetTestConfig::default();
//!     let mut orchestrator = FleetTestOrchestrator::new(config)
//!         .await
//!         .expect("create orchestrator");
//!
//!     // Start access point
//!     orchestrator.start_access_point().await.expect("start AP");
//!
//!     // Enroll mock executors
//!     orchestrator.enroll_mock_executor("linux-1").await.expect("enroll");
//!     orchestrator.enroll_mock_executor("macos-1").await.expect("enroll");
//!
//!     // Orchestrator cleans up on drop
//! }
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod config;
mod event_collector;
mod event_matcher;
pub mod event_verification;
mod handles;
mod isolation;
pub mod leader_execution;
mod mock_executor;
mod orchestrator;
pub mod scenarios;
pub mod sync_fence;

// Re-export public API
pub use config::{ExecutionMode, ExecutorConfig, FleetShape, FleetTestConfig, PortConfig};
pub use event_collector::{CollectedEvent, FleetEventCollector};
pub use event_matcher::{EventPattern, FleetEventMatcher, MatchResult};
pub use handles::{AccessPointHandle, ExecutorHandle};
pub use isolation::{TempDirHandle, allocate_port, allocate_ports, create_temp_dir};
pub use mock_executor::{MockScenarioExecutor, ScenarioCommand, ScenarioResponse};
pub use orchestrator::FleetTestOrchestrator;

// Re-export sync-fence and leader execution types
pub use leader_execution::{
    ExpectedOutcome, FollowerResult, FollowersRunResult, LeaderExecutionContext,
    LeaderExecutionResult, LeaderExecutionState, LeaderExecutionTestBuilder, LeaderScenario,
    ScenarioFile, SyncFenceBehavior,
};
pub use sync_fence::{
    ExpectedFile, FileValidationError, FollowerSyncStatus, MockSyncFenceProvider, SyncBehavior,
    SyncEvent, SyncFenceError, SyncFenceResult, SyncFenceValidator,
};

// Re-export event verification types (M13.3)
pub use event_verification::{
    ALL_EVENT_TYPES, CompletenessResult, EVENT_FENCE_RESULT, EVENT_FENCE_STARTED,
    EVENT_HOST_EXITED, EVENT_HOST_LOG, EVENT_HOST_STARTED, EVENT_SUMMARY, EventCompletenessChecker,
    EventOrderValidator, EventStreamConfig, EventStreamStats, EventStreamValidator,
    ExtractedSummary, SummaryAggregator, TimestampIssue, TimestampValidator, ValidationError,
    ValidationResult, is_valid_fleet_event_stream, validate_event_stream,
    validate_fleet_event_stream,
};

// Re-export scenario types (M13.4)
pub use scenarios::{
    ExpectedScenarioOutcome, HostConfig, HostExecutionResult, MockResponseConfig,
    MockScenarioExecutorRunner, ScenarioConfig, ScenarioResult,
    ValidationResult as ScenarioValidationResult, happy_path_three_hosts, partial_failure,
    reconnection, selector_filtering, sync_divergence, timeout_handling,
};

/// Environment variable to enable fleet E2E tests.
pub const ENV_FLEET_E2E_TESTS: &str = "AH_FLEET_E2E_TESTS";

/// Environment variable for execution mode.
pub const ENV_FLEET_E2E_MODE: &str = "AH_FLEET_E2E_MODE";

/// Environment variable for log directory.
pub const ENV_FLEET_E2E_LOG_DIR: &str = "AH_FLEET_E2E_LOG_DIR";

/// Check if fleet E2E tests are enabled.
///
/// Returns `true` if the `AH_FLEET_E2E_TESTS` environment variable is set to `1`.
pub fn is_e2e_enabled() -> bool {
    std::env::var(ENV_FLEET_E2E_TESTS).map(|v| v == "1").unwrap_or(false)
}

/// Get the current execution mode from environment.
pub fn execution_mode() -> ExecutionMode {
    std::env::var(ENV_FLEET_E2E_MODE)
        .map(|v| match v.to_lowercase().as_str() {
            "container" => ExecutionMode::Container,
            "vm" => ExecutionMode::Vm,
            _ => ExecutionMode::Mock,
        })
        .unwrap_or(ExecutionMode::Mock)
}

/// Skip message to print when fleet E2E tests are disabled.
pub fn skip_message() -> String {
    format!(
        "Skipping fleet E2E test (set {}=1 to run)",
        ENV_FLEET_E2E_TESTS
    )
}

/// Macro to skip a test if fleet E2E tests are not enabled.
///
/// This prints a skip message and returns early from the test function.
///
/// # Example
///
/// ```ignore
/// #[tokio::test]
/// async fn test_something() {
///     fleet_e2e::skip_if_disabled!();
///     // ... actual test code
/// }
/// ```
#[macro_export]
macro_rules! skip_if_disabled {
    () => {
        if !$crate::is_e2e_enabled() {
            eprintln!("{}", $crate::skip_message());
            return;
        }
    };
}
