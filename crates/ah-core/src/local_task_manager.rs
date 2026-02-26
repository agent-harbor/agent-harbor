// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local Task Manager - Direct Task Execution
//!
//! This module provides the LocalTaskManager implementation that executes tasks
//! directly on the local machine without snapshot caching. It's designed for
//! local development and testing scenarios where users want immediate agent execution.
//!
//! Tasks are executed through the configured multiplexer (tmux, kitty, etc.) to provide
//! proper terminal window management and session isolation.

use crate::db::DatabaseManager;
use crate::task_manager::{
    PlanEntry, PlanEntryStatus, SaveDraftResult, SessionEvent, TaskLaunchParams, TaskLaunchResult,
    TaskManager,
};
use crate::task_manager_ipc::{BoxedIpcStream, IpcListener as TaskManagerListener};
use crate::task_manager_wire::{TaskManagerMessage, task_manager_socket_path};
use ah_domain_types::{
    AgentChoice, LogLevel, TaskExecution, TaskInfo, TaskState, ToolStatus, WorkspacePrepareOutput,
};
use ah_local_db::models::DraftRecord;
use ah_local_db::{CreateTaskParams, SessionRecord, TaskId, UpdateTaskParams};
use ah_mux_core::Multiplexer;
use ah_tui_multiplexer::{AwMultiplexer, LayoutConfig};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex as TokioMutex, broadcast, mpsc};

/// Generic Local task manager implementation that executes tasks through a multiplexer
///
/// This implementation runs agents directly from the current filesystem state,
/// without the snapshot caching complexity used by the server. Tasks are executed
/// through the configured multiplexer (tmux, kitty, etc.) to provide proper terminal
/// window management and session isolation.
pub struct GenericLocalTaskManager<M: Multiplexer + Send + Sync + 'static> {
    agent_executor: std::sync::Arc<crate::AgentExecutor>,
    db_manager: DatabaseManager,
    multiplexer: AwMultiplexer<M>,
    /// Single shared socket listener for all recording tasks
    shared_listener: Arc<TokioMutex<Option<TaskManagerListener>>>,
    /// Broadcast channels for distributing events to task subscribers
    event_senders: Arc<Mutex<HashMap<String, broadcast::Sender<SessionEvent>>>>,
    /// Channels for sending control/input messages back to recorders
    recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
    /// Flag to track if the accept loop is running
    accept_loop_running: Arc<Mutex<bool>>,
    /// Handle to the accept loop task
    accept_loop_handle: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl<M> GenericLocalTaskManager<M>
where
    M: Multiplexer + Send + Sync + 'static,
{
    /// Update the MCP config path for the agent executor
    pub fn set_mcp_config_path(&self, mcp_config_path: Option<String>) {
        self.agent_executor.set_mcp_config_path(mcp_config_path);
    }

    /// Create a new generic local task manager with the specified multiplexer
    pub async fn new(config: crate::AgentExecutionConfig, multiplexer: M) -> anyhow::Result<Self> {
        let agent_executor = std::sync::Arc::new(crate::AgentExecutor::new(config));
        let db_manager = DatabaseManager::new().await?;
        let multiplexer = AwMultiplexer::new(multiplexer);
        let shared_listener = Arc::new(TokioMutex::new(None));
        let event_senders = Arc::new(Mutex::new(HashMap::new()));
        let recorder_senders = Arc::new(Mutex::new(HashMap::new()));
        let accept_loop_running = Arc::new(Mutex::new(false));
        let accept_loop_handle = Arc::new(Mutex::new(None));
        Ok(Self {
            agent_executor,
            db_manager,
            multiplexer,
            shared_listener,
            event_senders,
            recorder_senders,
            accept_loop_running,
            accept_loop_handle,
        })
    }

    /// Get a clone of the database manager
    pub fn db_manager(&self) -> DatabaseManager {
        self.db_manager.clone()
    }

    /// Ensure the shared listener is created and the accept loop is running
    async fn ensure_shared_listener(&self) -> anyhow::Result<()> {
        {
            let mut accept_loop_running = self.accept_loop_running.lock().unwrap();
            if *accept_loop_running {
                // Already running, nothing to do
                return Ok(());
            }
            // Reserve startup so concurrent callers don't race listener creation.
            *accept_loop_running = true;
        }

        let socket_path = task_manager_socket_path();
        tracing::debug!(
            "Creating task manager socket listener: {}",
            socket_path.display()
        );

        #[cfg(unix)]
        {
            // Clean up any stale socket file.
            let _ = std::fs::remove_file(&socket_path);
        }

        let listener = TaskManagerListener::bind(&socket_path).map_err(|e| {
            let mut accept_loop_running = self.accept_loop_running.lock().unwrap();
            *accept_loop_running = false;
            anyhow::anyhow!(
                "Failed to bind task manager socket {}: {}",
                socket_path.display(),
                e
            )
        })?;

        // Store the listener
        {
            let mut shared_listener = self.shared_listener.lock().await;
            *shared_listener = Some(listener);
        }

        // Clone the necessary Arcs for the accept loop
        let shared_listener = Arc::clone(&self.shared_listener);
        let event_senders = Arc::clone(&self.event_senders);
        let recorder_senders = Arc::clone(&self.recorder_senders);
        let accept_loop_running = Arc::clone(&self.accept_loop_running);
        let db_manager = self.db_manager.clone();

        // Start the accept loop
        let handle = tokio::spawn(async move {
            Self::run_accept_loop(
                shared_listener,
                event_senders,
                recorder_senders,
                accept_loop_running,
                db_manager,
            )
            .await;
        });

        // Store the handle
        {
            let mut accept_loop_handle = self.accept_loop_handle.lock().unwrap();
            *accept_loop_handle = Some(handle);
        }

        Ok(())
    }

    /// Run the accept loop that handles all incoming recorder connections
    async fn run_accept_loop(
        shared_listener: Arc<TokioMutex<Option<TaskManagerListener>>>,
        event_senders: Arc<Mutex<HashMap<String, broadcast::Sender<SessionEvent>>>>,
        recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
        accept_loop_running: Arc<Mutex<bool>>,
        db_manager: DatabaseManager,
    ) {
        // Take ownership of the listener to avoid holding mutex across await.
        // This is safe because only this task needs to accept connections.
        let listener = {
            let mut guard = shared_listener.lock().await;
            guard.take()
        };

        let Some(mut listener) = listener else {
            tracing::error!("Shared listener is None at accept loop start");
            return;
        };

        // Accept connections and spawn handlers concurrently to support multiple
        // simultaneous connections (e.g., one for recording, one for control)
        while *accept_loop_running.lock().unwrap() {
            // Use select with a timeout to allow periodic checking of accept_loop_running
            let accept_result =
                tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept())
                    .await;

            match accept_result {
                Ok(Ok(stream)) => {
                    tracing::debug!("Accepted recorder connection");

                    // Clone the event_senders for the connection handler
                    let event_senders = Arc::clone(&event_senders);
                    let recorder_senders = Arc::clone(&recorder_senders);
                    let db_manager = db_manager.clone();

                    // Handle this connection concurrently by spawning a new task
                    tokio::spawn(Self::handle_recorder_connection(
                        stream,
                        event_senders,
                        recorder_senders,
                        db_manager,
                    ));
                }
                Ok(Err(e)) => {
                    tracing::warn!("Failed to accept connection: {}", e);
                    // Continue the loop unless it's a permanent error
                    if e.kind() == std::io::ErrorKind::NotConnected {
                        break;
                    }
                    // Add a small delay to prevent busy looping on errors
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                Err(_timeout) => {
                    // Timeout elapsed, loop back to check accept_loop_running
                    continue;
                }
            }

            // Check if we should still be running after each connection
            if !*accept_loop_running.lock().unwrap() {
                break;
            }
        }

        tracing::debug!("Accept loop ended");
    }

    /// Inject raw bytes into the running recorder PTY for the given session, if connected.
    pub async fn inject_input(&self, task_id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        let sender = {
            let guard = self.recorder_senders.lock().unwrap();
            guard.get(task_id).cloned()
        };

        if let Some(tx) = sender {
            tx.send(TaskManagerMessage::InjectInput(bytes.to_vec()))
                .map_err(|e| anyhow::anyhow!("failed to queue inject message: {}", e))?;
        } else {
            tracing::warn!(
                "No recorder connection available for task {}; cannot inject input",
                task_id
            );
        }
        Ok(())
    }

    /// Handle a single recorder connection
    async fn handle_recorder_connection(
        mut stream: BoxedIpcStream,
        event_senders: Arc<Mutex<HashMap<String, broadcast::Sender<SessionEvent>>>>,
        recorder_senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<TaskManagerMessage>>>>,
        db_manager: DatabaseManager,
    ) {
        // First, read the session ID (length-prefixed)
        let session_id = match Self::read_session_id(&mut stream).await {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!("Failed to read session ID from recorder: {}", e);
                return;
            }
        };

        tracing::debug!("Recorder connected for session: {}", session_id);

        // Split stream for bidirectional use
        let (mut reader, mut writer) = tokio::io::split(stream);

        // Register a sender for control messages back to this recorder
        let (tx, mut rx) = mpsc::unbounded_channel::<TaskManagerMessage>();
        {
            let mut senders = recorder_senders.lock().unwrap();
            if let Some(_old) = senders.insert(session_id.clone(), tx) {
                tracing::debug!(
                    "Replacing existing recorder sender for session {} (multiple connections)",
                    session_id
                );
            }
        }

        // Writer task
        let writer_session = session_id.clone();
        let writer_senders = Arc::clone(&recorder_senders);
        let writer_handle = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if let Err(e) = msg.write_to(&mut writer).await {
                    tracing::warn!(
                        "Failed to write message to recorder {}: {}",
                        writer_session,
                        e
                    );
                    break;
                }
            }
            let mut guard = writer_senders.lock().unwrap();
            guard.remove(&writer_session);
        });

        // Get the broadcast sender for this session
        let sender = {
            let event_senders_guard = event_senders.lock().unwrap();
            event_senders_guard.get(&session_id).cloned()
        };

        if sender.is_none() {
            tracing::warn!("No broadcast sender found for session: {}", session_id);
            return;
        }

        let sender = sender.unwrap();

        // Now read events from the stream and broadcast them
        loop {
            let mut len_buf = [0u8; 4];
            if let Err(e) = reader.read_exact(&mut len_buf).await {
                tracing::debug!("Socket read error for session {}: {}", session_id, e);
                break;
            }
            let len = u32::from_le_bytes(len_buf) as usize;
            let mut buf = vec![0u8; len];
            if let Err(e) = reader.read_exact(&mut buf).await {
                tracing::warn!(
                    "Failed to read event data from socket for session {}: {}",
                    session_id,
                    e
                );
                break;
            }

            // First try the new envelope format, fall back to legacy SessionEvent
            match <TaskManagerMessage as ssz::Decode>::from_ssz_bytes(&buf) {
                Ok(TaskManagerMessage::SessionEvent(session_event)) => {
                    // Create a readable version of the session event for logging
                    let event_description = match &session_event {
                        ah_rest_api_contract::types::SessionEvent::Error(e) => {
                            format!("Error({})", String::from_utf8_lossy(&e.message))
                        }
                        ah_rest_api_contract::types::SessionEvent::Status(s) => {
                            format!("Status({:?})", s.status)
                        }
                        ah_rest_api_contract::types::SessionEvent::FileEdit(_) => {
                            "FileEdit".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::FileRead(_) => {
                            "FileRead".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ToolUse(_) => {
                            "ToolUse".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::ToolResult(_) => {
                            "ToolResult".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::Log(_) => "Log".to_string(),
                        ah_rest_api_contract::types::SessionEvent::Thought(_) => {
                            "Thought".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::Diff(_) => "Diff".to_string(),
                        ah_rest_api_contract::types::SessionEvent::UserInput(_) => {
                            "UserInput".to_string()
                        }
                        ah_rest_api_contract::types::SessionEvent::Plan(_) => "Plan".to_string(),
                        ah_rest_api_contract::types::SessionEvent::TurnComplete(_) => {
                            "TurnComplete".to_string()
                        }
                    };
                    tracing::trace!(
                        "Received session event from recorder for session {}: {}",
                        session_id,
                        event_description
                    );

                    // Check if this is a terminal status event and update the database
                    if let ah_rest_api_contract::types::SessionEvent::Status(status_event) =
                        &session_event
                    {
                        use ah_rest_api_contract::types::SessionStatus;

                        // Map SessionStatus to database status string
                        let status_str = match &status_event.status {
                            SessionStatus::Queued => "queued",
                            SessionStatus::Provisioning => "provisioning",
                            SessionStatus::Running => "running",
                            SessionStatus::Pausing => "pausing",
                            SessionStatus::Paused => "paused",
                            SessionStatus::Resuming => "resuming",
                            SessionStatus::Stopping => "stopping",
                            SessionStatus::Stopped => "stopped",
                            SessionStatus::Completed => "completed",
                            SessionStatus::Failed => "failed",
                            SessionStatus::Cancelled => "cancelled",
                        };

                        // Determine if this is a terminal status
                        let is_terminal = matches!(
                            &status_event.status,
                            SessionStatus::Completed
                                | SessionStatus::Failed
                                | SessionStatus::Cancelled
                                | SessionStatus::Stopped
                        );

                        let ended_at = if is_terminal {
                            Some(chrono::Utc::now().to_rfc3339())
                        } else {
                            None
                        };

                        // Update session status in database
                        if let Err(e) = db_manager
                            .update_session_status(&session_id, status_str, ended_at.as_deref())
                            .await
                        {
                            tracing::warn!(
                                "Failed to update session {} status to {}: {}",
                                session_id,
                                status_str,
                                e
                            );
                        } else {
                            tracing::debug!(
                                "Updated session {} status to {} in database",
                                session_id,
                                status_str
                            );
                        }

                        // If terminal, check if all sibling sessions are done and update parent task
                        if is_terminal {
                            Self::maybe_finalize_parent_task(&db_manager, &session_id).await;
                        }
                    }

                    if let Some(task_event) = convert_api_session_event(session_event) {
                        let _ = sender.send(task_event);
                    }
                }
                Ok(TaskManagerMessage::InjectInput(_)) => {
                    tracing::warn!(
                        "Unexpected InjectInput from recorder for session {}",
                        session_id
                    );
                }
                Ok(TaskManagerMessage::PtyData(_)) => {
                    // follower plumbing not yet wired; ignore PTY bytes
                }
                Ok(TaskManagerMessage::PtyResize(_)) => {
                    // follower plumbing not yet wired; ignore resize
                }
                Ok(TaskManagerMessage::CommandChunk(_)) => {
                    // piped output not handled in local manager yet
                }
                Ok(TaskManagerMessage::PtyExit(_)) => {
                    // Exit notification for followers; local manager doesn't need this
                }
                Ok(TaskManagerMessage::Signal(_)) => {
                    // control path not used in local manager
                }
                Ok(TaskManagerMessage::ExitStatus(_)) => {
                    // exit reporting not handled here
                }
                Err(_) => {
                    match <ah_rest_api_contract::types::SessionEvent as ssz::Decode>::from_ssz_bytes(
                        &buf,
                    ) {
                        Ok(session_event) => {
                            if let Some(task_event) = convert_api_session_event(session_event) {
                                let _ = sender.send(task_event);
                            }
                        }
                        Err(e2) => {
                            tracing::warn!(
                                "Failed to decode message from recorder for session {}: {:?}",
                                session_id,
                                e2
                            );
                            break;
                        }
                    }
                }
            }
        }

        // Ensure sender mapping is cleaned up if writer task hasn't already
        {
            let mut guard = recorder_senders.lock().unwrap();
            guard.remove(&session_id);
        }
        let _ = writer_handle.await;

        tracing::debug!("Recorder connection closed for session: {}", session_id);
    }

    /// Read the session ID from the recorder connection
    async fn read_session_id(stream: &mut BoxedIpcStream) -> anyhow::Result<String> {
        // Read length-prefixed session ID
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).await?;
        let len = u32::from_le_bytes(len_buf) as usize;

        let mut id_buf = vec![0u8; len];
        stream.read_exact(&mut id_buf).await?;

        String::from_utf8(id_buf).map_err(|e| anyhow::anyhow!("Invalid UTF-8 in session ID: {}", e))
    }

    /// Check if all sibling sessions of a task are terminal and update the parent task status.
    ///
    /// This implements the "worst status wins" heuristic:
    /// Failed > Cancelled > Stopped > Completed
    async fn maybe_finalize_parent_task(db_manager: &DatabaseManager, session_id: &str) {
        // First, we need to get the session to find its task_id
        // Since we don't have a direct get_session method, we'll look up by listing sessions
        // with the task_id we derive from the session_id pattern

        // Session IDs follow patterns like:
        // - "task-uuid" (single session)
        // - "task-uuid-0", "task-uuid-1" (multiple sessions)
        // The parent task_id is the base (before any "-<digit>" suffix added by launch_task)

        // Try to extract the parent task_id by removing numeric suffixes
        let parent_task_id = if let Some(last_dash_idx) = session_id.rfind('-') {
            let suffix = &session_id[last_dash_idx + 1..];
            if suffix.chars().all(|c| c.is_ascii_digit()) {
                // This looks like a session suffix (e.g., "-0", "-1")
                // The parent task_id is the part before this suffix
                session_id[..last_dash_idx].to_string()
            } else {
                // No numeric suffix, session_id is the task_id
                session_id.to_string()
            }
        } else {
            session_id.to_string()
        };

        // Get all sessions for this task
        let sessions = match db_manager.get_task_sessions(&TaskId(parent_task_id.clone())).await {
            Ok(sessions) => sessions,
            Err(e) => {
                tracing::warn!(
                    "Failed to get sessions for task {} to check finalization: {}",
                    parent_task_id,
                    e
                );
                return;
            }
        };

        // If no sessions found, the task might not be in the database yet
        if sessions.is_empty() {
            tracing::debug!(
                "No sessions found for task {} in database, skipping finalization check",
                parent_task_id
            );
            return;
        }

        // Check if all sessions are in terminal states
        let terminal_statuses = ["completed", "failed", "cancelled", "stopped"];
        let all_terminal = sessions.iter().all(|s| terminal_statuses.contains(&s.status.as_str()));

        if !all_terminal {
            tracing::debug!(
                "Task {} has non-terminal sessions, skipping finalization",
                parent_task_id
            );
            return;
        }

        // All sessions are terminal - determine the final task status using "worst wins" heuristic
        let final_status = if sessions.iter().any(|s| s.status == "failed") {
            "failed"
        } else if sessions.iter().any(|s| s.status == "cancelled") {
            "cancelled"
        } else if sessions.iter().any(|s| s.status == "stopped") {
            "stopped"
        } else {
            "completed"
        };

        // Update the parent task status
        let update_params = UpdateTaskParams {
            status: Some(final_status.to_string()),
            workspace_path: None,
            repository_id: None,
            branch: None,
            models: None,
        };

        if let Err(e) =
            db_manager.update_task(&TaskId(parent_task_id.clone()), &update_params).await
        {
            tracing::warn!(
                "Failed to update task {} final status to {}: {}",
                parent_task_id,
                final_status,
                e
            );
        } else {
            tracing::info!(
                "Task {} finalized with status '{}' (all {} sessions terminal)",
                parent_task_id,
                final_status,
                sessions.len()
            );
        }
    }
}

#[async_trait]
impl<M> TaskManager for GenericLocalTaskManager<M>
where
    M: Multiplexer + Send + Sync + 'static,
{
    fn set_mcp_config_path(&self, mcp_config_path: Option<String>) {
        self.agent_executor.set_mcp_config_path(mcp_config_path);
    }

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        tracing::info!(
            "Starting task launch for description: {} with {} model(s)",
            params.description(),
            params.models().len()
        );

        // For local mode, we run agents directly from the current filesystem state
        // without snapshot caching. Tasks are executed through the configured multiplexer
        // to provide proper terminal window management and session isolation.

        // Disable recording if configured globally (e.g., when fs-snapshots is set to disable)
        if self.agent_executor.config().recording_disabled {
            // Note: record field is now immutable, we can't modify it
            tracing::info!("Recording disabled by configuration");
        }

        let base_task_id = params.task_id().to_string();

        // Use the repository path from the starting point if available.
        // This allows tasks to be launched in a different repository than where the TUI was started.
        // For FilesystemSnapshot or when no repository is specified, fall back to the process cwd.
        let starting_dir = {
            let repo_path = params.repository();
            let process_cwd =
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));

            if repo_path.is_empty() {
                tracing::debug!(
                    "No repository path in starting point, using process cwd: {}",
                    process_cwd.display()
                );
                process_cwd
            } else {
                let repo_dir = std::path::PathBuf::from(repo_path);
                if repo_dir != process_cwd {
                    tracing::info!(
                        "Task will execute in selected repository '{}' (different from TUI start directory '{}')",
                        repo_dir.display(),
                        process_cwd.display()
                    );
                }
                repo_dir
            }
        };

        tracing::info!(
            "Using base task ID: {}, starting directory: {}",
            base_task_id,
            starting_dir.display()
        );

        // Prepare isolated workspace if not in-place mode
        let (working_dir, workspace_prepare_output) = if *params.working_copy_mode()
            != crate::WorkingCopyMode::InPlace
        {
            tracing::info!("Preparing isolated workspace using ah workspace prepare command");

            // Get the full path to the ah binary
            let ah_path = match crate::agent_executor::ah_full_path() {
                Ok(path) => path,
                Err(e) => {
                    return TaskLaunchResult::Failure {
                        error: format!("Failed to get ah path: {}", e),
                    };
                }
            };

            // Construct the workspace prepare command with --json flag for machine-readable output
            let working_copy_arg = match params.working_copy_mode() {
                crate::WorkingCopyMode::Auto => "auto",
                crate::WorkingCopyMode::CowOverlay => "cow-overlay",
                crate::WorkingCopyMode::Worktree => "worktree",
                crate::WorkingCopyMode::InPlace => "in-place",
            };

            let mut cmd_args = vec![
                ah_path.clone(),
                "agent".to_string(),
                "workspace".to_string(),
                "prepare".to_string(),
                "--json".to_string(),
                "--working-copy".to_string(),
                working_copy_arg.to_string(),
                "--cwd".to_string(),
                starting_dir.to_string_lossy().to_string(),
            ];

            // Add fs-snapshots parameter if specified
            if let Some(fs_snapshots) = params.fs_snapshots() {
                cmd_args.push("--fs-snapshots".to_string());
                cmd_args.push(fs_snapshots.to_string());
            }

            // Add task-id parameter for branch creation
            // This ensures the agent works on an isolated branch from the start
            let task_id = params.task_id();
            if !task_id.is_empty() {
                cmd_args.push("--task-id".to_string());
                cmd_args.push(task_id.to_string());
                tracing::debug!(
                    task_id = %task_id,
                    "Passing task ID for branch creation in prepared workspace"
                );
            }

            // Add base-branch parameter if a branch is specified in the starting point
            // This ensures the task branch is created from the user-selected branch,
            // not whatever branch happens to be checked out in the repository
            let branch = params.branch();
            if !branch.is_empty() {
                cmd_args.push("--base-branch".to_string());
                cmd_args.push(branch.to_string());
                tracing::debug!(
                    base_branch = %branch,
                    "Passing base branch for task branch creation"
                );
            }

            tracing::debug!("Executing workspace prepare command: {:?}", cmd_args);

            // Execute the workspace prepare command and capture output
            let output =
                match std::process::Command::new(&cmd_args[0]).args(&cmd_args[1..]).output() {
                    Ok(output) => output,
                    Err(e) => {
                        return TaskLaunchResult::Failure {
                            error: format!("Failed to execute workspace prepare command: {}", e),
                        };
                    }
                };

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return TaskLaunchResult::Failure {
                    error: format!("Workspace preparation failed: {}", stderr),
                };
            }

            // Parse the JSON output to extract the workspace path
            let stdout = match String::from_utf8(output.stdout.clone()) {
                Ok(s) => s,
                Err(e) => {
                    return TaskLaunchResult::Failure {
                        error: format!("Failed to parse workspace prepare output as UTF-8: {}", e),
                    };
                }
            };

            let workspace_output: WorkspacePrepareOutput = match serde_json::from_str(&stdout) {
                Ok(output) => output,
                Err(e) => {
                    return TaskLaunchResult::Failure {
                        error: format!(
                            "Failed to parse workspace prepare JSON output: {}. Output was: {}",
                            e,
                            stdout.trim()
                        ),
                    };
                }
            };

            tracing::info!(
                "Prepared isolated workspace at: {} (mode: {}, provider: {}{})",
                workspace_output.exec_path.display(),
                workspace_output.working_copy,
                workspace_output.provider,
                workspace_output
                    .task_branch
                    .as_ref()
                    .map(|b| format!(", task_branch: {}", b))
                    .unwrap_or_default()
            );
            let exec_path = workspace_output.exec_path.clone();
            (exec_path, Some(workspace_output))
        } else {
            tracing::info!("Using in-place mode, no workspace isolation");
            (starting_dir.clone(), None)
        };

        // Store the working directory for later use (e.g., copy button in TUI)
        let working_dir_for_task = working_dir.clone();

        // Determine the working copy mode and provider strings for the event
        let (working_copy_str, provider_str) =
            if let Some(ref workspace_out) = workspace_prepare_output {
                // Values captured during workspace preparation
                (
                    workspace_out.working_copy.clone(),
                    workspace_out.provider.clone(),
                )
            } else {
                ("in_place".to_string(), "none".to_string())
            };

        // Persist the task to the database for recovery across TUI restarts.
        // Look up the repository_id from repository_catalog using the repository path.
        // DB errors are warnings, not launch-blocking - in-memory state is the runtime authority.
        let repository_id = {
            let repo_path = params.repository();
            if repo_path.is_empty() {
                None
            } else {
                match self.db_manager.get_repository_catalog_by_path(repo_path).await {
                    Ok(Some(repo)) => Some(repo.id),
                    Ok(None) => {
                        tracing::debug!(
                            "Repository not found in catalog for path: {}, task will have no repository_id",
                            repo_path
                        );
                        None
                    }
                    Err(e) => {
                        tracing::warn!("Failed to lookup repository in catalog: {}", e);
                        None
                    }
                }
            }
        };

        // Serialize models to JSON for persistence
        let models_json = match serde_json::to_string(params.models()) {
            Ok(json) => Some(json),
            Err(e) => {
                tracing::warn!("Failed to serialize models to JSON: {}", e);
                None
            }
        };

        // Create the task record in the database
        let create_task_params = CreateTaskParams {
            id: Some(TaskId(base_task_id.clone())),
            prompt: params.description().to_string(),
            workspace_path: Some(working_dir.to_string_lossy().to_string()),
            repository_id,
            branch: {
                let branch = params.branch();
                if branch.is_empty() {
                    None
                } else {
                    Some(branch.to_string())
                }
            },
            models: models_json,
        };

        if let Err(e) = self.db_manager.create_task(&create_task_params).await {
            // Log warning but don't fail the launch - in-memory state is the runtime authority
            tracing::warn!(
                "Failed to persist task {} to database: {}. Task will still launch but won't survive TUI restart.",
                base_task_id,
                e
            );
        } else {
            tracing::debug!("Persisted task {} to database", base_task_id);
        }

        // Extract working copy mode and snapshot from starting point
        let (_working_copy_mode, snapshot_id) = match params.starting_point() {
            crate::task_manager::StartingPoint::RepositoryBranch { .. } => {
                // For repository branches, use the specified working copy mode
                (*params.working_copy_mode(), None)
            }
            crate::task_manager::StartingPoint::RepositoryCommit { .. } => {
                // For specific commits, we would need to checkout that commit
                // For now, fall back to in-place mode
                tracing::warn!(
                    "RepositoryCommit starting point not fully implemented, using in-place mode"
                );
                (crate::WorkingCopyMode::InPlace, None)
            }
            crate::task_manager::StartingPoint::FilesystemSnapshot { snapshot_id } => {
                // For filesystem snapshots, always use auto mode
                (crate::WorkingCopyMode::Auto, Some(snapshot_id.clone()))
            }
        };

        // Launch a task for each model instance (respecting count)
        let mut launched_task_ids = Vec::new();
        let mut launched_working_dirs = Vec::new();
        let mut errors = Vec::new();
        let mut global_instance_index = 0;

        for (model_index, model) in params.models().iter().enumerate() {
            for instance_index in 0..model.count {
                // Generate unique session ID for this model instance
                let session_id = if params.models().len() == 1 && model.count == 1 {
                    // Single model, single instance - use base task ID
                    base_task_id.clone()
                } else if model.count == 1 {
                    // Single instance per model - use model index
                    format!("{}-{}", base_task_id, model_index)
                } else {
                    // Multiple instances - use global instance index
                    format!("{}-{}", base_task_id, global_instance_index)
                };

                tracing::info!(
                    "Launching task for agent '{:?}' with version '{}' and model '{}' (instance {}/{}) with session ID: {}",
                    model.agent.software,
                    model.agent.version,
                    model.model,
                    instance_index + 1,
                    model.count,
                    session_id
                );

                global_instance_index += 1;

                // For recording, ensure the shared socket listener is set up
                let task_manager_socket_path = if params.record() {
                    let name = task_manager_socket_path().to_string_lossy().to_string();
                    tracing::debug!("Using task manager socket: {}", name);

                    // Ensure the shared listener is created and accept loop is running
                    if let Err(e) = self.ensure_shared_listener().await {
                        errors.push(format!(
                            "Failed to setup shared listener for {}: {}",
                            session_id, e
                        ));
                        continue;
                    }

                    // Create broadcast channel for this task's events
                    {
                        let mut event_senders = self.event_senders.lock().unwrap();
                        let (tx, _rx) = broadcast::channel(100); // Buffer size of 100 events
                        event_senders.insert(session_id.clone(), tx);
                    }

                    Some(name)
                } else {
                    None
                };

                // Get the agent command line from the executor with advanced options
                let agent_cmd_args = match self.agent_executor.get_agent_command_with_options(
                    &params,
                    model,
                    &session_id,
                    Some(&working_dir),
                    snapshot_id.clone(),
                    task_manager_socket_path.as_deref(),
                    None,
                ) {
                    Ok(cmd) => cmd,
                    Err(e) => {
                        tracing::error!(
                            "Failed to generate agent command for {}: {}",
                            session_id,
                            e
                        );
                        // Clean up broadcast channel if it was created
                        if params.record() {
                            let mut event_senders = self.event_senders.lock().unwrap();
                            event_senders.remove(&session_id);
                        }
                        errors.push(format!(
                            "Failed to generate agent command for {}: {}",
                            session_id, e
                        ));
                        continue;
                    }
                };

                let agent_cmd_inner = agent_cmd_args
                    .iter()
                    .map(|arg| crate::agent_executor::AgentExecutor::shell_escape(arg))
                    .collect::<Vec<_>>()
                    .join(" ");

                tracing::info!(
                    "Generated agent command for {}: {}",
                    session_id,
                    agent_cmd_inner
                );

                // Create a multiplexer layout for the task
                let layout_config = LayoutConfig {
                    task_id: &session_id,
                    working_dir: &working_dir,
                    editor_cmd: Some("lazygit"), // Launch lazygit in the editor pane
                    agent_cmd: &agent_cmd_inner,
                    log_cmd: None, // No separate log command for now
                    split_mode: *params.split_mode(),
                    focus: params.focus(),
                };

                match self.multiplexer.create_task_layout(&layout_config) {
                    Ok(_layout_handle) => {
                        // Task layout created successfully in multiplexer
                        tracing::info!("Task launched successfully with ID: {}", session_id);

                        // Now emit WorkspacePrepared event after task is created
                        // This ensures subscribers have a chance to connect before the event is sent
                        if params.record() {
                            let event_senders = self.event_senders.lock().unwrap();
                            if let Some(tx) = event_senders.get(&session_id) {
                                let workspace_event = SessionEvent::WorkspacePrepared {
                                    working_dir: working_dir_for_task.clone(),
                                    working_copy: working_copy_str.clone(),
                                    provider: provider_str.clone(),
                                    ts: chrono::Utc::now(),
                                };
                                // Send the event - if no subscribers yet, it will be buffered
                                let _ = tx.send(workspace_event);
                                tracing::debug!(
                                    "Emitted WorkspacePrepared event for session {}: {:?}",
                                    session_id,
                                    working_dir_for_task
                                );
                            }
                        }

                        // Persist the session to the database for recovery across TUI restarts.
                        // Link the session to the parent task via task_id.
                        let session_record = SessionRecord {
                            id: session_id.clone(),
                            task_id: Some(base_task_id.clone()),
                            repo_id: None,
                            workspace_id: None,
                            agent_id: None,
                            runtime_id: None,
                            multiplexer_kind: Some(self.multiplexer.inner().id().to_string()),
                            mux_session: None,
                            mux_window: None,
                            pane_left: None,
                            pane_right: None,
                            pid_agent: None,
                            status: "running".to_string(),
                            log_path: None,
                            workspace_path: Some(working_dir.to_string_lossy().to_string()),
                            started_at: chrono::Utc::now().to_rfc3339(),
                            ended_at: None,
                            agent_config: serde_json::to_string(model).ok(),
                            runtime_config: None,
                        };

                        if let Err(e) = self.db_manager.create_session(&session_record).await {
                            // Log warning but don't fail the launch
                            tracing::warn!(
                                "Failed to persist session {} to database: {}",
                                session_id,
                                e
                            );
                        } else {
                            tracing::debug!("Persisted session {} to database", session_id);
                        }

                        launched_task_ids.push(session_id);
                        launched_working_dirs.push(working_dir_for_task.clone());
                    }
                    Err(e) => {
                        // Clean up broadcast channel if it was created
                        if params.record() {
                            let mut event_senders = self.event_senders.lock().unwrap();
                            event_senders.remove(&session_id);
                        }
                        tracing::error!("Task launch failed for {}: {}", session_id, e);
                        errors.push(format!(
                            "Failed to create task layout for {}: {}",
                            session_id, e
                        ));
                    }
                }
            }
        }

        // Return result based on what was launched
        if launched_task_ids.is_empty() {
            TaskLaunchResult::Failure {
                error: format!("All task launches failed: {}", errors.join("; ")),
            }
        } else {
            // Update the task status to "running" now that at least one session has launched
            let update_params = UpdateTaskParams {
                status: Some("running".to_string()),
                workspace_path: None,
                repository_id: None,
                branch: None,
                models: None,
            };
            if let Err(e) =
                self.db_manager.update_task(&TaskId(base_task_id.clone()), &update_params).await
            {
                tracing::warn!(
                    "Failed to update task {} status to running: {}",
                    base_task_id,
                    e
                );
            }

            if !errors.is_empty() {
                tracing::warn!("Some tasks failed to launch: {}", errors.join("; "));
            }
            TaskLaunchResult::Success {
                session_ids: launched_task_ids,
                working_dirs: launched_working_dirs,
            }
        }
    }

    fn task_events_receiver(&self, task_id: &str) -> broadcast::Receiver<SessionEvent> {
        let event_senders = Arc::clone(&self.event_senders);
        let task_id = task_id.to_string();

        tracing::debug!("Getting event receiver for task: {}", task_id);

        // Get the broadcast receiver for this task
        let event_senders_guard = event_senders.lock().unwrap();
        if let Some(sender) = event_senders_guard.get(&task_id) {
            tracing::debug!("Broadcast sender found for task: {}", task_id);
            sender.subscribe()
        } else {
            tracing::debug!("No broadcast sender found for task {}", task_id);
            // Return a receiver that will never receive anything
            // This is a bit of a hack, but broadcast channels don't have a good way to create a "dead" receiver
            let (tx, rx) = broadcast::channel(1);
            drop(tx); // Close the sender immediately
            rx
        }
    }

    async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
        // Get draft tasks from the database
        let draft_tasks = match self.db_manager.list_drafts().await {
            Ok(draft_records) => {
                draft_records
                    .into_iter()
                    .map(|draft| {
                        // Parse models JSON
                        let models = serde_json::from_str::<Vec<ah_domain_types::AgentChoice>>(
                            &draft.models,
                        )
                        .unwrap_or_default();

                        TaskInfo {
                            id: draft.id,
                            title: draft.description,
                            status: "draft".to_string(),
                            repository: draft.repository,
                            branch: draft.branch.unwrap_or_default(),
                            created_at: draft.created_at,
                            models,
                            repository_id: draft.repository_id,
                        }
                    })
                    .collect()
            }
            Err(e) => {
                tracing::warn!("Failed to list drafts: {}", e);
                Vec::new()
            }
        };

        // Get previously launched tasks from the database for recovery across TUI restarts.
        // This converts TaskRecord (database model) to TaskExecution (domain model).
        let running_tasks =
            match self.db_manager.list_tasks(&ah_local_db::TaskFilter::default()).await {
                Ok(task_records) => {
                    task_records
                    .into_iter()
                    .map(|task| {
                        // Parse models JSON if present
                        let agents: Vec<AgentChoice> = task
                            .models
                            .as_ref()
                            .and_then(|m| serde_json::from_str(m).ok())
                            .unwrap_or_default();

                        // Map status string to TaskState enum
                        let state = match task.status.as_str() {
                            "draft" => TaskState::Draft,
                            "queued" => TaskState::Queued,
                            "provisioning" => TaskState::Provisioning,
                            "running" => TaskState::Running,
                            "pausing" => TaskState::Pausing,
                            "paused" => TaskState::Paused,
                            "resuming" => TaskState::Resuming,
                            "stopping" => TaskState::Stopping,
                            "stopped" => TaskState::Stopped,
                            "completed" => TaskState::Completed,
                            "failed" => TaskState::Failed,
                            "cancelled" => TaskState::Cancelled,
                            "merged" => TaskState::Merged,
                            "pending" => TaskState::Queued, // Map pending to queued for display
                            _ => {
                                tracing::warn!(
                                    "Unknown task status '{}' for task {}, defaulting to Queued",
                                    task.status,
                                    task.id
                                );
                                TaskState::Queued
                            }
                        };

                        // Look up repository path from repository_id if available
                        // For now, use empty string if repository_id is set but path lookup not implemented
                        let repository = String::new(); // TODO: Look up repository path from repository_catalog

                        TaskExecution {
                            id: task.id.0,
                            repository,
                            branch: task.branch.unwrap_or_default(),
                            agents,
                            state,
                            timestamp: task.created_at,
                            activity: vec![task.prompt], // Use prompt as first activity entry
                            delivery_status: Vec::new(),
                            working_dir: task.workspace_path.map(std::path::PathBuf::from),
                        }
                    })
                    .collect()
                }
                Err(e) => {
                    tracing::warn!("Failed to list tasks from database: {}", e);
                    Vec::new()
                }
            };

        (draft_tasks, running_tasks)
    }

    async fn save_draft_task(
        &self,
        draft_id: &str,
        description: &str,
        repository: &str,
        branch: &str,
        models: &[AgentChoice],
    ) -> SaveDraftResult {
        // Convert models to JSON string
        let models_json = match serde_json::to_string(models) {
            Ok(json) => json,
            Err(e) => {
                return SaveDraftResult::Failure {
                    error: format!("Failed to serialize models: {}", e),
                };
            }
        };

        let now = chrono::Utc::now().to_rfc3339();
        let draft_record = DraftRecord {
            id: draft_id.to_string(),
            description: description.to_string(),
            repository: repository.to_string(),
            branch: Some(branch.to_string()),
            models: models_json,
            created_at: now.clone(),
            updated_at: now,
            // repository_id is set separately when a repository is selected from the catalog
            repository_id: None,
        };

        match self.db_manager.save_draft(&draft_record).await {
            Ok(()) => SaveDraftResult::Success,
            Err(e) => SaveDraftResult::Failure {
                error: format!("Failed to save draft: {}", e),
            },
        }
    }

    fn description(&self) -> &str {
        "Local Task Manager - executes tasks directly on this machine"
    }
}

/// Convert a SessionEvent from the REST API contract to a core SessionEvent
fn convert_api_session_event(
    api_event: ah_rest_api_contract::types::SessionEvent,
) -> Option<SessionEvent> {
    use ah_rest_api_contract::types::SessionEvent as ApiSessionEvent;

    // Convert u64 timestamp to DateTime<Utc)
    let datetime_ts = chrono::DateTime::from_timestamp(api_event.timestamp() as i64, 0)
        .unwrap_or_else(chrono::Utc::now);

    match api_event {
        ApiSessionEvent::Status(event) => {
            let status = match event.status {
                ah_rest_api_contract::SessionStatus::Queued => TaskState::Queued,
                ah_rest_api_contract::SessionStatus::Provisioning => TaskState::Provisioning,
                ah_rest_api_contract::SessionStatus::Running => TaskState::Running,
                ah_rest_api_contract::SessionStatus::Pausing => TaskState::Pausing,
                ah_rest_api_contract::SessionStatus::Paused => TaskState::Paused,
                ah_rest_api_contract::SessionStatus::Resuming => TaskState::Resuming,
                ah_rest_api_contract::SessionStatus::Stopping => TaskState::Stopping,
                ah_rest_api_contract::SessionStatus::Stopped => TaskState::Stopped,
                ah_rest_api_contract::SessionStatus::Completed => TaskState::Completed,
                ah_rest_api_contract::SessionStatus::Failed => TaskState::Failed,
                ah_rest_api_contract::SessionStatus::Cancelled => TaskState::Cancelled,
            };
            Some(SessionEvent::Status {
                status,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Log(event) => {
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
            Some(SessionEvent::Log {
                level,
                message,
                tool_execution_id,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Error(event) => {
            let message = String::from_utf8_lossy(&event.message).to_string();
            Some(SessionEvent::Log {
                level: LogLevel::Error,
                message,
                tool_execution_id: None, // Agent errors don't have tool execution IDs
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Thought(event) => {
            let thought = String::from_utf8_lossy(&event.thought).to_string();
            let reasoning =
                event.reasoning.as_ref().map(|bytes| String::from_utf8_lossy(bytes).to_string());
            Some(SessionEvent::Thought {
                thought,
                reasoning,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::ToolUse(event) => {
            let tool_name = String::from_utf8_lossy(&event.tool_name).to_string();
            let tool_args_str = String::from_utf8_lossy(&event.tool_args).to_string();
            let tool_args = serde_json::from_str(&tool_args_str).unwrap_or(serde_json::Value::Null);
            let tool_execution_id = String::from_utf8_lossy(&event.tool_execution_id).to_string();
            let status = match event.status {
                ah_rest_api_contract::SessionToolStatus::Started => ToolStatus::Started,
                ah_rest_api_contract::SessionToolStatus::Completed => ToolStatus::Completed,
                ah_rest_api_contract::SessionToolStatus::Failed => ToolStatus::Failed,
            };
            Some(SessionEvent::ToolUse {
                tool_name,
                tool_args,
                tool_execution_id,
                status,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::ToolResult(event) => {
            let tool_name = String::from_utf8_lossy(&event.tool_name).to_string();
            let tool_output = String::from_utf8_lossy(&event.tool_output).to_string();
            let tool_execution_id = String::from_utf8_lossy(&event.tool_execution_id).to_string();
            let status = match event.status {
                ah_rest_api_contract::SessionToolStatus::Started => ToolStatus::Started,
                ah_rest_api_contract::SessionToolStatus::Completed => ToolStatus::Completed,
                ah_rest_api_contract::SessionToolStatus::Failed => ToolStatus::Failed,
            };
            Some(SessionEvent::ToolResult {
                tool_name,
                tool_output,
                tool_execution_id,
                status,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::FileEdit(event) => {
            let file_path = String::from_utf8_lossy(&event.file_path).to_string();
            let description = event
                .description
                .as_ref()
                .map(|bytes| String::from_utf8_lossy(bytes).to_string());
            Some(SessionEvent::FileEdit {
                file_path,
                lines_added: event.lines_added,
                lines_removed: event.lines_removed,
                description,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::FileRead(event) => {
            let file_path = String::from_utf8_lossy(&event.file_path).to_string();
            Some(SessionEvent::FileRead {
                file_path,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Diff(event) => {
            let message = format!("[diff] {}", String::from_utf8_lossy(&event.path));
            let tool_execution_id =
                event.tool_execution_id.as_ref().map(|b| String::from_utf8_lossy(b).to_string());
            Some(SessionEvent::Log {
                level: LogLevel::Info,
                message,
                tool_execution_id,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::UserInput(event) => {
            let content = String::from_utf8_lossy(&event.content).to_string();
            let author = event
                .user_name
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).to_string())
                .unwrap_or_else(|| "User".to_string());
            Some(SessionEvent::UserInput {
                author,
                content,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::Plan(event) => {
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
            Some(SessionEvent::Plan {
                entries,
                is_update: event.is_update,
                ts: datetime_ts,
            })
        }
        ApiSessionEvent::TurnComplete(event) => Some(SessionEvent::TurnComplete {
            stop_reason: String::from_utf8_lossy(&event.stop_reason).to_string(),
            input_tokens: event.input_tokens,
            output_tokens: event.output_tokens,
            ts: datetime_ts,
        }),
    }
}

impl<M> Drop for GenericLocalTaskManager<M>
where
    M: Multiplexer + Send + Sync + 'static,
{
    fn drop(&mut self) {
        // Stop the accept loop
        {
            let mut accept_loop_running = self.accept_loop_running.lock().unwrap();
            *accept_loop_running = false;
        }

        // Wait for the accept loop to finish (with a timeout)
        if let Some(handle) = self.accept_loop_handle.lock().unwrap().take() {
            // We can't block in drop, so we'll spawn a task to wait for completion
            tokio::spawn(async move {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handle).await;
            });
        }

        #[cfg(unix)]
        {
            // Clean up the socket file.
            let socket_path = task_manager_socket_path();
            let _ = std::fs::remove_file(&socket_path);
        }
    }
}

/// Type alias for the most common usage: GenericLocalTaskManager with a dynamic multiplexer
pub type LocalTaskManager = GenericLocalTaskManager<Box<dyn Multiplexer + Send + Sync>>;
