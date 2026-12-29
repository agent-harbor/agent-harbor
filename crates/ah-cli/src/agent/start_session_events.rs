// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mapping of a launch's agent events to the session events and statuses
//! of the REST contract.

/// Convert SessionEvent to SessionEvent for task manager socket forwarding.
///
/// This function is based on the implementation in ah-tui/src/acp_client.rs
/// and performs the same conversions. Returns None for events that don't have
/// a corresponding SessionEvent representation.
pub(super) fn task_event_to_session_event(
    _session_id: &str,
    event: &ah_core::task_manager::SessionEvent,
) -> Option<ah_rest_api_contract::types::SessionEvent> {
    use ah_core::task_manager::SessionEvent as CoreSessionEvent;
    use ah_rest_api_contract::types::{SessionEvent as ApiSessionEvent, SessionLogLevel};

    match event {
        CoreSessionEvent::Thought {
            thought,
            reasoning,
            ts,
        } => Some(ApiSessionEvent::thought(
            thought.clone(),
            reasoning.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::Status { status, ts } => Some(ApiSessionEvent::status(
            map_task_state_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::Log {
            level,
            message,
            tool_execution_id,
            ts,
        } => Some(ApiSessionEvent::log(
            map_log_level_to_session_level(level),
            message.clone(),
            tool_execution_id.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::ToolUse {
            tool_name,
            tool_args,
            tool_execution_id,
            status,
            ts,
        } => Some(ApiSessionEvent::tool_use(
            tool_name.clone(),
            tool_args.to_string(),
            tool_execution_id.clone(),
            map_tool_status_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::ToolResult {
            tool_name,
            tool_output,
            tool_execution_id,
            status,
            ts,
        } => Some(ApiSessionEvent::tool_result(
            tool_name.clone(),
            tool_output.clone(),
            tool_execution_id.clone(),
            map_tool_status_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::FileEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
            ts,
        } => Some(ApiSessionEvent::file_edit(
            file_path.clone(),
            *lines_added,
            *lines_removed,
            description.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::FileRead { file_path, ts } => Some(ApiSessionEvent::file_read(
            file_path.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::UserInput { .. } => None,
        CoreSessionEvent::SandboxCommandStarted {
            execution_id,
            command,
            ts,
            ..
        } => Some(ApiSessionEvent::log(
            SessionLogLevel::Info,
            format!("[sandbox] Starting {}: {}", execution_id, command),
            Some(execution_id.clone()),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            ts,
            ..
        } => Some(ApiSessionEvent::log(
            SessionLogLevel::Info,
            format!(
                "[sandbox] Completed {}: exit code {:?}",
                execution_id, exit_code
            ),
            Some(execution_id.clone()),
            ts.timestamp_millis() as u64,
        )),
        // RawAcpMessage status re-classification is intentionally disabled. The ACP bridge
        // already emits authoritative `SessionEvent::Status` events via prompt response
        // matching and translation. Re-parsing raw JSON here with recursive scanning could
        // find false `stopReason` values buried in content blocks and produce incorrect
        // status transitions (e.g. marking a session as Failed when a content block merely
        // contains the word "failed" as data).
        CoreSessionEvent::RawAcpMessage { .. } => None,
        CoreSessionEvent::SubAgent { .. }
        | CoreSessionEvent::Delegation { .. }
        | CoreSessionEvent::Orchestration { .. }
        | CoreSessionEvent::ContextFiles { .. } => None,
        CoreSessionEvent::WorkspacePrepared {
            working_dir,
            working_copy,
            provider,
            ts,
        } => Some(ApiSessionEvent::workspace_ready(
            &working_dir.to_string_lossy(),
            working_copy,
            provider,
            ts.timestamp_millis() as u64,
        )),
        // Fine-grained command trace events are not forwarded to REST API
        CoreSessionEvent::CommandStart { .. }
        | CoreSessionEvent::CommandChunk { .. }
        | CoreSessionEvent::CommandEnd { .. }
        | CoreSessionEvent::FileWrite { .. } => None,
        // AgentMessage events from PTY stream processing are not forwarded to REST API
        CoreSessionEvent::AgentMessage { .. } => None,
        // Plan and context usage events - convert to REST API format
        CoreSessionEvent::Plan {
            entries,
            is_update,
            ts,
        } => {
            let api_entries: Vec<ah_rest_api_contract::types::SessionPlanEntry> = entries
                .iter()
                .map(|e| {
                    let status_str = match e.status {
                        ah_core::task_manager::PlanEntryStatus::Pending => "pending",
                        ah_core::task_manager::PlanEntryStatus::InProgress => "in_progress",
                        ah_core::task_manager::PlanEntryStatus::Completed => "completed",
                    };
                    let priority_str = match e.priority {
                        Some(1) => "high",
                        Some(2) => "medium",
                        Some(3) => "low",
                        _ => "medium",
                    };
                    ah_rest_api_contract::types::SessionPlanEntry {
                        content: e.content.as_bytes().to_vec(),
                        priority: priority_str.as_bytes().to_vec(),
                        status: status_str.as_bytes().to_vec(),
                    }
                })
                .collect();
            Some(ApiSessionEvent::plan(
                api_entries,
                *is_update,
                ts.timestamp_millis() as u64,
            ))
        }
        CoreSessionEvent::TurnComplete {
            stop_reason,
            input_tokens,
            output_tokens,
            ts,
        } => Some(ApiSessionEvent::turn_complete(
            stop_reason,
            *input_tokens,
            *output_tokens,
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::LlmRequest {
            model,
            message_count,
            response_summary,
            has_tool_calls,
            usage,
            serving_credential_account,
            is_session_tied,
            ts,
        } => Some(ApiSessionEvent::LlmRequest(
            ah_rest_api_contract::types::SessionLlmRequestEvent {
                model: model.clone().into_bytes(),
                message_count: *message_count,
                response_summary: response_summary.clone().into_bytes(),
                has_tool_calls: *has_tool_calls,
                usage: usage
                    .as_deref()
                    .map(ah_rest_api_contract::types::TokenUsage::from)
                    .map(std::sync::Arc::new),
                serving_credential_account: serving_credential_account
                    .as_ref()
                    .map(|a| a.clone().into_bytes()),
                is_session_tied: *is_session_tied,
                timestamp: ts.timestamp_millis() as u64,
                capture: None,
            },
        )),
        CoreSessionEvent::AgentQuestion {
            request,
            kind,
            prompt,
            options,
            ts,
        } => Some(ApiSessionEvent::agent_question(
            request.clone(),
            *kind,
            prompt.clone(),
            options,
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::SessionAccount { event, ts } => Some(
            ApiSessionEvent::from_account_event(event, ts.timestamp_millis() as u64),
        ),
        CoreSessionEvent::PriorityChanged { from, to, by, ts } => Some(
            ApiSessionEvent::priority_changed(*from, *to, by, ts.timestamp_millis() as u64),
        ),
        CoreSessionEvent::LlmUsage { record, .. } => Some(ApiSessionEvent::LlmUsage(
            ah_rest_api_contract::SessionLlmUsageEvent::from(&**record),
        )),
        CoreSessionEvent::AgentSessionReport { report, .. } => {
            Some(ApiSessionEvent::AgentSessionReport(
                ah_rest_api_contract::SessionAgentSessionReportEvent::from(report),
            ))
        } // Resolved in the viewing process; it has no wire form.
        CoreSessionEvent::CostLineage { .. }
        // The published prevented-halts level (PHM-AREQ1) travels the other
        // way: a host publishes it TO a view, which never re-emits it.
        | CoreSessionEvent::PreventedHalts { .. } => None,
    }
}

/// Classify a RawAcpMessage as a terminal session status.
///
/// **Deprecated**: This function is intentionally no longer called from
/// `task_event_to_session_event`. The ACP bridge emits authoritative `Status`
/// events and re-parsing raw JSON with recursive scanning can produce false
/// positives from content blocks. Kept for reference and unit-test coverage of
/// the classification logic itself.
#[allow(dead_code)]
pub(super) fn raw_acp_terminal_session_status(
    raw_json: &str,
    method: Option<&str>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    let method_matches = method
        .map(|value| {
            let normalized = value.trim().to_ascii_lowercase();
            normalized.is_empty() || normalized.starts_with("session/update")
        })
        .unwrap_or(true);
    if !method_matches {
        return None;
    }

    let value = serde_json::from_str::<serde_json::Value>(raw_json).ok()?;
    raw_json_terminal_status(&value).or_else(|| raw_json_prompt_answer_status(&value, method))
}

#[allow(dead_code)]
fn raw_json_terminal_status(
    value: &serde_json::Value,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    match value {
        serde_json::Value::Object(map) => {
            let mut saw_completed = false;
            let mut saw_failed = false;
            let mut saw_paused = false;
            for (key, nested) in map {
                if key.eq_ignore_ascii_case("stopReason") || key.eq_ignore_ascii_case("stop_reason")
                {
                    if let Some(raw_reason) = nested.as_str() {
                        match stop_reason_to_terminal_status(raw_reason) {
                            Some(SessionStatus::Cancelled) => {
                                return Some(SessionStatus::Cancelled);
                            }
                            Some(SessionStatus::Failed) => saw_failed = true,
                            Some(SessionStatus::Completed) => saw_completed = true,
                            Some(SessionStatus::Paused) => saw_paused = true,
                            _ => {}
                        }
                    }
                }

                if (key.eq_ignore_ascii_case("sessionUpdate")
                    || key.eq_ignore_ascii_case("session_update"))
                    && nested.as_str().is_some()
                {
                    if let Some(update) = nested.as_str() {
                        match session_update_to_terminal_status(update, Some(map)) {
                            Some(SessionStatus::Cancelled) => {
                                return Some(SessionStatus::Cancelled);
                            }
                            Some(SessionStatus::Failed) => saw_failed = true,
                            Some(SessionStatus::Completed) => saw_completed = true,
                            Some(SessionStatus::Paused) => saw_paused = true,
                            _ => {}
                        }
                    }
                }

                match raw_json_terminal_status(nested) {
                    Some(SessionStatus::Cancelled) => return Some(SessionStatus::Cancelled),
                    Some(SessionStatus::Failed) => saw_failed = true,
                    Some(SessionStatus::Completed) => saw_completed = true,
                    Some(SessionStatus::Paused) => saw_paused = true,
                    _ => {}
                }
            }

            if saw_failed {
                Some(SessionStatus::Failed)
            } else if saw_completed {
                Some(SessionStatus::Completed)
            } else if saw_paused {
                Some(SessionStatus::Paused)
            } else {
                None
            }
        }
        serde_json::Value::Array(items) => {
            let mut saw_completed = false;
            let mut saw_failed = false;
            let mut saw_paused = false;
            for nested in items {
                match raw_json_terminal_status(nested) {
                    Some(SessionStatus::Cancelled) => return Some(SessionStatus::Cancelled),
                    Some(SessionStatus::Failed) => saw_failed = true,
                    Some(SessionStatus::Completed) => saw_completed = true,
                    Some(SessionStatus::Paused) => saw_paused = true,
                    _ => {}
                }
            }
            if saw_failed {
                Some(SessionStatus::Failed)
            } else if saw_completed {
                Some(SessionStatus::Completed)
            } else if saw_paused {
                Some(SessionStatus::Paused)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[allow(dead_code)]
fn raw_json_prompt_answer_status(
    value: &serde_json::Value,
    method: Option<&str>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    // Prompt answers are JSON-RPC responses (`id` + `result`) with no method.
    if method.is_some_and(|value| !value.trim().is_empty()) {
        return None;
    }

    let map = value.as_object()?;
    if map.get("id").is_none() || map.get("result").is_none() {
        return None;
    }
    if map.get("error").is_some_and(|value| !value.is_null()) {
        return None;
    }
    if map.get("method").is_some_and(|value| !value.is_null()) {
        return None;
    }
    // stopReason-based mapping remains authoritative.
    if raw_json_terminal_status(value).is_some() {
        return None;
    }

    if map.get("result").is_some_and(result_contains_non_tool_answer_content) {
        // Prompt answer without stopReason maps to Paused (idle-repromptable).
        // Completed is reserved for process exit to avoid blocking reprompt transitions.
        Some(SessionStatus::Paused)
    } else {
        None
    }
}

#[allow(dead_code)]
fn result_contains_non_tool_answer_content(result: &serde_json::Value) -> bool {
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
        matches!(
            compact_type,
            "tooluse"
                | "toolcall"
                | "functioncall"
                | "functiontoolcall"
                | "computeruse"
                | "computercall"
                | "mcpcall"
        )
    }

    fn is_textual_content_key(key: &str) -> bool {
        let compact = normalize_stop_reason(key)
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect::<String>();
        matches!(compact.as_str(), "text" | "outputtext" | "content")
    }

    fn scan_content_value(value: &serde_json::Value, key_hint: Option<&str>) -> ContentOutcome {
        match value {
            serde_json::Value::Array(items) => scan_content_array(items, key_hint),
            serde_json::Value::Object(map) => scan_content_object(map),
            serde_json::Value::String(text) => {
                if key_hint.is_some_and(is_textual_content_key) && !text.trim().is_empty() {
                    ContentOutcome::Answer
                } else {
                    ContentOutcome::None
                }
            }
            _ => ContentOutcome::None,
        }
    }

    fn scan_content_array(content: &[serde_json::Value], key_hint: Option<&str>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;
        for block in content {
            outcome = merge_content_outcome(outcome, scan_content_value(block, key_hint));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }
        outcome
    }

    fn scan_content_object(map: &serde_json::Map<String, serde_json::Value>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;

        if let Some(block_type) = map.get("type").and_then(|value| value.as_str()) {
            let compact = normalize_stop_reason(block_type)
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

#[allow(dead_code)]
fn stop_reason_to_terminal_status(
    value: &str,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        // Non-terminal stop reasons should keep the task running.
        "tooluse" => None,
        // Explicit cancellation should map to cancelled status.
        "cancelled" | "canceled" => Some(SessionStatus::Cancelled),
        // Explicit failures should map to failed status.
        "failed" | "error" | "aborted" => Some(SessionStatus::Failed),
        // Turn-complete stop reasons map to Paused (idle-repromptable).
        // We use Paused (not Completed) because the TUI treats Completed as a
        // sticky final state that blocks subsequent Running transitions on reprompt.
        // Only process exit should emit Completed.
        "endturn" | "maxtokens" | "maxturnrequests" | "refusal" | "completed" | "contextlimit"
        | "stopsequence" => Some(SessionStatus::Paused),
        // Unknown stop reasons default to idle-repromptable.
        _ => Some(SessionStatus::Paused),
    }
}

#[allow(dead_code)]
fn session_update_to_terminal_status(
    value: &str,
    context: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        // Turn-complete / idle session updates map to Paused (idle-repromptable).
        // We use Paused (not Completed) because the TUI treats Completed as a
        // sticky final state that blocks Running transitions on reprompt.
        "sessioncomplete"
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
        | "readyforreprompt" => Some(SessionStatus::Paused),
        // Access point emits session_ended with success/exitCode metadata.
        "sessionended" => {
            if let Some(map) = context {
                if let Some(success) = map.get("success").and_then(|v| v.as_bool()) {
                    return Some(if success {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    });
                }
                if let Some(exit_code) = map
                    .get("exitCode")
                    .and_then(|v| v.as_i64())
                    .or_else(|| map.get("exit_code").and_then(|v| v.as_i64()))
                {
                    return Some(if exit_code == 0 {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    });
                }
                if let Some(reason) = map.get("reason").and_then(|v| v.as_str()) {
                    let reason_compact = normalize_stop_reason(reason)
                        .chars()
                        .filter(|ch| ch.is_ascii_alphanumeric())
                        .collect::<String>();
                    if matches!(
                        reason_compact.as_str(),
                        "cancelled" | "canceled" | "sessioncancelled" | "sessioncanceled"
                    ) {
                        return Some(SessionStatus::Cancelled);
                    }
                    if matches!(
                        reason_compact.as_str(),
                        "failed"
                            | "error"
                            | "processerror"
                            | "sessionfailed"
                            | "sessionerror"
                            | "aborted"
                    ) {
                        return Some(SessionStatus::Failed);
                    }
                }
            }
            Some(SessionStatus::Completed)
        }
        // Explicit cancellation/failure updates.
        "cancelled" | "canceled" | "sessioncancelled" | "sessioncanceled" => {
            Some(SessionStatus::Cancelled)
        }
        "failed" | "error" | "sessionfailed" | "sessionerror" | "aborted" => {
            Some(SessionStatus::Failed)
        }
        _ => None,
    }
}

fn normalize_stop_reason(value: &str) -> String {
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

/// Map TaskState to SessionStatus
fn map_task_state_to_session_status(
    state: &ah_domain_types::TaskState,
) -> ah_rest_api_contract::types::SessionStatus {
    use ah_domain_types::TaskState;
    use ah_rest_api_contract::types::SessionStatus;

    match state {
        TaskState::Draft => SessionStatus::Queued,
        TaskState::Queued => SessionStatus::Queued,
        TaskState::Provisioning => SessionStatus::Provisioning,
        TaskState::Running => SessionStatus::Running,
        TaskState::Pausing => SessionStatus::Pausing,
        TaskState::Paused => SessionStatus::Paused,
        TaskState::Resuming => SessionStatus::Resuming,
        TaskState::Stopping => SessionStatus::Stopping,
        TaskState::Stopped => SessionStatus::Stopped,
        TaskState::Completed => SessionStatus::Completed,
        TaskState::Failed => SessionStatus::Failed,
        TaskState::Cancelled => SessionStatus::Cancelled,
        TaskState::Merged => SessionStatus::Completed,
    }
}

/// Map LogLevel to SessionLogLevel
fn map_log_level_to_session_level(
    level: &ah_domain_types::LogLevel,
) -> ah_rest_api_contract::types::SessionLogLevel {
    use ah_domain_types::LogLevel;
    use ah_rest_api_contract::types::SessionLogLevel;

    match level {
        LogLevel::Error => SessionLogLevel::Error,
        LogLevel::Warn => SessionLogLevel::Warn,
        LogLevel::Info => SessionLogLevel::Info,
        LogLevel::Debug => SessionLogLevel::Debug,
        LogLevel::Trace => SessionLogLevel::Debug,
    }
}

/// Map ToolStatus to SessionToolStatus
fn map_tool_status_to_session_status(
    status: &ah_domain_types::task::ToolStatus,
) -> ah_rest_api_contract::types::SessionToolStatus {
    use ah_domain_types::task::ToolStatus;
    use ah_rest_api_contract::types::SessionToolStatus;

    match status {
        ToolStatus::Started => SessionToolStatus::Started,
        ToolStatus::Completed => SessionToolStatus::Completed,
        ToolStatus::Failed => SessionToolStatus::Failed,
    }
}
