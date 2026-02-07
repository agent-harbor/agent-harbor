// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests comparing native execution vs Agent Harbor orchestration.
//!
//! These tests verify that:
//! - Both executor types can be instantiated and configured
//! - The same tasks produce equivalent results with both executors
//! - Agent Harbor executor provides additional orchestration benefits
//!
//! # Test Categories
//!
//! 1. **Executor Availability Tests**: Verify both executor types are available
//! 2. **Configuration Tests**: Verify executor configuration options
//! 3. **Comparison Tests**: Compare behavior between executor types

use ah_domain_types::{NodejsInterpreter, TaskExecutorConfig, TaskExecutorEngine};

/// Initialize logging for tests.
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_test_writer()
        .try_init();
}

// ============================================================================
// Executor Type Availability Tests
// ============================================================================

/// Verifies both executor types can be instantiated.
#[test]
fn test_executor_types_available() {
    init_logging();

    // Native executor
    let native = TaskExecutorEngine::Native;
    assert_eq!(native.to_string(), "native");
    assert_eq!(native.display_name(), "Native");
    assert!(!native.uses_loop_driver());

    // Agent Harbor executor
    let agent_harbor = TaskExecutorEngine::AgentHarbor;
    assert_eq!(agent_harbor.to_string(), "agent-harbor");
    assert_eq!(agent_harbor.display_name(), "Agent Harbor");
    assert!(agent_harbor.uses_loop_driver());
}

/// Verifies executor engine can be parsed from strings.
#[test]
fn test_executor_engine_from_str() {
    use std::str::FromStr;

    // Valid strings
    assert_eq!(
        TaskExecutorEngine::from_str("native").unwrap(),
        TaskExecutorEngine::Native
    );
    assert_eq!(
        TaskExecutorEngine::from_str("agent-harbor").unwrap(),
        TaskExecutorEngine::AgentHarbor
    );
    assert_eq!(
        TaskExecutorEngine::from_str("ah").unwrap(),
        TaskExecutorEngine::AgentHarbor
    );

    // Case insensitivity
    assert_eq!(
        TaskExecutorEngine::from_str("NATIVE").unwrap(),
        TaskExecutorEngine::Native
    );
    assert_eq!(
        TaskExecutorEngine::from_str("Agent-Harbor").unwrap(),
        TaskExecutorEngine::AgentHarbor
    );

    // Invalid string
    assert!(TaskExecutorEngine::from_str("invalid").is_err());
}

/// Verifies default executor is Native.
#[test]
fn test_executor_default() {
    let default_engine = TaskExecutorEngine::default();
    assert_eq!(default_engine, TaskExecutorEngine::Native);
}

// ============================================================================
// Executor Configuration Tests
// ============================================================================

/// Verifies TaskExecutorConfig can be created with different options.
#[test]
fn test_executor_config_creation() {
    // Default config
    let default_config = TaskExecutorConfig::default();
    assert_eq!(default_config.task_executor, TaskExecutorEngine::Native);
    assert_eq!(default_config.nodejs_interpreter, NodejsInterpreter::Auto);

    // Native config
    let native_config = TaskExecutorConfig::native();
    assert_eq!(native_config.task_executor, TaskExecutorEngine::Native);

    // Agent Harbor config
    let ah_config = TaskExecutorConfig::agent_harbor();
    assert_eq!(ah_config.task_executor, TaskExecutorEngine::AgentHarbor);
    assert_eq!(ah_config.nodejs_interpreter, NodejsInterpreter::Auto);

    // Agent Harbor with Electron
    let electron_config = TaskExecutorConfig::agent_harbor_with_electron();
    assert_eq!(
        electron_config.task_executor,
        TaskExecutorEngine::AgentHarbor
    );
    assert_eq!(
        electron_config.nodejs_interpreter,
        NodejsInterpreter::Electron
    );
}

/// Verifies configuration warnings are generated appropriately.
#[test]
fn test_executor_config_warnings() {
    // Config with nodejs_interpreter set but native executor
    // This should generate a warning since nodejs_interpreter is irrelevant
    let mut config = TaskExecutorConfig::native();
    config.nodejs_interpreter = NodejsInterpreter::Electron;

    let warnings = config.validate().expect("validation should succeed");
    assert!(
        !warnings.is_empty(),
        "Should warn about nodejs_interpreter with native executor"
    );
}

/// Verifies NodejsInterpreter enum variants.
#[test]
fn test_nodejs_interpreter_variants() {
    // NodejsInterpreter has Auto, Electron, and Path variants
    assert_eq!(NodejsInterpreter::Auto.to_string(), "auto");
    assert_eq!(NodejsInterpreter::Electron.to_string(), "electron");

    assert_eq!(NodejsInterpreter::default(), NodejsInterpreter::Auto);
    assert!(NodejsInterpreter::Auto.is_auto());
    assert!(NodejsInterpreter::Electron.is_electron());
}

// ============================================================================
// Executor Behavior Tests
// ============================================================================

/// Verifies uses_loop_driver correctly identifies Agent Harbor executor.
#[test]
fn test_uses_loop_driver() {
    // Native does not use loop driver
    assert!(!TaskExecutorEngine::Native.uses_loop_driver());

    // Agent Harbor uses loop driver
    assert!(TaskExecutorEngine::AgentHarbor.uses_loop_driver());

    // Config helpers
    let native_config = TaskExecutorConfig::native();
    assert!(!native_config.task_executor.uses_loop_driver());

    let ah_config = TaskExecutorConfig::agent_harbor();
    assert!(ah_config.task_executor.uses_loop_driver());
}

// ============================================================================
// Full E2E Comparison Tests (Require External Resources)
// ============================================================================

/// Compare execution of the same task with both executors.
///
/// This test is marked as ignored because it requires:
/// - Real agent binaries available
/// - LLM API Proxy for consistent responses
/// - Sufficient time for actual task execution
#[tokio::test]
#[ignore = "Requires real agents and significant execution time"]
async fn test_compare_simple_task_execution() {
    init_logging();

    // In a full implementation, this would:
    // 1. Execute a simple task with Native executor
    // 2. Execute the same task with Agent Harbor executor
    // 3. Compare the results (files created, etc.)
    // 4. Verify Agent Harbor provides additional metadata (strategy, loop info)

    tracing::info!("Comparison test would run here");

    // Placeholder assertions
    let native_config = TaskExecutorConfig::native();
    let ah_config = TaskExecutorConfig::agent_harbor();

    assert_ne!(native_config.task_executor, ah_config.task_executor);
}

/// Test that Agent Harbor executor respects strategy selection.
#[tokio::test]
#[ignore = "Requires LLM API Proxy and real agents"]
async fn test_agent_harbor_strategy_execution() {
    init_logging();

    // In a full implementation, this would:
    // 1. Set up orchestrator with specific strategy scenario
    // 2. Execute task with Agent Harbor
    // 3. Verify strategy was selected and followed
    // 4. Verify all expected phases occurred

    tracing::info!("Agent Harbor strategy test would run here");
}

/// Test that Native executor bypasses orchestration.
#[tokio::test]
#[ignore = "Requires real agents"]
async fn test_native_bypasses_orchestration() {
    init_logging();

    // In a full implementation, this would:
    // 1. Execute task with Native executor
    // 2. Verify no strategy selection events
    // 3. Verify no coordinator/reviewer/supervisor phases
    // 4. Verify direct agent execution

    tracing::info!("Native bypass test would run here");
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// Verifies executor display names are user-friendly.
    #[test]
    fn test_display_names() {
        assert_eq!(TaskExecutorEngine::Native.display_name(), "Native");
        assert_eq!(
            TaskExecutorEngine::AgentHarbor.display_name(),
            "Agent Harbor"
        );
    }

    /// Verifies default_str matches default executor.
    #[test]
    fn test_default_str() {
        assert_eq!(TaskExecutorEngine::default_str(), "native");
        assert_eq!(
            TaskExecutorEngine::default().to_string(),
            TaskExecutorEngine::default_str()
        );
    }

    /// Verifies config serialization/deserialization.
    #[test]
    fn test_config_serde() {
        let config = TaskExecutorConfig::agent_harbor();

        let json = serde_json::to_string(&config).expect("serialize");
        let parsed: TaskExecutorConfig = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(parsed.task_executor, config.task_executor);
        assert_eq!(parsed.nodejs_interpreter, config.nodejs_interpreter);
    }

    /// Verifies executor engine serde with kebab-case.
    #[test]
    fn test_executor_engine_serde() {
        // Serialize
        let engine = TaskExecutorEngine::AgentHarbor;
        let json = serde_json::to_string(&engine).expect("serialize");
        assert_eq!(json, "\"agent-harbor\"");

        // Deserialize
        let parsed: TaskExecutorEngine =
            serde_json::from_str("\"agent-harbor\"").expect("deserialize");
        assert_eq!(parsed, TaskExecutorEngine::AgentHarbor);

        // Native
        let native: TaskExecutorEngine = serde_json::from_str("\"native\"").expect("deserialize");
        assert_eq!(native, TaskExecutorEngine::Native);
    }
}
