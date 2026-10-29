// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal/create interception logic for ACP agents.
//!
//! This module consolidates the duplicated terminal/create interception logic that was
//! previously scattered across `access_point.rs` and `acp_session.rs`. It provides a
//! single, testable implementation that:
//!
//! 1. Detects terminal/create requests from ACP messages
//! 2. Executes the command via TerminalCommandExecutor
//! 3. Rewrites the response to use a follower command
//! 4. Generates SessionEvent for event tracking
//!
//! # Usage
//!
//! ```no_run
//! use ah_agents::terminal_interceptor::intercept_terminal_create;
//! use ah_agents::terminal_executor::TerminalCommandExecutor;
//! use serde_json::json;
//! use std::path::PathBuf;
//!
//! # async fn example(mut executor: TerminalCommandExecutor) -> anyhow::Result<()> {
//! let message = json!({
//!     "jsonrpc": "2.0",
//!     "id": 1,
//!     "method": "terminal/create",
//!     "params": {
//!         "command": "echo",
//!         "args": ["hello"]
//!     }
//! });
//!
//! let session_id = "sess-123";
//! let working_dir = PathBuf::from("/workspace");
//!
//! if let Some(result) = intercept_terminal_create(
//!     &message,
//!     &mut executor,
//!     session_id,
//!     &working_dir,
//! ).await {
//!     match result {
//!         Ok(intercept_result) => {
//!             // Send rewritten response to client
//!             // Emit event to task manager
//!             // Start monitoring for completion
//!         }
//!         Err(err) => {
//!             // Handle execution error
//!         }
//!     }
//! }
//! # Ok(())
//! # }
//! ```

use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

use crate::message_rewriter::MessageRewriter;
use crate::terminal_executor::TerminalCommandExecutor;

/// Result of intercepting a terminal/create request.
///
/// Contains all the information needed to handle the interception:
/// - The execution ID for tracking
/// - The socket path for follower attachment
/// - Handler-specific data (SessionEvent for session, rewritten params for access_point)
#[derive(Debug, Clone)]
pub struct TerminalInterceptResult {
    /// The execution ID assigned to this terminal
    pub execution_id: String,
    /// Path to the session socket for follower attachment
    pub socket_path: PathBuf,
    /// Handler-specific data returned by on_execution_start
    /// - For SessionHandler: Contains SessionEvent as JSON
    /// - For AccessPointHandler: Contains rewritten params
    pub handler_data: Option<Value>,
}

/// Errors that can occur during terminal interception.
#[derive(Debug, Clone)]
pub enum TerminalInterceptError {
    /// The terminal executor failed to start the command
    ExecutorError(String),
    /// The request was malformed or invalid
    InvalidRequest(String),
}

impl std::fmt::Display for TerminalInterceptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TerminalInterceptError::ExecutorError(msg) => {
                write!(f, "Terminal executor error: {}", msg)
            }
            TerminalInterceptError::InvalidRequest(msg) => {
                write!(f, "Invalid terminal/create request: {}", msg)
            }
        }
    }
}

impl std::error::Error for TerminalInterceptError {}

/// Trait for handling terminal interception events.
///
/// Different clients (access_point, acp_session, TUI) need to handle terminal
/// creation and completion differently. This trait allows each client to customize
/// the behavior while sharing the core interception logic.
///
/// # Implementations
///
/// - `SessionHandler`: Emits SessionEvents for AcpAgentSession
/// - `AccessPointHandler`: Builds follower command responses for access_point
/// - `TuiHandler`: Delegates to local execution for TUI clients (future)
#[async_trait]
pub trait TerminalInterceptionHandler: Send {
    /// Called when a terminal execution starts successfully.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session ID for this terminal
    /// * `execution_id` - The unique execution ID assigned to this terminal
    /// * `socket_path` - Path to the session socket for follower attachment
    /// * `command` - The full command string that was executed
    /// * `cwd` - The working directory where the command is executing
    ///
    /// # Returns
    ///
    /// An optional value to be used by the caller. The type depends on the handler:
    /// - `SessionHandler`: Returns `Some(SessionEvent)` to emit
    /// - `AccessPointHandler`: Returns `Some(Value)` with rewritten response
    /// - Returns `None` if no action is needed
    async fn on_execution_start(
        &mut self,
        session_id: &str,
        execution_id: &str,
        socket_path: &Path,
        command: &str,
        cwd: &Path,
    ) -> Option<Value>;

    /// Called when a terminal execution completes.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session ID for this terminal
    /// * `execution_id` - The execution ID that completed
    /// * `exit_code` - The exit code of the process (if available)
    /// * `stats` - Output statistics from the terminal execution
    ///
    /// # Returns
    ///
    /// An optional value to be used by the caller. The type depends on the handler:
    /// - `SessionHandler`: Returns `Some(SessionEvent)` to emit
    /// - `AccessPointHandler`: Returns `None` (completion handled internally)
    async fn on_execution_complete(
        &mut self,
        session_id: &str,
        execution_id: &str,
        exit_code: Option<i32>,
        stats: ah_core::task_manager::OutputStats,
    ) -> Option<Value>;
}

/// Handler for AcpAgentSession - emits SessionEvents.
///
/// This handler is used by `AcpAgentSession` to emit `SandboxCommandStarted`
/// and `SandboxCommandCompleted` events for terminal executions.
pub struct SessionHandler;

#[async_trait]
impl TerminalInterceptionHandler for SessionHandler {
    async fn on_execution_start(
        &mut self,
        _session_id: &str,
        execution_id: &str,
        socket_path: &Path,
        command: &str,
        cwd: &Path,
    ) -> Option<Value> {
        // Build SessionEvent as JSON Value
        let event = json!({
            "type": "SandboxCommandStarted",
            "execution_id": execution_id,
            "command": command,
            "cwd": cwd.to_string_lossy(),
            "session_socket_path": socket_path.to_string_lossy(),
            "ts": Utc::now().to_rfc3339(),
        });
        Some(event)
    }

    async fn on_execution_complete(
        &mut self,
        _session_id: &str,
        execution_id: &str,
        exit_code: Option<i32>,
        stats: ah_core::task_manager::OutputStats,
    ) -> Option<Value> {
        // Build SessionEvent as JSON Value
        let event = json!({
            "type": "SandboxCommandCompleted",
            "execution_id": execution_id,
            "exit_code": exit_code,
            "signal": null,
            "stats": {
                "stdout_bytes": stats.stdout_bytes,
                "stderr_bytes": stats.stderr_bytes,
                "total_lines": stats.total_lines,
                "estimated_tokens": stats.estimated_tokens,
            },
            "pipeline_status": null,
            "ts": Utc::now().to_rfc3339(),
        });
        Some(event)
    }
}

/// Handler for access_point - builds follower command responses.
///
/// This handler is used by `access_point.rs` to rewrite terminal/create requests
/// to use the follower command mechanism. The response is returned as a JSON-RPC
/// message that can be sent directly to the client.
pub struct AccessPointHandler {
    follower_command: PathBuf,
}

impl AccessPointHandler {
    /// Create a handler that launches followers with this exact executable.
    ///
    /// An absolute path keeps the recorder and follower on the same protocol
    /// revision. A bare `ah` would be resolved by the downstream ACP client's
    /// `PATH`, which can select an older installation that cannot decode newer
    /// session-socket frames.
    pub fn with_follower_command(command: impl Into<PathBuf>) -> Self {
        Self {
            follower_command: command.into(),
        }
    }

    /// Create a handler using the access point's own executable.
    pub fn new() -> Self {
        Self::with_follower_command(std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ah")))
    }
}

impl Default for AccessPointHandler {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl TerminalInterceptionHandler for AccessPointHandler {
    async fn on_execution_start(
        &mut self,
        session_id: &str,
        execution_id: &str,
        socket_path: &Path,
        command: &str,
        _cwd: &Path,
    ) -> Option<Value> {
        // Build rewritten params with follower command for access_point
        // This matches the format used in access_point.rs lines 498-511
        Some(json!({
            "command": self.follower_command.to_string_lossy(),
            "args": [
                "show-sandbox-execution",
                command,
                "--id",
                execution_id,
                "--session",
                session_id,
                "--session-socket",
                socket_path.to_string_lossy()
            ]
        }))
    }

    async fn on_execution_complete(
        &mut self,
        _session_id: &str,
        _execution_id: &str,
        _exit_code: Option<i32>,
        _stats: ah_core::task_manager::OutputStats,
    ) -> Option<Value> {
        // Access point doesn't need to handle completion explicitly
        // (completion is monitored in the background)
        None
    }
}

/// Intercept and execute a terminal/create request with a custom handler.
///
/// This function checks if the given JSON-RPC message is a terminal/create request.
/// If it is, it executes the command via the terminal executor and calls the handler
/// to process the execution start event.
///
/// # Arguments
///
/// * `message` - The JSON-RPC message to potentially intercept
/// * `executor` - The terminal executor to use for command execution
/// * `session_id` - The session ID for event tracking
/// * `working_dir` - The working directory to use for command execution
/// * `handler` - The handler to process execution events
///
/// # Returns
///
/// * `None` - If the message is not a terminal/create request
/// * `Some(Ok(result))` - If the interception succeeded
/// * `Some(Err(error))` - If the interception failed
///
/// # Example
///
/// ```no_run
/// # use ah_agents::terminal_interceptor::{intercept_terminal_create_with_handler, SessionHandler};
/// # use ah_agents::terminal_executor::TerminalCommandExecutor;
/// # use serde_json::json;
/// # use std::path::PathBuf;
/// # async fn example(mut executor: TerminalCommandExecutor) -> anyhow::Result<()> {
/// let message = json!({
///     "jsonrpc": "2.0",
///     "id": 1,
///     "method": "terminal/create",
///     "params": {
///         "command": "echo",
///         "args": ["hello"]
///     }
/// });
///
/// let mut handler = SessionHandler;
/// match intercept_terminal_create_with_handler(&message, &mut executor, "sess-123", &PathBuf::from("/workspace"), &mut handler).await {
///     Some(Ok(result)) => {
///         println!("Intercepted terminal: {}", result.execution_id);
///     }
///     Some(Err(err)) => {
///         eprintln!("Interception failed: {}", err);
///     }
///     None => {
///         println!("Not a terminal/create request");
///     }
/// }
/// # Ok(())
/// # }
/// ```
pub async fn intercept_terminal_create_with_handler<H: TerminalInterceptionHandler>(
    message: &Value,
    executor: &mut TerminalCommandExecutor,
    session_id: &str,
    working_dir: &Path,
    handler: &mut H,
) -> Option<Result<TerminalInterceptResult, TerminalInterceptError>> {
    // Check if this is a terminal/create request
    if !MessageRewriter::is_terminal_create(message) {
        return None;
    }

    // Extract terminal/create parameters
    let params = match MessageRewriter::extract_terminal_create_params(message) {
        Some(p) => p,
        None => {
            return Some(Err(TerminalInterceptError::InvalidRequest(
                "Failed to extract terminal/create parameters".to_string(),
            )));
        }
    };

    // Build full command string for display
    let full_command = if params.args.is_empty() {
        params.command.clone()
    } else {
        format!("{} {}", params.command, params.args.join(" "))
    };

    debug!(
        session_id = %session_id,
        command = %full_command,
        cwd = %working_dir.display(),
        "Intercepting terminal/create request"
    );

    // ACP cwd values are workspace-relative. Keep the resolved path for event
    // metadata, but give the executor the original optional value. The executor
    // resolves local relative paths against its local workspace; for a remote
    // command it must instead omit an absent cwd (letting the daemon use its
    // remote `--workdir`) or translate an explicit path inside the local
    // workspace into the corresponding remote-relative cwd.
    let effective_cwd = match params.cwd.as_deref() {
        Some(cwd) if cwd.is_absolute() => cwd.to_path_buf(),
        Some(cwd) => working_dir.join(cwd),
        None => working_dir.to_path_buf(),
    };

    // Execute via TerminalCommandExecutor
    match executor
        .create_terminal(
            &params.command,
            &params.args,
            params.cwd.as_deref(),
            &params.env,
        )
        .await
    {
        Ok((execution_id, socket_path)) => {
            debug!(
                session_id = %session_id,
                execution_id = %execution_id,
                socket_path = %socket_path.display(),
                command = %full_command,
                "Terminal execution started successfully"
            );

            // Call handler to process execution start
            let handler_data = handler
                .on_execution_start(
                    session_id,
                    &execution_id,
                    &socket_path,
                    &full_command,
                    &effective_cwd,
                )
                .await;

            Some(Ok(TerminalInterceptResult {
                execution_id,
                socket_path,
                handler_data,
            }))
        }
        Err(e) => {
            warn!(
                session_id = %session_id,
                command = %full_command,
                error = %e,
                error_chain = %format!("{e:#}"),
                "Terminal executor failed to start command"
            );
            Some(Err(TerminalInterceptError::ExecutorError(format!("{e:#}"))))
        }
    }
}

/// Intercept and execute a terminal/create request (legacy API).
///
/// This is a backward-compatible wrapper that uses `SessionHandler` internally.
/// It's kept for compatibility with existing code (like `acp_session.rs`).
///
/// For new code, prefer using `intercept_terminal_create_with_handler` directly.
pub async fn intercept_terminal_create(
    message: &Value,
    executor: &mut TerminalCommandExecutor,
    session_id: &str,
    working_dir: &Path,
) -> Option<Result<TerminalInterceptResult, TerminalInterceptError>> {
    let mut handler = SessionHandler;
    intercept_terminal_create_with_handler(message, executor, session_id, working_dir, &mut handler)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only called from the `#[cfg(unix)]` tests below (the ones that need a
    // short unix socket dir), so gate the helpers alongside them.
    #[cfg(unix)]
    fn unique_terminal_test_log(test_name: &str) -> PathBuf {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-agents");
        std::fs::create_dir_all(&log_dir).expect("create ah-agents test log directory");
        log_dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()))
    }

    #[cfg(unix)]
    fn log_hint(log_path: &Path) -> String {
        let size = std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("{} ({size} bytes)", log_path.display())
    }

    // Only called from `#[cfg(unix)]` tests below (the sun_path length
    // constraint the fn asserts is unix-specific).
    #[cfg(unix)]
    fn test_socket_tempdir() -> tempfile::TempDir {
        let temp_dir = tempfile::Builder::new()
            .prefix("ahti-")
            .tempdir_in("/tmp")
            .expect("Failed to create short socket temp dir");
        let example_socket = temp_dir.path().join("00000000-0000-0000-0000-000000000000.sock");
        assert!(
            example_socket.to_string_lossy().len() < 100,
            "test socket path must fit Unix sun_path: {}",
            example_socket.display()
        );
        temp_dir
    }

    /// Verifies non-terminal messages return None from intercept.
    #[test]
    #[serial_test::parallel(env)]
    fn test_intercept_non_terminal_returns_none() {
        // Create a non-terminal message
        let message = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-123",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {
                        "type": "text",
                        "text": "Thinking..."
                    }
                }
            }
        });

        // Create a mock executor (won't be used)
        let config = crate::terminal_executor::TerminalExecConfig {
            session_socket_dir: PathBuf::from("/tmp"),
            sandbox_config: None,
            default_cwd: Some(PathBuf::from("/workspace")),
            output_byte_limit: Some(4 * 1024 * 1024),
            session_socket_grace_period: std::time::Duration::from_secs(5),
            pty_cols: 120,
            pty_rows: 40,
            ah_binary: None,
        };
        let mut executor = crate::terminal_executor::TerminalCommandExecutor::new(config);

        // Run the test in a tokio runtime
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let result = intercept_terminal_create(
                &message,
                &mut executor,
                "sess-123",
                &PathBuf::from("/workspace"),
            )
            .await;

            // Should return None for non-terminal messages
            assert!(result.is_none());
        });
    }

    /// Verifies SessionHandler returns SandboxCommandStarted event data.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_handler_on_execution_start() {
        // Create a SessionHandler
        let mut handler = SessionHandler;

        // Create a tokio runtime for testing
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let result = handler
                .on_execution_start(
                    "sess-123",
                    "exec-456",
                    &PathBuf::from("/tmp/sessions/exec-456.sock"),
                    "echo hello",
                    &PathBuf::from("/workspace"),
                )
                .await;

            // Verify handler returned JSON data
            assert!(result.is_some());
            let data = result.unwrap();

            // Verify the structure matches SessionEvent::SandboxCommandStarted
            assert_eq!(
                data.get("type").and_then(|t| t.as_str()),
                Some("SandboxCommandStarted")
            );
            assert_eq!(
                data.get("execution_id").and_then(|e| e.as_str()),
                Some("exec-456")
            );
            assert_eq!(
                data.get("command").and_then(|c| c.as_str()),
                Some("echo hello")
            );
            assert_eq!(data.get("cwd").and_then(|c| c.as_str()), Some("/workspace"));
            assert!(data.get("session_socket_path").is_some());
        });
    }

    #[test]
    #[serial_test::parallel(env)]
    fn terminal_executor_error_display_preserves_context_chain() {
        let error = TerminalInterceptError::ExecutorError(format!(
            "{:#}",
            anyhow::anyhow!("inner").context("outer")
        ));

        assert!(
            error.to_string().contains("outer: inner"),
            "terminal/create startup errors should preserve inner context: {error}"
        );
    }

    /// Verifies AccessPointHandler rewrites params to ah command.
    #[test]
    #[serial_test::parallel(env)]
    fn test_access_point_handler_on_execution_start() {
        // Create an AccessPointHandler
        let follower_command = PathBuf::from("/opt/agent-harbor/bin/ah");
        let mut handler = AccessPointHandler::with_follower_command(&follower_command);

        // Create a tokio runtime for testing
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let result = handler
                .on_execution_start(
                    "sess-123",
                    "exec-456",
                    &PathBuf::from("/tmp/sessions/exec-456.sock"),
                    "echo hello",
                    &PathBuf::from("/workspace"),
                )
                .await;

            // Verify handler returned JSON data
            assert!(result.is_some());
            let data = result.unwrap();

            // Verify the structure matches access_point rewritten params
            assert_eq!(
                data.get("command").and_then(|c| c.as_str()),
                follower_command.to_str()
            );
            let args = data.get("args").and_then(|a| a.as_array()).expect("Missing args");
            assert_eq!(args.len(), 8);
            assert_eq!(args[0].as_str(), Some("show-sandbox-execution"));
            assert_eq!(args[1].as_str(), Some("echo hello"));
            assert_eq!(args[2].as_str(), Some("--id"));
            assert_eq!(args[3].as_str(), Some("exec-456"));
            assert_eq!(args[4].as_str(), Some("--session"));
            assert_eq!(args[5].as_str(), Some("sess-123"));
            assert_eq!(args[6].as_str(), Some("--session-socket"));
            assert_eq!(args[7].as_str(), Some("/tmp/sessions/exec-456.sock"));
        });
    }

    /// Verifies intercept result contains handler-provided data.
    /// Requires Unix PTY support (PassthroughRecorder uses Unix domain sockets and PTY).
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_intercept_result_has_handler_data() {
        // Create a terminal/create message
        let message = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "terminal/create",
            "params": {
                "command": "echo",
                "args": ["hello"],
                "cwd": "/workspace"
            }
        });

        // Create a real executor with a temp directory
        let temp_dir = test_socket_tempdir();
        let config = crate::terminal_executor::TerminalExecConfig {
            session_socket_dir: temp_dir.path().to_path_buf(),
            sandbox_config: None,
            default_cwd: Some(PathBuf::from("/workspace")),
            output_byte_limit: Some(4 * 1024 * 1024),
            session_socket_grace_period: std::time::Duration::from_secs(5),
            pty_cols: 120,
            pty_rows: 40,
            ah_binary: None,
        };
        let mut executor = crate::terminal_executor::TerminalCommandExecutor::new(config);

        // Run the test in a tokio runtime
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let result = intercept_terminal_create(
                &message,
                &mut executor,
                "sess-123",
                &PathBuf::from("/workspace"),
            )
            .await;

            // Should return Some(Ok(...)) for terminal/create messages
            assert!(result.is_some());
            let result = result.unwrap();
            assert!(result.is_ok());

            let intercept_result = result.unwrap();

            // Verify handler_data is present (SessionHandler returns SessionEvent as JSON)
            assert!(intercept_result.handler_data.is_some());
            let handler_data = intercept_result.handler_data.unwrap();

            // Verify the structure matches SessionEvent::SandboxCommandStarted
            assert_eq!(
                handler_data.get("type").and_then(|t| t.as_str()),
                Some("SandboxCommandStarted")
            );
            assert_eq!(
                handler_data.get("execution_id").and_then(|e| e.as_str()),
                Some(intercept_result.execution_id.as_str())
            );
            let command = handler_data.get("command").and_then(|c| c.as_str()).unwrap();
            assert!(command.contains("echo"));
            assert!(command.contains("hello"));
            assert_eq!(
                handler_data.get("cwd").and_then(|c| c.as_str()),
                Some("/workspace")
            );
            assert_eq!(
                handler_data.get("session_socket_path").and_then(|s| s.as_str()),
                Some(intercept_result.socket_path.to_str().unwrap())
            );

            // Cleanup
            executor
                .release(&intercept_result.execution_id)
                .await
                .expect("terminal cleanup must succeed");
        });
    }

    /// A relative ACP cwd is rooted at the session workspace, and launching a
    /// child must not mutate the current directory shared by the host process.
    /// This protects concurrent manager/fleet sessions from redirecting one
    /// another's terminal commands.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn relative_cwd_is_workspace_scoped_without_process_cwd_drift() {
        use std::fmt::Write as _;

        let log_path = unique_terminal_test_log("relative-cwd-workspace-scope");
        let temp_dir = test_socket_tempdir();
        let workspace = temp_dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap_or_else(|error| {
            panic!(
                "create workspace {}: {error}; log={}",
                workspace.display(),
                log_path.display()
            )
        });
        let expected_workspace = workspace.canonicalize().unwrap_or_else(|error| {
            panic!(
                "canonicalize workspace {}: {error}; log={}",
                workspace.display(),
                log_path.display()
            )
        });
        let original_process_cwd = std::env::current_dir().expect("read original process cwd");

        let config = crate::terminal_executor::TerminalExecConfig {
            session_socket_dir: temp_dir.path().to_path_buf(),
            default_cwd: Some(expected_workspace.clone()),
            session_socket_grace_period: std::time::Duration::from_millis(100),
            ..Default::default()
        };
        let mut executor = crate::terminal_executor::TerminalCommandExecutor::new(config);
        let message = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "terminal/create",
            "params": {
                "command": "pwd",
                "args": [],
                "cwd": "."
            }
        });

        let intercepted = intercept_terminal_create(
            &message,
            &mut executor,
            "relative-cwd-session",
            &expected_workspace,
        )
        .await
        .unwrap_or_else(|| {
            panic!(
                "terminal request was not intercepted; log={}",
                log_path.display()
            )
        })
        .unwrap_or_else(|error| {
            panic!(
                "terminal interception failed: {error}; log={}",
                log_path.display()
            )
        });

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while executor.is_running(&intercepted.execution_id).await {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|error| {
            panic!(
                "relative-cwd terminal did not exit: {error}; log={}",
                log_path.display()
            )
        });

        let output = executor.get_output(&intercepted.execution_id).await;
        let child_cwd = output.trim().trim_end_matches('\r');
        let process_cwd_after_spawn =
            std::env::current_dir().expect("read process cwd after spawn");
        let mut log = String::new();
        let _ = writeln!(
            log,
            "original_process_cwd={}",
            original_process_cwd.display()
        );
        let _ = writeln!(log, "session_workspace={}", expected_workspace.display());
        let _ = writeln!(log, "child_output={output:?}");
        let _ = writeln!(
            log,
            "process_cwd_after_spawn={}",
            process_cwd_after_spawn.display()
        );
        let _ = writeln!(log, "handler_data={:?}", intercepted.handler_data);
        std::fs::write(&log_path, log)
            .unwrap_or_else(|error| panic!("write regression log {}: {error}", log_path.display()));
        let hint = log_hint(&log_path);

        assert_eq!(
            Path::new(child_cwd),
            expected_workspace,
            "relative terminal cwd must resolve under the session workspace; log={hint}"
        );
        assert_eq!(
            process_cwd_after_spawn, original_process_cwd,
            "terminal launch must not mutate the host process cwd; log={hint}"
        );

        executor
            .release(&intercepted.execution_id)
            .await
            .expect("terminal cleanup must succeed");
    }
}
