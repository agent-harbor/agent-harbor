// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal Cursor CLI Connect/protobuf support for deterministic mock tests.
//!
//! Cursor's bundled CLI currently talks to `agent.v1.AgentService/RunSSE` and
//! `aiserver.v1.BidiService/BidiAppend` using Connect's binary stream framing:
//! one flag byte, a big-endian u32 payload length, then protobuf bytes. The
//! helpers here implement only the message fields needed for non-interactive
//! CLI runs, but they use normal protobuf field parsing/encoding rather than
//! fixed byte fixtures.

use serde_json::Value as JsonValue;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorWriteCommand {
    pub exec_id: u32,
    pub tool_call_id: String,
    pub tool_name: String,
    pub path: String,
    pub file_text: String,
    pub expected_args: JsonValue,
}

/// A Cursor **shell / terminal** tool invocation, driven over the same
/// `agent.v1.ExecServerMessage` envelope as [`CursorWriteCommand`] but selecting
/// the `shell_args` (field 2) oneof arm instead of `write_args` (field 3). When
/// the real `cursor-agent` receives this it self-execs the command through its
/// shell exec handler (`shellArgs` → `shellResult`), so on the native launch
/// path the command-trace shim rewrites that exec to the remote command-exec
/// daemon and the effect lands on the real remote FS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorShellCommand {
    pub exec_id: u32,
    pub tool_call_id: String,
    pub command: String,
    pub expected_args: JsonValue,
    /// Whether the emitted `ShellArgs` frame sets `skip_approval = true` (field
    /// 12). `true` (the default) lets the non-interactive CLI + the self-approving
    /// native `--print` path run the command without an approval round-trip. When
    /// a scenario emits the shell tool with `skip_approval: false` AND the CLI
    /// config is NOT `approvalMode: unrestricted`, cursor's
    /// `shouldBlockShellCommand` raises `needsApproval` → over the ACP transport
    /// this surfaces as a genuine `session/request_permission` request (the
    /// RA-Cursor consent round-trip); over the native TUI it renders the on-screen
    /// approval prompt.
    pub skip_approval: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBidiAppend {
    pub request_id: String,
    pub append_seqno: Option<u64>,
    pub message: CursorClientMessage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorClientMessage {
    RunRequest { prompt: Option<String> },
    WriteResult(CursorWriteResult),
    Heartbeat,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorWriteResult {
    pub exec_id: u32,
    pub status: CursorWriteResultStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorWriteResultStatus {
    Success { path: Option<String> },
    Failed { reason: String },
    Unknown,
}

impl CursorWriteResultStatus {
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success { .. })
    }

    pub fn success_path(&self) -> Option<&str> {
        match self {
            Self::Success { path } => path.as_deref(),
            Self::Failed { .. } | Self::Unknown => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ProtoField<'a> {
    number: u32,
    value: ProtoValue<'a>,
}

#[derive(Debug, Clone, Copy)]
enum ProtoValue<'a> {
    Varint(u64),
    LengthDelimited(&'a [u8]),
    Fixed,
}

pub fn encode_cursor_model_list(model: &str) -> Vec<u8> {
    let model_details = encode_model_details(model);
    let mut out = Vec::new();
    encode_len_field(&mut out, 1, &model_details);
    out
}

pub fn encode_cursor_default_model(model: &str) -> Vec<u8> {
    let model_details = encode_model_details(model);
    let mut out = Vec::new();
    encode_len_field(&mut out, 1, &model_details);
    out
}

pub fn encode_cursor_get_me_response() -> Vec<u8> {
    let mut out = Vec::new();
    encode_string_field(&mut out, 1, "test-auth-id");
    encode_varint_field(&mut out, 2, 1);
    encode_string_field(&mut out, 3, "test@example.com");
    encode_string_field(&mut out, 4, "Test");
    encode_string_field(&mut out, 5, "User");
    out
}

fn encode_model_details(model: &str) -> Vec<u8> {
    let mut out = Vec::new();
    encode_string_field(&mut out, 1, model);
    encode_string_field(&mut out, 3, model);
    encode_string_field(&mut out, 4, model);
    encode_string_field(&mut out, 5, model);
    encode_string_field(&mut out, 6, model);
    out
}

pub fn encode_agent_text_delta(text: &str) -> Vec<u8> {
    let mut text_delta = Vec::new();
    encode_string_field(&mut text_delta, 1, text);

    let mut interaction_update = Vec::new();
    encode_len_field(&mut interaction_update, 1, &text_delta);

    let mut server_message = Vec::new();
    encode_len_field(&mut server_message, 1, &interaction_update);
    server_message
}

pub fn encode_agent_turn_ended() -> Vec<u8> {
    let mut interaction_update = Vec::new();
    encode_len_field(&mut interaction_update, 14, &[]);

    let mut server_message = Vec::new();
    encode_len_field(&mut server_message, 1, &interaction_update);
    server_message
}

pub fn encode_agent_write_command(command: &CursorWriteCommand) -> Vec<u8> {
    let mut write_args = Vec::new();
    encode_string_field(&mut write_args, 1, &command.path);
    encode_string_field(&mut write_args, 2, &command.file_text);
    encode_string_field(&mut write_args, 3, &command.tool_call_id);
    encode_bool_field(&mut write_args, 4, false);

    let mut exec_message = Vec::new();
    encode_varint_field(&mut exec_message, 1, u64::from(command.exec_id));
    encode_string_field(
        &mut exec_message,
        15,
        &format!("agent-harbor-{}", command.exec_id),
    );
    encode_len_field(&mut exec_message, 3, &write_args);

    let mut server_message = Vec::new();
    encode_len_field(&mut server_message, 2, &exec_message);
    server_message
}

/// Complete the interaction-timeline entry after Cursor returns a successful
/// `WriteResult` through BidiAppend. Cursor serializes execution and timeline
/// state separately; both have to advance before a following tool can run.
pub fn encode_agent_write_tool_completed(command: &CursorWriteCommand) -> Vec<u8> {
    encode_tool_call_update(
        3,
        &command.tool_call_id,
        &encode_edit_tool_call(command, true),
    )
}

fn encode_edit_tool_call(command: &CursorWriteCommand, completed: bool) -> Vec<u8> {
    // ToolCall.edit_tool_call (field 12) uses the presentation-level EditToolCall
    // schema even though execution itself uses WriteArgs. This mirrors Cursor's
    // split interaction/execution protocol.
    let mut edit_args = Vec::new();
    encode_string_field(&mut edit_args, 1, &command.path);
    encode_string_field(&mut edit_args, 6, &command.file_text);

    let mut edit_tool_call = Vec::new();
    encode_len_field(&mut edit_tool_call, 1, &edit_args);
    if completed {
        let mut success = Vec::new();
        encode_string_field(&mut success, 1, &command.path);
        encode_varint_field(
            &mut success,
            3,
            command.file_text.lines().count().try_into().unwrap_or(u64::MAX),
        );
        encode_string_field(&mut success, 7, &command.file_text);

        let mut result = Vec::new();
        encode_len_field(&mut result, 1, &success);
        encode_len_field(&mut edit_tool_call, 2, &result);
    }

    let mut tool_call = Vec::new();
    encode_len_field(&mut tool_call, 12, &edit_tool_call);
    tool_call
}

/// Encode a Cursor **shell** tool call as a streamed `RunSSE` server frame,
/// mirroring [`encode_agent_write_command`] but populating the
/// `agent.v1.ShellArgs` message on `ExecServerMessage.shell_args` (field 2).
///
/// Reverse-engineered from `cursor-agent` (unstable-2026-04-08):
/// `agent.v1.ShellArgs { 1: command, 3: timeout, 4: tool_call_id,
/// 5: simple_commands, 8: parsing_result, 12: skip_approval }` and
/// `agent.v1.ExecServerMessage { 1: id, 15: exec_id, 2: shell_args (oneof) }`.
///
/// `parsing_result` (field 8) is **mandatory**: `cursor-agent`'s
/// `LocalShellExecutor.execute` short-circuits with a `spawnError` "Parsing
/// result is required" the instant `shellArgs.parsingResult` is absent — and
/// that guard runs BEFORE `skip_approval` is consulted, so a shell frame lacking
/// it is delivered but NEVER executed (this is exactly the write-vs-shell gap:
/// `WriteArgs` has no such requirement, so `write_args` frames run while
/// `shell_args` frames without a parsing result are inert). `cursor-agent`'s own
/// `shellCommandAction` path constructs `new ShellArgs({ command, parsingResult:
/// new ShellCommandParsingResult(), skipApproval: true })`, i.e. a *present*
/// (default/empty) parsing result is sufficient. We populate the scalar flags
/// faithfully so the frame also survives the non-`skip_approval` classifier path.
///
/// `skip_approval = true` lets the non-interactive CLI run the command without an
/// approval round-trip.
pub fn encode_agent_shell_command(command: &CursorShellCommand) -> Vec<u8> {
    let shell_args = encode_shell_args(command);

    let mut exec_message = Vec::new();
    encode_varint_field(&mut exec_message, 1, u64::from(command.exec_id));
    encode_string_field(
        &mut exec_message,
        15,
        &format!("agent-harbor-{}", command.exec_id),
    );
    encode_len_field(&mut exec_message, 2, &shell_args);

    let mut server_message = Vec::new();
    encode_len_field(&mut server_message, 2, &exec_message);
    server_message
}

/// Complete a successful shell tool in Cursor's interaction timeline.
pub fn encode_agent_shell_tool_completed(command: &CursorShellCommand) -> Vec<u8> {
    encode_tool_call_update(
        3,
        &command.tool_call_id,
        &encode_shell_tool_call(command, true),
    )
}

fn encode_shell_args(command: &CursorShellCommand) -> Vec<u8> {
    let mut shell_args = Vec::new();
    encode_string_field(&mut shell_args, 1, &command.command);
    encode_varint_field(&mut shell_args, 3, 30_000);
    encode_string_field(&mut shell_args, 4, &command.tool_call_id);
    encode_string_field(&mut shell_args, 5, &command.command);
    let parsing_result = encode_shell_parsing_result(&command.command);
    encode_len_field(&mut shell_args, 8, &parsing_result);
    // field 12 = skip_approval. Default `true` (self-approve, native `--print`
    // path). A scenario can set it `false` to force cursor's approval gate — over
    // ACP this becomes a genuine `session/request_permission`.
    if command.skip_approval {
        encode_bool_field(&mut shell_args, 12, true);
    }

    shell_args
}

fn encode_shell_tool_call(command: &CursorShellCommand, completed: bool) -> Vec<u8> {
    let mut shell_tool_call = Vec::new();
    encode_len_field(&mut shell_tool_call, 1, &encode_shell_args(command));
    if completed {
        let mut success = Vec::new();
        encode_string_field(&mut success, 1, &command.command);

        let mut result = Vec::new();
        encode_len_field(&mut result, 1, &success);
        encode_len_field(&mut shell_tool_call, 2, &result);
    }

    let mut tool_call = Vec::new();
    encode_len_field(&mut tool_call, 1, &shell_tool_call);
    tool_call
}

fn encode_tool_call_update(update_field: u32, call_id: &str, tool_call: &[u8]) -> Vec<u8> {
    let mut update = Vec::new();
    encode_string_field(&mut update, 1, call_id);
    encode_len_field(&mut update, 2, tool_call);

    let mut interaction_update = Vec::new();
    encode_len_field(&mut interaction_update, update_field, &update);

    let mut server_message = Vec::new();
    encode_len_field(&mut server_message, 1, &interaction_update);
    server_message
}

/// Encode `agent.v1.ShellCommandParsingResult` (the required `ShellArgs.parsing_result`).
///
/// Schema (`cursor-agent` unstable-2026-04-08):
/// `ShellCommandParsingResult { 1: parsing_failed(bool), 2: executable_commands
/// (repeated ExecutableCommand), 3: has_redirects(bool), 4:
/// has_command_substitution(bool) }` and `ExecutableCommand { 1: name, 2: args
/// (repeated ExecutableCommandArg), 3: full_text }`.
///
/// Cursor's own CLI JSON-output fallback builds a permissive parse with one
/// executable command whose `name` and `full_text` are both the complete command
/// string, empty `args`, and default scalar flags. Mirror that shape exactly:
/// newer cursor-agent builds pass the parse through executor bookkeeping before
/// spawning, and the over-eager synthetic `name = "sh"` / `has_redirects = true`
/// parse was accepted by protobuf decoding but left the shell frame inert.
fn encode_shell_parsing_result(command: &str) -> Vec<u8> {
    let mut out = Vec::new();
    // no:1 parsing_failed = false (omit — default).

    // no:2 executable_commands: one entry carrying the full command text.
    let mut executable_command = Vec::new();
    encode_string_field(&mut executable_command, 1, command);
    encode_string_field(&mut executable_command, 3, command);
    encode_len_field(&mut out, 2, &executable_command);
    out
}

pub fn encode_connect_frame(flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(flags);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn encode_connect_end_stream() -> Vec<u8> {
    encode_connect_frame(0x02, b"{}")
}

pub fn parse_bidi_request_id_body(body: &[u8]) -> Option<String> {
    let payload = first_connect_payload(body).unwrap_or(body);
    let fields = parse_proto_fields(payload).ok()?;
    fields.iter().find_map(|field| {
        if field.number == 1 {
            field.as_request_id()
        } else {
            None
        }
    })
}

pub fn parse_bidi_append_request_body(body: &[u8]) -> Result<ParsedBidiAppend, String> {
    let payload = first_connect_payload(body).unwrap_or(body);
    parse_bidi_append_request(payload)
}

/// Encode the successful-write BidiAppend shape emitted by the real Cursor
/// client. This is primarily useful to drive deterministic protocol fixtures.
pub fn encode_bidi_append_write_success(
    request_id: &str,
    append_seqno: u64,
    exec_id: u32,
    path: &str,
    lines_created: u32,
    file_size: u32,
) -> Vec<u8> {
    let mut success = Vec::new();
    encode_string_field(&mut success, 1, path);
    encode_varint_field(&mut success, 2, u64::from(lines_created));
    encode_varint_field(&mut success, 3, u64::from(file_size));

    let mut write_result = Vec::new();
    encode_len_field(&mut write_result, 1, &success);

    let mut exec_client = Vec::new();
    encode_varint_field(&mut exec_client, 1, u64::from(exec_id));
    encode_len_field(&mut exec_client, 3, &write_result);

    let mut client_message = Vec::new();
    encode_len_field(&mut client_message, 2, &exec_client);
    let data = client_message.iter().map(|byte| format!("{byte:02x}")).collect::<String>();

    let mut wrapped_request_id = Vec::new();
    encode_string_field(&mut wrapped_request_id, 1, request_id);

    let mut append = Vec::new();
    encode_string_field(&mut append, 1, &data);
    encode_len_field(&mut append, 2, &wrapped_request_id);
    encode_varint_field(&mut append, 3, append_seqno);
    append
}

pub fn parse_agent_write_commands_from_connect_body(body: &[u8]) -> Vec<CursorWriteCommand> {
    parse_connect_payloads(body)
        .unwrap_or_else(|_| vec![body])
        .into_iter()
        .filter_map(parse_agent_write_command)
        .collect()
}

/// Extract every Cursor **shell** tool command from a Connect-streamed `RunSSE`
/// response body (the `ExecServerMessage` frames this proxy emits via
/// [`encode_agent_shell_command`]).
///
/// This is the read-side counterpart used by the proxy's server-owned allowlist
/// populator: the shell tool is delivered as protobuf (an `ExecServerMessage`
/// with `shell_args`), NOT as a JSON/SSE tool-call, so the generic
/// `tool_commands_from_response` JSON scan cannot see it. Without extracting the
/// command here the allowlist stays empty for cursor-native and the agent's
/// self-exec'd shell command falls back to running LOCAL instead of routing to
/// the remote command-exec service. Tolerant of partial buffers (an incomplete
/// Connect frame yields nothing until the completing bytes arrive), matching the
/// write-side [`parse_agent_write_commands_from_connect_body`].
pub fn parse_agent_shell_commands_from_connect_body(body: &[u8]) -> Vec<CursorShellCommand> {
    parse_connect_payloads(body)
        .unwrap_or_else(|_| vec![body])
        .into_iter()
        .filter_map(parse_agent_shell_command)
        .collect()
}

fn parse_agent_shell_command(payload: &[u8]) -> Option<CursorShellCommand> {
    let fields = parse_proto_fields(payload).ok()?;
    let exec_message = fields.iter().find_map(|field| {
        if let (2, ProtoValue::LengthDelimited(bytes)) = (field.number, field.value) {
            Some(bytes)
        } else {
            None
        }
    })?;
    let exec_fields = parse_proto_fields(exec_message).ok()?;
    let exec_id = exec_fields.iter().find_map(|field| {
        if let (1, ProtoValue::Varint(value)) = (field.number, field.value) {
            Some(value as u32)
        } else {
            None
        }
    })?;
    // `ExecServerMessage.shell_args` is field 2 (write_args is field 3); parsing
    // field 2 here selects ONLY shell frames, so a write frame yields `None`.
    let shell_args = exec_fields.iter().find_map(|field| {
        if let (2, ProtoValue::LengthDelimited(bytes)) = (field.number, field.value) {
            Some(bytes)
        } else {
            None
        }
    })?;

    let command = string_field(shell_args, 1)?;
    if command.trim().is_empty() {
        return None;
    }
    let tool_call_id = string_field(shell_args, 4).unwrap_or_else(|| format!("cursor-{exec_id}"));

    Some(CursorShellCommand {
        exec_id,
        tool_call_id,
        command: command.clone(),
        expected_args: serde_json::json!({ "command": command }),
        // Read-side parse (extracting cursor's OWN shell frame for the allowlist
        // populator); the value is not re-encoded, so keep the neutral default.
        skip_approval: true,
    })
}

fn parse_agent_write_command(payload: &[u8]) -> Option<CursorWriteCommand> {
    let fields = parse_proto_fields(payload).ok()?;
    let exec_message = fields.iter().find_map(|field| {
        if let (2, ProtoValue::LengthDelimited(bytes)) = (field.number, field.value) {
            Some(bytes)
        } else {
            None
        }
    })?;
    let exec_fields = parse_proto_fields(exec_message).ok()?;
    let exec_id = exec_fields.iter().find_map(|field| {
        if let (1, ProtoValue::Varint(value)) = (field.number, field.value) {
            Some(value as u32)
        } else {
            None
        }
    })?;
    let write_args = exec_fields.iter().find_map(|field| {
        if let (3, ProtoValue::LengthDelimited(bytes)) = (field.number, field.value) {
            Some(bytes)
        } else {
            None
        }
    })?;

    let path = string_field(write_args, 1)?;
    let file_text = string_field(write_args, 2)?;
    let tool_call_id = string_field(write_args, 3).unwrap_or_else(|| format!("cursor-{exec_id}"));

    Some(CursorWriteCommand {
        exec_id,
        tool_call_id,
        tool_name: "write_file".to_string(),
        path: path.clone(),
        file_text: file_text.clone(),
        expected_args: serde_json::json!({
            "path": path,
            "file_text": file_text,
        }),
    })
}

fn parse_bidi_append_request(payload: &[u8]) -> Result<ParsedBidiAppend, String> {
    let fields = parse_proto_fields(payload)?;
    let mut data_hex = None;
    let mut request_id = None;
    let mut append_seqno = None;

    for field in fields {
        match (field.number, field.value) {
            (1, ProtoValue::LengthDelimited(bytes)) => {
                data_hex = std::str::from_utf8(bytes).ok().map(str::to_string);
            }
            (2, ProtoValue::LengthDelimited(bytes)) => {
                request_id = decode_cursor_request_id(bytes);
            }
            (3, ProtoValue::Varint(value)) => append_seqno = Some(value),
            _ => {}
        }
    }

    let data_hex = data_hex.ok_or_else(|| "BidiAppendRequest missing data field".to_string())?;
    let request_id =
        request_id.ok_or_else(|| "BidiAppendRequest missing request_id field".to_string())?;
    let data = decode_hex(&data_hex)?;
    let message = parse_agent_client_message(&data);

    Ok(ParsedBidiAppend {
        request_id,
        append_seqno,
        message,
    })
}

fn parse_agent_client_message(bytes: &[u8]) -> CursorClientMessage {
    let Ok(fields) = parse_proto_fields(bytes) else {
        return CursorClientMessage::Other;
    };

    for field in &fields {
        if let (1, ProtoValue::LengthDelimited(run_request)) = (field.number, field.value) {
            return CursorClientMessage::RunRequest {
                prompt: parse_run_request_prompt(run_request),
            };
        }
    }

    for field in &fields {
        if let (2, ProtoValue::LengthDelimited(exec_client_message)) = (field.number, field.value) {
            if let Some(result) = parse_exec_client_message(exec_client_message) {
                return CursorClientMessage::WriteResult(result);
            }
            return CursorClientMessage::Other;
        }
    }

    if fields.iter().any(|field| field.number == 7) {
        CursorClientMessage::Heartbeat
    } else {
        CursorClientMessage::Other
    }
}

fn parse_run_request_prompt(bytes: &[u8]) -> Option<String> {
    // Known Cursor shape:
    // AgentRunRequest.action(2).user_message_action(1).user_message(1).text(1).
    if let Some(action) = length_field(bytes, 2) {
        if let Some(user_message_action) = length_field(action, 1) {
            if let Some(user_message) = length_field(user_message_action, 1) {
                if let Some(text) = string_field(user_message, 1) {
                    if !text.trim().is_empty() {
                        return Some(text);
                    }
                }
            }
        }
    }

    let mut strings = Vec::new();
    collect_printable_strings(bytes, 0, &mut strings);
    strings
        .into_iter()
        .filter(|value| value.trim().len() > 3)
        .max_by_key(|value| value.len())
}

fn parse_exec_client_message(bytes: &[u8]) -> Option<CursorWriteResult> {
    let fields = parse_proto_fields(bytes).ok()?;
    let exec_id = fields.iter().find_map(|field| {
        if let (1, ProtoValue::Varint(value)) = (field.number, field.value) {
            Some(value as u32)
        } else {
            None
        }
    })?;

    // `agent.v1.ExecClientMessage` carries the tool outcome in a `message` oneof:
    // field 3 = write_result, field 2 = shell_result. Both `agent.v1.WriteResult`
    // and `agent.v1.ShellResult` place `success` at field 1, so `parse_write_result`
    // classifies either uniformly.
    for field in &fields {
        if let (3, ProtoValue::LengthDelimited(write_result)) = (field.number, field.value) {
            return Some(CursorWriteResult {
                exec_id,
                status: parse_write_result(write_result),
            });
        }
    }
    for field in &fields {
        if let (2, ProtoValue::LengthDelimited(shell_result)) = (field.number, field.value) {
            return Some(CursorWriteResult {
                exec_id,
                status: parse_write_result(shell_result),
            });
        }
    }

    None
}

fn parse_write_result(bytes: &[u8]) -> CursorWriteResultStatus {
    let Ok(fields) = parse_proto_fields(bytes) else {
        return CursorWriteResultStatus::Unknown;
    };

    for field in &fields {
        if let (1, ProtoValue::LengthDelimited(success)) = (field.number, field.value) {
            return CursorWriteResultStatus::Success {
                path: extract_success_path(success),
            };
        }
    }

    // Failure arms: WriteResult uses 3..=6 (permission_denied/no_space/error/
    // rejected); ShellResult uses 2..=7 (failure/timeout/rejected/spawn_error/
    // permission_denied). `success` (field 1) is matched above, so a non-success
    // populated arm in this range means the tool failed.
    for field in &fields {
        if matches!(field.number, 2..=7) {
            return CursorWriteResultStatus::Failed {
                reason: format!("tool_result failure field {}", field.number),
            };
        }
    }

    CursorWriteResultStatus::Unknown
}

fn extract_success_path(bytes: &[u8]) -> Option<String> {
    let mut strings = Vec::new();
    collect_printable_strings(bytes, 0, &mut strings);
    strings
        .iter()
        .find(|value| looks_like_path(value))
        .cloned()
        .or_else(|| strings.into_iter().next())
}

pub fn cursor_write_from_openai_tool_call(
    tool_call: &JsonValue,
    exec_id: u32,
) -> Option<CursorWriteCommand> {
    let id = tool_call
        .get("id")
        .and_then(|value| value.as_str())
        .unwrap_or("cursor-tool-call")
        .to_string();
    let function = tool_call.get("function")?;
    let raw_name = function.get("name").and_then(|value| value.as_str()).unwrap_or("unknown");
    let args_text = function.get("arguments").and_then(|value| value.as_str()).unwrap_or("{}");
    let args: JsonValue = serde_json::from_str(args_text).unwrap_or(JsonValue::Null);

    let path = first_string_arg(&args, &["path", "file_path"])?;
    let file_text = first_string_arg(&args, &["file_text", "content", "text"])
        .or_else(|| first_string_arg(&args, &["new_string", "new_str"]))?;
    let supported_write = matches!(
        raw_name.to_ascii_lowercase().as_str(),
        "file_editor" | "write_file" | "writefile" | "write" | "create" | "create_file"
    );
    if !supported_write {
        return None;
    }

    Some(CursorWriteCommand {
        exec_id,
        tool_call_id: id,
        tool_name: "write_file".to_string(),
        path: path.clone(),
        file_text: file_text.clone(),
        expected_args: serde_json::json!({
            "path": path,
            "file_text": file_text,
        }),
    })
}

/// Translate a scripted-scenario OpenAI-style tool call into a Cursor **shell**
/// command. The scenario engine maps the canonical `runCmd` tool to the cursor
/// `shell` function (see `scenario::tool_profiles::initialize_cursor_cli_tools`),
/// carrying the command string in the `command`/`cmd` argument. Returns `None`
/// for tool calls that are not shell/terminal invocations so the caller can fall
/// through to [`cursor_write_from_openai_tool_call`].
pub fn cursor_shell_from_openai_tool_call(
    tool_call: &JsonValue,
    exec_id: u32,
) -> Option<CursorShellCommand> {
    let id = tool_call
        .get("id")
        .and_then(|value| value.as_str())
        .unwrap_or("cursor-shell-call")
        .to_string();
    let function = tool_call.get("function")?;
    let raw_name = function.get("name").and_then(|value| value.as_str()).unwrap_or("unknown");
    let args_text = function.get("arguments").and_then(|value| value.as_str()).unwrap_or("{}");
    let args: JsonValue = serde_json::from_str(args_text).unwrap_or(JsonValue::Null);

    let is_shell_tool = matches!(
        raw_name.to_ascii_lowercase().as_str(),
        "shell"
            | "run_command"
            | "runcommand"
            | "run_terminal_cmd"
            | "run_terminal_command"
            | "terminal"
            | "terminal_command"
            | "bash"
            | "runcmd"
    );
    if !is_shell_tool {
        return None;
    }

    let command = first_string_arg(&args, &["command", "cmd", "shell_command", "script"])?;
    if command.trim().is_empty() {
        return None;
    }

    // A scenario forces cursor's genuine approval gate by emitting the shell tool
    // with `"skip_approval": false` in its args (default `true` preserves the
    // self-approving native `--print` marker path). Over ACP this makes cursor
    // raise `session/request_permission`.
    let skip_approval = args.get("skip_approval").and_then(|value| value.as_bool()).unwrap_or(true);

    Some(CursorShellCommand {
        exec_id,
        tool_call_id: id,
        command: command.clone(),
        expected_args: serde_json::json!({ "command": command }),
        skip_approval,
    })
}

pub fn cursor_paths_match(expected: &str, actual: &str) -> bool {
    if expected.is_empty() || actual.is_empty() {
        return false;
    }
    if expected == actual {
        return true;
    }

    let expected_path = Path::new(expected);
    let actual_path = Path::new(actual);
    if expected_path.is_relative() && actual_path.ends_with(expected_path) {
        return true;
    }

    false
}

fn first_string_arg(args: &JsonValue, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        let value = args.get(*key)?;
        if let Some(text) = value.as_str() {
            return Some(text.to_string());
        }
        if value.is_null() {
            return None;
        }
        serde_json::to_string(value).ok()
    })
}

fn first_connect_payload(body: &[u8]) -> Option<&[u8]> {
    let payloads = parse_connect_payloads(body).ok()?;
    payloads.into_iter().next()
}

fn parse_connect_payloads(mut body: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut payloads = Vec::new();
    while !body.is_empty() {
        if body.len() < 5 {
            return Err("truncated Connect frame header".to_string());
        }
        let flags = body[0];
        let len = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        body = &body[5..];
        if body.len() < len {
            return Err("truncated Connect frame payload".to_string());
        }
        let payload = &body[..len];
        body = &body[len..];
        if flags == 0x00 {
            payloads.push(payload);
        }
    }
    Ok(payloads)
}

fn length_field(bytes: &[u8], number: u32) -> Option<&[u8]> {
    parse_proto_fields(bytes).ok()?.into_iter().find_map(|field| {
        if field.number == number {
            if let ProtoValue::LengthDelimited(value) = field.value {
                return Some(value);
            }
        }
        None
    })
}

fn string_field(bytes: &[u8], number: u32) -> Option<String> {
    length_field(bytes, number)
        .and_then(|value| std::str::from_utf8(value).ok().map(str::to_string))
}

fn collect_printable_strings(bytes: &[u8], depth: usize, out: &mut Vec<String>) {
    if depth > 8 || bytes.is_empty() {
        return;
    }

    if let Ok(fields) = parse_proto_fields(bytes) {
        for field in fields {
            if let ProtoValue::LengthDelimited(value) = field.value {
                if let Ok(text) = std::str::from_utf8(value) {
                    if is_printable_text(text) {
                        out.push(text.to_string());
                    }
                }
                collect_printable_strings(value, depth + 1, out);
            }
        }
    }
}

fn looks_like_path(value: &str) -> bool {
    value.contains('/') || value.contains('\\') || value.contains('.')
}

fn is_printable_text(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
}

fn parse_proto_fields(bytes: &[u8]) -> Result<Vec<ProtoField<'_>>, String> {
    let mut fields = Vec::new();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let tag =
            read_varint(bytes, &mut cursor).ok_or_else(|| "invalid protobuf tag".to_string())?;
        if tag == 0 {
            return Err("protobuf field tag zero".to_string());
        }
        let number = (tag >> 3) as u32;
        let wire_type = (tag & 0x07) as u8;
        let value = match wire_type {
            0 => {
                let value =
                    read_varint(bytes, &mut cursor).ok_or_else(|| "invalid varint".to_string())?;
                ProtoValue::Varint(value)
            }
            1 => {
                cursor = cursor.checked_add(8).ok_or_else(|| "fixed64 overflow".to_string())?;
                if cursor > bytes.len() {
                    return Err("truncated fixed64".to_string());
                }
                ProtoValue::Fixed
            }
            2 => {
                let len = read_varint(bytes, &mut cursor)
                    .ok_or_else(|| "invalid length-delimited length".to_string())?
                    as usize;
                let end = cursor
                    .checked_add(len)
                    .ok_or_else(|| "length-delimited overflow".to_string())?;
                if end > bytes.len() {
                    return Err("truncated length-delimited field".to_string());
                }
                let value = &bytes[cursor..end];
                cursor = end;
                ProtoValue::LengthDelimited(value)
            }
            5 => {
                cursor = cursor.checked_add(4).ok_or_else(|| "fixed32 overflow".to_string())?;
                if cursor > bytes.len() {
                    return Err("truncated fixed32".to_string());
                }
                ProtoValue::Fixed
            }
            _ => return Err(format!("unsupported protobuf wire type {wire_type}")),
        };
        fields.push(ProtoField { number, value });
    }
    Ok(fields)
}

impl<'a> ProtoField<'a> {
    fn as_request_id(&self) -> Option<String> {
        match self.value {
            ProtoValue::LengthDelimited(bytes) => decode_cursor_request_id(bytes),
            ProtoValue::Varint(_) | ProtoValue::Fixed => None,
        }
    }
}

fn decode_cursor_request_id(bytes: &[u8]) -> Option<String> {
    string_field(bytes, 1).filter(|value| !value.trim().is_empty()).or_else(|| {
        std::str::from_utf8(bytes)
            .ok()
            .map(str::to_string)
            .filter(|value| !value.trim().is_empty())
    })
}

fn read_varint(bytes: &[u8], cursor: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*cursor)?;
        *cursor += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(result);
        }
    }
    None
}

fn encode_key(out: &mut Vec<u8>, field_number: u32, wire_type: u8) {
    encode_varint(out, (u64::from(field_number) << 3) | u64::from(wire_type));
}

fn encode_varint_field(out: &mut Vec<u8>, field_number: u32, value: u64) {
    encode_key(out, field_number, 0);
    encode_varint(out, value);
}

fn encode_bool_field(out: &mut Vec<u8>, field_number: u32, value: bool) {
    encode_varint_field(out, field_number, u64::from(value));
}

fn encode_string_field(out: &mut Vec<u8>, field_number: u32, value: &str) {
    encode_len_field(out, field_number, value.as_bytes());
}

fn encode_len_field(out: &mut Vec<u8>, field_number: u32, value: &[u8]) {
    encode_key(out, field_number, 2);
    encode_varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

fn encode_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn decode_hex(value: &str) -> Result<Vec<u8>, String> {
    let value = value.trim();
    if !value.len().is_multiple_of(2) {
        return Err("hex string has odd length".to_string());
    }
    let mut out = Vec::with_capacity(value.len() / 2);
    let bytes = value.as_bytes();
    for index in (0..bytes.len()).step_by(2) {
        let high = hex_digit(bytes[index])?;
        let low = hex_digit(bytes[index + 1])?;
        out.push((high << 4) | low);
    }
    Ok(out)
}

fn hex_digit(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(format!("invalid hex digit {}", byte as char)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_cursor_proto_log(test_name: &str) -> std::path::PathBuf {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/llm-api-proxy")
            .join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(path.parent().expect("Cursor protocol log parent"))
            .expect("create Cursor protocol log directory");
        path
    }

    fn length_delimited_field<'a>(fields: &'a [ProtoField<'a>], number: u32) -> Option<&'a [u8]> {
        fields.iter().find_map(|field| {
            if field.number != number {
                return None;
            }
            match field.value {
                ProtoValue::LengthDelimited(bytes) => Some(bytes),
                ProtoValue::Varint(_) | ProtoValue::Fixed => None,
            }
        })
    }

    fn encode_test_bidi_append(request_id: &str, message: &[u8]) -> Vec<u8> {
        encode_test_bidi_append_with_request_id_payload(request_id.as_bytes(), message)
    }

    fn encode_test_bidi_append_with_request_id_payload(
        request_id_payload: &[u8],
        message: &[u8],
    ) -> Vec<u8> {
        let hex = message.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let mut payload = Vec::new();
        encode_string_field(&mut payload, 1, &hex);
        encode_len_field(&mut payload, 2, request_id_payload);
        encode_varint_field(&mut payload, 3, 1);
        encode_connect_frame(0x00, &payload)
    }

    fn encode_test_write_success(exec_id: u32, path: &str) -> Vec<u8> {
        let mut success = Vec::new();
        encode_string_field(&mut success, 1, path);

        let mut write_result = Vec::new();
        encode_len_field(&mut write_result, 1, &success);

        let mut exec_client = Vec::new();
        encode_varint_field(&mut exec_client, 1, u64::from(exec_id));
        encode_len_field(&mut exec_client, 3, &write_result);

        let mut client_message = Vec::new();
        encode_len_field(&mut client_message, 2, &exec_client);
        client_message
    }

    fn encode_test_write_failure(exec_id: u32) -> Vec<u8> {
        let mut write_result = Vec::new();
        encode_len_field(&mut write_result, 5, b"permission denied");

        let mut exec_client = Vec::new();
        encode_varint_field(&mut exec_client, 1, u64::from(exec_id));
        encode_len_field(&mut exec_client, 3, &write_result);

        let mut client_message = Vec::new();
        encode_len_field(&mut client_message, 2, &exec_client);
        client_message
    }

    #[test]
    fn parses_cursor_write_success_from_bidi_append() {
        let body = encode_test_bidi_append(
            "cursor-request",
            &encode_test_write_success(7, "/tmp/work/test.txt"),
        );

        let parsed = parse_bidi_append_request_body(&body).expect("parse append");
        assert_eq!(parsed.request_id, "cursor-request");
        assert_eq!(parsed.append_seqno, Some(1));
        assert_eq!(
            parsed.message,
            CursorClientMessage::WriteResult(CursorWriteResult {
                exec_id: 7,
                status: CursorWriteResultStatus::Success {
                    path: Some("/tmp/work/test.txt".to_string())
                }
            })
        );
    }

    #[test]
    fn parses_real_cursor_write_success_bidi_append_shape() {
        let log_path = unique_cursor_proto_log("cursor-real-write-result-frame");
        // Captured from cursor-cli 2026.04.08 after an approved protected write:
        // wrapped request id, raw application/proto body, and WriteSuccess's
        // path/lines_created/file_size fields all match the real frame.
        let path = "/tmp/isolated-home/consent-witness.txt";
        let body = encode_bidi_append_write_success(
            "4f01f153-20cc-481f-87c6-2ab9a6bd05d2",
            2,
            1,
            path,
            1,
            22,
        );

        let parsed = parse_bidi_append_request_body(&body).expect("parse real write result");
        std::fs::write(&log_path, format!("body={body:02x?}\nparsed={parsed:#?}\n"))
            .unwrap_or_else(|error| {
                panic!(
                    "write Cursor write-result frame log {}: {error}",
                    log_path.display()
                )
            });
        let log_size = std::fs::metadata(&log_path).expect("Cursor frame log metadata").len();
        let log_context = format!("log={} ({log_size} bytes)", log_path.display());
        assert_eq!(
            parsed.request_id, "4f01f153-20cc-481f-87c6-2ab9a6bd05d2",
            "{log_context}"
        );
        assert_eq!(parsed.append_seqno, Some(2), "{log_context}");
        assert_eq!(
            parsed.message,
            CursorClientMessage::WriteResult(CursorWriteResult {
                exec_id: 1,
                status: CursorWriteResultStatus::Success {
                    path: Some(path.to_string()),
                },
            }),
            "{log_context}"
        );
    }

    #[test]
    fn encodes_cursor_tool_completion_timeline_frames() {
        let log_path = unique_cursor_proto_log("cursor-tool-completion-frames");
        let write = CursorWriteCommand {
            exec_id: 7,
            tool_call_id: "write-call".to_string(),
            tool_name: "writeFile".to_string(),
            path: "/tmp/witness.txt".to_string(),
            file_text: "approved\n".to_string(),
            expected_args: serde_json::json!({}),
        };
        let shell = CursorShellCommand {
            exec_id: 8,
            tool_call_id: "shell-call".to_string(),
            command: "printf marker".to_string(),
            skip_approval: false,
            expected_args: serde_json::json!({}),
        };
        let write_frame = encode_agent_write_tool_completed(&write);
        let shell_frame = encode_agent_shell_tool_completed(&shell);
        std::fs::write(
            &log_path,
            format!("write_frame={write_frame:02x?}\nshell_frame={shell_frame:02x?}\n"),
        )
        .unwrap_or_else(|error| {
            panic!(
                "write Cursor completion-frame log {}: {error}",
                log_path.display()
            )
        });
        let log_context = format!("log={}", log_path.display());

        for (label, frame, call_id, tool_field) in [
            ("write", write_frame.as_slice(), "write-call", 12),
            ("shell", shell_frame.as_slice(), "shell-call", 1),
        ] {
            let server = parse_proto_fields(frame).expect("server completion frame");
            let interaction = length_delimited_field(&server, 1).expect("interaction update");
            let interaction = parse_proto_fields(interaction).expect("interaction fields");
            let update =
                length_delimited_field(&interaction, 3).expect("completed tool-call update");
            let update = parse_proto_fields(update).expect("tool-call update fields");
            assert_eq!(
                string_field_from_fields(&update, 1).as_deref(),
                Some(call_id),
                "{label} completion call ID mismatch; {log_context}"
            );
            let tool_call = length_delimited_field(&update, 2).expect("tool-call payload");
            let tool_call = parse_proto_fields(tool_call).expect("tool-call fields");
            let typed_tool = length_delimited_field(&tool_call, tool_field)
                .unwrap_or_else(|| panic!("{label} completion used the wrong tool variant"));
            let typed_tool = parse_proto_fields(typed_tool).expect("typed tool fields");
            assert!(
                typed_tool.iter().any(|field| field.number == 2),
                "{label} completion must carry a result; {log_context}"
            );
        }
    }

    #[test]
    fn parses_wrapped_cursor_bidi_request_id() {
        let mut wrapped_request_id = Vec::new();
        encode_string_field(&mut wrapped_request_id, 1, "cursor-request");
        let body = encode_test_bidi_append_with_request_id_payload(
            &wrapped_request_id,
            &encode_test_write_success(7, "/tmp/work/test.txt"),
        );

        let parsed = parse_bidi_append_request_body(&body).expect("parse append");

        assert_eq!(parsed.request_id, "cursor-request");
    }

    #[test]
    fn parses_cursor_write_failure_without_success() {
        let body = encode_test_bidi_append("cursor-request", &encode_test_write_failure(3));

        let parsed = parse_bidi_append_request_body(&body).expect("parse append");
        let CursorClientMessage::WriteResult(result) = parsed.message else {
            panic!("expected write result");
        };
        assert_eq!(result.exec_id, 3);
        assert!(!result.status.is_success());
    }

    #[test]
    fn converts_openai_file_editor_tool_to_cursor_write() {
        let tool_call = serde_json::json!({
            "id": "cursor-write-test",
            "type": "function",
            "function": {
                "name": "file_editor",
                "arguments": "{\"path\":\"test.txt\",\"content\":\"hello\"}"
            }
        });

        let command = cursor_write_from_openai_tool_call(&tool_call, 1).expect("write command");
        assert_eq!(command.tool_call_id, "cursor-write-test");
        assert_eq!(command.tool_name, "write_file");
        assert_eq!(command.path, "test.txt");
        assert_eq!(command.file_text, "hello");
    }

    #[test]
    fn parses_agent_write_commands_from_connect_stream() {
        let command = CursorWriteCommand {
            exec_id: 7,
            tool_call_id: "cursor-write-test".to_string(),
            tool_name: "write_file".to_string(),
            path: "test.txt".to_string(),
            file_text: "hello cursor".to_string(),
            expected_args: serde_json::json!({
                "path": "test.txt",
                "file_text": "hello cursor",
            }),
        };
        let mut body = Vec::new();
        body.extend(encode_connect_frame(
            0x00,
            &encode_agent_text_delta("Creating file"),
        ));
        body.extend(encode_connect_frame(
            0x00,
            &encode_agent_write_command(&command),
        ));

        let parsed = parse_agent_write_commands_from_connect_body(&body);

        assert_eq!(parsed, vec![command]);
    }

    #[test]
    fn converts_openai_file_editor_edit_to_cursor_write() {
        let tool_call = serde_json::json!({
            "id": "cursor-edit-test",
            "type": "function",
            "function": {
                "name": "file_editor",
                "arguments": "{\"path\":\"test.txt\",\"old_string\":\"hello\",\"new_string\":\"hello cursor\"}"
            }
        });

        let command = cursor_write_from_openai_tool_call(&tool_call, 2).expect("edit command");
        assert_eq!(command.tool_call_id, "cursor-edit-test");
        assert_eq!(command.tool_name, "write_file");
        assert_eq!(command.path, "test.txt");
        assert_eq!(command.file_text, "hello cursor");
        assert_eq!(
            command.expected_args,
            serde_json::json!({"path": "test.txt", "file_text": "hello cursor"})
        );
    }

    #[test]
    fn does_not_convert_read_only_tool_to_cursor_write() {
        let tool_call = serde_json::json!({
            "id": "cursor-read-test",
            "type": "function",
            "function": {
                "name": "read_file",
                "arguments": "{\"path\":\"test.txt\"}"
            }
        });

        assert!(cursor_write_from_openai_tool_call(&tool_call, 1).is_none());
    }

    #[test]
    fn cursor_path_matching_requires_path_match() {
        assert!(cursor_paths_match("test.txt", "/tmp/work/test.txt"));
        assert!(cursor_paths_match(
            "/tmp/work/test.txt",
            "/tmp/work/test.txt"
        ));
        assert!(!cursor_paths_match("test.txt", "/tmp/work/other.txt"));
        assert!(!cursor_paths_match("", "/tmp/work/test.txt"));
    }

    fn encode_test_shell_success(exec_id: u32, command: &str) -> Vec<u8> {
        // agent.v1.ShellSuccess { 1: command, ... } inside ShellResult.success (1)
        let mut success = Vec::new();
        encode_string_field(&mut success, 1, command);

        let mut shell_result = Vec::new();
        encode_len_field(&mut shell_result, 1, &success);

        // agent.v1.ExecClientMessage { 1: id, 2: shell_result }
        let mut exec_client = Vec::new();
        encode_varint_field(&mut exec_client, 1, u64::from(exec_id));
        encode_len_field(&mut exec_client, 2, &shell_result);

        // agent.v1.AgentClientMessage { 2: exec_client_message }
        let mut client_message = Vec::new();
        encode_len_field(&mut client_message, 2, &exec_client);
        client_message
    }

    #[test]
    fn converts_openai_shell_tool_to_cursor_shell_command() {
        let tool_call = serde_json::json!({
            "id": "cursor-shell-test",
            "type": "function",
            "function": {
                "name": "shell",
                "arguments": "{\"command\":\"printf hi > m.txt\"}"
            }
        });

        let command = cursor_shell_from_openai_tool_call(&tool_call, 5).expect("shell command");
        assert_eq!(command.exec_id, 5);
        assert_eq!(command.tool_call_id, "cursor-shell-test");
        assert_eq!(command.command, "printf hi > m.txt");
    }

    #[test]
    fn does_not_convert_write_tool_to_cursor_shell_command() {
        let tool_call = serde_json::json!({
            "id": "cursor-write-test",
            "type": "function",
            "function": {
                "name": "file_editor",
                "arguments": "{\"path\":\"test.txt\",\"content\":\"hi\"}"
            }
        });
        assert!(cursor_shell_from_openai_tool_call(&tool_call, 1).is_none());
    }

    #[test]
    fn encoded_shell_command_uses_shell_args_field() {
        let command = CursorShellCommand {
            exec_id: 9,
            tool_call_id: "cursor-shell".to_string(),
            command: "sh -c 'printf marker > m.txt'".to_string(),
            expected_args: serde_json::json!({ "command": "sh -c 'printf marker > m.txt'" }),
            skip_approval: true,
        };
        let frame = encode_agent_shell_command(&command);
        // outer server message field 2 = ExecServerMessage
        let exec = length_field(&frame, 2).expect("exec server message");
        let exec_fields = parse_proto_fields(exec).expect("exec fields");
        // id (field 1) = exec_id
        assert!(
            exec_fields
                .iter()
                .any(|f| matches!((f.number, f.value), (1, ProtoValue::Varint(9))))
        );
        // shell_args at field 2 (NOT write_args at field 3)
        let shell_args = length_field(exec, 2).expect("shell_args field 2");
        assert!(length_field(exec, 3).is_none(), "must not set write_args");
        assert_eq!(
            string_field(shell_args, 1).as_deref(),
            Some(command.command.as_str())
        );
        assert_eq!(string_field(shell_args, 4).as_deref(), Some("cursor-shell"));
        assert_eq!(
            parse_proto_fields(shell_args)
                .expect("shell_args fields")
                .iter()
                .find_map(|f| match (f.number, f.value) {
                    (3, ProtoValue::Varint(v)) => Some(v),
                    _ => None,
                }),
            Some(30_000)
        );
        assert_eq!(
            string_field(shell_args, 5).as_deref(),
            Some(command.command.as_str())
        );

        // parsing_result (field 8) is MANDATORY: cursor-agent's LocalShellExecutor
        // bails with "Parsing result is required" (before skip_approval) when it is
        // absent, so a shell frame without it is delivered but never executed.
        let parsing_result = length_field(shell_args, 8).expect("parsing_result field 8");
        // Present executable_commands entry (field 2) carries the full command text.
        let executable_command =
            length_field(parsing_result, 2).expect("executable_commands entry");
        assert_eq!(
            string_field(executable_command, 1).as_deref(),
            Some(command.command.as_str())
        );
        assert_eq!(
            string_field(executable_command, 3).as_deref(),
            Some(command.command.as_str())
        );
        let parsing_fields = parse_proto_fields(parsing_result).expect("parsing_result fields");
        assert!(
            !parsing_fields.iter().any(|f| f.number == 3 || f.number == 4),
            "match cursor-agent's own permissive parse: redirect/substitution flags stay default"
        );

        // skip_approval (field 12) still true so the non-interactive CLI runs it.
        assert_eq!(
            parse_proto_fields(shell_args)
                .expect("shell_args fields")
                .iter()
                .find_map(|f| match (f.number, f.value) {
                    (12, ProtoValue::Varint(v)) => Some(v),
                    _ => None,
                }),
            Some(1)
        );
    }

    /// `skip_approval: false` OMITS `ShellArgs` field 12 so cursor's
    /// `shouldBlockShellCommand` raises `needsApproval` (over ACP: a genuine
    /// `session/request_permission`) instead of self-approving — the RA-Cursor
    /// consent round-trip. The rest of the frame is unchanged.
    #[test]
    fn encoded_shell_command_omits_skip_approval_when_gating() {
        let command = CursorShellCommand {
            exec_id: 3,
            tool_call_id: "cursor-gate".to_string(),
            command: "printf gate > g.txt".to_string(),
            expected_args: serde_json::json!({}),
            skip_approval: false,
        };
        let frame = encode_agent_shell_command(&command);
        let exec = length_field(&frame, 2).expect("exec server message");
        let shell_args = length_field(exec, 2).expect("shell_args field 2");
        // field 12 (skip_approval) is ABSENT.
        assert!(
            !parse_proto_fields(shell_args)
                .expect("shell_args fields")
                .iter()
                .any(|f| f.number == 12),
            "gating shell frame must omit skip_approval (field 12)"
        );
        // parsing_result (field 8) is STILL present (mandatory) so the frame is
        // delivered and the gate — not a spawnError — fires.
        assert!(
            length_field(shell_args, 8).is_some(),
            "parsing_result stays present"
        );
    }

    /// `cursor_shell_from_openai_tool_call` reads `skip_approval` from the scenario
    /// tool args: default `true` (self-approve, native path), explicit `false`
    /// forces the gate. This is how the committed `cursor_consent_round_trip.yaml`
    /// scenario drives cursor's genuine approval.
    #[test]
    fn cursor_shell_reads_skip_approval_from_args() {
        let default_call = serde_json::json!({
            "id": "c1",
            "function": { "name": "shell", "arguments": "{\"command\":\"echo hi\"}" }
        });
        assert!(
            cursor_shell_from_openai_tool_call(&default_call, 1).unwrap().skip_approval,
            "skip_approval defaults to true (self-approve) when absent"
        );

        let gating_call = serde_json::json!({
            "id": "c2",
            "function": {
                "name": "shell",
                "arguments": "{\"command\":\"echo hi\",\"skip_approval\":false}"
            }
        });
        assert!(
            !cursor_shell_from_openai_tool_call(&gating_call, 1).unwrap().skip_approval,
            "skip_approval:false in the scenario args forces the gate"
        );
    }

    #[test]
    fn parses_agent_shell_commands_from_connect_stream() {
        let command = CursorShellCommand {
            exec_id: 4,
            tool_call_id: "m12-edit-and-command".to_string(),
            command:
                "printf 'edit+command marker %s\\n' \"$AH_REMOTE_EXEC_NONCE\" > 'm12_marker.txt'; \
                      cat 'm12_marker.txt'"
                    .to_string(),
            expected_args: serde_json::json!({}),
            skip_approval: true,
        };
        let mut body = Vec::new();
        body.extend(encode_connect_frame(
            0x00,
            &encode_agent_text_delta("Running the command"),
        ));
        body.extend(encode_connect_frame(
            0x00,
            &encode_agent_shell_command(&command),
        ));

        let parsed = parse_agent_shell_commands_from_connect_body(&body);
        assert_eq!(parsed.len(), 1, "exactly one shell command extracted");
        assert_eq!(parsed[0].command, command.command);
        assert_eq!(parsed[0].tool_call_id, "m12-edit-and-command");
    }

    #[test]
    fn shell_parser_ignores_write_frames() {
        // A write frame (write_args at ExecServerMessage field 3) must NOT be
        // mistaken for a shell command by the shell extractor.
        let write = CursorWriteCommand {
            exec_id: 2,
            tool_call_id: "w".to_string(),
            tool_name: "write_file".to_string(),
            path: "a.txt".to_string(),
            file_text: "hi".to_string(),
            expected_args: serde_json::json!({}),
        };
        let body = encode_connect_frame(0x00, &encode_agent_write_command(&write));
        assert!(parse_agent_shell_commands_from_connect_body(&body).is_empty());
    }

    #[test]
    fn parses_cursor_shell_success_from_bidi_append() {
        let body = encode_test_bidi_append(
            "cursor-request",
            &encode_test_shell_success(11, "sh -c 'printf marker'"),
        );

        let parsed = parse_bidi_append_request_body(&body).expect("parse append");
        assert_eq!(parsed.request_id, "cursor-request");
        let CursorClientMessage::WriteResult(result) = parsed.message else {
            panic!("expected shell (write) result variant");
        };
        assert_eq!(result.exec_id, 11);
        assert!(result.status.is_success());
    }

    #[test]
    fn encodes_connect_end_stream_frame() {
        let frame = encode_connect_end_stream();
        assert_eq!(frame[0], 0x02);
        assert_eq!(
            u32::from_be_bytes([frame[1], frame[2], frame[3], frame[4]]),
            2
        );
        assert_eq!(&frame[5..], b"{}");
    }

    #[test]
    fn encodes_cursor_get_me_response_with_identity_fields() {
        let response = encode_cursor_get_me_response();
        let fields = parse_proto_fields(&response).expect("GetMe response protobuf");

        assert_eq!(
            string_field_from_fields(&fields, 1).as_deref(),
            Some("test-auth-id")
        );
        assert_eq!(varint_field_from_fields(&fields, 2), Some(1));
        assert_eq!(
            string_field_from_fields(&fields, 3).as_deref(),
            Some("test@example.com")
        );
        assert_eq!(
            string_field_from_fields(&fields, 4).as_deref(),
            Some("Test")
        );
        assert_eq!(
            string_field_from_fields(&fields, 5).as_deref(),
            Some("User")
        );
    }

    fn string_field_from_fields(fields: &[ProtoField<'_>], number: u32) -> Option<String> {
        fields.iter().find_map(|field| {
            if field.number == number {
                field.as_request_id()
            } else {
                None
            }
        })
    }

    fn varint_field_from_fields(fields: &[ProtoField<'_>], number: u32) -> Option<u64> {
        fields.iter().find_map(|field| {
            if let (field_number, ProtoValue::Varint(value)) = (field.number, field.value) {
                (field_number == number).then_some(value)
            } else {
                None
            }
        })
    }
}
