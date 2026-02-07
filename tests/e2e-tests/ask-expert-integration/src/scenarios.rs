// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pre-built test scenarios for ask-expert E2E testing.
//!
//! This module provides reusable test scenarios that represent common
//! use cases for the ask-expert command.

use crate::mock_server::{MockResponse, MockRpcServerConfig};
use std::time::Duration;

/// A test scenario that describes expected inputs and outputs.
#[derive(Debug, Clone)]
pub struct Scenario {
    /// Human-readable name for this scenario.
    pub name: String,
    /// Description of what this scenario tests.
    pub description: String,
    /// Input research brief.
    pub research_brief: String,
    /// Chat service to use.
    pub service: String,
    /// Mock server configuration.
    pub mock_config: MockRpcServerConfig,
    /// Expected outcome.
    pub expected_outcome: ExpectedOutcome,
}

/// Expected outcome of a test scenario.
#[derive(Debug, Clone)]
pub enum ExpectedOutcome {
    /// Successful response with expected content.
    Success {
        /// Content that should appear in the response.
        contains: Vec<String>,
    },
    /// Authentication failure.
    AuthFailure,
    /// Timeout.
    Timeout,
    /// General error with message pattern.
    Error {
        /// Pattern that should appear in error message.
        message_contains: String,
    },
}

/// Builder for creating test scenarios.
#[derive(Debug, Default)]
pub struct ScenarioBuilder {
    name: String,
    description: String,
    research_brief: String,
    service: String,
    mock_config: Option<MockRpcServerConfig>,
    expected_outcome: Option<ExpectedOutcome>,
}

impl ScenarioBuilder {
    /// Create a new scenario builder.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            service: "chatgpt".to_string(),
            ..Default::default()
        }
    }

    /// Set the scenario description.
    pub fn description(mut self, desc: &str) -> Self {
        self.description = desc.to_string();
        self
    }

    /// Set the research brief input.
    pub fn research_brief(mut self, brief: &str) -> Self {
        self.research_brief = brief.to_string();
        self
    }

    /// Set the chat service.
    pub fn service(mut self, service: &str) -> Self {
        self.service = service.to_string();
        self
    }

    /// Set the mock server configuration.
    pub fn mock_config(mut self, config: MockRpcServerConfig) -> Self {
        self.mock_config = Some(config);
        self
    }

    /// Set the expected outcome.
    pub fn expected_outcome(mut self, outcome: ExpectedOutcome) -> Self {
        self.expected_outcome = Some(outcome);
        self
    }

    /// Build the scenario.
    pub fn build(self) -> Scenario {
        Scenario {
            name: self.name,
            description: self.description,
            research_brief: self.research_brief,
            service: self.service,
            mock_config: self.mock_config.unwrap_or_default(),
            expected_outcome: self
                .expected_outcome
                .unwrap_or(ExpectedOutcome::Success { contains: vec![] }),
        }
    }
}

// =============================================================================
// Pre-built Scenarios
// =============================================================================

/// Simple successful query scenario.
pub fn simple_success() -> Scenario {
    ScenarioBuilder::new("simple_success")
        .description("A simple successful query with a straightforward response")
        .research_brief("What is the capital of France?")
        .service("chatgpt")
        .mock_config(MockRpcServerConfig::success(
            "The capital of France is Paris.",
        ))
        .expected_outcome(ExpectedOutcome::Success {
            contains: vec!["Paris".to_string()],
        })
        .build()
}

/// Long response with streaming.
pub fn streaming_response() -> Scenario {
    let chunks = vec![
        "This is a detailed response ",
        "that streams in multiple chunks. ",
        "Each chunk is delivered incrementally ",
        "to simulate real-time streaming behavior.",
    ];

    ScenarioBuilder::new("streaming_response")
        .description("A response that streams in multiple chunks")
        .research_brief("Explain streaming in detail")
        .service("claude")
        .mock_config(MockRpcServerConfig::streaming(chunks))
        .expected_outcome(ExpectedOutcome::Success {
            contains: vec!["detailed response".to_string(), "streaming".to_string()],
        })
        .build()
}

/// Response with thinking/reasoning content.
pub fn with_thinking() -> Scenario {
    ScenarioBuilder::new("with_thinking")
        .description("A response that includes thinking/reasoning content")
        .research_brief("Solve this complex problem step by step")
        .service("claude")
        .mock_config(MockRpcServerConfig::with_thinking(
            "Let me break this down step by step...",
            "After careful analysis, here is the solution.",
        ))
        .expected_outcome(ExpectedOutcome::Success {
            contains: vec!["solution".to_string()],
        })
        .build()
}

/// Authentication failure scenario.
pub fn auth_failure() -> Scenario {
    ScenarioBuilder::new("auth_failure")
        .description("Authentication failure when not logged in")
        .research_brief("Any question")
        .service("claude")
        .mock_config(MockRpcServerConfig::auth_failure())
        .expected_outcome(ExpectedOutcome::AuthFailure)
        .build()
}

/// Timeout scenario.
pub fn timeout() -> Scenario {
    ScenarioBuilder::new("timeout")
        .description("Request times out due to long response time")
        .research_brief("Complex research question")
        .service("gemini")
        .mock_config(MockRpcServerConfig::timeout(Duration::from_secs(60)))
        .expected_outcome(ExpectedOutcome::Timeout)
        .build()
}

/// Stream failure mid-response.
pub fn stream_failure() -> Scenario {
    ScenarioBuilder::new("stream_failure")
        .description("Stream fails partway through response")
        .research_brief("Question that triggers error")
        .service("grok")
        .mock_config(MockRpcServerConfig::stream_failure(
            "Starting to respond...",
            "Connection lost unexpectedly",
        ))
        .expected_outcome(ExpectedOutcome::Error {
            message_contains: "Connection lost".to_string(),
        })
        .build()
}

/// Rate limit error.
pub fn rate_limit() -> Scenario {
    let mut config = MockRpcServerConfig::default();
    config.responses.insert(
        "submitResearchBrief".to_string(),
        MockResponse::Error {
            code: -32001,
            message: "Rate limit exceeded. Please try again later.".to_string(),
        },
    );

    ScenarioBuilder::new("rate_limit")
        .description("Rate limit error from chat service")
        .research_brief("Another question")
        .service("chatgpt")
        .mock_config(config)
        .expected_outcome(ExpectedOutcome::Error {
            message_contains: "Rate limit".to_string(),
        })
        .build()
}

/// Multi-service compatibility.
pub fn multi_service() -> Vec<Scenario> {
    vec!["chatgpt", "claude", "gemini", "grok"]
        .into_iter()
        .map(|service| {
            ScenarioBuilder::new(&format!("multi_service_{}", service))
                .description(&format!("Verify {} service works correctly", service))
                .research_brief("Test question for service compatibility")
                .service(service)
                .mock_config(MockRpcServerConfig::success(&format!(
                    "Response from {} service",
                    service
                )))
                .expected_outcome(ExpectedOutcome::Success {
                    contains: vec![service.to_string()],
                })
                .build()
        })
        .collect()
}

/// Get all predefined scenarios.
pub fn all_scenarios() -> Vec<Scenario> {
    let mut scenarios = vec![
        simple_success(),
        streaming_response(),
        with_thinking(),
        auth_failure(),
        timeout(),
        stream_failure(),
        rate_limit(),
    ];
    scenarios.extend(multi_service());
    scenarios
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scenario_builder() {
        let scenario = ScenarioBuilder::new("test")
            .description("Test scenario")
            .research_brief("Test question")
            .service("claude")
            .expected_outcome(ExpectedOutcome::Success {
                contains: vec!["test".to_string()],
            })
            .build();

        assert_eq!(scenario.name, "test");
        assert_eq!(scenario.description, "Test scenario");
        assert_eq!(scenario.service, "claude");
    }

    #[test]
    fn test_simple_success_scenario() {
        let scenario = simple_success();

        assert_eq!(scenario.name, "simple_success");
        assert!(!scenario.research_brief.is_empty());

        match scenario.expected_outcome {
            ExpectedOutcome::Success { contains } => {
                assert!(contains.contains(&"Paris".to_string()));
            }
            _ => panic!("Expected success outcome"),
        }
    }

    #[test]
    fn test_auth_failure_scenario() {
        let scenario = auth_failure();

        match scenario.expected_outcome {
            ExpectedOutcome::AuthFailure => {}
            _ => panic!("Expected auth failure outcome"),
        }

        match scenario.mock_config.responses.get("submitResearchBrief") {
            Some(MockResponse::Error { code, .. }) => {
                assert_eq!(*code, -32003);
            }
            _ => panic!("Expected error response"),
        }
    }

    #[test]
    fn test_all_scenarios() {
        let scenarios = all_scenarios();

        // Should have at least the basic scenarios plus multi-service
        assert!(scenarios.len() >= 10);

        // Each scenario should have a name
        for scenario in &scenarios {
            assert!(!scenario.name.is_empty());
        }
    }
}
