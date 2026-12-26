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
/// encoded messages. `appending_a_variant_keeps_every_existing_encoding_decodable`
/// below holds that: it asserts the historical index of each pre-existing
/// variant and decodes a frame assembled the way an older peer sends it.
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
    /// The exec-time veto: the shim asks, **before** it execs a
    /// destructive-class command, whether this expanded `argv` may run.
    /// Synchronous — the shim waits for [`Response::ExecCheck`] and denies the
    /// exec when no answer arrives. @spec specs/Agent-Safety-Prompts.md
    /// § "Exec-time veto"
    ExecCheck(ExecCheckRequest),
    /// The last report of a process that goes on running: from here on its
    /// shim is silent. @spec specs/Command-Execution-Tracing.md § 10
    ReportsEnd(ReportsEnd),
    /// The exec-time veto for a command whose check needs values from the
    /// environment its exec passes ([`crate::exec_veto::environment_names`]):
    /// the same question as [`Request::ExecCheck`], with those entries.
    /// Answered by [`Response::ExecCheck`]. @spec
    /// specs/Agent-Safety-Prompts.md § "Exec-time veto"
    ExecCheckWithEnvironment(ExecCheckEnvironmentRequest),
}

/// The union indices of the two exec-check requests, [`Request::ExecCheck`]
/// and [`Request::ExecCheckWithEnvironment`]: a server that cannot decode a
/// frame starting with one of them still owes the waiting shim a refusal.
pub const EXEC_CHECK_SELECTORS: [u8; 2] = [7, 9];

/// The handshake version a client sends when it sends the environment every
/// exec check needs ([`Request::ExecCheckWithEnvironment`]), a git removal's
/// included with its index file; a peer sending another version may not, and
/// its checks that need the environment are refused, with it or without.
pub const ENVIRONMENT_HANDSHAKE_VERSION: &str = "1.3";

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
    /// Verdict for an [`ExecCheckRequest`].
    ExecCheck(ExecCheckResponse),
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

/// The exec-time veto's request: may this already-expanded command run?
///
/// Sent by the command-trace shim from inside an `execve`/`posix_spawn` hook,
/// *before* the real call, and only for a command the shim classified as
/// destructive ([`crate::exec_veto::classify`]) — the common path sends
/// nothing and pays nothing.
///
/// The argv is the one the shell already expanded, which is the whole point:
/// the agent's own pre-execution string check sees `rm -rf $EMPTY/*`, this
/// sees `rm -rf /bin /boot /dev …`.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ExecCheckRequest {
    /// The traced process asking ([`crate::command_id_for_pid`]); `0` when
    /// unattributed.
    pub command_id: u64,
    /// The asking process.
    pub pid: u32,
    /// Its parent.
    pub ppid: u32,
    /// Working directory the command would run in: what relative operands
    /// resolve against.
    pub cwd: Vec<u8>,
    /// The executable the exec names, as the caller spelled it (`rm`,
    /// `/bin/rm`, `./rm`).
    pub executable: Vec<u8>,
    /// The expanded `argv`, `argv[0]` included.
    pub args: Vec<Vec<u8>>,
    /// The session the asking process belongs to (`AH_SESSION_ID`), empty
    /// when it names none.
    pub session_id: Vec<u8>,
}

/// An [`ExecCheckRequest`] with the `NAME=VALUE` entries of the exec's own
/// environment that its check needs, and no others
/// ([`crate::exec_veto::environment_names`]); a name that is not set is
/// absent.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ExecCheckEnvironmentRequest {
    /// The question itself.
    pub check: ExecCheckRequest,
    /// The entries, as the exec passes them.
    pub environment: Vec<Vec<u8>>,
}

/// The verdict for an [`ExecCheckRequest`] or an
/// [`ExecCheckEnvironmentRequest`].
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ExecCheckResponse {
    /// `true` = the exec may proceed. `false` = the shim must not exec: the
    /// caller sees `EPERM` and one `[AH-SAFETY] refused:` line on stderr.
    pub allow: bool,
    /// Why it was denied, for the refusal line the agent reads. Empty on an
    /// allow.
    pub reason: Vec<u8>,
    /// Which version of the removal policy produced this verdict
    /// (`ah_command_trace_server::exec_policy::REMOVAL_POLICY_VERSION`), so a
    /// recorded denial can be read back against the policy that made it.
    pub policy_version: u32,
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

/// A process's shim stops reporting while the process goes on.
///
/// The process, and children it forks without an exec, send no output, child
/// or end after this; a reader must take their silence as "unknown", never as
/// "idle" or "ended". A program it execs reports again. A message from the
/// process with a later timestamp means that it did not go silent after all.
/// @spec specs/Command-Execution-Tracing.md § "10. Images that run under a seccomp filter (Linux)"
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ReportsEnd {
    /// The process ([`crate::command_id_for_pid`]), as in its [`CommandStart`].
    pub command_id: u64,
    /// Its pid.
    pub pid: u32,
    /// Its parent, as in [`CommandStart`]: a child forked without an exec has
    /// no start of its own to place it by.
    pub ppid: u32,
    /// The program it runs.
    pub executable: Vec<u8>,
    /// Why ([`REPORTS_END_SECCOMP_FILTER`]); other values are reserved.
    pub cause: u8,
    /// When: nanoseconds since the Unix epoch, the clock of
    /// [`CommandStart::start_time_ns`] and [`CommandChunk::timestamp_ns`],
    /// read after the process's reports stopped and before the filter is
    /// installed. The message travels on a connection of its own, so its order
    /// against the process's other messages is this, not their arrival.
    pub timestamp_ns: u64,
}

/// [`ReportsEnd::cause`]: the process is about to install a seccomp filter,
/// under which a syscall of the shim's own could kill it.
pub const REPORTS_END_SECCOMP_FILTER: u8 = 1;

/// [`Request::CommandEnd`]'s index in the `Request` union, its first byte on
/// the wire.
const COMMAND_END_UNION_INDEX: u8 = 3;

/// The size of [`CommandEnd`]'s SSZ encoding: every field is fixed-size
/// (`u64`, `u32`, `u32`, `u64`).
const COMMAND_END_SSZ_LEN: usize = 8 + 4 + 4 + 8;

/// The size of a whole `CommandEnd` request frame on the trace socket: the
/// `u32` little-endian length prefix, the union index, and the body.
pub const COMMAND_END_FRAME_LEN: usize = 4 + 1 + COMMAND_END_SSZ_LEN;

impl CommandEnd {
    /// The complete length-prefixed frame of `Request::CommandEnd(self)`,
    /// exactly what [`crate::encode_ssz`] and the client's framing produce,
    /// built on the stack.
    ///
    /// For a sender that must not allocate: the shim reports a reaped child
    /// from a wait hook that may be running inside a `SIGCHLD` handler, where
    /// only async-signal-safe work is allowed
    /// (https://man7.org/linux/man-pages/man7/signal-safety.7.html).
    /// `command_end_frame_matches_the_ssz_encoding` keeps it in step with
    /// the derived encoding.
    /// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
    #[must_use]
    pub fn encode_request_frame(&self) -> [u8; COMMAND_END_FRAME_LEN] {
        let mut frame = [0u8; COMMAND_END_FRAME_LEN];
        let body_len = (1 + COMMAND_END_SSZ_LEN) as u32;
        frame[0..4].copy_from_slice(&body_len.to_le_bytes());
        frame[4] = COMMAND_END_UNION_INDEX;
        frame[5..13].copy_from_slice(&self.command_id.to_le_bytes());
        frame[13..17].copy_from_slice(&self.exit_code.to_le_bytes());
        frame[17..21].copy_from_slice(&self.signal.to_le_bytes());
        frame[21..29].copy_from_slice(&self.end_time_ns.to_le_bytes());
        frame
    }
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

#[cfg(test)]
mod union_compatibility_tests {
    use super::*;
    use crate::encode_ssz;
    use ssz::Decode;

    /// The stack-built `CommandEnd` frame is byte-for-byte the derived SSZ
    /// encoding behind the client's `u32` length prefix.
    /// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
    #[test]
    fn command_end_frame_matches_the_ssz_encoding() {
        for end in [
            CommandEnd {
                command_id: 0,
                exit_code: 0,
                signal: 0,
                end_time_ns: 0,
            },
            CommandEnd {
                command_id: 4_194_303,
                exit_code: 255,
                signal: 9,
                end_time_ns: 1_793_875_062_391_000_123,
            },
            CommandEnd {
                command_id: u64::MAX,
                exit_code: u32::MAX,
                signal: u32::MAX,
                end_time_ns: u64::MAX,
            },
        ] {
            let body = encode_ssz(&Request::CommandEnd(end.clone()));
            let mut expected = (body.len() as u32).to_le_bytes().to_vec();
            expected.extend_from_slice(&body);
            assert_eq!(end.encode_request_frame().as_slice(), expected.as_slice());
            assert_eq!(
                Request::from_ssz_bytes(&end.encode_request_frame()[4..]).expect("decodes"),
                Request::CommandEnd(end)
            );
        }
    }

    /// Appending a union variant must leave every existing encoding readable.
    ///
    /// `ssz_derive`'s union encoding is a one-byte **variant index** followed
    /// by that variant's own payload, so a frame from a shim built before
    /// [`Request::ExecCheck`] existed is `<index> ++ <payload>` with the index
    /// it had then. Appending leaves those indices alone; inserting or
    /// reordering a variant would silently decode an old `CommandStart` as
    /// something else — this test is what makes the comment on `Request` a
    /// checked claim rather than a note.
    /// @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
    #[test]
    fn appending_a_variant_keeps_every_existing_encoding_decodable() {
        let handshake = HandshakeMessage {
            version: b"1.0".to_vec(),
            pid: 4242,
            platform: b"linux".to_vec(),
        };
        let start = CommandStart {
            command_id: 7,
            pid: 4242,
            ppid: 4241,
            cwd: b"/w".to_vec(),
            executable: b"/bin/rm".to_vec(),
            args: vec![b"rm".to_vec(), b"-rf".to_vec(), b"/".to_vec()],
            env: vec![b"PATH=/bin".to_vec()],
            start_time_ns: 1,
        };
        let consume = AllowlistMatchConsume {
            command: b"printf remote-only".to_vec(),
        };

        // The historical wire format of the three variants that bracket the
        // append: the first, one in the middle, and the one that used to be
        // last. Assembled from the index and the (unchanged) payload struct,
        // which is exactly what an older peer put on the socket.
        for (index, frame, expected) in [
            (
                0u8,
                encode_ssz(&handshake),
                Request::Handshake(handshake.clone()),
            ),
            (1, encode_ssz(&start), Request::CommandStart(start.clone())),
            (
                6,
                encode_ssz(&consume),
                Request::AllowlistMatchConsume(consume.clone()),
            ),
        ] {
            let historical: Vec<u8> = std::iter::once(index).chain(frame).collect();
            assert_eq!(
                encode_ssz(&expected),
                historical,
                "variant {index} no longer encodes as it did"
            );
            assert_eq!(
                Request::from_ssz_bytes(&historical).expect("an older peer's frame must decode"),
                expected
            );
        }

        // The appended variants take the next index in each union, so nothing
        // that existed before them moved.
        assert_eq!(
            encode_ssz(&Request::ExecCheck(ExecCheckRequest {
                command_id: 7,
                pid: 4242,
                ppid: 4241,
                cwd: b"/w".to_vec(),
                executable: b"rm".to_vec(),
                args: vec![b"rm".to_vec(), b"-rf".to_vec(), b"/".to_vec()],
                session_id: b"s".to_vec(),
            }))[0],
            7,
            "ExecCheck must be APPENDED to the Request union"
        );
        let reports_end = Request::ReportsEnd(ReportsEnd {
            command_id: 7,
            pid: 4242,
            ppid: 4241,
            executable: b"/usr/bin/pasta".to_vec(),
            cause: REPORTS_END_SECCOMP_FILTER,
            timestamp_ns: 1,
        });
        let encoded = encode_ssz(&reports_end);
        assert_eq!(
            encoded[0], 8,
            "ReportsEnd must be APPENDED to the Request union"
        );
        assert_eq!(
            Request::from_ssz_bytes(&encoded).expect("decodes"),
            reports_end
        );
        let check = ExecCheckRequest {
            command_id: 7,
            pid: 4242,
            ppid: 4241,
            cwd: b"/w".to_vec(),
            executable: b"rsync".to_vec(),
            args: vec![b"rsync".to_vec(), b"a".to_vec(), b"b".to_vec()],
            session_id: b"s".to_vec(),
        };
        let with_environment = Request::ExecCheckWithEnvironment(ExecCheckEnvironmentRequest {
            check: check.clone(),
            environment: vec![b"HOME=/h".to_vec()],
        });
        assert_eq!(
            encode_ssz(&with_environment)[0],
            9,
            "ExecCheckWithEnvironment must be APPENDED to the Request union"
        );
        assert_eq!(
            Request::from_ssz_bytes(&encode_ssz(&with_environment)).expect("round trip"),
            with_environment
        );
        assert_eq!(
            [
                encode_ssz(&Request::ExecCheck(check))[0],
                encode_ssz(&with_environment)[0]
            ],
            EXEC_CHECK_SELECTORS,
            "the exec-check selectors are the two variants' indices"
        );
        assert_eq!(
            encode_ssz(&Response::ExecCheck(ExecCheckResponse {
                allow: false,
                reason: b"the filesystem root".to_vec(),
                policy_version: 1,
            }))[0],
            3,
            "ExecCheck must be APPENDED to the Response union"
        );
        let handshake_response = HandshakeResponse {
            success: true,
            error_message: None,
        };
        let historical_response: Vec<u8> =
            std::iter::once(0u8).chain(encode_ssz(&handshake_response)).collect();
        assert_eq!(
            Response::from_ssz_bytes(&historical_response).expect("an older response must decode"),
            Response::Handshake(handshake_response)
        );
    }
}
