// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code's task ledger: the sub-agents, background commands, Monitors,
//! scheduled wakeups and queued notifications of a session, and the evidence
//! that its turn is running, read from its transcripts
//! (`specs/Session-Activity-States.md` § The task ledger, rules T1 to T9, and
//! § Turn starts).
//!
//! Claude Code's hooks say when a turn ends (`Stop`) but not what is still
//! running at that moment, and no hook carries a background task's id. The
//! transcript does: a launch is a `tool_result` whose `toolUseResult` names
//! the task, an end is a `<task-notification>` with that id and a status.
//! The shapes are those Claude Code 2.1.312 writes, measured on the recorded
//! sessions of one fleet host; the agent's declaration (`declaration.rs`)
//! names the versions.
//!
//! The ledger is fed every line of the main transcript and of each
//! sub-agent transcript (`<native id>/subagents/agent-<id>.jsonl`) and turns
//! each line into [`Signal`]s for the session's
//! [`ActivityTracker`](crate::ActivityTracker). Times come from the line's own
//! `timestamp`, so a transcript read again after a restart yields the same
//! deadlines; the caller's clock is used only for a line without one.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::tracker::{Observability, ParkKind, Signal};

/// The task-notification statuses that end a task (T4). A notification
/// without one is a Monitor event and ends nothing.
const ENDING_STATUSES: &[&str] = &["completed", "failed", "killed", "stopped"];

/// Prefixes of user lines that are Claude Code's own records of a local
/// command (`/exit`, `/model`, `/login`, ...), not prompts the model answers.
const LOCAL_COMMAND_PREFIXES: &[&str] = &[
    "<command-name>",
    "<command-message>",
    "<command-args>",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<local-command-caveat>",
];

/// The user line Claude Code writes when the operator interrupts a turn; no
/// `Stop` hook follows it.
const INTERRUPT_PREFIX: &str = "[Request interrupted by user";

/// The meta line that feeds a `Stop` hook's output back to the model, which
/// continues the turn the `Stop` had ended.
const STOP_HOOK_FEEDBACK_PREFIX: &str = "Stop hook feedback";

/// The `system` subtype Claude Code writes in the main transcript when a
/// turn is over, `Stop` hooks included (§ Turn starts).
const TURN_END_SUBTYPE: &str = "turn_duration";

/// The `error` code of Claude Code's `<synthetic>` API-error line for an
/// expired or missing login.
const LOGIN_EXPIRED_ERROR: &str = "authentication_failed";

/// Interprets Claude Code transcript lines as activity signals.
#[derive(Clone, Debug, Default)]
pub struct ClaudeTaskLedger {
    /// Tool name and input of each tool call waiting for its result, by
    /// `tool_use` id, so its result can be read (a Monitor's result carries
    /// no tool name). The input keeps only [`CALL_INPUT_FIELDS`], and a call
    /// is forgotten once its result is read: it once kept every call's whole
    /// input for the recorder's life, the content of every file a `Write`
    /// wrote among them (`specs/Process-Memory-Bounds.md` § Other structures).
    calls: HashMap<String, (String, Value)>,
    /// The main transcript's tool calls without a result yet, oldest first;
    /// an interrupt ends them all, since their results may never be written.
    pending: Vec<String>,
    /// The ids of the wakeups added and not yet fired or cancelled, oldest first.
    wakeups: Vec<String>,
    /// How many wakeups were added, to give each one an id.
    wakeup_count: u64,
}

impl ClaudeTaskLedger {
    /// The classes the ledger observes. A runner that feeds the ledger every
    /// transcript line can read them as known; one that does not must keep
    /// them unobservable (OD-19 (c)). The recorder starts its record with
    /// them unobservable and makes them known
    /// ([`Signal::ClassesObserved`](crate::Signal::ClassesObserved)) once its
    /// session watcher follows the agent's current main transcript and has
    /// read it to its end (`specs/Session-Activity-States.md` T0).
    ///
    /// It observes every class. The main agent's tool calls are among them:
    /// each `tool_use` is a started execution until its `tool_result` (LU-M5),
    /// so the runner does not need the command relays to observe them for
    /// Claude Code.
    pub fn observability() -> Observability {
        Observability::all()
    }

    /// The signals of one raw transcript line, as a session-file watcher
    /// reads it from the main or a sub-agent transcript: a sub-agent's lines
    /// carry `isSidechain: true`. A line that is not JSON gives none.
    pub fn raw_line_signals(&mut self, raw: &str, now_ms: u64) -> Vec<Signal> {
        let Ok(line) = serde_json::from_str::<Value>(raw) else {
            return Vec::new();
        };
        let sidechain = line.get("isSidechain").and_then(Value::as_bool).unwrap_or(false);
        self.signals(&line, sidechain, now_ms)
    }

    /// Takes one recorded ledger projection into the ledger's memory, as a
    /// runner that continues a recording does before it reads a line of its
    /// own (`specs/Session-Activity-States.md` T10). `recorded_at_ms` is the
    /// time the recorder applied the line, which stands for a line without a
    /// `timestamp`. The signals are not returned: the tasks they describe
    /// are those of the agent that wrote the lines, which has exited (T6).
    pub fn replay_projection(&mut self, projection: &Value, recorded_at_ms: u64) {
        let sidechain = projection.get("isSidechain").and_then(Value::as_bool).unwrap_or(false);
        let _ = self.signals(projection, sidechain, recorded_at_ms);
    }

    /// The agent process whose lines the ledger read has exited (T6): the
    /// calls it was waiting on will get no result, and the wakeups it
    /// scheduled will not fire. The ledger forgets both, so a wakeup the next
    /// process schedules is the oldest one pending when it fires. The tool
    /// calls it remembers by id stay, as names for results read later.
    pub fn process_ended(&mut self) {
        self.pending.clear();
        self.wakeups.clear();
    }

    /// The signals one transcript line gives. `sidechain` is true for a line
    /// of a sub-agent's transcript; `now_ms` is the runner's clock, used when
    /// the line has no `timestamp`.
    pub fn signals(&mut self, line: &Value, sidechain: bool, now_ms: u64) -> Vec<Signal> {
        let at_ms = line
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_ms)
            .unwrap_or(now_ms);
        let mut out = Vec::new();
        match line.get("type").and_then(Value::as_str) {
            Some("assistant") => self.assistant(line, sidechain, at_ms, &mut out),
            Some("user") => self.user(line, sidechain, at_ms, &mut out),
            Some("queue-operation") if !sidechain => queue_operation(line, at_ms, &mut out),
            Some("system") if !sidechain => self.system(line, at_ms, &mut out),
            // A sub-agent receives the notifications of the tasks it started
            // as queued commands in its own transcript (T4).
            Some("attachment") => {
                if let Some(prompt) = line
                    .get("attachment")
                    .filter(|a| a.get("type").and_then(Value::as_str) == Some("queued_command"))
                    .and_then(|a| a.get("prompt"))
                    .and_then(Value::as_str)
                {
                    task_ends(prompt, &mut out);
                }
            }
            _ => {}
        }
        out
    }

    /// The agent's own output is evidence of a running turn. Each
    /// main-transcript tool call is a tool execution until its result; a
    /// sub-agent's calls run inside that sub-agent, which is itself in the
    /// record, so they are remembered but not counted.
    fn assistant(&mut self, line: &Value, sidechain: bool, at_ms: u64, out: &mut Vec<Signal>) {
        if !sidechain {
            // A `<synthetic>` message is Claude Code's own, written in place of
            // the model's answer (an API error such as a rate limit, flagged
            // `isApiErrorMessage`): the turn ends there, and no `Stop` follows.
            let synthetic = line
                .get("message")
                .and_then(|message| message.get("model"))
                .and_then(Value::as_str)
                == Some("<synthetic>")
                || line.get("isApiErrorMessage").and_then(Value::as_bool).unwrap_or(false);
            if synthetic {
                // Claude Code names an expired or missing login
                // `error: "authentication_failed"` ("Login reached its time
                // limit · Please run /login" in 2.1.322, "Not logged in ·
                // Please run /login" in 2.1.198). The code is read, not the
                // wording, which changes between releases
                // (`specs/Session-Activity-States.md` § An expired login).
                let kind = if line.get("error").and_then(Value::as_str) == Some(LOGIN_EXPIRED_ERROR)
                {
                    ParkKind::LoginExpired
                } else {
                    ParkKind::TurnEnded
                };
                out.push(Signal::ParkedAt { kind, at_ms });
                return;
            }
            out.push(Signal::TurnEvidence { at_ms });
        }
        for block in content_blocks(line) {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let (Some(id), Some(name)) = (
                block.get("id").and_then(Value::as_str),
                block.get("name").and_then(Value::as_str),
            ) else {
                continue;
            };
            let mut input = Map::new();
            if let Some(full) = block.get("input") {
                copy_fields(full, &mut input, CALL_INPUT_FIELDS);
            }
            self.calls.insert(id.to_owned(), (name.to_owned(), input.into()));
            if !sidechain {
                self.pending.push(id.to_owned());
                out.push(Signal::ToolStarted {
                    id: id.to_owned(),
                    command: name.to_owned(),
                });
            }
        }
    }

    fn user(&mut self, line: &Value, sidechain: bool, at_ms: u64, out: &mut Vec<Signal>) {
        let results: Vec<&str> = content_blocks(line)
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
            .filter_map(|block| block.get("tool_use_id").and_then(Value::as_str))
            .collect();
        if results.is_empty() {
            if !sidechain && prompt(line, at_ms, out) == Prompt::Interrupt {
                self.interrupt(at_ms, out);
            }
            return;
        }
        // An interrupt during a tool call is written into that call's result.
        if !sidechain && tool_results_interrupted(line) {
            // The interrupted calls' results are read: nothing else will name them.
            for tool_use_id in &results {
                self.calls.remove(*tool_use_id);
            }
            self.interrupt(at_ms, out);
            return;
        }
        let result = line.get("toolUseResult").unwrap_or(&Value::Null);
        for tool_use_id in results {
            if !sidechain {
                self.pending.retain(|id| id != tool_use_id);
                out.push(Signal::ToolFinished {
                    id: tool_use_id.to_owned(),
                });
            }
            let (name, input) =
                self.calls.remove(tool_use_id).unwrap_or_else(|| (String::new(), Value::Null));
            self.result(&name, &input, result, at_ms, out);
        }
    }

    /// The operator interrupted the turn: it ends at `at_ms` (no `Stop`
    /// follows), and so do the tool calls it was waiting on, whose results
    /// may never be written.
    fn interrupt(&mut self, at_ms: u64, out: &mut Vec<Signal>) {
        for id in self.pending.drain(..) {
            out.push(Signal::ToolFinished { id });
        }
        out.push(Signal::ParkedAt {
            kind: ParkKind::TurnEnded,
            at_ms,
        });
    }

    /// A wakeup firing starts a turn and consumes the oldest pending wakeup
    /// (T3). A cron's fire carries the same subtype; crons are not tracked
    /// (no CronCreate result has been measured), so it only starts the turn.
    ///
    /// A `turn_duration` line ends the turn (§ Turn starts): Claude Code
    /// writes it when a turn is over, after the `Stop` hooks ran. It matters
    /// where a `Stop` hook blocked the turn until Claude Code's block cap
    /// overrode it ("Goal paused"): the last block's `Stop hook feedback`
    /// line is written after the `Stop` hook's arrival and restarts the
    /// turn, and no `Stop` follows it.
    fn system(&mut self, line: &Value, at_ms: u64, out: &mut Vec<Signal>) {
        match line.get("subtype").and_then(Value::as_str) {
            Some("scheduled_task_fire") => {}
            Some(TURN_END_SUBTYPE) => {
                out.push(Signal::ParkedAt {
                    kind: ParkKind::TurnEnded,
                    at_ms,
                });
                return;
            }
            _ => return,
        }
        out.push(Signal::TurnEvidence { at_ms });
        if !self.wakeups.is_empty() {
            let id = self.wakeups.remove(0);
            out.push(Signal::TaskEnded { id });
        }
    }

    /// A tool result that starts, revives or ends a task (T1 to T4).
    fn result(
        &mut self,
        name: &str,
        input: &Value,
        result: &Value,
        at_ms: u64,
        out: &mut Vec<Signal>,
    ) {
        let text = |key: &str| result.get(key).and_then(Value::as_str);
        if let (Some("async_launched"), Some(agent_id)) = (text("status"), text("agentId")) {
            out.push(Signal::SubAgentStarted {
                id: agent_id.to_owned(),
            });
            return;
        }
        if let Some(task_id) = text("backgroundTaskId") {
            out.push(Signal::BackgroundTaskStarted {
                id: task_id.to_owned(),
                command: input.get("command").and_then(Value::as_str).unwrap_or(name).to_owned(),
                now_ms: at_ms,
            });
            return;
        }
        match name {
            // A message to a sub-agent that had finished runs it again; it
            // notifies again when it stops (T1).
            "SendMessage" => {
                if let Some(agent_id) = text("resumedAgentId").or_else(|| text("revivedAgentId")) {
                    out.push(Signal::SubAgentStarted {
                        id: agent_id.to_owned(),
                    });
                }
            }
            "Monitor" => {
                let Some(task_id) = text("taskId") else {
                    return;
                };
                let persistent = result.get("persistent").and_then(Value::as_bool).unwrap_or(false);
                let timeout = result.get("timeoutMs").and_then(Value::as_u64);
                out.push(Signal::WatcherStarted {
                    id: task_id.to_owned(),
                    kind: "Monitor".to_owned(),
                    command: input
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or("Monitor")
                        .to_owned(),
                });
                out.push(Signal::WatcherDeadline {
                    id: task_id.to_owned(),
                    deadline_ms: (!persistent)
                        .then_some(timeout)
                        .flatten()
                        .map(|timeout| at_ms.saturating_add(timeout)),
                });
            }
            "ScheduleWakeup" => {
                // `stopped: true` (with `cancelledWakeups`) ends the agent's
                // wakeup loop: every pending wakeup is cancelled, none is added.
                if result.get("stopped").and_then(Value::as_bool) == Some(true) {
                    for id in self.wakeups.drain(..) {
                        out.push(Signal::TaskEnded { id });
                    }
                    return;
                }
                let Some(at) = result.get("scheduledFor").and_then(Value::as_u64) else {
                    return;
                };
                self.wakeup_count += 1;
                let id = format!("wakeup-{}", self.wakeup_count);
                self.wakeups.push(id.clone());
                out.push(Signal::ScheduleAdded {
                    id,
                    kind: "wakeup".to_owned(),
                    at_ms: at,
                });
            }
            "TaskStop" | "KillShell" => {
                if let Some(task_id) = ["task_id", "shell_id"]
                    .iter()
                    .find_map(|key| input.get(*key).and_then(Value::as_str))
                {
                    out.push(Signal::TaskEnded {
                        id: task_id.to_owned(),
                    });
                }
            }
            _ => {}
        }
    }
}

/// A main-transcript user line that is not a tool result (§ Turn starts).
///
/// - a local command's record (`/exit`, `/model`, ...) starts nothing;
/// - an interrupt ends the turn, since no `Stop` hook follows it;
/// - a prompt with an `origin` (`human`, `task-notification`, `peer`,
///   `coordinator`, `auto-continuation`), a prompt that is not meta, and the
///   meta line feeding back a `Stop` hook's output all start (or continue) a
///   turn;
/// - any other meta line (caveats, injected context) starts nothing.
fn prompt(line: &Value, at_ms: u64, out: &mut Vec<Signal>) -> Prompt {
    let text = prompt_text(line);
    let text = text.trim_start();
    if LOCAL_COMMAND_PREFIXES.iter().any(|prefix| text.starts_with(prefix)) {
        return Prompt::Other;
    }
    if text.starts_with(INTERRUPT_PREFIX) {
        return Prompt::Interrupt;
    }
    // A compaction's summary ("This session is being continued from a
    // previous conversation ...") is written for the transcript only; it is
    // not a prompt, and the operator's next one may follow it.
    let flag = |key: &str| line.get(key).and_then(Value::as_bool).unwrap_or(false);
    if flag("isCompactSummary") || flag("isVisibleInTranscriptOnly") {
        return Prompt::Other;
    }
    let meta = flag("isMeta");
    let has_origin = line.get("origin").is_some_and(Value::is_object);
    if has_origin || !meta || text.starts_with(STOP_HOOK_FEEDBACK_PREFIX) {
        out.push(Signal::TurnEvidence { at_ms });
    }
    Prompt::Other
}

/// What a prompt line was, as far as the ledger's own state cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prompt {
    Interrupt,
    Other,
}

/// Whether a tool-result line records that the operator interrupted the call.
fn tool_results_interrupted(line: &Value) -> bool {
    content_blocks(line)
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
        .any(|block| {
            let text = match block.get("content") {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => String::new(),
            };
            text.trim_start().starts_with(INTERRUPT_PREFIX)
        })
}

/// The text of a user line: its string content, or its text blocks joined.
fn prompt_text(line: &Value) -> String {
    match line.get("message").and_then(|message| message.get("content")) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// The main transcript's queue (T4, T9): an `enqueue` (a notification, a
/// Monitor event, a prompt typed while the agent works) is queued input and
/// ends the tasks it notifies about. A `remove` takes the item whose content
/// it carries; a `dequeue` carries none and follows the `enqueue` it takes
/// (97% of the corpus's dequeues), so it takes the newest item. Either one
/// means the agent took it, which starts or continues a turn.
fn queue_operation(line: &Value, at_ms: u64, out: &mut Vec<Signal>) {
    let content = line.get("content").and_then(Value::as_str);
    match line.get("operation").and_then(Value::as_str) {
        Some("enqueue") => {
            let content = content.unwrap_or_default();
            task_ends(content, out);
            out.push(Signal::QueuedInput {
                text: content.to_owned(),
            });
        }
        Some("dequeue" | "remove") => {
            out.push(match content {
                Some(text) => Signal::QueuedInputTaken {
                    text: text.to_owned(),
                },
                None => Signal::QueuedInputTakenNewest,
            });
            out.push(Signal::TurnEvidence { at_ms });
        }
        _ => {}
    }
}

/// A [`Signal::TaskEnded`] for every `<task-notification>` in `text` that
/// carries a task id and an ending status.
fn task_ends(text: &str, out: &mut Vec<Signal>) {
    for block in text.split("<task-notification>").skip(1) {
        let (Some(id), Some(status)) = (tag(block, "task-id"), tag(block, "status")) else {
            continue;
        };
        if ENDING_STATUSES.contains(&status) {
            out.push(Signal::TaskEnded { id: id.to_owned() });
        }
    }
}

/// The name under which the recorder records a transcript line's ledger
/// projection in the session's AHR (`specs/Session-Activity-States.md` T10,
/// § The ledger projection), as a `SessionActivityObservation` whose payload
/// is [`ledger_projection`]'s result. It is written to the AHR only.
pub const LEDGER_LINE_EVENT: &str = "session.activity.ledger-line";

/// The name under which a runner that continues a recording records that it
/// has rebuilt the ledger from the recorded projections (T10). Its payload is
/// `{"projections": <how many were replayed>}`.
pub const LEDGER_REBUILT_EVENT: &str = "session.activity.ledger-rebuilt";

/// The fields of a `toolUseResult` the ledger reads ([`ClaudeTaskLedger::result`]).
const PROJECTED_RESULT_FIELDS: &[&str] = &[
    "status",
    "agentId",
    "backgroundTaskId",
    "resumedAgentId",
    "revivedAgentId",
    "taskId",
    "timeoutMs",
    "persistent",
    "scheduledFor",
    "stopped",
];

/// The fields of a `tool_use` block's `input` the projection keeps: the task
/// a `TaskStop` / `KillShell` names. The ledger also reads a background
/// command's or a Monitor's `command`, only to describe the task; it is left
/// out because it can hold file content or secrets (a heredoc), and a task
/// read back from the projection is described by its tool's name.
const PROJECTED_INPUT_FIELDS: &[&str] = &["task_id", "shell_id"];

/// The fields of a `tool_use` block's `input` the ledger keeps until the
/// call's result is read ([`ClaudeTaskLedger::result`] reads no other): the
/// task a `TaskStop` / `KillShell` names, and the `command` that describes a
/// background command or a Monitor.
const CALL_INPUT_FIELDS: &[&str] = &["command", "task_id", "shell_id"];

/// The flags of a user line the ledger reads ([`prompt`]).
const PROJECTED_PROMPT_FLAGS: &[&str] =
    &["isMeta", "isCompactSummary", "isVisibleInTranscriptOnly"];

/// The ledger projection of a transcript line (`specs/Session-Activity-States.md`
/// § The ledger projection): what [`ClaudeTaskLedger::signals`] reads from
/// it, and nothing else, or `None` for a line that can give the ledger
/// nothing. The ledger gives the projection the signals it gives the line,
/// in any state, except that a queued item's text is [`reduce_queued_text`]'s
/// reduction of it, the same for the `enqueue` and the `remove` that names
/// it, and a background command or a Monitor is described by its tool's name
/// instead of its command. Neither changes a count. It keeps no prompt text,
/// tool output, command or file content.
pub fn ledger_projection(line: &Value) -> Option<Value> {
    let kind = line.get("type").and_then(Value::as_str)?;
    let mut out = Map::new();
    out.insert("type".into(), kind.into());
    copy_fields(line, &mut out, &["timestamp", "isSidechain"]);
    match kind {
        "assistant" => {
            // `error` is Claude Code's error code (`authentication_failed`,
            // `rate_limit`), never the message's text.
            copy_fields(line, &mut out, &["isApiErrorMessage", "error"]);
            let mut message = Map::new();
            if line.pointer("/message/model").and_then(Value::as_str) == Some("<synthetic>") {
                message.insert("model".into(), "<synthetic>".into());
            }
            let calls: Vec<Value> = content_blocks(line)
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
                .map(|block| {
                    let mut call = Map::new();
                    call.insert("type".into(), "tool_use".into());
                    copy_fields(block, &mut call, &["id", "name"]);
                    if let Some(input) = block.get("input") {
                        let mut kept = Map::new();
                        copy_fields(input, &mut kept, PROJECTED_INPUT_FIELDS);
                        call.insert("input".into(), kept.into());
                    }
                    call.into()
                })
                .collect();
            message.insert("content".into(), calls.into());
            out.insert("message".into(), message.into());
        }
        "user" => {
            let results: Vec<Value> = content_blocks(line)
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
                .map(|block| {
                    let mut result = Map::new();
                    result.insert("type".into(), "tool_result".into());
                    copy_fields(block, &mut result, &["tool_use_id"]);
                    if tool_results_interrupted(&json!({"message": {"content": [block]}})) {
                        result.insert("content".into(), INTERRUPT_PREFIX.into());
                    }
                    result.into()
                })
                .collect();
            // As the ledger counts results: by a `tool_use_id` that is a string.
            let answered = results
                .iter()
                .any(|block| block.get("tool_use_id").and_then(Value::as_str).is_some());
            if answered {
                // A tool-result line: the ledger reads its results, whether
                // one records an interrupt, and the launch fields of its
                // `toolUseResult`; not its prompt text.
                out.insert("message".into(), json!({ "content": results }));
                if let Some(result) = line.get("toolUseResult") {
                    let mut kept = Map::new();
                    copy_fields(result, &mut kept, PROJECTED_RESULT_FIELDS);
                    out.insert("toolUseResult".into(), kept.into());
                }
            } else {
                // A prompt: who sent it, its flags, and which of the
                // prefixes the ledger tells prompts by its text starts with.
                if let Some(origin) = line.get("origin").and_then(Value::as_object) {
                    let mut kept = Map::new();
                    copy_fields(&Value::Object(origin.clone()), &mut kept, &["kind"]);
                    out.insert("origin".into(), kept.into());
                }
                copy_fields(line, &mut out, PROJECTED_PROMPT_FLAGS);
                out.insert(
                    "message".into(),
                    json!({ "content": prompt_prefix(&prompt_text(line)) }),
                );
            }
        }
        "queue-operation" => {
            copy_fields(line, &mut out, &["operation"]);
            if let Some(content) = line.get("content").and_then(Value::as_str) {
                out.insert("content".into(), reduce_queued_text(content).into());
            }
        }
        "system" => {
            let subtype = line.get("subtype").and_then(Value::as_str);
            if !matches!(subtype, Some("scheduled_task_fire" | TURN_END_SUBTYPE)) {
                return None;
            }
            copy_fields(line, &mut out, &["subtype"]);
        }
        "attachment" => {
            let attachment = line
                .get("attachment")
                .filter(|a| a.get("type").and_then(Value::as_str) == Some("queued_command"))?;
            let prompt = attachment.get("prompt").and_then(Value::as_str)?;
            out.insert(
                "attachment".into(),
                json!({ "type": "queued_command", "prompt": reduce_queued_text(prompt) }),
            );
        }
        _ => return None,
    }
    Some(out.into())
}

/// The reduction of a queued item's text (a queue `content`, a queued
/// command's `prompt`) in a ledger projection: one `<task-notification>`
/// block per block of `text` that names a task, with only its `<task-id>` and
/// its `<status>` where it has one, and nothing of the rest (a prompt typed
/// while the agent works reduces to nothing). Two items with the same
/// reduction are one to a `remove` that names either: it takes the first,
/// which leaves the same count (T9).
pub fn reduce_queued_text(text: &str) -> String {
    let mut reduced = String::new();
    for block in text.split("<task-notification>").skip(1) {
        let Some(id) = tag(block, "task-id") else {
            continue;
        };
        reduced.push_str("<task-notification><task-id>");
        reduced.push_str(id);
        reduced.push_str("</task-id>");
        if let Some(status) = tag(block, "status") {
            reduced.push_str("<status>");
            reduced.push_str(status);
            reduced.push_str("</status>");
        }
        reduced.push_str("</task-notification>");
    }
    reduced
}

/// The prefix of a prompt's text that [`prompt`] tells it by, or an empty
/// text: a local command's record, an interrupt, a `Stop` hook's feedback.
/// Checked in [`prompt`]'s order.
fn prompt_prefix(text: &str) -> &'static str {
    let text = text.trim_start();
    LOCAL_COMMAND_PREFIXES
        .iter()
        .chain([&INTERRUPT_PREFIX, &STOP_HOOK_FEEDBACK_PREFIX])
        .find(|prefix| text.starts_with(**prefix))
        .copied()
        .unwrap_or("")
}

/// Copies each of `fields` that `from` has into `to`.
fn copy_fields(from: &Value, to: &mut Map<String, Value>, fields: &[&str]) {
    for field in fields {
        if let Some(value) = from.get(*field) {
            to.insert((*field).to_owned(), value.clone());
        }
    }
}

/// The ids of the tasks `text` ends (T4): each `<task-notification>` block
/// with a `<task-id>` and an ending `<status>`, read as the ledger reads them.
/// A block without a status (a Monitor event) ends nothing.
pub(crate) fn ended_task_ids(text: &str) -> Vec<String> {
    let mut signals = Vec::new();
    task_ends(text, &mut signals);
    signals
        .into_iter()
        .filter_map(|signal| match signal {
            Signal::TaskEnded { id } => Some(id),
            _ => None,
        })
        .collect()
}

/// The trimmed text of the first `<name>…</name>` in `text`.
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&close)?;
    Some(text[start..end].trim())
}

/// The content blocks of a line's message (an empty iterator for a string
/// content or a line without a message).
fn content_blocks(line: &Value) -> impl Iterator<Item = &Value> {
    line.get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// The last year an RFC 3339 timestamp can name: `date-fullyear` is four
/// digits (<https://www.rfc-editor.org/rfc/rfc3339#section-5.6>).
const LAST_RFC3339_YEAR: i64 = 9_999;

/// Epoch milliseconds of an RFC 3339 UTC timestamp as Claude Code writes it
/// (`2026-11-05T10:00:00.123Z`; fraction optional, `Z` or `+00:00`). The
/// civil date is converted with H. Hinnant's `days_from_civil`
/// (<https://howardhinnant.github.io/date_algorithms.html#days_from_civil>).
/// Any other offset or shape is rejected rather than misread.
///
/// The text is read from transcript lines the agent wrote, so it can hold
/// anything. A field outside its RFC 3339 range is a parse error: a year
/// past four digits, a day the month does not have, a 24th hour. Every step
/// of the arithmetic is checked as well, so no input panics (a debug build)
/// or wraps around to another instant (a release build).
pub fn parse_rfc3339_ms(text: &str) -> Option<u64> {
    let (date, time) = text.split_once('T')?;
    let time = time.strip_suffix('Z').or_else(|| time.strip_suffix("+00:00"))?;
    let mut date_parts = date.splitn(3, '-').map(timestamp_field);
    let year = date_parts.next().flatten()?;
    let month = date_parts.next().flatten()?;
    let day = date_parts.next().flatten()?;
    let (clock, fraction) = match time.split_once('.') {
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (time, None),
    };
    let mut clock_parts = clock.splitn(3, ':').map(timestamp_field);
    let hour = clock_parts.next().flatten()?;
    let minute = clock_parts.next().flatten()?;
    let second = clock_parts.next().flatten()?;
    // A leap second (`:60`) is read as the first second of the next minute.
    if year > LAST_RFC3339_YEAR
        || !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let millis = fraction.map_or(Some(0), fraction_millis)?;
    let day_seconds = hour
        .checked_mul(3_600)?
        .checked_add(minute.checked_mul(60)?)?
        .checked_add(second)?;
    let seconds = days_from_civil(year, month, day)?
        .checked_mul(86_400)?
        .checked_add(day_seconds)?;
    // An instant before 1970 has no epoch milliseconds to give.
    u64::try_from(seconds.checked_mul(1_000)?.checked_add(millis)?).ok()
}

/// A numeric field of a timestamp: one or more ASCII digits (no sign, no
/// space), `None` for anything else or a number past `i64`.
fn timestamp_field(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The milliseconds of a second's fraction (RFC 3339 `time-secfrac`, the
/// digits after the `.`): one or more digits, of which the first three are
/// read (`5` is 500 ms) and the rest dropped, not rounded.
fn fraction_millis(digits: &str) -> Option<i64> {
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // The digits are ASCII, so the first three bytes are the first three digits.
    let millis = &digits[..digits.len().min(3)];
    format!("{millis:0<3}").parse().ok()
}

/// The number of days `month` (1 to 12) has in `year`, by the Gregorian
/// leap-year rule.
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The days from 1970-01-01 to the proleptic Gregorian date
/// `year-month-day` (H. Hinnant's `days_from_civil`), `None` for a month or
/// day out of range or a year whose day count does not fit an `i64`. Its
/// caller keeps the year to four digits; this does not rely on that.
fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // The year is counted from March, so a leap day ends it.
    let y = if month <= 2 {
        year.checked_sub(1)?
    } else {
        year
    };
    // Neither can overflow: the divisor is positive.
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400); // [0, 399]
    // With the month and day in range, these stay small.
    let mp = (month + 9) % 12; // [0, 11], March is 0
    let doy = (153 * mp + 2) / 5 + day - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146_096]
    era.checked_mul(146_097)?.checked_add(doe)?.checked_sub(719_468)
}

/// The ledger's memory is bounded by the calls still waiting for a result
/// (`specs/Process-Memory-Bounds.md` § Other structures, PMB-AREQ1): it once
/// kept every call's whole input for the recorder's life, the content of
/// every file a `Write` wrote among them.
#[cfg(test)]
mod memory_tests {
    use super::*;

    const T0: u64 = 1_794_427_200_000;

    fn call(id: &str, name: &str, input: Value) -> Value {
        json!({
            "type": "assistant", "isSidechain": false,
            "message": {"role": "assistant", "content": [{
                "type": "tool_use", "id": id, "name": name, "input": input,
            }]},
        })
    }

    fn result(id: &str, tool_use_result: Value) -> Value {
        json!({
            "type": "user", "isSidechain": false,
            "message": {"role": "user", "content": [{
                "type": "tool_result", "tool_use_id": id, "content": "ok",
            }]},
            "toolUseResult": tool_use_result,
        })
    }

    /// The input bytes the ledger holds for the calls it remembers.
    fn held_input_bytes(ledger: &ClaudeTaskLedger) -> usize {
        ledger.calls.values().map(|(_, input)| input.to_string().len()).sum()
    }

    #[test]
    fn a_finished_call_leaves_nothing_and_a_waiting_one_only_what_its_result_reads() {
        let mut ledger = ClaudeTaskLedger::default();
        let content = "x".repeat(64 * 1024);
        for n in 0..200 {
            let id = format!("toolu_write_{n}");
            let input = json!({"file_path": format!("/w/{n}.rs"), "content": content});
            let _ = ledger.signals(&call(&id, "Write", input), false, T0 + n);
            let _ = ledger.signals(&result(&id, json!({"type": "create"})), false, T0 + n);
        }
        assert_eq!(
            ledger.calls.len(),
            0,
            "a call whose result was read is forgotten ({} input bytes held)",
            held_input_bytes(&ledger)
        );

        // A Monitor still waiting for its result keeps the command its
        // result names, and not the rest of its input.
        let input = json!({"command": "tail -f build.log", "description": "x".repeat(4096)});
        let _ = ledger.signals(&call("toolu_monitor", "Monitor", input), false, T0);
        assert_eq!(ledger.calls.len(), 1, "a waiting call is remembered");
        assert!(
            held_input_bytes(&ledger) < 256,
            "a waiting call keeps only the fields its result reads: {} bytes",
            held_input_bytes(&ledger)
        );

        // Its result, read after the agent process that called it ended,
        // still describes the watcher by its command.
        ledger.process_ended();
        let signals = ledger.signals(
            &result(
                "toolu_monitor",
                json!({"taskId": "task-1", "timeoutMs": 1000}),
            ),
            false,
            T0 + 1,
        );
        assert!(
            signals.iter().any(|signal| matches!(
                signal,
                Signal::WatcherStarted { command, .. } if command == "tail -f build.log"
            )),
            "{signals:?}"
        );
        assert_eq!(ledger.calls.len(), 0);
    }
}

/// The day count behind [`parse_rfc3339_ms`] at the ends of `i64`, which the
/// parser's own range checks keep it from ever being asked: it answers `None`
/// there rather than panicking (a debug build) or wrapping (a release build).
#[cfg(test)]
mod timestamp_tests {
    use super::*;

    #[test]
    fn days_from_civil_counts_days_from_the_epoch() {
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
        assert_eq!(days_from_civil(1969, 12, 31), Some(-1));
        assert_eq!(days_from_civil(2000, 2, 29), Some(11_016));
        assert_eq!(days_from_civil(2000, 3, 1), Some(11_017));
        assert_eq!(days_from_civil(2026, 11, 11), Some(20_768));
        assert_eq!(days_from_civil(9_999, 12, 31), Some(2_932_896));
    }

    #[test]
    fn days_from_civil_is_none_at_the_ends_of_i64() {
        for year in [i64::MAX, i64::MAX - 1, i64::MIN, i64::MIN + 1] {
            for (month, day) in [(1, 1), (2, 29), (3, 1), (12, 31)] {
                assert_eq!(
                    days_from_civil(year, month, day),
                    None,
                    "{year}-{month}-{day}"
                );
            }
        }
        for (month, day) in [
            (0, 1),
            (13, 1),
            (i64::MAX, 1),
            (i64::MIN, 1),
            (1, 0),
            (1, 32),
            (1, i64::MAX),
            (1, i64::MIN),
        ] {
            assert_eq!(
                days_from_civil(2026, month, day),
                None,
                "2026-{month}-{day}"
            );
        }
    }
}
