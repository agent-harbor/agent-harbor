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
//! 4. Generates TaskEvent for event tracking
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

use ah_core::task_manager::TaskEvent;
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
/// - The rewritten response to send to the agent
/// - The TaskEvent to emit for event tracking
#[derive(Debug, Clone)]
pub struct TerminalInterceptResult {
    /// The execution ID assigned to this terminal
    pub execution_id: String,
    /// Path to the session socket for follower attachment
    pub socket_path: PathBuf,
    /// Modified response JSON with follower command substituted
    pub rewritten_response: Value,
    /// TaskEvent to emit for this terminal creation
    pub event: TaskEvent,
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

/// Intercept and execute a terminal/create request.
///
/// This function checks if the given JSON-RPC message is a terminal/create request.
/// If it is, it executes the command via the terminal executor and returns
/// a result containing the rewritten response and event to emit.
///
/// # Arguments
///
/// * `message` - The JSON-RPC message to potentially intercept
/// * `executor` - The terminal executor to use for command execution
/// * `session_id` - The session ID for event tracking
/// * `working_dir` - The working directory to use for command execution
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
/// # use ah_agents::terminal_interceptor::intercept_terminal_create;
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
/// match intercept_terminal_create(&message, &mut executor, "sess-123", &PathBuf::from("/workspace")).await {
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
pub async fn intercept_terminal_create(
    message: &Value,
    executor: &mut TerminalCommandExecutor,
    session_id: &str,
    working_dir: &Path,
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

    // Get the request ID
    let request_id = message.get("id").cloned().unwrap_or(json!(null));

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

    // Determine the working directory to use
    // The request's cwd field takes precedence over the session's working_dir
    let effective_cwd = params.cwd.as_deref().unwrap_or(working_dir);

    // Execute via TerminalCommandExecutor
    match executor
        .create_terminal(
            &params.command,
            &params.args,
            Some(effective_cwd),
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

            // Build the rewritten response with follower command
            let rewritten_response =
                build_follower_response(&request_id, &execution_id, &socket_path);

            // Create TaskEvent for this terminal creation
            let event = TaskEvent::SandboxCommandStarted {
                execution_id: execution_id.clone(),
                command: full_command,
                cwd: Some(effective_cwd.to_path_buf()),
                session_socket_path: Some(socket_path.clone()),
                ts: Utc::now(),
            };

            Some(Ok(TerminalInterceptResult {
                execution_id,
                socket_path,
                rewritten_response,
                event,
            }))
        }
        Err(e) => {
            warn!(
                session_id = %session_id,
                command = %full_command,
                error = %e,
                "Terminal executor failed to start command"
            );
            Some(Err(TerminalInterceptError::ExecutorError(e.to_string())))
        }
    }
}

/// Build a JSON-RPC response with the follower command.
///
/// This function constructs a response that replaces the original terminal/create
/// response with a follower command that attaches to the session socket. This
/// allows the agent to observe the terminal output through the session socket
/// mechanism.
///
/// The follower command format is designed to be human-readable and includes
/// the execution ID for tracking purposes.
///
/// # Arguments
///
/// * `request_id` - The original request ID from the terminal/create request
/// * `execution_id` - The unique execution ID assigned to this terminal
/// * `socket_path` - The path to the session socket for follower attachment
///
/// # Returns
///
/// A JSON-RPC response with the follower command substituted for the original command.
///
/// # Example Response
///
/// ```json
/// {
///   "jsonrpc": "2.0",
///   "id": 42,
///   "result": {
///     "executionId": "550e8400-e29b-41d4-a716-446655440000",
///     "command": "ah session follow /tmp/sessions/550e8400-e29b-41d4-a716-446655440000.sock"
///   }
/// }
/// ```
fn build_follower_response(request_id: &Value, execution_id: &str, socket_path: &Path) -> Value {
    // The follower command that attaches to the session socket
    let follower_cmd = format!("ah session follow {}", socket_path.display());

    json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": {
            "executionId": execution_id,
            "command": follower_cmd,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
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

    #[test]
    fn test_build_follower_response_format() {
        let request_id = json!(42);
        let execution_id = "exec-123";
        let socket_path = PathBuf::from("/tmp/sessions/exec-123.sock");

        let response = build_follower_response(&request_id, execution_id, &socket_path);

        // Verify JSON-RPC structure
        assert_eq!(
            response.get("jsonrpc").and_then(|v| v.as_str()),
            Some("2.0")
        );
        assert_eq!(response.get("id"), Some(&json!(42)));

        // Verify result structure
        let result = response.get("result").expect("Missing result field");
        assert_eq!(
            result.get("executionId").and_then(|v| v.as_str()),
            Some("exec-123")
        );

        // Verify follower command format
        let command =
            result.get("command").and_then(|v| v.as_str()).expect("Missing command field");
        assert!(command.starts_with("ah session follow "));
        assert!(command.contains("/tmp/sessions/exec-123.sock"));
    }

    #[test]
    fn test_intercept_result_has_event() {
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
        let temp_dir = tempfile::tempdir().unwrap();
        let config = crate::terminal_executor::TerminalExecConfig {
            session_socket_dir: temp_dir.path().to_path_buf(),
            sandbox_config: None,
            default_cwd: Some(PathBuf::from("/workspace")),
            output_byte_limit: Some(4 * 1024 * 1024),
            session_socket_grace_period: std::time::Duration::from_secs(5),
            pty_cols: 120,
            pty_rows: 40,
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

            // Verify the event is SandboxCommandStarted
            match intercept_result.event {
                TaskEvent::SandboxCommandStarted {
                    execution_id,
                    command,
                    cwd,
                    session_socket_path,
                    ..
                } => {
                    assert_eq!(execution_id, intercept_result.execution_id);
                    assert!(command.contains("echo"));
                    assert!(command.contains("hello"));
                    assert_eq!(cwd, Some(PathBuf::from("/workspace")));
                    assert_eq!(
                        session_socket_path,
                        Some(intercept_result.socket_path.clone())
                    );
                }
                _ => panic!("Expected SandboxCommandStarted event"),
            }

            // Cleanup
            executor.release(&intercept_result.execution_id).await;
        });
    }
}
