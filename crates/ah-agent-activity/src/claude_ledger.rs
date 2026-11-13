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

use serde_json::Value;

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

/// Interprets Claude Code transcript lines as activity signals.
#[derive(Clone, Debug, Default)]
pub struct ClaudeTaskLedger {
    /// Tool name and input of each tool call, by `tool_use` id, so its result
    /// can be read (a Monitor's result carries no tool name).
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
                out.push(Signal::ParkedAt {
                    kind: ParkKind::TurnEnded,
                    at_ms,
                });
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
            let input = block.get("input").cloned().unwrap_or(Value::Null);
            self.calls.insert(id.to_owned(), (name.to_owned(), input));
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
            let (name, input) = self
                .calls
                .get(tool_use_id)
                .cloned()
                .unwrap_or_else(|| (String::new(), Value::Null));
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
    fn system(&mut self, line: &Value, at_ms: u64, out: &mut Vec<Signal>) {
        if line.get("subtype").and_then(Value::as_str) != Some("scheduled_task_fire") {
            return;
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

/// Epoch milliseconds of an RFC 3339 UTC timestamp as Claude Code writes it
/// (`2026-11-05T10:00:00.123Z`; fraction optional, `Z` or `+00:00`). The
/// civil date is converted with H. Hinnant's `days_from_civil`
/// (<https://howardhinnant.github.io/date_algorithms.html#days_from_civil>).
/// Any other offset or shape is rejected rather than misread.
pub fn parse_rfc3339_ms(text: &str) -> Option<u64> {
    let (date, time) = text.split_once('T')?;
    let time = time.strip_suffix('Z').or_else(|| time.strip_suffix("+00:00"))?;
    let mut date_parts = date.splitn(3, '-').map(str::parse::<i64>);
    let (year, month, day) = (
        date_parts.next()?.ok()?,
        date_parts.next()?.ok()?,
        date_parts.next()?.ok()?,
    );
    let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
    let mut clock_parts = clock.splitn(3, ':').map(str::parse::<u64>);
    let (hour, minute, second) = (
        clock_parts.next()?.ok()?,
        clock_parts.next()?.ok()?,
        clock_parts.next()?.ok()?,
    );
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let millis = if fraction.is_empty() {
        0
    } else {
        let digits: String = fraction.chars().take(3).collect();
        if !digits.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        format!("{digits:0<3}").parse::<u64>().ok()?
    };
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = u64::try_from(era * 146_097 + doe - 719_468).ok()?;
    Some(((days * 86_400 + hour * 3_600 + minute * 60 + second) * 1_000) + millis)
}
