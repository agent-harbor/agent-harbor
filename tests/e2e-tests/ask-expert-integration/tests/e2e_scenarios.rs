// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E scenario tests for ask-expert command.

use ask_expert_integration::scenarios::{self, ExpectedOutcome};
use ask_expert_integration::test_harness::{ActualOutcome, TestHarness, TestHarnessConfig};
use ask_expert_integration::{Result, init_test_tracing};

/// Write a test log file for debugging test failures.
fn write_log(test_name: &str) -> std::path::PathBuf {
    let timestamp = chrono::Utc::now().timestamp_nanos_opt().expect("timestamp within range");
    let path = std::env::temp_dir().join(format!("e2e-scenario-{test_name}-{timestamp}.log"));
    let mut file = std::fs::File::create(&path).expect("log file");
    use std::io::Write;
    writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
    path
}

// =============================================================================
// Success Scenario Tests
// =============================================================================

/// E2E test: Simple successful query.
#[test]
fn e2e_ask_expert_simple_success() {
    let _log_path = write_log("e2e_ask_expert_simple_success");

    let harness = TestHarness::setup().expect("setup");
    let scenario = scenarios::simple_success();

    let result = harness.run_scenario(&scenario).expect("run scenario");

    // Verify outcome
    match &result.actual_outcome {
        ActualOutcome::Success { content, .. } => {
            assert!(
                content.contains("Paris"),
                "Response should mention Paris: {}",
                content
            );
        }
        other => panic!("Expected success, got {:?}", other),
    }

    // Verify streaming events
    assert!(
        !result.streaming_events.is_empty(),
        "Should have received streaming events"
    );

    // Verify against expected outcome
    harness.verify_result(&result, &scenario).expect("verification should pass");
}

/// E2E test: Streaming response with multiple chunks.
#[test]
fn e2e_ask_expert_streaming_response() {
    let _log_path = write_log("e2e_ask_expert_streaming_response");

    let harness = TestHarness::setup().expect("setup");
    let scenario = scenarios::streaming_response();

    let result = harness.run_scenario(&scenario).expect("run scenario");

    // Verify we got multiple text delta events
    let text_deltas: Vec<_> = result
        .streaming_events
        .iter()
        .filter(|e| e.event_type == "text_delta")
        .collect();

    assert!(
        !text_deltas.is_empty(),
        "Should have text delta events for streaming"
    );

    // Verify final content contains expected text
    match &result.actual_outcome {
        ActualOutcome::Success { content, .. } => {
            assert!(
                content.contains("streaming"),
                "Content should mention streaming: {}",
                content
            );
        }
        other => panic!("Expected success, got {:?}", other),
    }

    harness.verify_result(&result, &scenario).expect("verification should pass");
}

/// E2E test: Response with thinking/reasoning content.
#[test]
fn e2e_ask_expert_with_thinking() {
    let _log_path = write_log("e2e_ask_expert_with_thinking");

    let harness = TestHarness::setup().expect("setup");
    let scenario = scenarios::with_thinking();

    let result = harness.run_scenario(&scenario).expect("run scenario");

    // Verify we got thinking events
    let thinking_events: Vec<_> = result
        .streaming_events
        .iter()
        .filter(|e| e.event_type == "thinking_delta")
        .collect();

    assert!(
        !thinking_events.is_empty(),
        "Should have thinking delta events"
    );

    harness.verify_result(&result, &scenario).expect("verification should pass");
}

// =============================================================================
// Error Scenario Tests
// =============================================================================

/// E2E test: Authentication failure.
#[test]
fn e2e_ask_expert_auth_failure() {
    let _log_path = write_log("e2e_ask_expert_auth_failure");

    let harness = TestHarness::setup().expect("setup");
    let scenario = scenarios::auth_failure();

    let result = harness.run_scenario(&scenario).expect("run scenario");

    // Verify auth failure outcome
    match &result.actual_outcome {
        ActualOutcome::AuthFailure { message } => {
            assert!(
                message.contains("AuthenticationFailed"),
                "Error should indicate auth failure: {}",
                message
            );
        }
        other => panic!("Expected auth failure, got {:?}", other),
    }

    harness.verify_result(&result, &scenario).expect("verification should pass");
}

/// E2E test: Stream failure mid-response.
#[test]
fn e2e_ask_expert_stream_failure() {
    let _log_path = write_log("e2e_ask_expert_stream_failure");

    let harness = TestHarness::setup().expect("setup");
    let scenario = scenarios::stream_failure();

    let result = harness.run_scenario(&scenario).expect("run scenario");

    // Verify error outcome
    match &result.actual_outcome {
        ActualOutcome::Error { message, .. } => {
            assert!(
                message.contains("Connection lost"),
                "Error should indicate connection loss: {}",
                message
            );
        }
        other => panic!("Expected error, got {:?}", other),
    }

    harness.verify_result(&result, &scenario).expect("verification should pass");
}

/// E2E test: Rate limit error.
#[test]
fn e2e_ask_expert_rate_limit() {
    let _log_path = write_log("e2e_ask_expert_rate_limit");

    let harness = TestHarness::setup().expect("setup");
    let scenario = scenarios::rate_limit();

    let result = harness.run_scenario(&scenario).expect("run scenario");

    // Verify rate limit error
    match &result.actual_outcome {
        ActualOutcome::Error { message, .. } => {
            assert!(
                message.contains("Rate limit"),
                "Error should indicate rate limit: {}",
                message
            );
        }
        other => panic!("Expected rate limit error, got {:?}", other),
    }

    harness.verify_result(&result, &scenario).expect("verification should pass");
}

// =============================================================================
// Multi-Service Compatibility Tests
// =============================================================================

/// E2E test: All supported chat services work correctly.
#[test]
fn e2e_ask_expert_multi_service() {
    let _log_path = write_log("e2e_ask_expert_multi_service");

    let harness_config = TestHarnessConfig {
        services: vec![
            "chatgpt".to_string(),
            "claude".to_string(),
            "gemini".to_string(),
            "grok".to_string(),
        ],
        ..Default::default()
    };

    let harness = TestHarness::with_config(harness_config).expect("setup");

    for scenario in scenarios::multi_service() {
        let result = harness.run_scenario(&scenario).expect("run scenario");

        // Verify each service returns success
        match &result.actual_outcome {
            ActualOutcome::Success { content, .. } => {
                assert!(
                    content.contains(&scenario.service),
                    "Response for {} should mention service: {}",
                    scenario.service,
                    content
                );
            }
            other => panic!(
                "Expected success for service {}, got {:?}",
                scenario.service, other
            ),
        }

        harness.verify_result(&result, &scenario).expect("verification should pass");
    }
}

// =============================================================================
// Test Harness Tests
// =============================================================================

/// Test: Harness creates valid profile directory.
#[test]
fn test_harness_profile_creation() {
    let _log_path = write_log("test_harness_profile_creation");

    let harness = TestHarness::setup().expect("setup");

    // Verify profile directory exists
    assert!(harness.profile_path().exists(), "Profile path should exist");

    // Verify metadata file exists
    let metadata_path = harness.profile_path().join(agent_browser_profiles::METADATA_FILE_NAME);
    assert!(metadata_path.exists(), "Metadata file should exist");

    // Verify metadata is valid
    let metadata_content = std::fs::read_to_string(&metadata_path).expect("read metadata");
    let metadata: serde_json::Value =
        serde_json::from_str(&metadata_content).expect("parse metadata");
    assert_eq!(metadata["profileName"], harness.profile_name());
}

/// Test: Harness with custom configuration.
#[test]
fn test_harness_custom_config() {
    let _log_path = write_log("test_harness_custom_config");

    let config = TestHarnessConfig {
        profile_name: "custom-test-profile".to_string(),
        services: vec!["claude".to_string()],
        ..Default::default()
    };

    let harness = TestHarness::with_config(config).expect("setup");

    assert_eq!(harness.profile_name(), "custom-test-profile");

    // Verify metadata has correct login expectations
    let metadata_path = harness.profile_path().join(agent_browser_profiles::METADATA_FILE_NAME);
    let metadata_content = std::fs::read_to_string(&metadata_path).expect("read metadata");
    let metadata: serde_json::Value =
        serde_json::from_str(&metadata_content).expect("parse metadata");

    let login_expectations =
        metadata["loginExpectations"].as_array().expect("login expectations array");
    assert_eq!(login_expectations.len(), 1);
    assert!(
        login_expectations[0]["origins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o.as_str().unwrap().contains("claude.ai"))
    );
}

// =============================================================================
// Scenario Builder Tests
// =============================================================================

/// Test: ScenarioBuilder creates valid scenarios.
#[test]
fn test_scenario_builder() {
    let _log_path = write_log("test_scenario_builder");

    let scenario = scenarios::ScenarioBuilder::new("custom_test")
        .description("A custom test scenario")
        .research_brief("Test question")
        .service("claude")
        .expected_outcome(ExpectedOutcome::Success {
            contains: vec!["expected".to_string()],
        })
        .build();

    assert_eq!(scenario.name, "custom_test");
    assert_eq!(scenario.description, "A custom test scenario");
    assert_eq!(scenario.research_brief, "Test question");
    assert_eq!(scenario.service, "claude");
}

/// Test: All predefined scenarios are valid.
#[test]
fn test_all_scenarios_valid() {
    let _log_path = write_log("test_all_scenarios_valid");

    let scenarios = scenarios::all_scenarios();

    // Should have at least the basic scenarios
    assert!(
        scenarios.len() >= 7,
        "Should have at least 7 predefined scenarios"
    );

    for scenario in &scenarios {
        // Each scenario should have a name
        assert!(!scenario.name.is_empty(), "Scenario should have a name");

        // Each scenario should have a mock config
        assert!(
            scenario.mock_config.send_ready,
            "Mock config should send ready by default"
        );
    }
}

// =============================================================================
// Verification Tests
// =============================================================================

/// Test: Verification passes for matching outcomes.
#[test]
fn test_verification_success_match() {
    let _log_path = write_log("test_verification_success_match");

    let harness = TestHarness::setup().expect("setup");
    let scenario = scenarios::simple_success();
    let result = harness.run_scenario(&scenario).expect("run");

    // Verification should pass
    let verification = harness.verify_result(&result, &scenario);
    assert!(
        verification.is_ok(),
        "Verification should pass: {:?}",
        verification.err()
    );
}

/// Test: Verification fails for mismatched outcomes.
#[test]
fn test_verification_outcome_mismatch() {
    let _log_path = write_log("test_verification_outcome_mismatch");

    let harness = TestHarness::setup().expect("setup");

    // Run auth failure scenario
    let auth_scenario = scenarios::auth_failure();
    let result = harness.run_scenario(&auth_scenario).expect("run");

    // But verify against success scenario expectations
    let success_scenario = scenarios::simple_success();

    // Verification should fail
    let verification = harness.verify_result(&result, &success_scenario);
    assert!(
        verification.is_err(),
        "Verification should fail for mismatched outcome"
    );
}

/// Test: Verification checks content contains.
#[test]
fn test_verification_content_contains() {
    let _log_path = write_log("test_verification_content_contains");

    let harness = TestHarness::setup().expect("setup");

    // Create scenario expecting specific content
    let scenario = scenarios::ScenarioBuilder::new("content_check")
        .mock_config(ask_expert_integration::MockRpcServerConfig::success(
            "The answer is 42",
        ))
        .expected_outcome(ExpectedOutcome::Success {
            contains: vec!["42".to_string()],
        })
        .build();

    let result = harness.run_scenario(&scenario).expect("run");

    // Verification should pass
    harness.verify_result(&result, &scenario).expect("verification should pass");

    // Create scenario with wrong expectation
    let wrong_scenario = scenarios::ScenarioBuilder::new("wrong_check")
        .mock_config(ask_expert_integration::MockRpcServerConfig::success(
            "The answer is 42",
        ))
        .expected_outcome(ExpectedOutcome::Success {
            contains: vec!["999".to_string()],
        })
        .build();

    let wrong_result = harness.run_scenario(&wrong_scenario).expect("run");

    // Verification should fail
    let verification = harness.verify_result(&wrong_result, &wrong_scenario);
    assert!(
        verification.is_err(),
        "Verification should fail when content doesn't match"
    );
}
