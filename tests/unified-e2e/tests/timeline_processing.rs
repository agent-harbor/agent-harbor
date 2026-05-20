// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test: processes a multi-role scenario timeline with channel routing.

use ah_scenario_format::Scenario;
use unified_e2e::channel_harness::ChannelTestHarness;
use unified_e2e::orchestrator::process_timeline;
use unified_e2e::presence_tracker::PresenceTracker;
use unified_e2e::scenario_fixture::{MULTI_PHASE_LOOP_SCENARIO, UNIFIED_SCENARIO};

#[tokio::test(flavor = "multi_thread")]
async fn test_unified_timeline_processing() {
    let _ = tracing_subscriber::fmt::try_init();

    // Parse scenario
    let scenario: Scenario =
        serde_yaml::from_str(UNIFIED_SCENARIO).expect("Failed to parse unified scenario");

    // Verify scenario structure
    assert!(
        !scenario.timeline.is_empty(),
        "Timeline should not be empty"
    );
    assert!(
        scenario.server.as_ref().unwrap().roles.is_some(),
        "Should have roles config"
    );

    // Set up channel infrastructure
    let harness = ChannelTestHarness::start().await;
    let tracker = PresenceTracker::new("slack");

    // Process the timeline — the orchestrator routes status events to the
    // active channel internally via the presence tracker.
    let result = process_timeline(&scenario, &harness, &tracker).await;

    // --- Verify: inbound messages were injected ---
    assert_eq!(
        result.inbound_messages.len(),
        1,
        "Should have exactly 1 inbound message"
    );
    assert_eq!(result.inbound_messages[0].channel, "slack");
    assert!(
        result.inbound_messages[0].content.contains("greet()"),
        "Inbound content should mention greet()"
    );
    assert_eq!(
        result.inbound_messages[0].sender.as_deref(),
        Some("U12345"),
        "Sender should be U12345"
    );

    // --- Verify: presence changes were applied ---
    assert_eq!(
        result.presence_changes.len(),
        1,
        "Should have exactly 1 presence change"
    );
    assert_eq!(
        result.presence_changes[0], "telegram",
        "Presence should have switched to telegram"
    );
    assert_eq!(
        tracker.active_channel(),
        "telegram",
        "Tracker should reflect telegram as active"
    );

    // --- Verify: role events were collected in order ---
    assert!(!result.role_events.is_empty(), "Should have role events");

    // Manager agent events: llmResponse, complete
    let manager_events: Vec<_> =
        result.role_events.iter().filter(|(role, _)| role == "manager_agent").collect();
    assert_eq!(
        manager_events.len(),
        2,
        "Manager should have exactly 2 events (llmResponse + complete), got: {manager_events:?}"
    );
    assert_eq!(manager_events[0].1, "llmResponse");
    assert_eq!(manager_events[1].1, "complete");

    // Implementation events: llmResponse, agentToolUse, llmResponse, complete
    let impl_events: Vec<_> =
        result.role_events.iter().filter(|(role, _)| role == "implementation").collect();
    assert_eq!(
        impl_events.len(),
        4,
        "Implementation should have exactly 4 events, got: {impl_events:?}"
    );
    assert_eq!(impl_events[0].1, "llmResponse");
    assert_eq!(impl_events[1].1, "agentToolUse");
    assert_eq!(impl_events[2].1, "llmResponse");
    assert_eq!(impl_events[3].1, "complete");

    // Verify ordering: all manager events before any implementation events
    let first_impl_idx = result
        .role_events
        .iter()
        .position(|(role, _)| role == "implementation")
        .unwrap();
    let last_mgr_idx = result
        .role_events
        .iter()
        .rposition(|(role, _)| role == "manager_agent")
        .unwrap();
    assert!(
        last_mgr_idx < first_impl_idx,
        "All manager events should precede implementation events: \
         last_mgr={last_mgr_idx}, first_impl={first_impl_idx}"
    );

    // --- Verify: channel outbound assertions passed ---
    // Two assert blocks in the scenario: one for slack, one for telegram.
    assert_eq!(
        result.outbound_assertions_verified, 2,
        "Should have verified 2 channel outbound assertions"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_scenario_roles_config_parsed() {
    let scenario: Scenario = serde_yaml::from_str(UNIFIED_SCENARIO)
        .expect("Failed to parse unified scenario for roles check");

    let server = scenario.server.as_ref().expect("server config should be present");
    let roles = server.roles.as_ref().expect("roles should be present");

    assert!(
        roles.contains_key("manager_agent"),
        "Should have manager_agent role"
    );
    assert!(
        roles.contains_key("implementation"),
        "Should have implementation role"
    );

    // Verify role configs have the correct API style
    // Note: matchHeader is no longer required — roles are identified by
    // API key pattern (test-key-<role>) or initial prompt content matching.
    let mgr = &roles["manager_agent"];
    assert_eq!(
        mgr.llm_api_style.as_deref(),
        Some("anthropic"),
        "manager_agent should use anthropic API style"
    );

    let imp = &roles["implementation"];
    assert_eq!(
        imp.llm_api_style.as_deref(),
        Some("anthropic"),
        "implementation should use anthropic API style"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_scenario_timeline_event_count() {
    let scenario: Scenario = serde_yaml::from_str(UNIFIED_SCENARIO)
        .expect("Failed to parse unified scenario for event count");

    // Count by type: 1 channelInbound + 2 manager role + 1 assert(slack)
    //   + 2 impl role + 1 presenceChange + 2 impl role + 1 assert(telegram)
    // Total tagged events = 10
    assert_eq!(
        scenario.timeline.len(),
        10,
        "Scenario should have exactly 10 timeline events, got {}",
        scenario.timeline.len()
    );

    // Verify channel inbound is first
    assert!(
        matches!(
            &scenario.timeline[0].event,
            ah_scenario_format::TimelineEvent::ChannelInbound { .. }
        ),
        "First event should be channelInbound"
    );

    // Count role-tagged vs harness events
    let role_count = scenario.timeline.iter().filter(|t| t.role.is_some()).count();
    let harness_count = scenario.timeline.iter().filter(|t| t.role.is_none()).count();
    assert_eq!(role_count, 6, "Should have 6 role-tagged events");
    assert_eq!(
        harness_count, 4,
        "Should have 4 harness events (1 inbound + 1 presence + 2 assert)"
    );
}

// ── Multi-phase loop scenario tests ──────────────────────────────────

#[test]
fn test_multi_phase_scenario_parses() {
    let scenario: Scenario = serde_yaml::from_str(MULTI_PHASE_LOOP_SCENARIO)
        .expect("Failed to parse multi-phase-loop scenario");

    // The scenario assigns each milestone its own deterministic mock role so
    // the loop driver cannot accidentally reuse stale responses across phases.
    let server = scenario.server.as_ref().expect("server config should be present");
    let roles = server.roles.as_ref().expect("roles should be present");

    let expected_roles = [
        "manager_agent",
        "implementation_m0",
        "implementation_m1",
        "coordinator_m0",
        "coordinator_m1",
        "reviewer_code_quality_m0",
        "reviewer_code_quality_m1",
        "supervisor_m0",
        "supervisor_m1",
    ];
    for role_name in &expected_roles {
        assert!(
            roles.contains_key(*role_name),
            "Missing role in server.roles: {role_name}"
        );
    }
    assert_eq!(
        roles.len(),
        expected_roles.len(),
        "Should have exactly one configured mock role per expected role"
    );

    // Every role should use anthropic API style
    for (name, cfg) in roles {
        assert_eq!(
            cfg.llm_api_style.as_deref(),
            Some("anthropic"),
            "Role {name} should use anthropic API style"
        );
    }

    // Timeline should have role-tagged events for every configured role.
    let role_tagged: std::collections::HashSet<&str> =
        scenario.timeline.iter().filter_map(|t| t.role.as_deref()).collect();
    for role_name in &expected_roles {
        assert!(
            role_tagged.contains(role_name),
            "Timeline missing events for role: {role_name}"
        );
    }

    // Each role must have at least one llmResponse event
    for role_name in &expected_roles {
        let has_llm = scenario.timeline.iter().any(|t| {
            t.role.as_deref() == Some(role_name)
                && matches!(
                    &t.event,
                    ah_scenario_format::TimelineEvent::LlmResponse { .. }
                )
        });
        assert!(
            has_llm,
            "Role {role_name} should have at least one llmResponse event"
        );
    }

    // Expect block should be present
    assert!(scenario.expect.is_some(), "expect block should be present");
}
