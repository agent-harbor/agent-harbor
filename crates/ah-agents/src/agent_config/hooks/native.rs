// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-agent **native ↔ neutral** hook translation
//! (`specs/Shared-Agent-Configuration/Hooks.md` § The neutral payload and
//! answer, § Shim translation).
//!
//! Accepting Claude Code's registration shape does not make an agent's
//! payload Claude Code's, so every mapping here is per [`HookDialect`] and is
//! covered by that agent's recorded fixtures under
//! `crates/ah-agents/tests/fixtures/agent-hooks/`. Each function reads only
//! the members the fixtures show; an absent member leaves the neutral field
//! absent rather than guessed.
//!
//! The native tool names are mapped to the neutral vocabulary of
//! `Subagents.md` § Neutral tool names by the one per-agent tool mapping,
//! [`crate::agent_config::tools`] ([`neutral_tool`]); a native name the
//! mapping does not know has no neutral name, so only a hook without a
//! `matcher` runs for it.

use ah_config_types::agent_config::HookEvent;
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::HookDialect;
use serde::Serialize;
use serde_json::{Value, json};

use crate::agent_config::tools::neutral_tool_for;

/// The neutral spelling of an event (`pre-tool-use`), the facet's feature
/// name.
pub const fn event_id(event: HookEvent) -> &'static str {
    match event {
        HookEvent::SessionStart => "session-start",
        HookEvent::SessionEnd => "session-end",
        HookEvent::UserPromptSubmit => "user-prompt-submit",
        HookEvent::PreToolUse => "pre-tool-use",
        HookEvent::PostToolUse => "post-tool-use",
        HookEvent::PostToolUseFailure => "post-tool-use-failure",
        HookEvent::PermissionRequest => "permission-request",
        HookEvent::Stop => "stop",
        HookEvent::SubagentStart => "subagent-start",
        HookEvent::SubagentStop => "subagent-stop",
        HookEvent::PreCompact => "pre-compact",
        HookEvent::Notification => "notification",
    }
}

/// Whether a `deny` answer to `event` blocks something: the call about to
/// run, the permission asked for, or the prompt submitted (`Hooks.md` § The
/// neutral payload and answer). On every other event an answer has nothing
/// to block and `on-failure` does not apply.
pub const fn is_blocking(event: HookEvent) -> bool {
    matches!(
        event,
        HookEvent::PreToolUse | HookEvent::PermissionRequest | HookEvent::UserPromptSubmit
    )
}

/// Claude Code's event name, which Codex, Grok, Muse, Kimi Code, Qwen Code,
/// Goose and ZCode also use.
const fn claude_event(event: HookEvent) -> &'static str {
    match event {
        HookEvent::SessionStart => "SessionStart",
        HookEvent::SessionEnd => "SessionEnd",
        HookEvent::UserPromptSubmit => "UserPromptSubmit",
        HookEvent::PreToolUse => "PreToolUse",
        HookEvent::PostToolUse => "PostToolUse",
        HookEvent::PostToolUseFailure => "PostToolUseFailure",
        HookEvent::PermissionRequest => "PermissionRequest",
        HookEvent::Stop => "Stop",
        HookEvent::SubagentStart => "SubagentStart",
        HookEvent::SubagentStop => "SubagentStop",
        HookEvent::PreCompact => "PreCompact",
        HookEvent::Notification => "Notification",
    }
}

/// The native event a hook on `event` is registered under, or `None` when
/// the dialect has none (the facet then records the event unsupported or
/// unverified, and nothing is registered).
///
/// OpenCode's `session-start` and `stop` arrive through its `event` hook as
/// the bus events `session.created` and `session.idle`; their names here are
/// those bus events.
pub const fn native_event(dialect: HookDialect, event: HookEvent) -> Option<&'static str> {
    match dialect {
        HookDialect::Claude
        | HookDialect::Codex
        | HookDialect::Grok
        | HookDialect::Muse
        | HookDialect::Kimi => Some(claude_event(event)),
        HookDialect::Gemini => match event {
            HookEvent::SessionStart => Some("SessionStart"),
            HookEvent::SessionEnd => Some("SessionEnd"),
            HookEvent::UserPromptSubmit => Some("BeforeAgent"),
            HookEvent::PreToolUse => Some("BeforeTool"),
            HookEvent::PostToolUse => Some("AfterTool"),
            HookEvent::Stop => Some("AfterAgent"),
            HookEvent::PreCompact => Some("PreCompress"),
            HookEvent::Notification => Some("Notification"),
            _ => None,
        },
        HookDialect::OpenCode => match event {
            HookEvent::SessionStart => Some("session.created"),
            HookEvent::UserPromptSubmit => Some("chat.message"),
            HookEvent::PreToolUse => Some("tool.execute.before"),
            HookEvent::PostToolUse => Some("tool.execute.after"),
            HookEvent::Stop => Some("session.idle"),
            HookEvent::PermissionRequest => Some("permission.ask"),
            _ => None,
        },
        HookDialect::Amp => match event {
            HookEvent::SessionStart => Some("session.start"),
            HookEvent::PreToolUse => Some("tool.call"),
            HookEvent::PostToolUse => Some("tool.result"),
            HookEvent::Stop => Some("agent.end"),
            _ => None,
        },
        // Cursor CLI's own camelCase names (Hooks.md § Native registration;
        // cursor-agent 2026.11.10's Claude-to-Cursor event map has no
        // `PermissionRequest` or `Notification`).
        HookDialect::Cursor => match event {
            HookEvent::SessionStart => Some("sessionStart"),
            HookEvent::SessionEnd => Some("sessionEnd"),
            HookEvent::UserPromptSubmit => Some("beforeSubmitPrompt"),
            HookEvent::PreToolUse => Some("preToolUse"),
            HookEvent::PostToolUse => Some("postToolUse"),
            HookEvent::PostToolUseFailure => Some("postToolUseFailure"),
            HookEvent::Stop => Some("stop"),
            HookEvent::SubagentStart => Some("subagentStart"),
            HookEvent::SubagentStop => Some("subagentStop"),
            HookEvent::PreCompact => Some("preCompact"),
            HookEvent::PermissionRequest | HookEvent::Notification => None,
        },
        // GitHub Copilot CLI's camelCase events
        // (`specs/3rd-Party-Agents/GitHub-Copilot-CLI.md` § Support for custom
        // hooks).
        HookDialect::Copilot => Some(match event {
            HookEvent::SessionStart => "sessionStart",
            HookEvent::SessionEnd => "sessionEnd",
            HookEvent::UserPromptSubmit => "userPromptSubmitted",
            HookEvent::PreToolUse => "preToolUse",
            HookEvent::PostToolUse => "postToolUse",
            HookEvent::PostToolUseFailure => "postToolUseFailure",
            HookEvent::PermissionRequest => "permissionRequest",
            HookEvent::Stop => "agentStop",
            HookEvent::SubagentStart => "subagentStart",
            HookEvent::SubagentStop => "subagentStop",
            HookEvent::PreCompact => "preCompact",
            HookEvent::Notification => "notification",
        }),
        // Goose's events (`documentation/docs/guides/context-engineering/hooks.md`
        // in the Goose source): Claude Code's names, without permission,
        // subagent, compaction or notification events.
        HookDialect::Goose => match event {
            HookEvent::SessionStart
            | HookEvent::SessionEnd
            | HookEvent::UserPromptSubmit
            | HookEvent::PreToolUse
            | HookEvent::PostToolUse
            | HookEvent::PostToolUseFailure
            | HookEvent::Stop => Some(claude_event(event)),
            _ => None,
        },
        // Antigravity CLI 1.5.5's hook events (its embedded "Lifecycle Hooks"
        // document): `PreInvocation` fires before every model call, not once
        // per prompt, so it is not `user-prompt-submit`.
        HookDialect::Antigravity => match event {
            HookEvent::SessionStart => Some("SessionStart"),
            HookEvent::PreToolUse => Some("PreToolUse"),
            HookEvent::PostToolUse => Some("PostToolUse"),
            HookEvent::Stop => Some("Stop"),
            _ => None,
        },
    }
}

/// The agent whose tool names a snapshot's agent reports: the agent itself
/// (`--agent` spelling), or, for Kimi Code, which has no launcher and so no
/// [`AgentSoftware`], Claude Code's, whose names it reports (the 2.5.3
/// fixtures' shell tool is `Bash`; Hooks.md § Shim translation).
pub fn tool_names_of(agent: &str, dialect: HookDialect) -> Option<AgentSoftware> {
    AgentSoftware::all()
        .iter()
        .copied()
        .find(|known| known.cli_arg() == agent)
        .or((dialect == HookDialect::Kimi).then_some(AgentSoftware::Claude))
}

/// The neutral name of `agent`'s native tool, or `None` when the per-agent
/// tool mapping ([`crate::agent_config::tools`]) does not know it.
pub fn neutral_tool(agent: Option<AgentSoftware>, native: &str) -> Option<String> {
    neutral_tool_for(agent?, native).map(|tool| tool.to_string())
}

/// The payload a hook's command reads on standard input
/// (`Hooks.md` § The neutral payload and answer).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NeutralPayload {
    /// The neutral event.
    pub event: &'static str,
    /// The agent, as `--agent` spells it.
    pub agent: String,
    /// Its version, when the launch knew it.
    pub agent_version: Option<String>,
    /// The agent's session (thread) id.
    pub session_id: Option<String>,
    /// The agent's working directory.
    pub cwd: Option<String>,
    /// The neutral tool name (tool events only); `null` for a native tool the
    /// mapping does not know.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<Option<String>>,
    /// The agent's own tool name (tool events only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_native: Option<String>,
    /// The tool's arguments as the agent gave them (tool events only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// The submitted prompt (`user-prompt-submit` only), always a string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The agent's own payload, unmodified.
    pub native: Value,
}

/// Who is asking: what the snapshot knows of the agent.
#[derive(Clone, Copy, Debug)]
pub struct AgentIdentity<'a> {
    /// The dialect.
    pub dialect: HookDialect,
    /// `--agent` spelling.
    pub agent: &'a str,
    /// Probed version.
    pub agent_version: Option<&'a str>,
}

fn string_at(value: &Value, path: &[&str]) -> Option<String> {
    let mut at = value;
    for key in path {
        at = at.get(key)?;
    }
    at.as_str().map(str::to_string)
}

fn first_string(value: &Value, paths: &[&[&str]]) -> Option<String> {
    paths.iter().find_map(|path| string_at(value, path))
}

fn first_value(value: &Value, paths: &[&[&str]]) -> Option<Value> {
    paths.iter().find_map(|path| {
        let mut at = value;
        for key in *path {
            at = at.get(key)?;
        }
        (!at.is_null()).then(|| at.clone())
    })
}

/// The text of a list of content parts (`[{"type": "text", "text": …}]`):
/// the `text` of the `text` parts, in order, joined with newlines.
fn text_parts(parts: &Value) -> Option<String> {
    let parts = parts.as_array()?;
    let texts: Vec<&str> = parts
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect();
    Some(texts.join("\n"))
}

/// The prompt of a `user-prompt-submit` payload, always a string.
fn prompt_of(dialect: HookDialect, native: &Value) -> Option<String> {
    match dialect {
        HookDialect::OpenCode => native.pointer("/output/parts").and_then(text_parts),
        // Goose sends the submitted text as `message`.
        HookDialect::Goose => first_string(native, &[&["message"], &["prompt"]]),
        _ => match native.get("prompt")? {
            Value::String(text) => Some(text.clone()),
            parts @ Value::Array(_) => text_parts(parts),
            _ => None,
        },
    }
}

/// Translate the agent's `native` payload of a hook on `event` into the
/// neutral payload.
pub fn to_neutral(identity: AgentIdentity<'_>, event: HookEvent, native: Value) -> NeutralPayload {
    let dialect = identity.dialect;
    let (session_id, cwd, tool_native, input) = match dialect {
        HookDialect::OpenCode => (
            first_string(
                &native,
                &[
                    &["input", "sessionID"],
                    &["input", "event", "properties", "sessionID"],
                    &["input", "event", "properties", "info", "id"],
                ],
            ),
            None,
            string_at(&native, &["input", "tool"]),
            first_value(&native, &[&["output", "args"], &["input", "args"]]),
        ),
        HookDialect::Amp => (
            string_at(&native, &["event", "thread", "id"]),
            None,
            string_at(&native, &["event", "tool"]),
            first_value(&native, &[&["event", "input"]]),
        ),
        // Grok sends its camelCase members and Claude's aliases; either
        // spelling is read.
        HookDialect::Grok => (
            first_string(&native, &[&["session_id"], &["sessionId"]]),
            first_string(&native, &[&["cwd"], &["workspaceRoot"]]),
            first_string(&native, &[&["tool_name"], &["toolName"]]),
            first_value(&native, &[&["tool_input"], &["toolInput"]]),
        ),
        // Antigravity CLI: camelCase, the call under `toolCall`.
        HookDialect::Antigravity => (
            string_at(&native, &["conversationId"]),
            string_at(&native, &["cwd"]),
            string_at(&native, &["toolCall", "name"]),
            first_value(&native, &[&["toolCall", "args"]]),
        ),
        // Copilot CLI: camelCase; `toolArgs` is the arguments serialized
        // into a JSON string, read back as a document when it is one.
        HookDialect::Copilot => (
            first_string(&native, &[&["sessionId"], &["session_id"]]),
            string_at(&native, &["cwd"]),
            first_string(&native, &[&["toolName"], &["tool_name"]]),
            first_value(&native, &[&["toolArgs"], &["tool_input"]]).map(|args| match args {
                Value::String(text) => serde_json::from_str(&text).unwrap_or(Value::String(text)),
                other => other,
            }),
        ),
        // Cursor CLI: Claude's tool fields, the session as
        // `conversation_id`, the directory as the first workspace root.
        HookDialect::Cursor => (
            first_string(&native, &[&["conversation_id"], &["session_id"]]),
            first_string(&native, &[&["cwd"]]).or_else(|| {
                native
                    .get("workspace_roots")
                    .and_then(Value::as_array)
                    .and_then(|roots| roots.first())
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }),
            string_at(&native, &["tool_name"]),
            first_value(&native, &[&["tool_input"]]),
        ),
        // Goose: Claude's tool fields, the directory as `working_dir`.
        HookDialect::Goose => (
            string_at(&native, &["session_id"]),
            first_string(&native, &[&["working_dir"], &["cwd"]]),
            string_at(&native, &["tool_name"]),
            first_value(&native, &[&["tool_input"]]),
        ),
        HookDialect::Claude
        | HookDialect::Codex
        | HookDialect::Gemini
        | HookDialect::Muse
        | HookDialect::Kimi => (
            string_at(&native, &["session_id"]),
            string_at(&native, &["cwd"]),
            string_at(&native, &["tool_name"]),
            first_value(&native, &[&["tool_input"]]),
        ),
    };
    let tool_event = event.is_tool_event();
    let tools_of = tool_names_of(identity.agent, dialect);
    let tool =
        tool_event.then(|| tool_native.as_deref().and_then(|name| neutral_tool(tools_of, name)));
    NeutralPayload {
        event: event_id(event),
        agent: identity.agent.to_string(),
        agent_version: identity.agent_version.map(str::to_string),
        session_id,
        cwd,
        tool,
        tool_native: if tool_event { tool_native } else { None },
        input: if tool_event { input } else { None },
        prompt: (event == HookEvent::UserPromptSubmit)
            .then(|| prompt_of(dialect, &native))
            .flatten(),
        native,
    }
}

/// Whether a payload must not run the hook at all, though its native event
/// is the one registered: Grok Build fires `Stop` a second time with
/// `reason: "shutdown"` after `SessionEnd`, which is the session's end, not
/// a turn's (`Hooks.md` § Shim translation, "Event multiplicity").
pub fn is_duplicate_event(dialect: HookDialect, event: HookEvent, native: &Value) -> bool {
    dialect == HookDialect::Grok
        && event == HookEvent::Stop
        && native.get("reason").and_then(Value::as_str) == Some("shutdown")
}

/// What the shim answers the agent with: exit status and the bytes of its
/// standard output and error.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeOutcome {
    /// The exit status.
    pub exit_code: i32,
    /// Standard output.
    pub stdout: Vec<u8>,
    /// Standard error.
    pub stderr: Vec<u8>,
}

/// One line of JSON.
fn json_line(value: &Value) -> Vec<u8> {
    let mut bytes = value.to_string().into_bytes();
    bytes.push(b'\n');
    bytes
}

/// The native answer that lets the action proceed: exit 0, and `note` (if
/// any) on standard error, which no agent reads as a decision on exit 0.
/// Standard output is empty, except for Antigravity CLI, whose hooks must
/// answer a JSON object: `{}`, which carries no decision, so the call goes
/// through the agent's own permission flow (its `"allow"` would approve it
/// outright; the embedded "Lifecycle Hooks" document of 1.5.5).
pub fn native_allow(dialect: HookDialect, note: Option<&str>) -> NativeOutcome {
    NativeOutcome {
        exit_code: 0,
        stdout: if dialect == HookDialect::Antigravity {
            json_line(&json!({}))
        } else {
            Vec::new()
        },
        stderr: note.map(|note| format!("{note}\n").into_bytes()).unwrap_or_default(),
    }
}

/// The native answer that blocks the action with `reason`.
///
/// Every command-hook agent measured (Claude Code, Codex CLI, Gemini CLI,
/// Grok Build, Muse Code, Kimi Code) blocks a pre-tool call on exit status 2
/// and passes standard error to the model as the reason, and Qwen Code,
/// Goose and ZCode document the same, so that is the answer of their
/// dialects. The generated OpenCode and Amp plugins read the same exit
/// status and throw (OpenCode) or return a rejection (Amp) with the reason
/// (`Hooks.md` § The neutral payload and answer). The others, as documented:
///
/// - Cursor CLI: exit status 2 denies; standard output also carries its
///   JSON deny, `{"permission": "deny", "user_message", "agent_message"}`.
/// - Copilot CLI: any non-zero exit denies a `preToolUse` call; standard
///   output also carries `{"permissionDecision": "deny",
///   "permissionDecisionReason"}`.
/// - Antigravity CLI: exit 0 with `{"decision": "deny", "reason"}` on
///   standard output (its hooks answer in JSON only).
pub fn native_deny(dialect: HookDialect, reason: &str) -> NativeOutcome {
    let reason = reason.trim_end();
    let mut stderr = reason.as_bytes().to_vec();
    stderr.push(b'\n');
    match dialect {
        HookDialect::Antigravity => NativeOutcome {
            exit_code: 0,
            stdout: json_line(&json!({"decision": "deny", "reason": reason})),
            stderr: Vec::new(),
        },
        HookDialect::Cursor => NativeOutcome {
            exit_code: 2,
            stdout: json_line(&json!({
                "permission": "deny",
                "user_message": reason,
                "agent_message": reason,
            })),
            stderr,
        },
        HookDialect::Copilot => NativeOutcome {
            exit_code: 2,
            stdout: json_line(&json!({
                "permissionDecision": "deny",
                "permissionDecisionReason": reason,
            })),
            stderr,
        },
        HookDialect::Claude
        | HookDialect::Codex
        | HookDialect::Gemini
        | HookDialect::Grok
        | HookDialect::Muse
        | HookDialect::Kimi
        | HookDialect::OpenCode
        | HookDialect::Amp
        | HookDialect::Goose => NativeOutcome {
            exit_code: 2,
            stdout: Vec::new(),
            stderr,
        },
    }
}

/// The dialect a payload is recognisably written in when the snapshot that
/// would name it cannot be trusted: only Antigravity CLI's, whose deny is
/// not an exit status (its payload has `hookEventName` and no
/// `hook_event_name`). Every other dialect's deny includes exit status 2.
pub fn sniff_json_answer_dialect(native: &Value) -> Option<HookDialect> {
    (native.get("hookEventName").is_some() && native.get("hook_event_name").is_none())
        .then_some(HookDialect::Antigravity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn identity(dialect: HookDialect) -> AgentIdentity<'static> {
        AgentIdentity {
            dialect,
            agent: "agent",
            agent_version: Some("1"),
        }
    }

    #[test]
    fn every_dialect_names_the_measured_pre_tool_event() {
        let expected = [
            (HookDialect::Claude, "PreToolUse"),
            (HookDialect::Codex, "PreToolUse"),
            (HookDialect::Gemini, "BeforeTool"),
            (HookDialect::Grok, "PreToolUse"),
            (HookDialect::Muse, "PreToolUse"),
            (HookDialect::Kimi, "PreToolUse"),
            (HookDialect::OpenCode, "tool.execute.before"),
            (HookDialect::Amp, "tool.call"),
        ];
        for (dialect, name) in expected {
            assert_eq!(native_event(dialect, HookEvent::PreToolUse), Some(name));
        }
        assert_eq!(
            native_event(HookDialect::Gemini, HookEvent::SubagentStart),
            None
        );
        assert_eq!(
            native_event(HookDialect::Gemini, HookEvent::UserPromptSubmit),
            Some("BeforeAgent")
        );
    }

    #[test]
    fn native_tools_map_to_neutral_names() {
        // The hook fixtures' shell tool of every agent that records one, read
        // through the shared per-agent mapping (`agent_config::tools`).
        let shell = [
            ("claude", HookDialect::Claude, "Bash"),
            ("codex", HookDialect::Codex, "Bash"),
            ("muse", HookDialect::Muse, "bash"),
            ("grok", HookDialect::Grok, "run_terminal_command"),
            ("gemini", HookDialect::Gemini, "run_shell_command"),
            ("opencode", HookDialect::OpenCode, "bash"),
            ("qwen", HookDialect::Claude, "run_shell_command"),
            ("kimi", HookDialect::Kimi, "Bash"),
        ];
        for (agent, dialect, native) in shell {
            assert_eq!(
                neutral_tool(tool_names_of(agent, dialect), native).as_deref(),
                Some("shell"),
                "{agent} {native}"
            );
        }
        let claude = tool_names_of("claude", HookDialect::Claude);
        assert_eq!(
            neutral_tool(claude, "mcp__github__create_issue").as_deref(),
            Some("mcp:github:create_issue")
        );
        assert_eq!(neutral_tool(claude, "Mystery"), None);
        // An agent the mapping does not know, and one with no launcher that
        // is not Kimi Code, have no neutral names.
        assert_eq!(tool_names_of("no-such-agent", HookDialect::Claude), None);
        assert_eq!(neutral_tool(None, "Bash"), None);
    }

    #[test]
    fn prompts_become_strings() {
        let kimi = json!({"prompt": [{"type": "text", "text": "a"}, {"type": "image"}, {"type": "text", "text": "b"}]});
        let payload = to_neutral(
            identity(HookDialect::Kimi),
            HookEvent::UserPromptSubmit,
            kimi,
        );
        assert_eq!(payload.prompt.as_deref(), Some("a\nb"));
        let claude = json!({"prompt": "hello", "tool_name": "Bash"});
        let payload = to_neutral(
            identity(HookDialect::Claude),
            HookEvent::UserPromptSubmit,
            claude,
        );
        assert_eq!(payload.prompt.as_deref(), Some("hello"));
        assert_eq!(payload.tool, None, "a prompt event carries no tool");
    }

    /// The documented rows' pre-tool payloads (no recorded payload exists;
    /// each is the shape its agent documents, as in the ah-cli test
    /// `sac_m5_documented_payload_deny_per_agent`) become the same neutral
    /// call: the shell tool, its arguments, the session and the directory.
    #[test]
    fn documented_payloads_translate_per_dialect() {
        let call = json!({"command": "echo hi"});
        let rows = [
            (
                "qwen",
                HookDialect::Claude,
                json!({"session_id": "s", "cwd": "/w", "hook_event_name": "PreToolUse",
                       "tool_name": "run_shell_command", "tool_input": call}),
            ),
            (
                "copilot",
                HookDialect::Copilot,
                json!({"sessionId": "s", "cwd": "/w", "toolName": "bash",
                       "toolArgs": call.to_string()}),
            ),
            (
                "cursor-cli",
                HookDialect::Cursor,
                json!({"conversation_id": "s", "workspace_roots": ["/w"],
                       "hook_event_name": "preToolUse", "tool_name": "Shell", "tool_input": call}),
            ),
            (
                "goose",
                HookDialect::Goose,
                json!({"event": "PreToolUse", "session_id": "s", "working_dir": "/w",
                       "tool_name": "shell", "tool_input": call}),
            ),
            (
                "agy",
                HookDialect::Antigravity,
                json!({"conversationId": "s", "cwd": "/w", "hookEventName": "PreToolUse",
                       "toolCall": {"id": "t", "name": "run_command", "args": call}}),
            ),
        ];
        for (agent, dialect, native) in rows {
            let payload = to_neutral(
                AgentIdentity {
                    dialect,
                    agent,
                    agent_version: None,
                },
                HookEvent::PreToolUse,
                native,
            );
            assert_eq!(payload.tool, Some(Some("shell".to_string())), "{agent}");
            assert_eq!(payload.input.as_ref(), Some(&call), "{agent}");
            assert_eq!(payload.session_id.as_deref(), Some("s"), "{agent}");
            assert_eq!(payload.cwd.as_deref(), Some("/w"), "{agent}");
        }
        let goose = to_neutral(
            AgentIdentity {
                dialect: HookDialect::Goose,
                agent: "goose",
                agent_version: None,
            },
            HookEvent::UserPromptSubmit,
            json!({"event": "UserPromptSubmit", "message": "hello"}),
        );
        assert_eq!(goose.prompt.as_deref(), Some("hello"));
    }

    #[test]
    fn each_dialect_spells_its_deny_and_allow() {
        let deny = native_deny(HookDialect::Antigravity, "no");
        assert_eq!(deny.exit_code, 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&deny.stdout).unwrap(),
            json!({"decision": "deny", "reason": "no"})
        );
        assert_eq!(native_allow(HookDialect::Antigravity, None).stdout, b"{}\n");
        let cursor = native_deny(HookDialect::Cursor, "no");
        assert_eq!(
            (cursor.exit_code, cursor.stderr.as_slice()),
            (2, &b"no\n"[..])
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&cursor.stdout).unwrap()["permission"],
            "deny"
        );
        let copilot = native_deny(HookDialect::Copilot, "no");
        assert_eq!(copilot.exit_code, 2);
        assert_eq!(
            serde_json::from_slice::<Value>(&copilot.stdout).unwrap()["permissionDecision"],
            "deny"
        );
        for dialect in [HookDialect::Claude, HookDialect::Goose, HookDialect::Gemini] {
            let deny = native_deny(dialect, "no");
            assert_eq!((deny.exit_code, deny.stdout.len()), (2, 0), "{dialect:?}");
            assert!(native_allow(dialect, None).stdout.is_empty(), "{dialect:?}");
        }
        assert_eq!(
            sniff_json_answer_dialect(&json!({"hookEventName": "PreToolUse"})),
            Some(HookDialect::Antigravity)
        );
        assert_eq!(
            sniff_json_answer_dialect(
                &json!({"hookEventName": "pre_tool_use", "hook_event_name": "PreToolUse"})
            ),
            None,
            "Grok sends Claude's alias too"
        );
    }

    #[test]
    fn grok_shutdown_stop_is_not_a_turn_stop() {
        assert!(is_duplicate_event(
            HookDialect::Grok,
            HookEvent::Stop,
            &json!({"reason": "shutdown"})
        ));
        assert!(!is_duplicate_event(
            HookDialect::Grok,
            HookEvent::Stop,
            &json!({"reason": "end_turn"})
        ));
        assert!(!is_duplicate_event(
            HookDialect::Claude,
            HookEvent::Stop,
            &json!({"reason": "shutdown"})
        ));
    }
}
