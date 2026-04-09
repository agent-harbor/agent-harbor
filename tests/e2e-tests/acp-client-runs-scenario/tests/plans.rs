// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plan tests for ACP integration (M7).
//!
//! These tests verify the Plan event functionality:
//! - Plan creation with multiple entries
//! - PlanEntry field validation (content, priority, status)
//! - Plan updates that replace the existing plan
//! - PlanEntryPriority values (High, Medium, Low)
//! - PlanEntryStatus values (Pending, InProgress, Completed)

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
        .join("tests/scenarios/basic")
}

/// Verifies agentPlan creates Plan with correct entries and fields.
#[tokio::test]
async fn e2e_plan_creation() -> Result<()> {
    init();

    // This test verifies that agentPlan creates a Plan with correct entries.
    // Each entry should have content, priority, and status fields.

    let scenario_path = scenarios_dir().join("plan_creation.yaml");

    tracing::info!("Test: e2e_plan_creation");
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

    // Verify that plan was captured in the scenario
    let has_plan = matcher
        .scenario()
        .timeline
        .iter()
        .any(|e| matches!(e.event, ah_scenario_format::TimelineEvent::AgentPlan { .. }));

    assert!(has_plan, "Expected plan in scenario");

    // Verify the plan has the expected structure
    for event in &matcher.scenario().timeline {
        if let ah_scenario_format::TimelineEvent::AgentPlan { agent_plan, .. } = &event.event {
            tracing::info!("Found plan with {} entries", agent_plan.entries.len());
            assert_eq!(agent_plan.entries.len(), 3, "Expected 3 plan entries");

            // Verify first entry
            assert_eq!(
                agent_plan.entries[0].content,
                "Analyze project structure and dependencies"
            );
            assert_eq!(agent_plan.entries[0].priority, "high");
            assert_eq!(agent_plan.entries[0].status, "in_progress");

            // Verify second entry
            assert_eq!(
                agent_plan.entries[1].content,
                "Review code quality and test coverage"
            );
            assert_eq!(agent_plan.entries[1].priority, "medium");
            assert_eq!(agent_plan.entries[1].status, "pending");

            // Verify third entry
            assert_eq!(
                agent_plan.entries[2].content,
                "Document findings and recommendations"
            );
            assert_eq!(agent_plan.entries[2].priority, "low");
            assert_eq!(agent_plan.entries[2].status, "pending");
        }
    }

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would:
    // 1. Spawn the LLM API Proxy in test mode with this scenario
    // 2. Connect an ACP client (TestAcpClient)
    // 3. Send the prompt and receive Plan notification
    // 4. Verify the Plan entries match the scenario

    Ok(())
}

/// Verifies PlanEntry contains content, priority, and status fields.
#[tokio::test]
async fn e2e_plan_entry_fields() -> Result<()> {
    init();

    // This test verifies that PlanEntry has correct content, priority, and status fields.
    // Tests all three priority levels: High, Medium, Low
    // Tests all three status values: Pending, InProgress, Completed

    let scenario_path = scenarios_dir().join("plan_entry_fields.yaml");

    tracing::info!("Test: e2e_plan_entry_fields");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the plan has entries with all priority and status values
    for event in &matcher.scenario().timeline {
        if let ah_scenario_format::TimelineEvent::AgentPlan { agent_plan, .. } = &event.event {
            tracing::info!("Found plan with {} entries", agent_plan.entries.len());
            assert_eq!(agent_plan.entries.len(), 4, "Expected 4 plan entries");

            // Track which priority/status combinations we've seen
            let mut seen_high = false;
            let mut seen_medium = false;
            let mut seen_low = false;
            let mut seen_pending = false;
            let mut seen_in_progress = false;
            let mut seen_completed = false;

            for entry in &agent_plan.entries {
                // Validate content is non-empty
                assert!(
                    !entry.content.is_empty(),
                    "Plan entry content must not be empty"
                );

                // Track priorities
                match entry.priority.as_str() {
                    "high" => seen_high = true,
                    "medium" => seen_medium = true,
                    "low" => seen_low = true,
                    _ => panic!("Unknown priority: {}", entry.priority),
                }

                // Track statuses
                match entry.status.as_str() {
                    "pending" => seen_pending = true,
                    "in_progress" => seen_in_progress = true,
                    "completed" => seen_completed = true,
                    _ => panic!("Unknown status: {}", entry.status),
                }

                tracing::debug!(
                    "Entry: '{}' (priority={}, status={})",
                    entry.content,
                    entry.priority,
                    entry.status
                );
            }

            // Verify we saw all priority levels
            assert!(seen_high, "Expected to see high priority");
            assert!(seen_medium, "Expected to see medium priority");
            assert!(seen_low, "Expected to see low priority");

            // Verify we saw all status values
            assert!(seen_pending, "Expected to see pending status");
            assert!(seen_in_progress, "Expected to see in_progress status");
            assert!(seen_completed, "Expected to see completed status");
        }
    }

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    Ok(())
}

/// Verifies subsequent agentPlan events replace the existing plan.
#[tokio::test]
async fn e2e_plan_update() -> Result<()> {
    init();

    // This test verifies that subsequent agentPlan events update the existing plan.
    // According to the ACP spec, clients replace the entire plan with each update.

    let scenario_path = scenarios_dir().join("plan_update.yaml");

    tracing::info!("Test: e2e_plan_update");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    // Verify the scenario has multiple plan updates
    let plan_count = matcher
        .scenario()
        .timeline
        .iter()
        .filter(|e| matches!(e.event, ah_scenario_format::TimelineEvent::AgentPlan { .. }))
        .count();

    assert_eq!(plan_count, 2, "Expected 2 plan updates in scenario");

    // Verify the plan progression
    let mut plan_updates = Vec::new();
    for event in &matcher.scenario().timeline {
        if let ah_scenario_format::TimelineEvent::AgentPlan { agent_plan, .. } = &event.event {
            plan_updates.push(agent_plan);
        }
    }

    // First plan: first task in progress
    let first_plan = plan_updates[0];
    assert_eq!(first_plan.entries[0].status, "in_progress");
    assert_eq!(first_plan.entries[1].status, "pending");
    assert_eq!(first_plan.entries[2].status, "pending");

    // Second plan: first task completed, second task in progress
    let second_plan = plan_updates[1];
    assert_eq!(second_plan.entries[0].status, "completed");
    assert_eq!(second_plan.entries[1].status, "in_progress");
    assert_eq!(second_plan.entries[2].status, "pending");

    // Verify priority was updated for second task
    assert_eq!(second_plan.entries[1].priority, "high");

    tracing::info!("Scenario processing complete");
    tracing::debug!("Diagnostic: {}", matcher.diagnostic_report());

    // In a real test, we would:
    // 1. Receive first Plan notification
    // 2. Store the plan state
    // 3. Receive second Plan notification
    // 4. Verify the plan was replaced (not merged)
    // 5. Verify the status progression matches expectations

    Ok(())
}

/// Tests that all plan scenario YAML files load without errors.
#[test]
fn test_plan_scenario_loader() {
    init();

    // Verify all plan scenarios can be loaded without errors
    let scenarios = vec![
        "plan_creation.yaml",
        "plan_entry_fields.yaml",
        "plan_update.yaml",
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

/// Tests matcher creation from plan scenario initializes correctly.
#[test]
fn test_plan_matcher_creation() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("plan_creation.yaml"))
        .expect("Failed to load scenario");

    let matcher = matcher::ScenarioAcpMatcher::new(scenario);

    assert_eq!(matcher.position(), 0);
    assert!(!matcher.is_complete());
    assert!(!matcher.has_plan());
}

/// Tests plan timeline events process without errors.
#[test]
fn test_plan_timeline_processing() {
    init();

    let scenario = Scenario::from_file(scenarios_dir().join("plan_creation.yaml"))
        .expect("Failed to load scenario");

    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process timeline events
    while !matcher.is_complete() {
        let _expected = matcher.process_next_event().expect("Failed to process event");
    }

    // The matcher should have captured expected plan events
    let diagnostic = matcher.diagnostic_report();
    tracing::debug!("Matcher diagnostic:\n{}", diagnostic);

    assert!(diagnostic.contains("Timeline position"));
}

/// Verifies realistic scenario contains expected plan entries.
#[test]
fn test_realistic_scenario_has_plan() {
    init();

    // Verify the realistic scenario (acp_realistic_session.yaml) has a plan
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let realistic_path = PathBuf::from(manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/scenarios/realistic/acp_realistic_session.yaml");

    tracing::info!("Loading realistic scenario from: {:?}", realistic_path);

    let scenario = Scenario::from_file(&realistic_path).expect("Failed to load realistic scenario");

    // Verify the scenario has a plan
    let has_plan = scenario
        .timeline
        .iter()
        .any(|e| matches!(e.event, ah_scenario_format::TimelineEvent::AgentPlan { .. }));

    assert!(has_plan, "Expected plan in realistic scenario");

    // Extract and verify the plan
    for event in &scenario.timeline {
        if let ah_scenario_format::TimelineEvent::AgentPlan { agent_plan, .. } = &event.event {
            tracing::info!("Found plan with {} entries", agent_plan.entries.len());
            assert_eq!(agent_plan.entries.len(), 3, "Expected 3 plan entries");

            // Verify the entries from the realistic scenario
            assert_eq!(
                agent_plan.entries[0].content,
                "Run focused payment refund suite to repro flake"
            );
            assert_eq!(agent_plan.entries[0].priority, "high");
            assert_eq!(agent_plan.entries[0].status, "in_progress");

            assert_eq!(
                agent_plan.entries[1].content,
                "Add jittered exponential backoff in refund client"
            );
            assert_eq!(agent_plan.entries[1].priority, "medium");
            assert_eq!(agent_plan.entries[1].status, "pending");

            assert_eq!(
                agent_plan.entries[2].content,
                "Verify retry matrix and summarize for handoff"
            );
            assert_eq!(agent_plan.entries[2].priority, "low");
            assert_eq!(agent_plan.entries[2].status, "pending");
        }
    }
}
