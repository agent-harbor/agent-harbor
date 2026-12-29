// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command Trace Protocol — SSZ-based communication protocol
//!
//! This crate defines the message schemas for command trace events,
//! used by the command trace shim and recorder for lossless capture
//! of shell command execution and output streams.
//!
//! Messages are serialized using genuine SSZ binary protocol.

/// Which traced process is the agent (or Agent Harbor's plumbing that
/// launches it): the launcher's marker, [`AGENT_LAUNCHED_BY_ENV`].
pub mod agent_launch;
/// The spawn-time contract between the shim and `ah-command-relay`, the
/// `auto_background` takeover transport's per-command interposer.
pub mod command_relay;
/// What counts as a command an agent runs: the live monitor's selection,
/// shared with the shim, which applies it at spawn time.
pub mod command_selection;
/// The exec-time veto's shared vocabulary: the destructive class, the shim's
/// switch, and how a refusal line reads.
/// @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
pub mod exec_veto;
pub mod messages;
/// What the built command-trace shim artifact is called, on each platform.
/// Shared so the launcher, the proxy, the PTY runner and the ACP client cannot
/// disagree — they did, and a `lib`-prefixed pattern silently never matched the
/// Windows cdylib.
pub mod shim_artifact;
/// Splitting a Windows command line into the argv a program sees.
pub mod windows_command_line;

pub use agent_launch::{AGENT_LAUNCHED_BY_ENV, agent_launched_by, is_launched_agent};
pub use windows_command_line::split_windows_command_line;

// Re-export key types
pub use exec_veto::{
    Classified, FindInvocation, GitInvocation, RemovalOp, RsyncInvocation, classify,
    is_remote_rsync_operand, parse_find, parse_git, parse_rsync, render_refusal_line,
};
pub use messages::{
    AllowlistInsert, AllowlistInsertResponse, AllowlistMatchConsume, AllowlistMatchConsumeResponse,
    COMMAND_END_FRAME_LEN, CommandChunk, CommandEnd, CommandEvent, CommandStart,
    CommandTraceMessage, ENVIRONMENT_HANDSHAKE_VERSION, EXEC_CHECK_SELECTORS,
    ExecCheckEnvironmentRequest, ExecCheckRequest, ExecCheckResponse, FileWrite, HandshakeMessage,
    HandshakeResponse, REPORTS_END_SECCOMP_FILTER, ReportsEnd, Request, Response,
};

/// The `command_id` the shim puts on every message about the process `pid`:
/// the process's own id.
///
/// `command_id` identifies **which traced process a message is about**, so a
/// consumer can pair a [`CommandEnd`] — which carries no pid — with the
/// [`CommandStart`] of the same process, and attribute a [`CommandChunk`] to the
/// process that wrote it. Every shim-originated message uses this mapping: a
/// process's self-reported start, the start the parent reports after
/// `posix_spawn`, the chunks it writes, the end its exit hook reports and the
/// end its parent's `wait` hook reports for it all carry the same id.
///
/// `0` means *unattributed*: a producer that does not know the process (the
/// shim did this for every message before ids were assigned) sends `0`, and a
/// consumer must not pair or attribute such a message. A pid is recycled by
/// the operating system, so the id identifies a process only while it runs; a
/// consumer that keeps state past a process's end keys it by something else.
#[must_use]
pub fn command_id_for_pid(pid: u32) -> u64 {
    u64::from(pid)
}

/// The id [`command_id_for_pid`] reserves for a message no process is named by.
pub const UNATTRIBUTED_COMMAND_ID: u64 = 0;

// SSZ encoding/decoding functions for interpose communication
pub fn encode_ssz(data: &impl ssz::Encode) -> Vec<u8> {
    data.as_ssz_bytes()
}

pub fn decode_ssz<T: ssz::Decode>(data: &[u8]) -> Result<T, ssz::DecodeError> {
    T::from_ssz_bytes(data)
}
