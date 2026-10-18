// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSZ-based message types for command trace protocol

// Note: Using u32 for serialization instead of c_int to work with SSZ
use ssz_derive::{Decode, Encode};

// SSZ Union-based request/response types for type-safe communication
// Using Vec<u8> for strings as SSZ supports variable-length byte vectors

/// Request union - each variant contains operation-specific data
///
/// The ordering of variants matters for SSZ union encoding - new variants
/// must be added at the end to maintain backward compatibility with existing
/// encoded messages.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum Request {
    /// Handshake request from shim
    Handshake(HandshakeMessage),
    /// Command start notification from shim
    CommandStart(CommandStart),
    /// Command output chunk from shim
    CommandChunk(CommandChunk),
    /// Command execution ended notification from shim
    CommandEnd(CommandEnd),
    /// File write detected by shim
    FileWrite(FileWrite),
    /// Insert a per-command allowlist entry into the server-owned allowlist
    /// (Proxy-Driven-Command-Routing M20 step 2). Idempotent by signature.
    AllowlistInsert(AllowlistInsert),
    /// Atomically match `command` against the server-owned allowlist and, on a
    /// hit, consume (remove) the entry. The response's `route` flag tells the
    /// shim whether to rewrite-route this exec to the remote (`true`) or run it
    /// local (`false`). @spec specs/Proxy-Driven-Command-Routing.md
    AllowlistMatchConsume(AllowlistMatchConsume),
}

/// Response union - each variant contains operation-specific response data
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum Response {
    /// Handshake response from recorder
    Handshake(HandshakeResponse),
    /// Acknowledgement of an [`AllowlistInsert`] request.
    AllowlistInsert(AllowlistInsertResponse),
    /// Result of an [`AllowlistMatchConsume`] request.
    AllowlistMatchConsume(AllowlistMatchConsumeResponse),
}

/// Insert a per-command allowlist entry (server-owned allowlist transport).
///
/// The `command` is the declared shell-command signature the matcher normalizes
/// and looks for inside an intercepted exec. Insert is idempotent by signature;
/// the optional disambiguators mirror the shared `AllowlistEntry` model and are
/// reserved for the proxy-sourced population step (they do not affect matching).
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AllowlistInsert {
    /// The declared shell command signature (normalized command string bytes).
    pub command: Vec<u8>,
    /// Optional working directory the command was declared for (unused by the
    /// current matcher; reserved for later disambiguation).
    pub cwd: Option<Vec<u8>>,
    /// Optional proxy/ACP `tool_use` correlation id (unused by the current
    /// matcher; reserved for proxy-sourced population).
    pub tool_use_id: Option<Vec<u8>>,
}

/// Acknowledgement of an [`AllowlistInsert`].
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AllowlistInsertResponse {
    /// `true` when the entry was newly added; `false` when a same-signature
    /// entry was already present (idempotent no-op).
    pub inserted: bool,
}

/// Atomically match a rendered exec command against the server-owned allowlist
/// and consume the matching entry on a hit (consume-on-match).
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AllowlistMatchConsume {
    /// The rendered command string (after the shim's real-exec-target
    /// normalization) to match against allowlist entries.
    pub command: Vec<u8>,
}

/// Result of an [`AllowlistMatchConsume`].
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AllowlistMatchConsumeResponse {
    /// `true` = an entry matched and was consumed; the shim should rewrite-route
    /// this exec to the remote. `false` = no match; the shim runs it local.
    pub route: bool,
}

/// Top-level message union for command trace communication
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum CommandTraceMessage {
    /// Handshake request from shim
    HandshakeRequest(HandshakeMessage),
    /// Handshake response from recorder
    HandshakeResponse(HandshakeResponse),
    /// Command execution started
    CommandStart(CommandStart),
    /// Command output chunk (stdout/stderr)
    CommandChunk(CommandChunk),
    /// Command execution ended
    CommandEnd(CommandEnd),
    /// File write detected
    FileWrite(FileWrite),
}

/// Handshake message sent by shim on initialization
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct HandshakeMessage {
    /// Protocol version (e.g., "1.0")
    pub version: Vec<u8>,
    /// Process ID of the shim
    pub pid: u32,
    /// Platform identifier ("macos", "linux")
    pub platform: Vec<u8>,
}

/// Response to handshake (acknowledgement)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct HandshakeResponse {
    /// Success flag
    pub success: bool,
    /// Optional error message if success is false
    pub error_message: Option<Vec<u8>>,
}

/// Command execution started event
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct CommandStart {
    /// The traced process this start is about — its pid, see
    /// [`crate::command_id_for_pid`]; `0` when unattributed.
    pub command_id: u64,
    /// Process ID of the command
    pub pid: u32,
    /// Parent process ID
    pub ppid: u32,
    /// Working directory path
    pub cwd: Vec<u8>,
    /// Executable path
    pub executable: Vec<u8>,
    /// Command line arguments (argv)
    pub args: Vec<Vec<u8>>,
    /// Environment variables (key=value pairs)
    pub env: Vec<Vec<u8>>,
    /// Timestamp when command started (nanoseconds since Unix epoch)
    pub start_time_ns: u64,
}

/// Command output chunk event
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct CommandChunk {
    /// The traced process that wrote this chunk ([`crate::command_id_for_pid`]);
    /// `0` when unattributed.
    pub command_id: u64,
    /// Stream type: 0=stdout, 1=stderr
    pub stream_type: u8,
    /// Sequence number within this stream (for ordering)
    pub sequence_no: u64,
    /// Raw output data
    pub data: Vec<u8>,
    /// PTY byte offset if available (for correlation with .ahr files)
    pub pty_offset: Option<u64>,
    /// Timestamp when chunk was captured (nanoseconds since Unix epoch)
    pub timestamp_ns: u64,
}

/// Command execution ended event
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct CommandEnd {
    /// The traced process that ended ([`crate::command_id_for_pid`]) — the
    /// only thing that names it, since the message carries no pid; `0` when
    /// unattributed.
    pub command_id: u64,
    /// Exit code (0 for success)
    pub exit_code: u32,
    /// Signal number if terminated by signal (0 otherwise)
    pub signal: u32,
    /// Timestamp when command ended (nanoseconds since Unix epoch)
    pub end_time_ns: u64,
}

/// File write event detected by shim.
///
/// This event is generated when the shim intercepts a file write operation,
/// allowing the recorder to track file modifications made by commands.
/// The shim captures this by intercepting libc functions like `write()`,
/// `pwrite()`, or `writev()` on file descriptors opened for writing.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FileWrite {
    /// Command ID that wrote the file (0 if unknown/unattributable).
    ///
    /// This allows correlating file writes with specific command executions.
    /// A value of 0 indicates the write could not be attributed to a tracked command.
    pub command_id: u64,
    /// Full path to the file written.
    ///
    /// This is the resolved absolute path at the time of the write operation.
    /// Stored as bytes to handle non-UTF8 paths on Unix systems.
    pub path: Vec<u8>,
    /// Number of bytes written in this operation.
    ///
    /// For multiple write operations to the same file, each generates a separate
    /// FileWrite event. The total bytes written is the sum of all events.
    pub bytes_written: u64,
    /// Whether this was a file creation (true) or modification of existing file (false).
    ///
    /// This is determined by checking if the file existed before the write operation.
    pub is_create: bool,
    /// Timestamp when write completed (nanoseconds since Unix epoch).
    ///
    /// Uses the same time source as other timestamp fields in the protocol.
    pub timestamp_ns: u64,
}

/// Legacy enum for backward compatibility (used in domain types)
#[derive(Clone, Debug, PartialEq)]
pub enum CommandEvent {
    Start(CommandStart),
    Chunk(CommandChunk),
    End(CommandEnd),
    FileWrite(FileWrite),
}

impl From<CommandStart> for CommandEvent {
    fn from(event: CommandStart) -> Self {
        CommandEvent::Start(event)
    }
}

impl From<CommandChunk> for CommandEvent {
    fn from(event: CommandChunk) -> Self {
        CommandEvent::Chunk(event)
    }
}

impl From<CommandEnd> for CommandEvent {
    fn from(event: CommandEnd) -> Self {
        CommandEvent::End(event)
    }
}

impl From<FileWrite> for CommandEvent {
    fn from(event: FileWrite) -> Self {
        CommandEvent::FileWrite(event)
    }
}
