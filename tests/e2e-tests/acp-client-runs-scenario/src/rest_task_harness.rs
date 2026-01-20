// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RestTaskManager Harness Implementation (M3)
//!
//! This module implements the TestHarness trait for RestTaskManager, enabling
//! unified scenario testing through the REST API + SSE event streaming infrastructure.
//!
//! # Architecture
//!
//! The RestTaskHarness uses:
//! - **REST Server**: Spawned locally with ACP support enabled
//! - **RestTaskManager**: Generic task manager wrapping REST client
//! - **Mock Agent**: Uses mock-agent binary configured with scenario file via acp_stdio_launch_command
//! - **SSE Streaming**: Event stream via `GET /api/v1/sessions/{id}/events`
//! - **Event Collection**: Subscribes to task_events_receiver() for TestEvent conversion
//!
//! # Key Differences from LocalTaskHarness
//!
//! Unlike LocalTaskHarness which uses Unix domain sockets:
//! - Events come via HTTP SSE (Server-Sent Events)
//! - REST server manages agent lifecycle internally
//! - Agent is specified via CreateTaskRequest.agents[].acp_stdio_launch_command
//! - Network-based communication (localhost HTTP)
//! - Events are SessionEvent → TaskEvent → TestEvent
//!
//! # Event Flow
//!
//! ```text
//! mock-agent → REST Server → SessionStore → SSE Stream → RestTaskManager
//!                                                        → TestEvent conversion
//! ```

use crate::port_allocator::allocate_port;
use crate::test_harness::{TestEvent, TestHarness, TestState};
use agent_client_protocol::StopReason;
use ah_core::rest_task_manager::GenericRestTaskManager;
use ah_core::task_manager::TaskManager;
use ah_domain_types::{AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_rest_server::{
    Server,
    config::ServerConfig,
    mock_dependencies::{MockServerDependencies, ScenarioPlaybackOptions},
};
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use async_trait::async_trait;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};
use url::Url;

/// RestTaskManager harness implementation.
///
/// This harness tests scenario execution through the REST API infrastructure,
/// which normally would be used for remote task execution. For testing purposes,
/// we spawn a local REST server and connect to it via RestClient.
pub struct RestTaskHarness {
    /// Loaded scenario
    /// Note: Currently unused but reserved for future scenario-based validation
    #[allow(dead_code)]
    scenario: Scenario,

    /// Path to the scenario file (needed for mock-agent command)
    scenario_path: PathBuf,

    /// Working directory for the test
    working_dir: PathBuf,

    /// Timeout for operations
    timeout: Duration,

    /// REST server instance (spawned when needed)
    server: Option<Server>,

    /// Server address (host:port)
    server_addr: Option<SocketAddr>,

    /// REST client pointing to server
    rest_client: Option<RestClient>,

    /// RestTaskManager instance (created when needed)
    task_manager: Option<GenericRestTaskManager<RestClient>>,

    /// Session ID from launched task
    session_id: Option<String>,

    /// Accumulated events from all prompts
    all_events: Vec<TestEvent>,

    /// Last stop reason observed
    last_stop_reason: Option<StopReason>,
}

impl RestTaskHarness {
    /// Create a new RestTaskHarness from scenario and config.
    ///
    /// # Arguments
    ///
    /// * `scenario` - Loaded scenario to execute
    /// * `scenario_path` - Path to the scenario file (used for mock-agent command)
    /// * `working_dir` - Working directory for the test session
    /// * `timeout` - Timeout for operations
    ///
    /// # Returns
    ///
    /// A new RestTaskHarness instance ready to execute scenarios.
    pub fn new(
        scenario: Scenario,
        scenario_path: PathBuf,
        working_dir: PathBuf,
        timeout: Duration,
    ) -> Self {
        Self {
            scenario,
            scenario_path,
            working_dir,
            timeout,
            server: None,
            server_addr: None,
            rest_client: None,
            task_manager: None,
            session_id: None,
            all_events: Vec::new(),
            last_stop_reason: None,
        }
    }

    /// Spawn the REST server if not already running
    async fn ensure_server_started(&mut self) -> Result<()> {
        if self.server.is_some() {
            // Already started
            return Ok(());
        }

        info!("Starting REST server for testing");

        // Allocate a real port so we know the address before the server starts
        // (Server::addr() only returns the config address, not the actual bound address)
        let port = allocate_port().await.context("Failed to allocate port for REST server")?;
        let bind_addr: SocketAddr = format!("127.0.0.1:{}", port).parse()?;

        // Create server config with allocated port
        let config = ServerConfig {
            bind_addr,
            enable_cors: true, // Enable CORS for testing
            ..Default::default()
        };

        // Create mock dependencies with scenario playback
        // The ScenarioSessionStore will play back events from the scenario file,
        // eliminating the need to actually spawn mock-agent
        let scenario_options =
            ScenarioPlaybackOptions::with_files(vec![self.scenario_path.clone()]);
        let deps = MockServerDependencies::with_options(config.clone(), scenario_options)
            .await
            .context("Failed to create mock dependencies with scenario")?;

        // Create and start the server
        let server = Server::with_state(config, deps.into_state())
            .await
            .context("Failed to create server")?;

        info!("REST server starting on {}", bind_addr);

        // Spawn server in background
        let _server_handle = tokio::spawn(async move {
            if let Err(e) = server.run().await {
                warn!("REST server error: {}", e);
            }
        });

        // Store server address
        self.server_addr = Some(bind_addr);

        // Give server a moment to fully start
        tokio::time::sleep(Duration::from_millis(200)).await;

        Ok(())
    }

    /// Create REST client and task manager if not already created
    async fn ensure_task_manager_created(&mut self) -> Result<()> {
        if self.task_manager.is_some() {
            // Already created
            return Ok(());
        }

        // Ensure server is running
        self.ensure_server_started().await?;

        let addr = self.server_addr.context("Server address not set")?;
        let base_url = format!("http://{}", addr);

        info!("Creating REST client pointing to {}", base_url);

        // Create REST client with default auth (no auth) for testing
        let rest_client = RestClient::from_url(&base_url, AuthConfig::default())?;

        // Create RestTaskManager
        let task_manager = GenericRestTaskManager::new(rest_client.clone());

        self.rest_client = Some(rest_client);
        self.task_manager = Some(task_manager);

        Ok(())
    }

    /// Ensure the task is launched
    async fn ensure_task_launched(&mut self) -> Result<()> {
        if self.session_id.is_some() {
            // Already launched
            return Ok(());
        }

        // Ensure task manager is created
        self.ensure_task_manager_created().await?;

        info!("Launching task via REST API");

        // Build the agent launch command for mock-agent
        // mock-agent is a test agent that replays scenario files deterministically
        let mock_agent_cmd = format!("mock-agent --scenario {}", self.scenario_path.display());

        info!("Mock agent command: {}", mock_agent_cmd);

        // Parse the command into AcpLaunchCommand
        let acp_launch_cmd = AcpLaunchCommand::from_command_string(&mock_agent_cmd)
            .map_err(|e| anyhow::anyhow!("Failed to parse agent command: {}", e))?;

        // Build AgentChoice with the ACP launch command
        let agent_choice = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Acp,
                version: "test".to_string(),
            },
            model: "test-model".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Test Agent".to_string()),
            acp_stdio_launch_command: Some(acp_launch_cmd),
        };

        // Build CreateTaskRequest
        let repo_url = Url::parse(&format!("file://{}", self.working_dir.display()))
            .context("Failed to parse working directory as URL")?;

        let request = CreateTaskRequest {
            tenant_id: None,
            project_id: None,
            prompt: "Test scenario execution".to_string(),
            repo: RepoConfig {
                mode: RepoMode::Git,
                url: Some(repo_url),
                branch: Some("main".to_string()),
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            agents: vec![agent_choice],
            delivery: None,
            output: OutputConfig::default(),
            labels: std::collections::HashMap::new(),
            webhooks: vec![],
        };

        // Create task via REST API
        let rest_client = self.rest_client.as_ref().context("REST client not initialized")?;
        let response = rest_client
            .create_task(&request)
            .await
            .context("Failed to create task via REST API")?;

        if response.session_ids.is_empty() {
            anyhow::bail!("Task creation succeeded but no session IDs returned");
        }

        let session_id = response.session_ids[0].clone();
        info!("Task created successfully with session ID: {}", session_id);

        self.session_id = Some(session_id);

        Ok(())
    }

    /// Collect events from the task's event stream
    async fn collect_events(&mut self) -> Result<Vec<TestEvent>> {
        let task_manager = self.task_manager.as_ref().context("Task manager not initialized")?;
        let session_id = self.session_id.as_ref().context("Session ID not set")?;

        info!("Subscribing to task events for session: {}", session_id);

        // Get the event receiver for this task (this starts SSE streaming)
        let mut rx = task_manager.task_events_receiver(session_id);

        let mut events = Vec::new();
        let timeout_duration = self.timeout;

        info!("Collecting events with timeout: {:?}", timeout_duration);

        // Collect events until we hit a terminal state or timeout
        loop {
            let event_result = tokio::time::timeout(timeout_duration, rx.recv()).await;

            match event_result {
                Ok(Ok(task_event)) => {
                    debug!("Received task event: {:?}", task_event);

                    // Convert TaskEvent to TestEvent
                    if let Some(test_event) = self.convert_task_event(task_event) {
                        events.push(test_event.clone());

                        // Check if this is a terminal status event
                        if let TestEvent::Status { state, .. } = &test_event {
                            if state.is_terminal() {
                                info!("Received terminal state: {:?}", state);
                                break;
                            }
                        }
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                    warn!("Event receiver lagged, skipped {} events", skipped);
                    continue;
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    info!("Event receiver closed");
                    break;
                }
                Err(_) => {
                    warn!("Timeout waiting for events");
                    break;
                }
            }
        }

        info!("Collected {} events", events.len());

        Ok(events)
    }

    /// Convert a TaskEvent to a TestEvent
    ///
    /// This method reuses the same conversion logic as LocalTaskHarness since both
    /// receive TaskEvent from their respective channels (Unix socket vs SSE).
    fn convert_task_event(&mut self, event: ah_core::task_manager::TaskEvent) -> Option<TestEvent> {
        use ah_core::task_manager::TaskEvent;

        match event {
            TaskEvent::Status { status, ts } => {
                let state = match status {
                    ah_domain_types::TaskState::Draft => TestState::Pending,
                    ah_domain_types::TaskState::Queued => TestState::Pending,
                    ah_domain_types::TaskState::Provisioning => TestState::Running,
                    ah_domain_types::TaskState::Running => TestState::Running,
                    ah_domain_types::TaskState::Pausing => TestState::Running,
                    ah_domain_types::TaskState::Paused => TestState::Running,
                    ah_domain_types::TaskState::Resuming => TestState::Running,
                    ah_domain_types::TaskState::Stopping => TestState::Running,
                    ah_domain_types::TaskState::Stopped => TestState::Cancelled,
                    ah_domain_types::TaskState::Completed => TestState::Completed,
                    ah_domain_types::TaskState::Failed => TestState::Failed,
                    ah_domain_types::TaskState::Cancelled => TestState::Cancelled,
                    ah_domain_types::TaskState::Merged => TestState::Completed,
                };

                Some(TestEvent::Status { state, ts })
            }

            TaskEvent::Log {
                level: _,
                message,
                tool_execution_id: _,
                ts,
            } => {
                // Convert log messages to text events for simplicity
                Some(TestEvent::Text {
                    content: message,
                    ts,
                })
            }

            TaskEvent::Thought {
                thought,
                reasoning: _,
                ts,
            } => Some(TestEvent::Thinking {
                content: thought,
                ts,
            }),

            TaskEvent::ToolUse {
                tool_name,
                tool_args,
                tool_execution_id,
                status: _,
                ts,
            } => Some(TestEvent::ToolUse {
                name: tool_name,
                args: tool_args,
                execution_id: tool_execution_id,
                ts,
            }),

            TaskEvent::ToolResult {
                tool_name,
                tool_output,
                tool_execution_id,
                status: _,
                ts,
            } => Some(TestEvent::ToolResult {
                name: tool_name,
                output: tool_output,
                execution_id: tool_execution_id,
                ts,
            }),

            TaskEvent::FileEdit {
                file_path,
                lines_added: _,
                lines_removed: _,
                description,
                ts,
            } => Some(TestEvent::FileEdit {
                path: file_path,
                description: description.unwrap_or_else(|| "File edit".to_string()),
                ts,
            }),

            TaskEvent::FileRead { file_path, ts } => Some(TestEvent::FileRead {
                path: file_path,
                ts,
            }),

            // Additional TaskEvent variants that we don't map to TestEvent
            TaskEvent::UserInput { .. } => None,
            TaskEvent::SandboxCommandStarted { .. } => None,
            TaskEvent::SandboxCommandCompleted { .. } => None,
            TaskEvent::RawAcpMessage { .. } => None,
        }
    }
}

#[async_trait(?Send)]
impl TestHarness for RestTaskHarness {
    async fn send_prompt(&mut self, prompt: &str) -> Result<Vec<TestEvent>> {
        info!("RestTaskHarness: send_prompt({})", prompt);

        // Ensure task is launched
        self.ensure_task_launched().await?;

        // In RestTaskManager, prompts are passed via the initial CreateTaskRequest
        // or would need to be injected via POST /api/v1/sessions/{id}/prompt
        // For now, we collect events that occur after launch.
        //
        // NOTE: This is a simplified implementation. A full implementation would
        // need to handle prompt injection through the REST API's prompt endpoint.

        warn!(
            "RestTaskHarness: prompt injection not yet implemented, collecting events from initial launch"
        );

        // Collect events from the task
        let events = self.collect_events().await?;

        // Store events
        self.all_events.extend(events.clone());

        // Extract stop reason from final status if present
        if let Some(TestEvent::Status { state, .. }) = events.last() {
            self.last_stop_reason = Some(match state {
                TestState::Completed => StopReason::EndTurn,
                TestState::Failed => StopReason::EndTurn, // No Error variant in StopReason
                TestState::Cancelled => StopReason::Cancelled,
                _ => StopReason::EndTurn,
            });
        }

        Ok(events)
    }

    async fn inject_tool_result(&mut self, tool_id: &str, result: &str) -> Result<()> {
        info!(
            "RestTaskHarness: inject_tool_result({}, {})",
            tool_id, result
        );

        // TODO: Implement tool result injection through REST API
        // This would use POST /api/v1/sessions/{id}/tool-result or similar endpoint

        warn!("RestTaskHarness: tool result injection not yet implemented");

        Ok(())
    }

    fn last_stop_reason(&self) -> Option<StopReason> {
        self.last_stop_reason
    }

    async fn cleanup(&mut self) -> Result<()> {
        info!("RestTaskHarness: cleanup");

        // Drop the task manager and client to trigger cleanup
        self.task_manager = None;
        self.rest_client = None;
        self.session_id = None;

        // Note: The server will be cleaned up when the handle is dropped
        // In a production implementation, we would explicitly stop the server

        Ok(())
    }
}

/// Builder for RestTaskHarness
pub struct RestTaskHarnessBuilder {
    scenario_path: PathBuf,
    working_dir: Option<PathBuf>,
    timeout: Duration,
}

impl RestTaskHarnessBuilder {
    /// Create a new builder with the scenario path
    pub fn new(scenario_path: PathBuf) -> Self {
        Self {
            scenario_path,
            working_dir: None,
            timeout: Duration::from_secs(30),
        }
    }

    /// Set the working directory
    pub fn working_dir(mut self, dir: PathBuf) -> Self {
        self.working_dir = Some(dir);
        self
    }

    /// Set the timeout
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Build the harness
    pub async fn build(self) -> Result<RestTaskHarness> {
        // Load scenario
        let scenario =
            Scenario::from_file(&self.scenario_path).context("Failed to load scenario")?;

        // Determine working directory
        let working_dir = self
            .working_dir
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        Ok(RestTaskHarness::new(
            scenario,
            self.scenario_path,
            working_dir,
            self.timeout,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Tests RestTaskHarness builder sets timeout and working directory.
    #[tokio::test]
    async fn test_rest_task_harness_creation() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = PathBuf::from("tests/scenarios/e2e/simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = RestTaskHarnessBuilder::new(scenario_path)
            .working_dir(temp_dir.path().to_path_buf())
            .timeout(Duration::from_secs(10))
            .build()
            .await?;

        assert_eq!(harness.timeout, Duration::from_secs(10));
        assert!(harness.working_dir.exists());

        Ok(())
    }

    /// Tests ensure_server_started sets server_addr after startup.
    #[tokio::test]
    async fn test_rest_server_spawning() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = PathBuf::from("tests/scenarios/e2e/simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let mut harness = RestTaskHarnessBuilder::new(scenario_path)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;

        // Ensure server starts
        harness.ensure_server_started().await?;

        assert!(harness.server_addr.is_some());
        info!("Server started on: {:?}", harness.server_addr);

        // Cleanup
        harness.cleanup().await?;

        Ok(())
    }
}
