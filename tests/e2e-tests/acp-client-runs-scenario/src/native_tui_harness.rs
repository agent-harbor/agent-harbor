// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native TUI Harness Implementation (M12)
//!
//! This module implements the TestHarness trait for Native TUI mode testing,
//! enabling scenario execution through the agent's native terminal interface
//! rather than through the ACP protocol.
//!
//! # Architecture
//!
//! The NativeTuiHarness uses:
//! - **PTY (pseudo-terminal)**: Spawns the agent in a PTY for native TUI interaction
//! - **LLM API Proxy**: Plays back scenario responses via the LLM API
//! - **Session File Watcher**: Monitors the agent's session file for events
//! - **Event Conversion**: Converts SessionFileEvents to TestEvents
//!
//! # Key Differences from ACP Client Harness
//!
//! Unlike the AcpClientHarness which communicates directly with agents via ACP:
//! - Agent runs in Native TUI mode (not ACP mode)
//! - Input is sent via PTY stdin (simulating terminal keyboard input)
//! - Events are captured by watching the agent's session file
//! - No direct ACP JSON-RPC communication
//!
//! # Event Flow
//!
//! ```text
//! User Prompt → PTY stdin → Agent (Native TUI Mode)
//!                               │
//!                               ├── LLM API Proxy (scenario playback)
//!                               │
//!                               └── Session File
//!                                      │
//!                                      ▼
//!                               SessionFileWatcher
//!                                      │
//!                                      ▼
//!                               SessionFileEvent → TestEvent
//! ```
//!
//! # Usage
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
//! use acp_client_runs_scenario::agent_types::AgentType;
//! use std::path::PathBuf;
//!
//! let harness = NativeTuiHarnessBuilder::new(PathBuf::from("scenario.yaml"))
//!     .agent_type(AgentType::OpenCode)
//!     .working_dir(PathBuf::from("/tmp/test"))
//!     .build()
//!     .await?;
//!
//! let events = harness.send_prompt("Create a hello world file").await?;
//! ```

use crate::agent_types::AgentType;
use crate::config_gen;
use crate::proxy_handle::ProxyHandle;
use crate::test_harness::{TestEvent, TestHarness, TestState};
use agent_client_protocol::StopReason;
use ah_agents::output_matchers::{AgentOutputMatcher, get_matcher_for_agent};
use ah_agents::session_watchers::{
    SessionEntryType, SessionFileEvent, SessionFileWatcher, create_watcher_for_path,
};
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, info, trace, warn};

/// Default terminal size for the PTY
const DEFAULT_COLS: u16 = 120;
const DEFAULT_ROWS: u16 = 40;

/// Default timeout for operations
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Default idle timeout after the last event
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Native TUI harness implementation.
///
/// This harness tests scenario execution through the agent's native terminal
/// interface, using a PTY for input and session file watching for event capture.
///
/// # Thread Safety
///
/// The PTY types (MasterPty, Write) are not `Sync`, so they are wrapped in
/// `Mutex` to enable the `TestHarness` trait's `Send + Sync` bounds.
pub struct NativeTuiHarness {
    /// Agent type being tested
    agent_type: AgentType,

    /// Loaded scenario
    #[allow(dead_code)]
    scenario: Scenario,

    /// Path to the scenario file
    scenario_path: PathBuf,

    /// Working directory for the test
    working_dir: PathBuf,

    /// Timeout for operations
    timeout: Duration,

    /// Idle timeout after the last event
    idle_timeout: Duration,

    /// LLM API Proxy handle (if using proxy)
    proxy: Mutex<Option<ProxyHandle>>,

    /// Proxy port
    proxy_port: u16,

    /// PTY master handle (wrapped in Mutex for Sync bound)
    pty_master: Mutex<Option<Box<dyn MasterPty + Send>>>,

    /// PTY child process (wrapped in Mutex for Sync bound)
    pty_child: Mutex<Option<Box<dyn Child + Send + Sync>>>,

    /// PTY writer for sending input (wrapped in Mutex for Sync bound)
    pty_writer: Mutex<Option<Box<dyn Write + Send>>>,

    /// PTY reader for capturing output (wrapped in Mutex for Sync bound)
    pty_reader: Mutex<Option<Box<dyn Read + Send>>>,

    /// Session file watcher (wrapped in Mutex for Sync bound)
    session_watcher: Mutex<Option<Box<dyn SessionFileWatcher>>>,

    /// Event receiver from session watcher (wrapped in tokio::sync::Mutex for async)
    event_rx: tokio::sync::Mutex<Option<mpsc::Receiver<SessionFileEvent>>>,

    /// Accumulated events from all prompts
    all_events: Mutex<Vec<TestEvent>>,

    /// Last stop reason observed
    last_stop_reason: Mutex<Option<StopReason>>,

    /// Whether the harness has been initialized
    initialized: Arc<AtomicBool>,

    /// Whether to capture terminal output for output matcher comparison
    capture_terminal_output: bool,

    /// Captured terminal output lines (for output matcher processing)
    captured_output: Mutex<Vec<String>>,

    /// Output matcher for parsing terminal output (optional)
    output_matcher: Option<Box<dyn AgentOutputMatcher>>,
}

impl NativeTuiHarness {
    /// Create a new NativeTuiHarness.
    #[allow(clippy::too_many_arguments)]
    fn new(
        agent_type: AgentType,
        scenario: Scenario,
        scenario_path: PathBuf,
        working_dir: PathBuf,
        timeout: Duration,
        idle_timeout: Duration,
        proxy_port: u16,
        capture_terminal_output: bool,
    ) -> Self {
        // Get output matcher if capture is enabled
        let output_matcher = if capture_terminal_output {
            get_matcher_for_agent(&agent_type.to_ah_core_type())
        } else {
            None
        };

        Self {
            agent_type,
            scenario,
            scenario_path,
            working_dir,
            timeout,
            idle_timeout,
            proxy: Mutex::new(None),
            proxy_port,
            pty_master: Mutex::new(None),
            pty_child: Mutex::new(None),
            pty_writer: Mutex::new(None),
            pty_reader: Mutex::new(None),
            session_watcher: Mutex::new(None),
            event_rx: tokio::sync::Mutex::new(None),
            all_events: Mutex::new(Vec::new()),
            last_stop_reason: Mutex::new(None),
            initialized: Arc::new(AtomicBool::new(false)),
            capture_terminal_output,
            captured_output: Mutex::new(Vec::new()),
            output_matcher,
        }
    }

    /// Check if terminal output capture is enabled.
    pub fn is_output_capture_enabled(&self) -> bool {
        self.capture_terminal_output
    }

    /// Get events derived from terminal output using the output matcher.
    ///
    /// This method processes the captured terminal output through the output
    /// matcher and converts detected patterns to TestEvents. This provides
    /// a secondary event source that can be compared against session watcher
    /// events for parity testing.
    ///
    /// # Returns
    ///
    /// A vector of TestEvents derived from terminal output patterns.
    /// Returns an empty vector if output capture is not enabled.
    pub fn get_output_matcher_events(&self) -> Vec<TestEvent> {
        if !self.capture_terminal_output {
            return Vec::new();
        }

        let matcher = match &self.output_matcher {
            Some(m) => m,
            None => return Vec::new(),
        };

        let lines = self.captured_output.lock().unwrap();
        let mut events = Vec::new();
        let mut current_tool: Option<(String, String)> = None; // (tool_name, accumulated_output)

        for line in lines.iter() {
            // Check if this line starts a new tool
            if let Some(tool_name) = matcher.is_tool_start(line) {
                // If we had a previous tool, emit its result
                if let Some((prev_name, output)) = current_tool.take() {
                    events.push(TestEvent::ToolResult {
                        name: prev_name,
                        output,
                        execution_id: format!("output-matcher-{}", events.len()),
                        ts: Utc::now(),
                    });
                }

                // Start tracking this tool
                events.push(TestEvent::ToolUse {
                    name: tool_name.clone(),
                    args: serde_json::Value::Null,
                    execution_id: format!("output-matcher-{}", events.len()),
                    ts: Utc::now(),
                });
                current_tool = Some((tool_name, String::new()));
            } else if let Some((ref tool_name, ref mut output)) = current_tool {
                // Check if this ends the tool
                if matcher.is_tool_end(line, tool_name) {
                    // Emit the tool result
                    events.push(TestEvent::ToolResult {
                        name: tool_name.clone(),
                        output: std::mem::take(output),
                        execution_id: format!("output-matcher-{}", events.len()),
                        ts: Utc::now(),
                    });
                    current_tool = None;
                } else if matcher.is_tool_output(line) {
                    // Accumulate tool output
                    if !output.is_empty() {
                        output.push('\n');
                    }
                    output.push_str(line);
                }
            } else if matcher.is_agent_message(line) {
                // This is an agent message
                if let Some(content) = matcher.extract_message_content(line) {
                    events.push(TestEvent::Text {
                        content,
                        ts: Utc::now(),
                    });
                }
            }
        }

        // Handle any remaining tool output
        if let Some((tool_name, output)) = current_tool {
            events.push(TestEvent::ToolResult {
                name: tool_name,
                output,
                execution_id: format!("output-matcher-{}", events.len()),
                ts: Utc::now(),
            });
        }

        events
    }

    /// Get the raw captured terminal output lines.
    ///
    /// This is useful for debugging and detailed analysis of what was
    /// captured from the terminal.
    pub fn get_captured_output(&self) -> Vec<String> {
        self.captured_output.lock().unwrap().clone()
    }

    /// Initialize the harness (spawn proxy and agent).
    async fn initialize(&self) -> Result<()> {
        if self.initialized.load(Ordering::Relaxed) {
            return Ok(());
        }

        info!(
            "Initializing NativeTuiHarness for agent {:?}",
            self.agent_type
        );

        // Start the LLM API Proxy if needed
        if self.agent_type.requires_proxy() {
            self.start_proxy().await?;
        }

        // Spawn the agent in native TUI mode
        self.spawn_agent_pty().await?;

        // Start the session file watcher
        self.start_session_watcher().await?;

        self.initialized.store(true, Ordering::Relaxed);

        info!("NativeTuiHarness initialized successfully");
        Ok(())
    }

    /// Start the LLM API Proxy in test-server mode.
    async fn start_proxy(&self) -> Result<()> {
        info!(
            "Starting LLM API Proxy on port {} with scenario: {}",
            self.proxy_port,
            self.scenario_path.display()
        );

        // Convert tokio::process::Command to a std Command for ProxyHandle
        let mut std_cmd = tokio::process::Command::new("llm-api-proxy");
        std_cmd
            .arg("test-server")
            .arg("--port")
            .arg(self.proxy_port.to_string())
            .arg("--scenario-file")
            .arg(&self.scenario_path)
            .arg("--agent-type")
            .arg(self.agent_type.proxy_agent_type());

        // Spawn the proxy
        let proxy =
            ProxyHandle::spawn(std_cmd, self.proxy_port, self.scenario_path.clone()).await?;

        // Wait for proxy to be ready
        proxy.wait_ready().await?;

        info!("LLM API Proxy ready on port {}", self.proxy_port);
        *self.proxy.lock().unwrap() = Some(proxy);

        Ok(())
    }

    /// Spawn the agent in native TUI mode using a PTY.
    async fn spawn_agent_pty(&self) -> Result<()> {
        info!("Spawning agent {:?} in native TUI mode", self.agent_type);

        // Create PTY
        let pty_system = portable_pty::native_pty_system();
        let pty_size = PtySize {
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
            pixel_width: 0,
            pixel_height: 0,
        };

        let pair = pty_system.openpty(pty_size).context("Failed to create PTY")?;

        // Build the command based on agent type
        let mut cmd = self.build_agent_command()?;

        // Set the current directory
        cmd.cwd(&self.working_dir);

        // Spawn the child process
        let child = pair.slave.spawn_command(cmd).context("Failed to spawn agent in PTY")?;

        info!(
            "Agent spawned in PTY (cols={}, rows={})",
            DEFAULT_COLS, DEFAULT_ROWS
        );

        // Take the writer for sending input
        let writer = pair.master.take_writer().context("Failed to get PTY writer")?;

        // Optionally take the reader for capturing output
        if self.capture_terminal_output {
            let reader = pair.master.try_clone_reader().context("Failed to get PTY reader")?;
            *self.pty_reader.lock().unwrap() = Some(reader);
        }

        *self.pty_master.lock().unwrap() = Some(pair.master);
        *self.pty_child.lock().unwrap() = Some(child);
        *self.pty_writer.lock().unwrap() = Some(writer);

        // Give the agent time to start up
        tokio::time::sleep(Duration::from_millis(500)).await;

        // If capturing output, start reading from the PTY
        if self.capture_terminal_output {
            self.drain_pty_output();
        }

        Ok(())
    }

    /// Drain available output from the PTY and store it.
    ///
    /// This method reads any available output from the PTY reader without
    /// blocking and stores it for later processing by the output matcher.
    fn drain_pty_output(&self) {
        let mut reader_guard = self.pty_reader.lock().unwrap();
        if let Some(ref mut reader) = *reader_guard {
            let mut buffer = [0u8; 4096];
            loop {
                // Try to read without blocking
                match reader.read(&mut buffer) {
                    Ok(0) => break, // EOF
                    Ok(n) => {
                        let text = String::from_utf8_lossy(&buffer[..n]);
                        let mut output = self.captured_output.lock().unwrap();
                        for line in text.lines() {
                            trace!("Captured PTY line: {}", line);
                            output.push(line.to_string());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => {
                        trace!("Error reading PTY: {}", e);
                        break;
                    }
                }
            }
        }
    }

    /// Build the command for launching the agent in native TUI mode.
    fn build_agent_command(&self) -> Result<CommandBuilder> {
        let mut cmd = CommandBuilder::new(self.agent_type.binary_name());

        // Configure based on agent type
        // Note: We do NOT use acp_args() here because we want native TUI mode
        match self.agent_type {
            AgentType::OpenCode => {
                // OpenCode native TUI mode - no arguments needed
                // Configure via environment variables
                let api_style = self.agent_type.preferred_api_style();
                let config_path = config_gen::generate_opencode_config_with_options(
                    &self.working_dir,
                    &config_gen::ConfigOptions::new()
                        .with_proxy_port(self.proxy_port)
                        .with_session_id(uuid::Uuid::new_v4().to_string())
                        .with_api_style(api_style),
                )
                .context("Failed to generate OpenCode config")?;

                cmd.env("OPENCODE_CONFIG", config_path.to_string_lossy().as_ref());
            }
            AgentType::Codex => {
                // Codex native mode
                let base_url = format!("http://localhost:{}/v1", self.proxy_port);
                cmd.env("OPENAI_BASE_URL", &base_url);
                cmd.env("CODEX_API_KEY", "test-session");
            }
            AgentType::ClaudeCode => {
                // Claude Code native mode - use native `claude` binary
                // Note: claude-code-acp is the ACP wrapper, native is just `claude`
                let base_url = format!("http://localhost:{}", self.proxy_port);
                cmd = CommandBuilder::new("claude");
                cmd.env("ANTHROPIC_BASE_URL", &base_url);
                cmd.env("ANTHROPIC_API_KEY", "test-session");
            }
            AgentType::Goose => {
                // Goose native mode
                let host = format!("http://localhost:{}", self.proxy_port);
                cmd.env("GOOSE_PROVIDER", "openai");
                cmd.env("GOOSE_MODEL", "gpt-4o");
                cmd.env("OPENAI_HOST", &host);
                cmd.env("OPENAI_API_KEY", "test-session");
            }
            AgentType::MockAgent => {
                // MockAgent doesn't have a native TUI mode
                anyhow::bail!("MockAgent does not support native TUI mode");
            }
        }

        Ok(cmd)
    }

    /// Start the session file watcher.
    async fn start_session_watcher(&self) -> Result<()> {
        // Determine the session file path based on agent type
        let session_path = self.get_session_file_path()?;

        info!(
            "Starting session file watcher for: {}",
            session_path.display()
        );

        // Create the watcher
        let (mut watcher, agent_type) = create_watcher_for_path(&session_path)
            .await
            .context("Failed to create session watcher")?;

        debug!("Created watcher for agent type: {:?}", agent_type);

        // Start watching (from end to only get new events)
        let rx = watcher.start(true).await.context("Failed to start session watcher")?;

        *self.session_watcher.lock().unwrap() = Some(watcher);
        *self.event_rx.lock().await = Some(rx);

        Ok(())
    }

    /// Get the expected session file path for the agent.
    fn get_session_file_path(&self) -> Result<PathBuf> {
        // Session file locations vary by agent
        // See: crates/ah-agents/src/session_watchers/mod.rs for patterns
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());

        let path = match self.agent_type {
            AgentType::OpenCode => {
                // OpenCode: ~/.local/share/opencode/sessions/<session-id>.json
                // Since we don't know the session ID, we'll need to watch the directory
                // For now, we'll use a pattern that the watcher will find
                PathBuf::from(&home).join(".local/share/opencode/sessions")
            }
            AgentType::ClaudeCode => {
                // Claude Code: ~/.claude/projects/<encoded-path>/<session-id>.jsonl
                // The path encoding is based on the working directory
                let encoded_path = self
                    .working_dir
                    .to_string_lossy()
                    .replace('/', "-")
                    .trim_start_matches('-')
                    .to_string();
                PathBuf::from(&home).join(".claude/projects").join(encoded_path)
            }
            AgentType::Codex => {
                // Codex: ~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl
                let now = chrono::Utc::now();
                PathBuf::from(&home).join(".codex/sessions").join(format!(
                    "{}/{:02}/{:02}",
                    now.format("%Y"),
                    now.format("%m"),
                    now.format("%d")
                ))
            }
            AgentType::Goose => {
                // Goose: ~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl
                PathBuf::from(&home).join(".local/share/goose/sessions")
            }
            AgentType::MockAgent => {
                anyhow::bail!("MockAgent does not have a session file");
            }
        };

        Ok(path)
    }

    /// Send input to the agent via PTY.
    fn send_pty_input(&self, input: &str) -> Result<()> {
        let mut writer_guard = self.pty_writer.lock().unwrap();
        if let Some(ref mut writer) = *writer_guard {
            // Write the input followed by Enter
            writeln!(writer, "{}", input).context("Failed to write to PTY")?;
            writer.flush().context("Failed to flush PTY")?;
            debug!("Sent input to PTY: {}", input);
            Ok(())
        } else {
            anyhow::bail!("PTY writer not available");
        }
    }

    /// Collect events from the session watcher.
    async fn collect_events(&self) -> Result<Vec<TestEvent>> {
        let mut rx_guard = self.event_rx.lock().await;
        let rx = rx_guard.as_mut().context("Event receiver not available")?;

        let mut events = Vec::new();
        let start = Instant::now();
        let mut last_event_at = start;
        let mut saw_event = false;

        info!(
            "Collecting events with timeout: {:?}, idle_timeout: {:?}",
            self.timeout, self.idle_timeout
        );

        let overall_deadline = start + self.timeout;

        loop {
            let now = Instant::now();
            let idle_deadline = if saw_event {
                last_event_at + self.idle_timeout
            } else {
                overall_deadline
            };
            let next_deadline = std::cmp::min(overall_deadline, idle_deadline);

            if now >= next_deadline {
                if now >= overall_deadline {
                    warn!(
                        "Overall timeout reached while collecting events ({}ms elapsed)",
                        start.elapsed().as_millis()
                    );
                } else {
                    info!(
                        "Idle timeout reached after last event ({}ms since last event)",
                        last_event_at.elapsed().as_millis()
                    );
                }
                break;
            }

            let wait_duration = next_deadline.saturating_duration_since(now);
            let event_result = tokio::time::timeout(wait_duration, rx.recv()).await;

            match event_result {
                Ok(Some(session_event)) => {
                    let now = Instant::now();
                    debug!(
                        "Received session event: {:?} ({}ms since last)",
                        session_event.entry_type,
                        now.duration_since(last_event_at).as_millis()
                    );
                    last_event_at = now;
                    saw_event = true;

                    // Drain PTY output if capturing
                    if self.capture_terminal_output {
                        self.drain_pty_output();
                    }

                    // Convert SessionFileEvent to TestEvent
                    if let Some(test_event) = Self::convert_session_event(&session_event) {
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
                Ok(None) => {
                    info!("Session watcher channel closed");
                    break;
                }
                Err(_) => {
                    // Timeout, drain PTY output if capturing
                    if self.capture_terminal_output {
                        self.drain_pty_output();
                    }
                    continue;
                }
            }
        }

        info!("Collected {} events", events.len());
        Ok(events)
    }

    /// Convert a SessionFileEvent to a TestEvent.
    fn convert_session_event(event: &SessionFileEvent) -> Option<TestEvent> {
        let ts = event.detected_at;

        match &event.entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                if *is_thinking {
                    Some(TestEvent::Thinking {
                        content: content.clone(),
                        ts,
                    })
                } else {
                    Some(TestEvent::Text {
                        content: content.clone(),
                        ts,
                    })
                }
            }
            SessionEntryType::UserMessage { .. } => {
                // We don't emit user messages as test events
                None
            }
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => Some(TestEvent::ToolUse {
                name: tool_name.clone(),
                args: args.clone(),
                execution_id: tool_id.clone().unwrap_or_else(|| event.event_id.clone()),
                ts,
            }),
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error: _,
            } => Some(TestEvent::ToolResult {
                name: String::new(), // Session file doesn't include tool name in result
                output: content.clone(),
                execution_id: tool_id.clone(),
                ts,
            }),
            SessionEntryType::SessionHeader { .. } => {
                // Session headers are metadata, not test events
                None
            }
            SessionEntryType::Unknown { description } => {
                debug!("Unknown session entry: {}", description);
                None
            }
        }
    }

    /// Kill the agent process.
    async fn kill_agent(&self) -> Result<()> {
        let mut child_guard = self.pty_child.lock().unwrap();
        if let Some(ref mut child) = *child_guard {
            debug!("Killing agent process");
            child.kill().context("Failed to kill agent")?;
        }
        *child_guard = None;
        *self.pty_master.lock().unwrap() = None;
        *self.pty_writer.lock().unwrap() = None;
        *self.pty_reader.lock().unwrap() = None;
        Ok(())
    }

    /// Stop the session watcher.
    async fn stop_watcher(&self) -> Result<()> {
        // Take the watcher out of the mutex to avoid holding the lock across await
        let watcher = self.session_watcher.lock().unwrap().take();
        if let Some(mut watcher) = watcher {
            debug!("Stopping session watcher");
            watcher.stop().await.ok();
        }
        *self.event_rx.lock().await = None;
        Ok(())
    }

    /// Kill the proxy.
    async fn kill_proxy(&self) -> Result<()> {
        // Take the proxy out of the mutex to avoid holding the lock across await
        let proxy = self.proxy.lock().unwrap().take();
        if let Some(proxy) = proxy {
            debug!("Killing LLM API Proxy");
            proxy.kill().await.ok();
        }
        Ok(())
    }
}

#[async_trait(?Send)]
impl TestHarness for NativeTuiHarness {
    async fn send_prompt(&mut self, prompt: &str) -> Result<Vec<TestEvent>> {
        info!("NativeTuiHarness: send_prompt({})", prompt);

        // Ensure harness is initialized
        self.initialize().await?;

        // Send the prompt to the agent via PTY
        self.send_pty_input(prompt)?;

        // Wait a moment for the agent to start processing
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Collect events from the session watcher
        let events = self.collect_events().await?;

        // Store events
        self.all_events.lock().unwrap().extend(events.clone());

        // Extract stop reason from final status if present
        if let Some(TestEvent::Status { state, .. }) = events.last() {
            *self.last_stop_reason.lock().unwrap() = Some(match state {
                TestState::Completed => StopReason::EndTurn,
                TestState::Failed => StopReason::EndTurn,
                TestState::Cancelled => StopReason::Cancelled,
                _ => StopReason::EndTurn,
            });
        }

        Ok(events)
    }

    async fn inject_tool_result(&mut self, tool_id: &str, result: &str) -> Result<()> {
        info!(
            "NativeTuiHarness: inject_tool_result({}, {})",
            tool_id, result
        );

        // In native TUI mode, tool results are typically handled automatically
        // by the agent. If manual injection is needed, we'd need to send
        // specific keystrokes or commands to the PTY.
        warn!("NativeTuiHarness: Tool result injection in native TUI mode is agent-specific");

        // For now, we don't support manual tool result injection
        // The agent should handle tool execution autonomously
        Ok(())
    }

    fn last_stop_reason(&self) -> Option<StopReason> {
        *self.last_stop_reason.lock().unwrap()
    }

    async fn cleanup(&mut self) -> Result<()> {
        info!("NativeTuiHarness: cleanup");

        // Stop the session watcher first
        self.stop_watcher().await?;

        // Kill the agent
        self.kill_agent().await?;

        // Kill the proxy
        self.kill_proxy().await?;

        self.initialized.store(false, Ordering::Relaxed);

        info!("NativeTuiHarness cleanup complete");
        Ok(())
    }
}

/// Builder for NativeTuiHarness.
pub struct NativeTuiHarnessBuilder {
    scenario_path: PathBuf,
    agent_type: AgentType,
    working_dir: Option<PathBuf>,
    timeout: Duration,
    idle_timeout: Duration,
    proxy_port: Option<u16>,
    capture_terminal_output: bool,
}

impl NativeTuiHarnessBuilder {
    /// Create a new builder with the scenario path.
    pub fn new(scenario_path: PathBuf) -> Self {
        Self {
            scenario_path,
            agent_type: AgentType::OpenCode,
            working_dir: None,
            timeout: DEFAULT_TIMEOUT,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            proxy_port: None,
            capture_terminal_output: false,
        }
    }

    /// Set the agent type.
    pub fn agent_type(mut self, agent_type: AgentType) -> Self {
        self.agent_type = agent_type;
        self
    }

    /// Set the working directory.
    pub fn working_dir(mut self, dir: PathBuf) -> Self {
        self.working_dir = Some(dir);
        self
    }

    /// Set the timeout.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Set the idle timeout.
    pub fn idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    /// Set the proxy port.
    pub fn proxy_port(mut self, port: u16) -> Self {
        self.proxy_port = Some(port);
        self
    }

    /// Enable terminal output capture for output matcher comparison.
    ///
    /// When enabled, the harness will capture terminal output and make it
    /// available for processing through the output matcher. This is useful
    /// for parity testing between session watcher events and output matcher
    /// events.
    pub fn capture_terminal_output(mut self, capture: bool) -> Self {
        self.capture_terminal_output = capture;
        self
    }

    /// Build the harness.
    pub async fn build(self) -> Result<NativeTuiHarness> {
        // Load scenario
        let scenario =
            Scenario::from_file(&self.scenario_path).context("Failed to load scenario")?;

        // Determine working directory
        let working_dir = self
            .working_dir
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        // Find an available port for the proxy
        let proxy_port = self.proxy_port.unwrap_or_else(|| {
            // Find a random available port
            portpicker::pick_unused_port().unwrap_or(18090)
        });

        Ok(NativeTuiHarness::new(
            self.agent_type,
            scenario,
            self.scenario_path,
            working_dir,
            self.timeout,
            self.idle_timeout,
            proxy_port,
            self.capture_terminal_output,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Tests NativeTuiHarnessBuilder sets agent type and timeout.
    #[tokio::test]
    async fn test_native_tui_harness_builder() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = PathBuf::from("tests/scenarios/e2e/simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::OpenCode)
            .working_dir(temp_dir.path().to_path_buf())
            .timeout(Duration::from_secs(10))
            .idle_timeout(Duration::from_secs(2))
            .proxy_port(18099)
            .build()
            .await?;

        assert_eq!(harness.agent_type, AgentType::OpenCode);
        assert_eq!(harness.timeout, Duration::from_secs(10));
        assert_eq!(harness.idle_timeout, Duration::from_secs(2));
        assert_eq!(harness.proxy_port, 18099);
        assert!(harness.working_dir.exists());

        Ok(())
    }

    /// Verifies MockAgent is rejected for native TUI mode.
    #[tokio::test]
    async fn test_mock_agent_not_supported() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = PathBuf::from("tests/scenarios/e2e/simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::MockAgent)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;

        // Trying to initialize should fail (initialize is &self, not &mut self)
        let result = harness.initialize().await;
        assert!(
            result.is_err(),
            "MockAgent should not support native TUI mode"
        );

        Ok(())
    }
}
