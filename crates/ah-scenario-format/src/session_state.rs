// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-state scenarios (`specs/Scenario-Format.md` § Session-state
//! scenarios; `specs/Session-Activity-States.md` § Scenario Files).
//!
//! A session-state scenario is a list of things an agent does (fire a hook,
//! append a line to its main or a sub-agent transcript, show a question,
//! exit) or the clock advancing. Every step states the session state Agent
//! Harbor must report after it, so a test can check the detector at every
//! point in time, not only at the end (NI-AREQ2).
//!
//! [`ClaudeTranscript`] renders the transcript steps as the JSON lines Claude
//! Code 2.1.312 writes (shapes measured on recorded sessions,
//! Session-Activity-States.md § Signals), so the detector-level test and the
//! stand-in `claude` of the end-to-end test feed the same lines to the same
//! parser.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Result, ScenarioError};

/// One session-state scenario file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionStateScenario {
    pub name: String,
    /// The agent whose signals the steps use. Only `claude-code` today.
    pub agent: String,
    #[serde(default)]
    pub description: Option<String>,
    pub steps: Vec<SessionStateStep>,
}

/// One step: exactly one action, and the state expected after it. (Serde
/// cannot deny unknown fields beside a flattened enum, so a misspelt action
/// fails as "no variant" instead.)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStateStep {
    #[serde(flatten)]
    pub action: StepAction,
    pub expect: Expectation,
}

/// What happens in a step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepAction {
    /// The agent runs one of its hooks.
    Hook(HookEvent),
    /// The agent appends to a transcript.
    Transcript(TranscriptStep),
    /// The screen changes (a question opens, or the idle prompt returns).
    Screen(ScreenState),
    /// The clock advances, e.g. `"31m"`, `"2h"`, `"5s"`.
    Advance(String),
    /// The agent process exits.
    AgentExit(AgentExit),
}

/// A Claude Code hook event the stand-in fires.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HookEvent {
    UserPromptSubmit,
    Stop,
    SubagentStop,
    Notification,
}

/// The screen states a scenario can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenState {
    IdlePrompt,
    Question,
    Permission,
}

/// `agentExit: {}`; a struct so the YAML reads as a mapping.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentExit {}

/// One transcript action, written to the main transcript or, with `in`, to
/// the transcript of the sub-agent with that id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptStep {
    /// The sub-agent whose transcript receives the line; the main one when absent.
    #[serde(default, rename = "in")]
    pub in_agent: Option<String>,
    /// How long before the step the line was written (`"1s"`): the runner
    /// reads it only now, as when a line written before a `Stop` hook is read
    /// after it.
    #[serde(default)]
    pub written_before: Option<String>,
    #[serde(flatten)]
    pub entry: TranscriptEntry,
}

/// The transcript entries the task ledger reads (Session-Activity-States.md
/// § The task ledger, T1 to T4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TranscriptEntry {
    /// A user prompt starting a turn; `origin` is `human`, `task-notification`,
    /// `peer`, `coordinator` or `auto-continuation`.
    UserPrompt { origin: String },
    /// A meta prompt Claude Code injects with no origin, e.g. the `Stop hook
    /// feedback: ...` line that continues a turn after its `Stop`.
    MetaPrompt { text: String },
    /// Claude Code's record of a local command (`/exit`, `/model`): not a turn.
    LocalCommand { name: String },
    /// The operator interrupted the turn (`[Request interrupted by user]`).
    Interrupt {},
    /// A SendMessage to a finished sub-agent, which runs it again (T1).
    SendMessageResumed {
        #[serde(rename = "agentId")]
        agent_id: String,
    },
    /// A scheduled wakeup fires (`system` `scheduled_task_fire`, T3).
    WakeupFires {},
    /// A compaction's summary (`isCompactSummary`): not a prompt.
    CompactSummary {},
    /// Claude Code's `<synthetic>` message in place of the model's answer (an
    /// API error such as a rate limit): the turn ends, and no `Stop` follows.
    ApiError {},
    /// Claude Code's `system` `turn_duration` line, written when a turn is
    /// over (after its `Stop` hooks ran, or after the `Stop` hook block cap
    /// overrode a blocking hook, when no further `Stop` follows).
    TurnDuration {},
    /// The result of a pending tool call, recording that the operator
    /// interrupted it.
    ToolResultInterrupted {
        #[serde(rename = "toolUseId")]
        tool_use_id: String,
    },
    /// A background sub-agent launched by the Agent tool (T1).
    AsyncAgentLaunched {
        #[serde(rename = "agentId")]
        agent_id: String,
        description: String,
    },
    /// A foreground tool call (a sub-agent run in the foreground, a command):
    /// the agent waits on it until its result.
    ToolCall {
        #[serde(rename = "toolUseId")]
        tool_use_id: String,
        name: String,
    },
    /// The result of a foreground tool call.
    ToolResult {
        #[serde(rename = "toolUseId")]
        tool_use_id: String,
    },
    /// A background command, explicit or auto-backgrounded (T2).
    BackgroundCommand {
        #[serde(rename = "taskId")]
        task_id: String,
        command: String,
        #[serde(default)]
        auto: bool,
    },
    /// A Monitor watcher (T2, T7).
    Monitor {
        #[serde(rename = "taskId")]
        task_id: String,
        #[serde(rename = "timeoutMs")]
        timeout_ms: u64,
        #[serde(default)]
        persistent: bool,
    },
    /// A ScheduleWakeup, firing `inSeconds` after the step (T3). With
    /// `stopped`, it ends the wakeup loop and cancels the pending wakeups.
    ScheduleWakeup {
        #[serde(rename = "inSeconds")]
        in_seconds: u64,
        #[serde(default)]
        stopped: bool,
    },
    /// A `<task-notification>`; without `status` it is a Monitor event (T4).
    TaskNotification {
        #[serde(rename = "taskId")]
        task_id: String,
        #[serde(default)]
        status: Option<String>,
    },
    /// A TaskStop call ending a task (T4).
    TaskStop {
        #[serde(rename = "taskId")]
        task_id: String,
    },
    /// The agent takes the oldest queued item (a notification or a queued
    /// prompt): `dequeue`, or `remove` with a reason, which carries the
    /// item's content as Claude Code's does (T9).
    Dequeue {
        #[serde(default)]
        reason: Option<String>,
    },
    /// The agent's final text of a turn (no tool call).
    AssistantText { text: String },
}

/// The state expected after a step. `state` is required; the counts are
/// checked when given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Expectation {
    pub state: ExpectedState,
    #[serde(default)]
    pub needs_input: Option<bool>,
    #[serde(default)]
    pub checkpoint: Option<bool>,
    #[serde(default)]
    pub sub_agents: Option<usize>,
    #[serde(default)]
    pub tool_executions: Option<usize>,
    #[serde(default)]
    pub background: Option<usize>,
    #[serde(default)]
    pub watchers: Option<usize>,
    #[serde(default)]
    pub schedules: Option<usize>,
    #[serde(default)]
    pub queued_input: Option<usize>,
}

/// The session states of Session-Activity-States.md § States.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedState {
    Idle,
    Working,
    WaitingOnBackground,
    WaitingOnOperator,
    Ended,
}

impl ExpectedState {
    /// The `needs input` value the state implies.
    pub fn needs_input(self) -> bool {
        matches!(self, ExpectedState::WaitingOnOperator)
    }
}

impl SessionStateScenario {
    /// Parses and validates one scenario.
    pub fn from_yaml(text: &str) -> Result<Self> {
        let scenario: Self = serde_yaml::from_str(text)?;
        scenario.validate()?;
        Ok(scenario)
    }

    /// Reads and validates one scenario file.
    pub fn from_file(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Self::from_yaml(&text)
            .map_err(|error| ScenarioError::Validation(format!("{}: {error}", path.display())))
    }

    /// Every `*.yaml` scenario in `dir`, sorted by file name.
    pub fn load_dir(dir: &Path) -> Result<Vec<(String, Self)>> {
        let mut paths: Vec<_> = std::fs::read_dir(dir)?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "yaml"))
            .collect();
        paths.sort();
        paths
            .into_iter()
            .map(|path| {
                let stem = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Self::from_file(&path).map(|scenario| (stem, scenario))
            })
            .collect()
    }

    /// Rejects what the type system does not: an unknown agent, a needs-input
    /// expectation that contradicts the state, a duration that does not parse.
    fn validate(&self) -> Result<()> {
        if self.agent != "claude-code" {
            return Err(ScenarioError::Validation(format!(
                "scenario {}: agent `{}` has no session-state signals yet (only claude-code)",
                self.name, self.agent
            )));
        }
        if self.steps.is_empty() {
            return Err(ScenarioError::Validation(format!(
                "scenario {} has no steps",
                self.name
            )));
        }
        for (index, step) in self.steps.iter().enumerate() {
            if let Some(needs_input) = step
                .expect
                .needs_input
                .filter(|needs_input| *needs_input != step.expect.state.needs_input())
            {
                return Err(ScenarioError::Validation(format!(
                    "scenario {} step {}: needsInput {needs_input} contradicts state {:?}",
                    self.name,
                    index + 1,
                    step.expect.state
                )));
            }
            let duration = match &step.action {
                StepAction::Advance(duration) => Some(duration),
                StepAction::Transcript(TranscriptStep {
                    written_before: Some(duration),
                    ..
                }) => Some(duration),
                _ => None,
            };
            if let Some(duration) = duration {
                parse_duration_ms(duration).ok_or_else(|| {
                    ScenarioError::Validation(format!(
                        "scenario {} step {}: `{duration}` is not a duration like 5s, 31m or 2h",
                        self.name,
                        index + 1
                    ))
                })?;
            }
        }
        Ok(())
    }
}

/// Parses `5s`, `31m`, `2h` or a bare number of milliseconds.
pub fn parse_duration_ms(text: &str) -> Option<u64> {
    let text = text.trim();
    let (number, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((index, _)) => text.split_at(index),
        None => (text, "ms"),
    };
    let value: u64 = number.parse().ok()?;
    let factor = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    value.checked_mul(factor)
}

/// Renders transcript steps as Claude Code transcript lines.
///
/// The shapes are those Claude Code 2.1.312 writes (Session-Activity-States.md
/// § Signals): a launch is a `user` entry whose `toolUseResult` carries the
/// task's id; an end is a `queue-operation` `enqueue` in the main transcript,
/// or an `attachment` of type `queued_command` in a sub-agent's.
#[derive(Clone, Debug, Default)]
pub struct ClaudeTranscript {
    next_tool_use: u64,
    /// The contents enqueued and not yet taken, oldest first, so a `remove`
    /// carries the content of the item it takes.
    queue: std::collections::VecDeque<String>,
}

impl ClaudeTranscript {
    /// The JSON lines `entry` appends at `now_ms` (epoch milliseconds), in the
    /// transcript of `in_agent` (the main one when `None`).
    pub fn lines(
        &mut self,
        entry: &TranscriptEntry,
        in_agent: Option<&str>,
        now_ms: u64,
    ) -> Vec<Value> {
        let timestamp = iso8601(now_ms);
        let sidechain = in_agent.is_some();
        match entry {
            // Claude Code writes the operator's prompts and task notifications
            // as plain prompts, and peer, coordinator and auto-continuation
            // messages as meta prompts that still carry their origin.
            TranscriptEntry::UserPrompt { origin } => vec![json!({
                "type": "user", "isSidechain": sidechain, "timestamp": timestamp,
                "isMeta": !matches!(origin.as_str(), "human" | "task-notification"),
                "origin": { "kind": origin },
                "message": { "role": "user", "content": "scenario prompt" },
            })],
            TranscriptEntry::MetaPrompt { text } => vec![json!({
                "type": "user", "isSidechain": sidechain, "timestamp": timestamp, "isMeta": true,
                "message": { "role": "user", "content": [ { "type": "text", "text": text } ] },
            })],
            TranscriptEntry::LocalCommand { name } => vec![
                json!({
                    "type": "user", "isSidechain": sidechain, "timestamp": timestamp,
                    "message": { "role": "user", "content": format!(
                        "<command-name>/{name}</command-name>\n<command-message>{name}</command-message>\n<command-args></command-args>"
                    ) },
                }),
                json!({
                    "type": "user", "isSidechain": sidechain, "timestamp": timestamp,
                    "message": { "role": "user", "content": "<local-command-stdout>done</local-command-stdout>" },
                }),
            ],
            TranscriptEntry::Interrupt {} => vec![json!({
                "type": "user", "isSidechain": sidechain, "timestamp": timestamp,
                "message": { "role": "user", "content": [
                    { "type": "text", "text": "[Request interrupted by user]" }
                ]},
            })],
            TranscriptEntry::SendMessageResumed { agent_id } => self.tool_round_trip(
                "SendMessage",
                json!({ "to": agent_id, "message": "continue" }),
                json!({ "success": true, "message": "delivered", "resumedAgentId": agent_id, "revivedAgentId": agent_id }),
                sidechain,
                &timestamp,
            ),
            TranscriptEntry::CompactSummary {} => vec![json!({
                "type": "user", "isSidechain": sidechain, "timestamp": timestamp,
                "isCompactSummary": true, "isVisibleInTranscriptOnly": true,
                "message": { "role": "user", "content": "This session is being continued from a previous conversation." },
            })],
            TranscriptEntry::ApiError {} => vec![json!({
                "type": "assistant", "isSidechain": sidechain, "timestamp": timestamp,
                "isApiErrorMessage": true,
                "message": { "role": "assistant", "model": "<synthetic>", "stop_reason": "stop_sequence", "content": [
                    { "type": "text", "text": "API Error: rate limit reached" }
                ]},
            })],
            TranscriptEntry::TurnDuration {} => vec![json!({
                "type": "system", "subtype": "turn_duration", "isSidechain": sidechain,
                "isMeta": false, "timestamp": timestamp, "durationMs": 2203, "messageCount": 5,
            })],
            TranscriptEntry::ToolResultInterrupted { tool_use_id } => vec![json!({
                "type": "user", "isSidechain": sidechain, "timestamp": timestamp,
                "message": { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": tool_use_id, "is_error": true,
                      "content": "[Request interrupted by user for tool use]" }
                ]},
            })],
            TranscriptEntry::WakeupFires {} => vec![
                json!({
                    "type": "system", "subtype": "scheduled_task_fire", "isSidechain": sidechain,
                    "isMeta": false, "timestamp": timestamp, "taskId": "wakeup", "content": "wakeup",
                }),
                json!({
                    "type": "user", "isSidechain": sidechain, "timestamp": timestamp, "isMeta": true,
                    "message": { "role": "user", "content": "scheduled prompt" },
                }),
            ],
            TranscriptEntry::AsyncAgentLaunched {
                agent_id,
                description,
            } => self.tool_round_trip(
                "Agent",
                json!({ "description": description, "prompt": "scenario", "run_in_background": true }),
                json!({ "isAsync": true, "status": "async_launched", "agentId": agent_id, "description": description }),
                sidechain,
                &timestamp,
            ),
            TranscriptEntry::ToolCall { tool_use_id, name } => vec![json!({
                "type": "assistant", "isSidechain": sidechain, "timestamp": timestamp,
                "message": { "role": "assistant", "stop_reason": "tool_use", "content": [
                    { "type": "tool_use", "id": tool_use_id, "name": name, "input": {} }
                ]},
            })],
            TranscriptEntry::ToolResult { tool_use_id } => vec![json!({
                "type": "user", "isSidechain": sidechain, "timestamp": timestamp,
                "message": { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": tool_use_id, "content": "done" }
                ]},
                "toolUseResult": { "stdout": "done", "stderr": "", "interrupted": false },
            })],
            TranscriptEntry::BackgroundCommand {
                task_id,
                command,
                auto,
            } => self.tool_round_trip(
                "Bash",
                if *auto {
                    json!({ "command": command })
                } else {
                    json!({ "command": command, "run_in_background": true })
                },
                json!({ "stdout": "", "stderr": "", "interrupted": false, "backgroundTaskId": task_id }),
                sidechain,
                &timestamp,
            ),
            TranscriptEntry::Monitor {
                task_id,
                timeout_ms,
                persistent,
            } => self.tool_round_trip(
                "Monitor",
                json!({ "command": "scenario watch", "timeout_ms": timeout_ms, "persistent": persistent }),
                json!({ "taskId": task_id, "timeoutMs": timeout_ms, "persistent": persistent }),
                sidechain,
                &timestamp,
            ),
            TranscriptEntry::ScheduleWakeup {
                in_seconds,
                stopped,
            } => self.tool_round_trip(
                "ScheduleWakeup",
                json!({ "delaySeconds": in_seconds }),
                if *stopped {
                    json!({ "scheduledFor": now_ms + in_seconds * 1_000, "clampedDelaySeconds": in_seconds, "wasClamped": false, "stopped": true, "cancelledWakeups": 1 })
                } else {
                    json!({ "scheduledFor": now_ms + in_seconds * 1_000, "clampedDelaySeconds": in_seconds, "wasClamped": false })
                },
                sidechain,
                &timestamp,
            ),
            TranscriptEntry::TaskNotification { task_id, status } => {
                let mut body = format!(
                    "<task-notification>\n<task-id>{task_id}</task-id>\n<tool-use-id>toolu_scenario</tool-use-id>\n"
                );
                match status {
                    Some(status) => body.push_str(&format!(
                        "<status>{status}</status>\n<summary>Task finished</summary>\n"
                    )),
                    None => body.push_str("<summary>Monitor event</summary>\n<event>line</event>\n"),
                }
                body.push_str("</task-notification>");
                if !sidechain {
                    self.queue.push_back(body.clone());
                }
                if sidechain {
                    vec![json!({
                        "type": "attachment", "isSidechain": true, "timestamp": timestamp,
                        "attachment": { "type": "queued_command", "prompt": body },
                    })]
                } else {
                    vec![json!({
                        "type": "queue-operation", "operation": "enqueue",
                        "timestamp": timestamp, "content": body,
                    })]
                }
            }
            TranscriptEntry::TaskStop { task_id } => self.tool_round_trip(
                "TaskStop",
                json!({ "task_id": task_id }),
                json!({ "message": "stopped" }),
                sidechain,
                &timestamp,
            ),
            TranscriptEntry::Dequeue { reason } => vec![match reason {
                Some(reason) => json!({
                    "type": "queue-operation", "operation": "remove", "reason": reason,
                    "timestamp": timestamp,
                    "content": self.queue.pop_front().unwrap_or_default(),
                }),
                None => {
                    // A dequeue takes the item enqueued just before it.
                    self.queue.pop_back();
                    json!({
                        "type": "queue-operation", "operation": "dequeue", "timestamp": timestamp,
                    })
                }
            }],
            TranscriptEntry::AssistantText { text } => vec![json!({
                "type": "assistant", "isSidechain": sidechain, "timestamp": timestamp,
                "message": { "role": "assistant", "stop_reason": "end_turn", "content": [
                    { "type": "text", "text": text }
                ]},
            })],
        }
    }

    /// A tool call and its result, as two lines.
    fn tool_round_trip(
        &mut self,
        name: &str,
        input: Value,
        result: Value,
        sidechain: bool,
        timestamp: &str,
    ) -> Vec<Value> {
        self.next_tool_use += 1;
        let id = format!("toolu_scenario_{}", self.next_tool_use);
        vec![
            json!({
                "type": "assistant", "isSidechain": sidechain, "timestamp": timestamp,
                "message": { "role": "assistant", "stop_reason": "tool_use", "content": [
                    { "type": "tool_use", "id": id, "name": name, "input": input }
                ]},
            }),
            json!({
                "type": "user", "isSidechain": sidechain, "timestamp": timestamp,
                "message": { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": id, "content": "ok" }
                ]},
                "toolUseResult": result,
            }),
        ]
    }
}

/// Epoch milliseconds as the RFC 3339 UTC timestamp Claude Code writes
/// (`2026-11-05T10:00:00.000Z`), computed without a date library: the civil
/// date from days since the epoch (H. Hinnant's `civil_from_days`,
/// <https://howardhinnant.github.io/date_algorithms.html#civil_from_days>).
pub fn iso8601(epoch_ms: u64) -> String {
    let millis = epoch_ms % 1_000;
    let secs = epoch_ms / 1_000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (hour, minute, second) = (rem / 3_600, rem % 3_600 / 60, rem % 60);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}
