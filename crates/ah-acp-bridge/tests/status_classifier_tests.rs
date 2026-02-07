// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for status classification in raw ACP messages.
//!
//! These tests verify that the bridge translation layer correctly identifies
//! idle/active state transitions from various ACP message formats, including:
//! - Terminal vs non-terminal `stopReason` values in Unknown messages
//! - `sessionUpdate` fields indicating idle/active state
//! - Prompt responses with/without explicit `stopReason`
//! - Content-based classification (text vs tool_use)
//!
//! Each test follows the pattern: construct raw JSON → wrap in `AcpMessage::Unknown`
//! → call `acp_message_to_session_events` → assert `SessionEvent::Status` presence.
//! This mirrors what happens in production when the bridge receives JSON payloads
//! that don't match a typed ACP message variant (e.g. from non-conformant providers).

use ah_acp_bridge::{AcpMessage, acp_message_to_session_events};
use ah_core::task_manager::SessionEvent;
use ah_domain_types::TaskState;
use serde_json::json;

// ── Helpers ─────────────────────────────────────────────────────────────────

/// Returns `true` if the events contain a `SessionEvent::Status` with the given state.
fn has_status(events: &[SessionEvent], expected: TaskState) -> bool {
    events
        .iter()
        .any(|e| matches!(e, SessionEvent::Status { status, .. } if *status == expected))
}

/// Returns `true` if the events contain a `SessionEvent::RawAcpMessage`.
fn has_raw_acp(events: &[SessionEvent]) -> bool {
    events.iter().any(|e| matches!(e, SessionEvent::RawAcpMessage { .. }))
}

// ── Terminal stop reasons (should emit Paused) ──────────────────────────────

#[test]
fn unknown_msg_with_end_turn_emits_paused_status() {
    let raw = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "test-session",
            "update": {
                "stopReason": "end_turn"
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "end_turn stopReason should emit Status(Paused), got: {events:?}"
    );
    assert!(has_raw_acp(&events), "should also emit RawAcpMessage");
}

#[test]
fn unknown_msg_with_camel_case_end_turn_emits_paused_status() {
    let raw = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "test-session",
            "update": {
                "stopReason": "endTurn"
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "camelCase endTurn should emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_msg_with_max_tokens_emits_paused_status() {
    let raw = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "test-session",
            "update": {
                "stopReason": "max_tokens"
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "max_tokens should emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_msg_with_max_turn_requests_emits_paused_status() {
    let raw = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "test-session",
            "update": {
                "stopReason": "maxTurnRequests"
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "maxTurnRequests should emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_msg_with_completed_stop_reason_emits_paused_status() {
    let raw = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "test-session",
            "update": {
                "stopReason": "completed"
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "completed stopReason should emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_msg_with_stop_sequence_emits_paused_status() {
    let raw = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "test-session",
            "update": {
                "stopReason": "stop_sequence"
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "stop_sequence should emit Status(Paused), got: {events:?}"
    );
}

// ── Non-terminal stop reasons (should NOT emit Paused) ──────────────────────

#[test]
fn unknown_msg_with_tool_use_stop_reason_does_not_emit_paused() {
    let raw = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "test-session",
            "update": {
                "stopReason": "tool_use"
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        !has_status(&events, TaskState::Paused),
        "tool_use stopReason should NOT emit Status(Paused), got: {events:?}"
    );
    // tool_use is an active marker, so we expect Running instead
    assert!(
        has_status(&events, TaskState::Running),
        "tool_use stopReason should emit Status(Running), got: {events:?}"
    );
}

// ── Session update fields ───────────────────────────────────────────────────

#[test]
fn unknown_msg_with_session_complete_emits_paused_status() {
    let raw = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "test-session",
            "update": {
                "sessionUpdate": "session_complete"
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "session_complete should emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_msg_with_waiting_for_input_emits_paused_status() {
    let raw = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "test-session",
            "update": {
                "sessionUpdate": "waiting_for_input"
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "waiting_for_input should emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_msg_with_running_session_update_emits_running_status() {
    let raw = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "test-session",
            "update": {
                "sessionUpdate": "running"
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Running),
        "running session_update should emit Status(Running), got: {events:?}"
    );
}

// ── Prompt responses without stopReason ─────────────────────────────────────

#[test]
fn unknown_prompt_response_with_text_content_emits_paused_status() {
    let raw = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "result": {
            "content": [
                {
                    "type": "text",
                    "text": "done"
                }
            ]
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "text-only prompt response should emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_prompt_response_with_tool_use_content_does_not_emit_paused() {
    let raw = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "result": {
            "content": [
                {
                    "type": "tool_use",
                    "name": "bash",
                    "input": {"cmd": "echo hi"}
                }
            ]
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        !has_status(&events, TaskState::Paused),
        "tool_use-only prompt response should NOT emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_prompt_response_with_nested_message_output_text_emits_paused() {
    let raw = json!({
        "jsonrpc": "2.0",
        "id": "req-4",
        "result": {
            "output": [
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [
                        {
                            "type": "output_text",
                            "text": "done"
                        }
                    ]
                }
            ]
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "nested message output_text should emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_prompt_response_with_nested_message_tool_use_does_not_emit_paused() {
    let raw = json!({
        "jsonrpc": "2.0",
        "id": "req-5",
        "result": {
            "output": [
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [
                        {
                            "type": "tool_use",
                            "name": "bash",
                            "input": {"cmd": "echo hi"}
                        }
                    ]
                }
            ]
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        !has_status(&events, TaskState::Paused),
        "nested message tool_use should NOT emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_prompt_response_with_wrapped_output_text_emits_paused() {
    let raw = json!({
        "jsonrpc": "2.0",
        "id": "req-6",
        "result": {
            "response": {
                "output": [
                    {
                        "type": "message",
                        "role": "assistant",
                        "content": [
                            {
                                "type": "output_text",
                                "text": "done"
                            }
                        ]
                    }
                ]
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "wrapped output_text should emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_prompt_response_with_wrapped_tool_use_does_not_emit_paused() {
    let raw = json!({
        "jsonrpc": "2.0",
        "id": "req-7",
        "result": {
            "response": {
                "output": [
                    {
                        "type": "message",
                        "role": "assistant",
                        "content": [
                            {
                                "type": "tool_use",
                                "name": "bash",
                                "input": {"cmd": "echo hi"}
                            }
                        ]
                    }
                ]
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        !has_status(&events, TaskState::Paused),
        "wrapped tool_use should NOT emit Status(Paused), got: {events:?}"
    );
}

#[test]
fn unknown_prompt_response_with_function_call_output_does_not_emit_paused() {
    let raw = json!({
        "jsonrpc": "2.0",
        "id": "req-8",
        "result": {
            "output": [
                {
                    "type": "function_call_output",
                    "call_id": "call-123",
                    "output": "command output"
                }
            ]
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        !has_status(&events, TaskState::Paused),
        "function_call_output should NOT emit Status(Paused), got: {events:?}"
    );
}

// ── Error field suppresses idle detection ───────────────────────────────────

#[test]
fn unknown_response_with_error_field_does_not_emit_paused() {
    let raw = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "result": {
            "content": [
                {
                    "type": "text",
                    "text": "done"
                }
            ]
        },
        "error": {"code": -32600, "message": "Invalid Request"}
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        !has_status(&events, TaskState::Paused),
        "response with non-null error should NOT emit Status(Paused), got: {events:?}"
    );
}

// ── RawAcpMessage always preserved ──────────────────────────────────────────

#[test]
fn unknown_msg_always_includes_raw_acp_message_event() {
    let raw = json!({
        "some_unknown_key": "some_value"
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_raw_acp(&events),
        "Unknown messages should always produce a RawAcpMessage, got: {events:?}"
    );
}

// ── Deep nesting detection (targeted paths only) ────────────────────────────

#[test]
fn unknown_msg_with_deeply_nested_stop_reason_does_not_emit_paused() {
    // Deeply nested stopReason (e.g. inside content blocks or provider metadata)
    // should NOT trigger idle transitions. Only well-known message-level paths
    // are checked. This prevents premature idle when content blocks carry
    // stopReason as data (Bug #1: premature idle during streaming).
    let raw = json!({
        "jsonrpc": "2.0",
        "response": {
            "data": {
                "inner": {
                    "stopReason": "end_turn"
                }
            }
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        !has_status(&events, TaskState::Paused),
        "deeply nested end_turn should NOT trigger idle, got: {events:?}"
    );
    assert!(has_raw_acp(&events), "should still emit RawAcpMessage");
}

// ── Regression: content-nested stopReason must not trigger idle (Bug #1) ────

#[test]
fn unknown_msg_with_stop_reason_in_content_block_does_not_emit_paused() {
    // An agent response containing tool-call content blocks with their own
    // stopReason should not trigger an idle transition. Only message-level
    // stopReason fields at well-known paths count as status signals.
    let raw = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "result": {
            "content": [
                {
                    "type": "tool_use",
                    "name": "bash",
                    "stopReason": "end_turn",
                    "input": {"cmd": "echo hi"}
                }
            ]
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        !has_status(&events, TaskState::Paused),
        "stopReason inside content block should NOT trigger idle, got: {events:?}"
    );
}

#[test]
fn unknown_msg_with_stop_reason_at_result_level_emits_paused() {
    // stopReason directly under result IS a message-level signal and should
    // trigger idle. This is the expected path for prompt responses that fell
    // through typed PromptResponse parsing (e.g. due to extra fields).
    let raw = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "result": {
            "stopReason": "end_turn",
            "content": [
                {"type": "text", "text": "done"}
            ]
        }
    });
    let msg = AcpMessage::Unknown { raw };
    let events = acp_message_to_session_events(&msg);

    assert!(
        has_status(&events, TaskState::Paused),
        "stopReason at result level should trigger idle, got: {events:?}"
    );
}
