// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Strategy selection tests for long-horizon task execution.
//!
//! These tests verify that the Start-Up Agent correctly selects strategies
//! based on task characteristics, and that the coordinated scenario system
//! properly parses and validates strategy-related scenarios.
//!
//! # Test Categories
//!
//! 1. **Scenario Parsing Tests**: Verify coordinated scenario YAML parsing
//! 2. **Strategy Selection Tests**: Verify correct strategy is selected for tasks
//! 3. **Event Verification Tests**: Verify event matching and verification logic

use std::path::PathBuf;

use task_executor_integration::{
    TestConfig,
    events::{EventCollector, EventMatcher, MatchOptions, TestEvent},
    scenario::{CoordinatedScenario, ExpectedEvent},
};

/// Get the path to the test scenarios directory.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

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
// Scenario Parsing Tests
// ============================================================================

/// Verifies that coordinated scenario YAML files parse correctly.
#[test]
fn test_scenario_parsing() {
    init_logging();

    let scenario_path = scenarios_dir().join("simple-one-off.yaml");
    assert!(
        scenario_path.exists(),
        "Scenario file should exist at: {}",
        scenario_path.display()
    );

    let scenario = CoordinatedScenario::load(&scenario_path).expect("Should parse scenario");

    // Verify metadata
    assert_eq!(scenario.meta.name, "simple-one-off-complete-flow");
    assert_eq!(scenario.meta.expected_iterations, Some(1));
    assert_eq!(
        scenario.meta.expected_outcome,
        Some("development_complete".to_string())
    );
    assert!(scenario.meta.tags.contains(&"e2e".to_string()));
    assert!(scenario.meta.tags.contains(&"one-off".to_string()));
}

/// Verifies that role scenarios are correctly parsed from YAML.
#[test]
fn test_role_parsing() {
    init_logging();

    let scenario_path = scenarios_dir().join("simple-one-off.yaml");
    let scenario = CoordinatedScenario::load(&scenario_path).expect("Should parse scenario");

    // Verify expected roles exist
    let role_names = scenario.role_names();
    assert!(role_names.contains(&"startup_agent"));
    assert!(role_names.contains(&"implementation"));
    assert!(role_names.contains(&"coordinator"));
    assert!(role_names.contains(&"reviewer_code_quality"));
    assert!(role_names.contains(&"supervisor"));

    // Verify startup_agent has correct structure
    let startup = scenario.get_role("startup_agent").expect("Should have startup_agent");
    assert_eq!(startup.api_style, "anthropic");
    assert!(!startup.turns.is_empty());

    // Verify first turn has prompt matcher
    let first_turn = &startup.turns[0];
    assert!(first_turn.prompt_contains.is_some());
    assert!(first_turn.response.content.contains("ONE-OFF"));

    // Verify structured output is present
    assert!(first_turn.structured_output.is_some());
}

/// Verifies that implementation role has correct tool calls.
#[test]
fn test_implementation_role_tool_calls() {
    init_logging();

    let scenario_path = scenarios_dir().join("simple-one-off.yaml");
    let scenario = CoordinatedScenario::load(&scenario_path).expect("Should parse scenario");

    let implementation = scenario.get_role("implementation").expect("Should have implementation");

    // First turn should have a tool call
    let first_turn = &implementation.turns[0];
    assert!(!first_turn.response.tool_calls.is_empty());

    let tool_call = &first_turn.response.tool_calls[0];
    assert_eq!(tool_call.name, "write_file");
    assert!(tool_call.arguments.get("path").is_some());
    assert!(tool_call.arguments.get("content").is_some());
}

/// Verifies that expected events are correctly parsed.
#[test]
fn test_expected_events_parsing() {
    init_logging();

    let scenario_path = scenarios_dir().join("simple-one-off.yaml");
    let scenario = CoordinatedScenario::load(&scenario_path).expect("Should parse scenario");

    // Should have multiple expected events
    assert!(!scenario.expected_events.is_empty());

    // First event should be session_started for startup_agent
    match &scenario.expected_events[0] {
        ExpectedEvent::SessionStarted { role } => {
            assert_eq!(role, "startup_agent");
        }
        _ => panic!("Expected SessionStarted event"),
    }

    // Should have strategy_selected event
    let has_strategy_event = scenario.expected_events.iter().any(|e| {
        matches!(
            e,
            ExpectedEvent::StrategySelected { strategy } if strategy == "ONE_OFF"
        )
    });
    assert!(has_strategy_event, "Should have ONE_OFF strategy event");

    // Should have decision event
    let has_decision_event = scenario.expected_events.iter().any(|e| {
        matches!(
            e,
            ExpectedEvent::Decision { value } if value == "DEVELOPMENT_COMPLETE"
        )
    });
    assert!(
        has_decision_event,
        "Should have DEVELOPMENT_COMPLETE decision"
    );
}

/// Verifies scenario validation catches issues.
#[test]
fn test_scenario_validation() {
    init_logging();

    let scenario_path = scenarios_dir().join("simple-one-off.yaml");
    let scenario = CoordinatedScenario::load(&scenario_path).expect("Should parse scenario");

    // Valid scenario should pass validation
    scenario.validate().expect("Valid scenario should pass validation");
}

// ============================================================================
// Event Matching Tests
// ============================================================================

/// Verifies event matching with strict ordering.
#[test]
fn test_event_matching_strict_order() {
    init_logging();

    let expected = vec![
        ExpectedEvent::SessionStarted {
            role: "startup_agent".to_string(),
        },
        ExpectedEvent::StrategySelected {
            strategy: "ONE_OFF".to_string(),
        },
        ExpectedEvent::SessionCompleted {
            role: "startup_agent".to_string(),
        },
    ];

    let actual = vec![
        TestEvent::session_started("startup_agent"),
        TestEvent::strategy_selected("ONE_OFF"),
        TestEvent::session_completed("startup_agent"),
    ];

    let matcher = EventMatcher::with_options(&expected, MatchOptions::strict());
    let result = matcher.verify(&actual).expect("Should match events");

    assert!(result.is_success());
    assert_eq!(result.matched.len(), 3);
}

/// Verifies event matching detects missing events.
#[test]
fn test_event_matching_detects_missing() {
    init_logging();

    let expected = vec![
        ExpectedEvent::SessionStarted {
            role: "startup_agent".to_string(),
        },
        ExpectedEvent::StrategySelected {
            strategy: "ONE_OFF".to_string(),
        },
    ];

    // Missing the strategy_selected event
    let actual = vec![TestEvent::session_started("startup_agent")];

    let matcher = EventMatcher::with_options(&expected, MatchOptions::strict());
    let result = matcher.verify(&actual);

    assert!(result.is_err(), "Should fail with missing event");
}

/// Verifies event matching with lenient mode allows extra events.
#[test]
fn test_event_matching_lenient_allows_extra() {
    init_logging();

    let expected = vec![ExpectedEvent::StrategySelected {
        strategy: "ONE_OFF".to_string(),
    }];

    let actual = vec![
        TestEvent::session_started("startup_agent"), // Extra
        TestEvent::strategy_selected("ONE_OFF"),
        TestEvent::session_completed("startup_agent"), // Extra
    ];

    let matcher = EventMatcher::with_options(&expected, MatchOptions::lenient());
    let result = matcher.verify(&actual).expect("Should pass with lenient mode");

    assert!(result.is_success());
}

/// Verifies EventCollector properly tracks events.
#[test]
fn test_event_collector() {
    init_logging();

    let mut collector = EventCollector::new();

    collector.record(TestEvent::session_started("startup_agent"));
    collector.record(TestEvent::strategy_selected("ONE_OFF"));
    collector.record(TestEvent::tool_use("write_file"));
    collector.record(TestEvent::decision("DEVELOPMENT_COMPLETE"));

    assert_eq!(collector.len(), 4);
    assert_eq!(collector.events_of_type("strategy_selected").len(), 1);
    assert_eq!(collector.events_of_type("tool_use").len(), 1);

    // Check specific event properties
    let strategy_events = collector.events_of_type("strategy_selected");
    assert_eq!(
        strategy_events[0].properties.get("strategy").and_then(|v| v.as_str()),
        Some("ONE_OFF")
    );
}

// ============================================================================
// Full E2E Tests (Require External Resources)
// ============================================================================

/// Full E2E test for ONE-OFF strategy selection.
///
/// This test is marked as ignored because it requires:
/// - LLM API Proxy running with coordinated scenario support
/// - REST API server running
/// - Real or mock agent binaries available
#[tokio::test]
#[ignore = "Requires LLM API Proxy and real agents"]
async fn test_one_off_strategy_selection() {
    init_logging();

    // In a full implementation, this would:
    // 1. Set up LongHorizonTestOrchestrator with the scenario
    // 2. Run a task that should result in ONE-OFF strategy
    // 3. Verify the strategy_selected event matches ONE_OFF
    // 4. Clean up resources

    let scenario_path = scenarios_dir().join("simple-one-off.yaml");
    let _config = TestConfig::new(&scenario_path).with_timeout(120);

    // Placeholder - would use orchestrator here
    tracing::info!("ONE-OFF strategy selection test would run here");
}

/// Test for PLANNING strategy selection.
#[tokio::test]
#[ignore = "Requires LLM API Proxy and real agents"]
async fn test_planning_strategy_selection() {
    init_logging();

    // Would test that multi-step tasks get PLANNING strategy
    tracing::info!("PLANNING strategy selection test would run here");
}

/// Test for RESEARCH strategy selection.
#[tokio::test]
#[ignore = "Requires LLM API Proxy and real agents"]
async fn test_research_strategy_selection() {
    init_logging();

    // Would test that novel technology tasks get RESEARCH strategy
    tracing::info!("RESEARCH strategy selection test would run here");
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// Verifies scenarios directory exists and contains expected files.
    #[test]
    fn test_scenarios_exist() {
        let dir = scenarios_dir();
        assert!(dir.exists(), "Scenarios directory should exist");

        let simple_one_off = dir.join("simple-one-off.yaml");
        assert!(
            simple_one_off.exists(),
            "simple-one-off.yaml should exist at: {}",
            simple_one_off.display()
        );
    }

    /// Verifies TestConfig builder works correctly.
    #[test]
    fn test_config_creation() {
        let scenario_path = scenarios_dir().join("simple-one-off.yaml");
        let config = TestConfig::new(&scenario_path).with_timeout(60).verbose().keep_workspace();

        assert_eq!(config.scenario_path, scenario_path);
        assert_eq!(config.timeout_secs, 60);
        assert!(config.verbose);
        assert!(config.keep_workspace);
    }

    /// Verifies turn prompt matching logic works.
    #[test]
    fn test_turn_prompt_matching() {
        let scenario_path = scenarios_dir().join("simple-one-off.yaml");
        let scenario = CoordinatedScenario::load(&scenario_path).expect("parse");

        let startup = scenario.get_role("startup_agent").expect("startup");
        let turn = &startup.turns[0];

        // Should match prompts containing "Analyze"
        assert!(turn.matches_prompt("Please Analyze this task for me"));
        assert!(turn.matches_prompt("Analyze the requirements"));
        assert!(!turn.matches_prompt("Please review this code"));
    }
}
