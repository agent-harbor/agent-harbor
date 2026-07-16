// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-Agent and Human Messaging (Session-Sharing **M3**) scenario-format
//! parsing: the `agentMessageSend` and `humanReply` timeline events. These parse
//! tests pin the wire surface the E2E harness drives through the real
//! cross-agent delivery + Notification-Routing path.
//!
//! @tag session-sharing
//! @tag scenario-format
//! @spec specs/Public/Scenario-Format.md

use ah_scenario_format::{Scenario, TimelineEvent};

const SCENARIO: &str = r#"
name: cross-agent-messaging
participants:
  - id: impl
    kind: agent
    displayName: Implementation Agent
  - id: windows-builder
    kind: agent
    responsibility: "os=windows"
  - id: dana
    kind: human
    orgRole: sre
timeline:
  - agentMessageSend:
      as: impl
      to: "os=windows"
      input: "run the Windows test suite and return the output"
      await: true
      category: build.run
      id: msg-1
  - agentMessageSend:
      as: impl
      to: "role:sre"
      input: "the deploy is failing, please advise"
      advisory: true
      id: msg-2
  - humanReply:
      as: dana
      replyTo: msg-2
      input: "restart the pod, then retry"
"#;

#[test]
fn parses_agent_message_send_and_human_reply() {
    let scenario: Scenario = serde_yaml::from_str(SCENARIO).expect("scenario parses");
    assert_eq!(scenario.participants.len(), 3);

    let mut sends = Vec::new();
    let mut replies = Vec::new();
    for tagged in &scenario.timeline {
        match &tagged.event {
            TimelineEvent::AgentMessageSend { agent_message_send } => {
                sends.push(agent_message_send.clone());
            }
            TimelineEvent::HumanReply { human_reply } => replies.push(human_reply.clone()),
            _ => {}
        }
    }

    assert_eq!(sends.len(), 2, "two agentMessageSend events");
    let first = &sends[0];
    assert_eq!(first.as_actor.as_deref(), Some("impl"));
    assert_eq!(first.to, "os=windows");
    assert!(first.await_reply, "`await: true` parsed");
    assert_eq!(first.category.as_deref(), Some("build.run"));
    assert!(!first.advisory);
    assert_eq!(first.id.as_deref(), Some("msg-1"));

    let second = &sends[1];
    assert_eq!(second.to, "role:sre");
    assert!(second.advisory, "`advisory: true` parsed");
    assert!(!second.await_reply);

    assert_eq!(replies.len(), 1, "one humanReply event");
    let reply = &replies[0];
    assert_eq!(reply.as_actor.as_deref(), Some("dana"));
    assert_eq!(reply.reply_to, "msg-2");
    assert_eq!(reply.input, "restart the pod, then retry");
}
