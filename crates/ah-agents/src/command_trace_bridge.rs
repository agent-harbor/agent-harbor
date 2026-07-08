// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command Trace Bridge - Connects CommandTraceServer to SessionEvent emission.
//!
//! This module provides the wiring between the command trace infrastructure (shim)
//! and the TUI's SessionEvent channel. When commands are executed under the shim
//! (via LD_PRELOAD on Linux, DYLD_INSERT_LIBRARIES on macOS, or DLL injection on
//! Windows), the shim sends
//! trace events to a CommandTraceServer. This bridge converts those events to
//! SessionEvents and broadcasts them through the TaskManager channel.
//!
//! # Architecture
//!
//! ```text
//!                                         +-----------------+
//!                                         |   TUI/Consumer  |
//!                                         |  (SessionEvent) |
//!                                         +--------^--------+
//!                                                  |
//!                                         broadcast::Receiver
//!                                                  |
//! +----------+      +-------------------+    +-----+------+
//! |  Shim    | ---> | CommandTraceServer| -> |   Bridge   |
//! | (process)|      | (platform IPC)    |    | (converts) |
//! +----------+      +-------------------+    +------------+
//! ```
//!
//! # Usage
//!
//! The bridge is typically used alongside terminal command execution:
//!
//! ```no_run
//! use ah_agents::command_trace_bridge::{CommandTraceBridge, CommandTraceBridgeConfig};
//! use ah_core::task_manager::SessionEvent;
//! use std::path::PathBuf;
//! use tokio::sync::broadcast;
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     // Create a broadcast channel for SessionEvents
//!     let (event_tx, mut event_rx) = broadcast::channel(100);
//!
//!     // Create and start the bridge
//!     let config = CommandTraceBridgeConfig {
//!         socket_path: PathBuf::from("/tmp/trace.sock"),
//!     };
//!     let bridge = CommandTraceBridge::start(config, event_tx).await?;
//!
//!     // The socket path can be passed to commands via environment variables:
//!     // AH_CMDTRACE_SOCKET=/tmp/trace.sock
//!
//!     // When commands run under the shim, events will be received:
//!     while let Ok(event) = event_rx.recv().await {
//!         println!("Received event: {:?}", event);
//!     }
//!
//!     // Shutdown the bridge when done
//!     bridge.shutdown().await;
//!
//!     Ok(())
//! }
//! ```

use ah_command_trace_proto::{CommandChunk, CommandEnd, CommandStart, FileWrite, Request};
use ah_command_trace_server::CommandTraceServer;
use ah_core::task_manager::SessionEvent;
use chrono::{DateTime, TimeZone, Utc};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{broadcast, oneshot};
use tracing::{debug, error, info};

/// Configuration for the command trace bridge.
#[derive(Debug, Clone)]
pub struct CommandTraceBridgeConfig {
    /// Path to the IPC endpoint where the CommandTraceServer will listen.
    /// This path should be passed to commands via the AH_CMDTRACE_SOCKET
    /// environment variable when launching them under the shim.
    pub socket_path: PathBuf,
}

/// Handle to a running command trace bridge.
///
/// The bridge runs a CommandTraceServer in the background and converts
/// incoming trace events to SessionEvents, broadcasting them through
/// the provided channel.
///
/// When the handle is dropped or `shutdown()` is called, the server
/// is gracefully stopped.
pub struct CommandTraceBridge {
    /// Shutdown signal sender
    shutdown_tx: Option<oneshot::Sender<()>>,

    /// Background task handle
    task_handle: Option<tokio::task::JoinHandle<()>>,

    /// Socket path for reference
    socket_path: PathBuf,
}

impl CommandTraceBridge {
    /// Start the command trace bridge.
    ///
    /// This creates a platform IPC endpoint at the configured path and starts listening
    /// for trace events from the shim. Events are converted to SessionEvents
    /// and broadcast through the provided sender.
    ///
    /// # Arguments
    ///
    /// * `config` - Bridge configuration including socket path
    /// * `event_tx` - Broadcast sender for SessionEvents
    ///
    /// # Returns
    ///
    /// A handle to the running bridge. The bridge will continue running until
    /// `shutdown()` is called or the handle is dropped.
    ///
    /// # Errors
    ///
    /// Returns an error if the IPC endpoint cannot be created (e.g., permission denied,
    /// path too long, or directory doesn't exist).
    pub async fn start(
        config: CommandTraceBridgeConfig,
        event_tx: broadcast::Sender<SessionEvent>,
    ) -> anyhow::Result<Self> {
        // Ensure parent directory exists
        if let Some(parent) = config.socket_path.parent() {
            if !parent.exists() {
                std::fs::create_dir_all(parent)?;
            }
        }

        // Create shutdown channel
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let socket_path = config.socket_path.clone();
        let socket_path_for_task = socket_path.clone();

        // Spawn the server task
        let task_handle = tokio::spawn(async move {
            if let Err(e) =
                Self::run_server(socket_path_for_task.clone(), event_tx, shutdown_rx).await
            {
                error!(
                    socket_path = %socket_path_for_task.display(),
                    error = %e,
                    "Command trace bridge server error"
                );
            }
        });

        // Give the server a moment to bind
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        info!(
            socket_path = %socket_path.display(),
            "Command trace bridge started"
        );

        Ok(Self {
            shutdown_tx: Some(shutdown_tx),
            task_handle: Some(task_handle),
            socket_path,
        })
    }

    /// Get the socket path for this bridge.
    ///
    /// This path should be passed to commands via the AH_CMDTRACE_SOCKET
    /// environment variable.
    pub fn socket_path(&self) -> &PathBuf {
        &self.socket_path
    }

    /// Gracefully shutdown the bridge.
    ///
    /// This stops the server and cleans up the socket file.
    pub async fn shutdown(mut self) {
        // Send shutdown signal
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }

        // Wait for the task to complete
        if let Some(handle) = self.task_handle.take() {
            let _ = tokio::time::timeout(tokio::time::Duration::from_secs(5), handle).await;
        }

        // Clean up socket file (CommandTraceServer also does this in Drop,
        // but we do it explicitly in case the task was aborted)
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket_path);

        info!(
            socket_path = %self.socket_path.display(),
            "Command trace bridge stopped"
        );
    }

    /// Run the command trace server and convert events.
    async fn run_server(
        socket_path: PathBuf,
        event_tx: broadcast::Sender<SessionEvent>,
        shutdown_rx: oneshot::Receiver<()>,
    ) -> anyhow::Result<()> {
        let mut server = CommandTraceServer::new(&socket_path);

        // Create the event handler that converts protocol requests to SessionEvents
        let event_tx = Arc::new(event_tx);
        let handler = move |request: Request| {
            let event_tx = Arc::clone(&event_tx);
            async move {
                if let Some(session_event) = convert_request_to_session_event(&request) {
                    // Broadcast the event - ignore errors (no receivers is not fatal)
                    if let Err(e) = event_tx.send(session_event) {
                        debug!(
                            error = %e,
                            "Failed to broadcast command trace event (no receivers?)"
                        );
                    }
                }

                // Return appropriate response
                match request {
                    Request::Handshake(_) => Some(ah_command_trace_proto::Response::Handshake(
                        ah_command_trace_proto::HandshakeResponse {
                            success: true,
                            error_message: None,
                        },
                    )),
                    // All other message types are notifications (no response expected)
                    Request::CommandStart(_)
                    | Request::CommandChunk(_)
                    | Request::CommandEnd(_)
                    | Request::FileWrite(_)
                    | Request::AllowlistInsert(_)
                    | Request::AllowlistMatchConsume(_) => None,
                }
            }
        };

        // Run the server until shutdown
        server.run(handler, shutdown_rx).await.map_err(|e| anyhow::anyhow!("{}", e))
    }
}

impl Drop for CommandTraceBridge {
    fn drop(&mut self) {
        // Signal shutdown if not already done
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }

        // Clean up socket file
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Convert a command trace protocol Request to a SessionEvent.
///
/// This function handles the conversion from the SSZ-based protocol messages
/// to the TUI's SessionEvent types.
///
/// # Arguments
///
/// * `request` - The incoming request from the command trace shim
///
/// # Returns
///
/// The corresponding SessionEvent, or None if the request type doesn't
/// map to a SessionEvent (e.g., Handshake).
pub fn convert_request_to_session_event(request: &Request) -> Option<SessionEvent> {
    match request {
        Request::Handshake(_) => {
            // Handshake is a protocol-level message, not an activity event
            None
        }
        Request::CommandStart(start) => Some(convert_command_start(start)),
        Request::CommandChunk(chunk) => Some(convert_command_chunk(chunk)),
        Request::CommandEnd(end) => Some(convert_command_end(end)),
        Request::FileWrite(file_write) => Some(convert_file_write(file_write)),
        // Allowlist ops are server-owned control messages (handled by the
        // CommandTraceServer's allowlist authority), not activity events.
        Request::AllowlistInsert(_) | Request::AllowlistMatchConsume(_) => None,
    }
}

/// Convert a CommandStart protocol message to a SessionEvent::CommandStart.
fn convert_command_start(start: &CommandStart) -> SessionEvent {
    // Convert execution ID from command_id
    // We use the command_id (u64) as the execution_id string
    let execution_id = start.command_id.to_string();

    // Convert executable and args from bytes to strings
    let executable = String::from_utf8_lossy(&start.executable).to_string();
    let args: Vec<String> =
        start.args.iter().map(|a| String::from_utf8_lossy(a).to_string()).collect();

    // Convert cwd from bytes to string
    let cwd = if start.cwd.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&start.cwd).to_string())
    };

    // Convert timestamp from nanoseconds since Unix epoch
    let ts = convert_ns_to_datetime(start.start_time_ns);

    SessionEvent::CommandStart {
        execution_id,
        executable,
        args,
        pid: start.pid,
        parent_pid: if start.ppid == 0 {
            None
        } else {
            Some(start.ppid)
        },
        cwd,
        ts,
    }
}

/// Convert a CommandChunk protocol message to a SessionEvent::CommandChunk.
fn convert_command_chunk(chunk: &CommandChunk) -> SessionEvent {
    // Convert execution ID from command_id
    let execution_id = chunk.command_id.to_string();

    // stream_type: 0 = stdout, 1 = stderr
    let is_stderr = chunk.stream_type == 1;

    // Convert timestamp from nanoseconds since Unix epoch
    let ts = convert_ns_to_datetime(chunk.timestamp_ns);

    SessionEvent::CommandChunk {
        execution_id,
        data: chunk.data.clone(),
        is_stderr,
        ts,
    }
}

/// Convert a CommandEnd protocol message to a SessionEvent::CommandEnd.
///
/// This function converts the protocol-level CommandEnd message to the
/// SessionEvent variant used by the TUI and other consumers.
pub fn convert_command_end(end: &CommandEnd) -> SessionEvent {
    // Convert execution ID from command_id
    let execution_id = end.command_id.to_string();

    // Convert exit code (0 is success, other values are failures)
    // Note: The protocol uses u32, but SessionEvent expects Option<i32>
    let exit_code = if end.signal == 0 {
        Some(end.exit_code as i32)
    } else {
        None // Terminated by signal
    };

    // Convert signal (0 means no signal)
    let signal = if end.signal == 0 {
        None
    } else {
        Some(end.signal as i32)
    };

    // Convert timestamp from nanoseconds since Unix epoch
    let ts = convert_ns_to_datetime(end.end_time_ns);

    SessionEvent::CommandEnd {
        execution_id,
        exit_code,
        signal,
        ts,
    }
}

/// Convert a FileWrite protocol message to a SessionEvent::FileWrite.
///
/// This function converts file write events from the command trace shim
/// to SessionEvents that can be consumed by the TUI and other components.
/// File write events are captured at the syscall level when the shim
/// intercepts write operations to file descriptors.
pub fn convert_file_write(file_write: &FileWrite) -> SessionEvent {
    // Convert execution ID from command_id
    // A command_id of 0 indicates the write could not be attributed to a specific command
    let execution_id = file_write.command_id.to_string();

    // Convert file path from bytes to string
    // File paths are stored as bytes to handle non-UTF8 paths on Unix systems
    let file_path = String::from_utf8_lossy(&file_write.path).to_string();

    // Convert timestamp from nanoseconds since Unix epoch
    let ts = convert_ns_to_datetime(file_write.timestamp_ns);

    SessionEvent::FileWrite {
        execution_id,
        file_path,
        bytes_written: file_write.bytes_written,
        is_create: file_write.is_create,
        ts,
    }
}

/// Convert nanoseconds since Unix epoch to DateTime<Utc>.
fn convert_ns_to_datetime(ns: u64) -> DateTime<Utc> {
    let secs = (ns / 1_000_000_000) as i64;
    let nsecs = (ns % 1_000_000_000) as u32;
    Utc.timestamp_opt(secs, nsecs).single().unwrap_or_else(Utc::now)
}

/// Create environment variables needed for command trace shim injection.
///
/// Returns a vector of (key, value) pairs that should be set when launching
/// a command under the shim.
///
/// # Arguments
///
/// * `socket_path` - Path to the command trace socket
/// * `shim_path` - Path to the shim library (.so on Linux, .dylib on macOS)
///
/// # Returns
///
/// A vector of environment variable (key, value) pairs.
#[cfg(target_os = "linux")]
pub fn shim_environment_vars(socket_path: &Path, shim_path: &Path) -> Vec<(String, String)> {
    vec![
        (
            "LD_PRELOAD".to_string(),
            shim_path.to_string_lossy().to_string(),
        ),
        (
            "AH_CMDTRACE_SOCKET".to_string(),
            socket_path.to_string_lossy().to_string(),
        ),
    ]
}

/// Create environment variables needed for command trace shim injection (macOS).
#[cfg(target_os = "macos")]
pub fn shim_environment_vars(socket_path: &Path, shim_path: &Path) -> Vec<(String, String)> {
    vec![
        (
            "DYLD_INSERT_LIBRARIES".to_string(),
            shim_path.to_string_lossy().to_string(),
        ),
        (
            "AH_CMDTRACE_SOCKET".to_string(),
            socket_path.to_string_lossy().to_string(),
        ),
    ]
}

/// Create environment variables needed for command trace shim injection (Windows).
#[cfg(target_os = "windows")]
pub fn shim_environment_vars(socket_path: &Path, _shim_path: &Path) -> Vec<(String, String)> {
    vec![(
        "AH_CMDTRACE_SOCKET".to_string(),
        socket_path.to_string_lossy().to_string(),
    )]
}

/// Create environment variables needed for command trace shim injection (fallback).
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub fn shim_environment_vars(socket_path: &Path, _shim_path: &Path) -> Vec<(String, String)> {
    tracing::warn!("Command trace shim not supported on this platform");
    vec![(
        "AH_CMDTRACE_SOCKET".to_string(),
        socket_path.to_string_lossy().to_string(),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies CommandStart conversion preserves all fields.
    #[test]
    fn test_convert_command_start() {
        let start = CommandStart {
            command_id: 12345,
            pid: 1000,
            ppid: 999,
            cwd: b"/home/user".to_vec(),
            executable: b"/usr/bin/echo".to_vec(),
            args: vec![b"hello".to_vec(), b"world".to_vec()],
            env: vec![],
            start_time_ns: 1_700_000_000_000_000_000, // Some timestamp
        };

        let event = convert_command_start(&start);

        if let SessionEvent::CommandStart {
            execution_id,
            executable,
            args,
            pid,
            parent_pid,
            cwd,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "12345");
            assert_eq!(executable, "/usr/bin/echo");
            assert_eq!(args, vec!["hello", "world"]);
            assert_eq!(pid, 1000);
            assert_eq!(parent_pid, Some(999));
            assert_eq!(cwd, Some("/home/user".to_string()));
        } else {
            panic!("Expected CommandStart event");
        }
    }

    /// Verifies CommandChunk conversion preserves stdout/stderr flag.
    #[test]
    fn test_convert_command_chunk_stdout() {
        let chunk = CommandChunk {
            command_id: 12345,
            stream_type: 0, // stdout
            sequence_no: 1,
            data: b"output data".to_vec(),
            pty_offset: None,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_command_chunk(&chunk);

        if let SessionEvent::CommandChunk {
            execution_id,
            data,
            is_stderr,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "12345");
            assert_eq!(data, b"output data".to_vec());
            assert!(!is_stderr);
        } else {
            panic!("Expected CommandChunk event");
        }
    }

    /// Verifies CommandChunk conversion handles stderr correctly.
    #[test]
    fn test_convert_command_chunk_stderr() {
        let chunk = CommandChunk {
            command_id: 12345,
            stream_type: 1, // stderr
            sequence_no: 1,
            data: b"error data".to_vec(),
            pty_offset: None,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_command_chunk(&chunk);

        if let SessionEvent::CommandChunk { is_stderr, .. } = event {
            assert!(is_stderr);
        } else {
            panic!("Expected CommandChunk event");
        }
    }

    /// Verifies timestamp conversion from nanoseconds.
    #[test]
    fn test_convert_ns_to_datetime() {
        use chrono::Datelike;

        // 2023-11-14 22:13:20 UTC in nanoseconds
        let ns = 1_700_000_000_000_000_000u64;
        let dt = convert_ns_to_datetime(ns);

        assert_eq!(dt.year(), 2023);
        assert_eq!(dt.month(), 11);
        assert_eq!(dt.day(), 14);
    }

    /// Verifies CommandStart with no parent PID (ppid=0) maps to None.
    #[test]
    fn test_convert_command_start_no_parent() {
        let start = CommandStart {
            command_id: 1,
            pid: 1000,
            ppid: 0, // No parent
            cwd: vec![],
            executable: b"/bin/sh".to_vec(),
            args: vec![],
            env: vec![],
            start_time_ns: 0,
        };

        let event = convert_command_start(&start);

        if let SessionEvent::CommandStart {
            parent_pid, cwd, ..
        } = event
        {
            assert!(parent_pid.is_none());
            assert!(cwd.is_none());
        } else {
            panic!("Expected CommandStart event");
        }
    }

    /// Verifies Handshake requests don't produce events.
    #[test]
    fn test_handshake_not_converted() {
        let handshake = Request::Handshake(ah_command_trace_proto::HandshakeMessage {
            version: b"1.0".to_vec(),
            pid: 1000,
            platform: b"linux".to_vec(),
        });

        let event = convert_request_to_session_event(&handshake);
        assert!(event.is_none());
    }

    /// Verifies CommandEnd conversion with exit code.
    #[test]
    fn test_convert_command_end_exit_code() {
        let end = CommandEnd {
            command_id: 12345,
            exit_code: 42,
            signal: 0, // No signal
            end_time_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_command_end(&end);

        if let SessionEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "12345");
            assert_eq!(exit_code, Some(42));
            assert!(signal.is_none());
        } else {
            panic!("Expected CommandEnd event");
        }
    }

    /// Verifies CommandEnd conversion with signal termination.
    #[test]
    fn test_convert_command_end_signal() {
        let end = CommandEnd {
            command_id: 12345,
            exit_code: 0,
            signal: 9, // SIGKILL
            end_time_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_command_end(&end);

        if let SessionEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "12345");
            assert!(exit_code.is_none()); // Signal termination
            assert_eq!(signal, Some(9));
        } else {
            panic!("Expected CommandEnd event");
        }
    }

    /// Verifies FileWrite conversion with file creation.
    #[test]
    fn test_convert_file_write_create() {
        let file_write = ah_command_trace_proto::FileWrite {
            command_id: 12345,
            path: b"/home/user/test.txt".to_vec(),
            bytes_written: 1024,
            is_create: true,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_file_write(&file_write);

        if let SessionEvent::FileWrite {
            execution_id,
            file_path,
            bytes_written,
            is_create,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "12345");
            assert_eq!(file_path, "/home/user/test.txt");
            assert_eq!(bytes_written, 1024);
            assert!(is_create);
        } else {
            panic!("Expected FileWrite event");
        }
    }

    /// Verifies FileWrite conversion with file modification.
    #[test]
    fn test_convert_file_write_modify() {
        let file_write = ah_command_trace_proto::FileWrite {
            command_id: 54321,
            path: b"/var/log/app.log".to_vec(),
            bytes_written: 256,
            is_create: false,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_file_write(&file_write);

        if let SessionEvent::FileWrite {
            execution_id,
            file_path,
            bytes_written,
            is_create,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "54321");
            assert_eq!(file_path, "/var/log/app.log");
            assert_eq!(bytes_written, 256);
            assert!(!is_create);
        } else {
            panic!("Expected FileWrite event");
        }
    }

    /// Verifies FileWrite conversion with unattributed write (command_id=0).
    #[test]
    fn test_convert_file_write_unattributed() {
        let file_write = ah_command_trace_proto::FileWrite {
            command_id: 0, // Unattributed write
            path: b"/tmp/data".to_vec(),
            bytes_written: 512,
            is_create: true,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let event = convert_file_write(&file_write);

        if let SessionEvent::FileWrite {
            execution_id,
            file_path,
            bytes_written,
            is_create,
            ts: _,
        } = event
        {
            assert_eq!(execution_id, "0"); // Unattributed
            assert_eq!(file_path, "/tmp/data");
            assert_eq!(bytes_written, 512);
            assert!(is_create);
        } else {
            panic!("Expected FileWrite event");
        }
    }

    /// Verifies FileWrite request is correctly converted to SessionEvent.
    #[test]
    fn test_convert_request_file_write() {
        let file_write = ah_command_trace_proto::FileWrite {
            command_id: 99,
            path: b"/home/test/file.rs".to_vec(),
            bytes_written: 2048,
            is_create: false,
            timestamp_ns: 1_700_000_000_000_000_000,
        };

        let request = Request::FileWrite(file_write);
        let event = convert_request_to_session_event(&request);

        assert!(event.is_some());
        if let Some(SessionEvent::FileWrite { execution_id, .. }) = event {
            assert_eq!(execution_id, "99");
        } else {
            panic!("Expected FileWrite SessionEvent");
        }
    }

    /// Verifies CommandEnd request is correctly converted to SessionEvent.
    #[test]
    fn test_convert_request_command_end() {
        let end = CommandEnd {
            command_id: 100,
            exit_code: 0,
            signal: 0,
            end_time_ns: 1_700_000_000_000_000_000,
        };

        let request = Request::CommandEnd(end);
        let event = convert_request_to_session_event(&request);

        assert!(event.is_some());
        if let Some(SessionEvent::CommandEnd {
            execution_id,
            exit_code,
            ..
        }) = event
        {
            assert_eq!(execution_id, "100");
            assert_eq!(exit_code, Some(0));
        } else {
            panic!("Expected CommandEnd SessionEvent");
        }
    }
}
