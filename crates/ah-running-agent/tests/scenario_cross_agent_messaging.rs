// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-Agent and Human Messaging (Session-Sharing **M3**) end-to-end scenario
//! verification: `e2e_scenario_agent_messages_resource_agent_and_gets_reply`.
//!
//! A scenario declaring a resource agent (`os=windows`) is parsed by the real
//! `ah-scenario-format` library and driven through the real cross-agent path:
//! the requester's `agentMessageSend to: os=windows --await` is resolved through
//! the recipient `Directory`, gated by `evaluate_message_policy`, delivered to
//! the resource agent via `Session::deliver_as` (attributed the agent message tag (`[agent message from … via Agent Harbor, not typed by the operator]`)),
//! and the peer's reply returns to the *parked* requester attributed. Only the
//! agent processes are mocked; resolution, policy, attributed delivery, and the
//! park/resume all run for real.
//!
//! @tag session-sharing
//! @tag cross-agent-messaging
//! @tag e2e
//! @spec specs/Cross-Agent-Messaging.md
//! @spec specs/Scenario-Format.md

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_rest_api_contract::cross_agent_messaging::{
    AutonomyLevel, CapabilityAgent, Directory, MessagePolicyInput, PolicyDecision, RecipientClass,
    ResolvedTarget, evaluate_message_policy, parse_recipient,
};
use ah_rest_api_contract::{ParticipantKind, ParticipantTrust, SessionEvent, SessionRoster};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{
    AgentInput, CrossAgentReply, ReplyOutcome, RunningAgent, RunningAgentResult, Session,
    SessionInbox, SessionLifecycleSink, SessionLiveness, SessionResumer, SharedRunningAgent,
    deliver_to_agent, park_and_await_reply,
};
use ah_scenario_format::{Scenario, TimelineEvent};
use async_trait::async_trait;
use tokio::sync::oneshot;

const SCENARIO: &str = r#"
name: agent-messages-resource-agent
participants:
  - id: impl
    kind: agent
    displayName: Implementation Agent
  - id: windows-builder
    kind: agent
    displayName: Windows Builder
    responsibility: "os=windows"
timeline:
  - agentMessageSend:
      as: impl
      to: "os=windows"
      input: "run the Windows test suite and return the output"
      await: true
      id: build-req
  - agentMessageSend:
      as: windows-builder
      to: "id:impl"
      input: "all 42 Windows tests passed"
      id: build-reply
"#;

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<SessionEvent>>,
}
impl RecordingSink {
    fn events(&self) -> Vec<SessionEvent> {
        self.events.lock().unwrap().clone()
    }
}
impl SessionLifecycleSink for RecordingSink {
    fn record_event(&self, _session_id: &str, event: SessionEvent) {
        self.events.lock().unwrap().push(event);
    }
    fn persist_status(&self, _session_id: &str, _status: ah_rest_api_contract::SessionStatus) {}
}

#[derive(Default)]
struct RecordingInbox {
    messages: Mutex<Vec<(String, String)>>,
}
impl RecordingInbox {
    fn messages_for(&self, session_id: &str) -> Vec<String> {
        self.messages
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| id == session_id)
            .map(|(_, m)| m.clone())
            .collect()
    }
}
#[async_trait]
impl SessionInbox for RecordingInbox {
    async fn enqueue(
        &self,
        session_id: &str,
        message: &str,
    ) -> RunningAgentResult<Option<SessionLiveness>> {
        self.messages
            .lock()
            .unwrap()
            .push((session_id.to_string(), message.to_string()));
        Ok(None)
    }
}

struct DrainingResumer {
    inbox: Arc<RecordingInbox>,
    produced: Mutex<Vec<Arc<MockRunningAgent>>>,
}
impl DrainingResumer {
    fn new(inbox: Arc<RecordingInbox>) -> Self {
        Self {
            inbox,
            produced: Mutex::new(Vec::new()),
        }
    }
    fn last_produced(&self) -> Arc<MockRunningAgent> {
        self.produced
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("a process was materialized")
    }
}
#[async_trait]
impl SessionResumer for DrainingResumer {
    async fn resume(&self, session_id: &str) -> RunningAgentResult<SharedRunningAgent> {
        let agent = Arc::new(MockRunningAgent::new(session_id, vec![]));
        for message in self.inbox.messages_for(session_id) {
            agent.send_input(AgentInput::Prompt(message)).await?;
        }
        self.produced.lock().unwrap().push(agent.clone());
        Ok(agent as SharedRunningAgent)
    }
}

fn os_windows_feature() -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new("os.windows").unwrap(),
        version: "1.0.0".to_string(),
        attributes: BTreeMap::new(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

fn prompt_texts(inputs: &[AgentInput]) -> Vec<String> {
    inputs
        .iter()
        .filter_map(|i| match i {
            AgentInput::Prompt(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn e2e_scenario_agent_messages_resource_agent_and_gets_reply() {
    let scenario: Scenario = serde_yaml::from_str(SCENARIO).expect("scenario parses");

    // Build the recipient DIRECTORY from the declared participants: the
    // windows-builder advertises the `os.windows` capability (exactly the
    // executor capability-advertisement vocabulary).
    let directory = Directory {
        capability_agents: vec![CapabilityAgent {
            session_id: "windows-builder".to_string(),
            display_name: "Windows Builder".to_string(),
            features: vec![os_windows_feature()],
            reachable: true,
        }],
        ..Directory::default()
    };

    // Split the timeline into the outbound send and the peer reply.
    let mut send = None;
    let mut reply = None;
    for tagged in &scenario.timeline {
        if let TimelineEvent::AgentMessageSend { agent_message_send } = &tagged.event {
            match agent_message_send.id.as_deref() {
                Some("build-req") => send = Some(agent_message_send.clone()),
                Some("build-reply") => reply = Some(agent_message_send.clone()),
                _ => {}
            }
        }
    }
    let send = send.expect("the outbound agentMessageSend");
    let reply = reply.expect("the peer reply agentMessageSend");
    assert!(send.await_reply, "the send awaits a reply");

    // Resolve `to: os=windows` through the directory.
    let descriptor = parse_recipient(&send.to).expect("recipient parses");
    let resolved = directory.resolve(&descriptor);
    assert_eq!(resolved.len(), 1, "os=windows resolves to the one builder");
    let recipient = &resolved[0];
    let recipient_session = match &recipient.target {
        ResolvedTarget::AgentSession { session_id, .. } => session_id.clone(),
        other => panic!("expected an agent session, got {other:?}"),
    };
    assert_eq!(recipient_session, "windows-builder");

    // Policy: a resource agent, no request category → deliver Trusted.
    let decision = evaluate_message_policy(&MessagePolicyInput {
        category: send.category.clone(),
        granted_categories: vec![],
        recipient_class: RecipientClass::ResourceAgent,
        advisory: send.advisory,
        budget_remaining: 8,
        fanout: 0,
        max_fanout: 4,
        cross_trust_boundary: false,
    });
    let trust = match decision {
        PolicyDecision::Deliver { trust } => trust,
        other => panic!("expected Deliver, got {other:?}"),
    };
    assert_eq!(trust, ParticipantTrust::Trusted);

    // Deliver to the resource agent, attributed the agent message tag (`[agent message from … via Agent Harbor, not typed by the operator]`).
    let builder_agent = Arc::new(MockRunningAgent::new("windows-builder", vec![]));
    let builder_sink = Arc::new(RecordingSink::default());
    let mut builder = Session::live(
        "windows-builder",
        builder_agent.clone() as SharedRunningAgent,
    );
    builder.set_lifecycle_sink(builder_sink.clone());
    deliver_to_agent(
        &mut builder,
        "impl",
        "Implementation Agent",
        trust,
        &send.input,
    )
    .await
    .expect("delivery to the resource agent");
    let builder_received = prompt_texts(&builder_agent.recorded_inputs().await);
    assert!(
        builder_received[0].contains("[agent message from Implementation Agent (host not reported) via Agent Harbor, not typed by the operator]")
            && builder_received[0].contains("run the Windows test suite"),
        "resource agent received the attributed request: {:?}",
        builder_received
    );

    // The requester parks awaiting the reply; the peer's reply resumes it.
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let requester_sink = Arc::new(RecordingSink::default());
    let mut requester = Session::dormant("impl");
    requester.set_inbox(inbox.clone());
    requester.set_resumer(resumer.clone());
    requester.set_lifecycle_sink(requester_sink.clone());

    let (tx, rx) = oneshot::channel::<CrossAgentReply>();
    tx.send(CrossAgentReply {
        from_display: "Windows Builder".to_string(),
        from_session: Some(reply.as_actor.clone().unwrap_or_else(|| "windows-builder".to_string())),
        from_user: None,
        channel: None,
        trust: ParticipantTrust::Trusted,
        body: reply.input.clone(),
    })
    .unwrap();

    let outcome = park_and_await_reply(
        &mut requester,
        "build-req",
        Duration::from_secs(5),
        AutonomyLevel::Medium,
        rx,
    )
    .await
    .expect("await resolves");
    assert_eq!(
        outcome,
        ReplyOutcome::Replied {
            body: "all 42 Windows tests passed".to_string()
        }
    );

    // The reply returned to the requester attributed as a peer agent.
    let resumed = resumer.last_produced();
    let requester_received = prompt_texts(&resumed.recorded_inputs().await);
    assert!(
        requester_received.iter().any(|m| m.contains("[agent message from Windows Builder (host not reported) via Agent Harbor, not typed by the operator]")
            && m.contains("all 42 Windows tests passed")),
        "requester received the attributed reply: {requester_received:?}"
    );

    // Both sides recorded the exchange (roster reconstruction from the streams).
    let builder_roster = SessionRoster::from_events(&builder_sink.events());
    assert_eq!(
        builder_roster
            .get("impl")
            .expect("requester on builder roster")
            .participant
            .kind,
        ParticipantKind::PeerAgent
    );
    let requester_roster = SessionRoster::from_events(&requester_sink.events());
    assert!(
        requester_roster
            .participants
            .iter()
            .any(|p| p.participant.kind == ParticipantKind::PeerAgent),
        "the builder appears on the requester roster as a peer agent"
    );
}
