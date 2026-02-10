// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! C-compatible FFI library for sending expected event notifications.
//!
//! This library provides a C ABI for test processes (like mock-agent-session) to send
//! expected event notifications to the llm-api-proxy's notification socket. The library
//! uses length-prefixed SSZ encoding for the wire protocol, matching the format used
//! by the proxy's `ExpectedEventsClient`.
//!
//! # Wire Protocol
//!
//! Messages are sent in length-prefixed SSZ format:
//! - Message format: [4-byte little-endian length][raw SSZ bytes]
//! - This library sends `ExpectedEventRequest::Event` messages
//!
//! # FFI Interface
//!
//! The library exposes the following C-compatible functions:
//!
//! - `ah_expected_events_connect`: Connect to the notification socket
//! - `ah_expected_events_send`: Send an expected event notification
//! - `ah_expected_events_disconnect`: Disconnect from the notification socket
//!
//! # Thread Safety
//!
//! The library uses a global connection state protected by a mutex. Only one connection
//! can be active at a time. All FFI functions are thread-safe.
//!
//! # Example (C)
//!
//! ```c
//! #include <stdint.h>
//!
//! // Connect to the notification socket
//! int32_t result = ah_expected_events_connect("/tmp/llm-events.sock");
//! if (result != 0) {
//!     // Handle connection error
//! }
//!
//! // Send an expected event
//! result = ah_expected_events_send(
//!     "toolu_123",           // tool_use_id
//!     "bash",                // tool_name
//!     "{\"command\": \"ls\"}" // args_json
//! );
//!
//! // Disconnect when done
//! ah_expected_events_disconnect();
//! ```

use libc::c_char;
use ssz::{Decode, Encode};
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};
use std::ffi::CStr;
use std::io::{Read, Write};
use std::sync::Mutex;
use std::time::SystemTime;
#[cfg(unix)]
use std::os::unix::net::UnixStream;

#[cfg(unix)]
type NotifierSocket = UnixStream;
#[cfg(not(unix))]
type NotifierSocket = std::io::Cursor<Vec<u8>>;

/// Global connection state for the FFI layer.
///
/// Only one connection can be active at a time. This is intentional since
/// test processes typically have a single LLM session to track.
static CONNECTION: Mutex<Option<NotifierConnection>> = Mutex::new(None);

/// Connection state for the expected events notifier.
struct NotifierConnection {
    /// Unix socket stream to the notification socket
    stream: NotifierSocket,
    /// Session identifier for correlation
    session_id: String,
    /// Next event index to use
    next_index: u32,
}

/// Result codes for FFI functions.
///
/// These match common POSIX errno values for interoperability.
#[repr(i32)]
pub enum NotifierResult {
    /// Success
    Ok = 0,
    /// Invalid argument (EINVAL)
    InvalidArg = 22,
    /// Connection refused (ECONNREFUSED)
    ConnectionRefused = 111,
    /// Not connected (ENOTCONN)
    NotConnected = 107,
    /// IO error (EIO)
    IoError = 5,
    /// Already connected (EISCONN)
    AlreadyConnected = 106,
    /// Encoding error
    EncodingError = 84,
}

/// Expected event notification sent to the proxy.
///
/// This type mirrors `ExpectedEventRequest` from `ah-core` for SSZ compatibility
/// with the notification socket protocol.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum ExpectedEventRequest {
    /// A new expected event was extracted from an LLM response.
    Event(ExpectedEventData),
    /// The LLM response is complete (session/turn ended).
    SessionEnd(Vec<u8>),
}

/// Data for an expected event notification.
///
/// This type mirrors `ExpectedEventData` from `ah-core` for SSZ compatibility.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ExpectedEventData {
    /// Session identifier (UTF-8 encoded)
    pub session_id: Vec<u8>,
    /// Sequential index in the expected event timeline
    pub event_index: u32,
    /// Tool name (UTF-8 encoded)
    pub tool_name: Vec<u8>,
    /// Tool use ID from the LLM response (UTF-8 encoded)
    pub tool_use_id: Vec<u8>,
    /// Type of signature for matching (0=FilePath, 1=CommandPrefix, 2=ArgsHash)
    pub signature_type: u8,
    /// Signature value (interpretation depends on signature_type)
    pub signature_value: Vec<u8>,
    /// Whether this tool may modify the filesystem
    pub may_modify_fs: bool,
    /// Source format (0=OpenAI, 1=Anthropic)
    pub source_format: u8,
    /// When the LLM response was received (nanoseconds since Unix epoch)
    pub received_at_ns: u64,
}

/// Response from the server acknowledging expected event notifications.
///
/// This type mirrors `ExpectedEventResponse` from `ah-core` for SSZ compatibility.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum ExpectedEventResponse {
    /// Acknowledgement of a received event.
    Ack(u32),
    /// Error response.
    Error(Vec<u8>),
}

/// Signature type constants.
pub mod signature_types {
    /// Signature is a file path
    pub const FILE_PATH: u8 = 0;
    /// Signature is a command prefix
    pub const COMMAND_PREFIX: u8 = 1;
    /// Signature is a hash of the full arguments
    pub const ARGS_HASH: u8 = 2;
}

/// Source format constants.
pub mod source_formats {
    /// OpenAI API format
    pub const OPENAI: u8 = 0;
    /// Anthropic API format
    pub const ANTHROPIC: u8 = 1;
}

/// Connect to the notification socket.
///
/// This function establishes a connection to the llm-api-proxy notification socket.
/// Only one connection can be active at a time - calling this while already connected
/// will return `AlreadyConnected`.
///
/// # Arguments
///
/// * `socket_path` - Path to the Unix socket (null-terminated C string)
///
/// # Returns
///
/// * `0` on success
/// * Non-zero error code on failure (see `NotifierResult`)
///
/// # Safety
///
/// - `socket_path` must be a valid null-terminated C string
/// - `socket_path` must point to valid memory
#[no_mangle]
pub unsafe extern "C" fn ah_expected_events_connect(socket_path: *const c_char) -> i32 {
    ah_expected_events_connect_with_session(socket_path, std::ptr::null())
}

/// Connect to the notification socket with a custom session ID.
///
/// # Arguments
///
/// * `socket_path` - Path to the Unix socket (null-terminated C string)
/// * `session_id` - Custom session ID (null-terminated C string, or null for default)
///
/// # Returns
///
/// * `0` on success
/// * Non-zero error code on failure
///
/// # Safety
///
/// - Both pointers must be either null or valid null-terminated C strings
#[no_mangle]
pub unsafe extern "C" fn ah_expected_events_connect_with_session(
    socket_path: *const c_char,
    session_id: *const c_char,
) -> i32 {
    // Validate socket_path
    if socket_path.is_null() {
        return NotifierResult::InvalidArg as i32;
    }

    let path_str = match unsafe { CStr::from_ptr(socket_path) }.to_str() {
        Ok(s) => s,
        Err(_) => return NotifierResult::InvalidArg as i32,
    };

    // Parse optional session_id
    let session = if session_id.is_null() {
        format!("ffi-session-{}", std::process::id())
    } else {
        match unsafe { CStr::from_ptr(session_id) }.to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return NotifierResult::InvalidArg as i32,
        }
    };

    // Acquire lock and check current state
    let mut guard = match CONNECTION.lock() {
        Ok(g) => g,
        Err(_) => return NotifierResult::IoError as i32,
    };

    if guard.is_some() {
        return NotifierResult::AlreadyConnected as i32;
    }

    // Attempt to connect
    let stream = match connect_socket(path_str) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("Failed to connect to {}: {}", path_str, e);
            return if e.kind() == std::io::ErrorKind::ConnectionRefused {
                NotifierResult::ConnectionRefused as i32
            } else {
                NotifierResult::IoError as i32
            };
        }
    };

    // Set non-blocking to avoid hangs on read/write
    if let Err(e) = set_blocking_mode(&stream) {
        tracing::warn!("Failed to set blocking mode: {}", e);
    }

    // Store connection
    *guard = Some(NotifierConnection {
        stream,
        session_id: session,
        next_index: 0,
    });

    NotifierResult::Ok as i32
}

/// Send an expected event notification.
///
/// This function sends an expected event to the notification socket. The event
/// will be encoded in SSZ format and sent with a length prefix.
///
/// # Arguments
///
/// * `tool_use_id` - The tool_use_id from the LLM response (null-terminated C string)
/// * `tool_name` - Name of the tool being called (null-terminated C string)
/// * `args_json` - Tool arguments as JSON (null-terminated C string)
///
/// # Returns
///
/// * `0` on success
/// * Non-zero error code on failure (see `NotifierResult`)
///
/// # Safety
///
/// - All pointer arguments must be valid null-terminated C strings
/// - All pointer arguments must point to valid memory
#[no_mangle]
pub unsafe extern "C" fn ah_expected_events_send(
    tool_use_id: *const c_char,
    tool_name: *const c_char,
    args_json: *const c_char,
) -> i32 {
    // Parse source_format as Anthropic by default (most common case)
    ah_expected_events_send_full(tool_use_id, tool_name, args_json, source_formats::ANTHROPIC)
}

/// Send an expected event notification with full options.
///
/// # Arguments
///
/// * `tool_use_id` - The tool_use_id from the LLM response
/// * `tool_name` - Name of the tool being called
/// * `args_json` - Tool arguments as JSON
/// * `source_format` - API format (0=OpenAI, 1=Anthropic)
///
/// # Returns
///
/// * `0` on success
/// * Non-zero error code on failure
///
/// # Safety
///
/// - All pointer arguments must be valid null-terminated C strings
#[no_mangle]
pub unsafe extern "C" fn ah_expected_events_send_full(
    tool_use_id: *const c_char,
    tool_name: *const c_char,
    args_json: *const c_char,
    source_format: u8,
) -> i32 {
    // Validate arguments
    if tool_use_id.is_null() || tool_name.is_null() || args_json.is_null() {
        return NotifierResult::InvalidArg as i32;
    }

    let tool_use_id_str = match unsafe { CStr::from_ptr(tool_use_id) }.to_str() {
        Ok(s) => s,
        Err(_) => return NotifierResult::InvalidArg as i32,
    };

    let tool_name_str = match unsafe { CStr::from_ptr(tool_name) }.to_str() {
        Ok(s) => s,
        Err(_) => return NotifierResult::InvalidArg as i32,
    };

    let args_json_str = match unsafe { CStr::from_ptr(args_json) }.to_str() {
        Ok(s) => s,
        Err(_) => return NotifierResult::InvalidArg as i32,
    };

    // Acquire lock
    let mut guard = match CONNECTION.lock() {
        Ok(g) => g,
        Err(_) => return NotifierResult::IoError as i32,
    };

    let conn = match guard.as_mut() {
        Some(c) => c,
        None => return NotifierResult::NotConnected as i32,
    };

    // Create the event data
    let (signature_type, signature_value) = create_signature(tool_name_str, args_json_str);
    let may_modify_fs = determine_may_modify_fs(tool_name_str);

    let event_data = ExpectedEventData {
        session_id: conn.session_id.as_bytes().to_vec(),
        event_index: conn.next_index,
        tool_name: tool_name_str.as_bytes().to_vec(),
        tool_use_id: tool_use_id_str.as_bytes().to_vec(),
        signature_type,
        signature_value,
        may_modify_fs,
        source_format,
        received_at_ns: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0),
    };

    let request = ExpectedEventRequest::Event(event_data);

    // Encode to SSZ
    let ssz_bytes = request.as_ssz_bytes();
    let len = ssz_bytes.len() as u32;

    // Write length prefix (little-endian)
    if let Err(e) = conn.stream.write_all(&len.to_le_bytes()) {
        tracing::error!("Failed to write length prefix: {}", e);
        return NotifierResult::IoError as i32;
    }

    // Write SSZ bytes
    if let Err(e) = conn.stream.write_all(&ssz_bytes) {
        tracing::error!("Failed to write SSZ data: {}", e);
        return NotifierResult::IoError as i32;
    }

    // Flush
    if let Err(e) = conn.stream.flush() {
        tracing::error!("Failed to flush stream: {}", e);
        return NotifierResult::IoError as i32;
    }

    // Increment event index
    conn.next_index += 1;

    NotifierResult::Ok as i32
}

/// Send a session end notification.
///
/// This signals that the current LLM response/turn has completed.
///
/// # Returns
///
/// * `0` on success
/// * Non-zero error code on failure
#[no_mangle]
pub extern "C" fn ah_expected_events_send_session_end() -> i32 {
    // Acquire lock
    let mut guard = match CONNECTION.lock() {
        Ok(g) => g,
        Err(_) => return NotifierResult::IoError as i32,
    };

    let conn = match guard.as_mut() {
        Some(c) => c,
        None => return NotifierResult::NotConnected as i32,
    };

    let request = ExpectedEventRequest::SessionEnd(conn.session_id.as_bytes().to_vec());

    // Encode to SSZ
    let ssz_bytes = request.as_ssz_bytes();
    let len = ssz_bytes.len() as u32;

    // Write length prefix (little-endian)
    if let Err(e) = conn.stream.write_all(&len.to_le_bytes()) {
        tracing::error!("Failed to write length prefix: {}", e);
        return NotifierResult::IoError as i32;
    }

    // Write SSZ bytes
    if let Err(e) = conn.stream.write_all(&ssz_bytes) {
        tracing::error!("Failed to write SSZ data: {}", e);
        return NotifierResult::IoError as i32;
    }

    // Flush
    if let Err(e) = conn.stream.flush() {
        tracing::error!("Failed to flush stream: {}", e);
        return NotifierResult::IoError as i32;
    }

    NotifierResult::Ok as i32
}

/// Disconnect from the notification socket.
///
/// This closes the connection and releases resources. It is safe to call
/// this function even if not connected.
#[no_mangle]
pub extern "C" fn ah_expected_events_disconnect() {
    // Acquire lock and clear connection
    if let Ok(mut guard) = CONNECTION.lock() {
        *guard = None;
    }
}

/// Check if currently connected.
///
/// # Returns
///
/// * `1` if connected
/// * `0` if not connected
#[no_mangle]
pub extern "C" fn ah_expected_events_is_connected() -> i32 {
    match CONNECTION.lock() {
        Ok(guard) => {
            if guard.is_some() {
                1
            } else {
                0
            }
        }
        Err(_) => 0,
    }
}

/// Get the current event index.
///
/// This returns the index that will be used for the next event sent.
///
/// # Returns
///
/// * Current event index (0 if not connected)
#[no_mangle]
pub extern "C" fn ah_expected_events_get_index() -> u32 {
    match CONNECTION.lock() {
        Ok(guard) => guard.as_ref().map(|c| c.next_index).unwrap_or(0),
        Err(_) => 0,
    }
}

/// Create a signature for the given tool and arguments.
///
/// This mirrors the logic from `ExpectedEvent::create_signature` in `ah-core`.
fn create_signature(tool_name: &str, args_json: &str) -> (u8, Vec<u8>) {
    let normalized = normalize_tool_name(tool_name);

    // Parse JSON to extract signature
    let args: serde_json::Value =
        serde_json::from_str(args_json).unwrap_or(serde_json::Value::Null);

    match normalized.as_str() {
        // File path based matching for file operations
        "read_file" | "write_file" | "edit_file" | "read" | "write" | "edit"
        | "str_replace_editor" | "file_read" | "file_write" => {
            // Try common path field names
            if let Some(path) = args
                .get("path")
                .or_else(|| args.get("file_path"))
                .or_else(|| args.get("file"))
                .or_else(|| args.get("filename"))
                .and_then(|v| v.as_str())
            {
                return (signature_types::FILE_PATH, path.as_bytes().to_vec());
            }
        }

        // Command prefix based matching for shell commands
        "bash" | "shell" | "execute" | "run" | "exec" | "terminal" => {
            if let Some(command) = args
                .get("command")
                .or_else(|| args.get("cmd"))
                .or_else(|| args.get("script"))
                .and_then(|v| v.as_str())
            {
                // Extract the first word/command as prefix
                if let Some(prefix) = command.split_whitespace().next() {
                    if !prefix.is_empty() {
                        return (signature_types::COMMAND_PREFIX, prefix.as_bytes().to_vec());
                    }
                }
            }
        }

        _ => {}
    }

    // Fallback: hash the entire arguments
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    args_json.hash(&mut hasher);
    let hash = format!("{:016x}", hasher.finish());
    (signature_types::ARGS_HASH, hash.as_bytes().to_vec())
}

/// Determine if a tool may modify the filesystem.
///
/// This mirrors the logic from `ExpectedEvent::determine_may_modify_fs` in `ah-core`.
fn determine_may_modify_fs(tool_name: &str) -> bool {
    let normalized = normalize_tool_name(tool_name);

    match normalized.as_str() {
        // Read-only operations
        "read_file" | "read" | "file_read" | "cat" | "head" | "tail" => false,
        "search" | "grep" | "find" | "glob" | "ls" | "dir" => false,
        "git_status" | "git_log" | "git_diff" | "git_show" => false,
        "web_search" | "web_fetch" | "browse" => false,
        "think" | "thinking" | "reason" => false,

        // Write operations - definitely modify fs
        "write_file" | "write" | "file_write" | "create_file" => true,
        "edit_file" | "edit" | "str_replace_editor" | "patch" => true,
        "delete_file" | "remove" | "rm" | "unlink" => true,
        "mkdir" | "rmdir" | "create_directory" | "remove_directory" => true,
        "move" | "mv" | "rename" | "copy" | "cp" => true,

        // Shell commands - may modify fs
        "bash" | "shell" | "execute" | "run" | "exec" | "terminal" => true,

        // Git write operations
        "git_add" | "git_commit" | "git_push" | "git_checkout" | "git_reset" => true,

        // Unknown tools - be conservative
        _ => true,
    }
}

/// Normalize tool names across different agent implementations.
fn normalize_tool_name(tool_name: &str) -> String {
    let lower = tool_name.to_lowercase();

    match lower.as_str() {
        // File reading
        "read_file" | "readfile" | "file_read" | "fileread" | "read" => "read_file".to_string(),

        // File writing
        "write_file" | "writefile" | "file_write" | "filewrite" | "write" | "create_file" => {
            "write_file".to_string()
        }

        // File editing
        "edit_file" | "editfile" | "file_edit" | "fileedit" | "edit" | "str_replace_editor"
        | "str_replace" => "edit_file".to_string(),

        // Shell execution
        "bash" | "shell" | "execute" | "run" | "exec" | "terminal" | "run_command"
        | "execute_command" => "bash".to_string(),

        // Search operations
        "search" | "grep" | "ripgrep" | "rg" | "find" | "glob" => "search".to_string(),

        // Keep others as-is (lowercased)
        _ => lower,
    }
}

// ============================================================================
// Rust API (for use in Rust tests and integration)
// ============================================================================

/// Rust-native notifier client.
///
/// This provides a more ergonomic Rust API compared to the FFI functions.
/// Use this for Rust tests and internal integration.
pub struct ExpectedEventsNotifier {
    stream: NotifierSocket,
    session_id: String,
    next_index: u32,
}

/// Error type for the Rust API.
#[derive(Debug, thiserror::Error)]
pub enum NotifierError {
    /// IO error during socket communication
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    /// SSZ encoding error
    #[error("Encoding error: {0}")]
    Encoding(String),

    /// SSZ decoding error
    #[error("Decoding error: {0}")]
    Decoding(String),

    /// Connection was closed
    #[error("Connection closed")]
    ConnectionClosed,
}

impl ExpectedEventsNotifier {
    /// Connect to the notification socket.
    ///
    /// # Arguments
    ///
    /// * `socket_path` - Path to the Unix socket
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let notifier = ExpectedEventsNotifier::connect("/tmp/events.sock")?;
    /// ```
    pub fn connect(socket_path: &str) -> Result<Self, NotifierError> {
        Self::connect_with_session(socket_path, None)
    }

    /// Connect to the notification socket with a custom session ID.
    pub fn connect_with_session(
        socket_path: &str,
        session_id: Option<&str>,
    ) -> Result<Self, NotifierError> {
        let stream = connect_socket(socket_path)?;
        set_blocking_mode(&stream)?;

        let session = session_id
            .map(String::from)
            .unwrap_or_else(|| format!("rust-session-{}", std::process::id()));

        Ok(Self {
            stream,
            session_id: session,
            next_index: 0,
        })
    }

    /// Send an expected event notification.
    ///
    /// # Arguments
    ///
    /// * `tool_use_id` - The tool_use_id from the LLM response
    /// * `tool_name` - Name of the tool being called
    /// * `args_json` - Tool arguments as JSON string
    pub fn send(
        &mut self,
        tool_use_id: &str,
        tool_name: &str,
        args_json: &str,
    ) -> Result<u32, NotifierError> {
        self.send_full(tool_use_id, tool_name, args_json, source_formats::ANTHROPIC)
    }

    /// Send an expected event notification with full options.
    pub fn send_full(
        &mut self,
        tool_use_id: &str,
        tool_name: &str,
        args_json: &str,
        source_format: u8,
    ) -> Result<u32, NotifierError> {
        let (signature_type, signature_value) = create_signature(tool_name, args_json);
        let may_modify_fs = determine_may_modify_fs(tool_name);

        let event_data = ExpectedEventData {
            session_id: self.session_id.as_bytes().to_vec(),
            event_index: self.next_index,
            tool_name: tool_name.as_bytes().to_vec(),
            tool_use_id: tool_use_id.as_bytes().to_vec(),
            signature_type,
            signature_value,
            may_modify_fs,
            source_format,
            received_at_ns: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0),
        };

        let request = ExpectedEventRequest::Event(event_data);
        self.send_request(&request)?;

        let index = self.next_index;
        self.next_index += 1;
        Ok(index)
    }

    /// Send a session end notification.
    pub fn send_session_end(&mut self) -> Result<(), NotifierError> {
        let request = ExpectedEventRequest::SessionEnd(self.session_id.as_bytes().to_vec());
        self.send_request(&request)
    }

    /// Internal method to send a request.
    fn send_request(&mut self, request: &ExpectedEventRequest) -> Result<(), NotifierError> {
        let ssz_bytes = request.as_ssz_bytes();
        let len = ssz_bytes.len() as u32;

        // Write length prefix
        self.stream.write_all(&len.to_le_bytes())?;

        // Write SSZ bytes
        self.stream.write_all(&ssz_bytes)?;

        // Flush
        self.stream.flush()?;

        Ok(())
    }

    /// Receive a response from the server.
    ///
    /// This blocks until a response is received.
    pub fn recv_response(&mut self) -> Result<ExpectedEventResponse, NotifierError> {
        // Read length prefix
        let mut len_buf = [0u8; 4];
        self.stream.read_exact(&mut len_buf)?;
        let len = u32::from_le_bytes(len_buf) as usize;

        // Validate length
        if len > 1024 * 1024 {
            return Err(NotifierError::Decoding(format!(
                "Message too large: {} bytes",
                len
            )));
        }

        // Read SSZ bytes
        let mut buf = vec![0u8; len];
        self.stream.read_exact(&mut buf)?;

        // Decode
        ExpectedEventResponse::from_ssz_bytes(&buf)
            .map_err(|e| NotifierError::Decoding(format!("{:?}", e)))
    }

    /// Get the session ID.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Get the current event index.
    pub fn current_index(&self) -> u32 {
        self.next_index
    }
}

#[cfg(unix)]
fn connect_socket(socket_path: &str) -> std::io::Result<NotifierSocket> {
    UnixStream::connect(socket_path)
}

#[cfg(not(unix))]
fn connect_socket(_socket_path: &str) -> std::io::Result<NotifierSocket> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "libah-expected-events-notifier currently supports only Unix sockets",
    ))
}

#[cfg(unix)]
fn set_blocking_mode(stream: &NotifierSocket) -> std::io::Result<()> {
    stream.set_nonblocking(false)
}

#[cfg(not(unix))]
fn set_blocking_mode(_stream: &NotifierSocket) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test SSZ encoding/decoding of ExpectedEventData.
    #[test]
    fn test_expected_event_data_ssz_roundtrip() {
        let data = ExpectedEventData {
            session_id: b"test-session".to_vec(),
            event_index: 42,
            tool_name: b"bash".to_vec(),
            tool_use_id: b"toolu_123".to_vec(),
            signature_type: signature_types::COMMAND_PREFIX,
            signature_value: b"cargo".to_vec(),
            may_modify_fs: true,
            source_format: source_formats::ANTHROPIC,
            received_at_ns: 1_706_300_000_000_000_000,
        };

        let encoded = data.as_ssz_bytes();
        let decoded = ExpectedEventData::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, data);
    }

    /// Test SSZ encoding/decoding of ExpectedEventRequest::Event.
    #[test]
    fn test_expected_event_request_event_roundtrip() {
        let data = ExpectedEventData {
            session_id: b"session-1".to_vec(),
            event_index: 0,
            tool_name: b"read_file".to_vec(),
            tool_use_id: b"toolu_abc".to_vec(),
            signature_type: signature_types::FILE_PATH,
            signature_value: b"src/main.rs".to_vec(),
            may_modify_fs: false,
            source_format: source_formats::OPENAI,
            received_at_ns: 0,
        };

        let request = ExpectedEventRequest::Event(data);
        let encoded = request.as_ssz_bytes();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, request);
    }

    /// Test SSZ encoding/decoding of ExpectedEventRequest::SessionEnd.
    #[test]
    fn test_expected_event_request_session_end_roundtrip() {
        let request = ExpectedEventRequest::SessionEnd(b"session-ended".to_vec());
        let encoded = request.as_ssz_bytes();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, request);
    }

    /// Test SSZ encoding/decoding of ExpectedEventResponse.
    #[test]
    fn test_expected_event_response_roundtrip() {
        let response = ExpectedEventResponse::Ack(123);
        let encoded = response.as_ssz_bytes();
        let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded).expect("Failed to decode");
        assert_eq!(decoded, response);

        let response = ExpectedEventResponse::Error(b"test error".to_vec());
        let encoded = response.as_ssz_bytes();
        let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded).expect("Failed to decode");
        assert_eq!(decoded, response);
    }

    /// Test signature creation for file operations.
    #[test]
    fn test_create_signature_file_path() {
        let (sig_type, sig_value) = create_signature("read_file", r#"{"path": "src/lib.rs"}"#);
        assert_eq!(sig_type, signature_types::FILE_PATH);
        assert_eq!(sig_value, b"src/lib.rs");

        let (sig_type, sig_value) =
            create_signature("write_file", r#"{"file_path": "/tmp/out.txt"}"#);
        assert_eq!(sig_type, signature_types::FILE_PATH);
        assert_eq!(sig_value, b"/tmp/out.txt");
    }

    /// Test signature creation for shell commands.
    #[test]
    fn test_create_signature_command_prefix() {
        let (sig_type, sig_value) = create_signature("bash", r#"{"command": "cargo build"}"#);
        assert_eq!(sig_type, signature_types::COMMAND_PREFIX);
        assert_eq!(sig_value, b"cargo");

        let (sig_type, sig_value) = create_signature("shell", r#"{"cmd": "git status"}"#);
        assert_eq!(sig_type, signature_types::COMMAND_PREFIX);
        assert_eq!(sig_value, b"git");
    }

    /// Test signature creation fallback to hash.
    #[test]
    fn test_create_signature_args_hash() {
        let (sig_type, _sig_value) = create_signature("custom_tool", r#"{"param": "value"}"#);
        assert_eq!(sig_type, signature_types::ARGS_HASH);
    }

    /// Test may_modify_fs determination.
    #[test]
    fn test_determine_may_modify_fs() {
        // Read-only
        assert!(!determine_may_modify_fs("read_file"));
        assert!(!determine_may_modify_fs("search"));
        assert!(!determine_may_modify_fs("grep"));

        // Write
        assert!(determine_may_modify_fs("write_file"));
        assert!(determine_may_modify_fs("edit_file"));
        assert!(determine_may_modify_fs("bash"));
        assert!(determine_may_modify_fs("mkdir"));

        // Unknown (conservative)
        assert!(determine_may_modify_fs("unknown_tool"));
    }

    /// Test tool name normalization.
    #[test]
    fn test_normalize_tool_name() {
        assert_eq!(normalize_tool_name("read_file"), "read_file");
        assert_eq!(normalize_tool_name("ReadFile"), "read_file");
        assert_eq!(normalize_tool_name("bash"), "bash");
        assert_eq!(normalize_tool_name("shell"), "bash");
        assert_eq!(normalize_tool_name("execute"), "bash");
    }

    /// Test FFI connect returns error when socket doesn't exist.
    #[test]
    fn test_ffi_connect_nonexistent_socket() {
        unsafe {
            let path = std::ffi::CString::new("/nonexistent/path/to/socket.sock").unwrap();
            let result = ah_expected_events_connect(path.as_ptr());
            // Should fail with connection refused or IO error
            assert_ne!(result, NotifierResult::Ok as i32);
        }
    }

    /// Test FFI connect with null pointer.
    #[test]
    fn test_ffi_connect_null_pointer() {
        unsafe {
            let result = ah_expected_events_connect(std::ptr::null());
            assert_eq!(result, NotifierResult::InvalidArg as i32);
        }
    }

    /// Test FFI send when not connected.
    #[test]
    fn test_ffi_send_not_connected() {
        // Ensure we're disconnected
        ah_expected_events_disconnect();

        unsafe {
            let tool_use_id = std::ffi::CString::new("toolu_123").unwrap();
            let tool_name = std::ffi::CString::new("bash").unwrap();
            let args = std::ffi::CString::new(r#"{"command": "ls"}"#).unwrap();

            let result =
                ah_expected_events_send(tool_use_id.as_ptr(), tool_name.as_ptr(), args.as_ptr());
            assert_eq!(result, NotifierResult::NotConnected as i32);
        }
    }

    /// Test FFI is_connected when not connected.
    #[test]
    fn test_ffi_is_connected() {
        ah_expected_events_disconnect();
        assert_eq!(ah_expected_events_is_connected(), 0);
    }

    /// Test FFI get_index when not connected.
    #[test]
    fn test_ffi_get_index_not_connected() {
        ah_expected_events_disconnect();
        assert_eq!(ah_expected_events_get_index(), 0);
    }
}
