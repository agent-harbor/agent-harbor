// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scenario execution engine for the mock ACP client

use agent_client_protocol::{Agent, AgentSideConnection, CLIENT_METHOD_NAMES, Client};
use agent_client_protocol_schema::{
    CancelNotification, CreateTerminalRequest, EnvVariable, InitializeRequest, InitializeResponse,
    LoadSessionRequest, LoadSessionResponse, ModelId, ModelInfo as SchemaModelInfo,
    NewSessionRequest, NewSessionResponse, PermissionOption, PermissionOptionId,
    PermissionOptionKind, PromptRequest, PromptResponse, ReadTextFileRequest, ReadTextFileResponse,
    RequestPermissionRequest, SessionModelState, SetSessionModelRequest, SetSessionModelResponse,
    StopReason, ToolCallId, ToolCallUpdate, ToolCallUpdateFields, WriteTextFileRequest,
};
use agent_client_protocol_schema::{
    ContentBlock, RequestPermissionOutcome, SessionId, SessionNotification, SessionUpdate,
    TerminalId, TerminalOutputRequest, TextContent, ToolCall, ToolCallContent, ToolCallLocation,
    ToolCallStatus, ToolKind,
};
use ah_scenario_format::{
    AgentEditsData, AgentFileReadsData, AgentPermissionRequestData, AgentPlanData, AssistantStep,
    FileEditSpec, InitializeData, ResponseElement, Scenario, SessionStartData, TimelineEvent,
    ToolResultData, ToolUseData, UserInputEntry,
};
use anyhow::Result;
use std::collections::HashMap;
use std::io::Write as _;
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};
use tokio::time::{Duration, Instant, sleep};

const TERMINAL_OUTPUT_POLL_INTERVAL: Duration = Duration::from_millis(50);
const TERMINAL_OUTPUT_POLL_TIMEOUT: Duration = Duration::from_secs(60);

/// Executor for running ACP scenarios
#[derive(Clone)]
pub struct ScenarioExecutor {
    scenario: Arc<Scenario>,
    elapsed_ms: u64,
    use_show_sandbox_follower: bool,
    /// Role filter for multi-role scenarios. When set, only events
    /// with matching role (or no role tag) are processed.
    role: Option<String>,
}

/// ACP-oriented action derived from a scenario timeline.
#[derive(Debug, Clone)]
pub enum AcpAction {
    Initialize(InitializeData),
    SessionNew {
        session_id: Option<String>,
    },
    SessionLoad {
        session_id: Option<String>,
        historical: Vec<ScheduledAcpAction>,
    },
    Prompt {
        input: UserInputEntry,
    },
    UpdateAssistant {
        steps: Vec<AssistantStep>,
    },
    UpdateToolUse {
        tool: ToolUseData,
    },
    UpdateToolResult {
        result: ToolResultData,
    },
    UpdatePlan {
        plan: AgentPlanData,
    },
    UpdateFileEdit {
        edit: AgentEditsData,
    },
    Status {
        status: String,
    },
    Log {
        message: String,
    },
    Thought {
        steps: Vec<ah_scenario_format::ThinkingStep>,
    },
    UpdateError {
        error: ah_scenario_format::ErrorData,
    },
    PermissionRequest(AgentPermissionRequestData),
    FileReads(AgentFileReadsData),
    /// The agent asks the user one or more questions. Shaped into the reference
    /// agent's genuine question-tool call (Claude `AskUserQuestion`) via
    /// `ah_scenario_format::agent_question::build_tool_call`
    /// (Agent-Question-Automation). No real agent is launched.
    AgentQuestion(ah_scenario_format::AgentQuestionData),
    ModeChange(ah_scenario_format::SetModeData),
    ModelChange(ah_scenario_format::SetModelData),
    Cancel,
}

/// Scheduled ACP action with timeline context.
#[derive(Debug, Clone)]
pub struct ScheduledAcpAction {
    pub at_ms: u64,
    pub action: AcpAction,
    pub meta: Option<serde_yaml::Value>,
}

/// Playbook partitions historical vs live actions around sessionStart.
#[derive(Debug)]
pub struct AcpPlaybook {
    pub session_start: Option<SessionStartData>,
    pub historical: Vec<ScheduledAcpAction>,
    pub live: Vec<ScheduledAcpAction>,
}

#[derive(Debug, Default)]
struct ActionsResult {
    notifications: Vec<SessionNotification>,
    /// When the timeline schedules each of `notifications` (ms from the
    /// timeline's start): the time of the action that produced it.
    notification_at_ms: Vec<u64>,
    cancel: bool,
    permission_requests: Vec<AgentPermissionRequestData>,
    file_reads: Vec<AgentFileReadsData>,
    tool_runs: Vec<ToolReplay>,
    file_writes: Vec<FileEditSpec>,
}
/// ACP-ready transcript produced from a playbook.
#[derive(Debug, Clone)]
pub struct AcpTranscript {
    pub session_id: SessionId,
    pub historical: Vec<SessionNotification>,
    pub live: Vec<SessionNotification>,
    /// When the timeline schedules each of `live` (ms from its start).
    pub live_at_ms: Vec<u64>,
    /// `acp.realTime`: `session/prompt` sends each of `live` at its time and
    /// holds the turn until the last one (`ScenarioAgent::prompt`).
    pub real_time: bool,
    pub cancel_requested: bool,
    pub permission_requests: Vec<AgentPermissionRequestData>,
    pub file_reads: Vec<AgentFileReadsData>,
    pub tool_runs: Vec<ToolReplay>,
    pub file_writes: Vec<FileEditSpec>,
    pub initialize_response: agent_client_protocol_schema::InitializeResponse,
    pub new_session_response: agent_client_protocol_schema::NewSessionResponse,
    pub cwd_override: Option<std::path::PathBuf>,
    pub mcp_servers_override: Option<serde_json::Value>,
    pub initial_follower_updates: Vec<SessionNotification>,
}

/// Session notification paired with its scheduled timestamp (milliseconds from start).
#[derive(Debug, Clone)]
pub struct TimedNotification {
    pub at_ms: u64,
    pub notification: SessionNotification,
}

/// Captured tool use for outbound client interactions (e.g., terminals).
#[derive(Debug, Clone)]
pub struct ToolReplay {
    pub id: String,
    pub tool: ToolUseData,
}

/// State for a single active session
struct SessionState {
    transcript: AcpTranscript,
    cancel_flag: bool,
    load_replayed: bool,
}

/// Scenario-backed ACP Agent implementation (lightweight, in-process).
/// Supports multiple concurrent sessions, each with its own state and sessionId.
pub struct ScenarioAgent {
    /// The scenario to execute (shared across all sessions).
    /// None for backwards-compatible single-session mode with pre-built transcript.
    scenario: Option<Arc<Scenario>>,
    /// Configuration options
    cap_override: Option<ah_scenario_format::AcpCapabilities>,
    cwd_override: Option<std::path::PathBuf>,
    mcp_servers_override: Option<serde_json::Value>,
    /// Active sessions keyed by sessionId
    sessions: Mutex<HashMap<String, SessionState>>,
    /// Global notification sink (for compatibility)
    notifier: Mutex<Option<mpsc::UnboundedSender<SessionNotification>>>,
    client_conn: Mutex<Option<Arc<AgentSideConnection>>>,
    use_show_sandbox_follower: bool,
    /// Role filter for multi-role scenarios.
    role: Option<String>,
    /// How long a turn waits for its pending terminal commands before it
    /// ends anyway ([`DEFAULT_TERMINAL_WAIT`] unless
    /// [`ScenarioAgent::with_terminal_wait`] changed it).
    terminal_wait: Duration,
}

/// How long a turn waits for its pending terminal commands before it ends
/// anyway, unless `--terminal-wait-ms` says otherwise.
pub const DEFAULT_TERMINAL_WAIT: Duration = Duration::from_secs(10);

impl ScenarioAgent {
    /// Wait up to `wait` (instead of [`DEFAULT_TERMINAL_WAIT`]) for a turn's
    /// pending terminal commands before ending the turn. A test that must
    /// interrupt a turn while it waits on a long tool command sets this past
    /// the moment it signals, so the turn cannot end on its own first however
    /// slowly the host starts the command. Takes effect only on an agent not
    /// yet shared (call it right after construction).
    pub fn with_terminal_wait(mut self: Arc<Self>, wait: Duration) -> Arc<Self> {
        match Arc::get_mut(&mut self) {
            Some(agent) => agent.terminal_wait = wait,
            None => tracing::warn!(
                wait_ms = wait.as_millis() as u64,
                "the agent is already shared; its terminal wait is not changed"
            ),
        }
        self
    }

    /// Construct with default follower behavior (enabled, matching prior semantics).
    /// This is a compatibility constructor that creates a single-session agent from
    /// a pre-built transcript. Use `new_multi_session` for proper multi-session support.
    pub fn new(transcript: AcpTranscript) -> Arc<Self> {
        Self::new_with_follower(transcript, true)
    }

    /// Construct with explicit follower toggle (compatibility constructor).
    /// NOTE: This mode does not support multiple concurrent sessions.
    pub fn new_with_follower(
        transcript: AcpTranscript,
        use_show_sandbox_follower: bool,
    ) -> Arc<Self> {
        // For backwards compatibility, create a single-session agent with a pre-built transcript.
        let mut sessions = HashMap::new();
        let session_id = transcript.session_id.0.to_string();
        sessions.insert(
            session_id,
            SessionState {
                transcript,
                cancel_flag: false,
                load_replayed: false,
            },
        );

        Arc::new(Self {
            scenario: None, // No scenario means no new sessions can be created
            cap_override: None,
            cwd_override: None,
            mcp_servers_override: None,
            sessions: Mutex::new(sessions),
            notifier: Mutex::new(None),
            client_conn: Mutex::new(None),
            use_show_sandbox_follower,
            role: None,
            terminal_wait: DEFAULT_TERMINAL_WAIT,
        })
    }

    /// Construct a multi-session capable agent from a scenario.
    /// Each session/new call will create a new transcript with a unique sessionId.
    pub fn new_multi_session(
        scenario: Arc<Scenario>,
        cap_override: Option<ah_scenario_format::AcpCapabilities>,
        cwd_override: Option<std::path::PathBuf>,
        mcp_servers_override: Option<serde_json::Value>,
        use_show_sandbox_follower: bool,
    ) -> Arc<Self> {
        Self::new_multi_session_with_role(
            scenario,
            cap_override,
            cwd_override,
            mcp_servers_override,
            use_show_sandbox_follower,
            None,
        )
    }

    /// Construct a multi-session capable agent from a scenario with a role filter.
    /// When `role` is `Some`, only timeline events tagged with that role (or
    /// untagged global events) are included in session playbooks.
    pub fn new_multi_session_with_role(
        scenario: Arc<Scenario>,
        cap_override: Option<ah_scenario_format::AcpCapabilities>,
        cwd_override: Option<std::path::PathBuf>,
        mcp_servers_override: Option<serde_json::Value>,
        use_show_sandbox_follower: bool,
        role: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            scenario: Some(scenario),
            cap_override,
            cwd_override,
            mcp_servers_override,
            sessions: Mutex::new(HashMap::new()),
            notifier: Mutex::new(None),
            client_conn: Mutex::new(None),
            use_show_sandbox_follower,
            role,
            terminal_wait: DEFAULT_TERMINAL_WAIT,
        })
    }

    /// Create a new transcript for a session with the given sessionId.
    /// Returns None if no scenario is available (single-session compatibility mode).
    fn create_transcript_for_session(&self, session_id: &str) -> Option<AcpTranscript> {
        let scenario = self.scenario.as_ref()?;
        let mut executor = ScenarioExecutor::new(scenario.clone());
        executor.set_use_follower(self.use_show_sandbox_follower);
        executor.set_role(self.role.clone());
        Some(executor.to_acp_transcript(
            Some(session_id),
            self.cap_override.clone(),
            self.cwd_override.clone(),
            self.mcp_servers_override.clone(),
        ))
    }

    /// Get or create a session by sessionId
    async fn get_or_create_session(&self, session_id: &str) -> Option<AcpTranscript> {
        let mut sessions = self.sessions.lock().await;
        if let Some(state) = sessions.get(session_id) {
            return Some(state.transcript.clone());
        }

        // Create new session with this sessionId (requires scenario)
        let transcript = self.create_transcript_for_session(session_id)?;
        sessions.insert(
            session_id.to_string(),
            SessionState {
                transcript: transcript.clone(),
                cancel_flag: false,
                load_replayed: false,
            },
        );
        Some(transcript)
    }

    /// Attach a notification sink to receive session/update messages.
    pub async fn set_notifier(
        self: &Arc<Self>,
        sender: mpsc::UnboundedSender<SessionNotification>,
    ) {
        let mut guard = self.notifier.lock().await;
        *guard = Some(sender);
    }

    /// Attach a client connection for issuing requests (fs/permission/etc.).
    pub async fn attach_client_connection(self: &Arc<Self>, conn: Arc<AgentSideConnection>) {
        let mut guard = self.client_conn.lock().await;
        *guard = Some(conn);
    }

    /// Helper to stream a vector of notifications to the notifier (if attached).
    /// Returns true if streaming was cancelled mid-flight, false otherwise.
    /// `acp.realTime`: send each of `updates` when the timeline schedules it
    /// (`at_ms`, ms from the timeline's start; the turn's first update is
    /// sent at once and the rest relative to it), holding the turn between
    /// them. True when a `session/cancel` arrived, which ends the wait within
    /// `PACE_CANCEL_CHECK`.
    async fn stream_paced(
        &self,
        updates: &[SessionNotification],
        at_ms: &[u64],
        origin_ms: u64,
        started: Instant,
        session_id: &str,
    ) -> bool {
        for (index, note) in updates.iter().enumerate() {
            let at = at_ms.get(index).copied().unwrap_or(origin_ms);
            let deadline = started + Duration::from_millis(at.saturating_sub(origin_ms));
            if wait_until_or_cancelled(deadline, PACE_CANCEL_CHECK, || {
                self.get_cancel_flag(session_id)
            })
            .await
            {
                return true;
            }
            if self.stream_notifications(vec![note.clone()], session_id).await {
                return true;
            }
        }
        false
    }

    async fn stream_notifications(
        &self,
        updates: Vec<SessionNotification>,
        session_id: &str,
    ) -> bool {
        tracing::debug!(
            "stream_notifications: streaming {} notifications for session {}",
            updates.len(),
            session_id
        );
        if let Some(tx) = &*self.notifier.lock().await {
            for (idx, note) in updates.into_iter().enumerate() {
                // Check for cancellation between notifications
                if self.get_cancel_flag(session_id).await {
                    return true;
                }
                let (event_kind, tool_id) = classify_session_update(&note.update);
                tracing::debug!(
                    target: "ah_timing",
                    stage = "mock_agent_send",
                    session_id = %session_id,
                    seq = idx as u64,
                    event_kind = event_kind,
                    tool_execution_id = tool_id.as_deref().unwrap_or(""),
                    "mock-agent dispatched scenario notification (in-process tx)"
                );
                let _ = tx.send(note);
                // Yield to allow IO loop to process - minimal overhead
                if idx % 5 == 4 {
                    tokio::task::yield_now().await;
                }
            }
            return false;
        }

        if let Some(conn) = &*self.client_conn.lock().await {
            for (idx, note) in updates.into_iter().enumerate() {
                // Check for cancellation between notifications
                if self.get_cancel_flag(session_id).await {
                    return true;
                }
                let (event_kind, tool_id) = classify_session_update(&note.update);
                tracing::debug!(
                    target: "ah_timing",
                    stage = "mock_agent_send",
                    session_id = %session_id,
                    seq = idx as u64,
                    event_kind = event_kind,
                    tool_execution_id = tool_id.as_deref().unwrap_or(""),
                    "mock-agent dispatched scenario notification (stdio conn)"
                );
                tracing::debug!(
                    session_id = %session_id,
                    idx = idx,
                    update_type = ?std::mem::discriminant(&note.update),
                    "stream_notifications: sending ACP notification"
                );
                // Send notification via the SDK
                let _ = conn.notify(
                    CLIENT_METHOD_NAMES.session_update,
                    Some(
                        agent_client_protocol_schema::AgentNotification::SessionNotification(
                            note.clone(),
                        ),
                    ),
                );
                // Flush stdout after each notification to ensure the client receives it
                // before we send the response. This is critical for notifications sent
                // just before EndTurn, as the process may be killed after the response.
                use tokio::io::AsyncWriteExt;
                let _ = tokio::io::stdout().flush().await;

                // Yield every few notifications to give IO loop a chance to write
                if idx % 3 == 2 {
                    tokio::task::yield_now().await;
                }
            }
        }
        false
    }

    /// Get the cancel flag for a session
    async fn get_cancel_flag(&self, session_id: &str) -> bool {
        let sessions = self.sessions.lock().await;
        sessions.get(session_id).map(|s| s.cancel_flag).unwrap_or(false)
    }

    /// Set the cancel flag for a session
    async fn set_cancel_flag(&self, session_id: &str, value: bool) {
        let mut sessions = self.sessions.lock().await;
        if let Some(state) = sessions.get_mut(session_id) {
            state.cancel_flag = value;
        }
    }

    /// Check if load has been replayed for a session
    async fn is_load_replayed(&self, session_id: &str) -> bool {
        let sessions = self.sessions.lock().await;
        sessions.get(session_id).map(|s| s.load_replayed).unwrap_or(false)
    }

    /// Mark load as replayed for a session
    async fn set_load_replayed(&self, session_id: &str) {
        let mut sessions = self.sessions.lock().await;
        if let Some(state) = sessions.get_mut(session_id) {
            state.load_replayed = true;
        }
    }

    /// Get transcript for a session (or first session for backwards compat)
    async fn get_transcript(&self, session_id: Option<&str>) -> Option<AcpTranscript> {
        let sessions = self.sessions.lock().await;
        if let Some(sid) = session_id {
            sessions.get(sid).map(|s| s.transcript.clone())
        } else {
            // Backwards compatibility: return first session's transcript
            sessions.values().next().map(|s| s.transcript.clone())
        }
    }
}

#[async_trait::async_trait(?Send)]
impl Agent for ScenarioAgent {
    async fn initialize(
        &self,
        _args: InitializeRequest,
    ) -> Result<InitializeResponse, agent_client_protocol_schema::Error> {
        // For initialize, use the first session's transcript or create a template one
        // This is called before session/new, so we need an initialize response ready
        if let Some(transcript) = self.get_transcript(None).await {
            Ok(transcript.initialize_response.clone())
        } else if let Some(temp_transcript) = self.create_transcript_for_session("temp-init") {
            // No sessions yet - create a template transcript to get initialize_response
            Ok(temp_transcript.initialize_response)
        } else {
            // No scenario available - return a basic response
            Err(agent_client_protocol_schema::Error {
                code: -1,
                message: "No scenario available for initialization".to_string(),
                data: None,
            })
        }
    }

    async fn authenticate(
        &self,
        _args: agent_client_protocol_schema::AuthenticateRequest,
    ) -> Result<
        agent_client_protocol_schema::AuthenticateResponse,
        agent_client_protocol_schema::Error,
    > {
        Ok(agent_client_protocol_schema::AuthenticateResponse::default())
    }

    async fn new_session(
        &self,
        args: NewSessionRequest,
    ) -> Result<NewSessionResponse, agent_client_protocol_schema::Error> {
        // Extract sessionId from request meta if provided by the access point
        let explicit_session_id = args
            .meta
            .as_ref()
            .and_then(|m| m.get("sessionId"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        // Determine which sessionId to use:
        // 1. If explicitly provided in meta, use that
        // 2. If not provided and we have an existing session (backwards compat), use the first one
        // 3. If not provided and we have a scenario, generate a new UUID
        // 4. If none of the above, fail
        let session_id = if let Some(id) = explicit_session_id {
            id
        } else {
            // Check for existing session (backwards compatibility mode)
            let sessions = self.sessions.lock().await;
            if let Some(existing_id) = sessions.keys().next() {
                existing_id.clone()
            } else if self.scenario.is_some() {
                // Multi-session mode: generate new UUID
                drop(sessions);
                uuid::Uuid::new_v4().to_string()
            } else {
                return Err(agent_client_protocol_schema::Error {
                    code: -1,
                    message: "Cannot create new session: no scenario or existing session"
                        .to_string(),
                    data: None,
                });
            }
        };

        // Get or create the session with this sessionId
        let transcript = self.get_or_create_session(&session_id).await.ok_or_else(|| {
            agent_client_protocol_schema::Error {
                code: -1,
                message: "Cannot create new session: no scenario available".to_string(),
                data: None,
            }
        })?;

        let load_cap = transcript.initialize_response.agent_capabilities.load_session;
        // Only replay historical notifications on session/new when loadSession is not advertised.
        // NOTE: We do NOT execute side effects (tool calls, file operations) here.
        // Per ACP spec, session/new should only stream conversation history as notifications.
        // Side effects are executed during session/prompt when the client is ready to process
        // incoming requests (unlike session/new where the client blocks waiting for the response).
        if !load_cap {
            // Note: For new_session, we don't need to check cancellation return value
            // since cancellation is only relevant during prompt streaming
            let _ = self.stream_notifications(transcript.historical.clone(), &session_id).await;
        }

        // Return response with the sessionId we're using
        let mut response = transcript.new_session_response.clone();
        response.session_id = SessionId(Arc::from(session_id.as_str()));
        Ok(response)
    }

    async fn prompt(
        &self,
        args: PromptRequest,
    ) -> Result<PromptResponse, agent_client_protocol_schema::Error> {
        let session_id = args.session_id.0.to_string();
        if let Err(message) = record_and_validate_prompt(&args) {
            return Err(agent_client_protocol_schema::Error {
                code: -32000,
                message,
                data: None,
            });
        }
        let mut cancelled = self.get_cancel_flag(&session_id).await;

        if !cancelled {
            if let Some(transcript) = self.get_transcript(Some(&session_id)).await {
                // Publish every real terminal declaration before asking the
                // client to create those terminals. Otherwise the request can
                // synchronously produce follower output and a ToolCallUpdate
                // for an execution ID that downstream consumers have not yet
                // seen in a ToolCall.
                let declaration_prefix_len =
                    terminal_declaration_prefix_len(&transcript.live, &transcript.tool_runs);
                let (before_terminal_requests, after_terminal_requests) =
                    transcript.live.split_at(declaration_prefix_len);
                let at_split = declaration_prefix_len.min(transcript.live_at_ms.len());
                let (before_at_ms, after_at_ms) = transcript.live_at_ms.split_at(at_split);
                let origin_ms = transcript.live_at_ms.first().copied().unwrap_or(0);
                let started = Instant::now();
                cancelled = if transcript.real_time {
                    self.stream_paced(
                        before_terminal_requests,
                        before_at_ms,
                        origin_ms,
                        started,
                        &session_id,
                    )
                    .await
                } else {
                    self.stream_notifications(before_terminal_requests.to_vec(), &session_id).await
                };

                // Execute side effects including terminal commands.
                // This returns JoinHandles for any pending terminal streaming tasks.
                let pending_terminals = if cancelled {
                    Vec::new()
                } else {
                    self.replay_side_effects_for_session(&session_id).await
                };

                // Stream the remainder after terminal creation has started so
                // later assistant output retains its scenario order.
                if !cancelled {
                    cancelled = if transcript.real_time {
                        self.stream_paced(
                            after_terminal_requests,
                            after_at_ms,
                            origin_ms,
                            started,
                            &session_id,
                        )
                        .await
                    } else {
                        self.stream_notifications(after_terminal_requests.to_vec(), &session_id)
                            .await
                    };
                }

                // CRITICAL: Yield to allow the SDK's IO loop to write queued notifications
                // The notify() calls queue data but don't write immediately - the IO loop
                // must run to flush the write buffer.
                for _ in 0..10 {
                    tokio::task::yield_now().await;
                }

                // Small delay to allow the SDK's IO loop to write queued notifications
                // before we return the PromptResponse.
                sleep(Duration::from_millis(50)).await;

                // Wait for all pending terminal tasks to complete before returning.
                // This ensures that ToolCallUpdate notifications with terminal output
                // are sent before we signal EndTurn, which triggers agent shutdown.
                // Use a timeout to prevent blocking indefinitely if a terminal hangs
                // (e.g., PTY issues on macOS).
                if !pending_terminals.is_empty() {
                    tracing::info!(
                        session_id = %session_id,
                        count = pending_terminals.len(),
                        "Waiting for pending terminal tasks to complete"
                    );
                    let join_all = async {
                        for handle in pending_terminals {
                            let _ = handle.await;
                        }
                    };
                    match tokio::time::timeout(self.terminal_wait, join_all).await {
                        Ok(()) => {
                            tracing::info!(
                                session_id = %session_id,
                                "All pending terminal tasks completed"
                            );
                        }
                        Err(_) => {
                            tracing::warn!(
                                session_id = %session_id,
                                wait_ms = self.terminal_wait.as_millis() as u64,
                                "Timed out waiting for pending terminal tasks"
                            );
                        }
                    }

                    // Yield again after terminal tasks complete to flush any ToolCallUpdate
                    // notifications that were queued during terminal output streaming.
                    for _ in 0..10 {
                        tokio::task::yield_now().await;
                    }
                    sleep(Duration::from_millis(50)).await;
                }
            }
        }

        Ok(PromptResponse {
            stop_reason: if cancelled {
                StopReason::Cancelled
            } else {
                StopReason::EndTurn
            },
            meta: None,
        })
    }

    async fn cancel(
        &self,
        args: CancelNotification,
    ) -> Result<(), agent_client_protocol_schema::Error> {
        let session_id = args.session_id.0.to_string();
        self.set_cancel_flag(&session_id, true).await;
        Ok(())
    }

    async fn load_session(
        &self,
        args: LoadSessionRequest,
    ) -> Result<LoadSessionResponse, agent_client_protocol_schema::Error> {
        let session_id = args.session_id.0.to_string();

        if !self.is_load_replayed(&session_id).await {
            if let Some(transcript) = self.get_transcript(Some(&session_id)).await {
                // NOTE: We do NOT execute side effects here, only stream conversation history.
                // Per ACP spec, session/load replays conversation history as notifications.
                // Side effects are executed during session/prompt.
                // Note: For load_session, we don't need to check cancellation return value
                // since cancellation is only relevant during prompt streaming
                let _ = self.stream_notifications(transcript.historical.clone(), &session_id).await;
            }
            self.set_load_replayed(&session_id).await;
        }
        Ok(LoadSessionResponse::default())
    }

    async fn set_session_mode(
        &self,
        _args: agent_client_protocol_schema::SetSessionModeRequest,
    ) -> Result<
        agent_client_protocol_schema::SetSessionModeResponse,
        agent_client_protocol_schema::Error,
    > {
        Ok(agent_client_protocol_schema::SetSessionModeResponse { meta: None })
    }

    /// `session/set_model`: select one of the models the session advertised.
    ///
    /// The catalog is the `models` state `session/new` returned for this
    /// session (the scenario's `acp.models`, see [`build_model_state`]), or
    /// the scenario's catalog for a session this agent has not created. A
    /// model outside a non-empty catalog is refused with invalid params
    /// (-32602) naming it; with no catalog any model id is accepted, since a
    /// scenario that lists no models makes no claim about which exist.
    /// Harnesses name a model (`test-model`) on every launch and `ah acp
    /// client` fails a session whose explicitly named model the agent
    /// rejects, so answering -32601 here (the SDK default) failed them all.
    ///
    /// `acp.unstable` is not consulted: it gates the scenario's own
    /// `setModel` timeline events, not a client's request (see
    /// specs/Scenario-Format.md § ACP Direction of Events, where `setModel`
    /// maps to the client-to-agent `session/set_model`).
    async fn set_session_model(
        &self,
        args: SetSessionModelRequest,
    ) -> Result<SetSessionModelResponse, agent_client_protocol_schema::Error> {
        let session_id = args.session_id.0.to_string();
        let mut sessions = self.sessions.lock().await;
        let advertised = match sessions.get_mut(&session_id) {
            Some(state) => state.transcript.new_session_response.models.as_mut(),
            None => None,
        };
        match advertised {
            Some(state) => {
                check_model_selection(Some(&*state), &args.model_id)?;
                // Remember the choice, so a later session/new for this
                // session id reports the model the client selected.
                state.current_model_id = args.model_id.clone();
            }
            None => {
                let fallback = self.scenario.as_deref().and_then(build_model_state);
                check_model_selection(fallback.as_ref(), &args.model_id)?;
            }
        }
        tracing::info!(
            session_id = %session_id,
            model_id = %args.model_id.0,
            "session/set_model accepted"
        );
        Ok(SetSessionModelResponse::default())
    }
}

/// How long a paced turn (`acp.realTime`) sleeps between checks for a
/// `session/cancel`: the bound on how late a cancel is noticed.
pub const PACE_CANCEL_CHECK: Duration = Duration::from_millis(50);

/// Wait until `deadline`, checking `cancelled` at least every `slice`.
/// True when `cancelled` said so before the deadline, false when it passed.
pub async fn wait_until_or_cancelled<F, Fut>(
    deadline: Instant,
    slice: Duration,
    mut cancelled: F,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    loop {
        if cancelled().await {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        sleep((deadline - now).min(slice)).await;
    }
}

fn record_and_validate_prompt(args: &PromptRequest) -> Result<(), String> {
    let prompt_text = prompt_request_text(args);

    // The legacy log intentionally contains only the latest prompt. Tests that
    // need delivery cardinality use the append-only JSON-lines trace so two
    // identical ACP turns cannot be hidden by an overwrite.
    if let Ok(path) = std::env::var("MOCK_AGENT_PROMPT_TRACE") {
        if !path.trim().is_empty() {
            let encoded = serde_json::to_string(&prompt_text)
                .map_err(|err| format!("failed to encode prompt trace entry: {err}"))?;
            let mut trace =
                std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(
                    |err| format!("failed to open MOCK_AGENT_PROMPT_TRACE {path}: {err}"),
                )?;
            writeln!(trace, "{encoded}")
                .map_err(|err| format!("failed to append MOCK_AGENT_PROMPT_TRACE {path}: {err}"))?;
            trace
                .flush()
                .map_err(|err| format!("failed to flush MOCK_AGENT_PROMPT_TRACE {path}: {err}"))?;
        }
    }

    if let Ok(path) = std::env::var("MOCK_AGENT_PROMPT_LOG") {
        if !path.trim().is_empty() {
            std::fs::write(&path, &prompt_text)
                .map_err(|err| format!("failed to write MOCK_AGENT_PROMPT_LOG {path}: {err}"))?;
        }
    }

    if let Ok(expected) = std::env::var("MOCK_AGENT_EXPECT_PROMPT_CONTAINS") {
        if !expected.is_empty() && !prompt_text.contains(&expected) {
            return Err(format!(
                "prompt did not contain expected fragment {expected:?}"
            ));
        }
    }

    Ok(())
}

fn prompt_request_text(args: &PromptRequest) -> String {
    args.prompt.iter().map(content_block_text).collect::<Vec<_>>().join("\n")
}

fn content_block_text(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text(text) => text.text.clone(),
        ContentBlock::Resource(resource) => match &resource.resource {
            agent_client_protocol_schema::EmbeddedResourceResource::TextResourceContents(text) => {
                text.text.clone()
            }
            agent_client_protocol_schema::EmbeddedResourceResource::BlobResourceContents(blob) => {
                blob.blob.clone()
            }
        },
        other => format!("{other:?}"),
    }
}

impl ScenarioExecutor {
    /// Create a new scenario executor
    pub fn new(scenario: Arc<Scenario>) -> Self {
        Self {
            scenario,
            elapsed_ms: 0,
            use_show_sandbox_follower: true,
            role: None,
        }
    }

    /// Enable/disable wrapping runCmd tool runs with `ah show-sandbox-execution`.
    pub fn set_use_follower(&mut self, enabled: bool) {
        self.use_show_sandbox_follower = enabled;
    }

    /// Set the role filter for multi-role scenarios.
    /// When set, only timeline events tagged with this role (or untagged events)
    /// will be included in the playbook.
    pub fn set_role(&mut self, role: Option<String>) {
        self.role = role;
    }

    /// Build an ACP playbook partitioned by sessionStart for loadSession flows.
    /// When a role filter is set, only events tagged with that role (or untagged
    /// global events) are included in the playbook.
    pub fn build_playbook(&self) -> AcpPlaybook {
        let partition = self.scenario.partition_by_session_start_for_role(self.role.as_deref());
        let historical = schedule_events(&partition.historical);
        let live = schedule_events(&partition.live);

        AcpPlaybook {
            session_start: partition.session_start.cloned(),
            historical,
            live,
        }
    }

    /// Convert the scenario into ACP session notifications (agent-side stream).
    pub fn to_acp_transcript(
        &self,
        provided_session: Option<&str>,
        capability_override: Option<ah_scenario_format::AcpCapabilities>,
        cwd_override: Option<std::path::PathBuf>,
        mcp_servers_override: Option<serde_json::Value>,
    ) -> AcpTranscript {
        let playbook = self.build_playbook();
        let init_event = self.scenario.timeline.iter().find_map(|ev| match &ev.event {
            TimelineEvent::Initialize { initialize } => Some(initialize),
            _ => None,
        });
        let expected_init = init_event.and_then(|i| i.expected_response.as_ref());

        let session_id = SessionId(Arc::from(
            provided_session
                .or_else(|| playbook.session_start.as_ref().and_then(|s| s.session_id.as_deref()))
                .unwrap_or("mock-session"),
        ));

        let historical_res = actions_to_notifications(&session_id, &playbook.historical);
        let live_res = actions_to_notifications(&session_id, &playbook.live);
        let cap_override =
            expected_init.map(|e| e.agent_capabilities.clone()).or(capability_override);
        let agent_capabilities = map_agent_capabilities(self.scenario.as_ref(), cap_override);

        AcpTranscript {
            session_id: session_id.clone(),
            historical: historical_res.notifications,
            live: live_res.notifications,
            live_at_ms: live_res.notification_at_ms,
            real_time: self.scenario.acp.as_ref().and_then(|acp| acp.real_time).unwrap_or(false),
            cancel_requested: historical_res.cancel || live_res.cancel,
            permission_requests: [
                historical_res.permission_requests,
                live_res.permission_requests,
            ]
            .concat(),
            file_reads: [historical_res.file_reads, live_res.file_reads].concat(),
            tool_runs: [historical_res.tool_runs, live_res.tool_runs].concat(),
            file_writes: [historical_res.file_writes, live_res.file_writes].concat(),
            initialize_response: agent_client_protocol_schema::InitializeResponse {
                protocol_version: expected_init
                    .map(|e| (e.protocol_version as u16).into())
                    .unwrap_or(agent_client_protocol_schema::VERSION),
                agent_capabilities,
                auth_methods: vec![],
                meta: expected_init.and_then(|e| e.meta.as_ref()).map(yaml_to_json),
            },
            new_session_response: agent_client_protocol_schema::NewSessionResponse {
                session_id: session_id.clone(),
                modes: None,
                models: build_model_state(self.scenario.as_ref()),
                meta: None,
            },
            cwd_override,
            mcp_servers_override,
            initial_follower_updates: Vec::new(),
        }
    }

    /// Simulate scenario execution (placeholder until ACP SDK is available)
    pub async fn simulate_scenario(&mut self) -> Result<()> {
        tracing::info!("Simulating scenario execution: {}", self.scenario.name);

        // Execute timeline events in simulation mode
        let timeline = self.scenario.timeline.clone();
        for tagged in &timeline {
            self.simulate_event(&tagged.event).await?;
        }

        tracing::info!("Scenario simulation completed");
        Ok(())
    }

    /// Simulate a single timeline event
    async fn simulate_event(&mut self, event: &TimelineEvent) -> Result<()> {
        match event {
            TimelineEvent::UserInputs { user_inputs } => {
                // Simulate sending prompts to the agent
                for input in user_inputs {
                    if input.relative_time < self.elapsed_ms {
                        tracing::warn!(
                            "userInputs relativeTime {} earlier than current {}, clamping to current",
                            input.relative_time,
                            self.elapsed_ms
                        );
                    }
                    let target = input.relative_time.max(self.elapsed_ms);
                    let delta = target.saturating_sub(self.elapsed_ms);
                    if delta > 0 {
                        sleep(Duration::from_millis(delta)).await;
                    }
                    self.elapsed_ms = target;

                    let block_count = match &input.input {
                        ah_scenario_format::InputContent::Text(_) => 1,
                        ah_scenario_format::InputContent::Rich(blocks) => blocks.len(),
                    };
                    tracing::info!("Simulating prompt with {} content blocks", block_count);

                    // Simulate prompt response
                    tracing::info!("Prompt simulation completed");
                }
            }

            TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                self.simulate_tool_use(agent_tool_use).await?;
            }

            TimelineEvent::AgentFileReads {
                agent_file_reads, ..
            } => {
                self.simulate_file_reads(agent_file_reads).await?;
            }

            TimelineEvent::AgentPermissionRequest {
                agent_permission_request,
                ..
            } => {
                self.simulate_permission_request(agent_permission_request).await?;
            }

            TimelineEvent::AdvanceMs { base_time_delta } => {
                self.elapsed_ms = self.elapsed_ms.saturating_add(*base_time_delta);
                sleep(Duration::from_millis(*base_time_delta)).await;
            }

            // Other events are handled at the scenario level or ignored for ACP testing
            _ => {
                tracing::debug!(
                    "Ignoring unsupported event: {:?}",
                    std::mem::discriminant(event)
                );
            }
        }

        Ok(())
    }

    /// Simulate a tool use event (placeholder for ACP terminal calls)
    async fn simulate_tool_use(&self, tool_use: &ToolUseData) -> Result<()> {
        if tool_use.tool_name == "runCmd" {
            // Extract command from args
            if let Some(cmd) = run_cmd_command(&tool_use.args) {
                tracing::info!("Simulating terminal command: {}", cmd);

                // Simulate terminal creation
                let terminal_id = format!("simulated-terminal-{}", uuid::Uuid::new_v4());
                tracing::info!("Simulated terminal created: {}", terminal_id);

                // Simulate command execution
                tracing::info!("Simulated command execution completed");

                // Simulate terminal cleanup
                tracing::info!("Simulated terminal released: {}", terminal_id);
            }
        } else {
            tracing::info!("Simulating tool use: {}", tool_use.tool_name);
        }

        Ok(())
    }

    /// Simulate file reads (placeholder for ACP filesystem calls)
    async fn simulate_file_reads(&self, file_reads: &AgentFileReadsData) -> Result<()> {
        for file_spec in &file_reads.files {
            tracing::info!("Simulating read of file: {}", file_spec.path);

            // Simulate file read response
            tracing::info!("Simulated file read completed: {} bytes", 42);

            // TODO: Validate against expected_content if provided
        }

        Ok(())
    }

    /// Simulate permission requests
    async fn simulate_permission_request(
        &self,
        permission_request: &AgentPermissionRequestData,
    ) -> Result<()> {
        tracing::info!(
            "Simulating permission request for tool call: {:?}",
            permission_request.tool_call
        );

        // Simulate permission approval
        let approved_option = permission_request
            .options
            .as_ref()
            .and_then(|opts| opts.first())
            .map(|opt| opt.id.clone())
            .unwrap_or_else(|| "allow".to_string());

        tracing::info!(
            "Permission simulation completed - approved: {}",
            approved_option
        );

        Ok(())
    }
}

impl ScenarioExecutor {
    /// Return historical and live notifications with their scheduled timestamps (ms since start).
    pub fn timed_notifications(
        &self,
        provided_session: Option<&str>,
    ) -> (SessionId, Vec<TimedNotification>, Vec<TimedNotification>) {
        let playbook = self.build_playbook();
        let session_id = SessionId(Arc::from(
            provided_session
                .or_else(|| playbook.session_start.as_ref().and_then(|s| s.session_id.as_deref()))
                .unwrap_or("mock-session"),
        ));

        let historical = timed_notifications_from_actions(&session_id, &playbook.historical);
        let live = timed_notifications_from_actions(&session_id, &playbook.live);
        (session_id, historical, live)
    }
}

fn timed_notifications_from_actions(
    session_id: &SessionId,
    actions: &[ScheduledAcpAction],
) -> Vec<TimedNotification> {
    let mut out = Vec::new();
    let mut tool_ids: HashMap<String, agent_client_protocol_schema::ToolCallId> = HashMap::new();
    let mut tool_seq = 0usize;

    let push_update = |at_ms: u64,
                       update: SessionUpdate,
                       meta: Option<&serde_yaml::Value>,
                       out: &mut Vec<TimedNotification>| {
        out.push(TimedNotification {
            at_ms,
            notification: SessionNotification {
                session_id: session_id.clone(),
                update,
                meta: meta.map(yaml_to_json),
            },
        });
    };

    for action in actions {
        let update_opt = match &action.action {
            AcpAction::UpdateAssistant { steps } => steps.first().map(|step| {
                let text = match &step.content {
                    ah_scenario_format::ContentBlock::Text(t) => t.clone(),
                    ah_scenario_format::ContentBlock::Rich(block) => {
                        serde_yaml::to_string(block).unwrap_or_default()
                    }
                };
                SessionUpdate::AgentMessageChunk {
                    content: ContentBlock::Text(TextContent {
                        annotations: None,
                        text,
                        meta: None,
                    }),
                }
            }),
            AcpAction::UpdateToolUse { tool } => {
                let key = extract_tool_call_key(tool, tool_seq);
                let id = if let Some(existing) = tool_ids.get(&key) {
                    existing.clone()
                } else {
                    tool_seq += 1;
                    let generated =
                        agent_client_protocol_schema::ToolCallId(Arc::from(key.clone()));
                    tool_ids.insert(key, generated.clone());
                    generated
                };

                let raw_input = serde_json::to_value(&tool.args).ok();
                let status = map_tool_status(tool.status.as_deref(), ToolCallStatus::InProgress);
                let content = if tool.tool_name == "runCmd" {
                    vec![ToolCallContent::Terminal {
                        terminal_id: id.0.to_string().into(),
                    }]
                } else {
                    vec![]
                };

                push_update(
                    action.at_ms,
                    SessionUpdate::ToolCall(agent_client_protocol_schema::ToolCall {
                        id: id.clone(),
                        title: tool.tool_name.clone(),
                        kind: map_tool_kind(&tool.tool_name),
                        status,
                        content,
                        locations: vec![],
                        raw_input,
                        raw_output: None,
                        meta: tool.meta.as_ref().map(yaml_to_json),
                    }),
                    action.meta.as_ref(),
                    &mut out,
                );

                // Immediately emit a status update so the UI renders the running tool row.
                // For runCmd tools, skip this - the status will come from real terminal execution.
                // This enforces the "Mock Only the LLM" principle: tool results come from real execution.
                if tool.tool_name != "runCmd" {
                    push_update(
                        action.at_ms,
                        SessionUpdate::ToolCallUpdate(
                            agent_client_protocol_schema::ToolCallUpdate {
                                id: id.clone(),
                                fields: ToolCallUpdateFields {
                                    status: Some(status),
                                    ..Default::default()
                                },
                                meta: tool.meta.as_ref().map(yaml_to_json),
                            },
                        ),
                        action.meta.as_ref(),
                        &mut out,
                    );
                }

                let mut last_at = action.at_ms;

                // For runCmd tools, skip sending static progress messages - the real
                // terminal output will be streamed by stream_terminal_output().
                if let Some(progress) = &tool.progress {
                    if tool.tool_name != "runCmd" {
                        for step in progress {
                            let at = action.at_ms.saturating_add(step.relative_time);
                            last_at = last_at.max(at);
                            push_update(
                                at,
                                SessionUpdate::ToolCallUpdate(agent_client_protocol_schema::ToolCallUpdate {
                                    id: id.clone(),
                                    fields: ToolCallUpdateFields {
                                        status: Some(agent_client_protocol_schema::ToolCallStatus::InProgress),
                                        raw_output: Some(serde_json::Value::String(step.message.clone())),
                                        content: Some(vec![ToolCallContent::Content {
                                            content: ContentBlock::Text(TextContent {
                                                annotations: None,
                                                text: step.message.clone(),
                                                meta: None,
                                            }),
                                        }]),
                                        ..Default::default()
                                    },
                                    meta: tool.meta.as_ref().map(yaml_to_json),
                                }),
                                action.meta.as_ref(),
                                &mut out,
                            );
                        }
                    }
                }

                if let Some(exec) = &tool.tool_execution {
                    for event in &exec.events {
                        let at = action.at_ms.saturating_add(event.time_ms.unwrap_or_default());
                        last_at = last_at.max(at);
                        match event.kind.as_str() {
                            "completion" => {
                                push_update(
                                    at,
                                    SessionUpdate::ToolCallUpdate(
                                        agent_client_protocol_schema::ToolCallUpdate {
                                            id: id.clone(),
                                            fields: ToolCallUpdateFields {
                                                status: Some(map_exit_status(event.exit_code)),
                                                raw_output: event
                                                    .content
                                                    .as_ref()
                                                    .map(|c| serde_json::Value::String(c.clone())),
                                                content: event.content.as_ref().map(|c| {
                                                    vec![ToolCallContent::Content {
                                                        content: ContentBlock::Text(TextContent {
                                                            annotations: None,
                                                            text: c.clone(),
                                                            meta: None,
                                                        }),
                                                    }]
                                                }),
                                                ..Default::default()
                                            },
                                            meta: tool.meta.as_ref().map(yaml_to_json),
                                        },
                                    ),
                                    action.meta.as_ref(),
                                    &mut out,
                                );
                            }
                            _ => {
                                if let Some(content) = &event.content {
                                    push_update(
                                        at,
                                        SessionUpdate::ToolCallUpdate(
                                            agent_client_protocol_schema::ToolCallUpdate {
                                                id: id.clone(),
                                                fields: ToolCallUpdateFields {
                                                    status: Some(agent_client_protocol_schema::ToolCallStatus::InProgress),
                                                    raw_output: Some(
                                                        serde_json::Value::String(
                                                            content.clone(),
                                                        ),
                                                    ),
                                                    content: Some(vec![
                                                        ToolCallContent::Content {
                                                            content: ContentBlock::Text(
                                                                TextContent {
                                                                    annotations: None,
                                                                    text: content.clone(),
                                                                    meta: None,
                                                                },
                                                            ),
                                                        },
                                                    ]),
                                                    ..Default::default()
                                                },
                                                meta: tool.meta.as_ref().map(yaml_to_json),
                                            },
                                        ),
                                        action.meta.as_ref(),
                                        &mut out,
                                    );
                                }
                            }
                        }
                    }
                }

                // For runCmd tools, don't send the static scenario result - the real
                // terminal output will be sent by stream_terminal_output() which polls
                // terminal/output and forwards the actual command output.
                // This ensures "Mock Only the LLM" architecture: tool execution is real.
                if let Some(result) = &tool.result {
                    if tool.tool_name != "runCmd" {
                        last_at = last_at.max(action.at_ms);
                        push_update(
                            last_at,
                            SessionUpdate::ToolCallUpdate(
                                agent_client_protocol_schema::ToolCallUpdate {
                                    id,
                                    fields: ToolCallUpdateFields {
                                        status: Some(
                                            agent_client_protocol_schema::ToolCallStatus::Completed,
                                        ),
                                        raw_output: serde_json::to_value(result).ok(),
                                        ..Default::default()
                                    },
                                    meta: tool.meta.as_ref().map(yaml_to_json),
                                },
                            ),
                            action.meta.as_ref(),
                            &mut out,
                        );
                    }
                } else if matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed) {
                    push_update(
                        last_at,
                        SessionUpdate::ToolCallUpdate(
                            agent_client_protocol_schema::ToolCallUpdate {
                                id,
                                fields: ToolCallUpdateFields {
                                    status: Some(status),
                                    ..Default::default()
                                },
                                meta: tool.meta.as_ref().map(yaml_to_json),
                            },
                        ),
                        action.meta.as_ref(),
                        &mut out,
                    );
                }

                None
            }
            AcpAction::UpdateToolResult { result } => {
                let (id, fields) = tool_call_update_from_yaml(None, 0);
                Some(SessionUpdate::ToolCallUpdate(
                    agent_client_protocol_schema::ToolCallUpdate {
                        id,
                        fields: agent_client_protocol_schema::ToolCallUpdateFields {
                            status: Some(if result.is_error {
                                ToolCallStatus::Failed
                            } else {
                                ToolCallStatus::Completed
                            }),
                            raw_output: Some(
                                serde_json::to_value(&result.content)
                                    .unwrap_or(serde_json::Value::Null),
                            ),
                            ..fields
                        },
                        meta: None,
                    },
                ))
            }
            AcpAction::UpdatePlan { plan } => {
                let entries = plan
                    .entries
                    .iter()
                    .map(|entry| agent_client_protocol_schema::PlanEntry {
                        content: entry.content.clone(),
                        priority: map_plan_priority(entry),
                        status: map_plan_status(entry),
                        meta: None,
                    })
                    .collect();
                Some(SessionUpdate::Plan(agent_client_protocol_schema::Plan {
                    entries,
                    meta: None,
                }))
            }
            AcpAction::UpdateError { error } => Some(SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text(TextContent {
                    annotations: None,
                    text: format!("Error: {} ({})", error.message, error.error_type),
                    meta: None,
                }),
            }),
            AcpAction::Status { status } => Some(SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text(TextContent {
                    annotations: None,
                    text: format!("[status] {}", status),
                    meta: None,
                }),
            }),
            AcpAction::Log { message } => Some(SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text(TextContent {
                    annotations: None,
                    text: format!("[log] {}", message),
                    meta: None,
                }),
            }),
            AcpAction::ModeChange(mode) => Some(SessionUpdate::CurrentModeUpdate {
                current_mode_id: agent_client_protocol_schema::SessionModeId(Arc::from(
                    mode.mode_id.clone(),
                )),
            }),
            AcpAction::FileReads(reads) => {
                // Emit notifications for each file read with metadata for translation to SessionEvent::FileRead
                tracing::debug!(
                    "timed_notifications: Processing FileReads with {} files",
                    reads.files.len()
                );
                for file in &reads.files {
                    tracing::debug!(
                        "timed_notifications: Creating notification for file: {}",
                        file.path
                    );
                    out.push(TimedNotification {
                        at_ms: action.at_ms,
                        notification: SessionNotification {
                            session_id: session_id.clone(),
                            update: SessionUpdate::AgentMessageChunk {
                                content: ContentBlock::Text(TextContent {
                                    annotations: None,
                                    text: format!("Reading file: {}", file.path),
                                    meta: Some(serde_json::json!({
                                        "is_file_read": true,
                                        "file_path": file.path,
                                    })),
                                }),
                            },
                            meta: action.meta.as_ref().map(yaml_to_json),
                        },
                    });
                }
                None
            }
            _ => None,
        };

        if let Some(update) = update_opt {
            out.push(TimedNotification {
                at_ms: action.at_ms,
                notification: SessionNotification {
                    session_id: session_id.clone(),
                    update,
                    meta: action.meta.as_ref().map(yaml_to_json),
                },
            });
        }
    }
    out
}

fn map_plan_priority(
    entry: &ah_scenario_format::PlanEntry,
) -> agent_client_protocol_schema::PlanEntryPriority {
    match entry.priority.as_str() {
        "high" => agent_client_protocol_schema::PlanEntryPriority::High,
        "medium" => agent_client_protocol_schema::PlanEntryPriority::Medium,
        "low" => agent_client_protocol_schema::PlanEntryPriority::Low,
        _ => agent_client_protocol_schema::PlanEntryPriority::Low,
    }
}

fn map_plan_status(
    entry: &ah_scenario_format::PlanEntry,
) -> agent_client_protocol_schema::PlanEntryStatus {
    match entry.status.as_str() {
        "in_progress" => agent_client_protocol_schema::PlanEntryStatus::InProgress,
        "completed" => agent_client_protocol_schema::PlanEntryStatus::Completed,
        _ => agent_client_protocol_schema::PlanEntryStatus::Pending,
    }
}

fn push_actions_for_event(
    event: &TimelineEvent,
    timeline_ms: u64,
    bucket: &mut Vec<ScheduledAcpAction>,
) {
    match event {
        TimelineEvent::Initialize { initialize } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::Initialize(initialize.clone()),
                meta: initialize.meta.clone(),
            });
        }
        TimelineEvent::SessionStart { .. } => {
            // handled by partitioner; no direct action
        }
        TimelineEvent::UserInputs { user_inputs } => {
            for input in user_inputs {
                bucket.push(ScheduledAcpAction {
                    at_ms: timeline_ms.saturating_add(input.relative_time),
                    action: AcpAction::Prompt {
                        input: input.clone(),
                    },
                    meta: input.meta.clone(),
                });
            }
        }
        TimelineEvent::LlmResponse { llm_response, meta } => {
            for element in llm_response {
                match element {
                    ResponseElement::Think { think } => {
                        bucket.push(ScheduledAcpAction {
                            at_ms: timeline_ms,
                            action: AcpAction::Thought {
                                steps: think.clone(),
                            },
                            meta: meta.clone(),
                        });
                    }
                    ResponseElement::Assistant { assistant } => {
                        bucket.push(ScheduledAcpAction {
                            at_ms: timeline_ms,
                            action: AcpAction::UpdateAssistant {
                                steps: assistant.clone(),
                            },
                            meta: meta.clone(),
                        });
                    }
                    ResponseElement::AgentToolUse { agent_tool_use } => {
                        bucket.push(ScheduledAcpAction {
                            at_ms: timeline_ms,
                            action: AcpAction::UpdateToolUse {
                                tool: agent_tool_use.clone(),
                            },
                            meta: meta.clone(),
                        })
                    }
                    ResponseElement::AgentEdits { agent_edits } => {
                        bucket.push(ScheduledAcpAction {
                            at_ms: timeline_ms,
                            action: AcpAction::UpdateFileEdit {
                                edit: agent_edits.clone(),
                            },
                            meta: meta.clone(),
                        })
                    }
                    ResponseElement::ToolResult { tool_result } => {
                        bucket.push(ScheduledAcpAction {
                            at_ms: timeline_ms,
                            action: AcpAction::UpdateToolResult {
                                result: tool_result.clone(),
                            },
                            meta: meta.clone(),
                        })
                    }
                    ResponseElement::AgentPlan { agent_plan } => bucket.push(ScheduledAcpAction {
                        at_ms: timeline_ms,
                        action: AcpAction::UpdatePlan {
                            plan: agent_plan.clone(),
                        },
                        meta: meta.clone(),
                    }),
                    ResponseElement::Error { error } => bucket.push(ScheduledAcpAction {
                        at_ms: timeline_ms,
                        action: AcpAction::UpdateError {
                            error: error.clone(),
                        },
                        meta: meta.clone(),
                    }),
                    // A directive to the mocked PROVIDER about what the turn
                    // cost. It has no ACP surface: the agent reports usage from
                    // what the provider told it, and this mock is the agent.
                    ResponseElement::Usage { .. } => {}
                    // When the mocked PROVIDER delivers its response: nothing
                    // an agent that plays the timeline itself has to do.
                    ResponseElement::Hold { .. } => {}
                }
            }
        }
        TimelineEvent::AgentToolUse {
            agent_tool_use,
            meta,
        } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::UpdateToolUse {
                    tool: agent_tool_use.clone(),
                },
                meta: meta.clone(),
            });
        }
        TimelineEvent::AgentPlan { agent_plan, meta } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::UpdatePlan {
                    plan: agent_plan.clone(),
                },
                meta: meta.clone(),
            });
        }
        TimelineEvent::AgentFileReads {
            agent_file_reads,
            meta,
        } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::FileReads(agent_file_reads.clone()),
                meta: meta.clone(),
            });
        }
        TimelineEvent::AgentPermissionRequest {
            agent_permission_request,
            meta,
        } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::PermissionRequest(agent_permission_request.clone()),
                meta: meta.clone(),
            });
        }
        TimelineEvent::SetMode { set_mode, meta } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::ModeChange(set_mode.clone()),
                meta: meta.clone(),
            });
        }
        TimelineEvent::SetModel { set_model, meta } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::ModelChange(set_model.clone()),
                meta: meta.clone(),
            });
        }
        TimelineEvent::UserCancelSession { .. } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::Cancel,
                meta: None,
            });
        }
        TimelineEvent::AgentEdits { agent_edits, meta } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::UpdateFileEdit {
                    edit: agent_edits.clone(),
                },
                meta: meta.clone(),
            });
        }
        TimelineEvent::Status { status } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::Status {
                    status: status.clone(),
                },
                meta: None,
            });
        }
        TimelineEvent::Log { log, meta } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::Log {
                    message: log.clone(),
                },
                meta: meta.clone(),
            });
        }
        // agentQuestion is translated to the reference agent's concrete question
        // mechanism (Agent-Question-Automation M1) at emit time.
        TimelineEvent::AgentQuestion {
            agent_question,
            meta,
        } => {
            bucket.push(ScheduledAcpAction {
                at_ms: timeline_ms,
                action: AcpAction::AgentQuestion(agent_question.clone()),
                meta: meta.clone(),
            });
        }
        // Native mode-transition events (Agent-Capability-Model CM0) drive an
        // agent into a mode through its NATIVE TUI mechanism; the mock reference
        // agent runs over ACP and has no native TUI, so it is a no-op here (the
        // native-TUI recorder path executes the transition — see
        // ah-tui native_tui_question pipe / harness).
        TimelineEvent::EnterPlanMode { .. }
        | TimelineEvent::EnterMode { .. }
        | TimelineEvent::AdvanceMs { .. }
        | TimelineEvent::Complete { .. }
        | TimelineEvent::Merge { .. }
        | TimelineEvent::Assert { .. }
        | TimelineEvent::Screenshot { .. }
        | TimelineEvent::ChannelInbound { .. }
        | TimelineEvent::PresenceChange { .. }
        // Cross-Agent and Human Messaging (M3): driven by the E2E cross-agent
        // harness, not the ACP mock reference agent — no-op here.
        | TimelineEvent::AgentMessageSend { .. }
        | TimelineEvent::HumanReply { .. }
        // Read-Only Viewer (Session-Sharing M4): viewer attach/detach drive
        // read-only viewer connections in the viewer harness, not the ACP mock
        // reference agent — no-op here.
        | TimelineEvent::ViewerAttach { .. }
        | TimelineEvent::ViewerDetach { .. }
        // Share Control (Session-Sharing M7): share mint/revoke and roster
        // control (join / remove / downgrade) drive real grant + roster changes
        // through the REST share/participant endpoints in the share harness, not
        // the ACP mock reference agent — no-op here.
        | TimelineEvent::ShareCreate { .. }
        | TimelineEvent::ShareRevoke { .. }
        | TimelineEvent::ParticipantJoin { .. }
        | TimelineEvent::ParticipantControl { .. }
        // Moderated Driving (Session-Sharing M9): propose / resolve drive the
        // real approval queue + delivery through the REST suggestion endpoints
        // in the moderated-driving harness — no-op for the ACP mock agent.
        | TimelineEvent::SuggestPropose { .. }
        | TimelineEvent::SuggestResolve { .. } => {}
    }
}

fn schedule_events(events: &[&TimelineEvent]) -> Vec<ScheduledAcpAction> {
    let mut out = Vec::new();
    let mut timeline_ms = 0u64;
    for event in events {
        match event {
            TimelineEvent::AdvanceMs { base_time_delta } => {
                timeline_ms = timeline_ms.saturating_add(*base_time_delta);
                continue;
            }
            TimelineEvent::SessionStart { .. } => {
                timeline_ms = 0;
                continue;
            }
            _ => {}
        }
        push_actions_for_event(event, timeline_ms, &mut out);
    }
    out
}

fn actions_to_notifications(
    session_id: &SessionId,
    actions: &[ScheduledAcpAction],
) -> ActionsResult {
    let mut notifications = Vec::new();
    let mut cancel = false;
    let mut permission_requests = Vec::new();
    let mut file_reads = Vec::new();
    let mut tool_runs = Vec::new();
    let mut file_writes = Vec::new();
    let mut tool_ids: HashMap<String, agent_client_protocol_schema::ToolCallId> = HashMap::new();
    let mut tool_seq = 0usize;
    // Every notification an action produces is scheduled at the action's
    // time; the vector is caught up before each action (and after the last),
    // so the actions that `continue` past the end of the loop body count too.
    let mut notification_at_ms: Vec<u64> = Vec::new();
    let mut previous_at_ms = 0u64;

    for action in actions {
        notification_at_ms.resize(notifications.len(), previous_at_ms);
        previous_at_ms = action.at_ms;
        let update_opt = match &action.action {
            AcpAction::Prompt { input } => match &input.input {
                ah_scenario_format::InputContent::Text(_) => {
                    let content = to_content_block(&input.input, input.meta.as_ref());
                    Some(SessionUpdate::UserMessageChunk { content })
                }
                ah_scenario_format::InputContent::Rich(blocks) => {
                    if blocks.is_empty() {
                        None
                    } else {
                        for block in blocks {
                            notifications.push(SessionNotification {
                                session_id: session_id.clone(),
                                update: SessionUpdate::UserMessageChunk {
                                    content: map_rich_block(block),
                                },
                                meta: input.meta.as_ref().map(yaml_to_json),
                            });
                        }
                        None
                    }
                }
            },
            AcpAction::Thought { steps } => {
                for step in steps {
                    notifications.push(SessionNotification {
                        session_id: session_id.clone(),
                        update: SessionUpdate::AgentThoughtChunk {
                            content: ContentBlock::Text(TextContent {
                                annotations: None,
                                text: step.content.clone(),
                                meta: None,
                            }),
                        },
                        meta: action.meta.as_ref().map(yaml_to_json),
                    });
                }
                None
            }
            AcpAction::UpdateAssistant { steps } => {
                // Stream each assistant step as its own chunk to preserve timing semantics.
                for step in steps {
                    notifications.push(SessionNotification {
                        session_id: session_id.clone(),
                        update: SessionUpdate::AgentMessageChunk {
                            content: to_content_block_from_response(&step.content),
                        },
                        meta: action.meta.as_ref().map(yaml_to_json),
                    });
                }
                None
            }
            AcpAction::UpdateToolUse { tool } => {
                let key = extract_tool_call_key(tool, tool_seq);
                let id = tool_ids
                    .entry(key.clone())
                    .or_insert_with(|| agent_client_protocol_schema::ToolCallId(Arc::from(key)))
                    .clone();
                tool_seq += 1;

                // Route writeFile tool uses to file_writes so they are
                // executed via conn.write_text_file() in replay_side_effects.
                // Other tools (e.g. runCmd) go to tool_runs for terminal execution.
                // `writeFile` with no resolvable destination: refused here rather
                // than dispatched. Reported to the session as a failed tool call
                // once the standard notifications for this tool use have been
                // emitted (see the push at the end of this arm).
                let mut write_dest_error: Option<String> = None;
                if tool.tool_name == "writeFile" {
                    // Canonical keys per `specs/Scenario-Format.md`; the aliases are
                    // accepted for the reasons documented on `tool_arg_str`.
                    // The destination must be a NON-EMPTY string: an empty one
                    // cannot be resolved by the client and is the silent failure
                    // this guard exists to stop. `content` carries no such
                    // requirement — an empty one writes an empty file.
                    let path =
                        tool_arg_str(&tool.args, "path", &["file_path"]).filter(|p| !p.is_empty());
                    let content =
                        tool_arg_str(&tool.args, "content", &["text"]).map(|s| s.to_string());
                    match path {
                        Some(path) => {
                            let line_count =
                                content.as_deref().map(|c| c.lines().count() as u32).unwrap_or(0);
                            file_writes.push(FileEditSpec {
                                path: path.to_string(),
                                content,
                                mode: Some("create".to_string()),
                                lines_added: line_count,
                                lines_removed: 0,
                            });
                        }
                        None => {
                            // Do NOT queue a write with an empty path. That is the
                            // defect this guard removes: the empty path failed inside
                            // the ACP client, was only `warn!`-logged, and left the
                            // session reporting success for a write that never
                            // happened. An unusable argument set is a tool error.
                            let mut keys: Vec<&str> =
                                tool.args.keys().map(|k| k.as_str()).collect();
                            keys.sort_unstable();
                            write_dest_error = Some(format!(
                                "writeFile has no usable destination: expected a non-empty \
                                 string under `path` (or its accepted alias `file_path`), \
                                 but the argument set is [{}]. See \
                                 specs/Scenario-Format.md for writeFile's fields.",
                                keys.join(", ")
                            ));
                        }
                    }
                } else {
                    tool_runs.push(ToolReplay {
                        id: id.0.to_string(),
                        tool: tool.clone(),
                    });
                }
                let raw_input = serde_json::to_value(&tool.args).ok();
                let status = map_tool_status(
                    tool.status.as_deref(),
                    agent_client_protocol_schema::ToolCallStatus::InProgress,
                );
                notifications.push(SessionNotification {
                    session_id: session_id.clone(),
                    update: SessionUpdate::ToolCall(ToolCall {
                        id: id.clone(),
                        title: tool.tool_name.clone(),
                        kind: ToolKind::Execute,
                        status,
                        content: vec![ToolCallContent::Terminal {
                            terminal_id: id.0.to_string().into(),
                        }],
                        locations: vec![],
                        raw_input,
                        raw_output: None,
                        meta: action.meta.as_ref().map(yaml_to_json),
                    }),
                    meta: action.meta.as_ref().map(yaml_to_json),
                });

                // Emit an initial ToolCallUpdate so clients that only listen for updates still receive the event.
                // For runCmd tools, skip this - the status will come from real terminal execution.
                // This enforces the "Mock Only the LLM" principle: tool results come from real execution.
                if tool.tool_name != "runCmd" {
                    notifications.push(SessionNotification {
                        session_id: session_id.clone(),
                        update: SessionUpdate::ToolCallUpdate(
                            agent_client_protocol_schema::ToolCallUpdate {
                                id: id.clone(),
                                fields: agent_client_protocol_schema::ToolCallUpdateFields {
                                    status: Some(status),
                                    ..Default::default()
                                },
                                meta: action.meta.as_ref().map(yaml_to_json),
                            },
                        ),
                        meta: action.meta.as_ref().map(yaml_to_json),
                    });
                }

                // For runCmd tools, skip sending static progress messages - the real
                // terminal output will be streamed by stream_terminal_output().
                if let Some(progress) = &tool.progress {
                    if tool.tool_name != "runCmd" {
                        for step in progress {
                            notifications.push(SessionNotification {
                                session_id: session_id.clone(),
                                update: SessionUpdate::ToolCallUpdate(agent_client_protocol_schema::ToolCallUpdate {
                                    id: id.clone(),
                                    fields: agent_client_protocol_schema::ToolCallUpdateFields {
                                        status: Some(agent_client_protocol_schema::ToolCallStatus::InProgress),
                                        content: Some(vec![ToolCallContent::Content {
                                            content: ContentBlock::Text(TextContent {
                                                annotations: None,
                                                text: step.message.clone(),
                                                meta: None,
                                            }),
                                        }]),
                                        ..Default::default()
                                    },
                                    meta: action.meta.as_ref().map(yaml_to_json),
                                }),
                                meta: action.meta.as_ref().map(yaml_to_json),
                            });

                            // Optional validation hook: if expect_output is provided, emit a warning if mismatch occurs.
                            if let Some(expected) = &step.expect_output {
                                if step.message.trim() != expected.trim() {
                                    tracing::warn!(
                                        tool_call_id = %id.0,
                                        expected,
                                        got = %step.message,
                                        "progress output mismatch"
                                    );
                                }
                            }
                        }
                    }
                }

                if let Some(exec) = &tool.tool_execution {
                    for event in &exec.events {
                        let status = match event.kind.as_str() {
                            "completion" => Some(map_exit_status(event.exit_code)),
                            _ => None,
                        };
                        let content = match &event.content {
                            Some(text) if !text.is_empty() => {
                                Some(vec![ToolCallContent::Content {
                                    content: ContentBlock::Text(TextContent {
                                        annotations: None,
                                        text: text.clone(),
                                        meta: None,
                                    }),
                                }])
                            }
                            _ => None,
                        };
                        notifications.push(SessionNotification {
                            session_id: session_id.clone(),
                            update: SessionUpdate::ToolCallUpdate(
                                agent_client_protocol_schema::ToolCallUpdate {
                                    id: id.clone(),
                                    fields: agent_client_protocol_schema::ToolCallUpdateFields {
                                        status,
                                        content,
                                        ..Default::default()
                                    },
                                    meta: action.meta.as_ref().map(yaml_to_json),
                                },
                            ),
                            meta: action.meta.as_ref().map(yaml_to_json),
                        });
                    }
                }

                // Send final ToolCallUpdate with result if present
                // This mirrors the behavior in timed_notifications_from_actions
                // For runCmd tools, skip sending static scenario result - the real
                // terminal output will be sent by stream_terminal_output() which polls
                // terminal/output and forwards the actual command output.
                if let Some(result) = &tool.result {
                    if tool.tool_name != "runCmd" {
                        let status = map_tool_status(
                            tool.status.as_deref(),
                            agent_client_protocol_schema::ToolCallStatus::Completed,
                        );
                        let raw_output_val = serde_json::to_value(result).ok();
                        notifications.push(SessionNotification {
                            session_id: session_id.clone(),
                            update: SessionUpdate::ToolCallUpdate(
                                agent_client_protocol_schema::ToolCallUpdate {
                                    id: id.clone(),
                                    fields: agent_client_protocol_schema::ToolCallUpdateFields {
                                        status: Some(status),
                                        raw_output: raw_output_val,
                                        ..Default::default()
                                    },
                                    meta: action.meta.as_ref().map(yaml_to_json),
                                },
                            ),
                            meta: action.meta.as_ref().map(yaml_to_json),
                        });
                    }
                }

                // A `writeFile` we could not dispatch is surfaced as a FAILED tool
                // call, last, so it is not overwritten by the scenario's scripted
                // `status`/`result` above. It must reach the session rather than
                // only the log: the previous behaviour (an empty-path write that
                // `replay_side_effects` `warn!`-logged) left both the event stream
                // and the session status claiming success, which is precisely how a
                // mis-keyed fixture went unnoticed.
                if let Some(message) = write_dest_error {
                    tracing::error!(
                        tool_call_id = %id.0,
                        tool = %tool.tool_name,
                        "{}",
                        message
                    );
                    notifications.push(SessionNotification {
                        session_id: session_id.clone(),
                        update: SessionUpdate::ToolCallUpdate(
                            agent_client_protocol_schema::ToolCallUpdate {
                                id: id.clone(),
                                fields: agent_client_protocol_schema::ToolCallUpdateFields {
                                    status: Some(
                                        agent_client_protocol_schema::ToolCallStatus::Failed,
                                    ),
                                    content: Some(vec![ToolCallContent::Content {
                                        content: ContentBlock::Text(TextContent {
                                            annotations: None,
                                            text: message.clone(),
                                            meta: None,
                                        }),
                                    }]),
                                    raw_output: Some(serde_json::json!({ "error": message })),
                                    ..Default::default()
                                },
                                meta: action.meta.as_ref().map(yaml_to_json),
                            },
                        ),
                        meta: action.meta.as_ref().map(yaml_to_json),
                    });
                }

                None
            }
            AcpAction::UpdateToolResult { result } => {
                let id = tool_ids
                    .entry(result.tool_call_id.clone())
                    .or_insert_with(|| {
                        agent_client_protocol_schema::ToolCallId(Arc::from(
                            result.tool_call_id.as_str(),
                        ))
                    })
                    .clone();
                let fields = agent_client_protocol_schema::ToolCallUpdateFields {
                    status: Some(if result.is_error {
                        agent_client_protocol_schema::ToolCallStatus::Failed
                    } else {
                        agent_client_protocol_schema::ToolCallStatus::Completed
                    }),
                    raw_output: serde_json::to_value(&result.content).ok(),
                    ..Default::default()
                };
                Some(SessionUpdate::ToolCallUpdate(
                    agent_client_protocol_schema::ToolCallUpdate {
                        id,
                        fields,
                        meta: action.meta.as_ref().map(yaml_to_json),
                    },
                ))
            }
            AcpAction::UpdatePlan { plan } => {
                let entries = plan
                    .entries
                    .iter()
                    .map(|entry| agent_client_protocol_schema::PlanEntry {
                        content: entry.content.clone(),
                        priority: match entry.priority.as_str() {
                            "high" => agent_client_protocol_schema::PlanEntryPriority::High,
                            "medium" => agent_client_protocol_schema::PlanEntryPriority::Medium,
                            "low" => agent_client_protocol_schema::PlanEntryPriority::Low,
                            _ => agent_client_protocol_schema::PlanEntryPriority::Low,
                        },
                        status: match entry.status.as_str() {
                            "in_progress" => {
                                agent_client_protocol_schema::PlanEntryStatus::InProgress
                            }
                            "completed" => agent_client_protocol_schema::PlanEntryStatus::Completed,
                            _ => agent_client_protocol_schema::PlanEntryStatus::Pending,
                        },
                        meta: None,
                    })
                    .collect();
                Some(SessionUpdate::Plan(agent_client_protocol_schema::Plan {
                    entries,
                    meta: action.meta.as_ref().map(yaml_to_json),
                }))
            }
            AcpAction::UpdateError { error } => Some(SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text(TextContent {
                    annotations: None,
                    text: format!("Error: {} ({})", error.message, error.error_type),
                    meta: None,
                }),
            }),
            AcpAction::Status { status } => Some(SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text(TextContent {
                    annotations: None,
                    text: format!("[status] {}", status),
                    meta: None,
                }),
            }),
            AcpAction::Log { message } => Some(SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text(TextContent {
                    annotations: None,
                    text: format!("[log] {}", message),
                    meta: None,
                }),
            }),
            AcpAction::ModeChange(mode) => Some(SessionUpdate::CurrentModeUpdate {
                current_mode_id: agent_client_protocol_schema::SessionModeId(Arc::from(
                    mode.mode_id.clone(),
                )),
            }),
            AcpAction::PermissionRequest(req) => {
                permission_requests.push(req.clone());
                None
            }
            AcpAction::AgentQuestion(question) => {
                // Translate the agent-agnostic question to the reference agent's
                // concrete mechanism (Claude `AskUserQuestion`) and surface it as
                // a real ACP tool call carrying the capability-degraded input, so
                // downstream consumers see the structured question rather than a
                // silent no-op. Per-agent translation for other agents is exercised
                // by the pure-function tests (Agent-Question-Automation M1); no
                // real agent is launched here.
                use ah_scenario_format::agent_question::{QuestionAgent, build_tool_call};
                let call = build_tool_call(QuestionAgent::Claude, question);
                let (tool_name, raw_input) = (call.tool_name.to_string(), Some(call.input.clone()));
                let key = format!("agent_question_{}", tool_seq);
                let id = agent_client_protocol_schema::ToolCallId(Arc::from(key));
                tool_seq += 1;
                notifications.push(SessionNotification {
                    session_id: session_id.clone(),
                    update: SessionUpdate::ToolCall(ToolCall {
                        id,
                        title: tool_name,
                        kind: ToolKind::Other,
                        status: agent_client_protocol_schema::ToolCallStatus::InProgress,
                        content: vec![],
                        locations: vec![],
                        raw_input,
                        raw_output: None,
                        meta: action.meta.as_ref().map(yaml_to_json),
                    }),
                    meta: action.meta.as_ref().map(yaml_to_json),
                });
                None
            }
            AcpAction::FileReads(reads) => {
                file_reads.push(reads.clone());
                // Emit SessionUpdate notifications for each file read so they can be translated to SessionEvent::FileRead
                tracing::debug!(
                    "Processing AcpAction::FileReads with {} files",
                    reads.files.len()
                );
                for file in &reads.files {
                    tracing::debug!("Creating notification for file read: {}", file.path);
                    notifications.push(SessionNotification {
                        session_id: session_id.clone(),
                        update: SessionUpdate::AgentMessageChunk {
                            content: ContentBlock::Text(TextContent {
                                annotations: None,
                                text: format!("Reading file: {}", file.path),
                                meta: Some(serde_json::json!({
                                    "is_file_read": true,
                                    "file_path": file.path,
                                })),
                            }),
                        },
                        meta: action.meta.as_ref().map(yaml_to_json),
                    });
                }
                None
            }
            AcpAction::UpdateFileEdit { edit } => {
                // Expand AgentEditsData into individual FileEditSpec items
                let specs: Vec<FileEditSpec> = match &edit {
                    AgentEditsData::Extended(ext) => ext.files.clone(),
                    AgentEditsData::Simple(simple) => vec![FileEditSpec {
                        path: simple.path.clone(),
                        content: None,
                        mode: None,
                        lines_added: simple.lines_added,
                        lines_removed: simple.lines_removed,
                    }],
                };

                // Emit file edit notifications for each file
                for spec in &specs {
                    file_writes.push(spec.clone());
                    notifications.push(SessionNotification {
                        session_id: session_id.clone(),
                        update: SessionUpdate::AgentMessageChunk {
                            content: ContentBlock::Text(TextContent {
                                annotations: None,
                                text: format!(
                                    "Edited {} (+{} -{} lines)",
                                    spec.path, spec.lines_added, spec.lines_removed
                                ),
                                meta: Some(serde_json::json!({
                                    "is_file_edit": true,
                                    "file_path": spec.path,
                                    "lines_added": spec.lines_added,
                                    "lines_removed": spec.lines_removed
                                })),
                            }),
                        },
                        meta: action.meta.as_ref().map(yaml_to_json),
                    });
                }
                None // Notifications already pushed above
            }
            AcpAction::Cancel => {
                cancel = true;
                None // session/cancel is handled as a notification from the client, not emitted by agent
            }
            _ => None, // Tool calls, plans, etc. will be added when mock agent wiring is implemented
        };

        if let Some(update) = update_opt {
            notifications.push(SessionNotification {
                session_id: session_id.clone(),
                update,
                meta: action.meta.as_ref().map(yaml_to_json),
            });
        }
    }
    notification_at_ms.resize(notifications.len(), previous_at_ms);
    ActionsResult {
        notifications,
        notification_at_ms,
        cancel,
        permission_requests,
        file_reads,
        tool_runs,
        file_writes,
    }
}

fn to_content_block(
    input: &ah_scenario_format::InputContent,
    meta: Option<&serde_yaml::Value>,
) -> ContentBlock {
    match input {
        ah_scenario_format::InputContent::Text(text) => ContentBlock::Text(TextContent {
            annotations: None,
            text: text.clone(),
            meta: meta.map(yaml_to_json),
        }),
        ah_scenario_format::InputContent::Rich(blocks) => {
            if let Some(block) = blocks.first() {
                map_rich_block(block)
            } else {
                ContentBlock::Text(TextContent {
                    annotations: None,
                    text: String::new(),
                    meta: meta.map(yaml_to_json),
                })
            }
        }
    }
}

fn yaml_to_json(value: &serde_yaml::Value) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

fn map_agent_capabilities(
    scenario: &ah_scenario_format::Scenario,
    overrides: Option<ah_scenario_format::AcpCapabilities>,
) -> agent_client_protocol_schema::AgentCapabilities {
    let mut caps = agent_client_protocol_schema::AgentCapabilities::default();
    let merged = merge_capabilities(
        scenario.acp.as_ref().and_then(|a| a.capabilities.clone()),
        overrides,
    );
    if let Some(c) = merged {
        caps.load_session = c.load_session.unwrap_or(false);
        if let Some(prompt) = c.prompt_capabilities {
            caps.prompt_capabilities.image = prompt.image.unwrap_or(false);
            caps.prompt_capabilities.audio = prompt.audio.unwrap_or(false);
            caps.prompt_capabilities.embedded_context = prompt.embedded_context.unwrap_or(false);
        }
        if let Some(mcp) = c.mcp_capabilities {
            caps.mcp_capabilities.http = mcp.http.unwrap_or(false);
            caps.mcp_capabilities.sse = mcp.sse.unwrap_or(false);
        }
    }
    caps
}

fn map_permission_option_kind(kind: &str) -> PermissionOptionKind {
    match kind {
        "allow_always" => PermissionOptionKind::AllowAlways,
        "reject_once" => PermissionOptionKind::RejectOnce,
        "reject_always" => PermissionOptionKind::RejectAlways,
        _ => PermissionOptionKind::AllowOnce,
    }
}

fn to_content_block_from_response(content: &ah_scenario_format::ContentBlock) -> ContentBlock {
    match content {
        ah_scenario_format::ContentBlock::Text(text) => ContentBlock::Text(TextContent {
            annotations: None,
            text: text.clone(),
            meta: None,
        }),
        ah_scenario_format::ContentBlock::Rich(block) => map_rich_block(block),
    }
}

fn map_rich_block(block: &ah_scenario_format::RichContentBlock) -> ContentBlock {
    match block {
        ah_scenario_format::RichContentBlock::Image {
            data,
            mime_type,
            path,
            ..
        } => ContentBlock::Image(agent_client_protocol_schema::ImageContent {
            annotations: None,
            data: data.clone().unwrap_or_default(),
            mime_type: mime_type.clone(),
            uri: path.clone(),
            meta: None,
        }),
        ah_scenario_format::RichContentBlock::Audio {
            data, mime_type, ..
        } => ContentBlock::Audio(agent_client_protocol_schema::AudioContent {
            annotations: None,
            data: data.clone().unwrap_or_default(),
            mime_type: mime_type.clone(),
            meta: None,
        }),
        ah_scenario_format::RichContentBlock::Resource { resource, .. } => {
            let ah_scenario_format::EmbeddedResource {
                uri,
                mime_type,
                text,
            } = resource;
            ContentBlock::Resource(agent_client_protocol_schema::EmbeddedResource {
                annotations: None,
                resource:
                    agent_client_protocol_schema::EmbeddedResourceResource::TextResourceContents(
                        agent_client_protocol_schema::TextResourceContents {
                            mime_type: Some(mime_type.clone()),
                            text: text.clone().unwrap_or_default(),
                            uri: uri.clone(),
                            meta: None,
                        },
                    ),
                meta: None,
            })
        }
        _ => {
            let text = ah_scenario_format::extract_text_from_rich_content_block(block)
                .unwrap_or_else(|| serde_yaml::to_string(block).unwrap_or_default());
            ContentBlock::Text(TextContent {
                annotations: None,
                text,
                meta: None,
            })
        }
    }
}

fn extract_tool_call_key(tool: &ToolUseData, seq: usize) -> String {
    if let Some(id) = tool.tool_call_id.as_ref() {
        return id.to_string();
    }
    if let Some(id) = tool.args.get("toolCallId").and_then(|v| v.as_str()) {
        return id.to_string();
    }
    format!("{}-{}", tool.tool_name, seq)
}

/// Read a string tool argument, accepting the canonical key first and then the
/// documented aliases, in order.
///
/// # Why two spellings are accepted
///
/// `specs/Scenario-Format.md` is the governing spec for the scenario format,
/// and its `writeFile` bullet (§ "Tool-specific events (mapped to
/// `agentToolUse` internally)") names the fields as `path` and `content`.
/// Those are therefore the canonical keys, and this helper prefers them.
///
/// Many checked-in fixtures nevertheless spell them `file_path` and `text` —
/// the names Anthropic's `Write` tool uses — because scenario authors
/// transcribed real agent traffic. `mock-agent` read only the canonical keys
/// and fell back to the empty string, so those writes were dispatched with no
/// destination, rejected inside the ACP client, and only `warn!`-logged. The
/// fix is on the read side rather than in the fixtures, for two reasons.
/// The canonical spelling is already the more widespread one: counted over
/// `tests/scenarios/**` at `99615d01a48`, per `agentToolUse` block, 31
/// `writeFile` uses in 25 files spell the destination `path` against 35 uses
/// in 13 files spelling it `file_path`. And `llm-api-proxy` — the other
/// consumer of the same fixtures — already accepts both spellings, through
/// `ToolProfiles::first_string_arg(scenario_args, &["path", "file_path"])`
/// and `&["content", "text"]` (`crates/llm-api-proxy/src/scenario/
/// tool_profiles.rs`), so accepting them here makes the two readers agree
/// rather than inventing a new rule. See
/// `issues/2026-10-31-writefile-fixtures-name-file-path-and-the-m4-artifact-assertion-is-conditional.org`.
///
/// Returning `None` — rather than defaulting to `""` — is the other half of
/// the fix: a caller that needs a destination can then refuse loudly instead
/// of dispatching an unusable one. A non-string value (for example
/// `file_path: 12345`) is also `None`, because it is no more usable than an
/// absent key.
///
/// An EMPTY string is returned as `Some("")`, because emptiness means
/// different things per argument: `content: ''` is a legitimate request to
/// write an empty file, while an empty destination is not usable at all. The
/// destination's caller therefore adds its own non-empty requirement rather
/// than this helper imposing one on every argument.
fn tool_arg_str<'a>(
    args: &'a HashMap<String, serde_yaml::Value>,
    canonical: &str,
    aliases: &[&str],
) -> Option<&'a str> {
    std::iter::once(canonical)
        .chain(aliases.iter().copied())
        .find_map(|key| args.get(key).and_then(|v| v.as_str()))
}

/// The shell command of a scenario `runCmd`, spelled `cmd` or `command`.
///
/// `specs/Scenario-Format.md` names the field `cmd`, but most fixtures spell it
/// `command` (97 `runCmd` fixtures under `tests/scenarios/` against 18 using
/// `cmd`), and `llm-api-proxy` already reads either through
/// `ToolProfiles::first_string_arg(scenario_args, &["command", "cmd"])`.
/// Reading only `cmd` here made every `command:` fixture dispatch `sh -c ""`:
/// the terminal "succeeded", nothing ran, and a test asserting only on the
/// scenario's scripted stdout could not tell. An absent or empty command is
/// `None`, so the caller refuses instead of running an empty shell.
fn run_cmd_command(args: &HashMap<String, serde_yaml::Value>) -> Option<&str> {
    tool_arg_str(args, "cmd", &["command"]).filter(|cmd| !cmd.trim().is_empty())
}

fn map_tool_status(status: Option<&str>, default: ToolCallStatus) -> ToolCallStatus {
    match status {
        Some("pending") => ToolCallStatus::Pending,
        Some("in_progress") => ToolCallStatus::InProgress,
        Some("ok") | Some("completed") => ToolCallStatus::Completed,
        Some("error") | Some("failed") => ToolCallStatus::Failed,
        _ => default,
    }
}

fn map_exit_status(exit_code: Option<i32>) -> ToolCallStatus {
    match exit_code {
        Some(code) if code != 0 => ToolCallStatus::Failed,
        _ => ToolCallStatus::Completed,
    }
}

fn tool_call_update_from_yaml(
    raw: Option<&serde_yaml::Value>,
    idx: usize,
) -> (ToolCallId, ToolCallUpdateFields) {
    let mut fields = ToolCallUpdateFields::default();
    let mut id_str: Option<String> = None;

    if let Some(raw) = raw {
        match raw {
            serde_yaml::Value::String(s) => id_str = Some(s.clone()),
            serde_yaml::Value::Mapping(map) => {
                for (k, v) in map {
                    let key = k.as_str().unwrap_or_default();
                    match key {
                        "toolCallId" | "id" => {
                            if let Some(s) = v.as_str() {
                                id_str = Some(s.to_string());
                            }
                        }
                        "title" => {
                            if let Some(s) = v.as_str() {
                                fields.title = Some(s.to_string());
                            }
                        }
                        "kind" => {
                            if let Some(s) = v.as_str() {
                                fields.kind = Some(map_tool_kind(s));
                            }
                        }
                        "status" => {
                            if let Some(s) = v.as_str() {
                                fields.status =
                                    Some(map_tool_status(Some(s), ToolCallStatus::Pending));
                            }
                        }
                        "locations" => {
                            if let Some(locations) = parse_locations(v) {
                                fields.locations = Some(locations);
                            }
                        }
                        "rawInput" => fields.raw_input = serde_json::to_value(v).ok(),
                        "rawOutput" => fields.raw_output = serde_json::to_value(v).ok(),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let id = ToolCallId(Arc::from(
        id_str.unwrap_or_else(|| format!("scenario-permission-{}", idx)),
    ));
    (id, fields)
}

fn parse_locations(raw: &serde_yaml::Value) -> Option<Vec<ToolCallLocation>> {
    let mut out = Vec::new();
    match raw {
        serde_yaml::Value::Sequence(seq) => {
            for item in seq {
                if let Some(loc) = location_from_value(item) {
                    out.push(loc);
                }
            }
        }
        other => {
            if let Some(loc) = location_from_value(other) {
                out.push(loc);
            }
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn location_from_value(value: &serde_yaml::Value) -> Option<ToolCallLocation> {
    match value {
        serde_yaml::Value::String(path) => Some(ToolCallLocation {
            path: std::path::PathBuf::from(path),
            line: None,
            meta: None,
        }),
        serde_yaml::Value::Mapping(map) => {
            let mut path: Option<String> = None;
            let mut line: Option<i64> = None;
            for (k, v) in map {
                let key = k.as_str().unwrap_or_default();
                match key {
                    "path" => path = v.as_str().map(|s| s.to_string()),
                    "line" => line = v.as_i64(),
                    _ => {}
                }
            }
            path.map(|p| ToolCallLocation {
                path: std::path::PathBuf::from(p),
                line: line.map(|l| l as u32),
                meta: None,
            })
        }
        _ => None,
    }
}

fn map_tool_kind(kind: &str) -> ToolKind {
    match kind {
        "read" => ToolKind::Read,
        "edit" => ToolKind::Edit,
        "delete" => ToolKind::Delete,
        "move" => ToolKind::Move,
        "search" => ToolKind::Search,
        "terminal" | "execute" | "run" => ToolKind::Execute,
        "think" => ToolKind::Think,
        "fetch" => ToolKind::Fetch,
        "switch_mode" => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    }
}

fn map_env_vars(raw: Option<&serde_yaml::Value>) -> Vec<EnvVariable> {
    match raw {
        Some(serde_yaml::Value::Mapping(map)) => map
            .iter()
            .filter_map(|(k, v)| {
                let key = k.as_str()?;
                let val = v.as_str().unwrap_or_default().to_string();
                Some(EnvVariable {
                    name: key.to_string(),
                    value: val,
                    meta: None,
                })
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn merge_capabilities(
    base: Option<ah_scenario_format::AcpCapabilities>,
    overrides: Option<ah_scenario_format::AcpCapabilities>,
) -> Option<ah_scenario_format::AcpCapabilities> {
    match (base, overrides) {
        (None, None) => None,
        (Some(mut b), Some(o)) => {
            if o.load_session.is_some() {
                b.load_session = o.load_session;
            }
            if let Some(mut prompt) = b.prompt_capabilities.clone() {
                if let Some(op) = o.prompt_capabilities {
                    if op.image.is_some() {
                        prompt.image = op.image;
                    }
                    if op.audio.is_some() {
                        prompt.audio = op.audio;
                    }
                    if op.embedded_context.is_some() {
                        prompt.embedded_context = op.embedded_context;
                    }
                    b.prompt_capabilities = Some(prompt);
                }
            } else if o.prompt_capabilities.is_some() {
                b.prompt_capabilities = o.prompt_capabilities;
            }

            if let Some(mut mcp) = b.mcp_capabilities.clone() {
                if let Some(om) = o.mcp_capabilities {
                    if om.http.is_some() {
                        mcp.http = om.http;
                    }
                    if om.sse.is_some() {
                        mcp.sse = om.sse;
                    }
                    b.mcp_capabilities = Some(mcp);
                }
            } else if o.mcp_capabilities.is_some() {
                b.mcp_capabilities = o.mcp_capabilities;
            }
            Some(b)
        }
        (Some(b), None) => Some(b),
        (None, Some(o)) => Some(o),
    }
}

fn build_model_state(scenario: &ah_scenario_format::Scenario) -> Option<SessionModelState> {
    let models = scenario.acp.as_ref().and_then(|a| a.models.as_ref()).cloned()?;
    if models.is_empty() {
        return None;
    }

    let available = models
        .iter()
        .map(|m| SchemaModelInfo {
            model_id: ModelId(m.model_id.clone().into()),
            name: m.name.clone().unwrap_or_else(|| m.model_id.clone()),
            description: m.description.clone(),
            meta: None,
        })
        .collect::<Vec<_>>();

    let current = available
        .first()
        .map(|m| m.model_id.clone())
        .unwrap_or_else(|| ModelId("default".into()));

    Some(SessionModelState {
        current_model_id: current,
        available_models: available,
        meta: None,
    })
}

/// Accept `model_id` when `catalog` lists it or when there is no catalog (or
/// an empty one); otherwise an ACP invalid-params error (-32602) that names
/// the model and the models on offer, in the message and in `data`.
fn check_model_selection(
    catalog: Option<&SessionModelState>,
    model_id: &ModelId,
) -> Result<(), agent_client_protocol_schema::Error> {
    let Some(catalog) = catalog.filter(|c| !c.available_models.is_empty()) else {
        return Ok(());
    };
    if catalog.available_models.iter().any(|m| m.model_id == *model_id) {
        return Ok(());
    }
    let available: Vec<&str> = catalog.available_models.iter().map(|m| &*m.model_id.0).collect();
    Err(agent_client_protocol_schema::Error {
        code: agent_client_protocol_schema::ErrorCode::INVALID_PARAMS.code,
        message: format!(
            "model {} is not in this session's model catalog (available: {})",
            model_id.0,
            available.join(", ")
        ),
        data: Some(serde_json::json!({
            "modelId": &*model_id.0,
            "availableModels": available,
        })),
    })
}

fn validate_permission_response(
    req: &AgentPermissionRequestData,
    resp: &agent_client_protocol_schema::RequestPermissionResponse,
) -> Result<(), String> {
    if let Some(decision) = &req.decision {
        match (decision.outcome.as_str(), &resp.outcome) {
            ("cancelled", RequestPermissionOutcome::Cancelled) => Ok(()),
            ("selected", RequestPermissionOutcome::Selected { option_id }) => {
                if let Some(expected) = &decision.option_id {
                    if option_id.0.as_ref() == expected {
                        Ok(())
                    } else {
                        Err(format!(
                            "expected option {} but client selected {}",
                            expected,
                            option_id.0.as_ref()
                        ))
                    }
                } else {
                    Ok(())
                }
            }
            (other, outcome) => Err(format!(
                "expected permission outcome {}, got {:?}",
                other, outcome
            )),
        }
    } else if let Some(granted) = req.granted {
        match (&resp.outcome, granted) {
            (RequestPermissionOutcome::Selected { .. }, true) => Ok(()),
            (RequestPermissionOutcome::Cancelled, false) => Ok(()),
            (outcome, expected) => Err(format!(
                "expected granted={} but outcome was {:?}",
                expected, outcome
            )),
        }
    } else {
        Ok(())
    }
}

fn normalize_yaml_string(value: &serde_yaml::Value) -> Option<String> {
    if let Some(s) = value.as_str() {
        return Some(s.to_string());
    }
    serde_yaml::to_string(value).ok().map(|mut s| {
        if s.ends_with('\n') {
            s.pop();
            if s.ends_with('\r') {
                s.pop();
            }
        }
        s
    })
}

fn validate_file_content(
    expected: &serde_yaml::Value,
    resp: &ReadTextFileResponse,
) -> Result<(), String> {
    let Some(expected_str) = normalize_yaml_string(expected) else {
        return Ok(());
    };
    if resp.content.trim_end_matches('\n') == expected_str.trim_end_matches('\n') {
        Ok(())
    } else {
        Err(format!(
            "expected file content {:?} but received {:?}",
            expected_str, resp.content
        ))
    }
}

impl ScenarioAgent {
    /// Replay side-effectful requests for a specific session.
    ///
    /// This method sends ACP requests for file reads, file writes, and permissions
    /// to the client (REST server), enabling the client to perform actual filesystem
    /// operations and emit corresponding events.
    ///
    /// Returns JoinHandles for any pending terminal streaming tasks.
    /// The caller should await these handles before returning from the prompt handler
    /// to ensure terminal output is captured and sent before the agent exits.
    async fn replay_side_effects_for_session(
        &self,
        session_id: &str,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let transcript = match self.get_transcript(Some(session_id)).await {
            Some(t) => t,
            None => return Vec::new(),
        };

        let conn = { self.client_conn.lock().await.clone() };
        let Some(conn) = conn else {
            return Vec::new();
        };

        let session_id_arc = SessionId(Arc::from(session_id));

        // Permissions
        for (idx, req) in transcript.permission_requests.iter().enumerate() {
            let options = req
                .options
                .clone()
                .unwrap_or_default()
                .into_iter()
                .map(|opt| PermissionOption {
                    id: PermissionOptionId(Arc::from(opt.id)),
                    name: opt.label,
                    kind: map_permission_option_kind(&opt.kind),
                    meta: None,
                })
                .collect();

            let (tool_call_id, tool_call_fields) =
                tool_call_update_from_yaml(req.tool_call.as_ref(), idx);

            match conn
                .request_permission(RequestPermissionRequest {
                    session_id: session_id_arc.clone(),
                    tool_call: ToolCallUpdate {
                        id: tool_call_id,
                        fields: tool_call_fields,
                        meta: req.tool_call.as_ref().map(yaml_to_json),
                    },
                    options,
                    meta: None,
                })
                .await
            {
                Ok(resp) => {
                    if let Err(err) = validate_permission_response(req, &resp) {
                        tracing::warn!(?err, "permission response validation failed");
                    }
                }
                Err(err) => tracing::warn!(?err, "permission request failed"),
            }
        }

        // File reads
        for reads in &transcript.file_reads {
            for file in &reads.files {
                match conn
                    .read_text_file(ReadTextFileRequest {
                        session_id: session_id_arc.clone(),
                        path: std::path::PathBuf::from(file.path.clone()),
                        line: None,
                        limit: None,
                        meta: file.expected_content.as_ref().map(yaml_to_json),
                    })
                    .await
                {
                    Ok(resp) => {
                        if let Some(expected) = &file.expected_content {
                            if let Err(err) = validate_file_content(expected, &resp) {
                                tracing::warn!(path = %file.path, ?err, "file content mismatch");
                            }
                        }
                    }
                    Err(err) => tracing::warn!(path = %file.path, ?err, "read_text_file failed"),
                }
            }
        }

        // File writes (send write_text_file for agent edits)
        for edit in &transcript.file_writes {
            // Defence in depth. `actions_to_notifications` now refuses to queue a
            // destination-less `writeFile`, but `agentEdits` also feeds this list
            // from a typed `path` that a fixture could still leave empty. An
            // empty path cannot be resolved by the client's `validate_path`, so
            // dispatching it would only produce the silent `warn!` below. Refuse
            // at `error!` instead of sending a request that cannot succeed.
            if edit.path.is_empty() {
                tracing::error!(
                    "refusing a file write with an empty destination path; \
                     the scenario's file-edit entry has no `path`"
                );
                continue;
            }
            // Use content from scenario if available, otherwise generate default content
            let content = edit.content.clone().unwrap_or_else(|| {
                format!(
                    "// mock-agent wrote {} lines (+{}) (-{})\n",
                    edit.path, edit.lines_added, edit.lines_removed
                )
            });
            // Include file edit metadata so ah-acp-bridge can emit SessionEvent::FileEdit
            let meta = serde_json::json!({
                "is_file_edit": true,
                "lines_added": edit.lines_added,
                "lines_removed": edit.lines_removed
            });
            if let Err(err) = conn
                .write_text_file(WriteTextFileRequest {
                    session_id: session_id_arc.clone(),
                    path: std::path::PathBuf::from(edit.path.clone()),
                    content: content.clone(),
                    meta: Some(meta),
                })
                .await
            {
                tracing::warn!(path = %edit.path, ?err, "write_text_file failed");
            }
        }

        // Tool runs (terminal follower command creation + streaming output)
        // Collect JoinHandles for terminal streaming tasks so we can wait for them
        let mut terminal_handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();
        for (idx, run) in transcript.tool_runs.iter().enumerate() {
            if run.tool.tool_name != "runCmd" {
                continue;
            }
            let Some(cmd) = run_cmd_command(&run.tool.args).map(str::to_string) else {
                tracing::error!(
                    tool_call_id = %run.id,
                    "refusing a runCmd with no command; the scenario's runCmd \
                     entry has neither `cmd` nor `command`"
                );
                continue;
            };

            let (command, args, raw_output) = if self.use_show_sandbox_follower {
                let follower = format!("ah show-sandbox-execution \"{}\" --id {}", cmd, run.id);
                (
                    follower.clone(),
                    Vec::new(),
                    Some(serde_json::json!({ "follower": follower })),
                )
            } else {
                ("sh".to_string(), vec!["-c".to_string(), cmd.clone()], None)
            };

            let terminal_id = conn
                .create_terminal(CreateTerminalRequest {
                    command: command.clone(),
                    args: args.clone(),
                    cwd: run
                        .tool
                        .args
                        .get("cwd")
                        .and_then(|v| v.as_str())
                        .map(std::path::PathBuf::from)
                        .or_else(|| transcript.cwd_override.clone()),
                    env: map_env_vars(run.tool.args.get("env")),
                    output_byte_limit: None,
                    session_id: session_id_arc.clone(),
                    meta: None,
                })
                .await
                .map(|resp| resp.terminal_id)
                .map_err(|err| {
                    tracing::warn!(tool_call_id = %run.id, idx, ?err, "create_terminal failed")
                })
                .ok();

            // Start a background poller to stream terminal output into tool updates.
            if let Some(term_id) = terminal_id {
                // Emit initial in-progress update with observability of wrapped follower when used.
                if let Some(raw) = raw_output.clone() {
                    let _ = conn.notify(
                        CLIENT_METHOD_NAMES.session_update,
                        Some(agent_client_protocol_schema::AgentNotification::SessionNotification(
                            SessionNotification {
                                session_id: session_id_arc.clone(),
                                update: SessionUpdate::ToolCallUpdate(
                                    agent_client_protocol_schema::ToolCallUpdate {
                                        id: agent_client_protocol_schema::ToolCallId(Arc::from(run.id.clone())),
                                        fields: agent_client_protocol_schema::ToolCallUpdateFields {
                                            status: Some(agent_client_protocol_schema::ToolCallStatus::InProgress),
                                            raw_output: Some(raw),
                                            ..Default::default()
                                        },
                                        meta: None,
                                    },
                                ),
                                meta: None,
                            },
                        )),
                    );
                }

                // Spawn terminal streaming task in the background.
                // The task will poll terminal/output and send ToolCallUpdate notifications.
                // The handle is collected so the caller can wait for completion.
                let conn = conn.clone();
                let session_id_for_task = session_id_arc.clone();
                let tool_id = run.id.clone();

                tracing::info!(
                    tool_id = %run.id,
                    terminal_id = %term_id.0,
                    "Spawning terminal streaming task for runCmd tool"
                );

                let handle = tokio::task::spawn_local(async move {
                    stream_terminal_output(conn, session_id_for_task, tool_id, term_id).await;
                });
                terminal_handles.push(handle);
            }
        }

        terminal_handles
    }

    /// Replay side-effectful requests like permissions and file reads against the client connection.
    /// This is a legacy method for backwards compatibility - uses the first session's transcript.
    #[allow(dead_code)]
    async fn replay_side_effects(&self) {
        // Get first session's transcript for backwards compatibility
        let transcript = match self.get_transcript(None).await {
            Some(t) => t,
            None => return,
        };
        let session_id = transcript.session_id.0.to_string();
        self.replay_side_effects_for_session(&session_id).await;
    }
}

/// Poll terminal/output and forward content as ToolCallUpdate content/status.
async fn stream_terminal_output(
    conn: Arc<AgentSideConnection>,
    session_id: SessionId,
    tool_id: String,
    terminal_id: TerminalId,
) {
    let started_at = Instant::now();
    let mut delivered_output = String::new();
    loop {
        match conn
            .terminal_output(TerminalOutputRequest {
                session_id: session_id.clone(),
                terminal_id: terminal_id.clone(),
                meta: None,
            })
            .await
        {
            Ok(resp) => {
                if let Some(output_delta) =
                    take_terminal_output_delta(&mut delivered_output, &resp.output)
                {
                    let notification =
                        agent_client_protocol_schema::AgentNotification::SessionNotification(
                            SessionNotification {
                                session_id: session_id.clone(),
                                update: SessionUpdate::ToolCallUpdate(
                                    agent_client_protocol_schema::ToolCallUpdate {
                                        id: agent_client_protocol_schema::ToolCallId(Arc::from(
                                            tool_id.clone(),
                                        )),
                                        fields:
                                            agent_client_protocol_schema::ToolCallUpdateFields {
                                                content: Some(vec![ToolCallContent::Content {
                                                    content: ContentBlock::Text(TextContent {
                                                        annotations: None,
                                                        text: output_delta.clone(),
                                                        meta: None,
                                                    }),
                                                }]),
                                                ..Default::default()
                                            },
                                        meta: None,
                                    },
                                ),
                                meta: None,
                            },
                        );
                    tracing::info!(
                        tool_id = %tool_id,
                        output_len = output_delta.len(),
                        notification_json = ?serde_json::to_string(&notification),
                        "stream_terminal_output: sending ToolCallUpdate with output"
                    );
                    let _ = conn.notify(CLIENT_METHOD_NAMES.session_update, Some(notification));
                }

                if let Some(status) = resp.exit_status {
                    let stop_status = if status.exit_code.unwrap_or(0) == 0 {
                        ToolCallStatus::Completed
                    } else {
                        ToolCallStatus::Failed
                    };
                    tracing::info!(
                        tool_id = %tool_id,
                        exit_code = ?status.exit_code,
                        stop_status = ?stop_status,
                        "stream_terminal_output: terminal completed, sending final ToolCallUpdate"
                    );
                    let _ = conn.notify(
                        CLIENT_METHOD_NAMES.session_update,
                        Some(
                            agent_client_protocol_schema::AgentNotification::SessionNotification(
                                SessionNotification {
                                    session_id: session_id.clone(),
                                    update: SessionUpdate::ToolCallUpdate(
                                        agent_client_protocol_schema::ToolCallUpdate {
                                            id: agent_client_protocol_schema::ToolCallId(
                                                Arc::from(tool_id.clone()),
                                            ),
                                            fields:
                                                agent_client_protocol_schema::ToolCallUpdateFields {
                                                    status: Some(stop_status),
                                                    ..Default::default()
                                                },
                                            meta: None,
                                        },
                                    ),
                                    meta: None,
                                },
                            ),
                        ),
                    );
                    break;
                }
            }
            Err(err) => {
                tracing::warn!(?err, %tool_id, "terminal_output failed");
                break;
            }
        }
        // Terminal tool calls are real ACP requests. Keep this above the
        // longest delayed-feedback gate so slow editor startup under suite load
        // cannot make the mock agent continue before the command completes.
        if started_at.elapsed() >= TERMINAL_OUTPUT_POLL_TIMEOUT {
            tracing::warn!(
                %tool_id,
                timeout_ms = TERMINAL_OUTPUT_POLL_TIMEOUT.as_millis(),
                "terminal_output polling timed out"
            );
            // Send a timeout notification so test harness can detect the failure
            let _ = conn.notify(
                CLIENT_METHOD_NAMES.session_update,
                Some(
                    agent_client_protocol_schema::AgentNotification::SessionNotification(
                        SessionNotification {
                            session_id: session_id.clone(),
                            update: SessionUpdate::ToolCallUpdate(
                                agent_client_protocol_schema::ToolCallUpdate {
                                    id: agent_client_protocol_schema::ToolCallId(Arc::from(
                                        tool_id.clone(),
                                    )),
                                    fields: agent_client_protocol_schema::ToolCallUpdateFields {
                                        status: Some(ToolCallStatus::Failed),
                                        content: Some(vec![ToolCallContent::Content {
                                            content: ContentBlock::Text(TextContent {
                                                annotations: None,
                                                text: format!(
                                                    "Terminal output polling timed out after {} seconds",
                                                    TERMINAL_OUTPUT_POLL_TIMEOUT.as_secs()
                                                ),
                                                meta: None,
                                            }),
                                        }]),
                                        ..Default::default()
                                    },
                                    meta: None,
                                },
                            ),
                            meta: None,
                        },
                    ),
                ),
            );
            break;
        }
        tokio::time::sleep(TERMINAL_OUTPUT_POLL_INTERVAL).await;
    }
    // Note: We intentionally don't call wait_for_terminal_exit here because:
    // 1. The polling loop above already handles terminal completion detection
    // 2. wait_for_terminal_exit would block indefinitely if the terminal never completes
    // 3. The bounded timeout above ensures we don't wait forever.
}

/// Return only bytes appended since the prior `terminal/output` poll.
///
/// ACP terminal output is an accumulated snapshot, not a stream chunk. If the
/// recorder's bounded buffer rolls over or resets, the new snapshot no longer
/// starts with the previous value; in that case forward it once in full rather
/// than silently losing output.
fn take_terminal_output_delta(previous: &mut String, current: &str) -> Option<String> {
    if current == previous {
        return None;
    }

    let delta = current.strip_prefix(previous.as_str()).unwrap_or(current).to_owned();
    previous.clear();
    previous.push_str(current);
    (!delta.is_empty()).then_some(delta)
}

/// Classify a `SessionUpdate` into a short event-kind tag plus an optional
/// `tool_execution_id`. Used by the `ah_timing` instrumentation in
/// `stream_notifications` so the cross-layer analyzer can correlate the
/// same logical event across stages (mock-agent → ACP → REST → SSE).
///
/// The mapping intentionally mirrors the public `SessionEvent` variant
/// names used downstream so the analyzer can pair events by `event_kind`
/// when no `tool_execution_id` is present.
fn classify_session_update(update: &SessionUpdate) -> (&'static str, Option<String>) {
    match update {
        SessionUpdate::UserMessageChunk { .. } => ("user_input", None),
        SessionUpdate::AgentMessageChunk { .. } => ("assistant", None),
        SessionUpdate::AgentThoughtChunk { .. } => ("thought", None),
        SessionUpdate::ToolCall(tc) => ("tool_use", Some(tc.id.0.to_string())),
        SessionUpdate::ToolCallUpdate(tc) => ("tool_use_update", Some(tc.id.0.to_string())),
        SessionUpdate::Plan(_) => ("plan", None),
        SessionUpdate::AvailableCommandsUpdate { .. } => ("available_commands", None),
        SessionUpdate::CurrentModeUpdate { .. } => ("mode", None),
        // The catch-all keeps the function compiling against future ACP
        // schema additions without forcing every consumer to update.
        _ => ("other", None),
    }
}

/// Return the live-notification prefix that must be published before real
/// terminal requests may run.
///
/// A scenario can declare multiple `runCmd` tools before executing their real
/// side effects. Keeping the prefix through the last matching `ToolCall`
/// preserves all preceding scenario notifications while guaranteeing that no
/// follower `ToolCallUpdate` can overtake its declaration.
fn terminal_declaration_prefix_len(
    live: &[SessionNotification],
    tool_runs: &[ToolReplay],
) -> usize {
    live.iter()
        .rposition(|notification| match &notification.update {
            SessionUpdate::ToolCall(call) => {
                tool_runs.iter().any(|run| run.id == call.id.0.as_ref())
            }
            _ => false,
        })
        .map_or(0, |index| index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_log(test_name: &str) -> std::path::PathBuf {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/mock-agent");
        std::fs::create_dir_all(&log_dir).expect("create mock-agent test log directory");
        log_dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()))
    }

    #[test]
    fn terminal_poll_timeout_covers_delayed_feedback_gate_budget() {
        assert!(
            TERMINAL_OUTPUT_POLL_TIMEOUT >= Duration::from_secs(30),
            "real runCmd polling must outlive delayed feedback gates plus editor startup jitter"
        );
        assert!(
            TERMINAL_OUTPUT_POLL_INTERVAL <= Duration::from_millis(100),
            "terminal output polling should remain responsive enough for live tool output"
        );
    }

    #[test]
    fn run_cmd_command_accepts_cmd_and_command_spellings() {
        let args = |pairs: &[(&str, &str)]| -> HashMap<String, serde_yaml::Value> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), serde_yaml::Value::from(*v)))
                .collect()
        };
        assert_eq!(run_cmd_command(&args(&[("cmd", "echo a")])), Some("echo a"));
        assert_eq!(
            run_cmd_command(&args(&[("command", "echo b")])),
            Some("echo b"),
            "`command:` is the spelling most runCmd fixtures use"
        );
        assert_eq!(
            run_cmd_command(&args(&[("cmd", "echo a"), ("command", "echo b")])),
            Some("echo a"),
            "the spec's `cmd` wins when both are present"
        );
        assert_eq!(run_cmd_command(&args(&[("description", "x")])), None);
        assert_eq!(run_cmd_command(&args(&[("command", "  ")])), None);
    }

    #[test]
    fn terminal_output_polling_only_forwards_new_suffix() {
        let log_path = unique_test_log("terminal-output-delta");
        let mut previous = String::new();
        let first = take_terminal_output_delta(&mut previous, "gate pending\n");
        let unchanged = take_terminal_output_delta(&mut previous, "gate pending\n");
        let appended = take_terminal_output_delta(&mut previous, "gate pending\ngate answered\n");
        let rolled = take_terminal_output_delta(&mut previous, "buffer rolled\n");

        std::fs::write(
            &log_path,
            format!(
                "first={first:?}\nunchanged={unchanged:?}\nappended={appended:?}\nrolled={rolled:?}\n"
            ),
        )
        .unwrap_or_else(|error| panic!("write test log {}: {error}", log_path.display()));
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        let hint = format!("{} ({log_size} bytes)", log_path.display());

        assert_eq!(first.as_deref(), Some("gate pending\n"), "log={hint}");
        assert_eq!(
            unchanged, None,
            "unchanged accumulated output must not repeat; log={hint}"
        );
        assert_eq!(appended.as_deref(), Some("gate answered\n"), "log={hint}");
        assert_eq!(
            rolled.as_deref(),
            Some("buffer rolled\n"),
            "a rolled-over accumulator must remain observable; log={hint}"
        );
    }

    #[test]
    fn terminal_declarations_precede_real_side_effects() {
        let log_path = unique_test_log("terminal-declaration-order");
        let session_id = SessionId(Arc::from("order-test"));
        let tool_id = agent_client_protocol_schema::ToolCallId(Arc::from("terminal-1"));
        let tool_call = SessionNotification {
            session_id: session_id.clone(),
            update: SessionUpdate::ToolCall(ToolCall {
                id: tool_id,
                title: "runCmd".to_string(),
                kind: ToolKind::Execute,
                status: ToolCallStatus::InProgress,
                content: Vec::new(),
                locations: Vec::new(),
                raw_input: Some(serde_json::json!({ "command": "ls" })),
                raw_output: None,
                meta: None,
            }),
            meta: None,
        };
        let assistant = SessionNotification {
            session_id,
            update: SessionUpdate::AgentMessageChunk {
                content: ContentBlock::Text(TextContent {
                    annotations: None,
                    text: "done".to_string(),
                    meta: None,
                }),
            },
            meta: None,
        };
        let tool_runs = vec![ToolReplay {
            id: "terminal-1".to_string(),
            tool: ToolUseData {
                tool_name: "runCmd".to_string(),
                args: serde_yaml::from_str("command: ls").expect("parse tool args"),
                tool_call_id: Some("terminal-1".to_string()),
                progress: None,
                result: None,
                status: None,
                tool_execution: None,
                meta: None,
                verbatim: false,
                capture: None,
            },
        }];
        let live = vec![tool_call, assistant];

        let prefix_len = terminal_declaration_prefix_len(&live, &tool_runs);
        std::fs::write(
            &log_path,
            format!("prefix_len={prefix_len}\nnotifications={}\n", live.len()),
        )
        .unwrap_or_else(|error| panic!("write test log {}: {error}", log_path.display()));
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert_eq!(
            prefix_len,
            1,
            "only the ToolCall declaration belongs before terminal execution; log={} ({log_size} bytes)",
            log_path.display()
        );
        assert!(
            matches!(
                live[prefix_len].update,
                SessionUpdate::AgentMessageChunk { .. }
            ),
            "assistant output must remain after terminal execution; log={} ({log_size} bytes)",
            log_path.display()
        );
    }

    /// Build one scheduled `agentToolUse` from the YAML an `args:` mapping
    /// would hold, scripting `status: ok` and a `result` so the tests below
    /// prove the refusal survives a fixture that claims success.
    fn scheduled_write_file(args_yaml: &str) -> ScheduledAcpAction {
        ScheduledAcpAction {
            at_ms: 0,
            action: AcpAction::UpdateToolUse {
                tool: ToolUseData {
                    tool_name: "writeFile".to_string(),
                    args: serde_yaml::from_str(args_yaml).expect("parse writeFile args"),
                    tool_call_id: Some("wf-1".to_string()),
                    progress: None,
                    result: Some(serde_yaml::Value::String("File created".to_string())),
                    status: Some("ok".to_string()),
                    tool_execution: None,
                    meta: None,
                    verbatim: false,
                    capture: None,
                },
            },
            meta: None,
        }
    }

    /// The canonical spelling and the accepted aliases must reach the same
    /// queued write.
    ///
    /// This is the positive control for
    /// `a_write_file_without_a_destination_is_refused_and_reported_failed`
    /// below: without it, that test would also pass if `writeFile` handling
    /// were dead altogether and nothing were ever queued. See
    /// `issues/2026-10-31-writefile-fixtures-name-file-path-and-the-m4-artifact-assertion-is-conditional.org`.
    #[test]
    fn write_file_accepts_both_the_canonical_keys_and_their_aliases() {
        let session_id = SessionId(Arc::from("write-keys"));

        for (label, args_yaml) in [
            ("canonical", "path: out.txt\ncontent: hello"),
            ("aliases", "file_path: out.txt\ntext: hello"),
            ("mixed", "file_path: out.txt\ncontent: hello"),
        ] {
            let result = actions_to_notifications(&session_id, &[scheduled_write_file(args_yaml)]);

            assert_eq!(
                result.file_writes.len(),
                1,
                "{label}: one writeFile must queue exactly one write, got {:?}",
                result.file_writes
            );
            assert_eq!(
                result.file_writes[0].path, "out.txt",
                "{label}: the destination must be read from either spelling"
            );
            assert_eq!(
                result.file_writes[0].content.as_deref(),
                Some("hello"),
                "{label}: the content must be read from either spelling; reading \
                 neither is how a fixture's write landed with mock-agent's \
                 generated placeholder instead of the scripted text"
            );
        }
    }

    /// A `writeFile` with no usable destination must not be dispatched, and
    /// must be reported to the session as a FAILED tool call.
    ///
    /// Both halves matter, and the previous behaviour had neither: the write
    /// was queued with an empty path, failed inside the ACP client, was only
    /// `warn!`-logged, and left the event stream and the session status both
    /// claiming success. That is exactly how 13 mis-keyed fixtures went
    /// unnoticed.
    ///
    /// The ordering assertion is the subtle half. The scenario here scripts
    /// `status: ok` and a `result`, which the tool-use arm emits as a
    /// `Completed` `ToolCallUpdate`. The refusal is pushed AFTER those, so a
    /// client that applies updates in order ends on `Failed`. If the refusal
    /// were pushed earlier, a fixture claiming success would overwrite it and
    /// the defect would be silent again.
    #[test]
    fn a_write_file_without_a_destination_is_refused_and_reported_failed() {
        let session_id = SessionId(Arc::from("write-no-dest"));

        // `destination` is not a key `writeFile` knows; an empty `path` and a
        // non-string `path` are the other two ways a fixture reaches this arm.
        for args_yaml in [
            "destination: out.txt\ncontent: hello",
            "path: ''\ncontent: hello",
            "path: 12345\ncontent: hello",
        ] {
            let result = actions_to_notifications(&session_id, &[scheduled_write_file(args_yaml)]);

            assert!(
                result.file_writes.is_empty(),
                "args {args_yaml:?}: no write may be queued without a destination, \
                 got {:?}",
                result.file_writes
            );
            assert!(
                result.tool_runs.is_empty(),
                "args {args_yaml:?}: a writeFile must never be rerouted to terminal \
                 execution, got {:?}",
                result.tool_runs.iter().map(|run| &run.tool.tool_name).collect::<Vec<_>>()
            );

            let statuses: Vec<Option<ToolCallStatus>> = result
                .notifications
                .iter()
                .filter_map(|notification| match &notification.update {
                    SessionUpdate::ToolCallUpdate(update) => Some(update.fields.status),
                    _ => None,
                })
                .collect();

            assert_eq!(
                statuses.last().copied().flatten(),
                Some(ToolCallStatus::Failed),
                "args {args_yaml:?}: the LAST ToolCallUpdate must be Failed so the \
                 fixture's scripted `status: ok` cannot overwrite the refusal; \
                 the sequence was {statuses:?}"
            );
            assert!(
                statuses.contains(&Some(ToolCallStatus::Completed)),
                "args {args_yaml:?}: this fixture scripts `status: ok`, so a \
                 Completed update must precede the refusal — otherwise this test \
                 is not exercising the overwrite it exists to rule out; the \
                 sequence was {statuses:?}"
            );
        }
    }
}
