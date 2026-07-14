// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TestAcpClient implementation of the ACP Client trait.
//!
//! This module implements the `agent_client_protocol::Client` trait for testing
//! purposes. It handles file system operations, terminal management, and permission
//! requests from the ACP agent, executing them in the test environment while
//! validating against scenario expectations.

use crate::TestContext;
use agent_client_protocol as acp;
use ah_scenario_format::{ResponseElement, TimelineEvent};
use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::debug;

/// Test implementation of the ACP Client trait
pub struct TestAcpClient {
    /// Test context shared across handlers
    context: Arc<Mutex<TestContext>>,
}

impl TestAcpClient {
    /// Create a new test ACP client
    pub fn new(context: Arc<Mutex<TestContext>>) -> Self {
        Self { context }
    }

    /// Get a reference to the test context
    pub fn context(&self) -> &Arc<Mutex<TestContext>> {
        &self.context
    }
}

// Stub implementation - will be completed in next steps
#[async_trait::async_trait(?Send)]
impl acp::Client for TestAcpClient {
    async fn session_notification(&self, args: acp::SessionNotification) -> Result<(), acp::Error> {
        debug!("Received session notification: {:?}", args);

        let mut ctx = self.context.lock().await;

        // Track mode change events
        if let agent_client_protocol_schema::SessionUpdate::CurrentModeUpdate { current_mode_id } =
            &args.update
        {
            debug!(
                "Mode change detected: session_id={}, mode_id={}",
                args.session_id, current_mode_id.0
            );

            ctx.mode_changes.push(crate::ModeChange {
                session_id: args.session_id.0.to_string(),
                mode_id: current_mode_id.0.to_string(),
                source: crate::ModeChangeSource::SessionUpdate,
                timestamp: std::time::Instant::now(),
            });

            debug!("Recorded mode change (total: {})", ctx.mode_changes.len());
        }

        // Track thought chunk events (agent's internal reasoning)
        if let agent_client_protocol_schema::SessionUpdate::AgentThoughtChunk { content } =
            &args.update
        {
            // Extract text content from the content block
            let content_text = match content {
                agent_client_protocol_schema::ContentBlock::Text(text_content) => {
                    text_content.text.clone()
                }
                // For non-text content blocks, we'll use a debug representation
                other => format!("{:?}", other),
            };

            debug!(
                "Thought chunk detected: session_id={}, content_length={} bytes",
                args.session_id,
                content_text.len()
            );

            ctx.thought_chunks.push(crate::ThoughtChunk {
                session_id: args.session_id.0.to_string(),
                content: content_text,
                timestamp: std::time::Instant::now(),
            });

            debug!(
                "Recorded thought chunk (total: {})",
                ctx.thought_chunks.len()
            );
        }

        // Track agent message chunk events (agent's assistant response)
        if let agent_client_protocol_schema::SessionUpdate::AgentMessageChunk { content } =
            &args.update
        {
            // Extract text content from the content block
            let content_text = match content {
                agent_client_protocol_schema::ContentBlock::Text(text_content) => {
                    text_content.text.clone()
                }
                // For non-text content blocks, we'll use a debug representation
                other => format!("{:?}", other),
            };

            debug!(
                "Agent message chunk detected: session_id={}, content_length={} bytes",
                args.session_id,
                content_text.len()
            );

            ctx.agent_message_chunks.push(crate::AgentMessageChunk {
                session_id: args.session_id.0.to_string(),
                content: content_text,
                timestamp: std::time::Instant::now(),
            });

            debug!(
                "Recorded agent message chunk (total: {})",
                ctx.agent_message_chunks.len()
            );
        }

        // Track user message chunk events (user input echo)
        if let agent_client_protocol_schema::SessionUpdate::UserMessageChunk { content } =
            &args.update
        {
            // Extract text content from the content block
            let content_text = match content {
                agent_client_protocol_schema::ContentBlock::Text(text_content) => {
                    text_content.text.clone()
                }
                // For non-text content blocks, we'll use a debug representation
                other => format!("{:?}", other),
            };

            debug!(
                "User message chunk detected: session_id={}, content_length={} bytes",
                args.session_id,
                content_text.len()
            );

            ctx.user_message_chunks.push(crate::UserMessageChunk {
                session_id: args.session_id.0.to_string(),
                content: content_text,
                timestamp: std::time::Instant::now(),
            });

            debug!(
                "Recorded user message chunk (total: {})",
                ctx.user_message_chunks.len()
            );
        }

        // Track initial tool call events. Some ACP agents report file tools as
        // a ToolCall plus direct fs/read_text_file or fs/write_text_file client
        // requests without a terminal ToolCallUpdate.
        if let agent_client_protocol_schema::SessionUpdate::ToolCall(call) = &args.update {
            debug!(
                "Tool call detected: session_id={}, tool_call_id={}, status={:?}",
                args.session_id, call.id.0, call.status
            );

            ctx.tool_call_updates.push(crate::ToolCallUpdateRecord {
                session_id: args.session_id.0.to_string(),
                tool_call_id: call.id.0.to_string(),
                status: Some(call.status),
                title: Some(call.title.clone()),
                kind: Some(call.kind),
                has_content: !call.content.is_empty(),
                has_locations: !call.locations.is_empty(),
                has_raw_input: call.raw_input.is_some(),
                has_raw_output: call.raw_output.is_some(),
                raw_input: call.raw_input.clone(),
                raw_output: call.raw_output.clone(),
                content_text: tool_call_content_text(&call.content),
                timestamp: std::time::Instant::now(),
            });

            debug!(
                "Recorded tool call event (total: {})",
                ctx.tool_call_updates.len()
            );

            // Agent-Question-Automation M10: RECOGNIZE a genuine agent-initiated
            // `request_user_input` question. Unlike a `request_permission`
            // approval gate, Codex's genuine question arrives as an ACP tool call
            // (this ToolCall notification), NOT as `request_permission`. When a
            // park-and-hold delegate is installed, route it into the SAME park
            // seam and hold until an answer is delivered through
            // `Session::deliver` → `answer_question`, then map the answer back to
            // the tool RESULT the agent expects.
            //
            // NOTE (M10 blocker): current `codex-acp` builds treat the
            // `RequestUserInput` core event as an "Unexpected event" and never
            // surface it to the ACP client as a tool call or submit the answer
            // `Op::UserInputAnswer` back — so a real Codex will not reach this
            // recognition path over ACP. This wiring is therefore exercised by a
            // scripted/mock inbound tool call, not a live agent. See the M10
            // milestone `notes:` for the precise blocker.
            if let Some(raw_input) = call.raw_input.as_ref() {
                if is_request_user_input_tool_call(&call.title, raw_input) {
                    let delegate = ctx.blocking_question_delegate.clone();
                    let session_id = args.session_id.0.to_string();
                    let tool_call_id = call.id.0.to_string();
                    let raw_input = raw_input.clone();
                    drop(ctx);
                    if let Some(delegate) = delegate {
                        debug!(
                            "Parking genuine request_user_input via M10 delegate: session_id={session_id}, tool_call={tool_call_id}"
                        );
                        // Hold until the answer is delivered; the tool result is
                        // recorded for test validation.
                        match delegate
                            .park_question_and_await(&session_id, &tool_call_id, &raw_input)
                            .await
                        {
                            Ok(tool_result) => {
                                let mut ctx = self.context.lock().await;
                                ctx.request_user_input_answers.push(
                                    crate::RequestUserInputAnswer {
                                        session_id,
                                        tool_call_id,
                                        tool_result,
                                        timestamp: std::time::Instant::now(),
                                    },
                                );
                            }
                            Err(e) => {
                                debug!("request_user_input delegate failed: {e:#}");
                            }
                        }
                    }
                    return Ok(());
                }
            }
        }

        // Track tool call update events
        if let agent_client_protocol_schema::SessionUpdate::ToolCallUpdate(update) = &args.update {
            debug!(
                "Tool call update detected: session_id={}, tool_call_id={}, status={:?}",
                args.session_id, update.id.0, update.fields.status
            );

            ctx.tool_call_updates.push(crate::ToolCallUpdateRecord {
                session_id: args.session_id.0.to_string(),
                tool_call_id: update.id.0.to_string(),
                status: update.fields.status,
                title: update.fields.title.clone(),
                kind: update.fields.kind,
                has_content: update.fields.content.is_some(),
                has_locations: update.fields.locations.is_some(),
                has_raw_input: update.fields.raw_input.is_some(),
                has_raw_output: update.fields.raw_output.is_some(),
                raw_input: update.fields.raw_input.clone(),
                raw_output: update.fields.raw_output.clone(),
                content_text: update
                    .fields
                    .content
                    .as_ref()
                    .and_then(|content| tool_call_content_text(content)),
                timestamp: std::time::Instant::now(),
            });

            debug!(
                "Recorded tool call update (total: {})",
                ctx.tool_call_updates.len()
            );

            if update.fields.status.is_none()
                && update.fields.content.is_some()
                && expected_edit_tool_call_id(&ctx, &update.id.0).is_some()
            {
                record_synthetic_tool_completion(
                    &mut ctx,
                    &update.id.0,
                    agent_client_protocol_schema::ToolCallStatus::Completed,
                );
            }
        }

        // Track available commands update events
        if let agent_client_protocol_schema::SessionUpdate::AvailableCommandsUpdate {
            available_commands,
        } = &args.update
        {
            // Extract command names from the update
            let command_names: Vec<String> =
                available_commands.iter().map(|cmd| cmd.name.clone()).collect();

            debug!(
                "Available commands update detected: session_id={}, commands={:?}",
                args.session_id, command_names
            );

            ctx.available_commands_updates.push(crate::AvailableCommandsUpdateRecord {
                session_id: args.session_id.0.to_string(),
                commands: command_names,
                timestamp: std::time::Instant::now(),
            });

            debug!(
                "Recorded available commands update (total: {})",
                ctx.available_commands_updates.len()
            );
        }

        Ok(())
    }

    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> Result<acp::RequestPermissionResponse, acp::Error> {
        debug!(
            "Permission requested: session_id={}, tool_call={}, options={}",
            args.session_id,
            args.tool_call.id.0,
            args.options.len()
        );

        // Log the permission options
        for option in &args.options {
            debug!(
                "  Option: {} ({}) - kind={:?}",
                option.id.0, option.name, option.kind
            );
        }

        // Agent-Question-Automation M8: when a park-and-hold delegate is
        // installed, a blocking permission request is NOT answered synchronously
        // in the handler. Instead the delegate PARKS the session on the question
        // and holds this RPC until an answer is delivered through the production
        // `Session::deliver` → `answer_question` bridge (the Manager's or the
        // human's answer, routed through the real seam). We must not hold the
        // context lock across that await, so grab the delegate, drop the lock,
        // then park-and-await.
        let delegate = {
            let ctx = self.context.lock().await;
            ctx.blocking_question_delegate.clone()
        };
        if let Some(delegate) = delegate {
            debug!(
                "Parking request_permission via M8 blocking-question delegate: session_id={}, tool_call={}",
                args.session_id.0, args.tool_call.id.0
            );
            let outcome = delegate
                .park_and_await(
                    args.session_id.0.as_ref(),
                    args.tool_call.id.0.as_ref(),
                    args.options.clone(),
                )
                .await
                .map_err(|e| {
                    debug!("Blocking-question delegate failed: {e:#}");
                    acp::Error::internal_error()
                })?;

            // Record the permission request for test validation, then release.
            let permission_outcome = match &outcome {
                acp::RequestPermissionOutcome::Selected { option_id } => {
                    crate::PermissionOutcome::Selected {
                        option_id: option_id.0.to_string(),
                    }
                }
                acp::RequestPermissionOutcome::Cancelled => crate::PermissionOutcome::Cancelled,
            };
            let mut ctx = self.context.lock().await;
            ctx.permission_requests.push(crate::PermissionRequest {
                session_id: args.session_id.0.to_string(),
                tool_call_id: args.tool_call.id.0.to_string(),
                title: args.tool_call.fields.title.clone().unwrap_or_else(|| "Unknown".to_string()),
                num_options: args.options.len(),
                outcome: permission_outcome,
                timestamp: std::time::Instant::now(),
            });
            return Ok(acp::RequestPermissionResponse {
                outcome,
                meta: None,
            });
        }

        let mut ctx = self.context.lock().await;

        // Look through the scenario timeline for matching agentPermissionRequest
        let mut found_decision: Option<ah_scenario_format::UserDecision> = None;

        // Tool-approval coverage (Agent-Question-Automation M9): the scenario's
        // `agentQuestion[kind=confirmation]` event is NOT a genuine agent-initiated
        // question on an ACP agent — an ACP `session/request_permission` is a
        // client-mediated APPROVAL GATE (the `permissions` category), never a
        // question stand-in (per the M9 validity gate, a `confirmation`
        // agentQuestion is INVALID for these agents and skipped as inapplicable).
        // Here we exercise the approval-gate path itself: when the real agent
        // raises a `request_permission`, answer it (allow) so the gated operation
        // proceeds. This is tool-approval coverage, not genuine-question coverage.
        if let Some(option_id) =
            approval_gate_option(&ctx.scenario, &args.session_id.0, &args.options)
        {
            debug!(
                "Answering request_permission approval gate → option_id={}",
                option_id
            );
            found_decision = Some(ah_scenario_format::UserDecision {
                outcome: "selected".to_string(),
                option_id: Some(option_id),
            });
        }

        for event in ctx.scenario.timeline.iter() {
            if found_decision.is_some() {
                break;
            }
            if let ah_scenario_format::TimelineEvent::AgentPermissionRequest {
                agent_permission_request,
                ..
            } = &event.event
            {
                // Check if this permission request matches (by session_id if specified)
                let session_matches =
                    if let Some(scenario_session_id) = &agent_permission_request.session_id {
                        scenario_session_id == args.session_id.0.as_ref()
                    } else {
                        true // No session_id specified, matches any
                    };

                if session_matches {
                    debug!("Found matching agentPermissionRequest in scenario");

                    // Get the effective decision (resolves shorthand 'granted' field)
                    match agent_permission_request.effective_decision() {
                        Ok(decision) => {
                            found_decision = Some(decision);
                            break;
                        }
                        Err(e) => {
                            debug!("Error resolving permission decision: {}", e);
                            // Fall through to default behavior
                        }
                    }
                }
            }
        }

        // Build the response based on the decision
        let outcome = if let Some(decision) = found_decision {
            match decision.outcome.as_str() {
                "selected" => {
                    if let Some(option_id) = decision.option_id {
                        debug!("Returning Selected outcome with option_id: {}", option_id);
                        acp::RequestPermissionOutcome::Selected {
                            option_id: acp::PermissionOptionId(option_id.into()),
                        }
                    } else {
                        debug!("Selected outcome but no option_id, defaulting to allow");
                        default_allow_permission_outcome(&args.options)?
                    }
                }
                "cancelled" => {
                    debug!("Returning Cancelled outcome");
                    acp::RequestPermissionOutcome::Cancelled
                }
                unknown => {
                    debug!("Unknown outcome: {}, defaulting to allow", unknown);
                    default_allow_permission_outcome(&args.options)?
                }
            }
        } else {
            // No matching permission request in scenario, default to allowing
            // the least-persistent allow option. Some agents, notably
            // claude-agent-acp, offer `allow_always` before `allow`; selecting
            // the one-shot option keeps scenario tests from depending on
            // persistent-permission side effects.
            debug!("No matching permission request found, defaulting to allow");
            default_allow_permission_outcome(&args.options)?
        };

        debug!("Permission decision: {:?}", outcome);

        // Record the permission request for test validation
        let permission_outcome = match &outcome {
            acp::RequestPermissionOutcome::Selected { option_id } => {
                crate::PermissionOutcome::Selected {
                    option_id: option_id.0.to_string(),
                }
            }
            acp::RequestPermissionOutcome::Cancelled => crate::PermissionOutcome::Cancelled,
        };

        ctx.permission_requests.push(crate::PermissionRequest {
            session_id: args.session_id.0.to_string(),
            tool_call_id: args.tool_call.id.0.to_string(),
            title: args.tool_call.fields.title.clone().unwrap_or_else(|| "Unknown".to_string()),
            num_options: args.options.len(),
            outcome: permission_outcome,
            timestamp: std::time::Instant::now(),
        });

        debug!(
            "Recorded permission request (total: {})",
            ctx.permission_requests.len()
        );

        Ok(acp::RequestPermissionResponse {
            outcome,
            meta: None,
        })
    }

    async fn read_text_file(
        &self,
        args: acp::ReadTextFileRequest,
    ) -> Result<acp::ReadTextFileResponse, acp::Error> {
        debug!(
            "File read requested: {} (line={:?}, limit={:?})",
            args.path.display(),
            args.line,
            args.limit
        );

        let mut ctx = self.context.lock().await;

        // Read file using the filesystem manager
        // The manager will use scenario expectations if available, or read from disk
        let content = ctx
            .filesystem_manager
            .read_text_file(&args.path, args.line, args.limit)
            .await
            .map_err(|e| {
                debug!("File read failed: {}", e);
                acp::Error::internal_error()
            })?;

        debug!("File read successful: {} bytes", content.len());
        ctx.record_file_operation("read", &args.path);

        Ok(acp::ReadTextFileResponse {
            content,
            meta: None,
        })
    }

    async fn write_text_file(
        &self,
        args: acp::WriteTextFileRequest,
    ) -> Result<acp::WriteTextFileResponse, acp::Error> {
        debug!(
            "File write requested: {} ({} bytes)",
            args.path.display(),
            args.content.len()
        );

        let mut ctx = self.context.lock().await;

        // Write file using the filesystem manager
        ctx.filesystem_manager
            .write_text_file(&args.path, &args.content)
            .await
            .map_err(|e| {
                debug!("File write failed: {}", e);
                acp::Error::internal_error()
            })?;

        // Record the write operation for tracking
        ctx.filesystem_manager.record_write(&args.path, args.content.clone());

        // Track the file operation for diagnostics
        ctx.record_file_operation("write", &args.path);
        record_synthetic_completion_for_file_write(&mut ctx, &args.path, &args.content);

        debug!("File write successful");

        Ok(acp::WriteTextFileResponse { meta: None })
    }

    async fn create_terminal(
        &self,
        args: acp::CreateTerminalRequest,
    ) -> Result<acp::CreateTerminalResponse, acp::Error> {
        debug!(
            "Terminal creation requested: {} (args: {:?})",
            args.command, args.args
        );

        let mut ctx = self.context.lock().await;

        let tool_call_id = expected_run_cmd_tool_call_id(&ctx, &args.command, &args.args);
        let terminal_id = ctx
            .terminal_manager
            .create_terminal(
                args.command.clone(),
                args.args.clone(),
                args.cwd.clone(),
                args.output_byte_limit,
                tool_call_id,
            )
            .await
            .map_err(|_| acp::Error::internal_error())?;

        debug!("Created terminal: {}", terminal_id);

        Ok(acp::CreateTerminalResponse {
            terminal_id,
            meta: None,
        })
    }

    async fn terminal_output(
        &self,
        args: acp::TerminalOutputRequest,
    ) -> Result<acp::TerminalOutputResponse, acp::Error> {
        debug!("Terminal output requested for: {}", args.terminal_id);

        let mut ctx = self.context.lock().await;

        let (output, truncated, exit_status) = ctx
            .terminal_manager
            .get_output(&args.terminal_id)
            .await
            .map_err(|_| acp::Error::internal_error())?;

        debug!(
            "Terminal {} output: {} bytes, truncated={}, exited={}",
            args.terminal_id,
            output.len(),
            truncated,
            exit_status.is_some()
        );

        Ok(acp::TerminalOutputResponse {
            output,
            truncated,
            exit_status,
            meta: None,
        })
    }

    async fn wait_for_terminal_exit(
        &self,
        args: acp::WaitForTerminalExitRequest,
    ) -> Result<acp::WaitForTerminalExitResponse, acp::Error> {
        debug!("Wait for terminal exit requested: {}", args.terminal_id);

        let mut ctx = self.context.lock().await;

        let exit_status = ctx
            .terminal_manager
            .wait_for_exit(&args.terminal_id)
            .await
            .map_err(|_| acp::Error::internal_error())?;

        debug!(
            "Terminal {} exited with code={:?}, signal={:?}",
            args.terminal_id, exit_status.exit_code, exit_status.signal
        );
        let tool_call_id = ctx.terminal_manager.tool_call_id_for_terminal(&args.terminal_id);
        if let Some(tool_call_id) = tool_call_id {
            let status = if exit_status.exit_code == Some(0) && exit_status.signal.is_none() {
                agent_client_protocol_schema::ToolCallStatus::Completed
            } else {
                agent_client_protocol_schema::ToolCallStatus::Failed
            };
            record_synthetic_tool_completion(&mut ctx, &tool_call_id, status);
        }

        Ok(acp::WaitForTerminalExitResponse {
            exit_status,
            meta: None,
        })
    }

    async fn kill_terminal_command(
        &self,
        args: acp::KillTerminalCommandRequest,
    ) -> Result<acp::KillTerminalCommandResponse, acp::Error> {
        debug!("Terminal kill requested: {}", args.terminal_id);

        let mut ctx = self.context.lock().await;

        ctx.terminal_manager
            .kill_terminal(&args.terminal_id)
            .await
            .map_err(|_| acp::Error::internal_error())?;

        debug!("Killed terminal: {}", args.terminal_id);

        Ok(acp::KillTerminalCommandResponse { meta: None })
    }

    async fn release_terminal(
        &self,
        args: acp::ReleaseTerminalRequest,
    ) -> Result<acp::ReleaseTerminalResponse, acp::Error> {
        debug!("Terminal release requested: {}", args.terminal_id);

        let mut ctx = self.context.lock().await;

        ctx.terminal_manager
            .release_terminal(&args.terminal_id)
            .await
            .map_err(|_| acp::Error::internal_error())?;

        debug!("Released terminal: {}", args.terminal_id);

        Ok(acp::ReleaseTerminalResponse { meta: None })
    }

    async fn ext_method(&self, _args: acp::ExtRequest) -> Result<acp::ExtResponse, acp::Error> {
        Err(acp::Error::method_not_found())
    }

    async fn ext_notification(&self, _args: acp::ExtNotification) -> Result<(), acp::Error> {
        Ok(())
    }
}

/// Recognize a genuine agent-initiated `request_user_input` tool call
/// (Agent-Question-Automation M10) from an inbound ACP tool-call notification.
///
/// Codex's genuine question tool is `request_user_input`; its input is
/// `{ "questions": [ { "id", "header", "question", "options": [...] } ] }`. We
/// key on that captured shape (a `questions` array whose entries carry a
/// `question` prompt), optionally corroborated by the tool-call title, so a
/// non-question tool call is never misclassified as a question.
fn is_request_user_input_tool_call(title: &str, raw_input: &serde_json::Value) -> bool {
    if title.contains("request_user_input") {
        return true;
    }
    raw_input
        .get("questions")
        .and_then(|q| q.as_array())
        .map(|qs| {
            !qs.is_empty()
                && qs.iter().all(|q| {
                    q.get("question").and_then(|v| v.as_str()).is_some()
                        && q.get("options").map(|o| o.is_array()).unwrap_or(false)
                })
        })
        .unwrap_or(false)
}

fn record_synthetic_completion_for_file_write(ctx: &mut TestContext, path: &Path, content: &str) {
    let Some(tool_call_id) = expected_file_write_tool_call_id(ctx, path, content) else {
        return;
    };
    record_synthetic_tool_completion(
        ctx,
        &tool_call_id,
        agent_client_protocol_schema::ToolCallStatus::Completed,
    );
}

fn record_synthetic_tool_completion(
    ctx: &mut TestContext,
    tool_call_id: &str,
    status: agent_client_protocol_schema::ToolCallStatus,
) {
    let already_terminal = ctx.tool_call_updates.iter().any(|update| {
        update.tool_call_id == tool_call_id
            && matches!(
                update.status,
                Some(agent_client_protocol_schema::ToolCallStatus::Completed)
                    | Some(agent_client_protocol_schema::ToolCallStatus::Failed)
            )
    });
    if already_terminal {
        return;
    }

    debug!(
        "Recording synthetic tool completion: tool_call_id={}, status={:?}",
        tool_call_id, status
    );
    ctx.tool_call_updates.push(crate::ToolCallUpdateRecord {
        session_id: String::new(),
        tool_call_id: tool_call_id.to_string(),
        status: Some(status),
        title: Some("client-side operation completed".to_string()),
        kind: None,
        has_content: false,
        has_locations: false,
        has_raw_input: false,
        has_raw_output: true,
        raw_input: None,
        raw_output: Some(serde_json::json!({
            "source": "acp-client-test-harness",
            "status": "completed",
        })),
        content_text: None,
        timestamp: std::time::Instant::now(),
    });
}

fn tool_call_content_text(
    content: &[agent_client_protocol_schema::ToolCallContent],
) -> Option<String> {
    let text = content
        .iter()
        .filter_map(|block| match block {
            agent_client_protocol_schema::ToolCallContent::Content { content } => {
                content_block_text(content)
            }
            agent_client_protocol_schema::ToolCallContent::Diff { diff } => {
                Some(diff.new_text.clone())
            }
            agent_client_protocol_schema::ToolCallContent::Terminal { terminal_id } => {
                Some(format!("terminal:{}", terminal_id.0))
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    if text.is_empty() { None } else { Some(text) }
}

fn content_block_text(content: &agent_client_protocol_schema::ContentBlock) -> Option<String> {
    match content {
        agent_client_protocol_schema::ContentBlock::Text(text) => Some(text.text.clone()),
        agent_client_protocol_schema::ContentBlock::Resource(resource) => {
            match &resource.resource {
                agent_client_protocol_schema::EmbeddedResourceResource::TextResourceContents(
                    text,
                ) => Some(text.text.clone()),
                agent_client_protocol_schema::EmbeddedResourceResource::BlobResourceContents(_) => {
                    None
                }
            }
        }
        agent_client_protocol_schema::ContentBlock::ResourceLink(resource) => {
            Some(resource.uri.clone())
        }
        agent_client_protocol_schema::ContentBlock::Image(_)
        | agent_client_protocol_schema::ContentBlock::Audio(_) => None,
    }
}

fn expected_file_write_tool_call_id(
    ctx: &TestContext,
    path: &Path,
    content: &str,
) -> Option<String> {
    let normalized_path = path.to_string_lossy();
    expected_agent_tools(ctx).into_iter().find_map(|tool| {
        if !matches!(tool.tool_name.as_str(), "writeFile" | "editFile") {
            return None;
        }
        let file_path = tool
            .args
            .get("file_path")
            .or_else(|| tool.args.get("path"))
            .and_then(serde_yaml::Value::as_str)?;
        if !normalized_path.ends_with(file_path) {
            return None;
        }
        if let Some(expected_content) = tool.args.get("content").and_then(serde_yaml::Value::as_str)
        {
            if expected_content != content {
                return None;
            }
        }
        tool.tool_call_id
    })
}

fn expected_edit_tool_call_id(ctx: &TestContext, tool_call_id: &str) -> Option<String> {
    expected_agent_tools(ctx).into_iter().find_map(|tool| {
        if tool.tool_name == "editFile" && tool.tool_call_id.as_deref() == Some(tool_call_id) {
            tool.tool_call_id
        } else {
            None
        }
    })
}

fn expected_run_cmd_tool_call_id(
    ctx: &TestContext,
    command: &str,
    args: &[String],
) -> Option<String> {
    let full_command = if args.is_empty() {
        command.to_string()
    } else {
        format!("{} {}", command, args.join(" "))
    };

    expected_agent_tools(ctx).into_iter().find_map(|tool| {
        match tool.tool_name.as_str() {
            "runCmd" => {
                let expected_command =
                    tool.args.get("command").and_then(serde_yaml::Value::as_str)?;
                if expected_command == command || expected_command == full_command {
                    tool.tool_call_id.clone()
                } else {
                    None
                }
            }
            // For Codex, the LLM proxy translates writeFile / editFile / agentEdits
            // into a `python3 -c "<script>"` exec_command (see
            // crates/llm-api-proxy/src/scenario/tool_profiles.rs::python_write_file_command
            // and ::python_replace_file_command). The agent then surfaces that
            // exec_command through ACP terminal/create. Match those terminals to the
            // originating scenario tool by spotting the file path and content in the
            // command/args, so the synthetic completion fires when the terminal exits.
            "writeFile" | "editFile" | "agentEdits" => {
                let path = tool
                    .args
                    .get("file_path")
                    .or_else(|| tool.args.get("path"))
                    .and_then(serde_yaml::Value::as_str)?;
                let needles = python_command_needles(&tool);
                if !full_command.contains(path) {
                    return None;
                }
                if needles.iter().any(|needle| !full_command.contains(needle)) {
                    return None;
                }
                tool.tool_call_id.clone()
            }
            _ => None,
        }
    })
}

fn python_command_needles(tool: &ExpectedAgentTool) -> Vec<String> {
    let mut needles = Vec::new();
    match tool.tool_name.as_str() {
        "writeFile" => {
            if let Some(content) = tool
                .args
                .get("content")
                .or_else(|| tool.args.get("text"))
                .and_then(serde_yaml::Value::as_str)
            {
                needles.push(content.to_string());
            }
            needles.push("path.write_text(".to_string());
        }
        "editFile" => {
            for key in ["old_string", "old_str", "new_string", "new_str"] {
                if let Some(value) = tool.args.get(key).and_then(serde_yaml::Value::as_str) {
                    needles.push(value.to_string());
                }
            }
            needles.push("text.replace(".to_string());
        }
        "agentEdits" => {
            if let Some(content) = tool
                .args
                .get("content")
                .or_else(|| tool.args.get("text"))
                .and_then(serde_yaml::Value::as_str)
            {
                needles.push(content.to_string());
                needles.push("path.write_text(".to_string());
            } else {
                needles.push("path.exists()".to_string());
            }
        }
        _ => {}
    }
    needles
}

struct ExpectedAgentTool {
    tool_name: String,
    tool_call_id: Option<String>,
    args: std::collections::HashMap<String, serde_yaml::Value>,
}

fn expected_agent_tools(ctx: &TestContext) -> Vec<ExpectedAgentTool> {
    let mut tools = Vec::new();
    for tagged in &ctx.scenario.timeline {
        match &tagged.event {
            TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                tools.push(ExpectedAgentTool {
                    tool_name: agent_tool_use.tool_name.clone(),
                    tool_call_id: agent_tool_use.tool_call_id.clone(),
                    args: agent_tool_use.args.clone(),
                });
            }
            TimelineEvent::LlmResponse { llm_response, .. } => {
                for element in llm_response {
                    if let ResponseElement::AgentToolUse { agent_tool_use } = element {
                        tools.push(ExpectedAgentTool {
                            tool_name: agent_tool_use.tool_name.clone(),
                            tool_call_id: agent_tool_use.tool_call_id.clone(),
                            args: agent_tool_use.args.clone(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    tools
}

/// Tool-approval coverage (Agent-Question-Automation M9): resolve the ACP
/// permission option that answers the real agent's `session/request_permission`
/// APPROVAL GATE for this session.
///
/// This is deliberately NOT a genuine-question path. Under the M9 no-substitution
/// model, an ACP `request_permission` is a client-mediated tool-approval (the
/// `permissions` category), never an agent-initiated question — so we do not
/// route through the (removed) `agentQuestion → request_permission` substitution
/// layer. Instead, when the scenario carries a `confirmation` `agentQuestion`
/// whose `expectedAnswer` confirms the operation, we answer the real agent's
/// approval gate accordingly (allow), letting the gated operation proceed. The
/// genuine agent-initiated question E2E is M10.
///
/// Returns the `optionId` (from the options the *real* agent presented) that
/// matches the desired allow/reject outcome, preferring an exact id match and
/// otherwise selecting by allow/reject kind. `None` when there is no confirmation
/// event to key on — the caller then falls back to the `agentPermissionRequest`
/// path.
fn approval_gate_option(
    scenario: &ah_scenario_format::Scenario,
    session_id: &str,
    options: &[acp::PermissionOption],
) -> Option<String> {
    use ah_scenario_format::QuestionKind;

    for tagged in &scenario.timeline {
        let TimelineEvent::AgentQuestion { agent_question, .. } = &tagged.event else {
            continue;
        };
        // Only confirmation events key the approval-gate answer.
        let Some(first) = agent_question.questions.first() else {
            continue;
        };
        if first.kind != QuestionKind::Confirmation {
            continue;
        }

        // The desired outcome comes directly from the scenario's expectedAnswer —
        // no cross-mechanism substitution.
        let want_allow = first.expected_answer.confirm.unwrap_or(false);

        // Map the desired outcome onto the option the real agent actually
        // presented. Prefer an exact id match; otherwise pick by allow/reject kind
        // so the answer works regardless of how the agent labels its options.
        let want_id = if want_allow {
            "allow_once"
        } else {
            "reject_once"
        };
        let by_id = options.iter().find(|opt| opt.id.0.as_ref() == want_id);
        let by_kind = permission_option_for_desired_outcome(options, want_allow);
        if let Some(opt) = by_id.map(|opt| opt.id.clone()).or(by_kind) {
            // session_id is advisory here: the confirmation question is scoped to
            // the single active session in these scenarios.
            let _ = session_id;
            return Some(opt.0.to_string());
        }
    }
    None
}

fn default_allow_permission_outcome(
    options: &[acp::PermissionOption],
) -> Result<acp::RequestPermissionOutcome, acp::Error> {
    permission_option_for_desired_outcome(options, true)
        .map(|option_id| acp::RequestPermissionOutcome::Selected { option_id })
        .ok_or_else(acp::Error::internal_error)
}

fn permission_option_for_desired_outcome(
    options: &[acp::PermissionOption],
    want_allow: bool,
) -> Option<acp::PermissionOptionId> {
    let once_kind = if want_allow {
        acp::PermissionOptionKind::AllowOnce
    } else {
        acp::PermissionOptionKind::RejectOnce
    };
    let any_kind_matches = |kind| {
        matches!(
            kind,
            acp::PermissionOptionKind::AllowOnce | acp::PermissionOptionKind::AllowAlways
        ) == want_allow
    };

    options
        .iter()
        .find(|opt| opt.kind == once_kind)
        .or_else(|| options.iter().find(|opt| any_kind_matches(opt.kind)))
        .map(|opt| opt.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permission_option(id: &str, kind: acp::PermissionOptionKind) -> acp::PermissionOption {
        acp::PermissionOption {
            id: acp::PermissionOptionId(id.to_string().into()),
            name: id.to_string(),
            kind,
            meta: None,
        }
    }

    fn write_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before UNIX epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ah-acp-client-{test_name}-{}-{now}.log",
            std::process::id()
        ));
        std::fs::write(&path, contents).expect("write test log");
        path
    }

    #[test]
    fn default_allow_permission_outcome_prefers_allow_once_over_allow_always() {
        let options = vec![
            permission_option("allow_always", acp::PermissionOptionKind::AllowAlways),
            permission_option("allow", acp::PermissionOptionKind::AllowOnce),
            permission_option("reject", acp::PermissionOptionKind::RejectOnce),
        ];
        let log_path = write_test_log(
            "default-allow-prefers-allow-once",
            "claude-agent-acp presents allow_always before allow; the harness should select allow\n",
        );

        let outcome =
            default_allow_permission_outcome(&options).expect("allow option should be selected");
        let acp::RequestPermissionOutcome::Selected { option_id } = outcome else {
            panic!("expected selected outcome; see {}", log_path.display());
        };
        assert_eq!(
            option_id.0.as_ref(),
            "allow",
            "implicit permission auto-allow selected the wrong option; see {}",
            log_path.display()
        );
    }
}
