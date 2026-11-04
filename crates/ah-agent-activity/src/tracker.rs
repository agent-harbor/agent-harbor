// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live signals of a session, applied to its activity record
//! (Live-Upgrades.md § Generic signals and § The agent's own report).
//!
//! The runner feeds the tracker one [`Signal`] per observation: a tool call or
//! its result from the command relay, a background process from the keepers, a
//! park from the awaiting-input event, the screen. The tracker keeps the
//! [`ActivityRecord`] current and logs a discrepancy when an agent's own report
//! disagrees with what the generic signals show.

use crate::discrepancy::{ActivityDiscrepancy, reconcile_running};
use crate::record::{ActivityItem, ActivityRecord, Draft, Observed, Turn, Ui};

/// Why the agent waits, as the awaiting-input event says it (LU-M5). It is the
/// runner's own vocabulary, so this crate does not depend on the contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParkKind {
    /// The agent's turn finished and it is back at its prompt.
    TurnEnded,
    /// The agent is blocked on a question or permission prompt.
    QuestionPending,
    /// No kind was recorded. Never read as a turn end.
    Unknown,
}

/// One observation the runner made about the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    TurnStarted,
    Parked(ParkKind),
    /// A tool call the agent started, from its command relay.
    ToolStarted {
        id: String,
        command: String,
    },
    ToolFinished {
        id: String,
    },
    SubAgentStarted {
        id: String,
    },
    SubAgentFinished {
        id: String,
    },
    /// A background process the relay keeper or the process tree sees.
    BackgroundStarted {
        pid: u32,
        command: String,
        cwd: Option<String>,
    },
    BackgroundEnded {
        pid: u32,
    },
    /// The agent's own report says a background task it started has ended.
    BackgroundReportedEnded {
        pid: u32,
    },
    /// A long-lived observer the agent started (a Monitor, a `tail -f`).
    WatcherStarted {
        id: String,
        kind: String,
        command: String,
    },
    WatcherEnded {
        id: String,
    },
    /// What the screen shows now.
    Screen(Ui),
    QueuedInput {
        text: String,
    },
    QueuedInputTaken {
        text: String,
    },
}

/// Which classes the session's agent lets the runner observe (its live-upgrade
/// declaration). A class that is not observed can never be read as empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observability {
    pub tool_executions: bool,
    pub sub_agents: bool,
    pub watchers: bool,
    pub background: bool,
    pub schedules: bool,
    pub queued_input: bool,
}

impl Observability {
    /// No class is observed: the shape of an agent nothing is known about.
    pub fn none() -> Self {
        Self {
            tool_executions: false,
            sub_agents: false,
            watchers: false,
            background: false,
            schedules: false,
            queued_input: false,
        }
    }

    /// Every class is observed. The shape a fully instrumented agent has.
    pub fn all() -> Self {
        Self {
            tool_executions: true,
            sub_agents: true,
            watchers: true,
            background: true,
            schedules: true,
            queued_input: true,
        }
    }

    fn class(self, observed: bool) -> Observed {
        if observed {
            Observed::Known(Vec::new())
        } else {
            Observed::Unobservable
        }
    }
}

/// Applies the signals of one session to its activity record.
#[derive(Clone, Debug)]
pub struct ActivityTracker {
    record: ActivityRecord,
    discrepancies: Vec<ActivityDiscrepancy>,
}

impl ActivityTracker {
    /// A session nothing has been observed for yet. A class the agent observes starts
    /// known and empty; a class it does not observe stays unobservable, which blocks
    /// a checkpoint (OD-19 (c)). The turn and the screen are unknown until a signal
    /// reads them.
    pub fn new(observable: Observability) -> Self {
        let mut record = ActivityRecord::idle();
        record.turn = Turn::Unobservable;
        record.tool_executions = observable.class(observable.tool_executions);
        record.sub_agents = observable.class(observable.sub_agents);
        record.watchers = observable.class(observable.watchers);
        record.background = observable.class(observable.background);
        record.schedules = observable.class(observable.schedules);
        record.ui = Ui::Unknown;
        record.queued_input = observable.class(observable.queued_input);
        record.draft = Draft::Empty;
        Self {
            record,
            discrepancies: Vec::new(),
        }
    }

    /// The record as the signals have left it.
    pub fn record(&self) -> &ActivityRecord {
        &self.record
    }

    /// The discrepancies logged so far, in the order they were seen.
    pub fn discrepancies(&self) -> &[ActivityDiscrepancy] {
        &self.discrepancies
    }

    /// Returns the discrepancies logged since the last call, and forgets them, so
    /// each is written once.
    pub fn take_discrepancies(&mut self) -> Vec<ActivityDiscrepancy> {
        std::mem::take(&mut self.discrepancies)
    }

    /// Applies one observation.
    pub fn apply(&mut self, signal: Signal) {
        match signal {
            Signal::TurnStarted => self.record.turn = Turn::Running,
            Signal::Parked(park) => self.park(park),
            Signal::ToolStarted { id, command } => push(
                &mut self.record.tool_executions,
                item("relay", Some(id), Some(command), None),
            ),
            Signal::ToolFinished { id } => remove_id(&mut self.record.tool_executions, &id),
            Signal::SubAgentStarted { id } => push(
                &mut self.record.sub_agents,
                item("task", Some(id), None, None),
            ),
            Signal::SubAgentFinished { id } => remove_id(&mut self.record.sub_agents, &id),
            Signal::BackgroundStarted { pid, command, cwd } => push(
                &mut self.record.background,
                item("relay-keeper", Some(pid.to_string()), Some(command), cwd),
            ),
            Signal::BackgroundEnded { pid } => {
                remove_id(&mut self.record.background, &pid.to_string())
            }
            Signal::BackgroundReportedEnded { pid } => self.background_reported_ended(pid),
            Signal::WatcherStarted { id, kind, command } => {
                push(&mut self.record.watchers, watcher_item(id, kind, command))
            }
            Signal::WatcherEnded { id } => remove_id(&mut self.record.watchers, &id),
            Signal::Screen(ui) => self.record.ui = ui,
            Signal::QueuedInput { text } => push(
                &mut self.record.queued_input,
                ActivityItem {
                    source: "queued".into(),
                    text: Some(text),
                    ..Default::default()
                },
            ),
            Signal::QueuedInputTaken { text } => {
                remove_first_text(&mut self.record.queued_input, &text)
            }
        }
    }

    fn park(&mut self, park: ParkKind) {
        match park {
            ParkKind::TurnEnded => self.record.turn = Turn::Ended,
            // A question is a pending tool execution inside the turn, so the turn
            // has not ended. The screen shows the question (OD-19 (a)).
            ParkKind::QuestionPending => {
                self.record.turn = Turn::Running;
                self.record.ui = Ui::Question;
            }
            // Never read as a turn end (OD-19; LU-AREQ8 readings).
            ParkKind::Unknown => {}
        }
    }

    /// The agent says a background task ended. The keeper's own state is the
    /// generic signal: if the record still holds the process, the two disagree.
    /// The conservative answer is running, and the disagreement is logged.
    fn background_reported_ended(&mut self, pid: u32) {
        let id = pid.to_string();
        let generic_running = self
            .record
            .background
            .items()
            .iter()
            .any(|item| item.id.as_deref() == Some(id.as_str()));
        let (_running, discrepancy) = reconcile_running(
            "background",
            generic_running,
            false,
            &format!("the agent reported process {pid} ended while its keeper still runs"),
        );
        if let Some(discrepancy) = discrepancy {
            self.discrepancies.push(discrepancy);
        }
    }
}

impl Observed {
    /// The items a known class holds. An unobservable class holds none.
    pub fn items(&self) -> &[ActivityItem] {
        match self {
            Observed::Known(items) => items,
            Observed::Unobservable => &[],
        }
    }

    /// The items of a class the signals now observe: an unobservable class becomes
    /// an empty known one the first time a signal reads it.
    fn items_mut(&mut self) -> &mut Vec<ActivityItem> {
        if matches!(self, Observed::Unobservable) {
            *self = Observed::Known(Vec::new());
        }
        match self {
            Observed::Known(items) => items,
            Observed::Unobservable => unreachable!("set to known just above"),
        }
    }
}

fn item(
    source: &str,
    id: Option<String>,
    command: Option<String>,
    cwd: Option<String>,
) -> ActivityItem {
    ActivityItem {
        source: source.into(),
        id,
        command,
        cwd,
        ..Default::default()
    }
}

fn watcher_item(id: String, kind: String, command: String) -> ActivityItem {
    ActivityItem {
        source: "agent-child".into(),
        id: Some(id),
        agent_kind: Some(kind),
        command: Some(command),
        ..Default::default()
    }
}

fn push(field: &mut Observed, item: ActivityItem) {
    field.items_mut().push(item);
}

fn remove_id(field: &mut Observed, id: &str) {
    field.items_mut().retain(|item| item.id.as_deref() != Some(id));
}

fn remove_first_text(field: &mut Observed, text: &str) {
    let items = field.items_mut();
    if let Some(index) = items.iter().position(|item| item.text.as_deref() == Some(text)) {
        items.remove(index);
    }
}
