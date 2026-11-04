// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The activity record (Live-Upgrades.md § The activity model).

use serde::{Deserialize, Serialize};

/// One item of an activity class: a tool call, a sub-agent, a watcher, a
/// background command, a schedule or a queued prompt. Only the fields the
/// source knows are set; the rest are left out of the serialized capture.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityItem {
    /// Where the item was observed (`relay-keeper`, `agent-child`,
    /// `agent-report`, `queued`, ...).
    pub source: String,
    /// The id the source gave the item (a tool call, a sub-agent, a process), so a
    /// later signal can end it. Not part of the capture.
    #[serde(skip)]
    pub id: Option<String>,
    /// The agent's own name for a watcher (for example `Monitor`).
    #[serde(rename = "agent_kind", skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    /// A schedule's kind (`wakeup`, `cron`).
    #[serde(rename = "kind", skip_serializing_if = "Option::is_none")]
    pub schedule_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started: Option<String>,
    /// When a schedule fires.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// The text of a queued prompt or a schedule's prompt.
    #[serde(rename = "prompt", skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// One activity class. `Unobservable` means no source the agent's version
/// exposes can read it. That is not the same as empty: an unobservable field
/// counts as not empty for the checkpoint (OD-19 (c)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Observed {
    Known(Vec<ActivityItem>),
    Unobservable,
}

/// Whether the agent is in a turn (its last response has not yet asked for
/// nothing more and returned it to its prompt).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Turn {
    Running,
    Ended,
    /// No signal can tell for this agent and version.
    Unobservable,
}

/// What the screen shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ui {
    /// The agent's idle input prompt.
    IdlePrompt,
    /// A menu over the idle prompt (a rate-limit or model menu), with its
    /// title. A menu means the turn has not ended (OD-19 (a)).
    Menu(String),
    /// A question the agent is blocked on (a pending tool execution).
    Question,
    /// A permission prompt the agent is blocked on (a pending tool execution).
    Permission,
    /// Another dialog, with its title (trust, bypass-permissions, ...).
    Dialog(String),
    /// The screen cannot be read as any of the above.
    Unknown,
}

/// The half-typed input line. It is the person's own text: it is kept in its
/// own 0600 file and never enters the capture (Live-Upgrades.md § Safe
/// checkpoint, Privacy).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Draft {
    #[default]
    Empty,
    Text(String),
    /// Taller than the input region or collapsed into a paste placeholder:
    /// not readable whole (OD-4).
    Unreadable,
}

/// What the agent is doing now. The runner keeps one per session and updates
/// it on every change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityRecord {
    pub turn: Turn,
    /// Tool calls the agent started and is waiting on, from its command relay.
    pub tool_executions: Observed,
    /// Sub-agents or parallel model streams the agent is running.
    pub sub_agents: Observed,
    /// Long-lived observers the agent started (monitors, `tail -f`, ...).
    pub watchers: Observed,
    /// Background shells and their commands, detached processes, servers.
    pub background: Observed,
    /// Scheduled wakeups and crons the agent registered.
    pub schedules: Observed,
    pub ui: Ui,
    /// Prompts queued but not yet taken by the agent.
    pub queued_input: Observed,
    /// Never serialized: the draft is the person's own text (OD-4).
    #[serde(skip)]
    pub draft: Draft,
}

impl ActivityRecord {
    /// A record of an agent that has finished its turn, sits at its idle
    /// prompt and runs nothing: the state a safe checkpoint starts from.
    pub fn idle() -> Self {
        Self {
            turn: Turn::Ended,
            tool_executions: Observed::Known(Vec::new()),
            sub_agents: Observed::Known(Vec::new()),
            watchers: Observed::Known(Vec::new()),
            background: Observed::Known(Vec::new()),
            schedules: Observed::Known(Vec::new()),
            ui: Ui::IdlePrompt,
            queued_input: Observed::Known(Vec::new()),
            draft: Draft::Empty,
        }
    }
}
