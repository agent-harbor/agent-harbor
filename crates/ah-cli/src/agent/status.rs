// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent status command implementation
//!
//! This module provides the `ah agent status` command which displays the current
//! status of a session/fleet, including:
//! - Session status (queued, running, completed, failed, etc.)
//! - Fleet information (leader, followers with health status)
//! - Per-host execution results in table format
//!
//! # Usage
//!
//! ```bash
//! # Display session status
//! ah agent status --session <session-id>
//!
//! # Display status in JSON format
//! ah agent status --session <session-id> --json
//!
//! # Stream live updates via SSE (optional)
//! ah agent status --session <session-id> --follow
//! ```
//!
//! # REST API Integration
//!
//! The command fetches data from the REST API endpoint:
//! - `GET /api/v1/sessions/{id}/info` - Returns `SessionInfoResponse`
//!
//! When `--follow` is specified, it also subscribes to:
//! - `GET /api/v1/sessions/{id}/events` - SSE stream of session events

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

use ah_rest_api_contract::{FleetInfo, FollowerInfo, SessionInfoResponse, SessionStatus};
use ah_rest_client::RestClient;
use anyhow::{Context, Result};
use clap::Args;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::io::Write;

/// Result structure for status command output
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusResult {
    /// Session ID
    pub session_id: String,

    /// Current session status
    pub status: SessionStatus,

    /// Fleet information
    pub fleet: FleetInfo,

    /// Events endpoint URL
    pub events_endpoint: String,

    /// Error message if status retrieval failed partially
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<SessionInfoResponse> for StatusResult {
    fn from(info: SessionInfoResponse) -> Self {
        Self {
            session_id: info.id,
            status: info.status,
            fleet: info.fleet,
            events_endpoint: info.endpoints.events,
            error: None,
        }
    }
}

/// The server `ah agent status` used before it honoured the environment.
const DEFAULT_SERVER: &str = "http://localhost:3001";

/// Agent status command arguments
///
/// Displays the current status of a session, including fleet information
/// and per-host execution results.
#[derive(Args, Clone, Debug)]
pub struct AgentStatusArgs {
    /// Session ID to query status for
    #[arg(long, required = true)]
    pub session: String,

    /// Base URL of the REST server. Without it, `--api-base-url` /
    /// `AH_API_BASE_URL` names the server (as for every REST-backed command),
    /// and without that it is http://localhost:3001.
    #[arg(long)]
    pub server: Option<String>,

    /// Output results as JSON
    ///
    /// Produces JSON output suitable for programmatic consumption.
    #[arg(long)]
    pub json: bool,

    /// Stream live updates via SSE
    ///
    /// When enabled, the command will continuously stream status updates
    /// until the session completes or the command is interrupted.
    #[arg(long)]
    pub follow: bool,
}

impl AgentStatusArgs {
    /// The server this command talks to and the credential it presents.
    ///
    /// Server: an explicit `--server`, then the Direct API base URL
    /// (`--api-base-url` / `AH_API_BASE_URL`), then [`DEFAULT_SERVER`]. The
    /// credential (`rest_cli::resolve_auth_with`: `AH_API_KEY`, `AH_JWT`,
    /// `AH_BEARER`, ...) goes only to a server the caller NAMED, as for every
    /// other REST-backed command. The unnamed default is just whatever listens
    /// on localhost:3001, and a bearer token must not be handed to it: it gets
    /// no credential at all (what this command always did).
    fn resolve_target(
        &self,
        rest: &crate::rest_cli::RestTargetArgs,
        env: impl Fn(&str) -> Option<String>,
    ) -> (String, ah_rest_client::AuthConfig) {
        let named = self
            .server
            .clone()
            .filter(|server| !server.trim().is_empty())
            .or_else(|| rest.api_base_url.clone().filter(|value| !value.is_empty()))
            .or_else(|| env("AH_API_BASE_URL"));
        match named {
            Some(server) => (server, crate::rest_cli::resolve_auth_with(rest, env)),
            None => (
                DEFAULT_SERVER.to_string(),
                ah_rest_client::AuthConfig::default(),
            ),
        }
    }

    /// Run the status command
    pub async fn run(self) -> Result<()> {
        let rest = crate::rest_cli::RestTargetArgs::default();
        let (server, auth) = self.resolve_target(&rest, |name| {
            std::env::var(name).ok().filter(|value| !value.is_empty())
        });
        let client = RestClient::from_url(&server, auth).context("Failed to create REST client")?;

        // Fetch initial session info
        let session_info = client
            .get_session_info(&self.session)
            .await
            .context("Failed to fetch session info")?;

        let result: StatusResult = session_info.into();

        // Display initial status
        if self.json {
            self.print_json_output(&result)?;
        } else {
            self.print_text_output(&result);
        }

        // If --follow is specified, stream live updates
        if self.follow {
            self.stream_events(&client, &result.status).await?;
        }

        Ok(())
    }

    /// Print JSON output
    fn print_json_output(&self, result: &StatusResult) -> Result<()> {
        let json = serde_json::to_string_pretty(result)?;
        println!("{}", json);
        Ok(())
    }

    /// Print human-readable text output
    fn print_text_output(&self, result: &StatusResult) {
        // Header
        println!("Session Status");
        println!("{}", "=".repeat(60));
        println!();

        // Session info
        println!("  Session ID: {}", result.session_id);
        println!("  Status:     {}", format_status(&result.status));
        println!();

        // Fleet info
        println!("Fleet Information");
        println!("{}", "-".repeat(40));
        println!("  Leader: {}", result.fleet.leader);

        if result.fleet.followers.is_empty() {
            println!("  Followers: (none)");
        } else {
            println!("  Followers:");
            self.print_followers_table(&result.fleet.followers);
        }
        println!();

        // Endpoints
        println!("Endpoints");
        println!("{}", "-".repeat(40));
        println!("  Events: {}", result.events_endpoint);
        println!();

        // Error if any
        if let Some(error) = &result.error {
            println!("Warning: {}", error);
            println!();
        }
    }

    /// Print followers in table format
    fn print_followers_table(&self, followers: &[FollowerInfo]) {
        // Table header
        println!();
        println!("    {:<20} {:<10} {:<10}", "NAME", "OS", "HEALTH");
        println!("    {}", "-".repeat(42));

        for follower in followers {
            let health_formatted = format_health(&follower.health);
            println!(
                "    {:<20} {:<10} {:<10}",
                follower.name, follower.os, health_formatted
            );
        }
    }

    /// Stream live SSE events until session completes
    async fn stream_events(
        &self,
        client: &RestClient,
        initial_status: &SessionStatus,
    ) -> Result<()> {
        // Check if session is already in terminal state
        if is_terminal_status(initial_status) {
            println!(
                "Session is in terminal state ({}), no more events expected.",
                initial_status
            );
            return Ok(());
        }

        println!();
        println!("Streaming live events (Ctrl+C to stop)...");
        println!("{}", "=".repeat(60));
        println!();

        let mut event_stream = client
            .follow_session_events(&self.session, None)
            .await
            .context("Failed to connect to event stream")?;

        while let Some(event_result) = event_stream.next().await {
            match event_result {
                Ok(event) => {
                    // Format and print the event
                    if self.json {
                        let json = serde_json::to_string(&event)?;
                        println!("{}", json);
                    } else {
                        self.print_event(&event);
                    }

                    // Check if this is a terminal status event
                    if let ah_rest_api_contract::SessionEvent::Status(status_event) = &event {
                        if is_terminal_status(&status_event.status) {
                            println!();
                            println!("Session reached terminal state: {}", status_event.status);
                            break;
                        }
                    }

                    // Flush output for immediate display
                    std::io::stdout().flush().ok();
                }
                Err(e) => {
                    eprintln!("Event stream error: {}", e);
                    break;
                }
            }
        }

        Ok(())
    }

    /// Print a single event in human-readable format
    fn print_event(&self, event: &ah_rest_api_contract::SessionEvent) {
        use ah_rest_api_contract::SessionEvent;

        match event {
            SessionEvent::Status(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!("[{}] STATUS: {}", timestamp, e.status);
            }
            SessionEvent::Log(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let message = String::from_utf8_lossy(&e.message);
                println!("[{}] LOG ({:?}): {}", timestamp, e.level, message);
            }
            SessionEvent::Thought(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let thought = String::from_utf8_lossy(&e.thought);
                println!("[{}] THOUGHT: {}", timestamp, thought);
            }
            SessionEvent::ToolUse(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let tool_name = String::from_utf8_lossy(&e.tool_name);
                println!("[{}] TOOL_USE: {} ({:?})", timestamp, tool_name, e.status);
            }
            SessionEvent::ToolResult(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let tool_name = String::from_utf8_lossy(&e.tool_name);
                let exit_code = if e.exit_code == u32::MAX {
                    "N/A".to_string()
                } else {
                    e.exit_code.to_string()
                };
                println!(
                    "[{}] TOOL_RESULT: {} ({:?}, exit={})",
                    timestamp, tool_name, e.status, exit_code
                );
            }
            SessionEvent::FileEdit(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let path = String::from_utf8_lossy(&e.file_path);
                println!(
                    "[{}] FILE_EDIT: {} (+{}, -{})",
                    timestamp, path, e.lines_added, e.lines_removed
                );
            }
            SessionEvent::FileRead(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let path = String::from_utf8_lossy(&e.file_path);
                println!("[{}] FILE_READ: {}", timestamp, path);
            }
            SessionEvent::Error(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let message = String::from_utf8_lossy(&e.message);
                println!("[{}] ERROR: {}", timestamp, message);
            }
            SessionEvent::UserInput(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let content = String::from_utf8_lossy(&e.content);
                let input_type = String::from_utf8_lossy(&e.input_type);
                println!("[{}] USER_INPUT ({}): {}", timestamp, input_type, content);
            }
            SessionEvent::Plan(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let update_type = if e.is_update { "update" } else { "initial" };
                println!(
                    "[{}] PLAN ({}): {} entries",
                    timestamp,
                    update_type,
                    e.entries.len()
                );
            }
            SessionEvent::TurnComplete(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let stop_reason = String::from_utf8_lossy(&e.stop_reason);
                println!(
                    "[{}] TURN_COMPLETE: {} (in={}, out={})",
                    timestamp, stop_reason, e.input_tokens, e.output_tokens
                );
            }
            SessionEvent::Diff(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let path = String::from_utf8_lossy(&e.path);
                let truncated = if e.truncated { " (truncated)" } else { "" };
                println!("[{}] DIFF: {}{}", timestamp, path, truncated);
            }
            SessionEvent::Workspace(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let mount_path = e
                    .mount_path
                    .as_ref()
                    .map(|p| String::from_utf8_lossy(p).to_string())
                    .unwrap_or_else(|| "N/A".to_string());
                println!("[{}] WORKSPACE: {} ({:?})", timestamp, mount_path, e.status);
            }
            SessionEvent::SubAgent(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let sub_id = String::from_utf8_lossy(&e.sub_agent_id);
                let inner = String::from_utf8_lossy(&e.inner_event);
                println!("[{}] SUB-AGENT [{}] inner: {}", timestamp, sub_id, inner);
            }
            SessionEvent::Delegation(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let kind = String::from_utf8_lossy(&e.kind);
                let desc = e
                    .description
                    .as_ref()
                    .map(|d| String::from_utf8_lossy(d).to_string())
                    .unwrap_or_default();
                println!(
                    "[{}] DELEGATION {}: {} ({}/{})",
                    timestamp, kind, desc, e.active_sub_agents, e.total_sub_agents
                );
            }
            SessionEvent::Orchestration(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let kind = String::from_utf8_lossy(&e.kind);
                let desc = e
                    .description
                    .as_ref()
                    .map(|d| String::from_utf8_lossy(d).to_string())
                    .unwrap_or_default();
                println!("[{}] ORCHESTRATION {}: {}", timestamp, kind, desc);
            }
            SessionEvent::LlmRequest(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let model = String::from_utf8_lossy(&e.model);
                let tied = if e.is_session_tied {
                    "session"
                } else {
                    "auxiliary"
                };
                let (input_tokens, output_tokens) = e
                    .usage
                    .as_ref()
                    .and_then(|usage| usage.input_tokens.zip(usage.output_tokens))
                    .map(|(input_tokens, output_tokens)| {
                        (input_tokens.to_string(), output_tokens.to_string())
                    })
                    .unwrap_or_else(|| ("?".to_string(), "?".to_string()));
                println!(
                    "[{}] LLM_REQUEST {} [{}] (in={}, out={}, msgs={}, tools={})",
                    timestamp,
                    model,
                    tied,
                    input_tokens,
                    output_tokens,
                    e.message_count,
                    e.has_tool_calls
                );
            }
            SessionEvent::ContextFiles(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let kind = String::from_utf8_lossy(&e.kind);
                println!(
                    "[{}] CONTEXT_FILES {}: {} files",
                    timestamp, kind, e.total_count
                );
            }
            SessionEvent::FleetFence(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let kind = String::from_utf8_lossy(&e.kind);
                let id = String::from_utf8_lossy(&e.fence_id);
                println!("[{}] FLEET_FENCE {} ({})", timestamp, kind, id);
            }
            SessionEvent::FleetHost(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let kind = String::from_utf8_lossy(&e.kind);
                let host = String::from_utf8_lossy(&e.host);
                let os = String::from_utf8_lossy(&e.os);
                println!("[{}] FLEET_HOST {} {} ({})", timestamp, kind, host, os);
            }
            SessionEvent::SessionStarted(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!("[{}] SESSION_STARTED", timestamp);
            }
            SessionEvent::SessionAwaitingInput(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let request = String::from_utf8_lossy(&e.request);
                println!("[{}] SESSION_AWAITING_INPUT: {}", timestamp, request);
            }
            SessionEvent::SessionResumed(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!("[{}] SESSION_RESUMED: {:?}", timestamp, e.deliverer);
            }
            SessionEvent::SessionEnded(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!("[{}] SESSION_ENDED: {:?}", timestamp, e.outcome);
            }
            SessionEvent::ProxyCredentialRotated(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let account = String::from_utf8_lossy(&e.account_rotated_to);
                println!(
                    "[{}] PROXY_CREDENTIAL_ROTATED -> {} (trigger {})",
                    timestamp, account, e.trigger_status
                );
            }
            SessionEvent::SpendWarning(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] SPEND_WARNING ({} {} at {}%)",
                    timestamp,
                    String::from_utf8_lossy(&e.scope),
                    String::from_utf8_lossy(&e.window),
                    e.soft_warn_percent
                );
            }
            SessionEvent::BudgetCircuitBreakerTripped(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] PAUSED_BY_BUDGET ({} {} {} {}/{})",
                    timestamp,
                    String::from_utf8_lossy(&e.scope),
                    String::from_utf8_lossy(&e.window),
                    String::from_utf8_lossy(&e.unit),
                    e.spent,
                    e.limit
                );
            }
            SessionEvent::BudgetOverrideApproved(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] BUDGET_OVERRIDE_APPROVED ({} {} +{} by {})",
                    timestamp,
                    String::from_utf8_lossy(&e.scope),
                    String::from_utf8_lossy(&e.window),
                    e.delta,
                    String::from_utf8_lossy(&e.approved_by)
                );
            }
            SessionEvent::BudgetConstraintExpired(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] BUDGET_CONSTRAINT_EXPIRED ({} {} {})",
                    timestamp,
                    String::from_utf8_lossy(&e.scope),
                    String::from_utf8_lossy(&e.window),
                    String::from_utf8_lossy(&e.unit)
                );
            }
            SessionEvent::ProxyRateLimitAbsorbed(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] PROXY_RATE_LIMIT_ABSORBED ({} attempts, {} ms)",
                    timestamp, e.attempts, e.cumulative_wait_ms
                );
            }
            SessionEvent::DispatcherRestarted(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let campaign = String::from_utf8_lossy(&e.campaign_id);
                println!(
                    "[{}] DISPATCHER_RESTARTED (campaign {}, seq {})",
                    timestamp, campaign, e.restart_seq
                );
            }
            SessionEvent::AntiHaltingResumeConfirmed(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let intervention = String::from_utf8_lossy(&e.intervention_id);
                let stall = String::from_utf8_lossy(&e.stall_type);
                println!(
                    "[{}] ANTI_HALTING_RESUME_CONFIRMED (intervention {}, stall {})",
                    timestamp, intervention, stall
                );
            }
            SessionEvent::SessionLeadershipMigrated(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let source = String::from_utf8_lossy(&e.source_executor);
                let target = String::from_utf8_lossy(&e.target_executor);
                let target_os = String::from_utf8_lossy(&e.target_os);
                println!(
                    "[{}] SESSION_LEADERSHIP_MIGRATED ({} -> {}, os {}, flushed seq {})",
                    timestamp, source, target, target_os, e.flushed_seq
                );
            }
            SessionEvent::AgentQuestion(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let prompt = String::from_utf8_lossy(&e.prompt);
                let request = String::from_utf8_lossy(&e.request);
                println!(
                    "[{}] AGENT_QUESTION ({:?}): {} [request {}]",
                    timestamp, e.kind, prompt, request
                );
            }
            SessionEvent::Participant(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let name = String::from_utf8_lossy(&e.display_name);
                let id = String::from_utf8_lossy(&e.participant_id);
                println!(
                    "[{}] PARTICIPANT {:?} ({}, id {}, {:?})",
                    timestamp, e.transition, name, id, e.kind
                );
            }
            SessionEvent::ContextInjection(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let text = String::from_utf8_lossy(&e.text);
                println!("[{}] CONTEXT_INJECTION ({:?}): {}", timestamp, e.tag, text);
            }
            SessionEvent::LoginRequired(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let provider = String::from_utf8_lossy(&e.provider);
                let request = String::from_utf8_lossy(&e.request);
                println!(
                    "[{}] LOGIN_REQUIRED ({}) [request {}]",
                    timestamp, provider, request
                );
            }
            SessionEvent::ApprovalRequired(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let category = String::from_utf8_lossy(&e.category);
                let summary = String::from_utf8_lossy(&e.summary);
                let request = String::from_utf8_lossy(&e.request);
                println!(
                    "[{}] APPROVAL_REQUIRED ({}) {} [request {}]",
                    timestamp, category, summary, request
                );
            }
            SessionEvent::LinkSpans(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!("[{}] LINK_SPANS ({} span(s))", timestamp, e.spans.len());
            }
            SessionEvent::IdentifierSpans(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] IDENTIFIER_SPANS ({} span(s), {} retracted)",
                    timestamp,
                    e.spans.len(),
                    e.retracted.len()
                );
            }
            SessionEvent::SessionWaitingForRateLimitReset(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] RATE_LIMIT_WAIT_OUT ({} until {}, {} s, {})",
                    timestamp,
                    String::from_utf8_lossy(&e.account),
                    e.reset_at_ms,
                    e.wait_seconds,
                    String::from_utf8_lossy(&e.mode)
                );
            }
            SessionEvent::SessionRateLimitWaitCompleted(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] RATE_LIMIT_WAIT_COMPLETED ({}, {})",
                    timestamp,
                    String::from_utf8_lossy(&e.account),
                    String::from_utf8_lossy(&e.outcome)
                );
            }
            SessionEvent::SessionAccountSwitched(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] ACCOUNT_SWITCHED ({} -> {}, {})",
                    timestamp,
                    e.from_account.as_deref().map(String::from_utf8_lossy).unwrap_or_default(),
                    String::from_utf8_lossy(&e.to_account),
                    String::from_utf8_lossy(&e.reason)
                );
            }
            SessionEvent::PriorityChanged(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] PRIORITY: {} -> {} (by {})",
                    timestamp,
                    e.from,
                    e.to,
                    String::from_utf8_lossy(&e.by)
                );
            }
            SessionEvent::LlmTraffic(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] LLM_TRAFFIC: {} {} chunk {}/{}",
                    timestamp,
                    String::from_utf8_lossy(&e.exchange_id),
                    String::from_utf8_lossy(&e.part),
                    e.chunk_index + 1,
                    e.chunk_count
                );
            }
            SessionEvent::LlmTrafficCapReached(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] LLM_TRAFFIC_CAP_REACHED: {} of {} bytes captured",
                    timestamp, e.captured_bytes, e.max_bytes
                );
            }
            SessionEvent::ProxySilence(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] PROXY_SILENCE {}: {} after {} ms ({})",
                    timestamp,
                    String::from_utf8_lossy(&e.state),
                    String::from_utf8_lossy(&e.class),
                    e.silent_ms,
                    String::from_utf8_lossy(&e.detail)
                );
            }
            SessionEvent::SessionAwaitingInputKind(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!("[{}] AWAITING INPUT KIND: {:?}", timestamp, e.kind);
            }
            SessionEvent::ProxyRateLimitAbsorbedReason(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] PROXY RATE-LIMIT ABSORBED REASON: {:?}",
                    timestamp, e.reason
                );
            }
            SessionEvent::SessionResumedKind(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!("[{}] SESSION RESUMED KIND: {:?}", timestamp, e.kind);
            }
            SessionEvent::SessionActivityObservation(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] {}: {}",
                    timestamp,
                    String::from_utf8_lossy(&e.name),
                    String::from_utf8_lossy(&e.payload)
                );
            }
            SessionEvent::SessionGitCommitAttributed(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] COMMIT ATTRIBUTED: {} +{} -{}",
                    timestamp,
                    String::from_utf8_lossy(&e.commit_sha),
                    e.lines_added,
                    e.lines_removed
                );
            }
            SessionEvent::SessionGitCommitPatchId(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] COMMIT PATCH ID: {}",
                    timestamp,
                    String::from_utf8_lossy(&e.commit_sha)
                );
            }
            SessionEvent::SessionGitCommitMessageDigest(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] COMMIT MESSAGE DIGEST: {}",
                    timestamp,
                    String::from_utf8_lossy(&e.commit_sha)
                );
            }
            SessionEvent::AgentCacheReport(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] AGENT CACHE REPORT: warm={} expires_at={:?}",
                    timestamp, e.warm, e.expires_at
                );
            }
            SessionEvent::SessionPullRequestAttributed(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] PULL REQUEST ATTRIBUTED: {} #{} {}",
                    timestamp,
                    e.forge_kind.as_str(),
                    e.pr_number,
                    e.state.as_str()
                );
            }
            SessionEvent::SessionPullRequestMergeObserved(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] PULL REQUEST MERGE OBSERVED: {} #{} ({})",
                    timestamp,
                    e.forge_kind.as_str(),
                    e.pr_number,
                    e.evidence.as_str()
                );
            }
            SessionEvent::SessionPullRequestBaseBranch(e) => {
                // The branch name is private badge data; it is not printed.
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] PULL REQUEST BASE BRANCH RECORDED: {} #{}",
                    timestamp,
                    e.forge_kind.as_str(),
                    e.pr_number
                );
            }
            SessionEvent::SessionRepoInventorySample(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] REPOSITORY INVENTORY: {} code / {} doc lines, {}",
                    timestamp,
                    e.tracked_code_loc,
                    e.tracked_doc_loc,
                    e.test_count_label()
                );
            }
            // A hop carrier, folded into its usage record before storage.
            SessionEvent::LlmUsageTiming(_) => {}
            // The derived prevented-halts level (PHM-AREQ1): a display fact, not
            // a timeline entry this listing prints.
            SessionEvent::PreventedHalts(_) => {}
            // A runner's report to its daemon, never stored (Agent Session
            // Supervision §3.3).
            SessionEvent::RunnerReport(_) => {}
            SessionEvent::ProxyOverloadHold(e) => {
                println!(
                    "[{}] PROVIDER_OVERLOAD {}: {} hand-offs, held {} ms",
                    format_timestamp(e.timestamp / 1000),
                    String::from_utf8_lossy(&e.phase),
                    e.handoffs,
                    e.held_ms
                );
            }
            SessionEvent::OverloadResume(e) => {
                println!(
                    "[{}] OVERLOAD_RESUME {}",
                    format_timestamp(e.timestamp / 1000),
                    e.summary()
                );
            }
            // The account handoff a migration or a seed reads from the
            // recording, not a timeline entry this listing prints.
            SessionEvent::SessionAccountHandoff(_) => {}
            // A command handed to a person and its return (ICH1 D0); `ts` is
            // in milliseconds, as `format_timestamp` reads it.
            SessionEvent::CommandHandedToPerson(e) => {
                println!(
                    "[{}] COMMAND_HANDED_TO_PERSON {}: {}",
                    format_timestamp(e.ts),
                    String::from_utf8_lossy(&e.command.id),
                    String::from_utf8_lossy(&e.command.reason)
                );
            }
            // A supervision record (Agent Session Supervision §10.1); its
            // timestamp is in milliseconds, as `format_timestamp` reads it.
            SessionEvent::SessionSupervision(e) => {
                println!(
                    "[{}] SUPERVISION {} {}",
                    format_timestamp(e.timestamp),
                    String::from_utf8_lossy(&e.phase),
                    String::from_utf8_lossy(&e.subject)
                );
            }
            SessionEvent::CommandReturned(e) => {
                let outcome = match e.outcome {
                    ah_rest_api_contract::CommandReturnOutcome::Exited => "exited",
                    ah_rest_api_contract::CommandReturnOutcome::HandedBack => "handed_back",
                    ah_rest_api_contract::CommandReturnOutcome::Killed => "killed",
                };
                println!(
                    "[{}] COMMAND_RETURNED {} ({})",
                    format_timestamp(e.ts),
                    String::from_utf8_lossy(&e.command_id),
                    outcome
                );
            }
            SessionEvent::AgentSessionReport(e) => {
                let timestamp = format_timestamp(e.timestamp / 1000);
                println!(
                    "[{}] AGENT SESSION: {} {}",
                    timestamp,
                    String::from_utf8_lossy(&e.agent),
                    String::from_utf8_lossy(&e.native_session_id)
                );
            }
            SessionEvent::LlmUsage(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] LLM USAGE: {} {} {}{}",
                    timestamp,
                    String::from_utf8_lossy(&e.model),
                    String::from_utf8_lossy(&e.role),
                    e.request_id_str(),
                    if e.estimated { " (estimated)" } else { "" }
                );
            }
            SessionEvent::SessionDeepResearchCompleted(e) => {
                let timestamp = format_timestamp(e.timestamp);
                println!(
                    "[{}] DEEP RESEARCH COMPLETED: {}",
                    timestamp,
                    e.provider.as_str()
                );
            }
            SessionEvent::InvestigationVerdict(e) => {
                let timestamp = format_timestamp(e.timestamp);
                let verdict = String::from_utf8_lossy(&e.verdict);
                let mechanism = String::from_utf8_lossy(&e.mechanism);
                let detector = String::from_utf8_lossy(&e.detector);
                let missing = String::from_utf8_lossy(&e.missing_evidence);
                let issue = String::from_utf8_lossy(&e.issue);
                // Only the fields that carry something are printed: a
                // `novel` verdict has no mechanism, and a verdict that filed
                // nothing has no issue. Every one of them is from a closed
                // vocabulary or a validated file name, so none needs
                // `inert_text` framing.
                let mut line = format!("[{timestamp}] INVESTIGATION_VERDICT {verdict}");
                if !mechanism.is_empty() {
                    line.push_str(&format!(":{mechanism}"));
                }
                if !detector.is_empty() {
                    line.push_str(&format!(" (detector: {detector})"));
                }
                if !missing.is_empty() {
                    line.push_str(&format!(" (missing: {missing})"));
                }
                if !issue.is_empty() {
                    line.push_str(&format!(" (issue: {issue})"));
                }
                line.push_str(&format!(" after {} ms", e.duration_ms));
                println!("{line}");
            }
        }
    }
}

/// Format session status for display
fn format_status(status: &SessionStatus) -> String {
    match status {
        SessionStatus::Queued => "Queued".to_string(),
        SessionStatus::Provisioning => "Provisioning".to_string(),
        SessionStatus::Running => "Running".to_string(),
        SessionStatus::Pausing => "Pausing".to_string(),
        SessionStatus::Paused => "Paused".to_string(),
        SessionStatus::Resuming => "Resuming".to_string(),
        SessionStatus::Stopping => "Stopping".to_string(),
        SessionStatus::Stopped => "Stopped".to_string(),
        SessionStatus::Completed => "Completed".to_string(),
        SessionStatus::Failed => "Failed".to_string(),
        SessionStatus::Cancelled => "Cancelled".to_string(),
        // Said in full, because the two words are the whole point of the
        // state: "Finished" alone reads as an outcome, and this one is not.
        SessionStatus::Finished => "Finished (resources held)".to_string(),
        SessionStatus::Reclaimed => "Reclaimed (resources released)".to_string(),
        SessionStatus::Interrupted => "Interrupted".to_string(),
        SessionStatus::PausedByBudget => "Paused by budget".to_string(),
    }
}

/// Format health status for display
fn format_health(health: &str) -> String {
    match health.to_lowercase().as_str() {
        "healthy" | "ok" => "Healthy".to_string(),
        "unhealthy" | "degraded" => "Unhealthy".to_string(),
        "unknown" => "Unknown".to_string(),
        other => other.to_string(),
    }
}

/// Check if a session status is terminal (no more events expected)
///
/// Delegates to the contract's own predicate rather than restating the set.
/// `ah agent status` polls until this says yes, so a status the local copy had
/// never heard of was a poll that never stopped.
fn is_terminal_status(status: &SessionStatus) -> bool {
    status.is_terminal()
}

/// Format a Unix timestamp (milliseconds) to human-readable time
fn format_timestamp(ts: u64) -> String {
    use chrono::{TimeZone, Utc};

    // Timestamp is in milliseconds
    let secs = (ts / 1000) as i64;
    let nsecs = ((ts % 1000) * 1_000_000) as u32;

    match Utc.timestamp_opt(secs, nsecs) {
        chrono::LocalResult::Single(dt) => dt.format("%H:%M:%S%.3f").to_string(),
        _ => format!("{}", ts),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Test container for parsing AgentStatusArgs via clap
    #[derive(Parser, Debug)]
    struct TestStatusCli {
        #[command(flatten)]
        args: AgentStatusArgs,
    }

    // =========================================================================
    // Command Parsing Tests
    // =========================================================================

    /// Tests that --session flag is required
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_flag_required() {
        let result = TestStatusCli::try_parse_from(["test"]);
        assert!(result.is_err(), "Expected error when --session is missing");
    }

    /// Tests basic command parsing with session ID
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_basic_command() {
        let cli = TestStatusCli::parse_from(["test", "--session", "abc-123"]);

        assert_eq!(cli.args.session, "abc-123");
        assert_eq!(
            cli.args.server, None,
            "no --server: the environment, then localhost:3001"
        );
        assert!(!cli.args.json);
        assert!(!cli.args.follow);
    }

    /// Tests parsing with custom server URL
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_with_custom_server() {
        let cli = TestStatusCli::parse_from([
            "test",
            "--session",
            "session-456",
            "--server",
            "http://example.com:8080",
        ]);

        assert_eq!(cli.args.session, "session-456");
        assert_eq!(cli.args.server.as_deref(), Some("http://example.com:8080"));
    }

    /// The credential goes only to a server the caller named: the unnamed
    /// localhost default gets none, whatever the environment holds.
    #[test]
    fn credential_is_sent_only_to_a_named_server() {
        use ah_rest_client::AuthMethod;
        let rest = crate::rest_cli::RestTargetArgs::default();
        let jwt_only = |name: &str| (name == "AH_JWT").then(|| "secret".to_string());
        let with_base = |name: &str| match name {
            "AH_JWT" => Some("secret".to_string()),
            "AH_API_BASE_URL" => Some("https://hub.example".to_string()),
            _ => None,
        };

        let unnamed = TestStatusCli::parse_from(["test", "--session", "s"]);
        let (server, auth) = unnamed.args.resolve_target(&rest, jwt_only);
        assert_eq!(server, DEFAULT_SERVER);
        assert!(
            matches!(auth.method, AuthMethod::None),
            "default target must get no credential"
        );

        let (server, auth) = unnamed.args.resolve_target(&rest, with_base);
        assert_eq!(server, "https://hub.example");
        assert!(matches!(auth.method, AuthMethod::Bearer(_)));

        let flagged =
            TestStatusCli::parse_from(["test", "--session", "s", "--server", "http://x:1"]);
        let (server, auth) = flagged.args.resolve_target(&rest, with_base);
        assert_eq!(server, "http://x:1", "--server beats the environment");
        assert!(matches!(auth.method, AuthMethod::Bearer(_)));
    }

    /// Tests parsing with --json flag
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_with_json_flag() {
        let cli = TestStatusCli::parse_from(["test", "--session", "my-session", "--json"]);

        assert!(cli.args.json);
    }

    /// Tests parsing with --follow flag
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_with_follow_flag() {
        let cli = TestStatusCli::parse_from(["test", "--session", "my-session", "--follow"]);

        assert!(cli.args.follow);
    }

    /// Tests parsing with all flags
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_with_all_flags() {
        let cli = TestStatusCli::parse_from([
            "test",
            "--session",
            "full-session",
            "--server",
            "https://api.example.com",
            "--json",
            "--follow",
        ]);

        assert_eq!(cli.args.session, "full-session");
        assert_eq!(cli.args.server.as_deref(), Some("https://api.example.com"));
        assert!(cli.args.json);
        assert!(cli.args.follow);
    }

    // =========================================================================
    // Helper Function Tests
    // =========================================================================

    /// Tests format_status returns expected strings
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_status() {
        assert_eq!(format_status(&SessionStatus::Queued), "Queued");
        assert_eq!(format_status(&SessionStatus::Running), "Running");
        assert_eq!(format_status(&SessionStatus::Completed), "Completed");
        assert_eq!(format_status(&SessionStatus::Failed), "Failed");
        assert_eq!(format_status(&SessionStatus::Paused), "Paused");
    }

    /// Tests format_health normalizes common health values
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_health() {
        assert_eq!(format_health("healthy"), "Healthy");
        assert_eq!(format_health("HEALTHY"), "Healthy");
        assert_eq!(format_health("ok"), "Healthy");
        assert_eq!(format_health("unhealthy"), "Unhealthy");
        assert_eq!(format_health("degraded"), "Unhealthy");
        assert_eq!(format_health("unknown"), "Unknown");
        assert_eq!(format_health("custom"), "custom");
    }

    /// Tests is_terminal_status correctly identifies terminal states
    #[test]
    #[serial_test::parallel(env)]
    fn test_is_terminal_status() {
        assert!(is_terminal_status(&SessionStatus::Completed));
        assert!(is_terminal_status(&SessionStatus::Failed));
        assert!(is_terminal_status(&SessionStatus::Cancelled));
        assert!(is_terminal_status(&SessionStatus::Stopped));

        assert!(!is_terminal_status(&SessionStatus::Queued));
        assert!(!is_terminal_status(&SessionStatus::Running));
        assert!(!is_terminal_status(&SessionStatus::Paused));
        assert!(!is_terminal_status(&SessionStatus::Provisioning));
    }

    /// Tests format_timestamp handles typical values
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_timestamp() {
        // Unix epoch
        let ts_epoch = format_timestamp(0);
        assert!(
            ts_epoch.contains("00:00:00"),
            "Expected epoch time, got: {}",
            ts_epoch
        );

        // A known timestamp: 2024-01-01 12:00:00 UTC = 1704110400000 ms
        let ts_known = format_timestamp(1704110400000);
        assert!(
            ts_known.contains("12:00:00"),
            "Expected noon time, got: {}",
            ts_known
        );
    }

    // =========================================================================
    // StatusResult Tests
    // =========================================================================

    /// Tests StatusResult serialization to JSON
    #[test]
    #[serial_test::parallel(env)]
    fn test_status_result_serialization() {
        let result = StatusResult {
            session_id: "test-session".to_string(),
            status: SessionStatus::Running,
            fleet: FleetInfo {
                leader: "localhost".to_string(),
                followers: vec![FollowerInfo {
                    name: "follower-1".to_string(),
                    os: "linux".to_string(),
                    health: "healthy".to_string(),
                }],
            },
            events_endpoint: "/api/v1/sessions/test-session/events".to_string(),
            error: None,
        };

        let json = serde_json::to_string_pretty(&result).unwrap();
        assert!(json.contains("test-session"));
        assert!(json.contains("running"));
        assert!(json.contains("localhost"));
        assert!(json.contains("follower-1"));
    }

    /// Tests StatusResult from SessionInfoResponse conversion
    #[test]
    #[serial_test::parallel(env)]
    fn test_status_result_from_session_info() {
        use ah_rest_api_contract::SessionEndpoints;

        let info = SessionInfoResponse {
            id: "info-session".to_string(),
            status: SessionStatus::Completed,
            workspace_path: None,
            working_copy_mode: None,
            fleet: FleetInfo {
                leader: "leader-host".to_string(),
                followers: vec![],
            },
            endpoints: SessionEndpoints {
                events: "/api/v1/sessions/info-session/events".to_string(),
            },
            executor_id: None,
        };

        let result: StatusResult = info.into();
        assert_eq!(result.session_id, "info-session");
        assert_eq!(result.status, SessionStatus::Completed);
        assert_eq!(result.fleet.leader, "leader-host");
        assert!(result.error.is_none());
    }
}
