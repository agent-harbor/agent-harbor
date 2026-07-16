// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified test orchestrator: coordinates multi-role scenario execution
//! with channel routing and presence tracking.

use crate::channel_harness::ChannelTestHarness;
use crate::presence_tracker::PresenceTracker;
use ah_core::communication::AgentStatusEvent;
use ah_core::status_reporter::StatusReporter;
use ah_scenario_format::{ChannelInboundData, Scenario, TimelineEvent};

/// Result of processing the unified scenario timeline.
pub struct TimelineExecutionResult {
    /// Inbound messages that were injected.
    pub inbound_messages: Vec<ChannelInboundData>,
    /// Presence changes that were applied.
    pub presence_changes: Vec<String>,
    /// Channel outbound assertions that were verified.
    pub outbound_assertions_verified: usize,
    /// Role events that were encountered (role, event_type).
    pub role_events: Vec<(String, String)>,
}

/// Process a scenario timeline, executing channel events and collecting role events.
///
/// This is the core of the unified E2E test. It walks the timeline top-to-bottom,
/// processing:
/// - `channelInbound` events -> inject into channel harness
/// - `presenceChange` events -> update presence tracker
/// - `assert` events with `channel_outbound` -> verify against wiremock
/// - Role-tagged events -> collect for proxy/agent processing
///
/// Status events are routed through the currently-active channel as determined
/// by the presence tracker — this simulates how the real Manager Agent routes
/// notifications to whichever channel the user is currently on.
pub async fn process_timeline(
    scenario: &Scenario,
    harness: &ChannelTestHarness,
    tracker: &PresenceTracker,
) -> TimelineExecutionResult {
    let mut result = TimelineExecutionResult {
        inbound_messages: Vec::new(),
        presence_changes: Vec::new(),
        outbound_assertions_verified: 0,
        role_events: Vec::new(),
    };

    for tagged in &scenario.timeline {
        match &tagged.event {
            TimelineEvent::ChannelInbound { channel_inbound } => {
                let _inbound = harness.inject_inbound(channel_inbound);
                tracing::info!(
                    channel = %channel_inbound.channel,
                    content = %channel_inbound.content,
                    "Injected inbound channel message"
                );
                result.inbound_messages.push(channel_inbound.clone());

                // Simulate: Manager Agent receives the task and emits a status
                // event routed to the user's currently-active channel.
                let truncated = &channel_inbound.content[..50.min(channel_inbound.content.len())];
                let status = AgentStatusEvent::Working {
                    task_id: "unified-e2e-task".to_string(),
                    detail: format!("Processing: {truncated}"),
                };
                report_to_active_channel(harness, tracker, &status);
            }

            TimelineEvent::PresenceChange { presence_change } => {
                tracker.switch_to(&presence_change.active_channel);
                result.presence_changes.push(presence_change.active_channel.clone());
                tracing::info!(
                    active_channel = %presence_change.active_channel,
                    "User presence changed"
                );
            }

            TimelineEvent::Assert { assert } => {
                if let Some(ref outbound) = assert.channel_outbound {
                    harness.assert_channel_outbound(outbound).await;
                    result.outbound_assertions_verified += 1;
                }
                // Other assertion types (fs, text, json, git) would be handled
                // here in a full E2E run.
            }

            _ => {
                // Role-tagged events (llmResponse, agentToolUse, complete, etc.)
                if let Some(ref role) = tagged.role {
                    let event_type = describe_event(&tagged.event);
                    result.role_events.push((role.clone(), event_type.clone()));

                    // For completion events, emit a status update routed to the
                    // user's currently-active channel.
                    if let TimelineEvent::Complete { .. } = &tagged.event {
                        let status = AgentStatusEvent::Completed {
                            task_id: "unified-e2e-task".to_string(),
                            summary: format!("Role {role} completed"),
                        };
                        report_to_active_channel(harness, tracker, &status);
                    }

                    tracing::debug!(
                        role = %role,
                        event_type = %event_type,
                        "Collected role event"
                    );
                }
            }
        }
    }

    result
}

/// Route a status event to the user's currently-active channel.
///
/// Creates a single-channel `StatusReporter` targeting just the channel
/// indicated by the `PresenceTracker`, so the message goes to the correct
/// mock server (slack or telegram).
fn report_to_active_channel(
    harness: &ChannelTestHarness,
    tracker: &PresenceTracker,
    event: &AgentStatusEvent,
) {
    let active = tracker.active_channel();
    let router = harness.router_for_channel(&active);
    let reporter = StatusReporter::with_router(router);
    reporter.report(event);
}

fn describe_event(event: &TimelineEvent) -> String {
    match event {
        TimelineEvent::LlmResponse { .. } => "llmResponse".to_string(),
        TimelineEvent::AgentToolUse { .. } => "agentToolUse".to_string(),
        TimelineEvent::Complete { .. } => "complete".to_string(),
        TimelineEvent::UserInputs { .. } => "userInputs".to_string(),
        TimelineEvent::Assert { .. } => "assert".to_string(),
        TimelineEvent::ChannelInbound { .. } => "channelInbound".to_string(),
        TimelineEvent::PresenceChange { .. } => "presenceChange".to_string(),
        TimelineEvent::AgentEdits { .. } => "agentEdits".to_string(),
        TimelineEvent::Initialize { .. } => "initialize".to_string(),
        TimelineEvent::SessionStart { .. } => "sessionStart".to_string(),
        TimelineEvent::AgentPlan { .. } => "agentPlan".to_string(),
        TimelineEvent::SetMode { .. } => "setMode".to_string(),
        TimelineEvent::EnterPlanMode { .. } => "enterPlanMode".to_string(),
        TimelineEvent::EnterMode { .. } => "enterMode".to_string(),
        TimelineEvent::SetModel { .. } => "setModel".to_string(),
        TimelineEvent::UserCancelSession { .. } => "userCancelSession".to_string(),
        TimelineEvent::AgentFileReads { .. } => "agentFileReads".to_string(),
        TimelineEvent::AgentPermissionRequest { .. } => "agentPermissionRequest".to_string(),
        TimelineEvent::Status { .. } => "status".to_string(),
        TimelineEvent::Log { .. } => "log".to_string(),
        TimelineEvent::AdvanceMs { .. } => "advanceMs".to_string(),
        TimelineEvent::Screenshot { .. } => "screenshot".to_string(),
        TimelineEvent::Merge { .. } => "merge".to_string(),
        TimelineEvent::AgentQuestion { .. } => "agentQuestion".to_string(),
        TimelineEvent::AgentMessageSend { .. } => "agentMessageSend".to_string(),
        TimelineEvent::HumanReply { .. } => "humanReply".to_string(),
        TimelineEvent::ViewerAttach { .. } => "viewerAttach".to_string(),
        TimelineEvent::ViewerDetach { .. } => "viewerDetach".to_string(),
        TimelineEvent::ShareCreate { .. } => "shareCreate".to_string(),
        TimelineEvent::ShareRevoke { .. } => "shareRevoke".to_string(),
        TimelineEvent::ParticipantJoin { .. } => "participantJoin".to_string(),
        TimelineEvent::ParticipantControl { .. } => "participantControl".to_string(),
        TimelineEvent::SuggestPropose { .. } => "suggestPropose".to_string(),
        TimelineEvent::SuggestResolve { .. } => "suggestResolve".to_string(),
    }
}
