// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared ACP translation helpers used by the REST gateway, CLI access-point
//! bridge, and TUI clients.
//!
//! The goal is to keep a single, well-tested mapping between Harbor task/session
//! events and ACP `SessionUpdate` notifications so transports (WS/UDS/stdio/REST)
//! stay in sync. All translators attach the original event payload in `_meta`
//! to preserve fidelity for downstream consumers.

pub mod parsing;
pub mod status_classifier;
pub mod translation;

pub use parsing::{
    AcpMessage, AcpParseError, extract_session_id, is_terminal_create, parse_acp_message,
};
pub use translation::acp_message_to_session_events;

use agent_client_protocol::{
    ContentBlock, SessionId, SessionNotification, SessionUpdate, TextContent, ToolCall, ToolCallId,
    ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use ah_core::task_manager::SessionEvent as CoreSessionEvent;
use ah_domain_types::task::ToolStatus as DomainToolStatus;
use ah_rest_api_contract::{
    Session, SessionDiffEvent, SessionEvent as ApiSessionEvent, SessionFileEditEvent,
    SessionLogEvent, SessionStatus, SessionStatusEvent, SessionThoughtEvent,
    SessionToolResultEvent, SessionToolStatus, SessionToolUseEvent,
};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
};

/// Convert a REST `SessionEvent` into an ACP `SessionNotification`.
pub fn session_event_to_notification(
    session_id: &str,
    event: &ApiSessionEvent,
) -> SessionNotification {
    let meta = Some(session_event_meta(event));
    let update = match event {
        ApiSessionEvent::Status(evt) => status_update(evt),
        ApiSessionEvent::Log(evt) => log_update(evt),
        ApiSessionEvent::Error(evt) => {
            agent_chunk(&format!("ERROR: {}", bytes_to_string(&evt.message)))
        }
        ApiSessionEvent::Thought(evt) => thought_update(evt),
        ApiSessionEvent::ToolUse(evt) => tool_use_update(evt),
        ApiSessionEvent::ToolResult(evt) => tool_result_update(evt),
        ApiSessionEvent::FileEdit(evt) => file_edit_update(evt),
        ApiSessionEvent::FileRead(evt) => file_read_update(evt),
        ApiSessionEvent::Diff(evt) => diff_update(evt),
        ApiSessionEvent::UserInput(evt) => {
            agent_chunk(&format!("USER: {}", bytes_to_string(&evt.content)))
        }
        ApiSessionEvent::Plan(evt) => {
            let entries: Vec<String> = evt
                .entries
                .iter()
                .map(|e| {
                    format!(
                        "- [{}] {}",
                        bytes_to_string(&e.status),
                        bytes_to_string(&e.content)
                    )
                })
                .collect();
            agent_chunk(&format!("PLAN:\n{}", entries.join("\n")))
        }
        ApiSessionEvent::TurnComplete(evt) => {
            let stop_reason = String::from_utf8_lossy(&evt.stop_reason);
            agent_chunk(&format!(
                "TURN_COMPLETE: {} ({}/{} tokens)",
                stop_reason, evt.input_tokens, evt.output_tokens
            ))
        }
        ApiSessionEvent::Workspace(evt) => {
            let status = match evt.status {
                ah_rest_api_contract::types::WorkspaceStatus::Provisioning => "provisioning",
                ah_rest_api_contract::types::WorkspaceStatus::Ready => "ready",
                ah_rest_api_contract::types::WorkspaceStatus::Error => "error",
            };
            let path = evt.mount_path.as_ref().map(|p| bytes_to_string(p)).unwrap_or_default();
            agent_chunk(&format!("WORKSPACE: {} ({})", status, path))
        }
        ApiSessionEvent::SubAgent(evt) => agent_chunk(&format!(
            "[sub-agent {}] inner: {}",
            bytes_to_string(&evt.sub_agent_id),
            bytes_to_string(&evt.inner_event),
        )),
        ApiSessionEvent::Delegation(evt) => agent_chunk(&format!(
            "[delegation] {}: {}",
            bytes_to_string(&evt.kind),
            evt.description.as_ref().map(|d| bytes_to_string(d)).unwrap_or_default()
        )),
        ApiSessionEvent::Orchestration(evt) => agent_chunk(&format!(
            "[orchestration] {}: {}",
            bytes_to_string(&evt.kind),
            evt.description.as_ref().map(|d| bytes_to_string(d)).unwrap_or_default()
        )),
        ApiSessionEvent::LlmRequest(evt) => {
            let token_summary = evt
                .usage
                .as_ref()
                .and_then(|usage| usage.input_tokens.zip(usage.output_tokens))
                .map(|(input_tokens, output_tokens)| {
                    format!("{input_tokens}/{output_tokens} tokens")
                })
                .unwrap_or_else(|| "tokens unavailable".to_string());
            agent_chunk(&format!(
                "[llm_request] {} ({}, session_tied={})",
                bytes_to_string(&evt.model),
                token_summary,
                evt.is_session_tied,
            ))
        }
        ApiSessionEvent::AgentSessionReport(evt) => agent_chunk(&format!(
            "[agent_session_report] {} {}",
            bytes_to_string(&evt.agent),
            bytes_to_string(&evt.native_session_id),
        )),
        // A hop carrier, folded into its usage record before it is stored.
        ApiSessionEvent::LlmUsageTiming(evt) => agent_chunk(&format!(
            "[llm_usage_timing] {}",
            bytes_to_string(&evt.request_id),
        )),
        // The session host's published prevented-halts count (PHM-AREQ1):
        // derived state the peer's display layer holds, forwarded as the
        // level it is.
        ApiSessionEvent::PreventedHalts(evt) => {
            agent_chunk(&format!("[prevented_halts] {}", evt.count))
        }
        // A runner's report to its daemon, never stored or served (Agent
        // Session Supervision §3.3); one that reaches a client is only noted.
        ApiSessionEvent::RunnerReport(_) => agent_chunk("[runner_report]"),
        ApiSessionEvent::ProxyOverloadHold(evt) => agent_chunk(&format!(
            "[provider overload {}] {} hand-offs, held {} ms",
            bytes_to_string(&evt.phase),
            evt.handoffs,
            evt.held_ms
        )),
        ApiSessionEvent::OverloadResume(evt) => {
            agent_chunk(&format!("[overload resume] {}", evt.summary()))
        }
        // A supervision record (Agent Session Supervision §10.1): noted.
        ApiSessionEvent::SessionSupervision(evt) => {
            agent_chunk(&format!("[supervision] {}", bytes_to_string(&evt.phase)))
        }
        // The session's account handoff, which a migration or a seed reads
        // from the recording; a client is only told it was written.
        ApiSessionEvent::SessionAccountHandoff(_) => agent_chunk("[session_account_handoff]"),
        // A command handed to a person and its return (ICH1 D0): noted, like
        // the other waits on a person above.
        ApiSessionEvent::CommandHandedToPerson(evt) => agent_chunk(&format!(
            "[command handed to a person] {}: {}",
            bytes_to_string(&evt.command.id),
            bytes_to_string(&evt.command.reason)
        )),
        ApiSessionEvent::CommandReturned(evt) => agent_chunk(&format!(
            "[command returned] {} ({})",
            bytes_to_string(&evt.command_id),
            match evt.outcome {
                ah_rest_api_contract::CommandReturnOutcome::Exited => "exited",
                ah_rest_api_contract::CommandReturnOutcome::HandedBack => "handed back",
                ah_rest_api_contract::CommandReturnOutcome::Killed => "killed",
            }
        )),
        ApiSessionEvent::LlmUsage(evt) => agent_chunk(&format!(
            "[llm_usage] {} {} ({})",
            bytes_to_string(&evt.model),
            bytes_to_string(&evt.role),
            evt.usage
                .as_ref()
                .and_then(|usage| usage.input_tokens.zip(usage.output_tokens))
                .map(|(input_tokens, output_tokens)| format!(
                    "{input_tokens}/{output_tokens} tokens"
                ))
                .unwrap_or_else(|| "tokens unavailable".to_string()),
        )),
        ApiSessionEvent::ContextFiles(evt) => agent_chunk(&format!(
            "[context] {}: {} files",
            bytes_to_string(&evt.kind),
            evt.total_count
        )),
        ApiSessionEvent::FleetFence(evt) => {
            agent_chunk(&format!("[fleet fence] {}", bytes_to_string(&evt.kind)))
        }
        ApiSessionEvent::FleetHost(evt) => agent_chunk(&format!(
            "[fleet host] {} {}",
            bytes_to_string(&evt.host),
            bytes_to_string(&evt.kind)
        )),
        ApiSessionEvent::SessionStarted(_) => agent_chunk("[session started]"),
        ApiSessionEvent::SessionAwaitingInput(evt) => agent_chunk(&format!(
            "[session awaiting input] {}",
            bytes_to_string(&evt.request)
        )),
        ApiSessionEvent::SessionResumed(evt) => {
            agent_chunk(&format!("[session resumed] {:?}", evt.deliverer))
        }
        ApiSessionEvent::SessionEnded(evt) => {
            agent_chunk(&format!("[session ended] {:?}", evt.outcome))
        }
        ApiSessionEvent::ProxyCredentialRotated(evt) => agent_chunk(&format!(
            "[proxy credential rotated] -> {} (trigger {})",
            bytes_to_string(&evt.account_rotated_to),
            evt.trigger_status
        )),
        ApiSessionEvent::ProxyRateLimitAbsorbed(evt) => agent_chunk(&format!(
            "[proxy rate-limit absorbed] {} attempts, {} ms",
            evt.attempts, evt.cumulative_wait_ms
        )),
        ApiSessionEvent::SpendWarning(evt) => agent_chunk(&format!(
            "[spend warning] {} {} at {}% of {} {} (spent {})",
            bytes_to_string(&evt.scope),
            bytes_to_string(&evt.window),
            evt.soft_warn_percent,
            bytes_to_string(&evt.unit),
            evt.limit,
            evt.spent
        )),
        ApiSessionEvent::BudgetCircuitBreakerTripped(evt) => agent_chunk(&format!(
            "[paused by budget] {} {} {} limit {} reached (spent {})",
            bytes_to_string(&evt.scope),
            bytes_to_string(&evt.window),
            bytes_to_string(&evt.unit),
            evt.limit,
            evt.spent
        )),
        ApiSessionEvent::BudgetOverrideApproved(evt) => agent_chunk(&format!(
            "[budget approved] {} {} {} +{} by {}",
            bytes_to_string(&evt.scope),
            bytes_to_string(&evt.window),
            bytes_to_string(&evt.unit),
            evt.delta,
            bytes_to_string(&evt.approved_by)
        )),
        ApiSessionEvent::BudgetConstraintExpired(evt) => agent_chunk(&format!(
            "[budget hold cleared] {} {} {} no longer blocks",
            bytes_to_string(&evt.scope),
            bytes_to_string(&evt.window),
            bytes_to_string(&evt.unit),
        )),
        ApiSessionEvent::DispatcherRestarted(evt) => agent_chunk(&format!(
            "[dispatcher restarted] campaign {} seq {}",
            bytes_to_string(&evt.campaign_id),
            evt.restart_seq
        )),
        ApiSessionEvent::AntiHaltingResumeConfirmed(evt) => agent_chunk(&format!(
            "[anti-halting resume confirmed] intervention {} stall {}",
            bytes_to_string(&evt.intervention_id),
            bytes_to_string(&evt.stall_type)
        )),
        ApiSessionEvent::SessionLeadershipMigrated(evt) => agent_chunk(&format!(
            "[session leadership migrated] {} -> {} (os {}, flushed seq {})",
            bytes_to_string(&evt.source_executor),
            bytes_to_string(&evt.target_executor),
            bytes_to_string(&evt.target_os),
            evt.flushed_seq
        )),
        ApiSessionEvent::AgentQuestion(evt) => agent_chunk(&format!(
            "[agent question] ({:?}) {}",
            evt.kind,
            bytes_to_string(&evt.prompt)
        )),
        ApiSessionEvent::Participant(evt) => agent_chunk(&format!(
            "[participant {:?}] {} ({})",
            evt.transition,
            bytes_to_string(&evt.display_name),
            bytes_to_string(&evt.participant_id)
        )),
        ApiSessionEvent::ContextInjection(evt) => agent_chunk(&format!(
            "[context injection {:?}] {}",
            evt.tag,
            bytes_to_string(&evt.text)
        )),
        ApiSessionEvent::LoginRequired(evt) => agent_chunk(&format!(
            "[login required] sign in to {}",
            bytes_to_string(&evt.provider)
        )),
        ApiSessionEvent::ApprovalRequired(evt) => agent_chunk(&format!(
            "[approval required] {} (needs {})",
            bytes_to_string(&evt.summary),
            bytes_to_string(&evt.category)
        )),
        // Click-to-open link spans are a client-side source map (M4); ACP has
        // no surface for them, so emit an empty agent chunk (no visible text).
        ApiSessionEvent::LinkSpans(_) => agent_chunk(""),
        ApiSessionEvent::SessionWaitingForRateLimitReset(evt) => agent_chunk(&format!(
            "[rate limit wait-out] {} until {} ({}, {} s)",
            bytes_to_string(&evt.account),
            evt.reset_at_ms,
            bytes_to_string(&evt.mode),
            evt.wait_seconds
        )),
        ApiSessionEvent::SessionRateLimitWaitCompleted(evt) => agent_chunk(&format!(
            "[rate limit wait-out completed] {} ({})",
            bytes_to_string(&evt.account),
            bytes_to_string(&evt.outcome)
        )),
        ApiSessionEvent::SessionAccountSwitched(evt) => agent_chunk(&format!(
            "[account switched] {} -> {} ({})",
            evt.from_account.as_deref().map(bytes_to_string).unwrap_or_default(),
            bytes_to_string(&evt.to_account),
            bytes_to_string(&evt.reason)
        )),
        ApiSessionEvent::PriorityChanged(evt) => agent_chunk(&format!(
            "[priority] {} -> {} (by {})",
            evt.from,
            evt.to,
            bytes_to_string(&evt.by)
        )),
        ApiSessionEvent::LlmTraffic(evt) => agent_chunk(&format!(
            "[llm traffic] {} {} chunk {}/{}",
            bytes_to_string(&evt.exchange_id),
            bytes_to_string(&evt.part),
            evt.chunk_index + 1,
            evt.chunk_count
        )),
        ApiSessionEvent::LlmTrafficCapReached(evt) => agent_chunk(&format!(
            "[llm traffic cap reached] {} of {} bytes captured",
            evt.captured_bytes, evt.max_bytes
        )),
        ApiSessionEvent::ProxySilence(evt) => agent_chunk(&format!(
            "[session silence {}] {} after {} ms",
            bytes_to_string(&evt.state),
            bytes_to_string(&evt.class),
            evt.silent_ms
        )),
        ApiSessionEvent::SessionAwaitingInputKind(evt) => {
            agent_chunk(&format!("[awaiting input] {:?}", evt.kind))
        }
        ApiSessionEvent::ProxyRateLimitAbsorbedReason(evt) => agent_chunk(&format!(
            "[proxy rate-limit absorbed] reason {:?}",
            evt.reason
        )),
        ApiSessionEvent::SessionResumedKind(evt) => {
            agent_chunk(&format!("[session resumed] ended wait {:?}", evt.kind))
        }
        ApiSessionEvent::SessionActivityObservation(evt) => agent_chunk(&format!(
            "[{}] {}",
            bytes_to_string(&evt.name),
            bytes_to_string(&evt.payload)
        )),
        // Badge attribution facts: counts only, never names or fingerprints.
        ApiSessionEvent::SessionGitCommitAttributed(evt) => agent_chunk(&format!(
            "[commit attributed] +{} / -{} lines",
            evt.lines_added, evt.lines_removed
        )),
        ApiSessionEvent::SessionGitCommitPatchId(evt) => agent_chunk(&format!(
            "[commit patch id] {}",
            bytes_to_string(&evt.commit_sha)
        )),
        ApiSessionEvent::SessionGitCommitMessageDigest(evt) => agent_chunk(&format!(
            "[commit message digest] {}",
            bytes_to_string(&evt.commit_sha)
        )),
        ApiSessionEvent::AgentCacheReport(evt) => agent_chunk(&format!(
            "[agent cache report] warm={} expires_at={:?}",
            evt.warm, evt.expires_at
        )),
        ApiSessionEvent::SessionPullRequestAttributed(evt) => agent_chunk(&format!(
            "[pull request attributed] {} #{} {}",
            evt.forge_kind.as_str(),
            evt.pr_number,
            evt.state.as_str()
        )),
        ApiSessionEvent::SessionPullRequestMergeObserved(evt) => agent_chunk(&format!(
            "[pull request merge observed] {} #{} ({})",
            evt.forge_kind.as_str(),
            evt.pr_number,
            evt.evidence.as_str()
        )),
        // The branch name is private badge data; the text leaves it out.
        ApiSessionEvent::SessionPullRequestBaseBranch(evt) => agent_chunk(&format!(
            "[pull request base branch recorded] {} #{}",
            evt.forge_kind.as_str(),
            evt.pr_number
        )),
        ApiSessionEvent::SessionRepoInventorySample(evt) => agent_chunk(&format!(
            "[repository inventory] {} code lines, {} doc lines, {}",
            evt.tracked_code_loc,
            evt.tracked_doc_loc,
            evt.test_count_label()
        )),
        ApiSessionEvent::SessionDeepResearchCompleted(evt) => agent_chunk(&format!(
            "[deep research completed] {}",
            evt.provider.as_str()
        )),
        ApiSessionEvent::InvestigationVerdict(evt) => agent_chunk(&format!(
            "[silence investigation] {} {}",
            bytes_to_string(&evt.verdict),
            bytes_to_string(&evt.mechanism)
        )),
    };

    SessionNotification {
        session_id: SessionId(session_id.into()),
        update,
        meta,
    }
}

/// Convert a TaskManager `CoreSessionEvent` (used by the TUI and mock task managers)
/// into an ACP notification. The mapping mirrors `session_event_to_notification`
/// but operates on higher-level string-based events.
pub fn task_event_to_notification(
    session_id: &str,
    event: &CoreSessionEvent,
) -> SessionNotification {
    let (update, meta) = match event {
        CoreSessionEvent::Status { status, ts } => (
            agent_chunk(&status.to_string()),
            json!({
                "type": "status",
                "status": status,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::Log {
            level,
            message,
            tool_execution_id,
            ts,
        } => (
            agent_chunk(message),
            json!({
                "type": "log",
                "level": level,
                "message": message,
                "toolExecutionId": tool_execution_id,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::Thought {
            thought,
            reasoning,
            ts,
        } => (
            SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::Text(TextContent {
                    annotations: None,
                    text: reasoning
                        .as_ref()
                        .map(|r| format!("{thought}\n\n{r}"))
                        .unwrap_or_else(|| thought.clone()),
                    meta: None,
                }),
            },
            json!({
                "type": "thought",
                "text": thought,
                "reasoning": reasoning,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::ToolUse {
            tool_name,
            tool_args,
            tool_execution_id,
            status,
            ts,
        } => (
            SessionUpdate::ToolCall(ToolCall {
                id: ToolCallId(tool_execution_id.clone().into()),
                title: tool_name.clone(),
                kind: ToolKind::Execute,
                status: tool_status_from_task(status),
                content: Vec::new(),
                locations: Vec::new(),
                raw_input: Some(tool_args.clone()),
                raw_output: None,
                meta: None,
            }),
            json!({
                "type": "tool_use",
                "toolName": tool_name,
                "executionId": tool_execution_id,
                "status": status_string_from_task(status),
                "args": tool_args,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::ToolResult {
            tool_name: _,
            tool_output,
            tool_execution_id,
            status,
            ts,
        } => (
            SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                id: ToolCallId(tool_execution_id.clone().into()),
                fields: ToolCallUpdateFields {
                    status: Some(tool_status_from_task(status)),
                    content: None,
                    locations: None,
                    raw_input: None,
                    raw_output: Some(parse_json_or_string(tool_output)),
                    title: None,
                    kind: None,
                },
                meta: None,
            }),
            json!({
                "type": "tool_result",
                "executionId": tool_execution_id,
                "status": status_string_from_task(status),
                "output": tool_output,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::FileEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
            ts,
        } => (
            agent_chunk(&format!(
                "[file_edit] {} (+{} -{})",
                file_path, lines_added, lines_removed
            )),
            json!({
                "type": "file_edit",
                "path": file_path,
                "added": lines_added,
                "removed": lines_removed,
                "description": description,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::FileRead { file_path, ts } => (
            agent_chunk(&format!("[file_read] {}", file_path)),
            json!({
                "type": "file_read",
                "path": file_path,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::UserInput {
            author,
            content,
            ts,
        } => (
            agent_chunk(&format!("{author}: {content}")),
            json!({
                "type": "user_input",
                "author": author,
                "content": content,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::SandboxCommandStarted {
            execution_id,
            command,
            cwd,
            session_socket_path,
            shell_pid,
            ts,
        } => (
            agent_chunk(&format!("[sandbox] Starting: {command}")),
            json!({
                "type": "sandbox_command_started",
                "executionId": execution_id,
                "command": command,
                "cwd": cwd.as_ref().map(|p| p.display().to_string()),
                "sessionSocketPath": session_socket_path.as_ref().map(|p| p.display().to_string()),
                "shellPid": shell_pid,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            signal,
            stats,
            pipeline_status,
            ts,
        } => (
            agent_chunk(&format!(
                "[sandbox] Completed: {} (exit: {:?})",
                execution_id, exit_code
            )),
            json!({
                "type": "sandbox_command_completed",
                "executionId": execution_id,
                "exitCode": exit_code,
                "signal": signal,
                "stats": {
                    "stdoutBytes": stats.stdout_bytes,
                    "stderrBytes": stats.stderr_bytes,
                    "totalLines": stats.total_lines,
                    "estimatedTokens": stats.estimated_tokens,
                },
                "pipelineStatus": pipeline_status.as_ref().map(|segments| {
                    segments.iter().map(|seg| json!({
                        "command": seg.command,
                        "exitCode": seg.exit_code,
                        "outputBytes": seg.output_bytes,
                    })).collect::<Vec<_>>()
                }),
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::SubAgent {
            sub_agent_id,
            event,
            ..
        } => (
            agent_chunk(&format!("[sub-agent {}] event: {:?}", sub_agent_id, event,)),
            json!({
                "type": "sub_agent",
                "subAgentId": sub_agent_id,
                "innerEvent": serde_json::to_value(event.as_ref()).unwrap_or_default(),
            }),
        ),
        CoreSessionEvent::Delegation {
            kind, description, ..
        } => (
            agent_chunk(&format!(
                "[delegation] {}: {}",
                kind,
                description.as_deref().unwrap_or("")
            )),
            json!({
                "type": "delegation",
                "kind": kind.to_string(),
                "description": description,
            }),
        ),
        CoreSessionEvent::Orchestration {
            kind, description, ..
        } => (
            agent_chunk(&format!(
                "[orchestration] {}: {}",
                kind,
                description.as_deref().unwrap_or("")
            )),
            json!({
                "type": "orchestration",
                "kind": kind.to_string(),
                "description": description,
            }),
        ),
        CoreSessionEvent::ContextFiles {
            kind,
            total_count,
            files_json,
            ..
        } => (
            agent_chunk(&format!("[context] {}: {} files", kind, total_count)),
            json!({
                "type": "context_files",
                "kind": kind,
                "filesJson": files_json,
                "totalCount": total_count,
            }),
        ),
        CoreSessionEvent::RawAcpMessage {
            raw_json,
            method,
            session_id: msg_session_id,
            ts,
        } => (
            agent_chunk(&format!(
                "[raw_acp] {}",
                method.as_deref().unwrap_or("unknown")
            )),
            json!({
                "type": "raw_acp_message",
                "rawJson": raw_json,
                "method": method,
                "sessionId": msg_session_id,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::WorkspacePrepared { .. } => {
            // WorkspacePrepared is an internal event that doesn't need to be sent via ACP.
            // It's used only by the TUI to track the working directory.
            // Return a minimal notification that will be filtered out downstream.
            (
                agent_chunk(""),
                json!({
                    "type": "workspace_prepared",
                    "internal": true,
                }),
            )
        }
        // Fine-grained command trace events from the shim
        CoreSessionEvent::CommandStart {
            execution_id,
            executable,
            args,
            pid,
            ts,
            ..
        } => (
            agent_chunk(&format!("[cmd:{}] {} {}", pid, executable, args.join(" "))),
            json!({
                "type": "command_start",
                "executionId": execution_id,
                "executable": executable,
                "args": args,
                "pid": pid,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::CommandChunk {
            execution_id,
            data,
            is_stderr,
            ts,
        } => {
            let output = String::from_utf8_lossy(data);
            let stream = if *is_stderr { "stderr" } else { "stdout" };
            (
                agent_chunk(&format!("[{}:{}] {}", stream, execution_id, output.trim())),
                json!({
                    "type": "command_chunk",
                    "executionId": execution_id,
                    "isStderr": is_stderr,
                    "dataLen": data.len(),
                    "timestamp": ts.timestamp_millis(),
                }),
            )
        }
        CoreSessionEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ts,
        } => (
            agent_chunk(&format!(
                "[end:{}] exit={:?} signal={:?}",
                execution_id, exit_code, signal
            )),
            json!({
                "type": "command_end",
                "executionId": execution_id,
                "exitCode": exit_code,
                "signal": signal,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::FileWrite {
            execution_id,
            file_path,
            bytes_written,
            is_create,
            ts,
        } => (
            agent_chunk(&format!(
                "[file_write:{}] {} ({} bytes, create={})",
                execution_id, file_path, bytes_written, is_create
            )),
            json!({
                "type": "file_write",
                "executionId": execution_id,
                "filePath": file_path,
                "bytesWritten": bytes_written,
                "isCreate": is_create,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        // Agent message detected from PTY output (M7)
        CoreSessionEvent::AgentMessage {
            message_id,
            content,
            is_thinking,
            pty_byte_offset,
            ts,
        } => (
            // Map to agent chunk for display, with thinking flag in the update variant
            if *is_thinking {
                SessionUpdate::AgentThoughtChunk {
                    content: ContentBlock::Text(TextContent {
                        annotations: None,
                        text: content.clone(),
                        meta: None,
                    }),
                }
            } else {
                agent_chunk(content)
            },
            json!({
                "type": "agent_message",
                "messageId": message_id,
                "content": content,
                "isThinking": is_thinking,
                "ptyByteOffset": pty_byte_offset,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::Plan {
            entries,
            is_update,
            ts,
        } => {
            let items: Vec<serde_json::Value> = entries
                .iter()
                .map(|e| {
                    let status_str = match e.status {
                        ah_core::PlanEntryStatus::Pending => "pending",
                        ah_core::PlanEntryStatus::InProgress => "in_progress",
                        ah_core::PlanEntryStatus::Completed => "completed",
                    };
                    let priority_str = match e.priority {
                        Some(1) => "high",
                        Some(2) => "medium",
                        Some(3) => "low",
                        _ => "medium",
                    };
                    json!({
                        "content": e.content,
                        "priority": priority_str,
                        "status": status_str,
                    })
                })
                .collect();
            (
                agent_chunk(&format!(
                    "[plan] {} items (update={})",
                    entries.len(),
                    is_update
                )),
                json!({
                    "type": "plan",
                    "entries": items,
                    "isUpdate": is_update,
                    "timestamp": ts.timestamp_millis(),
                }),
            )
        }
        CoreSessionEvent::TurnComplete {
            stop_reason,
            input_tokens,
            output_tokens,
            ts,
        } => (
            agent_chunk(&format!(
                "[turn_complete] {} ({}/{} tokens)",
                stop_reason, input_tokens, output_tokens
            )),
            json!({
                "type": "turn_complete",
                "stopReason": stop_reason,
                "inputTokens": input_tokens,
                "outputTokens": output_tokens,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::LlmRequest {
            model,
            message_count,
            response_summary,
            has_tool_calls,
            usage,
            serving_credential_account: _,
            is_session_tied,
            ts,
        } => {
            let token_summary = usage
                .as_ref()
                .and_then(|usage| usage.input_tokens.zip(usage.output_tokens))
                .map(|(input_tokens, output_tokens)| {
                    format!("{input_tokens}/{output_tokens} tokens")
                })
                .unwrap_or_else(|| "tokens unavailable".to_string());
            (
                agent_chunk(&format!(
                    "[llm_request] {} ({}, session_tied={})",
                    model, token_summary, is_session_tied
                )),
                json!({
                "type": "llm_request",
                "model": model,
                "messageCount": message_count,
                "responseSummary": response_summary,
                "hasToolCalls": has_tool_calls,
                "usage": usage,
                "isSessionTied": is_session_tied,
                "timestamp": ts.timestamp_millis(),
                }),
            )
        }
        CoreSessionEvent::AgentQuestion {
            request,
            kind,
            prompt,
            options,
            ts,
        } => (
            agent_chunk(&format!("[agent_question] {prompt}")),
            json!({
                "type": "agent_question",
                "request": request,
                "kind": kind,
                "prompt": prompt,
                "options": options,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        // Account-bearing lifecycle events (`RAR-AREQ6`) travel as the REST
        // contract's own JSON, so `notification_to_session_event` restores
        // the exact contract event on the far side.
        CoreSessionEvent::SessionAccount { event, ts } => {
            let api = ApiSessionEvent::from_account_event(
                event,
                u64::try_from(ts.timestamp_millis()).unwrap_or_default(),
            );
            (
                agent_chunk(&account_event_text(event)),
                serde_json::to_value(&api).unwrap_or_else(|_| json!({ "type": event.kind() })),
            )
        }
        CoreSessionEvent::PriorityChanged { from, to, by, ts } => (
            agent_chunk(&format!("[priority] {from} -> {to} (by {by})")),
            json!({
                "type": "priority_changed",
                "from": from,
                "to": to,
                "by": by,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        // The same projection as the wire `LlmUsage` arm of
        // `session_event_to_notification`.
        CoreSessionEvent::AgentSessionReport { report, ts } => (
            agent_chunk(&format!(
                "[agent_session_report] {} {}",
                report.agent, report.native_session_id
            )),
            json!({
                "type": "agent_session_report",
                "agent": report.agent,
                "nativeSessionId": report.native_session_id,
                "totalCostUsd": report.total_cost_usd,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::CostLineage { lineage, ts } => (
            agent_chunk(&format!(
                "[cost_lineage] {} earlier sessions",
                lineage.sessions
            )),
            json!({
                "type": "cost_lineage",
                "sessions": lineage.sessions,
                "apiEquivalentUsd": lineage.api_equivalent_usd,
                "realUsd": lineage.real_usd,
                "partial": lineage.partial,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        // The session host's published prevented-halts count (PHM-AREQ1),
        // forwarded as the level it is so an ACP peer's own display layer can
        // show it without counting anything either.
        CoreSessionEvent::PreventedHalts { count, leaves, ts } => (
            agent_chunk(&format!("[prevented_halts] {count}")),
            json!({
                "type": "prevented_halts",
                "count": count,
                "leaves": leaves,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
        CoreSessionEvent::LlmUsage { record, ts } => (
            agent_chunk(&format!("[llm_usage] {} {}", record.model, record.role)),
            json!({
                "type": "llm_usage",
                "requestId": record.request_id,
                "role": record.role,
                "model": record.model,
                "usage": record.usage,
                "estimated": record.estimated,
                "source": record.source,
                "timestamp": ts.timestamp_millis(),
            }),
        ),
    };

    SessionNotification {
        session_id: SessionId(session_id.into()),
        update,
        meta: Some(meta),
    }
}

/// Attempt to convert the metadata attached to a `SessionNotification` back
/// into a structured REST `SessionEvent`. This is primarily used by test
/// harnesses and TUI bridges that need to fan CoreSessionEvents into components that
/// still consume `SessionEvent` types.
pub fn notification_to_session_event(
    notification: &SessionNotification,
) -> Option<ApiSessionEvent> {
    notification
        .meta
        .as_ref()
        .and_then(|meta| serde_json::from_value::<ApiSessionEvent>(meta.clone()).ok())
}

/// Build an ACP notification that communicates the current session status and
/// workspace metadata (used when loading an existing session).
pub fn session_snapshot_to_notification(session: &Session) -> SessionNotification {
    let meta = json!({
        "status": session.status,
        "workspace": {
            "mountPath": session.workspace.mount_path,
            "snapshotProvider": session.workspace.snapshot_provider,
            "readOnly": matches!(session.status, SessionStatus::Paused),
        },
        "_links": session.links,
    });

    SessionNotification {
        session_id: SessionId(session.id.clone().into()),
        update: agent_chunk(&session.status.to_string()),
        meta: Some(meta),
    }
}

/// Parse a raw JSON session/update payload (e.g., from legacy transports) into
/// a typed ACP notification. Returns `None` if no `sessionId` can be found.
pub fn value_to_session_notification(params: &Value) -> Option<SessionNotification> {
    let session_id =
        params.get("sessionId").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    if session_id.is_empty() {
        return None;
    }

    if let Ok(event) = serde_json::from_value::<ApiSessionEvent>(
        params.get("event").cloned().unwrap_or_else(|| params.clone()),
    ) {
        return Some(session_event_to_notification(&session_id, &event));
    }

    // Fallback: attempt to reuse the legacy stringly typed mapping.
    let meta = params.get("event").cloned().or_else(|| Some(params.clone()));
    let update = match params.get("event").and_then(|e| e.get("type")).and_then(|t| t.as_str()) {
        Some("thought") => {
            let text = params
                .get("event")
                .and_then(|e| e.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::Text(TextContent {
                    annotations: None,
                    text,
                    meta: None,
                }),
            }
        }
        Some("status") => {
            let status = params
                .get("event")
                .and_then(|e| e.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            agent_chunk(&status)
        }
        Some("log") => {
            let message = params
                .get("event")
                .and_then(|e| e.get("message"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            agent_chunk(&message)
        }
        Some("tool_use") => {
            let event = params.get("event").cloned().unwrap_or_default();
            let exec = event.get("executionId").and_then(|s| s.as_str()).unwrap_or_default();
            SessionUpdate::ToolCall(ToolCall {
                id: ToolCallId(exec.into()),
                title: event
                    .get("followerCommand")
                    .or_else(|| event.get("toolName"))
                    .and_then(|s| s.as_str())
                    .unwrap_or_default()
                    .to_string(),
                kind: ToolKind::Execute,
                status: ToolCallStatus::InProgress,
                content: Vec::new(),
                locations: Vec::new(),
                raw_input: event.get("args").cloned(),
                raw_output: None,
                meta: None,
            })
        }
        Some("tool_result") => {
            let event = params.get("event").cloned().unwrap_or_default();
            let exec = event.get("executionId").and_then(|s| s.as_str()).unwrap_or_default();
            let status = match event.get("status").and_then(|v| v.as_str()).unwrap_or_default() {
                "completed" => ToolCallStatus::Completed,
                "failed" => ToolCallStatus::Failed,
                _ => ToolCallStatus::InProgress,
            };
            SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                id: ToolCallId(exec.into()),
                fields: ToolCallUpdateFields {
                    status: Some(status),
                    content: None,
                    locations: None,
                    raw_input: None,
                    raw_output: event.get("output").cloned(),
                    title: None,
                    kind: None,
                },
                meta: None,
            })
        }
        _ => {
            agent_chunk(&params.get("event").cloned().unwrap_or_else(|| params.clone()).to_string())
        }
    };

    Some(SessionNotification {
        session_id: SessionId(session_id.into()),
        update,
        meta,
    })
}

/// Wrap a `SessionNotification` into a JSON-RPC `session/update` envelope.
pub fn notification_envelope(notification: &SessionNotification) -> Value {
    let mut params = serde_json::to_value(notification).unwrap_or_else(|_| json!({}));

    // Preserve legacy `event` key for callers/tests that expect the raw event payload.
    if params.get("event").is_none() {
        if let Some(meta) = &notification.meta {
            if let Some(obj) = params.as_object_mut() {
                obj.insert("event".to_string(), meta.clone());
            }
        }
    }

    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": params,
    })
}

fn status_update(evt: &SessionStatusEvent) -> SessionUpdate {
    agent_chunk(&evt.status.to_string())
}

fn log_update(evt: &SessionLogEvent) -> SessionUpdate {
    let level_prefix = format!("{:?}", evt.level).to_uppercase();
    let text = bytes_to_string(&evt.message);
    agent_chunk(&format!("[{level_prefix}] {text}"))
}

fn thought_update(evt: &SessionThoughtEvent) -> SessionUpdate {
    let combined = match evt.reasoning.as_ref() {
        Some(reasoning) => format!(
            "{}\n\n{}",
            bytes_to_string(&evt.thought),
            bytes_to_string(reasoning)
        ),
        None => bytes_to_string(&evt.thought),
    };
    SessionUpdate::AgentThoughtChunk {
        content: ContentBlock::Text(TextContent {
            annotations: None,
            text: combined,
            meta: None,
        }),
    }
}

fn tool_use_update(evt: &SessionToolUseEvent) -> SessionUpdate {
    SessionUpdate::ToolCall(ToolCall {
        id: ToolCallId(bytes_to_string(&evt.tool_execution_id).into()),
        title: bytes_to_string(&evt.tool_name),
        kind: ToolKind::Execute,
        status: tool_status(&evt.status),
        content: Vec::new(),
        locations: Vec::new(),
        raw_input: Some(parse_json_or_string(&bytes_to_string(&evt.tool_args))),
        raw_output: None,
        meta: None,
    })
}

fn tool_result_update(evt: &SessionToolResultEvent) -> SessionUpdate {
    SessionUpdate::ToolCallUpdate(ToolCallUpdate {
        id: ToolCallId(bytes_to_string(&evt.tool_execution_id).into()),
        fields: ToolCallUpdateFields {
            status: Some(tool_status(&evt.status)),
            content: None,
            locations: None,
            raw_input: None,
            raw_output: Some(parse_json_or_string(&bytes_to_string(&evt.tool_output))),
            title: None,
            kind: None,
        },
        meta: None,
    })
}

fn file_edit_update(evt: &SessionFileEditEvent) -> SessionUpdate {
    let path = bytes_to_string(&evt.file_path);
    let text = format!(
        "[file_edit] {} (+{} -{})",
        path, evt.lines_added, evt.lines_removed
    );
    agent_chunk(&text)
}

fn file_read_update(evt: &ah_rest_api_contract::SessionFileReadEvent) -> SessionUpdate {
    let path = bytes_to_string(&evt.file_path);
    let text = format!("[file_read] {}", path);
    agent_chunk(&text)
}

fn diff_update(evt: &SessionDiffEvent) -> SessionUpdate {
    let path = bytes_to_string(&evt.path);
    let text = if evt.truncated {
        format!("[diff] {} (truncated)", path)
    } else {
        format!("[diff] {}", path)
    };
    agent_chunk(&text)
}

fn agent_chunk(text: &str) -> SessionUpdate {
    SessionUpdate::AgentMessageChunk {
        content: ContentBlock::Text(TextContent {
            annotations: None,
            text: text.to_string(),
            meta: None,
        }),
    }
}

fn session_event_meta(event: &ApiSessionEvent) -> Value {
    match event {
        ApiSessionEvent::Status(evt) => json!({
            "type": "status",
            "status": evt.status,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::Log(evt) => json!({
            "type": "log",
            "level": evt.level,
            "message": bytes_to_string(&evt.message),
            "toolExecutionId": evt.tool_execution_id.as_ref().map(|id| bytes_to_string(id)),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::Error(evt) => json!({
            "type": "error",
            "message": bytes_to_string(&evt.message),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::Thought(evt) => json!({
            "type": "thought",
            "text": bytes_to_string(&evt.thought),
            "reasoning": evt.reasoning.as_ref().map(|r| bytes_to_string(r)),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::ToolUse(evt) => json!({
            "type": "tool_use",
            "toolName": bytes_to_string(&evt.tool_name),
            "args": parse_json_or_string(&bytes_to_string(&evt.tool_args)),
            "executionId": bytes_to_string(&evt.tool_execution_id),
            "status": status_string(&evt.status),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::ToolResult(evt) => json!({
            "type": "tool_result",
            "executionId": bytes_to_string(&evt.tool_execution_id),
            "status": status_string(&evt.status),
            "output": parse_json_or_string(&bytes_to_string(&evt.tool_output)),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::FileEdit(evt) => json!({
            "type": "file_edit",
            "path": bytes_to_string(&evt.file_path),
            "added": evt.lines_added,
            "removed": evt.lines_removed,
            "description": evt.description.as_ref().map(|d| bytes_to_string(d)),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::FileRead(evt) => json!({
            "type": "file_read",
            "path": bytes_to_string(&evt.file_path),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::Diff(evt) => json!({
            "type": "diff",
            "path": bytes_to_string(&evt.path),
            "toolExecutionId": evt.tool_execution_id.as_ref().map(|id| bytes_to_string(id)),
            "oldText": evt.old_text.as_ref().map(|t| bytes_to_string(t)),
            "newText": evt.new_text.as_ref().map(|t| bytes_to_string(t)),
            "oldTextHead": evt.old_text_head.as_ref().map(|t| bytes_to_string(t)),
            "oldTextTail": evt.old_text_tail.as_ref().map(|t| bytes_to_string(t)),
            "newTextHead": evt.new_text_head.as_ref().map(|t| bytes_to_string(t)),
            "newTextTail": evt.new_text_tail.as_ref().map(|t| bytes_to_string(t)),
            "truncated": evt.truncated,
            "fullDiffUrl": evt.full_diff_url.as_ref().map(|u| bytes_to_string(u)),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::UserInput(evt) => json!({
            "type": "user_input",
            "content": bytes_to_string(&evt.content),
            "inputType": bytes_to_string(&evt.input_type),
            "userId": evt.user_id.as_ref().map(|id| bytes_to_string(id)),
            "userName": evt.user_name.as_ref().map(|name| bytes_to_string(name)),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::Plan(evt) => {
            let entries: Vec<Value> = evt
                .entries
                .iter()
                .map(|e| {
                    json!({
                        "content": bytes_to_string(&e.content),
                        "priority": bytes_to_string(&e.priority),
                        "status": bytes_to_string(&e.status),
                    })
                })
                .collect();
            json!({
                "type": "plan",
                "entries": entries,
                "isUpdate": evt.is_update,
                "timestamp": evt.timestamp,
            })
        }
        ApiSessionEvent::TurnComplete(evt) => json!({
            "type": "turn_complete",
            "stopReason": String::from_utf8_lossy(&evt.stop_reason),
            "inputTokens": evt.input_tokens,
            "outputTokens": evt.output_tokens,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::Workspace(evt) => {
            let status = match evt.status {
                ah_rest_api_contract::types::WorkspaceStatus::Provisioning => "provisioning",
                ah_rest_api_contract::types::WorkspaceStatus::Ready => "ready",
                ah_rest_api_contract::types::WorkspaceStatus::Error => "error",
            };
            json!({
                "type": "workspace",
                "status": status,
                "mountPath": evt.mount_path.as_ref().map(|p| bytes_to_string(p)),
                "workingCopyMode": evt.working_copy_mode.as_ref().map(|m| bytes_to_string(m)),
                "provider": evt.provider.as_ref().map(|p| bytes_to_string(p)),
                "error": evt.error.as_ref().map(|e| bytes_to_string(e)),
                "timestamp": evt.timestamp,
            })
        }
        ApiSessionEvent::SubAgent(evt) => json!({
            "type": "sub_agent",
            "subAgentId": bytes_to_string(&evt.sub_agent_id),
            "parentSessionId": bytes_to_string(&evt.parent_session_id),
            "innerEvent": bytes_to_string(&evt.inner_event),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::Delegation(evt) => json!({
            "type": "delegation",
            "kind": bytes_to_string(&evt.kind),
            "description": evt.description.as_ref().map(|d| bytes_to_string(d)),
            "activeSubAgents": evt.active_sub_agents,
            "totalSubAgents": evt.total_sub_agents,
            "payload": evt.payload.as_ref().map(|p| bytes_to_string(p)),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::Orchestration(evt) => json!({
            "type": "orchestration",
            "kind": bytes_to_string(&evt.kind),
            "targetSessionId": evt.target_session_id.as_ref().map(|t| bytes_to_string(t)),
            "description": evt.description.as_ref().map(|d| bytes_to_string(d)),
            "payload": evt.payload.as_ref().map(|p| bytes_to_string(p)),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::LlmRequest(evt) => json!({
            "type": "llm_request",
            "model": bytes_to_string(&evt.model),
            "messageCount": evt.message_count,
            "responseSummary": bytes_to_string(&evt.response_summary),
            "hasToolCalls": evt.has_tool_calls,
            "usage": evt.usage.as_ref(),
            "isSessionTied": evt.is_session_tied,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::AgentSessionReport(evt) => json!({
            "type": "agent_session_report",
            "agent": bytes_to_string(&evt.agent),
            "nativeSessionId": bytes_to_string(&evt.native_session_id),
            "totalCostMicroUsd": evt.total_cost_micro_usd,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::LlmUsageTiming(evt) => json!({
            "type": "llm_usage_timing",
            "requestId": bytes_to_string(&evt.request_id),
            "firstUsageAtMs": evt.first_usage_at_ms,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::PreventedHalts(evt) => json!({
            "type": "prevented_halts",
            "count": evt.count,
            "leaves": evt.leaves,
            "timestamp": evt.timestamp,
        }),
        // Never served (Agent Session Supervision §3.3): its content (PIDs,
        // a cgroup path) is not passed on.
        ApiSessionEvent::RunnerReport(evt) => json!({
            "type": "runner_report",
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::ProxyOverloadHold(evt) => json!({
            "type": "proxy_overload_hold",
            "sequenceId": bytes_to_string(&evt.sequence_id),
            "phase": bytes_to_string(&evt.phase),
            "outcome": bytes_to_string(&evt.outcome),
            "handoffs": evt.handoffs,
            "heldMs": evt.held_ms,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::OverloadResume(evt) => json!({
            "type": "overload_resume",
            "episodeId": bytes_to_string(&evt.episode_id),
            "state": bytes_to_string(&evt.state),
            "reason": bytes_to_string(&evt.reason),
            "sequenceId": bytes_to_string(&evt.sequence_id),
            "attempt": evt.attempt,
            "probe": bytes_to_string(&evt.probe),
            "prompted": evt.prompted,
            "attempts": evt.attempts,
            "timestamp": evt.timestamp,
        }),
        // The two hand-over events' own wire form is the metadata: it is what
        // the inbox reads, and none of it is withheld.
        ApiSessionEvent::CommandHandedToPerson(_) | ApiSessionEvent::CommandReturned(_) => {
            serde_json::to_value(event).unwrap_or(Value::Null)
        }
        // A supervision record carries nothing withheld (§10.1 keeps process
        // ids, commands and paths out of it): its wire form is passed on.
        ApiSessionEvent::SessionSupervision(_) => {
            serde_json::to_value(event).unwrap_or(Value::Null)
        }
        ApiSessionEvent::LlmUsage(evt) => json!({
            "type": "llm_usage",
            "requestId": bytes_to_string(&evt.request_id),
            "role": bytes_to_string(&evt.role),
            "model": bytes_to_string(&evt.model),
            "usage": evt.usage.as_ref(),
            "estimated": evt.estimated,
            "source": bytes_to_string(&evt.source),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::ContextFiles(evt) => json!({
            "type": "context_files",
            "kind": bytes_to_string(&evt.kind),
            "files": bytes_to_string(&evt.files),
            "totalCount": evt.total_count,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::FleetFence(evt) => json!({
            "type": "fleet_fence",
            "kind": bytes_to_string(&evt.kind),
            "fenceId": bytes_to_string(&evt.fence_id),
            "hosts": evt.hosts.iter().map(|h| bytes_to_string(h)).collect::<Vec<_>>(),
            "durationMs": evt.duration_ms,
            "message": evt.message.as_ref().map(|m| bytes_to_string(m)),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::FleetHost(evt) => json!({
            "type": "fleet_host",
            "kind": bytes_to_string(&evt.kind),
            "host": bytes_to_string(&evt.host),
            "os": bytes_to_string(&evt.os),
            "command": evt.command.as_ref().map(|c| bytes_to_string(c)),
            "exitCode": evt.exit_code,
            "output": evt.output.as_ref().map(|o| bytes_to_string(o)),
            "stream": evt.stream.as_ref().map(|s| bytes_to_string(s)),
            "message": evt.message.as_ref().map(|m| bytes_to_string(m)),
            "timestamp": evt.timestamp,
        }),
        // The account-bearing lifecycle events carry the contract's own JSON
        // (`associatedAccount`, `llmPolicy`, ...), so the metadata round-trips.
        ApiSessionEvent::SessionStarted(_)
        | ApiSessionEvent::SessionWaitingForRateLimitReset(_)
        | ApiSessionEvent::SessionRateLimitWaitCompleted(_)
        | ApiSessionEvent::SessionAccountSwitched(_)
        | ApiSessionEvent::SessionAccountHandoff(_) => {
            serde_json::to_value(event).unwrap_or_else(|_| json!({}))
        }
        ApiSessionEvent::SessionAwaitingInput(evt) => json!({
            "type": "session_awaiting_input",
            "request": bytes_to_string(&evt.request),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionResumed(evt) => json!({
            "type": "session_resumed",
            "deliverer": evt.deliverer,
            "associatedAccount": evt.associated_account.as_deref().map(bytes_to_string),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionEnded(evt) => json!({
            "type": "session_ended",
            "outcome": evt.outcome,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::ProxyCredentialRotated(evt) => json!({
            "type": "proxy_credential_rotated",
            "upstreamRequestId": bytes_to_string(&evt.upstream_request_id),
            "provider": bytes_to_string(&evt.provider),
            "accountRotatedTo": bytes_to_string(&evt.account_rotated_to),
            "triggerStatus": evt.trigger_status,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::ProxyRateLimitAbsorbed(evt) => json!({
            "type": "proxy_rate_limit_absorbed",
            "upstreamRequestId": bytes_to_string(&evt.upstream_request_id),
            "attempts": evt.attempts,
            "cumulativeWaitMs": evt.cumulative_wait_ms,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SpendWarning(evt) => json!({
            "type": "spend_warning",
            "scope": bytes_to_string(&evt.scope),
            "window": bytes_to_string(&evt.window),
            "unit": bytes_to_string(&evt.unit),
            "limit": evt.limit,
            "spent": evt.spent,
            "softWarnPercent": evt.soft_warn_percent,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::BudgetCircuitBreakerTripped(evt) => json!({
            "type": "budget_circuit_breaker_tripped",
            "scope": bytes_to_string(&evt.scope),
            "window": bytes_to_string(&evt.window),
            "unit": bytes_to_string(&evt.unit),
            "limit": evt.limit,
            "spent": evt.spent,
            "hardLimitPercent": evt.hard_limit_percent,
            "suggestedTopUp": evt.suggested_top_up,
            "trippedAtMs": evt.tripped_at_ms,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::BudgetOverrideApproved(evt) => json!({
            "type": "budget_override_approved",
            "overrideId": bytes_to_string(&evt.override_id),
            "scope": bytes_to_string(&evt.scope),
            "window": bytes_to_string(&evt.window),
            "unit": bytes_to_string(&evt.unit),
            "delta": evt.delta,
            "newLimit": evt.new_limit,
            "approvedBy": bytes_to_string(&evt.approved_by),
            "reason": bytes_to_string(&evt.reason),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::BudgetConstraintExpired(evt) => json!({
            "type": "budget_constraint_expired",
            "scope": bytes_to_string(&evt.scope),
            "window": bytes_to_string(&evt.window),
            "unit": bytes_to_string(&evt.unit),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::DispatcherRestarted(evt) => json!({
            "type": "dispatcher_restarted",
            "campaignId": bytes_to_string(&evt.campaign_id),
            "restartSeq": evt.restart_seq,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::AntiHaltingResumeConfirmed(evt) => json!({
            "type": "anti_halting_resume_confirmed",
            "interventionId": bytes_to_string(&evt.intervention_id),
            "stallType": bytes_to_string(&evt.stall_type),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionLeadershipMigrated(evt) => json!({
            "type": "session_leadership_migrated",
            "sourceExecutor": bytes_to_string(&evt.source_executor),
            "targetExecutor": bytes_to_string(&evt.target_executor),
            "targetOs": bytes_to_string(&evt.target_os),
            "flushedSeq": evt.flushed_seq,
            "associatedAccount": evt.associated_account.as_deref().map(bytes_to_string),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::AgentQuestion(evt) => json!({
            "type": "agent_question",
            "request": bytes_to_string(&evt.request),
            "kind": evt.kind,
            "prompt": bytes_to_string(&evt.prompt),
            "options": serde_json::from_slice::<serde_json::Value>(&evt.options_json)
                .unwrap_or(serde_json::Value::Array(vec![])),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::Participant(evt) => json!({
            "type": "participant",
            "participantId": bytes_to_string(&evt.participant_id),
            "kind": evt.kind,
            "displayName": bytes_to_string(&evt.display_name),
            "trust": evt.trust,
            "transition": evt.transition,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::ContextInjection(evt) => json!({
            "type": "context_injection",
            "tag": evt.tag,
            "participantId": evt.participant_id.as_ref().map(|p| bytes_to_string(p)),
            "text": bytes_to_string(&evt.text),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionAwaitingInputKind(evt) => json!({
            "type": "session_awaiting_input_kind",
            "request": bytes_to_string(&evt.request),
            "kind": evt.kind,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::ProxyRateLimitAbsorbedReason(evt) => json!({
            "type": "proxy_rate_limit_absorbed_reason",
            "upstreamRequestId": bytes_to_string(&evt.upstream_request_id),
            "reason": evt.reason,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionResumedKind(evt) => json!({
            "type": "session_resumed_kind",
            "kind": evt.kind,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionActivityObservation(evt) => json!({
            "type": "session_activity_observation",
            "name": bytes_to_string(&evt.name),
            "payload": bytes_to_string(&evt.payload),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionGitCommitAttributed(evt) => json!({
            "type": "session_git_commit_attributed",
            "repo_fingerprint": bytes_to_string(&evt.repo_fingerprint),
            "commit_sha": bytes_to_string(&evt.commit_sha),
            "lines_added": evt.lines_added,
            "lines_removed": evt.lines_removed,
            "doc_lines_delta": evt.doc_lines_delta,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionGitCommitPatchId(evt) => json!({
            "type": "session_git_commit_patch_id",
            "repo_fingerprint": bytes_to_string(&evt.repo_fingerprint),
            "commit_sha": bytes_to_string(&evt.commit_sha),
            "patch_id_sha256": bytes_to_string(&evt.patch_id_sha256),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionGitCommitMessageDigest(evt) => json!({
            "type": "session_git_commit_message_digest",
            "repo_fingerprint": bytes_to_string(&evt.repo_fingerprint),
            "commit_sha": bytes_to_string(&evt.commit_sha),
            "message_digest_sha256": bytes_to_string(&evt.message_digest_sha256),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::AgentCacheReport(evt) => json!({
            "type": "agent_cache_report",
            "warm": evt.warm,
            "ttl_secs": evt.ttl_secs,
            "expires_at": evt.expires_at,
            "recache_tokens_if_cold": evt.recache_tokens_if_cold,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionPullRequestAttributed(evt) => json!({
            "type": "session_pull_request_attributed",
            "repo_fingerprint": bytes_to_string(&evt.repo_fingerprint),
            "forge_kind": evt.forge_kind,
            "pr_number": evt.pr_number,
            "state": evt.state,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionPullRequestMergeObserved(evt) => json!({
            "type": "session_pull_request_merge_observed",
            "repo_fingerprint": bytes_to_string(&evt.repo_fingerprint),
            "forge_kind": evt.forge_kind,
            "pr_number": evt.pr_number,
            "evidence": evt.evidence,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionPullRequestBaseBranch(evt) => json!({
            "type": "session_pull_request_base_branch",
            "repo_fingerprint": bytes_to_string(&evt.repo_fingerprint),
            "forge_kind": evt.forge_kind,
            "pr_number": evt.pr_number,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionRepoInventorySample(evt) => json!({
            "type": "session_repo_inventory_sample",
            "repo_fingerprint": bytes_to_string(&evt.repo_fingerprint),
            "tracked_code_loc": evt.tracked_code_loc,
            "tracked_doc_loc": evt.tracked_doc_loc,
            "tracked_test_count": evt.tracked_test_count,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::SessionDeepResearchCompleted(evt) => json!({
            "type": "session_deep_research_completed",
            "provider": evt.provider,
            "brief_id": bytes_to_string(&evt.brief_id),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::LoginRequired(evt) => json!({
            "type": "login_required",
            "request": bytes_to_string(&evt.request),
            "provider": bytes_to_string(&evt.provider),
            "surface": bytes_to_string(&evt.surface),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::ApprovalRequired(evt) => json!({
            "type": "approval_required",
            "request": bytes_to_string(&evt.request),
            "category": bytes_to_string(&evt.category),
            "summary": bytes_to_string(&evt.summary),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::LinkSpans(evt) => json!({
            "type": "link_spans",
            "source": evt.source,
            "spanCount": evt.spans.len(),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::PriorityChanged(evt) => json!({
            "type": "priority_changed",
            "from": evt.from,
            "to": evt.to,
            "by": bytes_to_string(&evt.by),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::LlmTraffic(evt) => json!({
            "type": "llm_traffic",
            "exchangeId": bytes_to_string(&evt.exchange_id),
            "part": bytes_to_string(&evt.part),
            "chunkIndex": evt.chunk_index,
            "chunkCount": evt.chunk_count,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::LlmTrafficCapReached(evt) => json!({
            "type": "llm_traffic_cap_reached",
            "capturedBytes": evt.captured_bytes,
            "maxBytes": evt.max_bytes,
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::ProxySilence(evt) => json!({
            "type": "proxy_silence",
            "incidentId": bytes_to_string(&evt.incident_id),
            "state": bytes_to_string(&evt.state),
            "class": bytes_to_string(&evt.class),
            "timestamp": evt.timestamp,
        }),
        ApiSessionEvent::InvestigationVerdict(evt) => json!({
            "type": "investigation_verdict",
            "incidentId": bytes_to_string(&evt.incident_id),
            "verdict": bytes_to_string(&evt.verdict),
            "mechanism": bytes_to_string(&evt.mechanism),
            "timestamp": evt.timestamp,
        }),
    }
}

/// The visible text of an account-bearing lifecycle event.
fn account_event_text(event: &ah_domain_types::SessionAccountEvent) -> String {
    use ah_domain_types::SessionAccountEvent as E;
    match event {
        E::SessionStarted { account, .. } => format!(
            "[session started] account {}",
            account.as_deref().unwrap_or("(ambient)")
        ),
        E::SessionResumed { account } => format!(
            "[session resumed] account {}",
            account.as_deref().unwrap_or("(ambient)")
        ),
        E::SessionWaitingForRateLimitReset {
            account,
            reset_at_ms,
            mode,
            wait_seconds,
            ..
        } => format!(
            "[rate limit wait-out] {account} until {reset_at_ms} ({}, {wait_seconds} s)",
            mode.as_str()
        ),
        E::SessionRateLimitWaitCompleted { account, outcome } => format!(
            "[rate limit wait-out completed] {account} ({})",
            outcome.as_str()
        ),
        E::SessionAccountSwitched {
            from_account,
            to_account,
            reason,
            ..
        } => format!(
            "[account switched] {} -> {to_account} ({reason})",
            from_account.as_deref().unwrap_or("(none)")
        ),
    }
}

fn bytes_to_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

fn parse_json_or_string(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| json!(text))
}

fn tool_status(status: &SessionToolStatus) -> ToolCallStatus {
    match status {
        SessionToolStatus::Started => ToolCallStatus::InProgress,
        SessionToolStatus::Completed => ToolCallStatus::Completed,
        SessionToolStatus::Failed => ToolCallStatus::Failed,
    }
}

fn status_string(status: &SessionToolStatus) -> &'static str {
    match status {
        SessionToolStatus::Started => "started",
        SessionToolStatus::Completed => "completed",
        SessionToolStatus::Failed => "failed",
    }
}

fn tool_status_from_task(status: &DomainToolStatus) -> ToolCallStatus {
    match status {
        DomainToolStatus::Started => ToolCallStatus::InProgress,
        DomainToolStatus::Completed => ToolCallStatus::Completed,
        DomainToolStatus::Failed => ToolCallStatus::Failed,
    }
}

fn status_string_from_task(status: &DomainToolStatus) -> &'static str {
    match status {
        DomainToolStatus::Started => "started",
        DomainToolStatus::Completed => "completed",
        DomainToolStatus::Failed => "failed",
    }
}

/// Platform-specific default path for the ACP access-point Unix-domain socket.
///
/// The path mirrors the discovery locations used by the CLI bridge so both
/// server and client agree on where to find the socket without extra
/// configuration. On non-Unix platforms the value is still computed but
/// callers should gate UDS usage behind `cfg(unix)`.
/// Insert the dev-mode worktree-isolation component, so two checkouts running
/// tests at once do not contend for one ACP access point.
///
/// `ah-daemon`'s `paths.rs` already does this for the daemon's own PID file and
/// control socket, and `run-test-suite.sh` does the equivalent for the tmux
/// socket and the temp root — but this socket was left shared on every
/// platform. On Windows that is worse than a collision: an `IpcListener::bind`
/// of a named pipe a live process already owns fails outright with
/// `Access is denied`, which surfaces at the call site as
/// "daemon exited during initialisation before signalling readiness" rather
/// than as contention.
///
/// Returns the input unchanged outside dev mode, so a production install keeps
/// the well-known path its clients connect to.
fn with_worktree_isolation(app_dir: PathBuf) -> PathBuf {
    match ah_domain_types::workspace::get_worktree_suffix() {
        Some(suffix) => app_dir.join(suffix),
        None => app_dir,
    }
}

pub fn default_uds_path() -> PathBuf {
    if let Ok(sock_dir) = std::env::var("AH_SOCKET_DIR") {
        return PathBuf::from(sock_dir).join("acp.sock");
    }
    if let Ok(ah_home) = std::env::var("AH_HOME") {
        return PathBuf::from(ah_home).join("acp.sock");
    }

    #[cfg(target_os = "macos")]
    {
        let preferred_dir = with_worktree_isolation(
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("Library")
                .join("Caches")
                .join("io.agentharbor"),
        );
        let preferred = preferred_dir.join(ACP_SOCKET_FILE);
        if preferred.as_os_str().len() < 104 {
            preferred
        } else {
            overlong_acp_socket_path(&preferred_dir)
        }
    }
    #[cfg(target_os = "windows")]
    {
        // `%LOCALAPPDATA%`, falling back INSIDE the effective home rather than
        // to a fixed literal: `data_local_dir()` returns `None` when
        // `AppData\Local` is absent beneath the resolved profile — the shape of
        // an isolated test home — and a literal fallback put this socket back in
        // a shared location. See `ah_core::resolve_effective_local_data_dir`.
        with_worktree_isolation(
            ah_core::resolve_effective_local_data_dir()
                .expect("no resolvable local application-data directory for the ACP socket")
                .join("AgentHarbor"),
        )
        .join("acp.sock")
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let preferred_dir = with_worktree_isolation(
            dirs::runtime_dir()
                .or_else(dirs::data_local_dir)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join("agentharbor"),
        );
        let preferred = preferred_dir.join(ACP_SOCKET_FILE);
        if preferred.as_os_str().len() < 108 {
            preferred
        } else {
            overlong_acp_socket_path(&preferred_dir)
        }
    }
}

/// The file name of the ACP access-point socket.
const ACP_SOCKET_FILE: &str = "acp.sock";

/// The ACP socket for a preferred directory whose path is too long for
/// `sun_path`: this user's own short directory in the system temporary
/// directory, `/tmp/ah-uds-<uid>-<hash of the preferred directory>/acp.sock`
/// (`/private/tmp` on macOS), which ah-core creates `0700`, checks component
/// by component (no symbolic link, owned by this user, mode `0700`) and
/// refuses otherwise, failing closed to a path under `/dev/null`
/// ([`ah_core::task_manager_wire::portable_socket_path_in`]).
///
/// It replaces `/tmp/io.agentharbor/`, one directory every account shared:
/// another account could create it first and then hold, or swap, the socket
/// this user's daemon bound and its `ah acp` clients connect to. The hash
/// keeps the dev-mode worktree suffix of the preferred directory, so two
/// checkouts still get two sockets.
#[cfg(unix)]
fn overlong_acp_socket_path(preferred_dir: &Path) -> PathBuf {
    ah_core::task_manager_wire::portable_socket_path_in(preferred_dir, ACP_SOCKET_FILE)
}

/// Ensure the parent directory of the socket `path` exists, as this user's own
/// owner-only directory, before the socket is bound there.
///
/// On Unix a missing directory is created mode `0700`; an existing one must
/// be a real directory (not a symbolic link) this user owns, and is
/// tightened to `0700`. Anything else, and a failed `chmod`, is an error
/// (`PermissionDenied`): another account's directory, or one it can write,
/// lets it hold or swap the socket
/// ([`ah_core::task_manager_wire::ensure_owner_only_socket_dir`]). On Windows
/// the directory only names the pipe, whose own DACL is owner-only, and is
/// created as it is.
///
/// # Errors
/// The directory cannot be created or made owner-only, or is refused.
pub fn ensure_uds_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        #[cfg(unix)]
        ah_core::task_manager_wire::ensure_owner_only_socket_dir(parent)?;
        #[cfg(not(unix))]
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ah_domain_types::task::TaskState;
    #[cfg(unix)]
    use std::fs;

    use super::*;

    /// Verifies that tool use events include execution ID in notification meta.
    #[test]
    fn tool_use_translation_includes_meta() {
        let event = ApiSessionEvent::tool_use(
            "ls".into(),
            "--color=auto".into(),
            "exec-1".into(),
            SessionToolStatus::Started,
            1_700_000_000_000,
        );
        let notif = session_event_to_notification("sess-1", &event);
        assert_eq!(notif.session_id.0.as_ref(), "sess-1");
        assert!(matches!(notif.update, SessionUpdate::ToolCall(_)));
        let meta = notif.meta.unwrap();
        assert_eq!(
            meta.get("executionId").and_then(|v| v.as_str()),
            Some("exec-1")
        );
    }

    /// Verifies that notification_envelope produces valid JSON-RPC structure.
    #[test]
    fn notification_envelope_wraps_jsonrpc() {
        let event = ApiSessionEvent::status(SessionStatus::Running, 0);
        let notif = session_event_to_notification("abc", &event);
        let envelope = notification_envelope(&notif);
        assert_eq!(
            envelope.get("method").and_then(|m| m.as_str()),
            Some("session/update")
        );
    }

    /// Verifies that notification meta can be parsed back into SessionEvent.
    #[test]
    fn notification_meta_roundtrips_to_session_event() {
        let task_evt = CoreSessionEvent::Status {
            status: TaskState::Running,
            ts: chrono::Utc::now(),
        };
        let notif = task_event_to_notification("sess-1", &task_evt);
        let meta = notif.meta.clone().expect("meta expected");
        let parsed: ApiSessionEvent = serde_json::from_value(meta.clone())
            .unwrap_or_else(|_| panic!("meta did not parse: {meta}"));
        assert!(notification_to_session_event(&notif).is_some());
        match parsed {
            ApiSessionEvent::Status(ev) => {
                assert_eq!(ev.status, SessionStatus::Running);
            }
            _ => panic!("expected status event"),
        }
    }

    /// The text an overload-resume event shows as an agent chunk, and the
    /// fields its meta carries (HD-AREQ6). A `wake` has no reason, so it
    /// shows its attempt and what the probe found instead of an empty
    /// reason; a close shows how many wakes the episode took.
    #[test]
    fn an_overload_resume_wake_shows_its_attempt_and_probe() {
        let chunk_text =
            |event: &ApiSessionEvent| match session_event_to_notification("s", event).update {
                SessionUpdate::AgentMessageChunk {
                    content: ContentBlock::Text(text),
                } => text.text,
                other => panic!("expected an agent chunk, got {other:?}"),
            };
        let event = |state: &str, reason: &str| {
            ApiSessionEvent::overload_resume(
                "seq#1".to_string(),
                state,
                reason,
                "seq".to_string(),
                1,
                50,
                7,
            )
        };
        let with =
            |mut event: ApiSessionEvent,
             edit: &dyn Fn(&mut ah_rest_api_contract::SessionOverloadResumeEvent)| {
                if let ApiSessionEvent::OverloadResume(resume) = &mut event {
                    edit(resume);
                }
                event
            };

        let wake = with(event("wake", ""), &|wake| {
            wake.attempt = 2;
            wake.probe = b"overloaded".to_vec();
        });
        assert_eq!(
            chunk_text(&wake),
            "[overload resume] wake 2: probe overloaded"
        );
        let prompted = with(event("wake", ""), &|wake| {
            wake.attempt = 3;
            wake.probe = b"recovered".to_vec();
            wake.prompted = true;
        });
        assert_eq!(
            chunk_text(&prompted),
            "[overload resume] wake 3: probe recovered, typing the prompt"
        );
        let opened = event("opened", "turn_ended_after_handoff");
        assert_eq!(
            chunk_text(&opened),
            "[overload resume] opened: turn_ended_after_handoff"
        );
        let closed = with(event("closed", "attempts_exhausted"), &|closed| {
            closed.attempts = 3;
        });
        assert_eq!(
            chunk_text(&closed),
            "[overload resume] closed: attempts_exhausted after 3 wakes"
        );

        let meta = session_event_to_notification("s", &prompted).meta.expect("meta");
        assert_eq!(
            (
                meta.get("attempt").and_then(Value::as_u64),
                meta.get("probe").and_then(Value::as_str),
                meta.get("prompted").and_then(Value::as_bool),
            ),
            (Some(3), Some("recovered"), Some(true))
        );
        let meta = session_event_to_notification("s", &closed).meta.expect("meta");
        assert_eq!(meta.get("attempts").and_then(Value::as_u64), Some(3));
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Verifies that default UDS path ends with acp.sock filename.
    #[test]
    fn default_uds_path_uses_expected_filename() {
        let path = default_uds_path();
        assert_eq!(path.file_name().and_then(|s| s.to_str()), Some("acp.sock"));
    }

    /// Regression: this socket was the one endpoint left UNISOLATED between
    /// worktrees, while `ah-daemon`'s `paths.rs` isolates the daemon's own PID
    /// file and control socket and `run-test-suite.sh` isolates the tmux socket
    /// and temp root. Two checkouts running tests at once therefore contended
    /// for a single ACP access point — and on Windows a named-pipe bind of a
    /// name a live process already owns fails with `Access is denied`, which
    /// reads as "daemon exited during initialisation" rather than contention.
    ///
    /// Meaningful on every platform: the assertion is that the dev-mode path
    /// differs from the production one and carries the worktree suffix, which
    /// the old unconditional path fails everywhere.
    #[test]
    fn default_uds_path_is_worktree_isolated_in_dev_mode() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let restore = std::env::var_os("AH_DEV_MODE");
        let prev_sock_dir = std::env::var_os("AH_SOCKET_DIR");
        let prev_home = std::env::var_os("AH_HOME");
        unsafe {
            std::env::remove_var("AH_SOCKET_DIR");
            std::env::remove_var("AH_HOME");
            std::env::set_var("AH_DEV_MODE", "1");
        }
        let isolated = default_uds_path();
        let suffix = ah_domain_types::workspace::get_worktree_suffix();
        unsafe {
            match restore {
                Some(value) => std::env::set_var("AH_DEV_MODE", value),
                None => std::env::remove_var("AH_DEV_MODE"),
            }
            match prev_sock_dir {
                Some(value) => std::env::set_var("AH_SOCKET_DIR", value),
                None => std::env::remove_var("AH_SOCKET_DIR"),
            }
            match prev_home {
                Some(value) => std::env::set_var("AH_HOME", value),
                None => std::env::remove_var("AH_HOME"),
            }
        }

        // Only assert when this checkout actually resolves a worktree
        // identifier; otherwise `None` is correct and the path is the
        // production one by design.
        if let Some(suffix) = suffix {
            let parent = isolated
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .expect("isolated socket has a named parent directory");
            assert_eq!(
                parent,
                suffix,
                "the dev-mode ACP socket must sit under the worktree-scoped \
                 directory so two checkouts cannot share one access point; got {}",
                isolated.display()
            );
        }
    }

    /// Verifies that ToolCallUpdate JSON can be parsed and translated to ToolResult.
    /// This tests the full parsing flow from JSON → AcpMessage → SessionEvent.
    #[test]
    fn tool_call_update_json_parses_to_tool_result() {
        // This is the JSON format that mock-agent sends for ToolCallUpdate notifications
        let json_str = r#"{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "test-session-123",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tool-exec-456",
                    "status": "completed",
                    "rawOutput": "Network check completed"
                }
            }
        }"#;

        let val: serde_json::Value = serde_json::from_str(json_str).expect("valid JSON");
        let acp_msg = parsing::parse_acp_message(&val).expect("should parse successfully");

        // Verify it's a SessionUpdate
        match &acp_msg {
            parsing::AcpMessage::SessionUpdate(notif) => {
                assert_eq!(notif.session_id.0.as_ref(), "test-session-123");
                // Verify the update is ToolCallUpdate
                match &notif.update {
                    SessionUpdate::ToolCallUpdate(update) => {
                        assert_eq!(update.id.0.as_ref(), "tool-exec-456");
                        assert_eq!(update.fields.status, Some(ToolCallStatus::Completed));
                        assert!(update.fields.raw_output.is_some());
                    }
                    other => panic!("Expected ToolCallUpdate, got {:?}", other),
                }
            }
            other => panic!("Expected SessionUpdate, got {:?}", other),
        }

        // Verify translation to SessionEvent
        // The merge branch emits a Status(Running) event before each ToolResult.
        let events = acp_message_to_session_events(&acp_msg);
        assert_eq!(events.len(), 2, "Expected Status and ToolResult events");
        match &events[0] {
            CoreSessionEvent::Status { status, .. } => {
                assert_eq!(*status, TaskState::Running);
            }
            other => panic!("Expected Status event, got {:?}", other),
        }
        match &events[1] {
            CoreSessionEvent::ToolResult {
                tool_name,
                tool_output,
                tool_execution_id,
                status,
                ..
            } => {
                // tool_name comes from title field (which is None) so defaults to "unknown"
                assert_eq!(tool_name, "unknown");
                assert!(tool_output.contains("Network check completed"));
                assert_eq!(tool_execution_id, "tool-exec-456");
                assert_eq!(
                    *status,
                    crate::translation::map_tool_status(&ToolCallStatus::Completed)
                );
            }
            other => panic!("Expected ToolResult, got {:?}", other),
        }
    }

    #[test]
    fn default_uds_path_honors_env_overrides() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let prev_sock_dir = std::env::var("AH_SOCKET_DIR").ok();
        let prev_home = std::env::var("AH_HOME").ok();

        unsafe { std::env::set_var("AH_SOCKET_DIR", "/custom/sockets") };
        assert_eq!(
            default_uds_path(),
            PathBuf::from("/custom/sockets").join("acp.sock")
        );

        unsafe {
            std::env::remove_var("AH_SOCKET_DIR");
            std::env::set_var("AH_HOME", "/custom/ah-home");
        }
        assert_eq!(
            default_uds_path(),
            PathBuf::from("/custom/ah-home").join("acp.sock")
        );

        unsafe {
            match prev_sock_dir {
                Some(v) => std::env::set_var("AH_SOCKET_DIR", v),
                None => std::env::remove_var("AH_SOCKET_DIR"),
            }
            match prev_home {
                Some(v) => std::env::set_var("AH_HOME", v),
                None => std::env::remove_var("AH_HOME"),
            }
        }
    }

    /// A scratch directory of this test, removed when dropped. The crate
    /// has no `tempfile` dependency, and these tests need only this.
    #[cfg(unix)]
    struct Scratch(PathBuf);

    #[cfg(unix)]
    impl Scratch {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default();
            let dir = std::env::temp_dir().join(format!(
                "ah-acp-bridge-{name}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir(&dir).expect("scratch directory");
            Self(dir)
        }
    }

    #[cfg(unix)]
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The uid this process creates files as: the owner of a fresh
    /// directory.
    #[cfg(unix)]
    fn own_uid(scratch: &Scratch) -> u32 {
        use std::os::unix::fs::MetadataExt as _;
        fs::metadata(&scratch.0).expect("stat scratch").uid()
    }

    /// An ACP socket path too long for `sun_path` moves to this user's own
    /// directory, `/tmp/ah-uds-<uid>-<hash>/`, created `0700` and checked,
    /// not to `/tmp/io.agentharbor/`, which every account shared and any of
    /// them could create first.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_overlong_acp_socket_path_moves_to_this_users_own_directory() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let _guard = ENV_LOCK.lock().expect("env lock");
        let scratch = Scratch::new("overlong");
        let uid = own_uid(&scratch);
        let runtime = scratch.0.join("r".repeat(120));
        fs::create_dir_all(&runtime).expect("deep runtime dir");
        let names = ["AH_SOCKET_DIR", "AH_HOME", "AH_DEV_MODE", "XDG_RUNTIME_DIR"];
        let saved: Vec<_> = names.iter().map(|name| (*name, std::env::var_os(name))).collect();
        unsafe {
            std::env::remove_var("AH_SOCKET_DIR");
            std::env::remove_var("AH_HOME");
            std::env::remove_var("AH_DEV_MODE");
            std::env::set_var("XDG_RUNTIME_DIR", &runtime);
        }
        let path = default_uds_path();
        unsafe {
            for (name, value) in saved {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }

        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("acp.sock")
        );
        let dir = path.parent().expect("socket directory");
        let dir_name = dir.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        assert!(
            dir.parent() == Some(Path::new("/tmp"))
                && dir_name.starts_with(&format!("ah-uds-{uid}-")),
            "an overlong ACP socket moves to this user's own /tmp directory, not a shared \
             one: {}",
            path.display()
        );
        let metadata = fs::symlink_metadata(dir).expect("lstat the fallback directory");
        assert!(metadata.is_dir(), "a real directory");
        assert_eq!(metadata.uid(), uid, "owned by this user");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700, "owner-only");
        let _ = fs::remove_dir(dir);
    }

    /// The control: the parent of a socket is created owner-only, and an
    /// existing one of this user is tightened to `0700`.
    #[cfg(unix)]
    #[test]
    fn ensure_uds_parent_creates_or_tightens_this_users_directory() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = Scratch::new("parent");
        let created = scratch.0.join("new").join("sockets");
        ensure_uds_parent(&created.join("acp.sock")).expect("create");
        assert_eq!(
            fs::symlink_metadata(&created).expect("lstat").permissions().mode() & 0o7777,
            0o700
        );
        let loose = scratch.0.join("loose");
        fs::create_dir(&loose).expect("mkdir");
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o755)).expect("755");
        ensure_uds_parent(&loose.join("acp.sock")).expect("tighten");
        assert_eq!(
            fs::symlink_metadata(&loose).expect("lstat").permissions().mode() & 0o7777,
            0o700
        );
    }

    /// A socket parent that is a symbolic link is refused, and nothing is
    /// changed through it.
    #[cfg(unix)]
    #[test]
    fn ensure_uds_parent_refuses_a_symlinked_directory() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = Scratch::new("symlink");
        let real = scratch.0.join("real");
        fs::create_dir(&real).expect("mkdir");
        fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).expect("755");
        let link = scratch.0.join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let error = ensure_uds_parent(&link.join("acp.sock")).expect_err("a symlinked parent");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert_eq!(
            fs::symlink_metadata(&real).expect("lstat").permissions().mode() & 0o7777,
            0o755,
            "nothing was changed through the link"
        );
    }

    /// A socket parent of this user whose mode cannot be made `0700` is
    /// refused rather than used as it is: a failed `chmod` is an error. This
    /// process's own `/proc/<pid>` is such a directory (`EPERM`, for root
    /// too).
    #[cfg(target_os = "linux")]
    #[test]
    fn ensure_uds_parent_refuses_a_directory_it_cannot_make_owner_only() {
        let own = PathBuf::from(format!("/proc/{}", std::process::id()));
        let error =
            ensure_uds_parent(&own.join("acp.sock")).expect_err("a mode chmod cannot change");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
    }

    /// A socket parent another account owns (one it created first) is
    /// refused and left as it is. As root a scratch directory is given to
    /// `nobody`; otherwise `/`, which root owns, is the other account's (the
    /// owner check refuses it before any change).
    #[cfg(unix)]
    #[test]
    fn ensure_uds_parent_refuses_another_accounts_directory() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let scratch = Scratch::new("foreign");
        let foreign = if own_uid(&scratch) == 0 {
            let foreign = scratch.0.join("io.agentharbor");
            fs::create_dir(&foreign).expect("mkdir");
            fs::set_permissions(&foreign, fs::Permissions::from_mode(0o777)).expect("777");
            std::os::unix::fs::chown(&foreign, Some(65534), Some(65534)).expect("chown nobody");
            foreign
        } else {
            PathBuf::from("/")
        };
        let before = fs::symlink_metadata(&foreign).expect("lstat");
        let error =
            ensure_uds_parent(&foreign.join("acp.sock")).expect_err("another account's directory");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        let after = fs::symlink_metadata(&foreign).expect("lstat");
        assert_eq!(
            (after.uid(), after.permissions().mode()),
            (before.uid(), before.permissions().mode()),
            "the other account's directory is left as it is"
        );
    }
}

/// `RAR4`: the account-bearing lifecycle events cross the ACP bridge intact.
#[cfg(test)]
mod account_event_tests {
    use super::*;
    use ah_domain_types::{AccountLineageReason, SessionAccountEvent, SessionLlmPolicySummary};

    #[test]
    fn account_events_round_trip_through_acp_notifications() {
        let policy = SessionLlmPolicySummary {
            allowed_accounts: Some(vec!["corp-a".into()]),
            ..Default::default()
        };
        let events = [
            ApiSessionEvent::session_started_bound(
                Some("corp-a"),
                Some("anthropic"),
                Some(&policy),
                1,
            ),
            ApiSessionEvent::session_account_switched(
                Some("corp-a"),
                "corp-b",
                Some("anthropic"),
                AccountLineageReason::ExecutorMigration,
                2,
            ),
        ];
        for event in &events {
            let notification = session_event_to_notification("s", event);
            assert_eq!(
                notification_to_session_event(&notification).as_ref(),
                Some(event)
            );
        }

        // The core (TUI / task-manager) projection carries the same event.
        let core = CoreSessionEvent::SessionAccount {
            event: SessionAccountEvent::SessionAccountSwitched {
                from_account: Some("corp-a".into()),
                to_account: "corp-b".into(),
                provider: None,
                reason: AccountLineageReason::ResumeAccountUnavailable,
            },
            ts: chrono::DateTime::from_timestamp_millis(3_000).expect("timestamp"),
        };
        let notification = task_event_to_notification("s", &core);
        let restored = notification_to_session_event(&notification).expect("contract event");
        assert_eq!(
            restored.account_event(),
            Some(SessionAccountEvent::SessionAccountSwitched {
                from_account: Some("corp-a".into()),
                to_account: "corp-b".into(),
                provider: None,
                reason: AccountLineageReason::ResumeAccountUnavailable,
            })
        );
        assert_eq!(restored.timestamp(), 3_000);
    }
}
