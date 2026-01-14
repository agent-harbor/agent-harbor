use ah_acp_bridge::{acp_message_to_task_events, AcpMessage};
use agent_client_protocol::{ContentBlock, SessionId, SessionNotification, SessionUpdate, TextContent};
use ah_core::task_manager::TaskEvent;
use ah_domain_types::task::LogLevel;

#[test]
fn test_translate_thought_chunk() {
    let notification = SessionNotification {
        session_id: SessionId("sess-123".into()),
        update: SessionUpdate::AgentThoughtChunk {
            content: ContentBlock::Text(TextContent {
                text: "Analyzing the problem...".to_string(),
                annotations: None,
                meta: None,
            }),
        },
        meta: None,
    };

    let msg = AcpMessage::SessionUpdate(notification);
    let events = acp_message_to_task_events(&msg);

    assert_eq!(events.len(), 1);
    match &events[0] {
        TaskEvent::Thought { thought, reasoning, .. } => {
            assert_eq!(thought, "Analyzing the problem...");
            assert_eq!(reasoning, &None);
        }
        _ => panic!("Expected Thought event, got {:?}", events[0]),
    }
}

#[test]
fn test_translate_message_chunk() {
    let notification = SessionNotification {
        session_id: SessionId("sess-123".into()),
        update: SessionUpdate::AgentMessageChunk {
            content: ContentBlock::Text(TextContent {
                text: "Processing your request...".to_string(),
                annotations: None,
                meta: None,
            }),
        },
        meta: None,
    };

    let msg = AcpMessage::SessionUpdate(notification);
    let events = acp_message_to_task_events(&msg);

    assert_eq!(events.len(), 1);
    match &events[0] {
        TaskEvent::Log { level, message, .. } => {
            assert_eq!(level, &LogLevel::Info);
            assert_eq!(message, "Processing your request...");
        }
        _ => panic!("Expected Log event, got {:?}", events[0]),
    }
}
