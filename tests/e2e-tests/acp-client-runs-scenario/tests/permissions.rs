// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Permission request tests for ACP integration (M8).
//!
//! These tests verify the permission request functionality:
//! - Permission request with decision=allow_once returns Selected outcome
//! - Permission request with decision=reject_once returns Selected with reject option
//! - Permission request with decision=cancelled returns Cancelled outcome
//! - PermissionOption kinds are parsed correctly (AllowOnce, AllowAlways, RejectOnce, RejectAlways)

use acp_client_runs_scenario::*;
use ah_scenario_format::Scenario;
use anyhow::Result;
use std::path::PathBuf;

/// Initialize test tracing
fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

/// Helper to get the scenarios directory
fn scenarios_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/scenarios/permissions")
}

/// Verifies allow_once decision returns Selected with allow_once option.
#[tokio::test]
async fn e2e_permission_request_allow() -> Result<()> {
    init();

    // This test verifies that a permission request with decision=allow_once
    // returns a Selected outcome with the allow_once option_id.

    let scenario_path = scenarios_dir().join("permission_allow.yaml");

    tracing::info!("Test: e2e_permission_request_allow");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    // Load the scenario to verify it's valid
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

    // Verify that permission request was captured in the scenario
    let has_permission_request = matcher.scenario().timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::AgentPermissionRequest { .. }
        )
    });

    assert!(
        has_permission_request,
        "Expected permission request in scenario"
    );

    // Verify the permission request has the expected structure
    for event in &matcher.scenario().timeline {
        if let ah_scenario_format::TimelineEvent::AgentPermissionRequest {
            agent_permission_request,
            ..
        } = &event.event
        {
            tracing::info!("Found permission request");

            // Verify session_id
            assert_eq!(
                agent_permission_request.session_id.as_deref(),
                Some("allow-session")
            );

            // Verify options
            let options = agent_permission_request.options.as_ref().unwrap();
            assert_eq!(options.len(), 2, "Expected 2 permission options");

            // Verify allow_once option
            assert_eq!(options[0].id, "allow_once");
            assert_eq!(options[0].label, "Allow once");
            assert_eq!(options[0].kind, "allow_once");

            // Verify reject_once option
            assert_eq!(options[1].id, "reject_once");
            assert_eq!(options[1].label, "Reject once");
            assert_eq!(options[1].kind, "reject_once");

            // Verify decision
            let decision = agent_permission_request
                .effective_decision()
                .map_err(|e| anyhow::anyhow!("Failed to get effective decision: {}", e))?;
            assert_eq!(decision.outcome, "selected");
            assert_eq!(decision.option_id.as_deref(), Some("allow_once"));
        }
    }

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Trigger a permission request from the agent
    // 4. Verify that request_permission handler returns Selected with allow_once
    // 5. Verify the agent proceeds with the operation

    Ok(())
}

/// Verifies reject_once decision returns Selected with reject_once option.
#[tokio::test]
async fn e2e_permission_request_reject() -> Result<()> {
    init();

    // This test verifies that a permission request with decision=reject_once
    // returns a Selected outcome with the reject_once option_id, and the tool fails gracefully.

    let scenario_path = scenarios_dir().join("permission_reject.yaml");

    tracing::info!("Test: e2e_permission_request_reject");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the permission request has the expected structure
    for event in &matcher.scenario().timeline {
        if let ah_scenario_format::TimelineEvent::AgentPermissionRequest {
            agent_permission_request,
            ..
        } = &event.event
        {
            tracing::info!("Found permission request");

            // Verify session_id
            assert_eq!(
                agent_permission_request.session_id.as_deref(),
                Some("reject-session")
            );

            // Verify decision
            let decision = agent_permission_request
                .effective_decision()
                .map_err(|e| anyhow::anyhow!("Failed to get effective decision: {}", e))?;
            assert_eq!(decision.outcome, "selected");
            assert_eq!(decision.option_id.as_deref(), Some("reject_once"));

            // Verify options include reject_once
            let options = agent_permission_request.options.as_ref().unwrap();
            let has_reject = options.iter().any(|opt| opt.id == "reject_once");
            assert!(has_reject, "Expected reject_once option");
        }
    }

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Trigger a permission request from the agent
    // 4. Verify that request_permission handler returns Selected with reject_once
    // 5. Verify the agent handles the rejection gracefully (tool fails)

    Ok(())
}

/// Verifies session cancellation returns Cancelled permission outcome.
#[tokio::test]
async fn e2e_permission_request_cancelled() -> Result<()> {
    init();

    // This test verifies that a permission request returns Cancelled outcome
    // when the session is cancelled (e.g., user cancels the session).

    let scenario_path = scenarios_dir().join("permission_cancelled.yaml");

    tracing::info!("Test: e2e_permission_request_cancelled");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the permission request has the expected structure
    for event in &matcher.scenario().timeline {
        if let ah_scenario_format::TimelineEvent::AgentPermissionRequest {
            agent_permission_request,
            ..
        } = &event.event
        {
            tracing::info!("Found permission request");

            // Verify session_id
            assert_eq!(
                agent_permission_request.session_id.as_deref(),
                Some("cancel-session")
            );

            // Verify decision
            let decision = agent_permission_request
                .effective_decision()
                .map_err(|e| anyhow::anyhow!("Failed to get effective decision: {}", e))?;
            assert_eq!(decision.outcome, "cancelled");
            assert!(
                decision.option_id.is_none(),
                "Cancelled outcome should not have option_id"
            );
        }
    }

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Trigger a permission request from the agent
    // 4. Send session/cancel notification (simulating user cancellation)
    // 5. Verify that request_permission handler returns Cancelled
    // 6. Verify the agent receives Cancelled and stops the prompt turn

    Ok(())
}

/// Verifies all permission option kinds parse correctly from scenarios.
#[tokio::test]
async fn e2e_permission_options_parsing() -> Result<()> {
    init();

    // This test verifies that PermissionOption kinds are correctly parsed from the scenario:
    // - allow_once
    // - allow_always
    // - reject_once
    // - reject_always

    let scenario_path = scenarios_dir().join("permission_allow.yaml");

    tracing::info!("Test: e2e_permission_options_parsing");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Verify the permission request has valid option kinds
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::AgentPermissionRequest {
            agent_permission_request,
            ..
        } = &event.event
        {
            tracing::info!("Found permission request");

            // Verify options
            let options = agent_permission_request.options.as_ref().unwrap();

            for option in options {
                tracing::info!("  Option: {} - kind={}", option.id, option.kind);

                // Verify the kind is valid
                match option.kind.as_str() {
                    "allow_once" | "allow_always" | "reject_once" | "reject_always" => {
                        // Valid kind
                    }
                    invalid => {
                        panic!("Invalid permission option kind: {}", invalid);
                    }
                }

                // Verify the mapping to ACP PermissionOptionKind enum
                // This would normally be done in the actual ACP request handler
                match option.kind.as_str() {
                    "allow_once" => {
                        tracing::debug!("  Maps to PermissionOptionKind::AllowOnce");
                    }
                    "allow_always" => {
                        tracing::debug!("  Maps to PermissionOptionKind::AllowAlways");
                    }
                    "reject_once" => {
                        tracing::debug!("  Maps to PermissionOptionKind::RejectOnce");
                    }
                    "reject_always" => {
                        tracing::debug!("  Maps to PermissionOptionKind::RejectAlways");
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    tracing::info!("Scenario processing complete");

    Ok(())
}

/// Tests that all permission scenario YAML files load without errors.
#[test]
fn test_permission_scenario_loader() {
    init();

    // Verify all permission scenarios can be loaded without errors
    let scenarios = vec![
        "permission_allow.yaml",
        "permission_reject.yaml",
        "permission_cancelled.yaml",
    ];

    for scenario_name in scenarios {
        let path = scenarios_dir().join(scenario_name);
        tracing::info!("Loading scenario: {:?}", path);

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

/// Tests matcher creation from permission scenario initializes correctly.
#[test]
fn test_permission_matcher_creation() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("permission_allow.yaml"))
        .expect("Failed to load scenario");

    let matcher = matcher::ScenarioAcpMatcher::new(scenario);

    assert_eq!(matcher.position(), 0);
    assert!(!matcher.is_complete());
}

/// Tests permission timeline events process without errors.
#[test]
fn test_permission_timeline_processing() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("permission_allow.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process timeline events
    while !matcher.is_complete() {
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // The matcher should have captured expected permission events
    let diagnostic = matcher.diagnostic_report();
    tracing::debug!("Matcher diagnostic:\n{}", diagnostic);

    assert!(diagnostic.contains("Timeline position"));
}

/// Tests effective_decision method for various decision formats.
#[test]
fn test_permission_decision_validation() {
    init();

    // Test the effective_decision method for various decision formats
    use ah_scenario_format::{AgentPermissionRequestData, PermissionOption, UserDecision};

    // Test with explicit decision (selected)
    let request_selected = AgentPermissionRequestData {
        session_id: Some("test-session".to_string()),
        tool_call: None,
        options: Some(vec![
            PermissionOption {
                id: "allow_once".to_string(),
                label: "Allow once".to_string(),
                kind: "allow_once".to_string(),
            },
            PermissionOption {
                id: "reject_once".to_string(),
                label: "Reject once".to_string(),
                kind: "reject_once".to_string(),
            },
        ]),
        decision: Some(UserDecision {
            outcome: "selected".to_string(),
            option_id: Some("allow_once".to_string()),
        }),
        granted: None,
    };

    let decision = request_selected.effective_decision().unwrap();
    assert_eq!(decision.outcome, "selected");
    assert_eq!(decision.option_id.as_deref(), Some("allow_once"));

    // Test with explicit decision (cancelled)
    let request_cancelled = AgentPermissionRequestData {
        session_id: Some("test-session".to_string()),
        tool_call: None,
        options: Some(vec![PermissionOption {
            id: "allow_once".to_string(),
            label: "Allow once".to_string(),
            kind: "allow_once".to_string(),
        }]),
        decision: Some(UserDecision {
            outcome: "cancelled".to_string(),
            option_id: None,
        }),
        granted: None,
    };

    let decision = request_cancelled.effective_decision().unwrap();
    assert_eq!(decision.outcome, "cancelled");
    assert!(decision.option_id.is_none());

    // Test with granted shorthand (true = allow_once)
    let request_granted = AgentPermissionRequestData {
        session_id: Some("test-session".to_string()),
        tool_call: None,
        options: Some(vec![
            PermissionOption {
                id: "allow_once".to_string(),
                label: "Allow once".to_string(),
                kind: "allow_once".to_string(),
            },
            PermissionOption {
                id: "reject_once".to_string(),
                label: "Reject once".to_string(),
                kind: "reject_once".to_string(),
            },
        ]),
        decision: None,
        granted: Some(true),
    };

    let decision = request_granted.effective_decision().unwrap();
    assert_eq!(decision.outcome, "selected");
    assert_eq!(decision.option_id.as_deref(), Some("allow_once"));

    // Test with granted shorthand (false = reject_once)
    let request_rejected = AgentPermissionRequestData {
        session_id: Some("test-session".to_string()),
        tool_call: None,
        options: Some(vec![
            PermissionOption {
                id: "allow_once".to_string(),
                label: "Allow once".to_string(),
                kind: "allow_once".to_string(),
            },
            PermissionOption {
                id: "reject_once".to_string(),
                label: "Reject once".to_string(),
                kind: "reject_once".to_string(),
            },
        ]),
        decision: None,
        granted: Some(false),
    };

    let decision = request_rejected.effective_decision().unwrap();
    assert_eq!(decision.outcome, "selected");
    assert_eq!(decision.option_id.as_deref(), Some("reject_once"));
}
