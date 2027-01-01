// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST-based TaskManager implementation
//!
//! This module provides a TaskManager implementation that can work with either
//! the real REST API client or a mock client, allowing seamless switching between
//! production and testing environments.

use ah_domain_types::{TaskExecution, TaskInfo, TaskState};

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use std::path::PathBuf;
use std::pin::Pin;
use tokio::sync::broadcast;

use crate::starting_point_selector::selector_repository;
use crate::{
    PlanEntry, PlanEntryStatus, SessionEvent, TaskLaunchParams, TaskLaunchResult, TaskManager,
    TaskStopResult,
};
use ah_domain_types::{LogLevel, ToolStatus};

/// Trait for REST API clients that can be used with RestTaskManager
///
/// This trait defines a subset of REST API features that ah-core needs for task
/// execution. It stays in ah-core rather than ah-rest-client because:
///
/// 1. It represents ah-core's interface requirements, not the REST client's capabilities
/// 2. It allows ah-core to work with different client implementations (real, mock)
/// 3. It keeps the REST client crate focused on low-level HTTP operations
/// 4. Third-party users of ah-rest-client don't need this trait abstraction
///
/// Since ah-core depends on ah-rest-client, we can implement this trait directly
/// for RestClient, eliminating the need for a wrapper type.
/// One entry in the dashboard team switcher (Org-Team OT4).
///
/// A user may belong to teams across multiple orgs. `team_id = None` denotes the
/// org-level view (no active team). `label` is a display name for the switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamRef {
    /// The owning org (the isolation boundary; unchanged by team selection).
    pub org_id: String,
    /// The active team, or `None` for the org-level view.
    pub team_id: Option<String>,
    /// Human-readable label shown in the switcher.
    pub label: String,
}

#[async_trait]
pub trait RestApiClient: Send + Sync {
    /// The active team this client currently scopes requests to (Org-Team OT4),
    /// or `None` for the org-level view.
    ///
    /// Default: `None` (clients without team support are always org-level).
    fn active_team(&self) -> Option<String> {
        None
    }

    /// Select the active team this client scopes subsequent requests to
    /// (Org-Team OT4). `None` returns to the org-level view. Real clients emit
    /// this as the `X-AH-Team` request header; the default is a no-op.
    fn set_active_team(&mut self, _team: Option<String>) {}

    /// Create a new task
    async fn create_task(
        &self,
        request: &ah_rest_api_contract::CreateTaskRequest,
    ) -> Result<ah_rest_api_contract::CreateTaskResponse, Box<dyn std::error::Error + Send + Sync>>;

    /// Stream events for a task
    async fn stream_session_events(
        &self,
        session_id: &str,
    ) -> Result<
        Pin<
            Box<
                dyn Stream<
                        Item = Result<
                            ah_rest_api_contract::SessionEvent,
                            Box<dyn std::error::Error + Send + Sync>,
                        >,
                    > + Send,
            >,
        >,
        Box<dyn std::error::Error + Send + Sync>,
    >;

    /// List sessions
    async fn list_sessions(
        &self,
        filters: Option<&ah_rest_api_contract::FilterQuery>,
    ) -> Result<ah_rest_api_contract::SessionListResponse, Box<dyn std::error::Error + Send + Sync>>;

    /// List repositories
    async fn list_repositories(
        &self,
        org_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<Vec<ah_rest_api_contract::Repository>, Box<dyn std::error::Error + Send + Sync>>;

    /// Get branches for a repository
    async fn get_repository_branches(
        &self,
        repository_id: &str,
    ) -> Result<Vec<ah_rest_api_contract::BranchInfo>, Box<dyn std::error::Error + Send + Sync>>;

    /// Save a draft task
    async fn save_draft_task(
        &self,
        draft_id: &str,
        description: &str,
        repository: &str,
        branch: &str,
        models: &[ah_domain_types::AgentChoice],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    /// Stop a running session
    async fn stop_session(
        &self,
        session_id: &str,
        reason: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    /// Get files for a repository
    async fn get_repository_files(
        &self,
        repository_id: &str,
    ) -> Result<Vec<ah_rest_api_contract::RepositoryFile>, Box<dyn std::error::Error + Send + Sync>>;
}

/// Generic TaskManager implementation for REST API clients
///
/// This TaskManager can be instantiated with any client that implements RestApiClient,
/// allowing it to work with both real REST clients and mock clients.
#[derive(Debug)]
pub struct GenericRestTaskManager<C> {
    /// The underlying REST API client (can be real or mock)
    client: C,
    /// The currently-selected active team the dashboard fetches by (Org-Team
    /// OT4). `None` ⇒ org-level view.
    active_team: Option<String>,
    /// The teams/orgs the user can switch between (the dashboard team switcher).
    available_teams: Vec<TeamRef>,
    /// Why no task is launched through this manager, if so.
    launch_refusal: Option<String>,
}

impl<C> GenericRestTaskManager<C>
where
    C: RestApiClient + Clone + 'static,
{
    /// Create a new REST task manager with the given client.
    ///
    /// The initial active team mirrors whatever the client is already scoped to
    /// (from its `X-AH-Team` selection), so dashboards fetch by the active team
    /// out of the box.
    pub fn new(client: C) -> Self {
        let active_team = client.active_team();
        Self {
            client,
            active_team,
            available_teams: Vec::new(),
            launch_refusal: None,
        }
    }

    /// Answer every launch with `refusal`, when there is one, and send none: what
    /// the user's configuration asks of a launch does not reach the server.
    #[must_use]
    pub fn refusing_launches(mut self, refusal: Option<String>) -> Self {
        self.launch_refusal = refusal;
        self
    }

    /// Get a reference to the underlying client
    pub fn client(&self) -> &C {
        &self.client
    }

    /// The active team the dashboard currently fetches by (Org-Team OT4), or
    /// `None` for the org-level view.
    pub fn active_team(&self) -> Option<&str> {
        self.active_team.as_deref()
    }

    /// The teams/orgs offered by the dashboard team switcher (Org-Team OT4).
    pub fn available_teams(&self) -> &[TeamRef] {
        &self.available_teams
    }

    /// Populate the team switcher with the user's teams/orgs (Org-Team OT4).
    ///
    /// The list is sourced from the user's live memberships (OT7 extends
    /// `/api/v1/user/me` to serve them); OT4 accepts them here so the TUI can
    /// render the switcher and drive [`switch_team`](Self::switch_team).
    pub fn set_available_teams(&mut self, teams: Vec<TeamRef>) {
        self.available_teams = teams;
    }

    /// Switch the dashboard to a different team (Org-Team OT4).
    ///
    /// Updates the selected team AND re-scopes the underlying client so every
    /// subsequent list/create carries the new team (via the `X-AH-Team` header).
    /// `None` returns to the org-level view.
    pub fn switch_team(&mut self, team: Option<String>) {
        self.active_team = team.clone();
        self.client.set_active_team(team);
    }
}

/// Convert a contract [`ah_rest_api_contract::SessionEvent`] into the core
/// [`SessionEvent`] that drives the TUI's
/// `AgentSessionViewModel::handle_session_event` and the Agent Activity
/// hydration / catch-up path (Session-Viewer-UI-Extensions M1).
///
/// This is the single, reusable contract → core boundary. Both the live SSE
/// stream (`RestApiClient::stream_session_events`) and the offline catch-up
/// path (events.ahr replay via
/// `ah_rest_server::ahr_events::reconstruct_session_events`, or the daemon
/// paginated events API) reconstruct contract `SessionEvent`s and lower them
/// through this function into the core `SessionEvent` the activity view model
/// consumes. Because both paths funnel through the same conversion, a hydrated
/// timeline is identical to the one produced by consuming the same events live.
pub fn session_event_from_contract(event: ah_rest_api_contract::SessionEvent) -> SessionEvent {
    let datetime_ts = session_event_timestamp_to_datetime(event.timestamp());

    // Account-bearing lifecycle events (`RAR-AREQ6`) are bridged 1:1 into the
    // core `SessionAccount` event, so the TUI and the ACP bridge see the bound
    // account, wait-outs and switches the durable log and the `.ahr` stream
    // record. A `SessionStarted` / `SessionResumed` without an account keeps
    // its plain log projection below.
    if let Some(account_event) = event.account_event() {
        return SessionEvent::SessionAccount {
            event: account_event,
            ts: datetime_ts,
        };
    }

    match event {
        ah_rest_api_contract::SessionEvent::Status(event) => {
            // One projection, in the contract, so a status added to the enum
            // cannot be mapped two ways in two files.
            let status = TaskState::from(event.status);
            SessionEvent::Status {
                status,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::Log(event) => {
            let level = match event.level {
                ah_rest_api_contract::SessionLogLevel::Debug => LogLevel::Debug,
                ah_rest_api_contract::SessionLogLevel::Info => LogLevel::Info,
                ah_rest_api_contract::SessionLogLevel::Warn => LogLevel::Warn,
                ah_rest_api_contract::SessionLogLevel::Error => LogLevel::Error,
            };
            let message = String::from_utf8_lossy(&event.message).to_string();
            let tool_execution_id = event
                .tool_execution_id
                .as_ref()
                .map(|bytes| String::from_utf8_lossy(bytes).to_string());
            SessionEvent::Log {
                level,
                message,
                tool_execution_id,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::Error(event) => {
            let message = String::from_utf8_lossy(&event.message).to_string();
            SessionEvent::Log {
                level: LogLevel::Error,
                message,
                tool_execution_id: None, // Agent errors don't have tool execution IDs
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::Thought(event) => {
            let thought = String::from_utf8_lossy(&event.thought).to_string();
            let reasoning =
                event.reasoning.as_ref().map(|bytes| String::from_utf8_lossy(bytes).to_string());
            SessionEvent::Thought {
                thought,
                reasoning,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::ToolUse(event) => {
            let tool_name = String::from_utf8_lossy(&event.tool_name).to_string();
            let tool_args_str = String::from_utf8_lossy(&event.tool_args).to_string();
            let tool_args = serde_json::from_str(&tool_args_str).unwrap_or(serde_json::Value::Null);
            let tool_execution_id = String::from_utf8_lossy(&event.tool_execution_id).to_string();
            let status = match event.status {
                ah_rest_api_contract::SessionToolStatus::Started => ToolStatus::Started,
                ah_rest_api_contract::SessionToolStatus::Completed => ToolStatus::Completed,
                ah_rest_api_contract::SessionToolStatus::Failed => ToolStatus::Failed,
            };
            SessionEvent::ToolUse {
                tool_name,
                tool_args,
                tool_execution_id,
                status,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::ToolResult(event) => {
            let tool_name = String::from_utf8_lossy(&event.tool_name).to_string();
            let tool_output = String::from_utf8_lossy(&event.tool_output).to_string();
            let tool_execution_id = String::from_utf8_lossy(&event.tool_execution_id).to_string();
            let status = match event.status {
                ah_rest_api_contract::SessionToolStatus::Started => ToolStatus::Started,
                ah_rest_api_contract::SessionToolStatus::Completed => ToolStatus::Completed,
                ah_rest_api_contract::SessionToolStatus::Failed => ToolStatus::Failed,
            };
            SessionEvent::ToolResult {
                tool_name,
                tool_output,
                tool_execution_id,
                status,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::FileEdit(event) => {
            let file_path = String::from_utf8_lossy(&event.file_path).to_string();
            let description = event
                .description
                .as_ref()
                .map(|bytes| String::from_utf8_lossy(bytes).to_string());
            SessionEvent::FileEdit {
                file_path,
                lines_added: event.lines_added,
                lines_removed: event.lines_removed,
                description,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::FileRead(event) => {
            let file_path = String::from_utf8_lossy(&event.file_path).to_string();
            SessionEvent::FileRead {
                file_path,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::Diff(event) => {
            let message = format!("[diff] {}", String::from_utf8_lossy(&event.path));
            let tool_execution_id =
                event.tool_execution_id.as_ref().map(|b| String::from_utf8_lossy(b).to_string());
            SessionEvent::Log {
                level: LogLevel::Info,
                message,
                tool_execution_id,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::UserInput(event) => {
            let content = String::from_utf8_lossy(&event.content).to_string();
            let author = event
                .user_name
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).to_string())
                .unwrap_or_else(|| "User".to_string());
            SessionEvent::UserInput {
                author,
                content,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::Plan(event) => {
            let entries = event
                .entries
                .iter()
                .map(|e| {
                    let content = String::from_utf8_lossy(&e.content).to_string();
                    // Parse status from bytes - "pending", "in_progress", "completed"
                    let status_str = String::from_utf8_lossy(&e.status).to_lowercase();
                    let status = match status_str.as_str() {
                        "in_progress" => PlanEntryStatus::InProgress,
                        "completed" => PlanEntryStatus::Completed,
                        _ => PlanEntryStatus::Pending,
                    };
                    // Parse priority from bytes - "high", "medium", "low" -> 1, 2, 3
                    let priority_str = String::from_utf8_lossy(&e.priority).to_lowercase();
                    let priority = match priority_str.as_str() {
                        "high" | "1" => Some(1),
                        "medium" | "2" => Some(2),
                        "low" | "3" => Some(3),
                        _ => None,
                    };
                    PlanEntry {
                        content,
                        priority,
                        status,
                    }
                })
                .collect();
            SessionEvent::Plan {
                entries,
                is_update: event.is_update,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::TurnComplete(event) => SessionEvent::TurnComplete {
            stop_reason: String::from_utf8_lossy(&event.stop_reason).to_string(),
            input_tokens: event.input_tokens,
            output_tokens: event.output_tokens,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::Workspace(event) => {
            // Convert workspace events based on status
            match event.status {
                ah_rest_api_contract::types::WorkspaceStatus::Ready => {
                    let working_dir = event
                        .mount_path
                        .as_ref()
                        .map(|b| PathBuf::from(String::from_utf8_lossy(b).to_string()))
                        .unwrap_or_default();
                    let working_copy = event
                        .working_copy_mode
                        .as_ref()
                        .map(|b| String::from_utf8_lossy(b).to_string())
                        .unwrap_or_default();
                    let provider = event
                        .provider
                        .as_ref()
                        .map(|b| String::from_utf8_lossy(b).to_string())
                        .unwrap_or_default();
                    SessionEvent::WorkspacePrepared {
                        working_dir,
                        working_copy,
                        provider,
                        ts: datetime_ts,
                    }
                }
                ah_rest_api_contract::types::WorkspaceStatus::Provisioning => {
                    let mode = event
                        .working_copy_mode
                        .as_ref()
                        .map(|b| String::from_utf8_lossy(b).to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    SessionEvent::Log {
                        level: LogLevel::Info,
                        message: format!("Workspace provisioning started (mode: {})", mode),
                        tool_execution_id: None,
                        ts: datetime_ts,
                    }
                }
                ah_rest_api_contract::types::WorkspaceStatus::Error => {
                    let error_msg = event
                        .error
                        .as_ref()
                        .map(|b| String::from_utf8_lossy(b).to_string())
                        .unwrap_or_else(|| "Unknown error".to_string());
                    SessionEvent::Log {
                        level: LogLevel::Error,
                        message: format!("Workspace provisioning failed: {}", error_msg),
                        tool_execution_id: None,
                        ts: datetime_ts,
                    }
                }
            }
        }
        ah_rest_api_contract::SessionEvent::SubAgent(event) => {
            let sub_agent_id = String::from_utf8_lossy(&event.sub_agent_id).to_string();
            let parent_session_id = String::from_utf8_lossy(&event.parent_session_id).to_string();
            let inner_json = String::from_utf8_lossy(&event.inner_event).to_string();
            let inner_event: SessionEvent = match serde_json::from_str(&inner_json) {
                Ok(e) => e,
                Err(_) => {
                    // If we can't deserialize, create a log event with the raw JSON
                    SessionEvent::Log {
                        level: ah_domain_types::LogLevel::Warn,
                        message: format!("Undeserializable sub-agent event: {}", inner_json),
                        tool_execution_id: None,
                        ts: datetime_ts,
                    }
                }
            };
            SessionEvent::SubAgent {
                sub_agent_id,
                parent_session_id,
                event: Box::new(inner_event),
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::Delegation(event) => {
            let kind_str = String::from_utf8_lossy(&event.kind).to_string();
            let kind = crate::task_manager::DelegationKind::from_str_lossy(&kind_str);
            let description =
                event.description.as_ref().map(|b| String::from_utf8_lossy(b).to_string());
            let payload = event.payload.as_ref().and_then(|b| serde_json::from_slice(b).ok());
            SessionEvent::Delegation {
                kind,
                description,
                active_sub_agents: event.active_sub_agents,
                total_sub_agents: event.total_sub_agents,
                payload,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::Orchestration(event) => {
            let kind_str = String::from_utf8_lossy(&event.kind).to_string();
            let kind = crate::task_manager::OrchestrationKind::from_str_lossy(&kind_str);
            let target_session_id =
                event.target_session_id.as_ref().map(|b| String::from_utf8_lossy(b).to_string());
            let description =
                event.description.as_ref().map(|b| String::from_utf8_lossy(b).to_string());
            let payload = event.payload.as_ref().and_then(|b| serde_json::from_slice(b).ok());
            SessionEvent::Orchestration {
                kind,
                target_session_id,
                description,
                payload,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::LlmRequest(event) => SessionEvent::LlmRequest {
            model: String::from_utf8_lossy(&event.model).to_string(),
            message_count: event.message_count,
            response_summary: String::from_utf8_lossy(&event.response_summary).to_string(),
            has_tool_calls: event.has_tool_calls,
            usage: event.usage.as_deref().map(crate::task_manager::TokenUsage::from).map(Box::new),
            serving_credential_account: event
                .serving_credential_account
                .as_ref()
                .map(|a| String::from_utf8_lossy(a).to_string()),
            is_session_tied: event.is_session_tied,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::ContextFiles(event) => {
            let kind = String::from_utf8_lossy(&event.kind).to_string();
            let files_json = String::from_utf8_lossy(&event.files).to_string();
            SessionEvent::ContextFiles {
                kind,
                files_json,
                total_count: event.total_count,
                ts: datetime_ts,
            }
        }
        // Fleet events do not yet have a dedicated TaskManager-side
        // representation; surface them as info-level log lines so REST
        // clients can still observe them in the standard event stream.
        // The TUI and REST SSE consumers receive the original
        // FleetFence/FleetHost variants directly.
        ah_rest_api_contract::SessionEvent::FleetFence(event) => {
            let kind = String::from_utf8_lossy(&event.kind).to_string();
            SessionEvent::Log {
                level: LogLevel::Info,
                message: format!("fleet fence {kind}"),
                tool_execution_id: None,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::FleetHost(event) => {
            let kind = String::from_utf8_lossy(&event.kind).to_string();
            let host = String::from_utf8_lossy(&event.host).to_string();
            SessionEvent::Log {
                level: LogLevel::Info,
                message: format!("fleet host {host} {kind}"),
                tool_execution_id: None,
                ts: datetime_ts,
            }
        }
        // Session-lifecycle transition events have no dedicated core
        // SessionEvent representation; surface them as info-level log lines
        // so REST clients can still observe them in the standard event
        // stream (mirroring the FleetFence/FleetHost handling above).
        ah_rest_api_contract::SessionEvent::SessionStarted(_) => SessionEvent::Log {
            level: LogLevel::Info,
            message: "session started".to_string(),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::SessionAwaitingInput(event) => {
            let request = String::from_utf8_lossy(&event.request).to_string();
            SessionEvent::Log {
                level: LogLevel::Info,
                message: format!("session awaiting input: {request}"),
                tool_execution_id: None,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::SessionResumed(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!("session resumed by {:?}", event.deliverer),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::SessionEnded(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!("session ended: {:?}", event.outcome),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::ProxyCredentialRotated(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "proxy rotated credentials to {} (trigger {})",
                String::from_utf8_lossy(&event.account_rotated_to),
                event.trigger_status
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::ProxyRateLimitAbsorbed(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "proxy absorbed rate limit ({} attempts, {} ms)",
                event.attempts, event.cumulative_wait_ms
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::SpendWarning(event) => SessionEvent::Log {
            level: LogLevel::Warn,
            message: format!(
                "spend warning: {} {} at {}% of {} {} limit (spent {})",
                String::from_utf8_lossy(&event.scope),
                String::from_utf8_lossy(&event.window),
                event.soft_warn_percent,
                String::from_utf8_lossy(&event.unit),
                event.limit,
                event.spent
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::BudgetCircuitBreakerTripped(event) => {
            SessionEvent::Log {
                level: LogLevel::Warn,
                message: crate::local_task_manager::budget_tripped_message(&event),
                tool_execution_id: None,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::BudgetOverrideApproved(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: crate::local_task_manager::budget_approved_message(&event),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::BudgetConstraintExpired(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: crate::local_task_manager::budget_constraint_expired_message(&event),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::DispatcherRestarted(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "dispatcher restarted (campaign {}, seq {})",
                String::from_utf8_lossy(&event.campaign_id),
                event.restart_seq
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::AntiHaltingResumeConfirmed(event) => {
            SessionEvent::Log {
                level: LogLevel::Info,
                message: format!(
                    "anti-halting resume confirmed (intervention {}, stall {})",
                    String::from_utf8_lossy(&event.intervention_id),
                    String::from_utf8_lossy(&event.stall_type)
                ),
                tool_execution_id: None,
                ts: datetime_ts,
            }
        }
        // The session host's published prevented-halts count
        // (`specs/Prevented-Halts-Metric.md` PHM-AREQ1), forwarded 1:1. This
        // projection never counts anything: the number the daemon (or the live
        // recorder hosting the session) computed with
        // `ah_analytics::SessionPreventedHalts` is handed on unchanged, so the
        // status row's "N halts prevented" indicator shows the one computation
        // and the TUI holds no counting rule of its own.
        ah_rest_api_contract::SessionEvent::PreventedHalts(event) => SessionEvent::PreventedHalts {
            count: event.count,
            leaves: event.leaves.iter().map(Into::into).collect(),
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::SessionLeadershipMigrated(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "session leadership migrated: {} -> {} (os {}, flushed seq {})",
                String::from_utf8_lossy(&event.source_executor),
                String::from_utf8_lossy(&event.target_executor),
                String::from_utf8_lossy(&event.target_os),
                event.flushed_seq
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::AgentQuestion(event) => {
            // Bridge the contract's blocking-question timeline event 1:1 into
            // the ah-core event so the TUI can render an inline, answerable
            // "AGENT QUESTION" card with the blocked accent (Agent-Question-
            // Automation M7). The options are JSON-decoded from the SSZ byte
            // string; a malformed payload degrades to no options rather than
            // dropping the event.
            let options = serde_json::from_slice(&event.options_json).unwrap_or_default();
            SessionEvent::AgentQuestion {
                request: String::from_utf8_lossy(&event.request).into_owned(),
                kind: event.kind,
                prompt: String::from_utf8_lossy(&event.prompt).into_owned(),
                options,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::Participant(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "participant {} ({}): {:?}",
                String::from_utf8_lossy(&event.display_name),
                String::from_utf8_lossy(&event.participant_id),
                event.transition
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // Multi-participant framing the host injected (preamble / join-leave
        // announcement / attribution). Surfaced as an info log so the audit
        // trail is visible; the framing itself already rides on the delivered
        // message (Multi-Participant-Sessions M1).
        ah_rest_api_contract::SessionEvent::ContextInjection(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "context injection ({:?}): {}",
                event.tag,
                String::from_utf8_lossy(&event.text)
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // A login-required park (Interactive-Login-Requests M1) parks the session
        // awaiting an interactive provider login. The dedicated "LOGIN REQUIRED"
        // blocked-bucket card is M3; until then bridge it to an informational log
        // so hydration stays lossless without a bespoke card here.
        ah_rest_api_contract::SessionEvent::LoginRequired(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "login required for {} (request {})",
                String::from_utf8_lossy(&event.provider),
                String::from_utf8_lossy(&event.request)
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // An approval-required park (APR-AREQ1) is bridged to an informational
        // log, as a login park is; the inbox card is built from the event by the
        // server's inbox fold, not from this projection.
        ah_rest_api_contract::SessionEvent::ApprovalRequired(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "approval required ({}): {} (request {})",
                String::from_utf8_lossy(&event.category),
                String::from_utf8_lossy(&event.summary),
                String::from_utf8_lossy(&event.request)
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // Click-to-open link spans are a client-side source map (M4); the core
        // task-manager model has no visible card for them. Represent them as a
        // trace-level log so hydration stays lossless without cluttering the
        // Activity UI. M5/M6 consume the spans directly on the client.
        ah_rest_api_contract::SessionEvent::LinkSpans(event) => SessionEvent::Log {
            level: LogLevel::Trace,
            message: format!("link-spans({} span(s))", event.spans.len()),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // Reached only when `account_event` could not decode the event (an
        // enum spelling this build does not know): keep it visible as a log
        // line rather than dropping it.
        ah_rest_api_contract::SessionEvent::SessionWaitingForRateLimitReset(event) => {
            SessionEvent::Log {
                level: LogLevel::Info,
                message: format!(
                    "waiting out a rate limit on {} until {} ({})",
                    String::from_utf8_lossy(&event.account),
                    event.reset_at_ms,
                    String::from_utf8_lossy(&event.mode)
                ),
                tool_execution_id: None,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::SessionRateLimitWaitCompleted(event) => {
            SessionEvent::Log {
                level: LogLevel::Info,
                message: format!(
                    "rate-limit wait on {} completed: {}",
                    String::from_utf8_lossy(&event.account),
                    String::from_utf8_lossy(&event.outcome)
                ),
                tool_execution_id: None,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::SessionAccountSwitched(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "session account switched to {} ({})",
                String::from_utf8_lossy(&event.to_account),
                String::from_utf8_lossy(&event.reason)
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // A user-set priority change (`specs/Inbox-Prioritization.md`) has its
        // own domain event, so the TUI can re-sort without parsing a log line.
        ah_rest_api_contract::SessionEvent::PriorityChanged(event) => {
            SessionEvent::PriorityChanged {
                from: event.from,
                to: event.to,
                by: String::from_utf8_lossy(&event.by).to_string(),
                ts: datetime_ts,
            }
        }
        // Captured LLM traffic (HD-AREQ5) is evidence read from the AHR file,
        // not an Activity card: a trace-level line keeps hydration lossless.
        ah_rest_api_contract::SessionEvent::LlmTraffic(event) => SessionEvent::Log {
            level: LogLevel::Trace,
            message: format!(
                "llm-traffic({} {} chunk {}/{})",
                String::from_utf8_lossy(&event.exchange_id),
                String::from_utf8_lossy(&event.part),
                event.chunk_index + 1,
                event.chunk_count
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::LlmTrafficCapReached(event) => SessionEvent::Log {
            level: LogLevel::Warn,
            message: format!(
                "LLM traffic capture stopped at its cap ({} of {} bytes)",
                event.captured_bytes, event.max_bytes
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // A session-silence incident (HD-AREQ2): a warning line, so a reader
        // hydrating the session sees that the proxy stopped hearing from it.
        ah_rest_api_contract::SessionEvent::ProxySilence(event) => SessionEvent::Log {
            level: LogLevel::Warn,
            message: format!(
                "proxy-silence({} {} after {} ms)",
                String::from_utf8_lossy(&event.state),
                String::from_utf8_lossy(&event.class),
                event.silent_ms
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // The verdict an investigation reached (HD-AREQ3): the answer to
        // the line above, so it is hydrated beside it. Every field is from
        // a closed vocabulary.
        ah_rest_api_contract::SessionEvent::InvestigationVerdict(event) => SessionEvent::Log {
            level: LogLevel::Warn,
            message: format!(
                "silence-investigation({}{})",
                String::from_utf8_lossy(&event.verdict),
                match String::from_utf8_lossy(&event.mechanism) {
                    mechanism if mechanism.is_empty() => String::new(),
                    mechanism => format!(":{mechanism}"),
                }
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // The kind of the wait the park above opened (LU-M5). It refines that park,
        // so it is logged at debug level beside it rather than as a timeline item.
        ah_rest_api_contract::SessionEvent::SessionActivityObservation(event) => {
            SessionEvent::Log {
                level: LogLevel::Info,
                message: format!(
                    "{}: {}",
                    String::from_utf8_lossy(&event.name),
                    String::from_utf8_lossy(&event.payload)
                ),
                tool_execution_id: None,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::SessionAwaitingInputKind(event) => SessionEvent::Log {
            level: LogLevel::Debug,
            message: format!("session awaiting input kind: {:?}", event.kind),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::ProxyRateLimitAbsorbedReason(event) => {
            SessionEvent::Log {
                level: LogLevel::Debug,
                message: format!("proxy rate-limit absorbed, reason: {:?}", event.reason),
                tool_execution_id: None,
                ts: datetime_ts,
            }
        }
        ah_rest_api_contract::SessionEvent::SessionResumedKind(event) => SessionEvent::Log {
            level: LogLevel::Debug,
            message: format!("session resumed after wait kind: {:?}", event.kind),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // Badge attribution facts (Public-Telemetry-Badges) feed analytics,
        // not the timeline; they are logged at debug level.
        ah_rest_api_contract::SessionEvent::SessionGitCommitAttributed(_)
        | ah_rest_api_contract::SessionEvent::SessionPullRequestAttributed(_)
        | ah_rest_api_contract::SessionEvent::SessionRepoInventorySample(_)
        | ah_rest_api_contract::SessionEvent::SessionGitCommitPatchId(_)
        | ah_rest_api_contract::SessionEvent::SessionGitCommitMessageDigest(_)
        | ah_rest_api_contract::SessionEvent::SessionPullRequestMergeObserved(_)
        | ah_rest_api_contract::SessionEvent::SessionPullRequestBaseBranch(_)
        | ah_rest_api_contract::SessionEvent::SessionDeepResearchCompleted(_) => {
            SessionEvent::Log {
                level: LogLevel::Debug,
                message: "session badge attribution recorded".to_string(),
                tool_execution_id: None,
                ts: datetime_ts,
            }
        }
        // The agent's prompt-cache report feeds the warmth estimate, not the
        // timeline.
        ah_rest_api_contract::SessionEvent::AgentCacheReport(_) => SessionEvent::Log {
            level: LogLevel::Debug,
            message: "the agent reported its prompt cache".to_string(),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // A usage record (LRC-AREQ1) is bridged 1:1: every view that reads the
        // session's events feeds its usage ledger from it (the status row's
        // `N% ctx`, LRC-AREQ3). It is not a timeline item.
        ah_rest_api_contract::SessionEvent::LlmUsage(event) => SessionEvent::LlmUsage {
            record: Box::new(ah_domain_types::LlmUsageRecord::from(&event)),
            ts: datetime_ts,
        },
        // The agent's report of its own session (LRC-AREQ2: the lineage and
        // the cost popup's cross-check), bridged 1:1 for the views' usage
        // source. Not a timeline item.
        ah_rest_api_contract::SessionEvent::AgentSessionReport(event) => {
            SessionEvent::AgentSessionReport {
                report: ah_domain_types::AgentSessionReport::from(&event),
                ts: datetime_ts,
            }
        }
        // A task-manager connection's carrier (`usage_timing_carrier`),
        // folded into its usage record by the connection's reader; one that
        // reaches a client is only noted.
        ah_rest_api_contract::SessionEvent::LlmUsageTiming(_) => SessionEvent::Log {
            level: LogLevel::Debug,
            message: "a usage record's first-usage time".to_string(),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // A supervision record (Agent Session Supervision §10.1): a view
        // notes its phase.
        ah_rest_api_contract::SessionEvent::SessionSupervision(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "supervision: {} ({})",
                String::from_utf8_lossy(&event.phase),
                String::from_utf8_lossy(&event.subject)
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // A runner's report to its daemon (Agent Session Supervision §3.3),
        // never served; one that reaches a client is only noted.
        ah_rest_api_contract::SessionEvent::RunnerReport(_) => SessionEvent::Log {
            level: LogLevel::Debug,
            message: "a runner report".to_string(),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::ProxyOverloadHold(event) => SessionEvent::Log {
            level: LogLevel::Warn,
            message: format!(
                "provider-overload({} {} hand-offs, held {} ms)",
                String::from_utf8_lossy(&event.phase),
                event.handoffs,
                event.held_ms
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::OverloadResume(event) => SessionEvent::Log {
            level: LogLevel::Warn,
            message: format!(
                "overload-resume({} {})",
                String::from_utf8_lossy(&event.state),
                String::from_utf8_lossy(&event.reason)
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::AntiHalting(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!("anti-halting({})", event.display_summary()),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // The session's account handoff, which a migration or a seed reads
        // from the recording; a view only notes it.
        ah_rest_api_contract::SessionEvent::SessionAccountHandoff(_) => SessionEvent::Log {
            level: LogLevel::Debug,
            message: "the session's account handoff".to_string(),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        // A command handed to a person and its return (ICH1 D0): the inbox
        // folds them into its `interactive_command` item; a client's timeline
        // notes them, like the other waits on a person above.
        ah_rest_api_contract::SessionEvent::CommandHandedToPerson(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "command {} handed to a person: {}",
                String::from_utf8_lossy(&event.command.id),
                String::from_utf8_lossy(&event.command.reason)
            ),
            tool_execution_id: None,
            ts: datetime_ts,
        },
        ah_rest_api_contract::SessionEvent::CommandReturned(event) => SessionEvent::Log {
            level: LogLevel::Info,
            message: match (event.outcome, event.exit_status) {
                (ah_rest_api_contract::CommandReturnOutcome::Exited, Some(status)) => format!(
                    "command {} exited with status {status} while with a person",
                    String::from_utf8_lossy(&event.command_id)
                ),
                (ah_rest_api_contract::CommandReturnOutcome::Exited, None) => format!(
                    "command {} exited while with a person",
                    String::from_utf8_lossy(&event.command_id)
                ),
                (ah_rest_api_contract::CommandReturnOutcome::HandedBack, _) => format!(
                    "command {} handed back to the agent",
                    String::from_utf8_lossy(&event.command_id)
                ),
                (ah_rest_api_contract::CommandReturnOutcome::Killed, _) => format!(
                    "command {} was terminated while with a person",
                    String::from_utf8_lossy(&event.command_id)
                ),
            },
            tool_execution_id: None,
            ts: datetime_ts,
        },
    }
}

/// Decode timestamps from both the current millisecond contract and legacy
/// second-based events. Treating milliseconds as seconds overflows chrono's
/// range and silently replaces real event ordering with ingestion time.
pub(crate) fn session_event_timestamp_to_datetime(timestamp: u64) -> chrono::DateTime<chrono::Utc> {
    let parsed = i64::try_from(timestamp).ok().and_then(|timestamp| {
        if timestamp < 10_000_000_000 {
            chrono::DateTime::from_timestamp(timestamp, 0)
        } else {
            chrono::DateTime::from_timestamp_millis(timestamp)
        }
    });
    parsed.unwrap_or_else(chrono::Utc::now)
}

/// The `POST /api/v1/tasks` request a task launch sends: the REST task
/// manager's, and (Self-Hosted-Fleet M14) the daemon's when it creates a
/// launch with a fleet target on a connected server
/// (`ah_server::fleet_tasks`), so both describe a launch the same way.
///
/// # Errors
///
/// The launch names a sandbox profile a server does not support
/// ([`crate::agent_executor::server_sandbox_profile_refusal`]). Nothing has
/// been sent.
pub fn create_task_request_for_launch(
    params: &TaskLaunchParams,
) -> Result<ah_rest_api_contract::CreateTaskRequest, String> {
    if let Some(why) = params
        .sandbox_profile()
        .and_then(crate::agent_executor::server_sandbox_profile_refusal)
    {
        return Err(why);
    }
    let selector_repo = starting_point_selector_repo(params.starting_point());
    let repository = selector_repo.as_deref().or_else(|| {
        let repository = params.repository();
        (!repository.is_empty()).then_some(repository)
    });
    let repo_url = repository.and_then(|repository| url::Url::parse(repository).ok());
    let workspace_path = repository.filter(|_| repo_url.is_none()).map(str::to_string);

    // Use agents directly from parameters
    let agents: Vec<ah_domain_types::AgentChoice> = params.models().to_vec();

    let repo = ah_rest_api_contract::RepoConfig {
        mode: if repo_url.is_some() {
            ah_rest_api_contract::RepoMode::Git
        } else {
            ah_rest_api_contract::RepoMode::None
        },
        url: repo_url,
        branch: Some(params.branch().to_string()),
        commit: None,
    };

    let runtime = ah_rest_api_contract::RuntimeConfig {
        runtime_type: ah_rest_api_contract::RuntimeType::Local,
        devcontainer_path: None,
        resources: None,
    };

    // Convert AgentOutputConfig to REST API OutputConfig
    let output_config = params.output_config();
    let output = ah_rest_api_contract::OutputConfig {
        format: match output_config.output_format {
            ah_domain_types::OutputFormat::Text => ah_rest_api_contract::OutputFormatConfig::Text,
            ah_domain_types::OutputFormat::BasicText => {
                ah_rest_api_contract::OutputFormatConfig::BasicText
            }
            ah_domain_types::OutputFormat::Json => ah_rest_api_contract::OutputFormatConfig::Json,
            ah_domain_types::OutputFormat::StreamJson => {
                ah_rest_api_contract::OutputFormatConfig::StreamJson
            }
        },
        flavor: match output_config.agent_ui_style {
            ah_domain_types::AgentUiStyle::Native => {
                ah_rest_api_contract::OutputFlavorConfig::Native
            }
            ah_domain_types::AgentUiStyle::Ah => ah_rest_api_contract::OutputFlavorConfig::Ah,
        },
        non_interactive: output_config.non_interactive,
    };

    // Build sandbox configuration from task launch parameters.
    //
    // A launch that names `disabled` (the TUI's choice, or a caller that
    // needs the host) says so as `sandbox.profile`: a task with no `sandbox`
    // runs under the executor launcher's default profile, `local`
    // (`specs/CLI/sandbox.md` § Sandbox Profile Selection and Shared Flags,
    // decided 2026-12-01), so leaving it out no longer means "unsandboxed".
    // Otherwise a sandbox config is sent only when a sandbox option is set.
    let disabled = crate::agent_executor::DISABLED_SANDBOX_PROFILE;
    let sandbox = if params.sandbox_profile() == Some(disabled) {
        Some(ah_rest_api_contract::SandboxConfig {
            profile: Some(disabled.to_string()),
            ..ah_rest_api_contract::SandboxConfig::default()
        })
    } else if params.allow_egress().is_some()
        || params.allow_containers().is_some()
        || params.allow_vms().is_some()
    {
        let mut sandbox_config = ah_rest_api_contract::SandboxConfig::default();

        // Map individual options to SandboxConfig fields
        if let Some(allow_egress) = params.allow_egress() {
            sandbox_config.allow_network = Some(allow_egress);
        }
        if let Some(allow_containers) = params.allow_containers() {
            sandbox_config.containers = Some(allow_containers);
        }
        if let Some(allow_vms) = params.allow_vms() {
            sandbox_config.vm = Some(allow_vms);
            // If VMs are allowed, also allow KVM for hardware acceleration
            if allow_vms {
                sandbox_config.allow_kvm = Some(true);
            }
        }

        Some(sandbox_config)
    } else {
        None
    };

    Ok(ah_rest_api_contract::CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: params.description().to_string(),
        repo,
        runtime,
        workspace: None,
        workspace_path,
        working_copy_mode: None,
        sandbox,
        secret_shielding: None,
        sudo: None,
        agents,
        llm_provider: None,
        statistics: None,
        delivery: None,
        output,
        task_executor: None, // Uses default (native for API)
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
        webhooks: vec![],
        fleet: None, // No fleet configuration
        from_snapshot: starting_point_snapshot_selector(params.starting_point()),
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        // Tasks started here arrived on the CLI channel, so their
        // feedback requests return to it (Communication-Channels.md).
        origin: Some(ah_rest_api_contract::ChannelOrigin::surface(
            ah_rest_api_contract::builtin_channel::CLI,
        )),
        sub_session_launch: None,
        priority: None,
        origin_front_end: params.origin_front_end().cloned(),
        allowed_tools: None,
        completion_criteria: None,
    })
}

#[async_trait]
impl<C> TaskManager for GenericRestTaskManager<C>
where
    C: RestApiClient + Clone + 'static,
{
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {
        // REST task manager doesn't have local agent execution, so this is a no-op
    }

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        if let Some(refusal) = &self.launch_refusal {
            return TaskLaunchResult::Failure {
                error: refusal.clone(),
            };
        }
        let request = match create_task_request_for_launch(&params) {
            Ok(request) => request,
            Err(error) => return TaskLaunchResult::Failure { error },
        };

        // Make the API call
        match self.client.create_task(&request).await {
            Ok(response) => TaskLaunchResult::Success {
                session_ids: response.session_ids,
                working_dirs: vec![], // REST API doesn't provide working dirs yet
            },
            Err(e) => TaskLaunchResult::Failure {
                error: format!("Request failed: {}", e),
            },
        }
    }

    fn task_events_receiver(&self, task_id: &str) -> broadcast::Receiver<SessionEvent> {
        let task_id = task_id.to_string();
        let client = self.client.clone();

        // Create a broadcast channel for this task's events
        let (tx, rx) = broadcast::channel(1000);

        // Spawn a task to consume the REST stream and forward events to the broadcast channel
        tokio::spawn(async move {
            match client.stream_session_events(&task_id).await {
                Ok(mut stream) => {
                    while let Some(result) = stream.next().await {
                        match result {
                            Ok(api_event) => {
                                let task_event = session_event_from_contract(api_event);
                                let _ = tx.send(task_event);
                            }
                            Err(e) => {
                                // Send an error event
                                let error_event = SessionEvent::Log {
                                    level: LogLevel::Error,
                                    message: format!("Event stream error: {}", e),
                                    tool_execution_id: None,
                                    ts: chrono::Utc::now(),
                                };
                                let _ = tx.send(error_event);
                            }
                        }
                    }
                }
                Err(e) => {
                    // Send an error event
                    let error_event = SessionEvent::Log {
                        level: LogLevel::Error,
                        message: format!("Failed to connect to event stream: {}", e),
                        tool_execution_id: None,
                        ts: chrono::Utc::now(),
                    };
                    let _ = tx.send(error_event);
                }
            }
        });

        rx
    }

    async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
        match self.client.list_sessions(None).await {
            Ok(response) => {
                // SH-AREQ6: the handles in full when the list holds more than
                // one scope, short otherwise.
                let full = ah_rest_api_contract::SessionHandleView::listing_is_full(
                    response.items.iter().filter_map(|session| session.handle.as_ref()),
                );
                let tasks: Vec<TaskExecution> = response
                    .items
                    .into_iter()
                    .map(|session| TaskExecution {
                        handle: session.handle.as_ref().map(|handle| handle.shown(full)),
                        id: session.id,
                        repository: session.vcs.repo_url.unwrap_or_else(|| "unknown".to_string()),
                        branch: session.vcs.branch.unwrap_or_else(|| "main".to_string()),
                        agents: vec![session.agent.clone()],
                        state: TaskState::from(session.status),
                        timestamp: session.started_at.map(|dt| dt.to_rfc3339()).unwrap_or_default(),
                        activity: vec![session.task.prompt.clone()],
                        delivery_status: vec![], // TODO: populate from session data if available
                        working_dir: None,       // Not available from REST API yet
                    })
                    .collect();

                // For now, return empty drafts and all tasks as executions (drafts would need separate API)
                (vec![], tasks)
            }
            Err(e) => {
                tracing::warn!("Failed to list sessions: {}", e);
                (vec![], vec![])
            }
        }
    }

    async fn save_draft_task(
        &self,
        draft_id: &str,
        description: &str,
        repository: &str,
        branch: &str,
        models: &[ah_domain_types::AgentChoice],
    ) -> crate::task_manager::SaveDraftResult {
        match self
            .client
            .save_draft_task(draft_id, description, repository, branch, models)
            .await
        {
            Ok(()) => crate::task_manager::SaveDraftResult::Success,
            Err(e) => crate::task_manager::SaveDraftResult::Failure {
                error: format!("Failed to save draft to remote server: {}", e),
            },
        }
    }

    async fn stop_task(&self, task_id: &str) -> TaskStopResult {
        match self.client.stop_session(task_id, None).await {
            Ok(()) => TaskStopResult::Success,
            Err(e) => TaskStopResult::Failure {
                error: format!("Failed to stop session {}: {}", task_id, e),
            },
        }
    }

    fn description(&self) -> &str {
        "REST API Task Manager (generic implementation)"
    }
}

fn starting_point_snapshot_selector(
    starting_point: &crate::task_manager::StartingPoint,
) -> Option<String> {
    match starting_point {
        crate::task_manager::StartingPoint::FilesystemSnapshot { snapshot_id } => {
            Some(snapshot_id.to_string())
        }
        _ => None,
    }
}

fn starting_point_selector_repo(
    starting_point: &crate::task_manager::StartingPoint,
) -> Option<String> {
    let crate::task_manager::StartingPoint::FilesystemSnapshot { snapshot_id } = starting_point
    else {
        return None;
    };
    selector_repository(snapshot_id).map(str::to_string)
}

/// Type alias for the most common usage: RestTaskManager with a dynamic RestApiClient
pub type RestTaskManager = GenericRestTaskManager<Box<dyn RestApiClient>>;

#[async_trait]
impl RestApiClient for ah_rest_client::RestClient {
    fn active_team(&self) -> Option<String> {
        self.auth().team_id().map(str::to_string)
    }

    fn set_active_team(&mut self, team: Option<String>) {
        self.set_active_team(team);
    }

    async fn create_task(
        &self,
        request: &ah_rest_api_contract::CreateTaskRequest,
    ) -> Result<ah_rest_api_contract::CreateTaskResponse, Box<dyn std::error::Error + Send + Sync>>
    {
        self.create_task(request)
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
    }

    async fn stream_session_events(
        &self,
        session_id: &str,
    ) -> Result<
        Pin<
            Box<
                dyn Stream<
                        Item = Result<
                            ah_rest_api_contract::SessionEvent,
                            Box<dyn std::error::Error + Send + Sync>,
                        >,
                    > + Send,
            >,
        >,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        // The TUI follows the session live: resume when the hub ends the
        // stream, rather than lose the rest of its events.
        let stream = self
            .follow_session_events(session_id, None)
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
        let mapped_stream = stream
            .map(|item| item.map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>));
        Ok(Box::pin(mapped_stream))
    }

    async fn list_sessions(
        &self,
        filters: Option<&ah_rest_api_contract::FilterQuery>,
    ) -> Result<ah_rest_api_contract::SessionListResponse, Box<dyn std::error::Error + Send + Sync>>
    {
        self.list_sessions(filters)
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
    }

    async fn list_repositories(
        &self,
        org_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<Vec<ah_rest_api_contract::Repository>, Box<dyn std::error::Error + Send + Sync>>
    {
        self.list_repositories(org_id, project_id)
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
    }

    async fn get_repository_branches(
        &self,
        repository_id: &str,
    ) -> Result<Vec<ah_rest_api_contract::BranchInfo>, Box<dyn std::error::Error + Send + Sync>>
    {
        self.get_repository_branches(repository_id)
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
    }

    async fn save_draft_task(
        &self,
        draft_id: &str,
        description: &str,
        repository: &str,
        branch: &str,
        models: &[ah_domain_types::AgentChoice],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.save_draft_task(draft_id, description, repository, branch, models)
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
    }

    async fn stop_session(
        &self,
        session_id: &str,
        reason: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.stop_session(session_id, reason)
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
    }

    async fn get_repository_files(
        &self,
        repository_id: &str,
    ) -> Result<Vec<ah_rest_api_contract::RepositoryFile>, Box<dyn std::error::Error + Send + Sync>>
    {
        self.get_repository_files(repository_id)
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_manager::StartingPoint;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Clone, Default)]
    struct RecordingRestClient {
        requests: Arc<Mutex<Vec<ah_rest_api_contract::CreateTaskRequest>>>,
    }

    impl RecordingRestClient {
        fn take_requests(&self) -> Vec<ah_rest_api_contract::CreateTaskRequest> {
            std::mem::take(&mut *self.requests.lock().expect("requests mutex poisoned"))
        }
    }

    #[async_trait]
    impl RestApiClient for RecordingRestClient {
        async fn create_task(
            &self,
            request: &ah_rest_api_contract::CreateTaskRequest,
        ) -> Result<
            ah_rest_api_contract::CreateTaskResponse,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            self.requests.lock().expect("requests mutex poisoned").push(request.clone());
            Ok(ah_rest_api_contract::CreateTaskResponse {
                task_id: "task-m64-rest-mapper".to_string(),
                session_ids: vec!["session-m64-rest-mapper".to_string()],
                status: ah_rest_api_contract::SessionStatus::Queued,
                links: ah_rest_api_contract::TaskLinks {
                    self_link: "/api/v1/tasks/task-m64-rest-mapper".to_string(),
                    events: "/api/v1/sessions/session-m64-rest-mapper/events".to_string(),
                    logs: "/api/v1/sessions/session-m64-rest-mapper/logs".to_string(),
                },
                fleet: None,
                phase: None,
                executive_summary: None,
                elapsed_ms: None,
                origins: Vec::new(),
            })
        }

        async fn stream_session_events(
            &self,
            _session_id: &str,
        ) -> Result<
            Pin<
                Box<
                    dyn Stream<
                            Item = Result<
                                ah_rest_api_contract::SessionEvent,
                                Box<dyn std::error::Error + Send + Sync>,
                            >,
                        > + Send,
                >,
            >,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            Ok(Box::pin(futures::stream::empty()))
        }

        async fn list_sessions(
            &self,
            _filters: Option<&ah_rest_api_contract::FilterQuery>,
        ) -> Result<
            ah_rest_api_contract::SessionListResponse,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            unimplemented!("not used by request-mapping tests")
        }

        async fn list_repositories(
            &self,
            _tenant_id: Option<&str>,
            _project_id: Option<&str>,
        ) -> Result<Vec<ah_rest_api_contract::Repository>, Box<dyn std::error::Error + Send + Sync>>
        {
            unimplemented!("not used by request-mapping tests")
        }

        async fn get_repository_branches(
            &self,
            _repository_id: &str,
        ) -> Result<Vec<ah_rest_api_contract::BranchInfo>, Box<dyn std::error::Error + Send + Sync>>
        {
            unimplemented!("not used by request-mapping tests")
        }

        async fn save_draft_task(
            &self,
            _draft_id: &str,
            _description: &str,
            _repository: &str,
            _branch: &str,
            _models: &[ah_domain_types::AgentChoice],
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            unimplemented!("not used by request-mapping tests")
        }

        async fn stop_session(
            &self,
            _session_id: &str,
            _reason: Option<&str>,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            unimplemented!("not used by request-mapping tests")
        }

        async fn get_repository_files(
            &self,
            _repository_id: &str,
        ) -> Result<
            Vec<ah_rest_api_contract::RepositoryFile>,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            unimplemented!("not used by request-mapping tests")
        }
    }

    fn rest_task_manager_test_agent() -> AgentChoice {
        AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rest_task_manager_preserves_starting_point_selectors_for_rest() {
        let log_dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-core-rest-task-manager");
        std::fs::create_dir_all(&log_dir).expect("create rest task manager test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "rest_task_manager_preserves_starting_point_selectors_for_rest-{}-{timestamp}.log",
            std::process::id(),
        ));
        std::fs::write(&log_path, b"starting-point REST selector preservation\n")
            .expect("write rest task manager test log");

        let auto = crate::task_manager::StartingPoint::FilesystemSnapshot {
            snapshot_id: "auto:https://github.com/example/repo.git".to_string(),
        };
        assert_eq!(
            starting_point_snapshot_selector(&auto).as_deref(),
            Some("auto:https://github.com/example/repo.git"),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            starting_point_selector_repo(&auto).as_deref(),
            Some("https://github.com/example/repo.git"),
            "log={}",
            log_path.display()
        );
        let local_auto = crate::task_manager::StartingPoint::FilesystemSnapshot {
            snapshot_id: "auto:/workspaces/local-repo".to_string(),
        };
        assert_eq!(
            starting_point_snapshot_selector(&local_auto).as_deref(),
            Some("auto:/workspaces/local-repo"),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            starting_point_selector_repo(&local_auto).as_deref(),
            Some("/workspaces/local-repo"),
            "log={}",
            log_path.display()
        );

        let specific = crate::task_manager::StartingPoint::FilesystemSnapshot {
            snapshot_id: "sp-artifact-sha256-specific".to_string(),
        };
        assert_eq!(
            starting_point_snapshot_selector(&specific).as_deref(),
            Some("sp-artifact-sha256-specific"),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            starting_point_selector_repo(&specific),
            None,
            "log={}",
            log_path.display()
        );
        std::fs::write(
            &log_path,
            b"auto_selector=auto:https://github.com/example/repo.git\nauto_repo=https://github.com/example/repo.git\nlocal_auto=auto:/workspaces/local-repo\nspecific=sp-artifact-sha256-specific\n",
        )
        .expect("write rest task manager test result log");
    }

    /// Sandbox Profiles SBP-M3, decision B (2026-12-01): a REST task with no
    /// `sandbox` runs under the launcher's default, `local`, so a launch that
    /// names `disabled` must say so in the request (`sandbox.profile`), and one
    /// that names nothing still sends no `sandbox`.
    #[test]
    #[serial_test::parallel(env)]
    fn a_disabled_launch_names_its_profile_in_the_rest_request() {
        let params = |profile: Option<&str>| {
            let mut builder = TaskLaunchParams::builder()
                .starting_point(StartingPoint::FilesystemSnapshot {
                    snapshot_id: "auto:/workspaces/local-repo".to_string(),
                })
                .working_copy_mode(crate::WorkingCopyMode::InPlace)
                .description("sandbox request".to_string())
                .agents(vec![rest_task_manager_test_agent()])
                .agent_type(AgentSoftware::Claude)
                .task_id("task-sbp-m3-disabled".to_string());
            if let Some(profile) = profile {
                builder = builder.sandbox_profile(profile.to_string());
            }
            builder.build().expect("valid task launch params")
        };
        let disabled =
            create_task_request_for_launch(&params(Some("disabled"))).expect("a supported profile");
        assert_eq!(
            disabled.sandbox.as_ref().and_then(|sandbox| sandbox.profile.as_deref()),
            Some("disabled"),
            "{:?}",
            disabled.sandbox
        );
        // Negative control: no request sends no `sandbox` (the default).
        let unnamed = create_task_request_for_launch(&params(None)).expect("no profile named");
        assert_eq!(unnamed.sandbox, None);
        // `local` is the default, and an empty name is none.
        for name in ["local", ""] {
            let request =
                create_task_request_for_launch(&params(Some(name))).expect("a supported profile");
            assert_eq!(request.sandbox, None, "{name:?}");
        }
        // A profile the server does not support is refused, never left out.
        for name in ["default-tight", "vm", "team-profile"] {
            let refused = create_task_request_for_launch(&params(Some(name)));
            assert!(
                matches!(&refused, Err(why)
                    if why.contains(&format!("sandbox.profile {name:?} is not supported"))
                        && why.contains("nothing was started")),
                "the client must refuse the profile {name}: {refused:?}"
            );
        }
    }

    /// A manager told why its launches are refused answers with that and sends
    /// nothing; told nothing, it sends the same task.
    #[tokio::test]
    async fn a_refusing_manager_launches_nothing() {
        for refusal in [Some("refusing to launch: a reason".to_string()), None] {
            let client = RecordingRestClient::default();
            let manager =
                GenericRestTaskManager::new(client.clone()).refusing_launches(refusal.clone());
            let params = TaskLaunchParams::builder()
                .starting_point(StartingPoint::FilesystemSnapshot {
                    snapshot_id: "auto:/workspaces/local-repo".to_string(),
                })
                .working_copy_mode(crate::WorkingCopyMode::InPlace)
                .description("a task".to_string())
                .agents(vec![rest_task_manager_test_agent()])
                .agent_type(AgentSoftware::Claude)
                .task_id("task-refused-launch".to_string())
                .build()
                .expect("valid task launch params");
            let result = manager.launch_task(params).await;
            let sent = client.take_requests().len();
            assert_eq!(sent, usize::from(refusal.is_none()), "sent: {result:?}");
            if let Some(refusal) = refusal {
                assert!(
                    matches!(&result, TaskLaunchResult::Failure { error } if *error == refusal),
                    "{result:?}"
                );
            }
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_task_manager_maps_local_auto_selector_to_workspace_path() {
        let log_dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-core-rest-task-manager");
        std::fs::create_dir_all(&log_dir).expect("create rest task manager test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "rest_task_manager_maps_local_auto_selector_to_workspace_path-{}-{timestamp}.log",
            std::process::id(),
        ));
        std::fs::write(&log_path, b"starting local selector request mapping test\n")
            .expect("write rest task manager mapping test log");

        let client = RecordingRestClient::default();
        let manager = GenericRestTaskManager::new(client.clone());
        let params = TaskLaunchParams::builder()
            .starting_point(StartingPoint::FilesystemSnapshot {
                snapshot_id: "auto:/workspaces/local-repo".to_string(),
            })
            .working_copy_mode(crate::WorkingCopyMode::InPlace)
            .description("verify local auto selector mapping".to_string())
            .agents(vec![rest_task_manager_test_agent()])
            .agent_type(AgentSoftware::Claude)
            .task_id("task-m64-local-selector".to_string())
            .build()
            .expect("valid task launch params");

        let result = manager.launch_task(params).await;
        assert!(
            matches!(result, TaskLaunchResult::Success { .. }),
            "launch should call recording REST client successfully; result={result:?}; log={}",
            log_path.display()
        );
        let requests = client.take_requests();
        assert_eq!(requests.len(), 1, "log={}", log_path.display());
        let request = &requests[0];
        assert_eq!(
            request.from_snapshot.as_deref(),
            Some("auto:/workspaces/local-repo"),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            request.workspace_path.as_deref(),
            Some("/workspaces/local-repo"),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            request.repo.mode,
            ah_rest_api_contract::RepoMode::None,
            "local path selectors must not be misclassified as Git URLs; log={}",
            log_path.display()
        );
        assert!(
            request.repo.url.is_none(),
            "local path selectors must not populate repo.url; log={}",
            log_path.display()
        );
        std::fs::write(
            &log_path,
            b"from_snapshot=auto:/workspaces/local-repo\nworkspace_path=/workspaces/local-repo\nrepo_mode=none\n",
        )
        .expect("write rest task manager mapping test result log");
    }

    /// Verifies TaskLaunchParams validation rejects invalid inputs.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_task_manager_validates_parameters() {
        // Test that TaskLaunchParams validation works correctly

        // Empty description should fail validation
        let result = TaskLaunchParams::builder()
            .repository("https://github.com/test/repo".to_string())
            .branch("main".to_string())
            .description("".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }])
            .agent_type(AgentSoftware::Claude)
            .task_id("test-task-id".to_string())
            .build();
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "Task description cannot be empty");

        // Empty models should fail validation
        let result = TaskLaunchParams::builder()
            .repository("https://github.com/test/repo".to_string())
            .branch("main".to_string())
            .description("Test task".to_string())
            .agents(vec![])
            .agent_type(AgentSoftware::Claude)
            .task_id("test-task-id".to_string())
            .build();
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "At least one model must be selected");

        // Empty repository should fail validation
        let result = TaskLaunchParams::builder()
            .repository("".to_string())
            .branch("main".to_string())
            .description("Test task".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }])
            .agent_type(AgentSoftware::Claude)
            .task_id("test-task-id".to_string())
            .build();
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "Repository cannot be empty");

        // Empty branch should fail validation
        let result = TaskLaunchParams::builder()
            .repository("https://github.com/test/repo".to_string())
            .branch("".to_string())
            .description("Test task".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }])
            .agent_type(AgentSoftware::Claude)
            .task_id("test-task-id".to_string())
            .build();
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "Branch cannot be empty");

        // Invalid URL validation happens in launch_task, not in constructor
        // So "not-a-url" will pass TaskLaunchParams validation but fail in launch_task

        // Valid parameters should succeed
        let result = TaskLaunchParams::builder()
            .repository("https://github.com/test/repo".to_string())
            .branch("main".to_string())
            .description("Test task".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }])
            .agent_type(AgentSoftware::Claude)
            .task_id("test-task-id".to_string())
            .build();
        assert!(result.is_ok());
    }

    /// Verifies the RestApiClient trait compiles correctly.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_task_manager_has_correct_description() {
        // Test that the trait compiles correctly
        // Since we can't instantiate clients in this crate, we just verify compilation
        fn _test_trait_compilation() {
            // Touch the trait type to ensure it exists and compiles
            let _ = std::mem::size_of::<Option<&'static dyn super::RestApiClient>>();
        }
        _test_trait_compilation();
    }

    /// Session-Viewer-UI-Extensions M1: the contract → core `SessionEvent`
    /// conversion ([`session_event_from_contract`]) that drives the Agent
    /// Activity hydration path must lower the four activity-bearing variants —
    /// thought / tool_use / tool_result / file_edit — into the matching core
    /// variants without losing their payload. This pins the boundary the TUI's
    /// `handle_session_event` consumes so a hydrated timeline reproduces what
    /// the live SSE stream produces.
    #[test]
    #[serial_test::parallel(env)]
    fn test_contract_session_event_to_core_conversion_roundtrip() {
        use ah_rest_api_contract::{SessionEvent as Contract, SessionToolStatus};

        // --- thought ---
        let contract_thought = Contract::thought(
            "analyze the code".to_string(),
            Some("reason".to_string()),
            1_000,
        );
        match session_event_from_contract(contract_thought) {
            SessionEvent::Thought {
                thought, reasoning, ..
            } => {
                assert_eq!(thought, "analyze the code");
                assert_eq!(reasoning.as_deref(), Some("reason"));
            }
            other => panic!("thought did not convert to core Thought: {other:?}"),
        }

        // --- tool_use ---
        let contract_tool_use = Contract::tool_use(
            "bash".to_string(),
            "{\"cmd\":\"ls -la\"}".to_string(),
            "exec-1".to_string(),
            SessionToolStatus::Started,
            2_000,
        );
        match session_event_from_contract(contract_tool_use) {
            SessionEvent::ToolUse {
                tool_name,
                tool_args,
                tool_execution_id,
                status,
                ..
            } => {
                assert_eq!(tool_name, "bash");
                assert_eq!(tool_execution_id, "exec-1");
                assert_eq!(status, ToolStatus::Started);
                // tool_args is parsed from the JSON byte string without loss.
                assert_eq!(tool_args["cmd"], serde_json::json!("ls -la"));
            }
            other => panic!("tool_use did not convert to core ToolUse: {other:?}"),
        }

        // --- tool_result ---
        let contract_tool_result = Contract::tool_result(
            "bash".to_string(),
            "total 0\n".to_string(),
            "exec-1".to_string(),
            SessionToolStatus::Completed,
            3_000,
        );
        match session_event_from_contract(contract_tool_result) {
            SessionEvent::ToolResult {
                tool_name,
                tool_output,
                tool_execution_id,
                status,
                ..
            } => {
                assert_eq!(tool_name, "bash");
                assert_eq!(tool_output, "total 0\n");
                assert_eq!(tool_execution_id, "exec-1");
                assert_eq!(status, ToolStatus::Completed);
            }
            other => panic!("tool_result did not convert to core ToolResult: {other:?}"),
        }

        // --- file_edit ---
        let contract_file_edit = Contract::file_edit(
            "src/main.rs".to_string(),
            12,
            3,
            Some("refactor entrypoint".to_string()),
            4_000,
        );
        match session_event_from_contract(contract_file_edit) {
            SessionEvent::FileEdit {
                file_path,
                lines_added,
                lines_removed,
                description,
                ..
            } => {
                assert_eq!(file_path, "src/main.rs");
                assert_eq!(lines_added, 12);
                assert_eq!(lines_removed, 3);
                assert_eq!(description.as_deref(), Some("refactor entrypoint"));
            }
            other => panic!("file_edit did not convert to core FileEdit: {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn contract_session_event_timestamp_preserves_seconds_and_milliseconds() {
        let log_dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-core-rest-task-manager");
        std::fs::create_dir_all(&log_dir).expect("create REST timestamp test log directory");
        let log_path = log_dir.join(format!(
            "contract-session-event-timestamp-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let seconds = 1_700_000_000_u64;
        let milliseconds = 1_700_000_000_123_u64;
        let seconds_ts = session_event_timestamp_to_datetime(seconds);
        let milliseconds_ts = session_event_timestamp_to_datetime(milliseconds);
        std::fs::write(
            &log_path,
            format!(
                "seconds={} decoded_seconds={}\nmilliseconds={} decoded_milliseconds={}\n",
                seconds,
                seconds_ts.timestamp(),
                milliseconds,
                milliseconds_ts.timestamp_millis()
            ),
        )
        .expect("write REST timestamp test log");

        assert_eq!(
            seconds_ts.timestamp(),
            seconds as i64,
            "log={}",
            log_path.display()
        );
        assert_eq!(
            milliseconds_ts.timestamp_millis(),
            milliseconds as i64,
            "log={}",
            log_path.display()
        );
    }

    /// A mock REST client that records the active team it is scoped to on every
    /// `list_sessions` call, so a test can prove the dashboard fetches by the
    /// currently-selected team and that switching re-scopes the fetch.
    #[derive(Clone, Default)]
    struct TeamRecordingClient {
        active_team: Option<String>,
        /// The active team observed on each `list_sessions` call, in order.
        listed_teams: Arc<Mutex<Vec<Option<String>>>>,
    }

    #[async_trait]
    impl RestApiClient for TeamRecordingClient {
        fn active_team(&self) -> Option<String> {
            self.active_team.clone()
        }

        fn set_active_team(&mut self, team: Option<String>) {
            self.active_team = team;
        }

        async fn create_task(
            &self,
            _request: &ah_rest_api_contract::CreateTaskRequest,
        ) -> Result<
            ah_rest_api_contract::CreateTaskResponse,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            unimplemented!("not used by the team-switch test")
        }

        async fn stream_session_events(
            &self,
            _session_id: &str,
        ) -> Result<
            Pin<
                Box<
                    dyn Stream<
                            Item = Result<
                                ah_rest_api_contract::SessionEvent,
                                Box<dyn std::error::Error + Send + Sync>,
                            >,
                        > + Send,
                >,
            >,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            Ok(Box::pin(futures::stream::empty()))
        }

        async fn list_sessions(
            &self,
            _filters: Option<&ah_rest_api_contract::FilterQuery>,
        ) -> Result<
            ah_rest_api_contract::SessionListResponse,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            // Record the team this fetch is scoped to — the observable proof that
            // the dashboard fetches by the currently-selected team.
            self.listed_teams
                .lock()
                .expect("listed_teams mutex poisoned")
                .push(self.active_team.clone());
            Ok(ah_rest_api_contract::SessionListResponse {
                items: vec![],
                next_page: None,
                total: Some(0),
                offset: None,
            })
        }

        async fn list_repositories(
            &self,
            _tenant_id: Option<&str>,
            _project_id: Option<&str>,
        ) -> Result<Vec<ah_rest_api_contract::Repository>, Box<dyn std::error::Error + Send + Sync>>
        {
            unimplemented!("not used by the team-switch test")
        }

        async fn get_repository_branches(
            &self,
            _repository_id: &str,
        ) -> Result<Vec<ah_rest_api_contract::BranchInfo>, Box<dyn std::error::Error + Send + Sync>>
        {
            unimplemented!("not used by the team-switch test")
        }

        async fn save_draft_task(
            &self,
            _draft_id: &str,
            _description: &str,
            _repository: &str,
            _branch: &str,
            _models: &[ah_domain_types::AgentChoice],
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            unimplemented!("not used by the team-switch test")
        }

        async fn stop_session(
            &self,
            _session_id: &str,
            _reason: Option<&str>,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            unimplemented!("not used by the team-switch test")
        }

        async fn get_repository_files(
            &self,
            _repository_id: &str,
        ) -> Result<
            Vec<ah_rest_api_contract::RepositoryFile>,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            unimplemented!("not used by the team-switch test")
        }
    }

    /// Org-Team OT4 verification (TUI half of
    /// `test_dashboard_fetches_by_selected_team`): the REST task manager fetches
    /// the dashboard by the currently-selected team and offers a switcher across
    /// the user's teams/orgs; switching re-scopes the underlying client so the
    /// next fetch carries the new team.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_dashboard_fetches_by_selected_team() {
        const TEAM_A: &str = "a1111111-0000-0000-0000-000000000001";
        const TEAM_B: &str = "b2222222-0000-0000-0000-000000000002";
        const ORG_A: &str = "aaaaaaaa-0000-0000-0000-000000000001";
        const ORG_B: &str = "bbbbbbbb-0000-0000-0000-000000000002";

        // The client is initially scoped to team A (as it would be from the
        // active-team selection carried in its X-AH-Team header).
        let client = TeamRecordingClient {
            active_team: Some(TEAM_A.to_string()),
            ..Default::default()
        };
        let listed = client.listed_teams.clone();
        let mut manager = GenericRestTaskManager::new(client);

        // The manager mirrors the client's active team out of the box.
        assert_eq!(manager.active_team(), Some(TEAM_A));

        // The switcher is populated with the user's teams across BOTH orgs plus
        // the org-level views.
        manager.set_available_teams(vec![
            TeamRef {
                org_id: ORG_A.to_string(),
                team_id: None,
                label: "Org A (all teams)".to_string(),
            },
            TeamRef {
                org_id: ORG_A.to_string(),
                team_id: Some(TEAM_A.to_string()),
                label: "Org A / Alpha".to_string(),
            },
            TeamRef {
                org_id: ORG_B.to_string(),
                team_id: Some(TEAM_B.to_string()),
                label: "Org B / Bravo".to_string(),
            },
        ]);
        assert_eq!(
            manager.available_teams().len(),
            3,
            "the switcher spans the user's teams/orgs"
        );

        // First dashboard fetch: carries the initially-selected team A.
        manager.client().list_sessions(None).await.expect("list A");

        // Switch to team B (a DIFFERENT org) and fetch again.
        manager.switch_team(Some(TEAM_B.to_string()));
        assert_eq!(manager.active_team(), Some(TEAM_B));
        manager.client().list_sessions(None).await.expect("list B");

        // Switch to the org-level view (no active team) and fetch again.
        manager.switch_team(None);
        assert_eq!(manager.active_team(), None);
        manager.client().list_sessions(None).await.expect("list org");

        // Each fetch was scoped to the team selected at the time — proof the
        // dashboard fetches by the currently-selected team and switching works.
        let observed = listed.lock().expect("listed_teams mutex poisoned").clone();
        assert_eq!(
            observed,
            vec![Some(TEAM_A.to_string()), Some(TEAM_B.to_string()), None],
            "each dashboard fetch carried the team selected at the time"
        );
    }
}
