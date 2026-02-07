// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared classification functions for detecting idle/active agent state transitions.
//!
//! These functions operate on raw ACP JSON payloads and classify `stopReason`,
//! `sessionUpdate`, and content blocks to determine whether an agent turn is
//! complete (idle/waiting for input) or still active (executing tools/generating).
//!
//! The functions are intentionally transport-agnostic so they can be reused by
//! the ACP bridge translation layer, the local task manager PTY classifier,
//! and test harnesses without pulling in any TUI dependencies.

use ah_domain_types::TaskState;
use serde_json::Value;

/// Normalize a stop reason string into a consistent `snake_case` form.
///
/// Handles camelCase (`endTurn`), kebab-case (`end-turn`), SCREAMING_SNAKE
/// (`END_TURN`), and space-separated (`end turn`) inputs by splitting on case
/// transitions / separators and lowering all characters.
///
/// # Examples
///
/// ```
/// # use ah_acp_bridge::status_classifier::normalize_stop_reason;
/// assert_eq!(normalize_stop_reason("endTurn"), "end_turn");
/// assert_eq!(normalize_stop_reason("END_TURN"), "end_turn");
/// assert_eq!(normalize_stop_reason("end-turn"), "end_turn");
/// assert_eq!(normalize_stop_reason("end turn"), "end_turn");
/// ```
pub fn normalize_stop_reason(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_is_alnum = false;
    let mut prev_is_lower = false;

    for ch in value.trim().chars() {
        if ch == '-' || ch == ' ' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_is_alnum = false;
            prev_is_lower = false;
            continue;
        }

        if ch == '_' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_is_alnum = false;
            prev_is_lower = false;
            continue;
        }

        if ch.is_ascii_uppercase() && prev_is_alnum && prev_is_lower && !out.ends_with('_') {
            out.push('_');
        }

        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_is_alnum = true;
            prev_is_lower = ch.is_ascii_lowercase();
        } else {
            prev_is_alnum = false;
            prev_is_lower = false;
        }
    }

    out.trim_matches('_').to_string()
}

/// Returns `true` if `value` is a terminal stop reason indicating the agent has
/// finished its turn and is waiting for the next user prompt.
///
/// Excludes failure/cancel markers and tool-use/non-terminal reasons.
pub fn stop_reason_indicates_turn_complete(value: &str) -> bool {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();

    matches!(
        compact.as_str(),
        "endturn"
            | "maxtokens"
            | "maxturnrequests"
            | "refusal"
            | "completed"
            | "contextlimit"
            | "stopsequence"
    )
}

/// Returns `true` if `value` is a non-terminal stop reason indicating the agent
/// is still actively executing (e.g. tool_use, function_call).
pub fn stop_reason_indicates_turn_active(value: &str) -> bool {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();

    matches!(
        compact.as_str(),
        "tooluse" | "toolcall" | "functioncall" | "computeruse" | "mcpcall" | "inprogress"
    )
}

/// Returns `true` if `value` is a session-level update string indicating the
/// turn/session is complete and the agent is idle.
pub fn session_update_indicates_turn_complete(value: &str) -> bool {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();

    matches!(
        compact.as_str(),
        "sessioncomplete"
            | "sessionended"
            | "turncomplete"
            | "turnended"
            | "promptanswered"
            | "idle"
            | "waitingforinput"
            | "waitingfornextprompt"
            | "waitingforreprompt"
            | "awaitinginput"
            | "awaitinguserinput"
            | "readyforinput"
            | "readyfornextprompt"
            | "readyforreprompt"
            | "completed"
    )
}

/// Returns `true` if `value` is a session-level update string indicating the
/// agent is actively running/processing.
pub fn session_update_indicates_turn_active(value: &str) -> bool {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();

    matches!(
        compact.as_str(),
        "running"
            | "resuming"
            | "resumed"
            | "turnstarted"
            | "promptreceived"
            | "processing"
            | "inprogress"
            | "working"
            | "thinking"
    )
}

/// Checks well-known JSON paths for `stopReason` / `sessionUpdate` status signals.
///
/// Unlike the recursive [`raw_json_contains_turn_complete_marker`] and
/// [`raw_json_contains_turn_active_marker`] functions, this inspects only paths
/// where providers place message-level status signals.  It deliberately skips
/// content blocks (arrays of `{"type": ..., "stopReason": ...}`) that may carry
/// `stopReason` as data (e.g. tool-call metadata), not as a top-level signal.
///
/// Paths checked (in order):
///
/// | Path                                 | Example source             |
/// |--------------------------------------|----------------------------|
/// | `obj.stopReason`                     | flat non-standard message  |
/// | `obj.sessionUpdate`                  | flat non-standard message  |
/// | `obj.update.stopReason`              | bare session-update body   |
/// | `obj.update.sessionUpdate`           | bare session-update body   |
/// | `obj.params.stopReason`              | notification-style         |
/// | `obj.params.sessionUpdate`           | notification-style         |
/// | `obj.params.update.stopReason`       | full session/update        |
/// | `obj.params.update.sessionUpdate`    | full session/update        |
/// | `obj.result.stopReason`              | JSON-RPC response          |
/// | `obj.response.stopReason`            | wrapped response           |
///
/// Returns `Some(TaskState::Paused)` for idle markers, `Some(TaskState::Running)`
/// for active markers, or `None` if no recognisable signal is found.
pub fn classify_status_from_known_paths(value: &Value) -> Option<TaskState> {
    let obj = value.as_object()?;

    // Helper: check a single object for stopReason / sessionUpdate fields.
    fn check_status_fields(map: &serde_json::Map<String, Value>) -> Option<TaskState> {
        // stopReason / stop_reason
        if let Some(sr) = map
            .get("stopReason")
            .or_else(|| map.get("stop_reason"))
            .and_then(|v| v.as_str())
        {
            if stop_reason_indicates_turn_complete(sr) {
                return Some(TaskState::Paused);
            }
            if stop_reason_indicates_turn_active(sr) {
                return Some(TaskState::Running);
            }
        }

        // sessionUpdate / session_update
        if let Some(su) = map
            .get("sessionUpdate")
            .or_else(|| map.get("session_update"))
            .and_then(|v| v.as_str())
        {
            if session_update_indicates_turn_complete(su) {
                return Some(TaskState::Paused);
            }
            if session_update_indicates_turn_active(su) {
                return Some(TaskState::Running);
            }
        }

        None
    }

    // 1. Direct top-level fields.
    if let Some(state) = check_status_fields(obj) {
        return Some(state);
    }

    // 2. obj.update (bare session-update body without params wrapper).
    if let Some(update) = obj.get("update").and_then(|v| v.as_object()) {
        if let Some(state) = check_status_fields(update) {
            return Some(state);
        }
    }

    // 3. obj.params and obj.params.update (full notification envelope).
    if let Some(params) = obj.get("params").and_then(|v| v.as_object()) {
        if let Some(state) = check_status_fields(params) {
            return Some(state);
        }
        if let Some(update) = params.get("update").and_then(|v| v.as_object()) {
            if let Some(state) = check_status_fields(update) {
                return Some(state);
            }
        }
    }

    // 4. obj.result (JSON-RPC response).
    if let Some(result) = obj.get("result").and_then(|v| v.as_object()) {
        if let Some(state) = check_status_fields(result) {
            return Some(state);
        }
    }

    // 5. obj.response (wrapped response envelope).
    if let Some(response) = obj.get("response").and_then(|v| v.as_object()) {
        if let Some(state) = check_status_fields(response) {
            return Some(state);
        }
    }

    None
}

/// Recursively searches a JSON value for `stopReason` or `sessionUpdate` fields
/// that indicate the agent turn is complete (idle).
///
/// **Warning**: this function traverses the entire JSON tree and may match
/// `stopReason` inside content blocks (e.g. tool-call metadata).  Prefer
/// [`classify_status_from_known_paths`] for message-level status detection.
pub fn raw_json_contains_turn_complete_marker(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, nested)| {
            if key.eq_ignore_ascii_case("stopReason") || key.eq_ignore_ascii_case("stop_reason") {
                nested.as_str().is_some_and(stop_reason_indicates_turn_complete)
            } else if key.eq_ignore_ascii_case("sessionUpdate")
                || key.eq_ignore_ascii_case("session_update")
            {
                nested.as_str().is_some_and(session_update_indicates_turn_complete)
            } else {
                raw_json_contains_turn_complete_marker(nested)
            }
        }),
        Value::Array(items) => items.iter().any(raw_json_contains_turn_complete_marker),
        _ => false,
    }
}

/// Recursively searches a JSON value for `stopReason` or `sessionUpdate` fields
/// that indicate the agent is still actively executing.
///
/// **Warning**: this function traverses the entire JSON tree and may match
/// `stopReason` inside content blocks.  Prefer
/// [`classify_status_from_known_paths`] for message-level status detection.
pub fn raw_json_contains_turn_active_marker(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, nested)| {
            if key.eq_ignore_ascii_case("stopReason") || key.eq_ignore_ascii_case("stop_reason") {
                nested.as_str().is_some_and(stop_reason_indicates_turn_active)
            } else if key.eq_ignore_ascii_case("sessionUpdate")
                || key.eq_ignore_ascii_case("session_update")
            {
                nested.as_str().is_some_and(session_update_indicates_turn_active)
            } else {
                raw_json_contains_turn_active_marker(nested)
            }
        }),
        Value::Array(items) => items.iter().any(raw_json_contains_turn_active_marker),
        _ => false,
    }
}

/// Inspects a JSON-RPC `result` object for content blocks that contain
/// text-only (non-tool) answer content, indicating the agent has finished
/// answering without an explicit `stopReason`.
///
/// Returns `true` when the result contains textual content without any
/// tool call blocks. This covers providers that return prompt responses
/// without a `stopReason` field but include the agent's answer in the
/// `result` object.
pub fn result_contains_non_tool_answer_content(result: &Value) -> bool {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ContentOutcome {
        None,
        Answer,
        ToolCall,
    }

    fn merge_content_outcome(left: ContentOutcome, right: ContentOutcome) -> ContentOutcome {
        use ContentOutcome::{Answer, None, ToolCall};
        match (left, right) {
            (ToolCall, _) | (_, ToolCall) => ToolCall,
            (Answer, _) | (_, Answer) => Answer,
            _ => None,
        }
    }

    fn is_non_terminal_tool_type(compact_type: &str) -> bool {
        if matches!(
            compact_type,
            "tooluse"
                | "toolcall"
                | "functioncall"
                | "functiontoolcall"
                | "computeruse"
                | "computercall"
                | "mcpcall"
        ) {
            return true;
        }

        // ACP providers emit many variants for tool result/call envelopes
        // (e.g. function_call_output, tool_result). Treat all of them as
        // non-terminal so we do not transition to idle mid-turn.
        let in_tool_family = compact_type.contains("tool")
            || compact_type.contains("function")
            || compact_type.contains("computer")
            || compact_type.contains("mcp");

        in_tool_family
            && (compact_type.contains("call")
                || compact_type.contains("use")
                || compact_type.contains("result")
                || compact_type.contains("output")
                || compact_type.contains("exec"))
    }

    fn is_textual_content_key(key: &str) -> bool {
        let compact = super::status_classifier::normalize_stop_reason(key)
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect::<String>();
        matches!(compact.as_str(), "text" | "outputtext" | "content")
    }

    fn scan_content_value(value: &Value, key_hint: Option<&str>) -> ContentOutcome {
        match value {
            Value::Array(items) => scan_content_array(items, key_hint),
            Value::Object(map) => scan_content_object(map),
            Value::String(text) => {
                if key_hint.is_some_and(is_textual_content_key) && !text.trim().is_empty() {
                    ContentOutcome::Answer
                } else {
                    ContentOutcome::None
                }
            }
            _ => ContentOutcome::None,
        }
    }

    fn scan_content_array(content: &[Value], key_hint: Option<&str>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;
        for block in content {
            outcome = merge_content_outcome(outcome, scan_content_value(block, key_hint));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }
        outcome
    }

    fn scan_content_object(map: &serde_json::Map<String, Value>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;

        if let Some(block_type) = map.get("type").and_then(|value| value.as_str()) {
            let compact = super::status_classifier::normalize_stop_reason(block_type)
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>();
            if is_non_terminal_tool_type(compact.as_str()) {
                return ContentOutcome::ToolCall;
            }
        }

        for (key, value) in map {
            if key.eq_ignore_ascii_case("type") {
                continue;
            }

            if is_textual_content_key(key)
                && value.as_str().is_some_and(|text| !text.trim().is_empty())
            {
                outcome = merge_content_outcome(outcome, ContentOutcome::Answer);
                continue;
            }

            outcome = merge_content_outcome(outcome, scan_content_value(value, Some(key.as_str())));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }

        outcome
    }

    let Some(result_obj) = result.as_object() else {
        return false;
    };

    scan_content_object(result_obj) == ContentOutcome::Answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ── normalize_stop_reason ──────────────────────────────────────────

    #[test]
    fn normalize_camel_case() {
        assert_eq!(normalize_stop_reason("endTurn"), "end_turn");
    }

    #[test]
    fn normalize_screaming_snake() {
        assert_eq!(normalize_stop_reason("END_TURN"), "end_turn");
    }

    #[test]
    fn normalize_kebab_case() {
        assert_eq!(normalize_stop_reason("end-turn"), "end_turn");
    }

    #[test]
    fn normalize_space_separated() {
        assert_eq!(normalize_stop_reason("end turn"), "end_turn");
    }

    #[test]
    fn normalize_mixed_separators() {
        assert_eq!(
            normalize_stop_reason("max_Turn-Requests"),
            "max_turn_requests"
        );
    }

    #[test]
    fn normalize_leading_trailing_whitespace() {
        assert_eq!(normalize_stop_reason("  endTurn  "), "end_turn");
    }

    // ── stop_reason_indicates_turn_complete ─────────────────────────

    #[test]
    fn end_turn_is_complete() {
        assert!(stop_reason_indicates_turn_complete("end_turn"));
        assert!(stop_reason_indicates_turn_complete("endTurn"));
        assert!(stop_reason_indicates_turn_complete("END_TURN"));
        assert!(stop_reason_indicates_turn_complete("end-turn"));
    }

    #[test]
    fn max_tokens_is_complete() {
        assert!(stop_reason_indicates_turn_complete("max_tokens"));
        assert!(stop_reason_indicates_turn_complete("maxTokens"));
    }

    #[test]
    fn max_turn_requests_is_complete() {
        assert!(stop_reason_indicates_turn_complete("max_turn_requests"));
        assert!(stop_reason_indicates_turn_complete("maxTurnRequests"));
    }

    #[test]
    fn refusal_is_complete() {
        assert!(stop_reason_indicates_turn_complete("refusal"));
    }

    #[test]
    fn completed_is_complete() {
        assert!(stop_reason_indicates_turn_complete("completed"));
    }

    #[test]
    fn context_limit_is_complete() {
        assert!(stop_reason_indicates_turn_complete("context_limit"));
        assert!(stop_reason_indicates_turn_complete("contextLimit"));
    }

    #[test]
    fn stop_sequence_is_complete() {
        assert!(stop_reason_indicates_turn_complete("stop_sequence"));
        assert!(stop_reason_indicates_turn_complete("stopSequence"));
    }

    #[test]
    fn tool_use_is_not_complete() {
        assert!(!stop_reason_indicates_turn_complete("tool_use"));
    }

    #[test]
    fn unknown_stop_reason_is_not_complete() {
        assert!(!stop_reason_indicates_turn_complete("something_else"));
    }

    // ── stop_reason_indicates_turn_active ────────────────────────────

    #[test]
    fn tool_use_is_active() {
        assert!(stop_reason_indicates_turn_active("tool_use"));
        assert!(stop_reason_indicates_turn_active("toolUse"));
    }

    #[test]
    fn function_call_is_active() {
        assert!(stop_reason_indicates_turn_active("function_call"));
        assert!(stop_reason_indicates_turn_active("functionCall"));
    }

    #[test]
    fn in_progress_is_active() {
        assert!(stop_reason_indicates_turn_active("in_progress"));
        assert!(stop_reason_indicates_turn_active("inProgress"));
    }

    #[test]
    fn end_turn_is_not_active() {
        assert!(!stop_reason_indicates_turn_active("end_turn"));
    }

    // ── session_update_indicates_turn_complete ──────────────────────

    #[test]
    fn session_complete_is_complete() {
        assert!(session_update_indicates_turn_complete("session_complete"));
        assert!(session_update_indicates_turn_complete("sessionComplete"));
    }

    #[test]
    fn waiting_for_input_is_complete() {
        assert!(session_update_indicates_turn_complete("waiting_for_input"));
        assert!(session_update_indicates_turn_complete("waitingForInput"));
    }

    #[test]
    fn idle_is_complete() {
        assert!(session_update_indicates_turn_complete("idle"));
    }

    #[test]
    fn running_is_not_session_complete() {
        assert!(!session_update_indicates_turn_complete("running"));
    }

    // ── session_update_indicates_turn_active ────────────────────────

    #[test]
    fn running_is_active() {
        assert!(session_update_indicates_turn_active("running"));
    }

    #[test]
    fn thinking_is_active() {
        assert!(session_update_indicates_turn_active("thinking"));
    }

    #[test]
    fn idle_is_not_active() {
        assert!(!session_update_indicates_turn_active("idle"));
    }

    // ── raw_json_contains_turn_complete_marker ──────────────────────

    #[test]
    fn deep_nested_stop_reason_end_turn() {
        let json = json!({
            "result": {
                "data": {
                    "stopReason": "end_turn"
                }
            }
        });
        assert!(raw_json_contains_turn_complete_marker(&json));
    }

    #[test]
    fn deep_nested_session_update_idle() {
        let json = json!({
            "params": {
                "sessionUpdate": "idle"
            }
        });
        assert!(raw_json_contains_turn_complete_marker(&json));
    }

    #[test]
    fn array_with_stop_reason() {
        let json = json!([
            {"stopReason": "end_turn"},
            {"other": "data"}
        ]);
        assert!(raw_json_contains_turn_complete_marker(&json));
    }

    #[test]
    fn no_idle_markers() {
        let json = json!({
            "result": {
                "stopReason": "tool_use"
            }
        });
        assert!(!raw_json_contains_turn_complete_marker(&json));
    }

    // ── raw_json_contains_turn_active_marker ────────────────────────

    #[test]
    fn deep_nested_stop_reason_tool_use_active() {
        let json = json!({
            "result": {
                "stopReason": "tool_use"
            }
        });
        assert!(raw_json_contains_turn_active_marker(&json));
    }

    #[test]
    fn session_update_running_active() {
        let json = json!({
            "params": {
                "sessionUpdate": "running"
            }
        });
        assert!(raw_json_contains_turn_active_marker(&json));
    }

    #[test]
    fn no_active_markers() {
        let json = json!({
            "result": {
                "stopReason": "end_turn"
            }
        });
        assert!(!raw_json_contains_turn_active_marker(&json));
    }

    // ── result_contains_non_tool_answer_content ─────────────────────

    #[test]
    fn text_only_result_is_answer() {
        let result = json!({
            "content": [
                {"type": "text", "text": "Hello world"}
            ]
        });
        assert!(result_contains_non_tool_answer_content(&result));
    }

    #[test]
    fn tool_use_result_is_not_answer() {
        let result = json!({
            "content": [
                {"type": "tool_use", "name": "bash", "input": {"command": "ls"}}
            ]
        });
        assert!(!result_contains_non_tool_answer_content(&result));
    }

    #[test]
    fn mixed_tool_and_text_is_tool() {
        // If there's any tool call, it takes precedence over text.
        let result = json!({
            "content": [
                {"type": "text", "text": "Let me run that."},
                {"type": "tool_use", "name": "bash", "input": {"command": "ls"}}
            ]
        });
        assert!(!result_contains_non_tool_answer_content(&result));
    }

    #[test]
    fn nested_output_text_is_answer() {
        let result = json!({
            "output": [
                {"type": "message", "content": [
                    {"type": "output_text", "text": "The answer is 42."}
                ]}
            ]
        });
        assert!(result_contains_non_tool_answer_content(&result));
    }

    #[test]
    fn empty_result_is_not_answer() {
        let result = json!({});
        assert!(!result_contains_non_tool_answer_content(&result));
    }

    #[test]
    fn empty_text_is_not_answer() {
        let result = json!({
            "content": [
                {"type": "text", "text": "   "}
            ]
        });
        assert!(!result_contains_non_tool_answer_content(&result));
    }

    #[test]
    fn function_call_result_is_not_answer() {
        let result = json!({
            "content": [
                {"type": "function_call", "name": "read_file", "arguments": "{}"}
            ]
        });
        assert!(!result_contains_non_tool_answer_content(&result));
    }

    #[test]
    fn computer_use_result_is_not_answer() {
        let result = json!({
            "content": [
                {"type": "computer_use", "action": "click"}
            ]
        });
        assert!(!result_contains_non_tool_answer_content(&result));
    }

    #[test]
    fn wrapped_output_text_is_answer() {
        let result = json!({
            "output": {
                "type": "message",
                "output_text": "Summary of results"
            }
        });
        assert!(result_contains_non_tool_answer_content(&result));
    }

    #[test]
    fn wrapped_tool_use_is_not_answer() {
        let result = json!({
            "output": {
                "type": "function_call_output",
                "content": "result data"
            }
        });
        assert!(!result_contains_non_tool_answer_content(&result));
    }

    // ── classify_status_from_known_paths ───────────────────────────

    #[test]
    fn known_paths_top_level_stop_reason_end_turn() {
        let json = json!({"stopReason": "end_turn"});
        assert_eq!(
            classify_status_from_known_paths(&json),
            Some(TaskState::Paused)
        );
    }

    #[test]
    fn known_paths_top_level_stop_reason_tool_use() {
        let json = json!({"stopReason": "tool_use"});
        assert_eq!(
            classify_status_from_known_paths(&json),
            Some(TaskState::Running)
        );
    }

    #[test]
    fn known_paths_top_level_session_update_idle() {
        let json = json!({"sessionUpdate": "idle"});
        assert_eq!(
            classify_status_from_known_paths(&json),
            Some(TaskState::Paused)
        );
    }

    #[test]
    fn known_paths_top_level_session_update_running() {
        let json = json!({"sessionUpdate": "running"});
        assert_eq!(
            classify_status_from_known_paths(&json),
            Some(TaskState::Running)
        );
    }

    #[test]
    fn known_paths_params_update_stop_reason() {
        let json = json!({
            "params": {
                "update": {
                    "stopReason": "end_turn"
                }
            }
        });
        assert_eq!(
            classify_status_from_known_paths(&json),
            Some(TaskState::Paused)
        );
    }

    #[test]
    fn known_paths_params_update_session_update() {
        let json = json!({
            "params": {
                "update": {
                    "sessionUpdate": "waiting_for_input"
                }
            }
        });
        assert_eq!(
            classify_status_from_known_paths(&json),
            Some(TaskState::Paused)
        );
    }

    #[test]
    fn known_paths_result_stop_reason() {
        let json = json!({
            "result": {
                "stopReason": "end_turn"
            }
        });
        assert_eq!(
            classify_status_from_known_paths(&json),
            Some(TaskState::Paused)
        );
    }

    #[test]
    fn known_paths_response_stop_reason() {
        let json = json!({
            "response": {
                "stopReason": "completed"
            }
        });
        assert_eq!(
            classify_status_from_known_paths(&json),
            Some(TaskState::Paused)
        );
    }

    #[test]
    fn known_paths_snake_case_stop_reason() {
        let json = json!({
            "result": {
                "stop_reason": "end_turn"
            }
        });
        assert_eq!(
            classify_status_from_known_paths(&json),
            Some(TaskState::Paused)
        );
    }

    #[test]
    fn known_paths_update_without_params() {
        let json = json!({
            "update": {
                "stopReason": "end_turn"
            }
        });
        assert_eq!(
            classify_status_from_known_paths(&json),
            Some(TaskState::Paused)
        );
    }

    #[test]
    fn known_paths_deeply_nested_not_found() {
        // stopReason buried inside data/inner is NOT at a known path.
        let json = json!({
            "response": {
                "data": {
                    "inner": {
                        "stopReason": "end_turn"
                    }
                }
            }
        });
        assert_eq!(classify_status_from_known_paths(&json), None);
    }

    #[test]
    fn known_paths_content_block_stop_reason_not_found() {
        // stopReason inside a content array block is NOT a status signal.
        let json = json!({
            "result": {
                "content": [
                    {
                        "type": "tool_use",
                        "stopReason": "end_turn"
                    }
                ]
            }
        });
        assert_eq!(classify_status_from_known_paths(&json), None);
    }

    #[test]
    fn known_paths_empty_object() {
        assert_eq!(classify_status_from_known_paths(&json!({})), None);
    }

    #[test]
    fn known_paths_non_object() {
        assert_eq!(classify_status_from_known_paths(&json!("string")), None);
        assert_eq!(classify_status_from_known_paths(&json!(42)), None);
        assert_eq!(classify_status_from_known_paths(&json!(null)), None);
    }

    #[test]
    fn known_paths_unknown_stop_reason_returns_none() {
        // An unrecognised stop reason at a known path should not emit a status.
        let json = json!({"stopReason": "some_unknown_reason"});
        assert_eq!(classify_status_from_known_paths(&json), None);
    }
}
