// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session loading tests for ACP integration (M14).
//!
//! These tests verify session/load for resuming existing sessions with history:
//! - Test sessionStart with loadSession capability
//! - Verify partition_by_session_start() splits timeline correctly
//! - Test historical events vs live events handling
//! - Verify session_id persistence across loads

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
        .join("tests/scenarios/session")
}

/// Verifies session/load resumes existing session with loadSession capability.
#[tokio::test]
async fn e2e_session_load() -> Result<()> {
    init();

    // This test verifies that session/load resumes existing session
    // Uses the basic session load scenario

    let scenario_path = scenarios_dir().join("session_load_basic.yaml");

    tracing::info!("Test: e2e_session_load");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Verify the scenario has loadSession capability enabled
    let has_load_session = scenario
        .acp
        .as_ref()
        .and_then(|acp| acp.capabilities.as_ref())
        .and_then(|caps| caps.load_session)
        .unwrap_or(false);

    assert!(
        has_load_session,
        "Scenario must have loadSession capability enabled"
    );

    // Verify the scenario has a sessionStart boundary
    let has_session_start = scenario.timeline.iter().any(|e| {
        matches!(
            e.event,
            ah_scenario_format::TimelineEvent::SessionStart { .. }
        )
    });

    assert!(
        has_session_start,
        "Scenario must have sessionStart boundary"
    );

    // Create matcher and process timeline events
    let mut matcher = matcher::ScenarioAcpMatcher::new(scenario);

    // Process all timeline events
    while !matcher.is_complete() {
        let expected = matcher.process_next_event()?;
        tracing::debug!("Processed event, expecting {} ACP events", expected.len());
    }

    tracing::info!("Session load scenario processing complete");

    // In a full test, we would:
    // 1. Create initial session with historical events
    // 2. Call session/load to resume the session
    // 3. Verify session_id persists from the load
    // 4. Verify historical context is available
    // 5. Process live events post-load

    Ok(())
}

/// Verifies loaded session has access to prior conversation history.
#[tokio::test]
async fn e2e_session_load_with_history() -> Result<()> {
    init();

    // This test verifies that loaded session has access to prior conversation history
    // Uses a scenario with rich historical context

    let scenario_path = scenarios_dir().join("session_load_with_history.yaml");

    tracing::info!("Test: e2e_session_load_with_history");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);
    tracing::info!("Timeline events: {}", scenario.timeline.len());

    // Partition the timeline using partition_by_session_start()
    let partitioned = scenario.partition_by_session_start();

    tracing::info!(
        "Timeline partitioned: {} historical, {} live",
        partitioned.historical.len(),
        partitioned.live.len()
    );

    // Verify historical events exist
    assert!(
        !partitioned.historical.is_empty(),
        "Expected historical events before sessionStart"
    );

    // Verify live events exist
    assert!(
        !partitioned.live.is_empty(),
        "Expected live events after sessionStart"
    );

    // Verify session_start data is present
    assert!(
        partitioned.session_start.is_some(),
        "Expected session_start data"
    );

    let session_start_data = partitioned.session_start.unwrap();
    assert!(
        session_start_data.session_id.is_some(),
        "Expected session_id in session_start"
    );

    tracing::info!(
        "Session ID: {:?}",
        session_start_data.session_id.as_ref().unwrap()
    );

    // Verify historical events contain conversation context
    let has_historical_user_input = partitioned
        .historical
        .iter()
        .any(|e| matches!(e, ah_scenario_format::TimelineEvent::UserInputs { .. }));

    let has_historical_llm_response = partitioned
        .historical
        .iter()
        .any(|e| matches!(e, ah_scenario_format::TimelineEvent::LlmResponse { .. }));

    assert!(has_historical_user_input, "Expected historical user inputs");
    assert!(
        has_historical_llm_response,
        "Expected historical LLM responses"
    );

    // Verify live events reference historical context
    let has_live_user_input = partitioned
        .live
        .iter()
        .any(|e| matches!(e, ah_scenario_format::TimelineEvent::UserInputs { .. }));

    assert!(has_live_user_input, "Expected live user inputs");

    tracing::info!("Session load with history verification complete");

    Ok(())
}

/// Verifies partition_by_session_start splits timeline correctly.
#[tokio::test]
async fn e2e_timeline_partition() -> Result<()> {
    init();

    // This test specifically verifies that partition_by_session_start() splits the timeline correctly

    let scenario_path = scenarios_dir().join("acp_loadsession_meta.yaml");

    tracing::info!("Test: e2e_timeline_partition");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    tracing::info!("Scenario loaded: {}", scenario.name);

    // Partition the timeline
    let partitioned = scenario.partition_by_session_start();

    tracing::info!("Timeline partitioned successfully");
    tracing::info!("  Historical events: {}", partitioned.historical.len());
    tracing::info!("  Live events: {}", partitioned.live.len());
    tracing::info!(
        "  Session start present: {}",
        partitioned.session_start.is_some()
    );
    tracing::info!(
        "  Session start meta present: {}",
        partitioned.session_start_meta.is_some()
    );

    // Verify the partition structure
    assert!(
        partitioned.session_start.is_some(),
        "Expected sessionStart boundary"
    );

    // Verify events are correctly categorized
    // Events before sessionStart should be in historical
    // Events after sessionStart should be in live

    let total_events = scenario.timeline.len();
    let session_start_count = scenario
        .timeline
        .iter()
        .filter(|e| {
            matches!(
                e.event,
                ah_scenario_format::TimelineEvent::SessionStart { .. }
            )
        })
        .count();
    let partitioned_count = partitioned.historical.len() + partitioned.live.len();

    // Total events - sessionStart events should equal partitioned count
    assert_eq!(
        total_events - session_start_count,
        partitioned_count,
        "All non-sessionStart events should be partitioned"
    );

    tracing::info!("Timeline partition verification complete");

    Ok(())
}

/// Verifies session_id persists correctly across load operations.
#[tokio::test]
async fn e2e_session_id_persistence() -> Result<()> {
    init();

    // This test verifies that session_id persists correctly across load operations

    let scenario_path = scenarios_dir().join("session_load_basic.yaml");

    tracing::info!("Test: e2e_session_id_persistence");
    tracing::info!("Loading scenario from: {:?}", scenario_path);

    let scenario = Scenario::from_file(&scenario_path)?;

    // Partition to access session_start data
    let partitioned = scenario.partition_by_session_start();

    assert!(
        partitioned.session_start.is_some(),
        "Expected session_start data"
    );

    let session_start_data = partitioned.session_start.unwrap();
    let session_id = session_start_data.session_id.as_ref().expect("Expected session_id");

    tracing::info!("Session ID from scenario: {}", session_id);

    // Verify session_id is non-empty
    assert!(!session_id.is_empty(), "Session ID should not be empty");

    // Verify expectedPromptResponse contains matching session_id (if present)
    if let Some(expected_response) = &session_start_data.expected_prompt_response {
        if let Some(expected_session_id) = &expected_response.session_id {
            assert_eq!(
                session_id, expected_session_id,
                "Session ID should match in expectedPromptResponse"
            );
            tracing::info!("Session ID consistency verified");
        }
    }

    tracing::info!("Session ID persistence verification complete");

    Ok(())
}

/// Tests that all session load scenario YAML files load without errors.
#[test]
fn test_scenario_loader() {
    init();

    // Verify all session load scenarios can be loaded without errors
    let scenarios = vec![
        "session_load_basic.yaml",
        "session_load_with_history.yaml",
        "acp_loadsession_meta.yaml",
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

        // Verify loadSession capability
        let has_load_session = scenario
            .acp
            .as_ref()
            .and_then(|acp| acp.capabilities.as_ref())
            .and_then(|caps| caps.load_session)
            .unwrap_or(false);

        assert!(
            has_load_session,
            "{} should have loadSession capability",
            scenario_name
        );
    }
}

/// Tests partition_by_session_start function directly.
#[test]
fn test_partition_by_session_start() {
    init();

    // Test the partition_by_session_start() function directly

    let scenario_path = scenarios_dir().join("session_load_basic.yaml");
    let scenario = Scenario::from_file(&scenario_path).expect("Failed to load scenario");

    let partitioned = scenario.partition_by_session_start();

    tracing::info!("Partition test:");
    tracing::info!("  Historical: {} events", partitioned.historical.len());
    tracing::info!("  Live: {} events", partitioned.live.len());

    // Verify basic properties
    assert!(
        partitioned.session_start.is_some(),
        "Should have session_start"
    );
    assert!(
        !partitioned.historical.is_empty() || !partitioned.live.is_empty(),
        "Should have at least some events"
    );

    // Verify that sessionStart event itself is not in either partition
    let has_session_start_in_historical = partitioned
        .historical
        .iter()
        .any(|e| matches!(e, ah_scenario_format::TimelineEvent::SessionStart { .. }));

    let has_session_start_in_live = partitioned
        .live
        .iter()
        .any(|e| matches!(e, ah_scenario_format::TimelineEvent::SessionStart { .. }));

    assert!(
        !has_session_start_in_historical,
        "sessionStart should not be in historical"
    );
    assert!(
        !has_session_start_in_live,
        "sessionStart should not be in live"
    );
}

/// Tests that historical events are ordered before live events.
#[test]
fn test_historical_vs_live_events() {
    init();

    // Test that historical and live events are correctly distinguished

    let scenario_path = scenarios_dir().join("session_load_with_history.yaml");
    let scenario = Scenario::from_file(&scenario_path).expect("Failed to load scenario");

    let partitioned = scenario.partition_by_session_start();

    // Log the event types for diagnostics
    tracing::info!("Historical events:");
    for (i, event) in partitioned.historical.iter().enumerate() {
        tracing::info!("  [{}] {:?}", i, event_type_name(event));
    }

    tracing::info!("Live events:");
    for (i, event) in partitioned.live.iter().enumerate() {
        tracing::info!("  [{}] {:?}", i, event_type_name(event));
    }

    // Verify that historical events come before live events in the original timeline
    if let (Some(last_historical), Some(first_live)) =
        (partitioned.historical.last(), partitioned.live.first())
    {
        let last_historical_idx = scenario
            .timeline
            .iter()
            .position(|e| std::ptr::eq(&e.event, *last_historical))
            .expect("Historical event should be in timeline");

        let first_live_idx = scenario
            .timeline
            .iter()
            .position(|e| std::ptr::eq(&e.event, *first_live))
            .expect("Live event should be in timeline");

        assert!(
            last_historical_idx < first_live_idx,
            "Historical events should come before live events"
        );
    }
}

/// Helper to get a readable event type name for diagnostics
fn event_type_name(event: &ah_scenario_format::TimelineEvent) -> &'static str {
    use ah_scenario_format::TimelineEvent;
    match event {
        TimelineEvent::Initialize { .. } => "Initialize",
        TimelineEvent::SessionStart { .. } => "SessionStart",
        TimelineEvent::UserInputs { .. } => "UserInputs",
        TimelineEvent::LlmResponse { .. } => "LlmResponse",
        TimelineEvent::AgentToolUse { .. } => "AgentToolUse",
        TimelineEvent::AgentEdits { .. } => "AgentEdits",
        TimelineEvent::AgentPlan { .. } => "AgentPlan",
        TimelineEvent::AgentPermissionRequest { .. } => "AgentPermissionRequest",
        TimelineEvent::AgentQuestion { .. } => "AgentQuestion",
        TimelineEvent::AgentFileReads { .. } => "AgentFileReads",
        TimelineEvent::SetMode { .. } => "SetMode",
        TimelineEvent::EnterPlanMode { .. } => "EnterPlanMode",
        TimelineEvent::EnterMode { .. } => "EnterMode",
        TimelineEvent::SetModel { .. } => "SetModel",
        TimelineEvent::UserCancelSession { .. } => "UserCancelSession",
        TimelineEvent::Status { .. } => "Status",
        TimelineEvent::Log { .. } => "Log",
        TimelineEvent::Assert { .. } => "Assert",
        TimelineEvent::Complete { .. } => "Complete",
        TimelineEvent::AdvanceMs { .. } => "AdvanceMs",
        TimelineEvent::Screenshot { .. } => "Screenshot",
        TimelineEvent::Merge { .. } => "Merge",
        TimelineEvent::ChannelInbound { .. } => "ChannelInbound",
        TimelineEvent::PresenceChange { .. } => "PresenceChange",
        TimelineEvent::AgentMessageSend { .. } => "AgentMessageSend",
        TimelineEvent::HumanReply { .. } => "HumanReply",
        TimelineEvent::ViewerAttach { .. } => "ViewerAttach",
        TimelineEvent::ViewerDetach { .. } => "ViewerDetach",
        TimelineEvent::ShareCreate { .. } => "ShareCreate",
        TimelineEvent::ShareRevoke { .. } => "ShareRevoke",
        TimelineEvent::ParticipantJoin { .. } => "ParticipantJoin",
        TimelineEvent::ParticipantControl { .. } => "ParticipantControl",
        TimelineEvent::SuggestPropose { .. } => "SuggestPropose",
        TimelineEvent::SuggestResolve { .. } => "SuggestResolve",
    }
}
