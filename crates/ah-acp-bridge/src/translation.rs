// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP message to SessionEvent translation layer.

use agent_client_protocol::{ContentBlock, SessionUpdate, StopReason, ToolCallStatus};
use ah_core::task_manager::SessionEvent;
use ah_domain_types::task::{LogLevel, TaskState, ToolStatus};
use chrono::Utc;
use tracing;

use crate::parsing::AcpMessage;
use crate::status_classifier;

pub fn acp_message_to_session_events(msg: &AcpMessage) -> Vec<SessionEvent> {
    match msg {
        AcpMessage::SessionUpdate(notification) => {
            let session_id = notification.session_id.0.to_string();
            let (kind, tool_id) = classify_session_update_for_timing(&notification.update);
            tracing::debug!(
                target: "ah_timing",
                stage = "acp_translate",
                session_id = %session_id,
                event_kind = kind,
                tool_execution_id = tool_id.as_deref().unwrap_or(""),
                "ACP session/update arrived at translation layer"
            );

            let mut events = translate_session_update(&notification.update);

            // Some providers carry idle/active status in the notification metadata
            // rather than (or in addition to) the typed SessionUpdate variant.
            // Check for status signals only if no Status event was already emitted
            // by translate_session_update to avoid duplicate transitions.
            if let Some(ref meta) = notification.meta {
                let has_status = events.iter().any(|e| matches!(e, SessionEvent::Status { .. }));
                if !has_status {
                    if let Some(state) = status_classifier::classify_status_from_known_paths(meta) {
                        events.insert(
                            0,
                            SessionEvent::Status {
                                status: state,
                                ts: Utc::now(),
                            },
                        );
                    }
                }
            }

            events
        }
        AcpMessage::TerminalCreate { .. }
        | AcpMessage::TerminalOutput { .. }
        | AcpMessage::TerminalRelease { .. }
        | AcpMessage::TerminalKill { .. }
        | AcpMessage::TerminalWaitForExit { .. } => vec![],
        AcpMessage::RequestPermission { .. } => vec![SessionEvent::Status {
            status: TaskState::Paused,
            ts: Utc::now(),
        }],
        AcpMessage::ReadTextFile { request, .. } => vec![
            SessionEvent::Status {
                status: TaskState::Running,
                ts: Utc::now(),
            },
            SessionEvent::FileRead {
                file_path: request.path.to_string_lossy().to_string(),
                ts: Utc::now(),
            },
        ],
        AcpMessage::WriteTextFile { request, .. } => {
            // Check if this is a file edit (mock-agent marks edits with _meta.is_file_edit)
            if let Some(meta) = &request.meta {
                if meta.get("is_file_edit").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let file_path = request.path.to_string_lossy().to_string();
                    let lines_added =
                        meta.get("lines_added").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    let lines_removed =
                        meta.get("lines_removed").and_then(|v| v.as_u64()).unwrap_or(0) as usize;

                    return vec![
                        SessionEvent::Status {
                            status: TaskState::Running,
                            ts: Utc::now(),
                        },
                        SessionEvent::FileEdit {
                            file_path,
                            lines_added,
                            lines_removed,
                            description: None,
                            ts: Utc::now(),
                        },
                    ];
                }
            }
            vec![]
        }
        AcpMessage::InitializeResponse { .. }
        | AcpMessage::NewSessionResponse { .. }
        | AcpMessage::ErrorResponse { .. } => vec![],
        AcpMessage::PromptResponse { response, .. } => vec![SessionEvent::Status {
            status: map_prompt_stop_reason_to_task_state(&response.stop_reason),
            ts: Utc::now(),
        }],
        AcpMessage::ExtNotification { method, params } => {
            let mut events = Vec::new();

            // Check extension notification params for status signals at known paths.
            if let Some(state) = status_classifier::classify_status_from_known_paths(params) {
                events.push(SessionEvent::Status {
                    status: state,
                    ts: Utc::now(),
                });
            }

            // Parse harbor/* custom notifications into typed events
            match method.as_str() {
                m if m.starts_with("harbor/sub_agent_") => {
                    let kind = m.strip_prefix("harbor/sub_agent_").unwrap_or("unknown");
                    let sub_agent_id =
                        params.get("subAgentId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let parent_session_id = params
                        .get("parentSessionId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let message =
                        params.get("message").and_then(|v| v.as_str()).map(|s| s.to_string());
                    // Build an inner event: map sub_agent notification kinds to appropriate
                    // SessionEvents. For spawned/completed, use Status; for others, use Log.
                    let now = Utc::now();
                    let inner_event: SessionEvent = match kind {
                        "spawned" => SessionEvent::Status {
                            status: ah_domain_types::TaskState::Running,
                            ts: now,
                        },
                        "completed" => SessionEvent::Status {
                            status: ah_domain_types::TaskState::Completed,
                            ts: now,
                        },
                        "failed" => SessionEvent::Status {
                            status: ah_domain_types::TaskState::Failed,
                            ts: now,
                        },
                        _ => SessionEvent::Log {
                            level: ah_domain_types::LogLevel::Info,
                            message: message.clone().unwrap_or_else(|| kind.to_string()),
                            tool_execution_id: None,
                            ts: now,
                        },
                    };
                    events.push(SessionEvent::SubAgent {
                        sub_agent_id,
                        parent_session_id,
                        event: Box::new(inner_event),
                        ts: now,
                    });
                }
                m if m.starts_with("harbor/delegation_") => {
                    let kind_str = m.strip_prefix("harbor/delegation_").unwrap_or("unknown");
                    let kind = ah_core::DelegationKind::from_str_lossy(kind_str);
                    let description =
                        params.get("description").and_then(|v| v.as_str()).map(|s| s.to_string());
                    let active =
                        params.get("activeSubAgents").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    let total =
                        params.get("totalSubAgents").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    let payload = params.get("payload").cloned();
                    events.push(SessionEvent::Delegation {
                        kind,
                        description,
                        active_sub_agents: active,
                        total_sub_agents: total,
                        payload,
                        ts: Utc::now(),
                    });
                }
                m if m.starts_with("harbor/orchestration_") => {
                    let kind_str = m.strip_prefix("harbor/orchestration_").unwrap_or("unknown");
                    let kind = ah_core::OrchestrationKind::from_str_lossy(kind_str);
                    let target_session_id = params
                        .get("targetSessionId")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let description =
                        params.get("description").and_then(|v| v.as_str()).map(|s| s.to_string());
                    let payload = params.get("payload").cloned();
                    events.push(SessionEvent::Orchestration {
                        kind,
                        target_session_id,
                        description,
                        payload,
                        ts: Utc::now(),
                    });
                }
                m if m.starts_with("harbor/context_files_") => {
                    let kind_str = m.strip_prefix("harbor/context_files_").unwrap_or("snapshot");
                    let files_json = params
                        .get("files")
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "[]".to_string());
                    let total_count =
                        params.get("totalCount").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    events.push(SessionEvent::ContextFiles {
                        kind: kind_str.to_string(),
                        files_json,
                        total_count,
                        ts: Utc::now(),
                    });
                }
                _ => {}
            }

            // Always preserve RawAcpMessage for passthrough
            events.push(SessionEvent::RawAcpMessage {
                raw_json: serde_json::to_string(params).unwrap_or_default(),
                method: Some(format!("_{}", method)),
                session_id: None,
                ts: Utc::now(),
            });
            events
        }
        AcpMessage::ExtRequest { method, params, .. } => {
            let mut events = Vec::new();

            // Check extension request params for status signals at known paths.
            if let Some(state) = status_classifier::classify_status_from_known_paths(params) {
                events.push(SessionEvent::Status {
                    status: state,
                    ts: Utc::now(),
                });
            }

            events.push(SessionEvent::RawAcpMessage {
                raw_json: serde_json::to_string(params).unwrap_or_default(),
                method: Some(format!("_{}", method)),
                session_id: None,
                ts: Utc::now(),
            });
            events
        }
        AcpMessage::Unknown { raw } => {
            let mut events = Vec::new();

            // Check well-known JSON paths for status signals (stopReason / sessionUpdate).
            // Uses targeted path checks instead of recursive scanning to avoid
            // matching stopReason inside content blocks (which caused premature idle
            // transitions when content blocks contained tool-call metadata).
            if let Some(state) = status_classifier::classify_status_from_known_paths(raw) {
                events.push(SessionEvent::Status {
                    status: state,
                    ts: Utc::now(),
                });
            }
            // JSON-RPC responses (id + result, no method) without a stopReason but
            // with textual answer content indicate the agent has finished answering.
            else if let Some(result) = raw
                .as_object()
                .filter(|m| m.get("id").is_some() && m.get("result").is_some())
                .filter(|m| m.get("error").is_none_or(|v| v.is_null()))
                .and_then(|m| m.get("result"))
            {
                if status_classifier::result_contains_non_tool_answer_content(result) {
                    events.push(SessionEvent::Status {
                        status: TaskState::Paused,
                        ts: Utc::now(),
                    });
                }
            }

            // Always preserve RawAcpMessage for passthrough consumers (access point mode).
            events.push(SessionEvent::RawAcpMessage {
                raw_json: raw.to_string(),
                method: raw.get("method").and_then(|m| m.as_str()).map(String::from),
                session_id: crate::parsing::extract_session_id(raw),
                ts: Utc::now(),
            });
            events
        }
    }
}

fn map_prompt_stop_reason_to_task_state(stop_reason: &StopReason) -> TaskState {
    // Prefer serde string representation for ACP stop reasons; fall back to Debug if needed.
    let serialized = serde_json::to_value(stop_reason)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{stop_reason:?}"));
    let normalized = status_classifier::normalize_stop_reason(&serialized);

    match normalized.as_str() {
        // Non-terminal stop reasons should keep task cards actionable as running/paused.
        "tool_use" => TaskState::Running,

        // Explicit cancellation keeps semantic parity with stop/clear UI actions.
        "cancelled" | "canceled" => TaskState::Cancelled,

        // Terminal prompt responses mean the agent answered and is ready for reprompt.
        // We use `Paused` (not `Completed`) because the TUI treats `Completed` as a
        // sticky final state that blocks subsequent `Running` transitions.  `Paused`
        // correctly represents "idle and repromptable" — the agent finished its turn
        // but the session is still alive and can accept new prompts.
        "end_turn" | "completed" | "max_tokens" | "max_turn_requests" | "refusal"
        | "context_limit" | "stop_sequence" => TaskState::Paused,

        // Unknown/forward-compatible stop reasons default to idle-repromptable.
        _ => TaskState::Paused,
    }
}

fn translate_session_update(update: &SessionUpdate) -> Vec<SessionEvent> {
    match update {
        SessionUpdate::AgentThoughtChunk { content } => {
            if let ContentBlock::Text(text_content) = content {
                vec![
                    SessionEvent::Status {
                        status: TaskState::Running,
                        ts: Utc::now(),
                    },
                    SessionEvent::Thought {
                        thought: text_content.text.clone(),
                        reasoning: None,
                        ts: Utc::now(),
                    },
                ]
            } else {
                vec![]
            }
        }
        SessionUpdate::AgentMessageChunk { content } => {
            if let ContentBlock::Text(text_content) = content {
                // Check if this is a file edit (mock-agent marks edits with meta.is_file_edit)
                if let Some(meta) = &text_content.meta {
                    if meta.get("is_file_edit").and_then(|v| v.as_bool()).unwrap_or(false) {
                        let file_path = meta
                            .get("file_path")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let lines_added =
                            meta.get("lines_added").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let lines_removed =
                            meta.get("lines_removed").and_then(|v| v.as_u64()).unwrap_or(0)
                                as usize;

                        return vec![
                            SessionEvent::Status {
                                status: TaskState::Running,
                                ts: Utc::now(),
                            },
                            SessionEvent::FileEdit {
                                file_path,
                                lines_added,
                                lines_removed,
                                description: None,
                                ts: Utc::now(),
                            },
                        ];
                    }
                    // Check if this is a file read (mock-agent marks reads with meta.is_file_read)
                    if meta.get("is_file_read").and_then(|v| v.as_bool()).unwrap_or(false) {
                        let file_path = meta
                            .get("file_path")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();

                        return vec![
                            SessionEvent::Status {
                                status: TaskState::Running,
                                ts: Utc::now(),
                            },
                            SessionEvent::FileRead {
                                file_path,
                                ts: Utc::now(),
                            },
                        ];
                    }
                }

                vec![
                    SessionEvent::Status {
                        status: TaskState::Running,
                        ts: Utc::now(),
                    },
                    SessionEvent::Log {
                        level: LogLevel::Info,
                        message: text_content.text.clone(),
                        tool_execution_id: None,
                        ts: Utc::now(),
                    },
                ]
            } else {
                vec![]
            }
        }
        SessionUpdate::UserMessageChunk { content } => {
            // Convert user message chunks to UserInput events
            if let ContentBlock::Text(text_content) = content {
                vec![
                    SessionEvent::Status {
                        status: TaskState::Running,
                        ts: Utc::now(),
                    },
                    SessionEvent::UserInput {
                        author: "user".into(),
                        content: text_content.text.clone(),
                        ts: chrono::Utc::now(),
                    },
                ]
            } else {
                vec![]
            }
        }
        SessionUpdate::ToolCall(call) => vec![
            SessionEvent::Status {
                status: TaskState::Running,
                ts: Utc::now(),
            },
            SessionEvent::ToolUse {
                tool_name: call.title.clone(),
                tool_args: call.raw_input.as_ref().unwrap_or(&serde_json::Value::Null).clone(),
                tool_execution_id: call.id.0.to_string(),
                status: map_tool_status(&call.status),
                ts: Utc::now(),
            },
        ],
        SessionUpdate::ToolCallUpdate(update) => {
            let tool_name = update.fields.title.clone().unwrap_or_else(|| "unknown".to_string());
            let status = update
                .fields
                .status
                .as_ref()
                .map(map_tool_status)
                .unwrap_or(ToolStatus::Started);

            // Extract output from raw_output first, falling back to content.
            // Different agents/tools may provide output via either field:
            // - raw_output: structured output (commonly used for file operations)
            // - content: text output (commonly used for terminal command results)
            let tool_output = if let Some(raw) = &update.fields.raw_output {
                tracing::debug!(
                    tool_id = %update.id.0,
                    raw_output_len = raw.to_string().len(),
                    "ToolCallUpdate: using raw_output"
                );
                raw.to_string()
            } else if let Some(content_vec) = &update.fields.content {
                // Extract text from content blocks (skip non-text content like images)
                let output = content_vec
                    .iter()
                    .filter_map(|c| match c {
                        agent_client_protocol::ToolCallContent::Content {
                            content: ContentBlock::Text(text),
                        } => Some(text.text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                tracing::debug!(
                    tool_id = %update.id.0,
                    content_len = output.len(),
                    "ToolCallUpdate: using content"
                );
                output
            } else {
                tracing::debug!(
                    tool_id = %update.id.0,
                    has_status = update.fields.status.is_some(),
                    "ToolCallUpdate: no output (raw_output and content are both None)"
                );
                String::new()
            };

            tracing::info!(
                tool_id = %update.id.0,
                tool_name = %tool_name,
                output_len = tool_output.len(),
                status = ?status,
                "Translated ToolCallUpdate to ToolResult"
            );

            vec![
                SessionEvent::Status {
                    status: TaskState::Running,
                    ts: Utc::now(),
                },
                SessionEvent::ToolResult {
                    tool_name,
                    tool_output,
                    tool_execution_id: update.id.0.to_string(),
                    status,
                    ts: Utc::now(),
                },
            ]
        }
        SessionUpdate::Plan(plan) => {
            let plan_text = format!("Plan: {}", serde_json::to_string(plan).unwrap_or_default());
            vec![
                SessionEvent::Status {
                    status: TaskState::Running,
                    ts: Utc::now(),
                },
                SessionEvent::Log {
                    level: LogLevel::Info,
                    message: plan_text,
                    tool_execution_id: None,
                    ts: Utc::now(),
                },
            ]
        }
        SessionUpdate::AvailableCommandsUpdate { .. } => vec![],
        SessionUpdate::ConfigOptionUpdate(_) => vec![],
        // Session title/timestamp metadata has no AHR SessionEvent equivalent.
        // Decoding it is still required so a newer agent's notification does
        // not abort the surrounding ACP stream.
        SessionUpdate::SessionInfoUpdate(_) => vec![],
        SessionUpdate::CurrentModeUpdate { .. } => vec![],
        SessionUpdate::UsageUpdate(_) => vec![],
    }
}

/// Maps ACP protocol ToolCallStatus to domain ToolStatus.
///
/// This shared utility ensures consistent status translation across all Harbor components
/// (REST gateway, CLI, TUI) that consume ACP events.
pub fn map_tool_status(status: &ToolCallStatus) -> ToolStatus {
    match status {
        ToolCallStatus::Pending => ToolStatus::Started,
        ToolCallStatus::InProgress => ToolStatus::Started,
        ToolCallStatus::Completed => ToolStatus::Completed,
        ToolCallStatus::Failed => ToolStatus::Failed,
    }
}

/// Classify a `SessionUpdate` for the `ah_timing` instrumentation. Kept
/// alongside `translate_session_update` so the two stay in sync — the
/// `event_kind` strings must match the ones the mock-agent emits at the
/// source stage so the analyzer can pair events.
fn classify_session_update_for_timing(update: &SessionUpdate) -> (&'static str, Option<String>) {
    match update {
        SessionUpdate::UserMessageChunk { .. } => ("user_input", None),
        SessionUpdate::AgentMessageChunk { .. } => ("assistant", None),
        SessionUpdate::AgentThoughtChunk { .. } => ("thought", None),
        SessionUpdate::ToolCall(tc) => ("tool_use", Some(tc.id.0.to_string())),
        SessionUpdate::ToolCallUpdate(tc) => ("tool_use_update", Some(tc.id.0.to_string())),
        SessionUpdate::Plan(_) => ("plan", None),
        SessionUpdate::AvailableCommandsUpdate { .. } => ("available_commands", None),
        SessionUpdate::CurrentModeUpdate { .. } => ("mode", None),
        _ => ("other", None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::{
        PromptResponse, SessionId, SessionInfoUpdate, SessionNotification, StopReason, TextContent,
        ToolCall, ToolCallId, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
    };
    use serde_json::json;

    #[test]
    fn test_translate_session_info_update_preserves_stream_without_ahr_event() {
        let notification = SessionNotification {
            session_id: SessionId("sess-123".into()),
            update: SessionUpdate::SessionInfoUpdate(SessionInfoUpdate {
                title: Some("Generated title".to_string()),
                updated_at: Some("2026-07-12T04:00:00Z".to_string()),
                meta: None,
            }),
            meta: None,
        };

        let events = acp_message_to_session_events(&AcpMessage::SessionUpdate(notification));

        assert!(
            events.is_empty(),
            "session metadata has no AHR event equivalent"
        );
    }

    /// Verifies that AgentThoughtChunk translates to Thought SessionEvent.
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
        let events = acp_message_to_session_events(&msg);

        assert_eq!(events.len(), 2);
        match &events[0] {
            SessionEvent::Status { status, .. } => {
                assert_eq!(status, &TaskState::Running);
            }
            _ => panic!("Expected Status event, got {:?}", events[0]),
        }
        match &events[1] {
            SessionEvent::Thought {
                thought, reasoning, ..
            } => {
                assert_eq!(thought, "Analyzing the problem...");
                assert_eq!(reasoning, &None);
            }
            _ => panic!("Expected Thought event, got {:?}", events[1]),
        }
    }

    /// Verifies that AgentMessageChunk translates to Log SessionEvent.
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
        let events = acp_message_to_session_events(&msg);

        assert_eq!(events.len(), 2);
        match &events[0] {
            SessionEvent::Status { status, .. } => {
                assert_eq!(status, &TaskState::Running);
            }
            _ => panic!("Expected Status event, got {:?}", events[0]),
        }
        match &events[1] {
            SessionEvent::Log { level, message, .. } => {
                assert_eq!(level, &LogLevel::Info);
                assert_eq!(message, "Processing your request...");
            }
            _ => panic!("Expected Log event, got {:?}", events[1]),
        }
    }

    /// Verifies that ToolCall translates to ToolUse SessionEvent.
    #[test]
    fn test_translate_tool_call() {
        let notification = SessionNotification {
            session_id: SessionId("sess-123".into()),
            update: SessionUpdate::ToolCall(ToolCall {
                id: ToolCallId("tool-1".into()),
                title: "bash".to_string(),
                kind: ToolKind::Execute,
                status: ToolCallStatus::InProgress,
                content: vec![],
                locations: vec![],
                raw_input: Some(json!({"command": "ls -la"})),
                raw_output: None,
                meta: None,
            }),
            meta: None,
        };

        let msg = AcpMessage::SessionUpdate(notification);
        let events = acp_message_to_session_events(&msg);

        assert_eq!(events.len(), 2);
        match &events[0] {
            SessionEvent::Status { status, .. } => {
                assert_eq!(status, &TaskState::Running);
            }
            _ => panic!("Expected Status event, got {:?}", events[0]),
        }
        match &events[1] {
            SessionEvent::ToolUse {
                tool_name,
                tool_args,
                tool_execution_id,
                status,
                ..
            } => {
                assert_eq!(tool_name, "bash");
                assert_eq!(tool_args, &json!({"command": "ls -la"}));
                assert_eq!(tool_execution_id, "tool-1");
                assert_eq!(status, &ToolStatus::Started);
            }
            _ => panic!("Expected ToolUse event, got {:?}", events[1]),
        }
    }

    /// Verifies that completed ToolCallUpdate translates to ToolResult.
    #[test]
    fn test_translate_tool_call_update_completed() {
        let notification = SessionNotification {
            session_id: SessionId("sess-123".into()),
            update: SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                id: ToolCallId("tool-1".into()),
                fields: ToolCallUpdateFields {
                    status: Some(ToolCallStatus::Completed),
                    content: None,
                    locations: None,
                    raw_input: None,
                    raw_output: Some(json!("total 42\ndrwxr-xr-x 5 user group")),
                    title: Some("bash".to_string()),
                    kind: None,
                },
                meta: None,
            }),
            meta: None,
        };

        let msg = AcpMessage::SessionUpdate(notification);
        let events = acp_message_to_session_events(&msg);

        assert_eq!(events.len(), 2);
        match &events[0] {
            SessionEvent::Status { status, .. } => {
                assert_eq!(status, &TaskState::Running);
            }
            _ => panic!("Expected Status event, got {:?}", events[0]),
        }
        match &events[1] {
            SessionEvent::ToolResult {
                tool_name,
                tool_output,
                tool_execution_id,
                status,
                ..
            } => {
                assert_eq!(tool_name, "bash");
                assert!(tool_output.contains("total 42"));
                assert_eq!(tool_execution_id, "tool-1");
                assert_eq!(status, &ToolStatus::Completed);
            }
            _ => panic!("Expected ToolResult event, got {:?}", events[1]),
        }
    }

    /// Verifies that failed ToolCallUpdate translates to failed ToolResult.
    #[test]
    fn test_translate_tool_call_update_failed() {
        let notification = SessionNotification {
            session_id: SessionId("sess-123".into()),
            update: SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                id: ToolCallId("tool-2".into()),
                fields: ToolCallUpdateFields {
                    status: Some(ToolCallStatus::Failed),
                    content: None,
                    locations: None,
                    raw_input: None,
                    raw_output: Some(json!("Error: command not found")),
                    title: Some("invalid_cmd".to_string()),
                    kind: None,
                },
                meta: None,
            }),
            meta: None,
        };

        let msg = AcpMessage::SessionUpdate(notification);
        let events = acp_message_to_session_events(&msg);

        assert_eq!(events.len(), 2);
        match &events[0] {
            SessionEvent::Status { status, .. } => {
                assert_eq!(status, &TaskState::Running);
            }
            _ => panic!("Expected Status event, got {:?}", events[0]),
        }
        match &events[1] {
            SessionEvent::ToolResult { status, .. } => {
                assert_eq!(status, &ToolStatus::Failed);
            }
            _ => panic!("Expected ToolResult event, got {:?}", events[1]),
        }
    }

    /// Verifies that permission request translates to Paused TaskState.
    #[test]
    fn test_translate_permission_request() {
        use agent_client_protocol::{
            PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionRequest,
        };

        let msg = AcpMessage::RequestPermission {
            id: json!(1),
            request: RequestPermissionRequest {
                session_id: SessionId("sess-123".into()),
                tool_call: ToolCallUpdate {
                    id: ToolCallId("tool-1".into()),
                    fields: ToolCallUpdateFields {
                        status: None,
                        content: None,
                        locations: None,
                        raw_input: None,
                        raw_output: None,
                        title: Some("dangerous_operation".to_string()),
                        kind: None,
                    },
                    meta: None,
                },
                options: vec![PermissionOption {
                    id: PermissionOptionId("allow".into()),
                    name: "Allow".to_string(),
                    kind: PermissionOptionKind::AllowOnce,
                    meta: None,
                }],
                meta: None,
            },
        };

        let events = acp_message_to_session_events(&msg);

        assert_eq!(events.len(), 1);
        match &events[0] {
            SessionEvent::Status { status, .. } => {
                assert_eq!(status, &TaskState::Paused);
            }
            _ => panic!("Expected Status event, got {:?}", events[0]),
        }
    }

    /// Verifies that end-turn prompt responses map to Paused (idle-repromptable).
    /// `Paused` (not `Completed`) allows the TUI to transition back to `Running`
    /// on reprompt, since `Completed` is a sticky final state.
    #[test]
    fn test_translate_prompt_response_marks_paused() {
        let msg = AcpMessage::PromptResponse {
            id: json!(3),
            response: PromptResponse {
                stop_reason: StopReason::EndTurn,
                meta: None,
            },
        };

        let events = acp_message_to_session_events(&msg);

        assert_eq!(events.len(), 1);
        match &events[0] {
            SessionEvent::Status { status, .. } => {
                assert_eq!(status, &TaskState::Paused);
            }
            _ => panic!("Expected Status event, got {:?}", events[0]),
        }
    }

    /// Verifies that cancelled prompt responses map to Cancelled state.
    #[test]
    fn test_translate_prompt_response_marks_cancelled() {
        let msg = AcpMessage::PromptResponse {
            id: json!(4),
            response: PromptResponse {
                stop_reason: StopReason::Cancelled,
                meta: None,
            },
        };

        let events = acp_message_to_session_events(&msg);

        assert_eq!(events.len(), 1);
        match &events[0] {
            SessionEvent::Status { status, .. } => {
                assert_eq!(status, &TaskState::Cancelled);
            }
            _ => panic!("Expected Status event, got {:?}", events[0]),
        }
    }

    /// Verifies that unknown ACP messages preserve raw JSON in SessionEvent.
    #[test]
    fn test_translate_unknown_preserves_raw() {
        let raw = json!({
            "jsonrpc": "2.0",
            "method": "custom/unknown",
            "params": {
                "sessionId": "sess-123",
                "customData": "test"
            }
        });

        let msg = AcpMessage::Unknown { raw: raw.clone() };
        let events = acp_message_to_session_events(&msg);

        assert_eq!(events.len(), 1);
        match &events[0] {
            SessionEvent::RawAcpMessage {
                raw_json,
                method,
                session_id,
                ..
            } => {
                assert!(raw_json.contains("custom/unknown"));
                assert_eq!(method, &Some("custom/unknown".to_string()));
                assert_eq!(session_id, &Some("sess-123".to_string()));
            }
            _ => panic!("Expected RawAcpMessage event, got {:?}", events[0]),
        }
    }

    /// Verifies that harbor/sub_agent_spawned ExtNotification produces a typed SubAgent event.
    #[test]
    fn test_translate_harbor_sub_agent_spawned() {
        let params = json!({
            "subAgentId": "sub-agent-1",
            "parentSessionId": "parent-sess-1",
            "task": "Implement feature X",
            "message": "Spawning sub-agent for feature X"
        });

        let msg = AcpMessage::ExtNotification {
            method: "harbor/sub_agent_spawned".to_string(),
            params,
        };
        let events = acp_message_to_session_events(&msg);

        // Should have at least a SubAgent event and a RawAcpMessage
        assert!(
            events.len() >= 2,
            "Expected at least 2 events, got {}",
            events.len()
        );

        // Find the SubAgent event
        let sub_agent_event = events.iter().find(|e| matches!(e, SessionEvent::SubAgent { .. }));
        assert!(
            sub_agent_event.is_some(),
            "Expected a SubAgent event, got: {:?}",
            events
        );

        match sub_agent_event.unwrap() {
            SessionEvent::SubAgent {
                sub_agent_id,
                parent_session_id,
                event,
                ..
            } => {
                assert_eq!(sub_agent_id, "sub-agent-1");
                assert_eq!(parent_session_id, "parent-sess-1");
                // "spawned" maps to a Status(Running) inner event
                match event.as_ref() {
                    SessionEvent::Status { status, .. } => {
                        assert_eq!(*status, ah_domain_types::TaskState::Running);
                    }
                    other => panic!("Expected Status inner event, got {:?}", other),
                }
            }
            _ => unreachable!(),
        }

        // Should also have a RawAcpMessage for passthrough
        let raw_event = events.iter().find(|e| matches!(e, SessionEvent::RawAcpMessage { .. }));
        assert!(
            raw_event.is_some(),
            "Expected a RawAcpMessage passthrough event"
        );
    }

    /// Verifies that harbor/delegation_started ExtNotification produces a typed Delegation event.
    #[test]
    fn test_translate_harbor_delegation_started() {
        let params = json!({
            "description": "Starting delegation to 3 agents",
            "activeSubAgents": 3,
            "totalSubAgents": 3
        });

        let msg = AcpMessage::ExtNotification {
            method: "harbor/delegation_started".to_string(),
            params,
        };
        let events = acp_message_to_session_events(&msg);

        let delegation_event = events.iter().find(|e| matches!(e, SessionEvent::Delegation { .. }));
        assert!(delegation_event.is_some(), "Expected a Delegation event");

        match delegation_event.unwrap() {
            SessionEvent::Delegation {
                kind,
                description,
                active_sub_agents,
                total_sub_agents,
                ..
            } => {
                assert_eq!(*kind, ah_core::DelegationKind::Started);
                assert_eq!(
                    description,
                    &Some("Starting delegation to 3 agents".to_string())
                );
                assert_eq!(*active_sub_agents, 3);
                assert_eq!(*total_sub_agents, 3);
            }
            _ => unreachable!(),
        }
    }

    /// Verifies that harbor/orchestration_milestone_updated ExtNotification produces a typed Orchestration event.
    #[test]
    fn test_translate_harbor_orchestration_milestone_updated() {
        let params = json!({
            "targetSessionId": "sess-42",
            "description": "M1 completed"
        });

        let msg = AcpMessage::ExtNotification {
            method: "harbor/orchestration_milestone_updated".to_string(),
            params,
        };
        let events = acp_message_to_session_events(&msg);

        let orch_event = events.iter().find(|e| matches!(e, SessionEvent::Orchestration { .. }));
        assert!(orch_event.is_some(), "Expected an Orchestration event");

        match orch_event.unwrap() {
            SessionEvent::Orchestration {
                kind,
                target_session_id,
                description,
                ..
            } => {
                assert_eq!(*kind, ah_core::OrchestrationKind::MilestoneUpdated);
                assert_eq!(target_session_id, &Some("sess-42".to_string()));
                assert_eq!(description, &Some("M1 completed".to_string()));
            }
            _ => unreachable!(),
        }
    }

    /// Verifies that harbor/context_files_added ExtNotification produces a typed ContextFiles event.
    #[test]
    fn test_translate_harbor_context_files_added() {
        let params = json!({
            "kind": "added",
            "files": [
                {"path": "src/main.rs", "contentHash": "abc123", "reason": "requested"},
                {"path": "AGENTS.md", "contentHash": "def456", "reason": "agents_md"}
            ],
            "totalCount": 5
        });

        let msg = AcpMessage::ExtNotification {
            method: "harbor/context_files_added".to_string(),
            params,
        };
        let events = acp_message_to_session_events(&msg);

        // Should have at least a ContextFiles event and a RawAcpMessage
        assert!(
            events.len() >= 2,
            "Expected at least 2 events, got {}",
            events.len()
        );

        // Find the ContextFiles event
        let context_event = events.iter().find(|e| matches!(e, SessionEvent::ContextFiles { .. }));
        assert!(
            context_event.is_some(),
            "Expected a ContextFiles event, got: {:?}",
            events
        );

        match context_event.unwrap() {
            SessionEvent::ContextFiles {
                kind,
                files_json,
                total_count,
                ..
            } => {
                assert_eq!(kind, "added");
                assert_eq!(*total_count, 5);
                // files_json should contain the serialized files array
                assert!(
                    files_json.contains("src/main.rs"),
                    "files_json should contain file paths, got: {}",
                    files_json
                );
                assert!(
                    files_json.contains("AGENTS.md"),
                    "files_json should contain AGENTS.md, got: {}",
                    files_json
                );
            }
            _ => unreachable!(),
        }

        // Should also have a RawAcpMessage for passthrough
        let raw_event = events.iter().find(|e| matches!(e, SessionEvent::RawAcpMessage { .. }));
        assert!(
            raw_event.is_some(),
            "Expected a RawAcpMessage passthrough event"
        );
    }

    /// Verifies that TerminalCreate message produces no SessionEvents.
    #[test]
    fn test_translate_terminal_create_empty() {
        use agent_client_protocol::CreateTerminalRequest;

        let msg = AcpMessage::TerminalCreate {
            id: json!(1),
            request: CreateTerminalRequest {
                session_id: SessionId("sess-123".into()),
                command: "ls".to_string(),
                args: vec![],
                env: vec![],
                cwd: None,
                output_byte_limit: None,
                meta: None,
            },
        };

        let events = acp_message_to_session_events(&msg);
        assert_eq!(events.len(), 0);
    }
}
