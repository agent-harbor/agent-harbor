// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TUI Session Wrapper
//!
//! This module provides a TUI-focused wrapper around `AcpAgentSession` for single-session
//! use cases. It simplifies the API for the TUI's needs while delegating the heavy lifting
//! to the underlying session infrastructure.
//!
//! # Architecture
//!
//! The `TuiAcpSession` wraps `AcpAgentSession` and provides:
//! - Simple lifecycle management (new, start, send_prompt, poll_events, stop)
//! - TUI-specific configuration (PTY dimensions, workspace directory)
//! - Direct access to SessionEvents for TUI rendering
//!
//! # Usage Example
//!
//! ```no_run
//! use ah_agents::tui_session::{TuiAcpSession, TuiSessionConfig};
//! use ah_domain_types::AcpLaunchCommand;
//! use std::path::PathBuf;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let config = TuiSessionConfig::builder()
//!     .agent_command(
//!         AcpLaunchCommand::from_command_string("opencode").map_err(anyhow::Error::msg)?,
//!     )
//!     .workspace_dir(PathBuf::from("/tmp/workspace"))
//!     .initial_prompt("Fix the bug in main.rs")
//!     .build();
//!
//! let mut session = TuiAcpSession::new("tui-session-1".to_string(), config)?;
//! session.start().await?;
//!
//! // Event loop
//! while session.wait_for_events().await {
//!     while let Some(event) = session.poll_event() {
//!         // Process SessionEvent
//!         println!("Event: {:?}", event);
//!     }
//! }
//!
//! session.stop().await?;
//! # Ok(())
//! # }
//! ```

use crate::acp_session::{AcpAgentSession, AcpSessionConfig};
use crate::paths::default_session_socket_dir;
use ah_core::task_manager::SessionEvent;
use ah_domain_types::{AcpLaunchCommand, AgentActivitySource, SessionState};
use anyhow::{Context, Result};
use std::path::PathBuf;

/// Configuration for a TUI-focused ACP session.
///
/// This config provides TUI-relevant settings and is converted to `AcpSessionConfig`
/// internally for the underlying session.
#[derive(Debug, Clone)]
pub struct TuiSessionConfig {
    /// Command to launch the ACP agent subprocess
    pub agent_command: AcpLaunchCommand,

    /// Working directory for the agent and terminal commands
    pub workspace_dir: Option<PathBuf>,

    /// Initial prompt to send after session creation (optional)
    pub initial_prompt: Option<String>,

    /// PTY columns for terminal commands (default: 120)
    pub pty_cols: u16,

    /// PTY rows for terminal commands (default: 40)
    pub pty_rows: u16,

    /// Directory for session socket files (default: platform runtime IPC dir)
    pub session_socket_dir: PathBuf,

    /// ACP protocol version (default: 1)
    pub protocol_version: u64,

    /// Optional environment variables to pass to the agent subprocess.
    /// Used for command tracing and other platform integrations.
    pub agent_env_vars: Vec<(String, String)>,
}

impl Default for TuiSessionConfig {
    fn default() -> Self {
        Self {
            agent_command: AcpLaunchCommand::from_command_string("opencode")
                .expect("default command"),
            workspace_dir: None,
            initial_prompt: None,
            pty_cols: 120,
            pty_rows: 40,
            session_socket_dir: default_session_socket_dir(),
            protocol_version: 1,
            agent_env_vars: Vec::new(),
        }
    }
}

impl TuiSessionConfig {
    /// Create a new builder for TuiSessionConfig
    pub fn builder() -> TuiSessionConfigBuilder {
        TuiSessionConfigBuilder::default()
    }

    /// Convert to AcpSessionConfig for the underlying session
    fn to_acp_session_config(&self) -> AcpSessionConfig {
        AcpSessionConfig {
            agent_command: self.agent_command.clone(),
            workspace_dir: self.workspace_dir.clone(),
            session_socket_dir: self.session_socket_dir.clone(),
            sandbox_config: None, // TUI doesn't use sandbox for now
            initial_prompt: self.initial_prompt.clone(),
            protocol_version: self.protocol_version,
            pty_cols: self.pty_cols,
            pty_rows: self.pty_rows,
            session_socket_grace_period_ms: 5000,
            backlog_size: 0,           // TUI doesn't need broadcast/backlog
            event_cache_size: 0,       // TUI consumes events directly
            task_manager_socket: None, // TUI doesn't use task manager socket by default
            agent_env_vars: self.agent_env_vars.clone(),
        }
    }
}

/// Builder for TuiSessionConfig
#[derive(Debug, Clone, Default)]
pub struct TuiSessionConfigBuilder {
    agent_command: Option<AcpLaunchCommand>,
    workspace_dir: Option<PathBuf>,
    initial_prompt: Option<String>,
    pty_cols: Option<u16>,
    pty_rows: Option<u16>,
    session_socket_dir: Option<PathBuf>,
    protocol_version: Option<u64>,
    agent_env_vars: Option<Vec<(String, String)>>,
}

impl TuiSessionConfigBuilder {
    /// Set the agent command
    pub fn agent_command(mut self, command: AcpLaunchCommand) -> Self {
        self.agent_command = Some(command);
        self
    }

    /// Set the workspace directory
    pub fn workspace_dir(mut self, dir: PathBuf) -> Self {
        self.workspace_dir = Some(dir);
        self
    }

    /// Set the initial prompt
    pub fn initial_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.initial_prompt = Some(prompt.into());
        self
    }

    /// Set PTY columns
    pub fn pty_cols(mut self, cols: u16) -> Self {
        self.pty_cols = Some(cols);
        self
    }

    /// Set PTY rows
    pub fn pty_rows(mut self, rows: u16) -> Self {
        self.pty_rows = Some(rows);
        self
    }

    /// Set session socket directory
    pub fn session_socket_dir(mut self, dir: PathBuf) -> Self {
        self.session_socket_dir = Some(dir);
        self
    }

    /// Set protocol version
    pub fn protocol_version(mut self, version: u64) -> Self {
        self.protocol_version = Some(version);
        self
    }

    /// Set environment variables to pass to the agent subprocess
    pub fn agent_env_vars(mut self, vars: Vec<(String, String)>) -> Self {
        self.agent_env_vars = Some(vars);
        self
    }

    /// Build the TuiSessionConfig
    pub fn build(self) -> TuiSessionConfig {
        let defaults = TuiSessionConfig::default();
        TuiSessionConfig {
            agent_command: self.agent_command.unwrap_or(defaults.agent_command),
            workspace_dir: self.workspace_dir.or(defaults.workspace_dir),
            initial_prompt: self.initial_prompt.or(defaults.initial_prompt),
            pty_cols: self.pty_cols.unwrap_or(defaults.pty_cols),
            pty_rows: self.pty_rows.unwrap_or(defaults.pty_rows),
            session_socket_dir: self.session_socket_dir.unwrap_or(defaults.session_socket_dir),
            protocol_version: self.protocol_version.unwrap_or(defaults.protocol_version),
            agent_env_vars: self.agent_env_vars.unwrap_or(defaults.agent_env_vars),
        }
    }
}

/// TUI-focused wrapper around AcpAgentSession.
///
/// This provides a simplified API for single-session TUI use cases, delegating
/// the heavy lifting to the underlying `AcpAgentSession`.
///
/// # Lifecycle
///
/// 1. Create with `new(session_id, config)`
/// 2. Start with `start()` - spawns agent and performs initialization
/// 3. Send prompts with `send_prompt()`
/// 4. Poll events with `wait_for_events()` and `poll_event()`
/// 5. Stop with `stop()` - gracefully terminates the agent
///
/// # Event Consumption
///
/// The TUI session operates in pull mode:
/// - Call `wait_for_events()` to block until events are available or session ends
/// - Call `poll_event()` to retrieve events one at a time
/// - Returns `None` when no events are available
///
/// # Example
///
/// ```no_run
/// # use ah_agents::tui_session::{TuiAcpSession, TuiSessionConfig};
/// # async fn example() -> anyhow::Result<()> {
/// let mut session = TuiAcpSession::new(
///     "tui-1".to_string(),
///     TuiSessionConfig::default()
/// )?;
///
/// session.start().await?;
///
/// while session.wait_for_events().await {
///     while let Some(event) = session.poll_event() {
///         // Handle SessionEvent
///     }
/// }
/// # Ok(())
/// # }
/// ```
pub struct TuiAcpSession {
    /// Wrapped AcpAgentSession that does the actual work
    inner: AcpAgentSession,
}

impl TuiAcpSession {
    /// Create a new TUI ACP session.
    ///
    /// The session is created in the `Created` state. Call `start()` to spawn
    /// the agent subprocess and perform ACP initialization.
    ///
    /// # Arguments
    ///
    /// * `session_id` - Unique identifier for this session
    /// * `config` - TUI session configuration
    ///
    /// # Returns
    ///
    /// A new `TuiAcpSession` instance ready to be started.
    ///
    /// # Errors
    ///
    /// Returns an error if session creation fails (e.g., invalid configuration).
    pub fn new(session_id: String, config: TuiSessionConfig) -> Result<Self> {
        let acp_config = config.to_acp_session_config();
        let inner = AcpAgentSession::new(session_id, acp_config)
            .context("Failed to create underlying ACP session")?;

        Ok(Self { inner })
    }

    /// Select one-turn process lifetime semantics for the next turn boundary.
    ///
    /// Interactive viewers and structured prompt subscribers keep the ACP
    /// transport alive after `end_turn` so a later prompt can reuse it. A
    /// headless launcher with no follow-up source instead terminates its owned
    /// process after the first turn boundary. The policy may be updated after
    /// startup when reverse-channel registration succeeds or fails.
    pub fn set_terminate_after_turn(&mut self, terminate_after_turn: bool) {
        self.inner.set_terminate_after_turn(terminate_after_turn);
    }

    /// Start the agent subprocess and perform ACP initialization.
    ///
    /// This spawns the agent process, sends the initialize and session/new
    /// requests, and starts processing agent output in the background.
    ///
    /// If an initial prompt was configured, it will be sent automatically
    /// after initialization completes.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The agent subprocess fails to spawn
    /// - The ACP initialization handshake fails
    /// - The session/new request fails
    pub async fn start(&mut self) -> Result<()> {
        self.inner.start().await.context("Failed to start TUI session")
    }

    /// Send a prompt to the agent.
    ///
    /// # Arguments
    ///
    /// * `prompt` - The prompt text to send to the agent
    ///
    /// # Errors
    ///
    /// Returns an error if the agent subprocess is not running or if sending fails.
    pub async fn send_prompt(&mut self, prompt: &str) -> Result<()> {
        self.inner.send_prompt(prompt).await.context("Failed to send prompt to agent")
    }

    /// Hold the agent's permission requests for a person's answer
    /// ([`AcpAgentSession::set_hold_permission_requests`]).
    pub fn set_hold_permission_requests(&self, holding: bool) {
        self.inner.set_hold_permission_requests(holding);
    }

    /// Answer the oldest held permission request
    /// ([`AcpAgentSession::answer_held_permission`]).
    ///
    /// # Errors
    ///
    /// Returns an error if the answer cannot be written to the agent.
    pub async fn answer_held_permission(&mut self, answer: &str) -> Result<bool> {
        self.inner
            .answer_held_permission(answer)
            .await
            .context("Failed to answer the agent's permission request")
    }

    /// Interrupt the agent's current turn and keep the session (ACP
    /// `session/cancel`; see [`AcpAgentSession::cancel_turn`]).
    ///
    /// # Errors
    ///
    /// Returns an error if the notification cannot be written to the agent.
    pub async fn cancel_turn(&mut self) -> Result<()> {
        self.inner.cancel_turn().await.context("Failed to cancel the agent's turn")
    }

    /// Set the active model for this session.
    ///
    /// This sends an ACP `session/set_model` request. Not all agents implement this
    /// method; callers may want to treat failures as non-fatal.
    pub async fn set_model(&mut self, model_id: &str) -> Result<()> {
        self.inner.set_model(model_id).await.context("Failed to set model for agent")
    }

    /// Poll for the next event from the session.
    ///
    /// This is a non-blocking call that returns the next available `SessionEvent`
    /// from the event buffer, or `None` if no events are available.
    ///
    /// # Usage Pattern
    ///
    /// Call `wait_for_events()` first to block until events are available,
    /// then repeatedly call `poll_event()` to drain the event buffer.
    ///
    /// # Returns
    ///
    /// - `Some(SessionEvent)` - The next event in the buffer
    /// - `None` - No events available
    pub fn poll_event(&mut self) -> Option<SessionEvent> {
        self.inner.poll_event()
    }

    /// Wait for events to become available.
    ///
    /// This async function blocks until either:
    /// - Events are available in the buffer (returns `true`)
    /// - The session has ended (returns `false`)
    ///
    /// # Returns
    ///
    /// - `true` - Events are available, call `poll_event()` to retrieve them
    /// - `false` - Session has ended, no more events will arrive
    ///
    /// # Usage Pattern
    ///
    /// ```no_run
    /// # use ah_agents::tui_session::TuiAcpSession;
    /// # async fn example(mut session: TuiAcpSession) {
    /// while session.wait_for_events().await {
    ///     while let Some(event) = session.poll_event() {
    ///         // Process event
    ///     }
    /// }
    /// # }
    /// ```
    pub async fn wait_for_events(&self) -> bool {
        self.inner.wait_for_events().await
    }

    /// Gracefully stop the session.
    ///
    /// This sends a cancel notification to the agent and waits for it to exit.
    /// The underlying subprocess will be killed if it doesn't exit gracefully
    /// within a timeout period (5 seconds).
    ///
    /// # Errors
    ///
    /// Returns an error if the agent fails to stop gracefully and cannot be killed.
    pub async fn stop(&mut self) -> Result<()> {
        self.inner.stop().await.context("Failed to stop TUI session")
    }

    /// Get the current session state.
    ///
    /// # Returns
    ///
    /// The current `SessionState`:
    /// - `Created` - Session created but not started
    /// - `Initializing` - Agent subprocess is being spawned and initialized
    /// - `Active` - Session is active and processing events
    /// - `WaitingForInput` - Agent is waiting for user input (e.g., permission request)
    /// - `Completed` - Session completed successfully
    /// - `Failed` - Session failed with an error
    pub fn state(&self) -> SessionState {
        self.inner.state()
    }

    /// Check if the session has ended.
    ///
    /// A session is considered ended when it reaches a terminal state
    /// (Completed or Failed) or when the agent process has exited.
    ///
    /// # Returns
    ///
    /// - `true` - Session has ended
    /// - `false` - Session is still active
    pub fn is_ended(&self) -> bool {
        self.inner.is_ended()
    }

    /// Get the session ID.
    ///
    /// # Returns
    ///
    /// The unique identifier for this session.
    pub fn session_id(&self) -> &str {
        self.inner.session_id()
    }

    /// Respond to a permission request from the agent.
    ///
    /// When the agent sends a `session/request_permission` message,
    /// the TUI should prompt the user and call this method with the response.
    ///
    /// # Arguments
    ///
    /// * `request_id` - The ID from the permission request
    /// * `allowed` - Whether to allow or deny the permission
    ///
    /// # Errors
    ///
    /// Returns an error if sending the response fails.
    pub async fn respond_to_permission(&mut self, request_id: &str, allowed: bool) -> Result<()> {
        self.inner
            .respond_to_permission(request_id, allowed)
            .await
            .context("Failed to send permission response")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies default config has expected PTY size and protocol.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_default() {
        let config = TuiSessionConfig::default();
        assert_eq!(config.pty_cols, 120);
        assert_eq!(config.pty_rows, 40);
        assert_eq!(config.protocol_version, 1);
        assert!(config.initial_prompt.is_none());
    }

    /// Verifies builder pattern configures all TUI session options.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_builder() {
        let command = AcpLaunchCommand::from_command_string("opencode").unwrap();
        let config = TuiSessionConfig::builder()
            .agent_command(command.clone())
            .workspace_dir(PathBuf::from("/tmp/workspace"))
            .initial_prompt("Test prompt")
            .pty_cols(100)
            .pty_rows(30)
            .protocol_version(2)
            .build();

        assert_eq!(config.agent_command, command);
        assert_eq!(config.workspace_dir, Some(PathBuf::from("/tmp/workspace")));
        assert_eq!(config.initial_prompt, Some("Test prompt".to_string()));
        assert_eq!(config.pty_cols, 100);
        assert_eq!(config.pty_rows, 30);
        assert_eq!(config.protocol_version, 2);
    }

    /// Verifies TUI session creation with ID and initial state.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_creation() {
        let config = TuiSessionConfig::default();
        let session = TuiAcpSession::new("tui-test".to_string(), config);
        assert!(session.is_ok());

        let session = session.unwrap();
        assert_eq!(session.session_id(), "tui-test");
        assert_eq!(session.state(), SessionState::Created);
        assert!(!session.is_ended());
    }

    /// Verifies TUI config converts to ACP session config correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_to_acp_session_config() {
        let command = AcpLaunchCommand::from_command_string("opencode").unwrap();
        let tui_config = TuiSessionConfig::builder()
            .agent_command(command.clone())
            .workspace_dir(PathBuf::from("/tmp/test"))
            .initial_prompt("Test")
            .pty_cols(80)
            .pty_rows(24)
            .protocol_version(2)
            .build();

        let acp_config = tui_config.to_acp_session_config();

        assert_eq!(acp_config.agent_command, command);
        assert_eq!(acp_config.workspace_dir, Some(PathBuf::from("/tmp/test")));
        assert_eq!(acp_config.initial_prompt, Some("Test".to_string()));
        assert_eq!(acp_config.pty_cols, 80);
        assert_eq!(acp_config.pty_rows, 24);
        assert_eq!(acp_config.protocol_version, 2);
        assert_eq!(acp_config.backlog_size, 0); // TUI doesn't use broadcast
        assert_eq!(acp_config.event_cache_size, 0); // TUI doesn't use cache
    }

    /// Verifies builder defaults match TuiSessionConfig::default().
    #[test]
    #[serial_test::parallel(env)]
    fn test_builder_defaults() {
        let config = TuiSessionConfig::builder().build();
        let defaults = TuiSessionConfig::default();

        assert_eq!(config.pty_cols, defaults.pty_cols);
        assert_eq!(config.pty_rows, defaults.pty_rows);
        assert_eq!(config.protocol_version, defaults.protocol_version);
    }
}
