// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test harness for ask-expert E2E testing.
//!
//! Provides utilities for setting up test environments, including:
//! - Temporary browser profile directories
//! - Mock RPC server lifecycle management
//! - Request/response verification

use agent_browser_profiles::{LoginExpectation, METADATA_FILE_NAME, ProfileMetadata};
use chrono::Utc;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

use crate::mock_server::MockRpcServer;
use crate::scenarios::{ExpectedOutcome, Scenario};
use crate::{Result, TestConfig, TestError};

/// Configuration for test harness.
#[derive(Debug, Clone)]
pub struct TestHarnessConfig {
    /// Base configuration.
    pub base: TestConfig,
    /// Profile name to create.
    pub profile_name: String,
    /// Services this profile should support.
    pub services: Vec<String>,
}

impl Default for TestHarnessConfig {
    fn default() -> Self {
        Self {
            base: TestConfig::default(),
            profile_name: "test-profile".to_string(),
            services: vec!["chatgpt".to_string(), "claude".to_string()],
        }
    }
}

/// Test harness for ask-expert E2E tests.
///
/// Manages:
/// - Temporary directories for profiles
/// - Mock profile metadata
/// - Test lifecycle
pub struct TestHarness {
    /// Configuration.
    config: TestHarnessConfig,
    /// Temporary directory for profiles.
    profiles_dir: TempDir,
    /// Path to the test profile.
    profile_path: PathBuf,
}

impl TestHarness {
    /// Set up a new test harness with default configuration.
    pub fn setup() -> Result<Self> {
        Self::with_config(TestHarnessConfig::default())
    }

    /// Set up a test harness with custom configuration.
    pub fn with_config(config: TestHarnessConfig) -> Result<Self> {
        // Create temporary profiles directory
        let profiles_dir = TempDir::new()
            .map_err(|e| TestError::Setup(format!("Failed to create temp dir: {}", e)))?;

        // Create profile directory
        let profile_path = profiles_dir.path().join(&config.profile_name);
        fs::create_dir_all(&profile_path)
            .map_err(|e| TestError::Setup(format!("Failed to create profile dir: {}", e)))?;

        // Create profile metadata
        let metadata = create_test_metadata(&config.profile_name, &config.services);
        let metadata_path = profile_path.join(METADATA_FILE_NAME);
        let metadata_json = serde_json::to_string_pretty(&metadata)
            .map_err(|e| TestError::Setup(format!("Failed to serialize metadata: {}", e)))?;
        fs::write(&metadata_path, metadata_json)
            .map_err(|e| TestError::Setup(format!("Failed to write metadata: {}", e)))?;

        Ok(Self {
            config,
            profiles_dir,
            profile_path,
        })
    }

    /// Get the profiles directory path.
    pub fn profiles_dir(&self) -> &std::path::Path {
        self.profiles_dir.path()
    }

    /// Get the profile path.
    pub fn profile_path(&self) -> &std::path::Path {
        &self.profile_path
    }

    /// Get the profile name.
    pub fn profile_name(&self) -> &str {
        &self.config.profile_name
    }

    /// Run a scenario and verify the outcome.
    pub fn run_scenario(&self, scenario: &Scenario) -> Result<ScenarioResult> {
        let server = MockRpcServer::new(scenario.mock_config.clone());

        // Simulate the RPC session
        let request = create_rpc_request(&scenario.research_brief, &scenario.service);
        let mut reader = std::io::Cursor::new(format!("{}\n", request));
        let mut writer = Vec::new();

        // Run the mock session
        crate::mock_server::simulate_rpc_session(&server, &mut reader, &mut writer)?;

        // Parse output
        let output = String::from_utf8(writer)
            .map_err(|e| TestError::Protocol(format!("Invalid UTF-8 output: {}", e)))?;

        let lines: Vec<&str> = output.lines().collect();

        // Extract the response (last line should be the response)
        let response_json = lines
            .last()
            .ok_or_else(|| TestError::Protocol("No response received".to_string()))?;

        let response: serde_json::Value = serde_json::from_str(response_json)
            .map_err(|e| TestError::Protocol(format!("Invalid JSON response: {}", e)))?;

        // Determine actual outcome
        let actual_outcome = if response.get("error").is_some() {
            let error = &response["error"];
            let code = error["code"].as_i64().unwrap_or(0) as i32;
            let message = error["message"].as_str().unwrap_or("");

            if code == -32003 || message.contains("AuthenticationFailed") {
                ActualOutcome::AuthFailure {
                    message: message.to_string(),
                }
            } else {
                ActualOutcome::Error {
                    code,
                    message: message.to_string(),
                }
            }
        } else if let Some(result) = response.get("result") {
            ActualOutcome::Success {
                content: result["content"].as_str().unwrap_or("").to_string(),
                session_id: result["sessionId"].as_str().unwrap_or("").to_string(),
            }
        } else {
            ActualOutcome::Error {
                code: 0,
                message: "Unknown response format".to_string(),
            }
        };

        // Collect streaming events
        let streaming_events: Vec<StreamingEventRecord> = lines
            .iter()
            .filter_map(|line| {
                let json: serde_json::Value = serde_json::from_str(line).ok()?;
                if json.get("method")? == "researchBriefEvent" {
                    let event = json.get("params")?.get("event")?;
                    Some(StreamingEventRecord {
                        event_type: event["event"].as_str()?.to_string(),
                        content: event["content"].as_str().map(|s| s.to_string()),
                    })
                } else {
                    None
                }
            })
            .collect();

        Ok(ScenarioResult {
            scenario_name: scenario.name.clone(),
            actual_outcome,
            streaming_events,
            raw_output: output,
        })
    }

    /// Verify that a scenario result matches expected outcome.
    pub fn verify_result(&self, result: &ScenarioResult, scenario: &Scenario) -> Result<()> {
        match (&scenario.expected_outcome, &result.actual_outcome) {
            (ExpectedOutcome::Success { contains }, ActualOutcome::Success { content, .. }) => {
                for expected in contains {
                    if !content.contains(expected) {
                        return Err(TestError::Verification {
                            message: format!(
                                "Expected content to contain '{}', but got: {}",
                                expected, content
                            ),
                        });
                    }
                }
                Ok(())
            }
            (ExpectedOutcome::AuthFailure, ActualOutcome::AuthFailure { .. }) => Ok(()),
            (ExpectedOutcome::Timeout, ActualOutcome::Timeout) => Ok(()),
            (ExpectedOutcome::Error { message_contains }, ActualOutcome::Error { message, .. }) => {
                if message.contains(message_contains) {
                    Ok(())
                } else {
                    Err(TestError::Verification {
                        message: format!(
                            "Expected error message to contain '{}', but got: {}",
                            message_contains, message
                        ),
                    })
                }
            }
            (expected, actual) => Err(TestError::Verification {
                message: format!(
                    "Outcome mismatch for '{}': expected {:?}, got {:?}",
                    result.scenario_name, expected, actual
                ),
            }),
        }
    }

    /// Cleanup test resources.
    pub fn cleanup(self) -> Result<()> {
        // TempDir automatically cleans up on drop
        // This method exists for explicit cleanup if needed
        Ok(())
    }
}

/// Result of running a test scenario.
#[derive(Debug)]
pub struct ScenarioResult {
    /// Name of the scenario that was run.
    pub scenario_name: String,
    /// Actual outcome of the scenario.
    pub actual_outcome: ActualOutcome,
    /// Streaming events received during the scenario.
    pub streaming_events: Vec<StreamingEventRecord>,
    /// Raw output from the mock server.
    pub raw_output: String,
}

/// Actual outcome observed from running a scenario.
#[derive(Debug)]
pub enum ActualOutcome {
    /// Successful response.
    Success { content: String, session_id: String },
    /// Authentication failure.
    AuthFailure { message: String },
    /// Timeout occurred.
    Timeout,
    /// General error.
    Error { code: i32, message: String },
}

/// Record of a streaming event for verification.
#[derive(Debug, Clone)]
pub struct StreamingEventRecord {
    /// Event type (text_delta, thinking_delta, etc.).
    pub event_type: String,
    /// Content (for delta events).
    pub content: Option<String>,
}

/// Create test profile metadata.
fn create_test_metadata(profile_name: &str, services: &[String]) -> ProfileMetadata {
    let login_expectations = services
        .iter()
        .map(|service| {
            let origin = match service.as_str() {
                "chatgpt" => "https://chatgpt.com",
                "claude" => "https://claude.ai",
                "gemini" => "https://gemini.google.com",
                "grok" => "https://grok.com",
                _ => "https://example.com",
            };
            LoginExpectation {
                origins: vec![origin.to_string()],
                username: Some(format!("test@{}.example.com", service)),
            }
        })
        .collect();

    ProfileMetadata {
        schema_version: 1,
        profile_name: profile_name.to_string(),
        description: Some("Test profile for E2E testing".to_string()),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        created_by: vec!["test-harness".to_string(), "v0".to_string()],
        login_expectations,
        ..ProfileMetadata::default()
    }
}

/// Create a JSON-RPC request for submitResearchBrief.
fn create_rpc_request(research_brief: &str, provider: &str) -> String {
    serde_json::to_string(&serde_json::json!({
        "jsonrpc": "2.0",
        "method": "submitResearchBrief",
        "params": {
            "provider": provider,
            "profilePath": "/tmp/test-profile",
            "researchBrief": research_brief,
            "options": {
                "timeout": 300,
                "stream": true
            }
        },
        "id": 1
    }))
    .expect("request serialization")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios;

    #[test]
    fn test_harness_setup() {
        let harness = TestHarness::setup().expect("setup");

        assert!(harness.profiles_dir().exists());
        assert!(harness.profile_path().exists());
        assert!(harness.profile_path().join(METADATA_FILE_NAME).exists());
    }

    #[test]
    fn test_harness_with_config() {
        let config = TestHarnessConfig {
            profile_name: "custom-profile".to_string(),
            services: vec!["claude".to_string()],
            ..Default::default()
        };

        let harness = TestHarness::with_config(config).expect("setup");
        assert_eq!(harness.profile_name(), "custom-profile");
    }

    #[test]
    fn test_run_simple_scenario() {
        let harness = TestHarness::setup().expect("setup");
        let scenario = scenarios::simple_success();

        let result = harness.run_scenario(&scenario).expect("run scenario");

        match &result.actual_outcome {
            ActualOutcome::Success { content, .. } => {
                assert!(content.contains("Paris"));
            }
            _ => panic!("Expected success outcome"),
        }

        // Verify streaming events were received
        assert!(!result.streaming_events.is_empty());

        // Verify the result matches expectations
        harness.verify_result(&result, &scenario).expect("verification");
    }

    #[test]
    fn test_run_auth_failure_scenario() {
        let harness = TestHarness::setup().expect("setup");
        let scenario = scenarios::auth_failure();

        let result = harness.run_scenario(&scenario).expect("run scenario");

        match &result.actual_outcome {
            ActualOutcome::AuthFailure { message } => {
                assert!(message.contains("AuthenticationFailed"));
            }
            _ => panic!("Expected auth failure outcome"),
        }

        harness.verify_result(&result, &scenario).expect("verification");
    }

    #[test]
    fn test_run_streaming_scenario() {
        let harness = TestHarness::setup().expect("setup");
        let scenario = scenarios::streaming_response();

        let result = harness.run_scenario(&scenario).expect("run scenario");

        // Should have multiple text_delta events
        let text_events: Vec<_> = result
            .streaming_events
            .iter()
            .filter(|e| e.event_type == "text_delta")
            .collect();

        assert!(
            !text_events.is_empty(),
            "Should have text delta events for streaming"
        );
    }

    #[test]
    fn test_create_test_metadata() {
        let metadata = create_test_metadata("test", &["chatgpt".to_string(), "claude".to_string()]);

        assert_eq!(metadata.profile_name, "test");
        assert_eq!(metadata.login_expectations.len(), 2);
        assert!(metadata.login_expectations[0].origins.iter().any(|o| o.contains("chatgpt")));
    }

    #[test]
    fn test_verify_result_success() {
        let harness = TestHarness::setup().expect("setup");

        let result = ScenarioResult {
            scenario_name: "test".to_string(),
            actual_outcome: ActualOutcome::Success {
                content: "The answer is 42".to_string(),
                session_id: "test-session".to_string(),
            },
            streaming_events: vec![],
            raw_output: String::new(),
        };

        let scenario = scenarios::ScenarioBuilder::new("test")
            .expected_outcome(scenarios::ExpectedOutcome::Success {
                contains: vec!["42".to_string()],
            })
            .build();

        harness.verify_result(&result, &scenario).expect("should pass");
    }

    #[test]
    fn test_verify_result_mismatch() {
        let harness = TestHarness::setup().expect("setup");

        let result = ScenarioResult {
            scenario_name: "test".to_string(),
            actual_outcome: ActualOutcome::Error {
                code: -1,
                message: "Some error".to_string(),
            },
            streaming_events: vec![],
            raw_output: String::new(),
        };

        let scenario = scenarios::ScenarioBuilder::new("test")
            .expected_outcome(scenarios::ExpectedOutcome::Success {
                contains: vec!["expected".to_string()],
            })
            .build();

        let verification = harness.verify_result(&result, &scenario);
        assert!(verification.is_err());
    }
}
