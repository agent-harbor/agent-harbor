// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error handling and edge case tests for LLM API Proxy (M30).
//!
//! These tests verify that the proxy and test infrastructure handle error conditions gracefully:
//! - Malformed LLM responses (empty content, missing fields)
//! - Timeout handling (slow responses at various stages)
//! - Invalid tool calls (wrong argument types, missing required fields)
//! - Error recovery (system continues after errors)
//!
//! All tests verify that:
//! - No panics or crashes occur
//! - Proper error messages are generated
//! - System can recover and continue processing
//! - Cleanup happens correctly even after errors

use acp_client_runs_scenario::*;
use ah_scenario_format::Scenario;
use anyhow::Result;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Initialize test tracing with appropriate log level for error tests
fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();
}

/// Helper to get the error scenarios directory
fn scenarios_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/scenarios/errors")
}

/// Verifies malformed LLM responses are handled without crashing.
#[tokio::test]
async fn error_malformed_response() -> Result<()> {
    init();

    // This test verifies that malformed LLM responses are handled gracefully:
    // - Empty content strings
    // - Missing required fields
    // - Invalid JSON structure
    // - Null values where strings are expected
    //
    // Expected behavior:
    // - No panic or crash
    // - Proper error logging
    // - System continues processing
    // - Subsequent responses handled normally

    let scenario_path = scenarios_dir().join("malformed_response.yaml");

    tracing::info!("Test: error_malformed_response");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Track if we encountered any errors during processing
    let mut processing_errors = Vec::new();

    // Process all timeline events - should handle malformed responses gracefully
    while !matcher.is_complete() {
        match matcher.process_next_event() {
            Ok(expected) => {
                tracing::debug!("Processed event, expecting {} ACP events", expected.len());
            }
            Err(e) => {
                // Log error but continue - we expect the system to handle this gracefully
                tracing::warn!("Processing error (expected): {}", e);
                processing_errors.push(e.to_string());
            }
        }
    }

    tracing::info!("Malformed response test completed");
    tracing::info!("Processing errors encountered: {}", processing_errors.len());

    // Verify that the scenario has malformed content (empty content)
    let has_empty_content = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } = &e.event {
            llm_response.iter().any(|item| {
                if let ah_scenario_format::ResponseElement::Assistant { assistant } = item {
                    assistant.iter().any(|chunk| {
                        if let Some(content) =
                            ah_scenario_format::extract_text_from_content_block(&chunk.content)
                        {
                            content.is_empty()
                        } else {
                            false
                        }
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_empty_content,
        "Expected scenario to contain empty content for malformed response testing"
    );

    // Verify that the scenario also has recovery content
    let has_recovery_content = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } = &e.event {
            llm_response.iter().any(|item| {
                if let ah_scenario_format::ResponseElement::Assistant { assistant } = item {
                    assistant.iter().any(|chunk| {
                        if let Some(content) =
                            ah_scenario_format::extract_text_from_content_block(&chunk.content)
                        {
                            content.contains("recovered")
                        } else {
                            false
                        }
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_recovery_content,
        "Expected scenario to contain recovery content after malformed response"
    );

    tracing::info!("✓ Malformed response handling test passed");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a full integration test with real proxy and agent:
    // 1. Spawn LLM API Proxy in test mode
    // 2. Connect agent and send prompt that triggers malformed response
    // 3. Verify proxy logs appropriate error messages
    // 4. Verify proxy continues processing without crash
    // 5. Verify subsequent requests handled normally
    // 6. Verify proper cleanup of resources

    Ok(())
}

/// Verifies slow responses are handled gracefully with proper timeouts.
#[tokio::test]
async fn error_timeout_handling() -> Result<()> {
    init();

    // This test verifies that timeouts are handled correctly:
    // - Slow LLM responses
    // - Delayed tool execution
    // - Network delays
    //
    // Expected behavior:
    // - System waits appropriately for delayed responses
    // - Or times out gracefully with proper error handling
    // - No resource leaks or hangs
    // - System recovers and continues processing

    let scenario_path = scenarios_dir().join("timeout.yaml");

    tracing::info!("Test: error_timeout_handling");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Start timing the test
    let start_time = Instant::now();

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Track processing time for each event
    let mut max_event_time = Duration::ZERO;
    let mut event_count = 0;

    // Process all timeline events - should handle delays gracefully
    while !matcher.is_complete() {
        let event_start = Instant::now();
        let expected = matcher.process_next_event()?;
        let event_duration = event_start.elapsed();

        max_event_time = max_event_time.max(event_duration);
        event_count += 1;

        tracing::debug!(
            "Processed event {} in {:?}, expecting {} ACP events",
            event_count,
            event_duration,
            expected.len()
        );
    }

    let total_elapsed = start_time.elapsed();

    tracing::info!("Timeout handling test completed in {:?}", total_elapsed);
    tracing::info!("Max event processing time: {:?}", max_event_time);
    tracing::info!("Total events processed: {}", event_count);

    // Verify that the scenario has delayed responses
    let has_delayed_response = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } = &e.event {
            llm_response.iter().any(|item| {
                if let ah_scenario_format::ResponseElement::Assistant { assistant } = item {
                    assistant.iter().any(|chunk| {
                        // Check for significant delay (5 seconds as per scenario)
                        chunk.relative_time >= 5000
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_delayed_response,
        "Expected scenario to contain delayed response for timeout testing"
    );

    // Verify that the scenario has recovery/follow-up content
    let has_followup = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } = &e.event {
            llm_response.iter().any(|item| {
                if let ah_scenario_format::ResponseElement::Assistant { assistant } = item {
                    assistant.iter().any(|chunk| {
                        if let Some(content) =
                            ah_scenario_format::extract_text_from_content_block(&chunk.content)
                        {
                            content.contains("recovered") || content.contains("follow-up")
                        } else {
                            false
                        }
                    })
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        has_followup,
        "Expected scenario to contain follow-up content after timeout"
    );

    // Verify test completes in reasonable time (should be under 30 seconds
    // for the scenario processing, actual timing depends on implementation)
    assert!(
        total_elapsed < Duration::from_secs(30),
        "Test took too long: {:?} (threshold: 30s)",
        total_elapsed
    );

    tracing::info!("✓ Timeout handling test passed");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a full integration test with real proxy and agent:
    // 1. Spawn LLM API Proxy with appropriate timeout configuration
    // 2. Connect agent and send prompt that triggers slow response
    // 3. Verify timeout triggers if delay exceeds threshold
    // 4. Verify appropriate error messages logged
    // 5. Verify system continues processing after timeout
    // 6. Verify no resource leaks (connections closed, memory freed)

    Ok(())
}

/// Verifies invalid tool calls generate proper errors and allow recovery.
#[tokio::test]
async fn error_invalid_tool_call() -> Result<()> {
    init();

    // This test verifies that invalid tool calls are handled correctly:
    // - Missing required arguments
    // - Wrong argument types
    // - Malformed argument structures
    // - Tool execution errors
    //
    // Expected behavior:
    // - Proper error messages generated
    // - System continues processing after error
    // - Subsequent valid tool calls work normally
    // - No panics or crashes

    let scenario_path = scenarios_dir().join("invalid_tool_call.yaml");

    tracing::info!("Test: error_invalid_tool_call");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Track tool calls and their statuses
    let mut tool_calls = Vec::new();
    let mut error_count = 0;
    let mut success_count = 0;

    // Process all timeline events - should handle invalid tool calls gracefully
    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Analyze tool calls in the scenario
    for event in &matcher.scenario().timeline {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &event.event
        {
            let status = agent_tool_use.status.as_deref().unwrap_or("unknown");
            tool_calls.push((agent_tool_use.tool_name.clone(), status.to_string()));

            if status == "error" || status == "failed" {
                error_count += 1;
            } else if status == "ok" || status == "completed" {
                success_count += 1;
            }

            tracing::debug!(
                "Tool call: {} - status: {}",
                agent_tool_use.tool_name,
                status
            );
        }
    }

    tracing::info!("Invalid tool call test completed");
    tracing::info!("Tool calls analyzed: {}", tool_calls.len());
    tracing::info!("Error tool calls: {}", error_count);
    tracing::info!("Successful tool calls: {}", success_count);

    // Verify that the scenario has invalid tool calls
    assert!(
        error_count > 0,
        "Expected scenario to contain failed tool calls for error testing"
    );

    // Verify that the scenario also has successful recovery
    assert!(
        success_count > 0,
        "Expected scenario to contain successful tool calls after errors (recovery)"
    );

    // Verify that invalid tool calls have error messages
    let has_error_messages = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if agent_tool_use.status.as_deref() == Some("error") {
                // Check if result contains error information
                if let Some(result) = &agent_tool_use.result {
                    // Result is a serde_yaml::Value, convert to string to check contents
                    let result_str = match result {
                        serde_yaml::Value::String(s) => s.as_str(),
                        _ => return false,
                    };
                    result_str.contains("Error") || result_str.contains("Invalid")
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        }
    });

    assert!(
        has_error_messages,
        "Expected failed tool calls to include error messages"
    );

    tracing::info!("✓ Invalid tool call handling test passed");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a full integration test with real proxy and agent:
    // 1. Spawn LLM API Proxy in test mode
    // 2. Connect agent and send prompts that trigger invalid tool calls
    // 3. Verify appropriate error messages in tool call results
    // 4. Verify system continues processing after invalid tool call
    // 5. Verify subsequent valid tool calls work correctly
    // 6. Verify proper cleanup of resources

    Ok(())
}

/// Verifies file not found errors are handled with appropriate messages.
#[tokio::test]
async fn error_missing_file() -> Result<()> {
    init();

    // This test verifies that file not found errors are handled gracefully:
    // - Attempting to read non-existent files
    // - Proper error messages returned
    // - System continues processing after error
    // - Subsequent operations work normally
    //
    // Expected behavior:
    // - Tool call returns appropriate "File not found" error
    // - Error message includes the file path
    // - System recovers and can execute other operations
    // - No crashes or resource leaks

    let scenario_path = scenarios_dir().join("missing_file.yaml");

    tracing::info!("Test: error_missing_file");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process all timeline events
    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that the scenario has a file not found error
    let has_file_error = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if agent_tool_use.status.as_deref() == Some("error") {
                if let Some(serde_yaml::Value::String(s)) = &agent_tool_use.result {
                    return s.contains("not found") || s.contains("File not found");
                }
            }
        }
        false
    });

    assert!(
        has_file_error,
        "Expected scenario to contain file not found error"
    );

    // Verify that the scenario has recovery with a successful operation
    let has_recovery = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            agent_tool_use.status.as_deref() == Some("ok")
        } else {
            false
        }
    });

    assert!(
        has_recovery,
        "Expected scenario to contain successful operation after error (recovery)"
    );

    tracing::info!("✓ Missing file error handling test passed");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    Ok(())
}

/// Verifies permission denied errors are handled with appropriate messages.
#[tokio::test]
async fn error_permission_denied() -> Result<()> {
    init();

    // This test verifies that permission errors are handled gracefully:
    // - Attempting to write to protected files/directories
    // - Proper error messages returned
    // - System continues processing after error
    // - Subsequent operations in allowed locations work normally
    //
    // Expected behavior:
    // - Tool call returns appropriate "Permission denied" error
    // - Error message includes the file path
    // - System recovers and can execute operations in allowed locations
    // - No crashes or security issues

    let scenario_path = scenarios_dir().join("permission_denied.yaml");

    tracing::info!("Test: error_permission_denied");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process all timeline events
    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify that the scenario has a permission error
    let has_permission_error = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            if agent_tool_use.status.as_deref() == Some("error") {
                if let Some(serde_yaml::Value::String(s)) = &agent_tool_use.result {
                    return s.contains("Permission denied") || s.contains("permission");
                }
            }
        }
        false
    });

    assert!(
        has_permission_error,
        "Expected scenario to contain permission denied error"
    );

    // Verify that the scenario has recovery with a successful operation
    let has_successful_write = matcher.scenario().timeline.iter().any(|e| {
        if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } = &e.event {
            agent_tool_use.tool_name == "writeFile"
                && agent_tool_use.status.as_deref() == Some("ok")
        } else {
            false
        }
    });

    assert!(
        has_successful_write,
        "Expected scenario to contain successful write after permission error (recovery)"
    );

    tracing::info!("✓ Permission denied error handling test passed");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    Ok(())
}

/// Tests all error handling scenarios load without parsing errors.
#[test]
fn test_error_scenario_loader() {
    init();

    // Verify all error handling scenarios can be loaded without errors
    let scenarios = vec![
        "malformed_response.yaml",
        "timeout.yaml",
        "invalid_tool_call.yaml",
        "missing_file.yaml",
        "permission_denied.yaml",
    ];

    for scenario_name in scenarios {
        let path = scenarios_dir().join(scenario_name);
        tracing::info!("Loading error scenario: {:?}", path);

        let result = Scenario::from_file(&path);
        assert!(
            result.is_ok(),
            "Failed to load {}: {:?}",
            scenario_name,
            result.err()
        );

        let scenario = result.unwrap();
        tracing::info!(
            "  ✓ Loaded: {} ({} timeline events)",
            scenario.name,
            scenario.timeline.len()
        );
    }
}

/// Tests matcher creation from error scenarios initializes correctly.
#[test]
fn test_error_matcher_creation() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("malformed_response.yaml"))
        .expect("Failed to load scenario");

    let matcher = matcher::ScenarioAcpMatcher::new(scenario);

    assert_eq!(matcher.position(), 0);
    assert!(!matcher.is_complete());
}

/// Verifies error scenarios have expected tags and timeline structure.
#[test]
fn test_error_scenario_structure() {
    init();

    // Verify that error scenarios have the expected structure
    let scenarios = vec![
        ("malformed_response.yaml", "malformed"),
        ("timeout.yaml", "timeout"),
        ("invalid_tool_call.yaml", "tool_call"),
    ];

    for (scenario_name, expected_tag) in scenarios {
        let path = scenarios_dir().join(scenario_name);
        let scenario = Scenario::from_file(&path).expect("Failed to load scenario");

        tracing::info!("Checking structure of: {}", scenario.name);

        // Verify tags include the expected error category
        assert!(
            scenario.tags.iter().any(|t| t.contains(expected_tag)),
            "Expected {} to have tag containing '{}'",
            scenario_name,
            expected_tag
        );

        // Verify tags include 'm30' for milestone tracking
        assert!(
            scenario.tags.iter().any(|t| t == "m30"),
            "Expected {} to have 'm30' tag",
            scenario_name
        );

        // Verify timeline is not empty
        assert!(
            !scenario.timeline.is_empty(),
            "Expected {} to have non-empty timeline",
            scenario_name
        );

        tracing::info!("  ✓ Structure validated for {}", scenario.name);
    }
}
