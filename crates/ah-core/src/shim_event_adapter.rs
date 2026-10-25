// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adapter for converting command trace shim events to ObservedEvents.
//!
//! This module provides the [`ShimEventAdapter`] which bridges the low-level command
//! tracing protocol (from `ah-command-trace-proto`) to the high-level event timeline
//! used by Agent Harbor's observability system.
//!
//! # Overview
//!
//! The command tracing shim uses LD_PRELOAD (Linux) or DYLD_INSERT_LIBRARIES (macOS)
//! to intercept process launches and file operations. Events are sent via the
//! protocol defined in `ah-command-trace-proto`:
//!
//! - [`CommandStart`] - Process started
//! - [`CommandChunk`] - Output (stdout/stderr)
//! - [`CommandEnd`] - Process ended
//! - [`FileWrite`] - File write operation detected
//!
//! This adapter accumulates these low-level events and converts them into
//! [`ObservedEvent`] instances that can be added to an [`ObservedEventTimeline`].
//!
//! # Conversion Logic
//!
//! **CommandStart/End to ToolExecution:**
//! - Tool name is inferred from the executable (e.g., "bash" -> "Bash")
//! - Arguments are converted to a JSON array
//! - Exit code determines success/error status
//! - stdout/stderr are accumulated from CommandChunk events
//!
//! **FileWrite to FileModification:**
//! - Uses the existing FileModification variant
//! - Sets modification_type based on is_create
//! - Sets bytes_changed from bytes_written
//!
//! # Example
//!
//! ```rust
//! use ah_core::shim_event_adapter::ShimEventAdapter;
//! use ah_core::observed_events::{SessionMetadata, AgentType};
//! use ah_command_trace_proto::messages::{CommandStart, CommandEnd};
//! use std::path::PathBuf;
//!
//! // Create adapter with session metadata
//! let metadata = SessionMetadata::new(
//!     "session-123".to_string(),
//!     PathBuf::from("/workspace"),
//! );
//! let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, metadata);
//!
//! // Set workspace root for path filtering
//! adapter.set_workspace_root(PathBuf::from("/workspace"));
//!
//! // Process shim events (these would come from the command trace server)
//! let cmd_start = CommandStart {
//!     command_id: 1,
//!     pid: 12345,
//!     ppid: 12340,
//!     cwd: b"/workspace".to_vec(),
//!     executable: b"/bin/bash".to_vec(),
//!     args: vec![b"-c".to_vec(), b"echo hello".to_vec()],
//!     env: vec![],
//!     start_time_ns: 1000000000,
//! };
//! adapter.on_command_start(cmd_start);
//!
//! let cmd_end = CommandEnd {
//!     command_id: 1,
//!     exit_code: 0,
//!     signal: 0,
//!     end_time_ns: 1001000000,
//! };
//! let event = adapter.on_command_end(cmd_end);
//! assert!(event.is_some());
//!
//! // Get the accumulated timeline
//! let timeline = adapter.into_timeline();
//! assert_eq!(timeline.len(), 1);
//! ```

use crate::observed_events::{
    AgentType, FileModificationType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use ah_command_trace_proto::messages::{CommandChunk, CommandEnd, CommandStart, FileWrite};
use chrono::{DateTime, TimeZone, Utc};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Adapter for converting command trace shim events to ObservedEvents.
///
/// This adapter maintains state for pending commands (those that have started but
/// not yet ended) and accumulates their stdout/stderr output. When a command ends,
/// it creates a complete [`ObservedEvent`] with all the accumulated data.
///
/// File write events are converted to ObservedEvents immediately since they don't
/// require any accumulation.
///
/// # Thread Safety
///
/// This type is not internally synchronized. For concurrent access, wrap in
/// appropriate synchronization primitives (e.g., `Arc<Mutex<ShimEventAdapter>>`).
pub struct ShimEventAdapter {
    /// Accumulated timeline of observed events
    timeline: ObservedEventTimeline,
    /// Map from command_id to accumulated event data for pending commands
    pending_commands: HashMap<u64, PendingCommand>,
    /// Event counter for generating unique event IDs
    event_index: usize,
    /// Optional workspace root for path filtering
    ///
    /// If set, only file writes within this path will generate ObservedEvents
    /// with snapshot triggers. This helps filter out noise from system files
    /// or temporary files outside the workspace.
    workspace_root: Option<PathBuf>,
}

/// Internal state for a command that has started but not yet ended.
///
/// This accumulates output chunks (stdout/stderr) until the command completes,
/// at which point we create the final ObservedEvent.
struct PendingCommand {
    /// The original CommandStart event
    start: CommandStart,
    /// Accumulated stdout bytes
    stdout: Vec<u8>,
    /// Accumulated stderr bytes
    stderr: Vec<u8>,
}

impl ShimEventAdapter {
    /// Create a new adapter with the given session metadata.
    ///
    /// The adapter starts with an empty timeline and no pending commands.
    ///
    /// # Arguments
    ///
    /// * `agent_type` - The type of agent being observed
    /// * `session_metadata` - Metadata about the session being recorded
    pub fn new(agent_type: AgentType, session_metadata: SessionMetadata) -> Self {
        Self {
            timeline: ObservedEventTimeline::new(agent_type, session_metadata),
            pending_commands: HashMap::new(),
            event_index: 0,
            workspace_root: None,
        }
    }

    /// Set the workspace root for path filtering.
    ///
    /// When set, only file events within this path will be considered
    /// "workspace" events (useful for triggering snapshots only for
    /// relevant file changes).
    ///
    /// # Arguments
    ///
    /// * `path` - The workspace root path (typically the project directory)
    pub fn set_workspace_root(&mut self, path: PathBuf) {
        self.workspace_root = Some(path);
    }

    /// Record the version of the agent whose session is being observed
    /// (`SessionMetadata::agent_version`).
    ///
    /// A fork of the recorded session is stamped with it, so it must be the
    /// version of the agent that actually ran, never a placeholder
    /// (`specs/Native-Session-Migration.md` R5).
    pub fn set_agent_version(&mut self, version: impl Into<String>) {
        self.timeline.session.agent_version = Some(version.into());
    }

    /// Check if a path is within the workspace.
    ///
    /// Returns true if:
    /// - No workspace root is set (all paths are considered workspace paths)
    /// - The given path starts with the workspace root
    ///
    /// # Arguments
    ///
    /// * `path` - The path to check
    ///
    /// # Returns
    ///
    /// `true` if the path is within the workspace, `false` otherwise
    pub fn is_workspace_path(&self, path: &Path) -> bool {
        match &self.workspace_root {
            Some(root) => path.starts_with(root),
            None => true, // No workspace root means all paths are workspace paths
        }
    }

    /// Process a CommandStart event.
    ///
    /// This registers the command as pending and stores it for later
    /// correlation with CommandChunk and CommandEnd events.
    ///
    /// # Arguments
    ///
    /// * `event` - The CommandStart event from the shim
    pub fn on_command_start(&mut self, event: CommandStart) {
        let command_id = event.command_id;
        let pending = PendingCommand {
            start: event,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        self.pending_commands.insert(command_id, pending);
    }

    /// Process a CommandChunk event.
    ///
    /// Appends the chunk data to the appropriate output buffer (stdout or stderr)
    /// for the pending command. If no matching pending command exists, the chunk
    /// is silently ignored (this can happen if events arrive out of order or if
    /// the command was already completed).
    ///
    /// # Arguments
    ///
    /// * `event` - The CommandChunk event from the shim
    pub fn on_command_chunk(&mut self, event: CommandChunk) {
        if let Some(pending) = self.pending_commands.get_mut(&event.command_id) {
            // stream_type: 0=stdout, 1=stderr
            match event.stream_type {
                0 => pending.stdout.extend_from_slice(&event.data),
                1 => pending.stderr.extend_from_slice(&event.data),
                _ => {
                    // Unknown stream type - log but don't fail
                    tracing::warn!(
                        command_id = event.command_id,
                        stream_type = event.stream_type,
                        "Unknown stream type in CommandChunk"
                    );
                }
            }
        }
    }

    /// Process a CommandEnd event and create the ObservedEvent.
    ///
    /// This retrieves the pending command data, combines it with the end event,
    /// and creates a complete [`ObservedEvent`] of type [`ObservedEventKind::ToolExecution`].
    ///
    /// # Arguments
    ///
    /// * `event` - The CommandEnd event from the shim
    ///
    /// # Returns
    ///
    /// A reference to the newly created ObservedEvent, or `None` if no matching
    /// pending command was found (which indicates events arrived out of order
    /// or the command was never started).
    pub fn on_command_end(&mut self, event: CommandEnd) -> Option<&ObservedEvent> {
        // Remove the pending command (we consume it here)
        let pending = self.pending_commands.remove(&event.command_id)?;

        // Convert timestamps from nanoseconds to DateTime<Utc>
        let started_at = ns_to_datetime(pending.start.start_time_ns);
        let completed_at = ns_to_datetime(event.end_time_ns);

        // Calculate duration in milliseconds
        let duration_ms = if event.end_time_ns > pending.start.start_time_ns {
            (event.end_time_ns - pending.start.start_time_ns) / 1_000_000
        } else {
            0
        };

        // Infer tool name from executable
        let tool_name = infer_tool_name(&pending.start.executable);

        // Convert args to JSON array (skip first arg which is the program name)
        let args_vec: Vec<String> = pending
            .start
            .args
            .iter()
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        let args = serde_json::json!(args_vec);

        // Combine stdout and stderr for the result content
        // This follows the pattern used in terminal command output
        let result_content = format_command_output(&pending.stdout, &pending.stderr);

        // Determine if the command was successful (exit code 0, no signal)
        let is_error = event.exit_code != 0 || event.signal != 0;

        let result = if is_error {
            ToolResult::error(format!(
                "Exit code: {}, Signal: {}\n{}",
                event.exit_code, event.signal, result_content
            ))
        } else {
            ToolResult::success(result_content)
        };

        // Create the observed event
        let event_id = self.next_event_id();
        let observed_event = ObservedEvent::with_timestamps(
            event_id,
            ObservedEventKind::ToolExecution {
                tool_name,
                args,
                result,
                duration_ms,
            },
            started_at,
            Some(completed_at),
            0, // PTY byte offset - would need to be passed from the shim if needed
        );

        self.timeline.push_event(observed_event);

        // Return reference to the just-pushed event
        self.timeline.events.last()
    }

    /// Process a FileWrite event and create the ObservedEvent.
    ///
    /// File write events are immediately converted to [`ObservedEvent`] instances
    /// of type [`ObservedEventKind::FileModification`] since they don't require
    /// any accumulation of data.
    ///
    /// # Arguments
    ///
    /// * `event` - The FileWrite event from the shim
    ///
    /// # Returns
    ///
    /// A reference to the newly created ObservedEvent
    pub fn on_file_write(&mut self, event: FileWrite) -> &ObservedEvent {
        // Convert path from bytes to PathBuf
        let path = PathBuf::from(String::from_utf8_lossy(&event.path).into_owned());

        // Determine modification type based on is_create flag
        let modification_type = if event.is_create {
            FileModificationType::Created
        } else {
            FileModificationType::Modified
        };

        // Convert timestamp to DateTime<Utc>
        let timestamp = ns_to_datetime(event.timestamp_ns);

        // Create the observed event
        let event_id = self.next_event_id();
        let observed_event = ObservedEvent::with_timestamps(
            event_id,
            ObservedEventKind::FileModification {
                path,
                modification_type,
                bytes_changed: event.bytes_written,
            },
            timestamp,
            Some(timestamp), // For file writes, start and end are the same
            0,               // PTY byte offset - not applicable for file writes
        );

        self.timeline.push_event(observed_event);

        // Return reference to the just-pushed event
        self.timeline.events.last().unwrap()
    }

    /// Get a reference to the accumulated timeline.
    ///
    /// This provides read-only access to all observed events collected so far.
    pub fn get_timeline(&self) -> &ObservedEventTimeline {
        &self.timeline
    }

    /// Take ownership of the timeline, consuming the adapter.
    ///
    /// Use this when you're done processing events and want to use
    /// the timeline elsewhere (e.g., for serialization or further processing).
    pub fn into_timeline(self) -> ObservedEventTimeline {
        self.timeline
    }

    /// Get the number of pending commands (started but not ended).
    ///
    /// Useful for debugging and testing to ensure all commands complete.
    pub fn pending_command_count(&self) -> usize {
        self.pending_commands.len()
    }

    /// Generate the next unique event ID.
    fn next_event_id(&mut self) -> String {
        let id = format!("shim-event-{:06}", self.event_index);
        self.event_index += 1;
        id
    }
}

/// Convert nanoseconds since Unix epoch to DateTime<Utc>.
///
/// This is used to convert timestamps from the shim protocol (which uses
/// nanosecond precision) to the chrono DateTime type used by ObservedEvent.
fn ns_to_datetime(ns: u64) -> DateTime<Utc> {
    let secs = (ns / 1_000_000_000) as i64;
    let nsecs = (ns % 1_000_000_000) as u32;
    Utc.timestamp_opt(secs, nsecs).single().unwrap_or_else(Utc::now)
}

/// Infer a tool name from an executable path.
///
/// This extracts the base name of the executable and maps common commands
/// to their canonical tool names used in the observability system.
///
/// # Arguments
///
/// * `executable` - The executable path as bytes
///
/// # Returns
///
/// A tool name string (e.g., "Bash" for "/bin/bash")
fn infer_tool_name(executable: &[u8]) -> String {
    let executable_str = String::from_utf8_lossy(executable);
    let base_name = Path::new(executable_str.as_ref())
        .file_name()
        .and_then(|os| os.to_str())
        .unwrap_or("unknown");

    // Map common executables to canonical tool names
    // These match the naming conventions used by AI agents (e.g., Claude Code)
    match base_name {
        "bash" => "Bash".to_string(),
        "sh" => "Bash".to_string(),   // sh is often bash or compatible
        "zsh" => "Bash".to_string(),  // zsh is bash-compatible
        "fish" => "Bash".to_string(), // fish is used similarly
        "python" | "python3" => "Python".to_string(),
        "node" | "nodejs" => "Node".to_string(),
        "npm" => "Npm".to_string(),
        "yarn" => "Yarn".to_string(),
        "cargo" => "Cargo".to_string(),
        "rustc" => "Rustc".to_string(),
        "gcc" | "g++" | "clang" | "clang++" => "Compiler".to_string(),
        "make" => "Make".to_string(),
        "cmake" => "CMake".to_string(),
        "git" => "Git".to_string(),
        "docker" => "Docker".to_string(),
        "kubectl" => "Kubectl".to_string(),
        "cat" => "Read".to_string(), // cat is often used for reading files
        "grep" | "rg" => "Grep".to_string(),
        "find" | "fd" => "Find".to_string(),
        _ => base_name.to_string(), // Use the base name as-is for unknown commands
    }
}

/// Format command output from stdout and stderr.
///
/// Combines stdout and stderr into a single string, with stderr prefixed
/// if present. This follows the convention of showing stdout first, then
/// stderr with a clear separator.
fn format_command_output(stdout: &[u8], stderr: &[u8]) -> String {
    let stdout_str = String::from_utf8_lossy(stdout);
    let stderr_str = String::from_utf8_lossy(stderr);

    if stderr.is_empty() {
        stdout_str.into_owned()
    } else if stdout.is_empty() {
        format!("[stderr]\n{}", stderr_str)
    } else {
        format!("{}\n[stderr]\n{}", stdout_str, stderr_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper to create test session metadata
    fn test_metadata() -> SessionMetadata {
        SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"))
    }

    /// Test that CommandStart/End creates an ObservedEvent.
    ///
    /// This verifies the core functionality of converting shim command events
    /// to the ObservedEvent format used by the timeline.
    #[test]
    #[serial_test::parallel(env)]
    fn test_command_start_end_to_observed_event() {
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, test_metadata());

        // Simulate a bash command execution
        let start = CommandStart {
            command_id: 1,
            pid: 12345,
            ppid: 12340,
            cwd: b"/workspace".to_vec(),
            executable: b"/bin/bash".to_vec(),
            args: vec![
                b"/bin/bash".to_vec(),
                b"-c".to_vec(),
                b"echo hello".to_vec(),
            ],
            env: vec![b"PATH=/usr/bin".to_vec()],
            start_time_ns: 1_000_000_000, // 1 second
        };
        adapter.on_command_start(start);

        // Add some output
        let chunk = CommandChunk {
            command_id: 1,
            stream_type: 0, // stdout
            sequence_no: 0,
            data: b"hello\n".to_vec(),
            pty_offset: None,
            timestamp_ns: 1_000_500_000,
        };
        adapter.on_command_chunk(chunk);

        // End the command
        let end = CommandEnd {
            command_id: 1,
            exit_code: 0,
            signal: 0,
            end_time_ns: 1_001_000_000, // 1 second + 1ms
        };
        let event = adapter.on_command_end(end);

        // Verify the event was created
        assert!(event.is_some());
        let event = event.unwrap();

        // Check event properties
        assert_eq!(event.id, "shim-event-000000");
        assert!(event.completed_at.is_some());

        // Verify it's a ToolExecution
        match &event.kind {
            ObservedEventKind::ToolExecution {
                tool_name,
                args,
                result,
                duration_ms,
            } => {
                assert_eq!(tool_name, "Bash");
                assert_eq!(*args, serde_json::json!(["/bin/bash", "-c", "echo hello"]));
                assert!(!result.is_error);
                assert!(result.content.contains("hello"));
                assert_eq!(*duration_ms, 1); // 1ms
            }
            _ => panic!("Expected ToolExecution event"),
        }

        // Verify timeline has the event
        assert_eq!(adapter.get_timeline().len(), 1);
        assert_eq!(adapter.pending_command_count(), 0);
    }

    /// Test that FileWrite creates an ObservedEvent.
    ///
    /// This verifies that file write events from the shim are correctly
    /// converted to FileModification observed events.
    #[test]
    #[serial_test::parallel(env)]
    fn test_file_write_to_observed_event() {
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, test_metadata());

        // File creation event
        let file_write = FileWrite {
            command_id: 1,
            path: b"/workspace/new_file.txt".to_vec(),
            bytes_written: 1024,
            is_create: true,
            timestamp_ns: 1_000_000_000,
        };
        let event = adapter.on_file_write(file_write);

        // Verify the event
        assert_eq!(event.id, "shim-event-000000");
        match &event.kind {
            ObservedEventKind::FileModification {
                path,
                modification_type,
                bytes_changed,
            } => {
                assert_eq!(path, &PathBuf::from("/workspace/new_file.txt"));
                assert_eq!(*modification_type, FileModificationType::Created);
                assert_eq!(*bytes_changed, 1024);
            }
            _ => panic!("Expected FileModification event"),
        }

        // File modification event (not create)
        let file_modify = FileWrite {
            command_id: 2,
            path: b"/workspace/existing.txt".to_vec(),
            bytes_written: 512,
            is_create: false,
            timestamp_ns: 1_001_000_000,
        };
        let event = adapter.on_file_write(file_modify);

        match &event.kind {
            ObservedEventKind::FileModification {
                modification_type, ..
            } => {
                assert_eq!(*modification_type, FileModificationType::Modified);
            }
            _ => panic!("Expected FileModification event"),
        }

        // Verify timeline has both events
        assert_eq!(adapter.get_timeline().len(), 2);
    }

    /// Test that multiple events build up the timeline correctly.
    ///
    /// This verifies that the adapter correctly accumulates events over time
    /// and maintains proper ordering.
    #[test]
    #[serial_test::parallel(env)]
    fn test_shim_adapter_accumulates_events() {
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, test_metadata());

        // First command
        adapter.on_command_start(CommandStart {
            command_id: 1,
            pid: 100,
            ppid: 1,
            cwd: b"/workspace".to_vec(),
            executable: b"/bin/bash".to_vec(),
            args: vec![b"bash".to_vec()],
            env: vec![],
            start_time_ns: 1_000_000_000,
        });

        // File write during first command
        adapter.on_file_write(FileWrite {
            command_id: 1,
            path: b"/workspace/file1.txt".to_vec(),
            bytes_written: 100,
            is_create: true,
            timestamp_ns: 1_000_500_000,
        });

        // End first command
        adapter.on_command_end(CommandEnd {
            command_id: 1,
            exit_code: 0,
            signal: 0,
            end_time_ns: 1_001_000_000,
        });

        // Second command
        adapter.on_command_start(CommandStart {
            command_id: 2,
            pid: 101,
            ppid: 1,
            cwd: b"/workspace".to_vec(),
            executable: b"/usr/bin/git".to_vec(),
            args: vec![b"git".to_vec(), b"status".to_vec()],
            env: vec![],
            start_time_ns: 1_002_000_000,
        });

        adapter.on_command_end(CommandEnd {
            command_id: 2,
            exit_code: 0,
            signal: 0,
            end_time_ns: 1_003_000_000,
        });

        // Verify timeline
        let timeline = adapter.get_timeline();
        assert_eq!(timeline.len(), 3);

        // Check event order and types
        let event_kinds: Vec<&str> = timeline
            .iter()
            .map(|e| match &e.kind {
                ObservedEventKind::ToolExecution { tool_name, .. } => tool_name.as_str(),
                ObservedEventKind::FileModification { .. } => "FileModification",
                _ => "Other",
            })
            .collect();

        // File write event comes second (between bash start and end is when it happens,
        // but it's pushed immediately)
        assert_eq!(event_kinds, vec!["FileModification", "Bash", "Git"]);

        // Verify pending commands are cleared
        assert_eq!(adapter.pending_command_count(), 0);
    }

    /// Test workspace path filtering.
    ///
    /// This verifies that the adapter correctly filters paths based on
    /// the workspace root setting.
    #[test]
    #[serial_test::parallel(env)]
    fn test_workspace_path_filtering() {
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, test_metadata());

        // Initially, all paths are workspace paths (no root set)
        assert!(adapter.is_workspace_path(Path::new("/any/path")));
        assert!(adapter.is_workspace_path(Path::new("/tmp/file")));

        // Set workspace root
        adapter.set_workspace_root(PathBuf::from("/workspace/project"));

        // Paths within workspace
        assert!(adapter.is_workspace_path(Path::new("/workspace/project/src/main.rs")));
        assert!(adapter.is_workspace_path(Path::new("/workspace/project")));
        assert!(adapter.is_workspace_path(Path::new("/workspace/project/nested/deep/file.txt")));

        // Paths outside workspace
        assert!(!adapter.is_workspace_path(Path::new("/tmp/file")));
        assert!(!adapter.is_workspace_path(Path::new("/workspace/other_project/file")));
        assert!(!adapter.is_workspace_path(Path::new("/workspace")));
        assert!(!adapter.is_workspace_path(Path::new("/home/user/file")));
    }

    /// Test FileWrite message SSZ serialization.
    ///
    /// This verifies that the FileWrite message can be correctly encoded
    /// and decoded using SSZ, ensuring protocol compatibility.
    #[test]
    #[serial_test::parallel(env)]
    fn test_file_write_message_serialization() {
        use ah_command_trace_proto::{decode_ssz, encode_ssz};

        let file_write = FileWrite {
            command_id: 42,
            path: b"/workspace/test.txt".to_vec(),
            bytes_written: 2048,
            is_create: true,
            timestamp_ns: 1_234_567_890_123,
        };

        // Encode
        let encoded = encode_ssz(&file_write);
        assert!(!encoded.is_empty());

        // Decode
        let decoded: FileWrite = decode_ssz(&encoded).expect("Failed to decode FileWrite");

        // Verify round-trip
        assert_eq!(decoded.command_id, 42);
        assert_eq!(decoded.path, b"/workspace/test.txt".to_vec());
        assert_eq!(decoded.bytes_written, 2048);
        assert!(decoded.is_create);
        assert_eq!(decoded.timestamp_ns, 1_234_567_890_123);

        // Test with is_create = false
        let file_modify = FileWrite {
            command_id: 0,
            path: b"/tmp/file.log".to_vec(),
            bytes_written: 512,
            is_create: false,
            timestamp_ns: 9_999_999_999,
        };

        let encoded = encode_ssz(&file_modify);
        let decoded: FileWrite = decode_ssz(&encoded).expect("Failed to decode FileWrite");

        assert_eq!(decoded.command_id, 0);
        assert!(!decoded.is_create);
    }

    /// Test tool name inference from various executables.
    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_tool_name() {
        assert_eq!(infer_tool_name(b"/bin/bash"), "Bash");
        assert_eq!(infer_tool_name(b"/usr/bin/sh"), "Bash");
        assert_eq!(infer_tool_name(b"/usr/bin/zsh"), "Bash");
        assert_eq!(infer_tool_name(b"/usr/bin/python3"), "Python");
        assert_eq!(infer_tool_name(b"/usr/bin/node"), "Node");
        assert_eq!(infer_tool_name(b"/usr/bin/git"), "Git");
        assert_eq!(infer_tool_name(b"/home/user/.cargo/bin/cargo"), "Cargo");
        assert_eq!(infer_tool_name(b"docker"), "Docker");
        assert_eq!(infer_tool_name(b"/some/custom/tool"), "tool");
    }

    /// Test command output formatting.
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_command_output() {
        // stdout only
        assert_eq!(format_command_output(b"hello\n", b""), "hello\n");

        // stderr only
        assert_eq!(format_command_output(b"", b"error\n"), "[stderr]\nerror\n");

        // both
        assert_eq!(
            format_command_output(b"output\n", b"warning\n"),
            "output\n\n[stderr]\nwarning\n"
        );

        // empty
        assert_eq!(format_command_output(b"", b""), "");
    }

    /// Test error result creation for failed commands.
    #[test]
    #[serial_test::parallel(env)]
    fn test_command_error_result() {
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, test_metadata());

        adapter.on_command_start(CommandStart {
            command_id: 1,
            pid: 100,
            ppid: 1,
            cwd: b"/workspace".to_vec(),
            executable: b"/bin/false".to_vec(),
            args: vec![b"false".to_vec()],
            env: vec![],
            start_time_ns: 1_000_000_000,
        });

        // Add stderr output
        adapter.on_command_chunk(CommandChunk {
            command_id: 1,
            stream_type: 1, // stderr
            sequence_no: 0,
            data: b"Command failed\n".to_vec(),
            pty_offset: None,
            timestamp_ns: 1_000_500_000,
        });

        // End with error exit code
        let event = adapter
            .on_command_end(CommandEnd {
                command_id: 1,
                exit_code: 1,
                signal: 0,
                end_time_ns: 1_001_000_000,
            })
            .unwrap();

        match &event.kind {
            ObservedEventKind::ToolExecution { result, .. } => {
                assert!(result.is_error);
                assert!(result.content.contains("Exit code: 1"));
                assert!(result.content.contains("Command failed"));
            }
            _ => panic!("Expected ToolExecution event"),
        }
    }

    /// Test signal-terminated command.
    #[test]
    #[serial_test::parallel(env)]
    fn test_command_terminated_by_signal() {
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, test_metadata());

        adapter.on_command_start(CommandStart {
            command_id: 1,
            pid: 100,
            ppid: 1,
            cwd: b"/workspace".to_vec(),
            executable: b"/bin/sleep".to_vec(),
            args: vec![b"sleep".to_vec(), b"3600".to_vec()],
            env: vec![],
            start_time_ns: 1_000_000_000,
        });

        // End with signal (SIGTERM = 15)
        let event = adapter
            .on_command_end(CommandEnd {
                command_id: 1,
                exit_code: 0,
                signal: 15,
                end_time_ns: 1_001_000_000,
            })
            .unwrap();

        match &event.kind {
            ObservedEventKind::ToolExecution { result, .. } => {
                assert!(result.is_error);
                assert!(result.content.contains("Signal: 15"));
            }
            _ => panic!("Expected ToolExecution event"),
        }
    }

    /// Test into_timeline consumes the adapter.
    #[test]
    #[serial_test::parallel(env)]
    fn test_into_timeline() {
        let mut adapter = ShimEventAdapter::new(AgentType::MockAgent, test_metadata());

        adapter.on_file_write(FileWrite {
            command_id: 0,
            path: b"/test".to_vec(),
            bytes_written: 10,
            is_create: true,
            timestamp_ns: 1_000_000_000,
        });

        // Consume the adapter
        let timeline = adapter.into_timeline();

        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline.agent_type, AgentType::MockAgent);
        assert_eq!(timeline.session.session_id, "test-session");
    }

    /// Test that the recorded agent version reaches the timeline's metadata.
    #[test]
    #[serial_test::parallel(env)]
    fn test_set_agent_version_is_recorded_in_the_timeline() {
        let mut adapter = ShimEventAdapter::new(AgentType::Codex, test_metadata());
        assert_eq!(adapter.get_timeline().session.agent_version, None);
        adapter.set_agent_version("0.128.0");
        let timeline = adapter.into_timeline();
        assert_eq!(timeline.agent_type, AgentType::Codex);
        assert_eq!(timeline.session.agent_version.as_deref(), Some("0.128.0"));
    }

    /// Test that CommandEnd without matching Start returns None.
    #[test]
    #[serial_test::parallel(env)]
    fn test_command_end_without_start() {
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, test_metadata());

        // Try to end a command that was never started
        let result = adapter.on_command_end(CommandEnd {
            command_id: 999,
            exit_code: 0,
            signal: 0,
            end_time_ns: 1_000_000_000,
        });

        assert!(result.is_none());
        assert_eq!(adapter.get_timeline().len(), 0);
    }

    /// Test that CommandChunk for unknown command is handled gracefully.
    #[test]
    #[serial_test::parallel(env)]
    fn test_command_chunk_unknown_command() {
        let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, test_metadata());

        // Send chunk for non-existent command (should not panic)
        adapter.on_command_chunk(CommandChunk {
            command_id: 999,
            stream_type: 0,
            sequence_no: 0,
            data: b"orphaned data".to_vec(),
            pty_offset: None,
            timestamp_ns: 1_000_000_000,
        });

        // No events should be created
        assert_eq!(adapter.get_timeline().len(), 0);
    }
}
