// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code for web events as ACP updates (CLD-M13).
//!
//! Spec: `specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: cloud
//! sessions as an ACP agent (CLD-M13)", the tables "Events as updates" and
//! "Permission requests". Pure functions: the backend in `ah-cli` reads the
//! events (`ah_claude_cloud::client::CloudClient::events_since`) and sends
//! what these return.
//!
//! Event payloads are Claude Code's stream-json messages, as the verified
//! surface lists them (`user`, `assistant`, `system`, `control_request`,
//! `rate_limit_event`, `result`, …). The content blocks of `user` and
//! `assistant` messages are the Messages API's
//! (<https://docs.anthropic.com/en/api/messages>): `text`, `thinking`,
//! `tool_use`, `tool_result`.

use std::collections::{HashMap, HashSet};

use agent_client_protocol_schema::{
    ContentBlock, PermissionOption, PermissionOptionId, PermissionOptionKind, Plan, PlanEntry,
    PlanEntryPriority, PlanEntryStatus, RequestPermissionOutcome, SessionInfoUpdate, SessionUpdate,
    StopReason, ToolCall, ToolCallContent, ToolCallId, ToolCallStatus, ToolCallUpdate,
    ToolCallUpdateFields, ToolKind,
};
use ah_claude_cloud::api::Event;
use serde_json::{Value, json};

use crate::{HARBOR_META_KEY, harbor_meta};

/// The provider name `initialize` advertises.
pub const PROVIDER: &str = "claude-web";
/// A tool result longer than this many characters is cut in its update.
pub const TOOL_RESULT_MAX_CHARS: usize = 64 * 1024;
/// The option id of an allow (offered only when a policy rule allows it).
pub const OPTION_ALLOW: &str = "allow";
/// The option id of a deny (always offered).
pub const OPTION_DENY: &str = "deny";

/// Maps one session's events to updates, remembering what a later event
/// needs: the tool names of open tool calls, and which user messages are the
/// adapter's own (the client already shows those).
#[derive(Debug, Default)]
pub struct EventMapper {
    /// Replaying history (`session/load`): every user message is sent.
    replay: bool,
    /// The `uuid`s of the user messages this adapter posted.
    own_messages: HashSet<String>,
    /// A launched session's first user message is the launch prompt, which
    /// the client sent as its prompt.
    skip_first_user_text: bool,
    /// `tool_use` id → tool name, for the results and system task events.
    tools: HashMap<String, String>,
}

impl EventMapper {
    /// A mapper for live turns.
    pub fn live() -> Self {
        Self::default()
    }

    /// A mapper that replays a session's history (`session/load`).
    pub fn replay() -> Self {
        Self {
            replay: true,
            ..Self::default()
        }
    }

    /// The session was launched with the client's prompt as its first user
    /// message.
    pub fn skip_launch_prompt(&mut self) {
        self.skip_first_user_text = true;
    }

    /// The adapter posted the user message `uuid`.
    pub fn own_message(&mut self, uuid: &str) {
        self.own_messages.insert(uuid.to_owned());
    }

    /// Ends a replay: later events are live.
    pub fn go_live(&mut self) {
        self.replay = false;
    }

    /// The updates one event gives (none for an event that has nothing to
    /// show: `system` bookkeeping, `env_manager_log`, control traffic, …).
    /// State, rate-limit and permission updates are the backend's (see
    /// [`info_update`], [`permission_request`]), because they need the
    /// session read as well.
    pub fn map(&mut self, event: &Event) -> Vec<SessionUpdate> {
        match event.kind() {
            Some("assistant") => self.assistant(&event.payload),
            Some("user") => self.user(&event.payload),
            Some("system") => self.system(&event.payload),
            _ => Vec::new(),
        }
    }

    fn assistant(&mut self, payload: &Value) -> Vec<SessionUpdate> {
        let mut out = Vec::new();
        for block in content_blocks(payload) {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        if !text.is_empty() {
                            out.push(SessionUpdate::AgentMessageChunk {
                                content: ContentBlock::from(text),
                            });
                        }
                    }
                }
                Some("thinking") => {
                    if let Some(text) = block.get("thinking").and_then(Value::as_str) {
                        if !text.is_empty() {
                            out.push(SessionUpdate::AgentThoughtChunk {
                                content: ContentBlock::from(text),
                            });
                        }
                    }
                }
                Some("tool_use") => {
                    let id = block.get("id").and_then(Value::as_str).unwrap_or_default();
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                    if id.is_empty() {
                        continue;
                    }
                    self.tools.insert(id.to_owned(), name.to_owned());
                    out.push(SessionUpdate::ToolCall(ToolCall {
                        id: ToolCallId(id.into()),
                        title: tool_title(name, &input),
                        kind: tool_kind(name),
                        status: ToolCallStatus::InProgress,
                        content: Vec::new(),
                        locations: Vec::new(),
                        raw_input: Some(input.clone()),
                        raw_output: None,
                        meta: None,
                    }));
                    if let Some(plan) = plan_of(name, &input) {
                        out.push(SessionUpdate::Plan(plan));
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn user(&mut self, payload: &Value) -> Vec<SessionUpdate> {
        let mut out = Vec::new();
        let content = payload.pointer("/message/content");
        // A plain string is a user's text message.
        if let Some(text) = content.and_then(Value::as_str) {
            if self.shows_user_text(payload) && !text.is_empty() {
                out.push(SessionUpdate::UserMessageChunk {
                    content: ContentBlock::from(text),
                });
            }
            return out;
        }
        let mut texts = Vec::new();
        for block in content_blocks(payload) {
            match block.get("type").and_then(Value::as_str) {
                Some("tool_result") => {
                    let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else {
                        continue;
                    };
                    let failed = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                    let text = cap(&tool_result_text(block.get("content")));
                    out.push(SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                        id: ToolCallId(id.into()),
                        fields: ToolCallUpdateFields {
                            status: Some(if failed {
                                ToolCallStatus::Failed
                            } else {
                                ToolCallStatus::Completed
                            }),
                            content: Some(vec![ToolCallContent::Content {
                                content: ContentBlock::from(text),
                            }]),
                            ..ToolCallUpdateFields::default()
                        },
                        meta: None,
                    }));
                }
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        texts.push(text.to_owned());
                    }
                }
                _ => {}
            }
        }
        if !texts.is_empty() && self.shows_user_text(payload) {
            out.push(SessionUpdate::UserMessageChunk {
                content: ContentBlock::from(texts.join("\n")),
            });
        }
        out
    }

    /// Whether a user text message is shown: always in a replay; live, not
    /// the adapter's own messages nor the launch prompt (the client sent
    /// those), but a message someone else sent (the web UI) is.
    fn shows_user_text(&mut self, payload: &Value) -> bool {
        if self.replay {
            return true;
        }
        if std::mem::take(&mut self.skip_first_user_text) {
            return false;
        }
        let uuid = payload.get("uuid").and_then(Value::as_str).unwrap_or_default();
        !self.own_messages.contains(uuid)
    }

    fn system(&mut self, payload: &Value) -> Vec<SessionUpdate> {
        // Background tasks of a tool call report their progress against the
        // tool's id (`task_started`, `task_notification`).
        let Some(tool_id) = payload.get("tool_use_id").and_then(Value::as_str) else {
            return Vec::new();
        };
        if !self.tools.contains_key(tool_id) {
            return Vec::new();
        }
        let status = match payload.get("subtype").and_then(Value::as_str) {
            Some("task_started") => ToolCallStatus::InProgress,
            Some("task_notification") => match payload.get("status").and_then(Value::as_str) {
                Some("completed") => ToolCallStatus::Completed,
                Some("failed" | "error" | "killed") => ToolCallStatus::Failed,
                _ => return Vec::new(),
            },
            _ => return Vec::new(),
        };
        vec![SessionUpdate::ToolCallUpdate(ToolCallUpdate {
            id: ToolCallId(tool_id.into()),
            fields: ToolCallUpdateFields {
                status: Some(status),
                ..ToolCallUpdateFields::default()
            },
            meta: None,
        })]
    }
}

fn content_blocks(payload: &Value) -> Vec<&Value> {
    payload
        .pointer("/message/content")
        .and_then(Value::as_array)
        .map(|blocks| blocks.iter().collect())
        .unwrap_or_default()
}

fn tool_result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn cap(text: &str) -> String {
    if text.chars().count() <= TOOL_RESULT_MAX_CHARS {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(TOOL_RESULT_MAX_CHARS).collect();
    cut.push_str("\n… (cut)");
    cut
}

/// The ACP kind of one of Claude Code's tools.
pub fn tool_kind(name: &str) -> ToolKind {
    match name {
        "Read" | "NotebookRead" => ToolKind::Read,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => ToolKind::Edit,
        "Grep" | "Glob" | "LS" => ToolKind::Search,
        "WebFetch" | "WebSearch" => ToolKind::Fetch,
        "TodoWrite" | "Task" | "Agent" => ToolKind::Think,
        "ExitPlanMode" => ToolKind::SwitchMode,
        name if ah_claude_cloud::state::is_bash_like(name) => ToolKind::Execute,
        _ => ToolKind::Other,
    }
}

/// `<tool>: <what>`, where what is the command, path, pattern, URL or
/// description the input names.
pub fn tool_title(name: &str, input: &Value) -> String {
    let what = [
        "command",
        "file_path",
        "notebook_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
    ]
    .iter()
    .find_map(|key| input.get(*key).and_then(Value::as_str))
    .map(|s| s.lines().next().unwrap_or_default().to_owned());
    match what {
        Some(what) if !what.is_empty() => format!("{name}: {what}"),
        _ => name.to_owned(),
    }
}

/// The plan a `TodoWrite` call states (`input.todos[]`: `content`,
/// `status` `pending` | `in_progress` | `completed`).
pub fn plan_of(name: &str, input: &Value) -> Option<Plan> {
    if name != "TodoWrite" {
        return None;
    }
    let todos = input.get("todos")?.as_array()?;
    let entries = todos
        .iter()
        .filter_map(|todo| {
            let content = todo.get("content").and_then(Value::as_str)?;
            let status = match todo.get("status").and_then(Value::as_str) {
                Some("completed") => PlanEntryStatus::Completed,
                Some("in_progress") => PlanEntryStatus::InProgress,
                _ => PlanEntryStatus::Pending,
            };
            Some(PlanEntry {
                content: content.to_owned(),
                priority: PlanEntryPriority::Medium,
                status,
                meta: None,
            })
        })
        .collect();
    Some(Plan {
        entries,
        meta: None,
    })
}

/// How a `result` event ends the worker's turn.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnResult {
    pub stop_reason: StopReason,
    /// `result.subtype` (`success`, `error_max_turns`, `error_during_execution`, …).
    pub subtype: String,
    pub is_error: bool,
}

/// The end of a worker turn: a `result` event (stream-json's last message
/// of a turn). `error_max_turns` is ACP's `max_turn_requests`; every other
/// subtype ends the turn (`end_turn`), its subtype and error flag reported
/// in the response's `_meta`.
pub fn turn_result(event: &Event) -> Option<TurnResult> {
    if event.kind() != Some("result") {
        return None;
    }
    let subtype = event
        .payload
        .get("subtype")
        .and_then(Value::as_str)
        .unwrap_or("success")
        .to_owned();
    let is_error = event.payload.get("is_error").and_then(Value::as_bool).unwrap_or(false);
    let stop_reason = if subtype == "error_max_turns" {
        StopReason::MaxTurnRequests
    } else {
        StopReason::EndTurn
    };
    Some(TurnResult {
        stop_reason,
        subtype,
        is_error,
    })
}

/// What a `session_info_update` reports of a cloud session, in
/// `_meta["agent.harbor"].cloud`. Absent fields are left out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CloudInfo {
    pub session_id: String,
    pub url: Option<String>,
    pub account: Option<String>,
    /// The CLD-AREQ2 state.
    pub state: Option<String>,
    pub state_detail: Option<String>,
    pub status_line: Option<String>,
    pub branches: Vec<String>,
    pub title: Option<String>,
    pub updated_at: Option<String>,
    /// [`rate_limit_meta`] of the newest `rate_limit_event`.
    pub rate_limit: Option<Value>,
}

impl CloudInfo {
    /// The `cloud` object of `_meta["agent.harbor"]`.
    pub fn to_meta(&self) -> Value {
        let mut cloud = serde_json::Map::new();
        cloud.insert("sessionId".into(), json!(self.session_id));
        let mut put = |key: &str, value: Option<&String>| {
            if let Some(v) = value.filter(|v| !v.is_empty()) {
                cloud.insert(key.into(), json!(v));
            }
        };
        put("url", self.url.as_ref());
        put("account", self.account.as_ref());
        put("state", self.state.as_ref());
        put("stateDetail", self.state_detail.as_ref());
        put("statusLine", self.status_line.as_ref());
        if !self.branches.is_empty() {
            cloud.insert("branches".into(), json!(self.branches));
        }
        if let Some(rate) = &self.rate_limit {
            cloud.insert("rateLimit".into(), rate.clone());
        }
        harbor_meta("cloud", Value::Object(cloud))
    }
}

/// The `session_info_update` of a state or rate-limit change.
pub fn info_update(info: &CloudInfo) -> SessionUpdate {
    SessionUpdate::SessionInfoUpdate(SessionInfoUpdate {
        title: info.title.clone().filter(|t| !t.is_empty()),
        updated_at: info.updated_at.clone(),
        meta: Some(info.to_meta()),
    })
}

/// `rate_limit_info` as the update reports it: `status`, `rateLimitType`,
/// `resetsAt` and the `unifiedWindows` (`utilization`, `resetsAt`,
/// `status` each).
pub fn rate_limit_meta(info: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in ["status", "rateLimitType", "resetsAt"] {
        if let Some(v) = info.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    if let Some(windows) = info.get("unifiedWindows").and_then(Value::as_object) {
        let windows: serde_json::Map<String, Value> = windows
            .iter()
            .map(|(name, w)| {
                let mut kept = serde_json::Map::new();
                for key in ["utilization", "resetsAt", "status"] {
                    if let Some(v) = w.get(key) {
                        kept.insert(key.into(), v.clone());
                    }
                }
                (name.clone(), Value::Object(kept))
            })
            .collect();
        out.insert("windows".into(), Value::Object(windows));
    }
    Value::Object(out)
}

/// One `can_use_tool` request as the permission request shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalAsk {
    pub request_id: String,
    pub tool_name: String,
    /// The tool call the request is about (`request.tool_use_id`), when the
    /// request names it; otherwise the permission request has its own id.
    pub tool_use_id: Option<String>,
    pub command: Option<String>,
    pub input: Value,
}

/// The `can_use_tool` request an event carries.
pub fn approval_ask(event: &Event) -> Option<ApprovalAsk> {
    if event.kind() != Some("control_request") {
        return None;
    }
    let request = event.payload.get("request")?;
    if request.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
        return None;
    }
    let request_id = event
        .payload
        .get("request_id")
        .or_else(|| request.get("request_id"))
        .and_then(Value::as_str)?
        .to_owned();
    let tool_name = request.get("tool_name").and_then(Value::as_str).unwrap_or("tool").to_owned();
    let input = request.get("input").cloned().unwrap_or(Value::Null);
    let command = ah_claude_cloud::state::is_bash_like(&tool_name)
        .then(|| input.get("command").and_then(Value::as_str).map(str::to_owned))
        .flatten();
    Some(ApprovalAsk {
        request_id,
        tool_name,
        tool_use_id: request.get("tool_use_id").and_then(Value::as_str).map(str::to_owned),
        command,
        input,
    })
}

/// The `session/request_permission` of `ask`: the tool call it is about,
/// the options (`allow` only when `allow_rule` names the policy rule that
/// permits it, `deny` always) and `_meta["agent.harbor"].cloud` naming the
/// request and the rule.
pub fn permission_request(
    ask: &ApprovalAsk,
    allow_rule: Option<&str>,
) -> (ToolCallUpdate, Vec<PermissionOption>, Value) {
    let id = ask
        .tool_use_id
        .clone()
        .unwrap_or_else(|| format!("permission-{}", ask.request_id));
    let tool_call = ToolCallUpdate {
        id: ToolCallId(id.into()),
        fields: ToolCallUpdateFields {
            kind: Some(tool_kind(&ask.tool_name)),
            status: Some(ToolCallStatus::Pending),
            title: Some(tool_title(&ask.tool_name, &ask.input)),
            raw_input: Some(ask.input.clone()),
            ..ToolCallUpdateFields::default()
        },
        meta: None,
    };
    let mut options = Vec::new();
    if allow_rule.is_some() {
        options.push(PermissionOption {
            id: PermissionOptionId(OPTION_ALLOW.into()),
            name: "Allow".to_owned(),
            kind: PermissionOptionKind::AllowOnce,
            meta: None,
        });
    }
    options.push(PermissionOption {
        id: PermissionOptionId(OPTION_DENY.into()),
        name: "Deny".to_owned(),
        kind: PermissionOptionKind::RejectOnce,
        meta: None,
    });
    let mut cloud = json!({"requestId": ask.request_id, "toolName": ask.tool_name});
    if let Some(rule) = allow_rule {
        cloud["allowRule"] = json!(rule);
    } else {
        cloud["allowRefused"] = json!("no [cloud.approval] rule allows this request");
    }
    (
        tool_call,
        options,
        json!({HARBOR_META_KEY: {"cloud": cloud}}),
    )
}

/// What the client chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Allow,
    Deny,
    /// The turn was cancelled; nothing is answered.
    Cancelled,
}

/// The client's outcome as a [`Choice`]. An option the adapter did not
/// offer (an allow it did not offer included) is a deny: never more than
/// was offered.
pub fn choice_of(outcome: &RequestPermissionOutcome, allow_offered: bool) -> Choice {
    match outcome {
        RequestPermissionOutcome::Cancelled => Choice::Cancelled,
        RequestPermissionOutcome::Selected { option_id } => {
            if option_id.0.as_ref() == OPTION_ALLOW && allow_offered {
                Choice::Allow
            } else {
                Choice::Deny
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64, payload: Value) -> Event {
        Event {
            sequence_num: Some(seq),
            payload,
            ..Event::default()
        }
    }

    #[test]
    fn assistant_text_thinking_and_tool_use_become_chunks_and_a_tool_call() {
        let mut m = EventMapper::live();
        let updates = m.map(&event(
            1,
            json!({"type": "assistant", "message": {"content": [
                {"type": "thinking", "thinking": "hmm"},
                {"type": "text", "text": "Running the tests."},
                {"type": "tool_use", "id": "toolu_1", "name": "Bash",
                 "input": {"command": "cargo test", "description": "tests"}}
            ]}}),
        ));
        assert_eq!(updates.len(), 3);
        assert!(matches!(
            &updates[0],
            SessionUpdate::AgentThoughtChunk { .. }
        ));
        assert!(matches!(
            &updates[1],
            SessionUpdate::AgentMessageChunk { .. }
        ));
        let SessionUpdate::ToolCall(call) = &updates[2] else {
            panic!("{updates:?}")
        };
        assert_eq!(call.id.0.as_ref(), "toolu_1");
        assert_eq!(call.title, "Bash: cargo test");
        assert_eq!(call.kind, ToolKind::Execute);
    }

    #[test]
    fn tool_results_update_their_call_and_errors_fail_it() {
        let mut m = EventMapper::live();
        let updates = m.map(&event(
            2,
            json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"},
                {"type": "tool_result", "tool_use_id": "toolu_2", "is_error": true,
                 "content": [{"type": "text", "text": "boom"}]}
            ]}}),
        ));
        let statuses: Vec<_> = updates
            .iter()
            .map(|u| match u {
                SessionUpdate::ToolCallUpdate(u) => u.fields.status,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            statuses,
            vec![
                Some(ToolCallStatus::Completed),
                Some(ToolCallStatus::Failed)
            ]
        );
    }

    #[test]
    fn own_messages_and_the_launch_prompt_are_not_echoed_but_others_are() {
        let mut m = EventMapper::live();
        m.skip_launch_prompt();
        m.own_message("u-2");
        let text = |uuid: &str| json!({"type": "user", "uuid": uuid, "message": {"role": "user", "content": "hi"}});
        assert!(m.map(&event(1, text("u-1"))).is_empty(), "launch prompt");
        assert!(m.map(&event(2, text("u-2"))).is_empty(), "own message");
        assert_eq!(
            m.map(&event(3, text("u-3"))).len(),
            1,
            "someone else's message"
        );
        let mut replay = EventMapper::replay();
        replay.own_message("u-2");
        assert_eq!(
            replay.map(&event(2, text("u-2"))).len(),
            1,
            "replay shows all"
        );
    }

    #[test]
    fn todo_write_is_a_plan() {
        let plan = plan_of(
            "TodoWrite",
            &json!({"todos": [
                {"content": "a", "status": "completed"},
                {"content": "b", "status": "in_progress"},
                {"content": "c", "status": "pending"}
            ]}),
        )
        .expect("plan");
        let statuses: Vec<_> = plan.entries.iter().map(|e| e.status.clone()).collect();
        assert_eq!(
            statuses,
            vec![
                PlanEntryStatus::Completed,
                PlanEntryStatus::InProgress,
                PlanEntryStatus::Pending
            ]
        );
        assert!(plan_of("Bash", &json!({})).is_none());
    }

    #[test]
    fn a_result_event_ends_the_turn() {
        assert!(turn_result(&event(1, json!({"type": "assistant"}))).is_none());
        let end =
            turn_result(&event(9, json!({"type": "result", "subtype": "success"}))).expect("end");
        assert_eq!(end.stop_reason, StopReason::EndTurn);
        let end = turn_result(&event(
            9,
            json!({"type": "result", "subtype": "error_max_turns"}),
        ))
        .expect("end");
        assert_eq!(end.stop_reason, StopReason::MaxTurnRequests);
    }

    #[test]
    fn allow_is_offered_only_under_a_rule_and_never_taken_unoffered() {
        let ask = approval_ask(&event(
            5,
            json!({"type": "control_request", "request_id": "req_1",
                   "request": {"subtype": "can_use_tool", "tool_name": "Bash",
                               "tool_use_id": "toolu_9", "input": {"command": "ls"}}}),
        ))
        .expect("ask");
        assert_eq!(ask.command.as_deref(), Some("ls"));
        let (call, options, _) = permission_request(&ask, None);
        assert_eq!(call.id.0.as_ref(), "toolu_9");
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].kind, PermissionOptionKind::RejectOnce);
        let (_, options, meta) = permission_request(&ask, Some("rule 1 (github.com/o/r)"));
        assert_eq!(options[0].id.0.as_ref(), OPTION_ALLOW);
        assert_eq!(
            meta[HARBOR_META_KEY]["cloud"]["allowRule"],
            "rule 1 (github.com/o/r)"
        );
        let allow = RequestPermissionOutcome::Selected {
            option_id: PermissionOptionId(OPTION_ALLOW.into()),
        };
        assert_eq!(choice_of(&allow, true), Choice::Allow);
        assert_eq!(choice_of(&allow, false), Choice::Deny);
        assert_eq!(
            choice_of(&RequestPermissionOutcome::Cancelled, true),
            Choice::Cancelled
        );
        // Other control requests are not approvals.
        assert!(
            approval_ask(&event(
                6,
                json!({"type": "control_request", "request_id": "r",
                   "request": {"subtype": "initialize"}})
            ))
            .is_none()
        );
    }

    #[test]
    fn rate_limit_meta_keeps_the_windows() {
        let meta = rate_limit_meta(&json!({
            "status": "rejected", "rateLimitType": "five_hour", "resetsAt": 1795159200,
            "isUsingOverage": false,
            "unifiedWindows": {"five_hour": {"utilization": 1.0, "resetsAt": 1795159200,
                                              "status": "rejected", "other": 1}}
        }));
        assert_eq!(meta["status"], "rejected");
        assert_eq!(meta["windows"]["five_hour"]["status"], "rejected");
        assert!(meta.get("isUsingOverage").is_none());
        assert!(meta["windows"]["five_hour"].get("other").is_none());
    }
}
