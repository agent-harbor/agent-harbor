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

use std::collections::HashMap;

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
    /// The turn ended because the provider no longer accepts the agent's
    /// login (`specs/Session-Activity-States.md` § An expired login). The
    /// turn has ended, and the session waits on the operator whatever else
    /// runs, until a new turn starts.
    LoginExpired,
    /// No kind was recorded. Never read as a turn end.
    Unknown,
}

/// One observation the runner made about the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    TurnStarted,
    /// The agent parked, at the tracker's clock. Prefer [`Signal::ParkedAt`]
    /// where the park's own time is known.
    Parked(ParkKind),
    /// The agent parked at `at_ms`: the `Stop` hook's arrival, or the time of
    /// the transcript line that ended the turn (an interrupt, an API error).
    /// Transcript evidence older than this does not restart the turn.
    ParkedAt {
        kind: ParkKind,
        at_ms: u64,
    },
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
    /// The input line as the screen shows it now, read with the declaration's
    /// `draft` method. It is the person's own text: the record keeps it for
    /// the runner's checkpoint and never serializes it (OD-4).
    Draft(Draft),
    QueuedInput {
        text: String,
    },
    QueuedInputTaken {
        text: String,
    },
    /// The agent took its newest queued item (Claude Code's queue `dequeue`,
    /// which names no item and follows the `enqueue` it takes;
    /// Session-Activity-States.md T9).
    QueuedInputTakenNewest,
    /// A background task the agent's transcript names by id (T2), with the
    /// time it started; its end is a [`Signal::TaskEnded`].
    BackgroundTaskStarted {
        id: String,
        command: String,
        now_ms: u64,
    },
    /// A watcher that ends by itself at `deadline_ms` at the latest (a
    /// non-persistent Monitor, T7). `None` for a persistent one.
    WatcherDeadline {
        id: String,
        deadline_ms: Option<u64>,
    },
    /// A scheduled wakeup or cron, pending until `at_ms` (T3).
    ScheduleAdded {
        id: String,
        kind: String,
        at_ms: u64,
    },
    /// A task named by id ended (a status notification or a stop, T4),
    /// whichever class holds it.
    TaskEnded {
        id: String,
    },
    /// The clock: sets the tracker's time, and expires deadlines, schedules
    /// and presumed ends (T3, T7, T8).
    Tick {
        now_ms: u64,
    },
    /// The agent's transcript shows it working at `at_ms` (a prompt it took,
    /// a queued item it took, its own output). It starts a turn only when it
    /// is newer than the last turn end: a line written before a `Stop` and
    /// read after it must not undo that `Stop` (Session-Activity-States.md
    /// § Turn starts).
    TurnEvidence {
        at_ms: u64,
    },
    /// The agent process exited: none of its tasks survives it (T6).
    AgentExited,
    /// The provider refused the agent's login at `at_ms`: a provider `401`
    /// the LLM proxy passed on to the agent
    /// (`specs/Session-Activity-States.md` § An expired login). A turn that
    /// ends after it, with no output of the agent's own in between (which
    /// would show its next request succeeded), ends on an expired login.
    LoginRejected {
        at_ms: u64,
    },
    /// The runner now observes these classes: each one that was unobservable
    /// becomes known and empty, and one already known keeps its items. A
    /// class named as not observed is left as it is. The recorder sends it
    /// for the task ledger's classes once its session watcher follows the
    /// agent's current main transcript and has read it to its end: until
    /// then they are unobservable, never empty (OD-19 (c);
    /// Session-Activity-States.md T0).
    ClassesObserved(Observability),
    /// The runner no longer observes these classes: each one named returns
    /// to unobservable, its items and their deadlines dropped, and no later
    /// signal makes it known again, `ClassesObserved` included, until the
    /// agent exits: none of its tasks survives it (T6), so `AgentExited`
    /// makes it known and empty, and a withdrawal after it changes nothing.
    /// The recorder
    /// sends it for the task ledger's classes when its session watcher stops
    /// following the agent's main transcript after following it (it failed
    /// closed): the ledger's last counts would otherwise be reported as if
    /// still read (Session-Activity-States.md T0).
    ClassesWithdrawn(Observability),
}

/// How long an item may stay queued after a turn end before it counts as
/// taken (T9): an agent that ends a turn with input queued starts the next
/// turn at once, so an item still queued after this was taken without a
/// record naming it.
pub const QUEUED_INPUT_TAKEN_AFTER_STOP_MS: u64 = 60_000;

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
    /// When each item that ends by itself ends, by id: watcher deadlines,
    /// schedules and presumed background ends.
    deadlines: HashMap<String, u64>,
    /// A presumed end for background work no signal sees end. `None`, the
    /// default, keeps it until it is seen to end or the agent exits (T8;
    /// Session-Activity-States.md NI-OD3, decided 2026-12-11: no bound).
    /// Only the replay sets one, to measure the proposal the operator rejected.
    background_bound_ms: Option<u64>,
    /// Whether the agent has started any turn since the tracker was created.
    had_turn: bool,
    /// How many queued items were added, to give each one an id.
    queued_count: u64,
    /// The tracker's clock, set by [`Signal::Tick`].
    now_ms: u64,
    /// When the turn last ended, by the tracker's clock.
    turn_ended_at_ms: Option<u64>,
    /// What the screen showed when the open question was drawn over it.
    ui_before_question: Option<Ui>,
    /// The agent process exited.
    exited: bool,
    /// The last turn ended on an expired login, and no turn started since.
    login_expired: bool,
    /// When the provider last refused the agent's login in the running
    /// turn, if the agent has written nothing of its own since.
    login_rejected_at_ms: Option<u64>,
    /// The classes [`Signal::ClassesWithdrawn`] has withdrawn: unobservable
    /// for good, whatever signal reads them later.
    withdrawn: Observability,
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
            deadlines: HashMap::new(),
            background_bound_ms: None,
            had_turn: false,
            queued_count: 0,
            now_ms: 0,
            turn_ended_at_ms: None,
            ui_before_question: None,
            exited: false,
            login_expired: false,
            login_rejected_at_ms: None,
            withdrawn: Observability::none(),
        }
    }

    /// Sets a presumed end for unobserved background work (`None`: none, the
    /// default). The shipped detector never sets one (NI-OD3).
    pub fn with_background_bound(mut self, bound_ms: Option<u64>) -> Self {
        self.background_bound_ms = bound_ms;
        self
    }

    /// Whether the agent has started a turn since the tracker was created.
    pub fn had_turn(&self) -> bool {
        self.had_turn
    }

    /// Whether the agent process has exited.
    pub fn exited(&self) -> bool {
        self.exited
    }

    /// Whether the last turn ended on an expired login and no turn has
    /// started since (`specs/Session-Activity-States.md` § An expired login).
    pub fn login_expired(&self) -> bool {
        self.login_expired
    }

    /// While a question parked the turn (`ParkKind::QuestionPending`), what
    /// the screen showed before the question was drawn over it: what it shows
    /// again once the question closes. `None` when no question is on the
    /// screen.
    pub fn ui_before_question(&self) -> Option<&Ui> {
        if self.record.ui == Ui::Question {
            self.ui_before_question.as_ref()
        } else {
            None
        }
    }

    /// The earliest instant an item ends by itself, if any.
    pub fn next_deadline(&self) -> Option<u64> {
        self.deadlines.values().copied().min()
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
        if self.reads_withdrawn(&signal) {
            return;
        }
        match signal {
            Signal::TurnStarted => {
                self.record.turn = Turn::Running;
                self.had_turn = true;
                self.login_expired = false;
                self.login_rejected_at_ms = None;
            }
            Signal::Parked(park) => self.park(park, self.now_ms),
            Signal::ParkedAt { kind, at_ms } => self.park(kind, at_ms),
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
                // The capture names the process (Live-Upgrades.md § The restart capture).
                ActivityItem {
                    pid: Some(pid),
                    ..item("relay-keeper", Some(pid.to_string()), Some(command), cwd)
                },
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
            Signal::Draft(draft) => self.record.draft = draft,
            Signal::QueuedInput { text } => {
                self.queued_count += 1;
                // Input queued while the turn has ended gets the T9 bound
                // from now, as input left queued at the turn end does.
                if self.record.turn == Turn::Ended {
                    self.deadlines.insert(
                        format!("queued-{}", self.queued_count),
                        self.now_ms.saturating_add(QUEUED_INPUT_TAKEN_AFTER_STOP_MS),
                    );
                }
                push(
                    &mut self.record.queued_input,
                    ActivityItem {
                        source: "queued".into(),
                        id: Some(format!("queued-{}", self.queued_count)),
                        text: Some(text),
                        ..Default::default()
                    },
                )
            }
            Signal::QueuedInputTaken { text } => {
                // Like `end_task`, a take never makes an unobservable queue known.
                if let Observed::Known(items) = &mut self.record.queued_input {
                    if let Some(index) =
                        items.iter().position(|item| item.text.as_deref() == Some(text.as_str()))
                    {
                        let taken = items.remove(index);
                        if let Some(id) = taken.id {
                            self.deadlines.remove(&id);
                        }
                    }
                }
            }
            Signal::QueuedInputTakenNewest => {
                // Like `end_task`, a take never makes an unobservable queue known.
                if let Observed::Known(items) = &mut self.record.queued_input {
                    if let Some(taken) = items.pop() {
                        if let Some(id) = taken.id {
                            self.deadlines.remove(&id);
                        }
                    }
                }
            }
            Signal::BackgroundTaskStarted {
                id,
                command,
                now_ms,
            } => {
                if let Some(bound) = self.background_bound_ms {
                    self.deadlines.insert(id.clone(), now_ms.saturating_add(bound));
                }
                push(
                    &mut self.record.background,
                    item("agent-report", Some(id), Some(command), None),
                );
            }
            Signal::WatcherDeadline { id, deadline_ms } => match deadline_ms {
                Some(at) => {
                    self.deadlines.insert(id, at);
                }
                None => {
                    self.deadlines.remove(&id);
                }
            },
            Signal::ScheduleAdded { id, kind, at_ms } => {
                self.deadlines.insert(id.clone(), at_ms);
                push(
                    &mut self.record.schedules,
                    ActivityItem {
                        source: "agent-report".into(),
                        id: Some(id),
                        schedule_kind: Some(kind),
                        ..Default::default()
                    },
                );
            }
            Signal::TaskEnded { id } => self.end_task(&id),
            Signal::TurnEvidence { at_ms } => {
                let newer = self.turn_ended_at_ms.is_none_or(|ended| at_ms > ended);
                if self.record.turn != Turn::Running && newer {
                    self.record.turn = Turn::Running;
                    self.had_turn = true;
                    self.login_expired = false;
                }
                // The agent wrote after the provider refused its login: its
                // next request was accepted, so the refusal did not end the turn.
                if self.login_rejected_at_ms.is_some_and(|rejected| at_ms > rejected) {
                    self.login_rejected_at_ms = None;
                }
            }
            Signal::LoginRejected { at_ms } => {
                self.login_rejected_at_ms =
                    Some(self.login_rejected_at_ms.map_or(at_ms, |seen| seen.max(at_ms)));
            }
            Signal::Tick { now_ms } => {
                self.now_ms = self.now_ms.max(now_ms);
                let expired: Vec<String> = self
                    .deadlines
                    .iter()
                    .filter(|(_, at)| **at <= now_ms)
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in expired {
                    self.end_task(&id);
                }
            }
            Signal::ClassesObserved(observed) => {
                let withdrawn = self.withdrawn;
                for (class, now_observed, gone) in [
                    (
                        &mut self.record.tool_executions,
                        observed.tool_executions,
                        withdrawn.tool_executions,
                    ),
                    (
                        &mut self.record.sub_agents,
                        observed.sub_agents,
                        withdrawn.sub_agents,
                    ),
                    (
                        &mut self.record.watchers,
                        observed.watchers,
                        withdrawn.watchers,
                    ),
                    (
                        &mut self.record.background,
                        observed.background,
                        withdrawn.background,
                    ),
                    (
                        &mut self.record.schedules,
                        observed.schedules,
                        withdrawn.schedules,
                    ),
                    (
                        &mut self.record.queued_input,
                        observed.queued_input,
                        withdrawn.queued_input,
                    ),
                ] {
                    if now_observed && !gone {
                        class.items_mut();
                    }
                }
            }
            Signal::ClassesWithdrawn(named) => self.withdraw(named),
            Signal::AgentExited => {
                self.exited = true;
                self.deadlines.clear();
                // None of the exited agent's tasks survives it (T6), so a
                // class withdrawn because the transcript is no longer read
                // is known again, and empty: nothing is left to miss.
                let withdrawn = std::mem::replace(&mut self.withdrawn, Observability::none());
                for (class, gone) in [
                    (&mut self.record.tool_executions, withdrawn.tool_executions),
                    (&mut self.record.sub_agents, withdrawn.sub_agents),
                    (&mut self.record.watchers, withdrawn.watchers),
                    (&mut self.record.background, withdrawn.background),
                    (&mut self.record.schedules, withdrawn.schedules),
                    (&mut self.record.queued_input, withdrawn.queued_input),
                ] {
                    if gone {
                        *class = Observed::Known(Vec::new());
                    }
                }
                for class in [
                    &mut self.record.tool_executions,
                    &mut self.record.sub_agents,
                    &mut self.record.watchers,
                    &mut self.record.background,
                    &mut self.record.schedules,
                    &mut self.record.queued_input,
                ] {
                    if let Observed::Known(items) = class {
                        items.clear();
                    }
                }
            }
        }
    }

    /// Whether `signal` reads only a class [`Signal::ClassesWithdrawn`] has
    /// withdrawn: it is dropped, since applying it would make the class
    /// known again (a class becomes known with the first signal that reads
    /// it). The signals that end a task in any class (`TaskEnded`, the
    /// clock) never make a class known and are applied.
    fn reads_withdrawn(&self, signal: &Signal) -> bool {
        let gone = self.withdrawn;
        match signal {
            Signal::ToolStarted { .. } | Signal::ToolFinished { .. } => gone.tool_executions,
            Signal::SubAgentStarted { .. } | Signal::SubAgentFinished { .. } => gone.sub_agents,
            Signal::BackgroundStarted { .. }
            | Signal::BackgroundEnded { .. }
            | Signal::BackgroundReportedEnded { .. }
            | Signal::BackgroundTaskStarted { .. } => gone.background,
            Signal::WatcherStarted { .. }
            | Signal::WatcherEnded { .. }
            | Signal::WatcherDeadline { .. } => gone.watchers,
            Signal::ScheduleAdded { .. } => gone.schedules,
            Signal::QueuedInput { .. }
            | Signal::QueuedInputTaken { .. }
            | Signal::QueuedInputTakenNewest => gone.queued_input,
            _ => false,
        }
    }

    /// Returns each class `named` to unobservable for good
    /// ([`Signal::ClassesWithdrawn`]): its items are dropped with the
    /// deadlines that would have ended them.
    fn withdraw(&mut self, named: Observability) {
        // After the agent exited its tasks are all ended (T6): what the
        // transcript would still have said cannot change that.
        if self.exited {
            return;
        }
        let withdrawn = &mut self.withdrawn;
        let mut dropped = Vec::new();
        for (class, now_withdrawn, gone) in [
            (
                &mut self.record.tool_executions,
                named.tool_executions,
                &mut withdrawn.tool_executions,
            ),
            (
                &mut self.record.sub_agents,
                named.sub_agents,
                &mut withdrawn.sub_agents,
            ),
            (
                &mut self.record.watchers,
                named.watchers,
                &mut withdrawn.watchers,
            ),
            (
                &mut self.record.background,
                named.background,
                &mut withdrawn.background,
            ),
            (
                &mut self.record.schedules,
                named.schedules,
                &mut withdrawn.schedules,
            ),
            (
                &mut self.record.queued_input,
                named.queued_input,
                &mut withdrawn.queued_input,
            ),
        ] {
            if now_withdrawn {
                dropped.extend(class.items().iter().filter_map(|item| item.id.clone()));
                *class = Observed::Unobservable;
                *gone = true;
            }
        }
        for id in dropped {
            self.deadlines.remove(&id);
        }
    }

    /// Ends the task `id` in whichever class holds it. Classes are searched
    /// without making an unobservable one known.
    fn end_task(&mut self, id: &str) {
        self.deadlines.remove(id);
        for class in [
            &mut self.record.sub_agents,
            &mut self.record.background,
            &mut self.record.watchers,
            &mut self.record.schedules,
            &mut self.record.queued_input,
        ] {
            if let Observed::Known(items) = class {
                items.retain(|item| item.id.as_deref() != Some(id));
            }
        }
    }

    fn park(&mut self, park: ParkKind, at_ms: u64) {
        match park {
            ParkKind::TurnEnded | ParkKind::LoginExpired => {
                // A turn ends on an expired login when the agent says so, or
                // when the provider refused its login in this turn and the
                // agent wrote nothing of its own after that.
                let rejected =
                    self.login_rejected_at_ms.take().is_some_and(|rejected| rejected <= at_ms);
                if park == ParkKind::LoginExpired || rejected {
                    self.login_expired = true;
                }
                self.record.turn = Turn::Ended;
                self.turn_ended_at_ms = Some(at_ms);
                // Input still queued at a turn end is taken by the next turn
                // at once; give each item the T9 bound in case no record of
                // its take arrives.
                for item in self.record.queued_input.items() {
                    if let Some(id) = &item.id {
                        self.deadlines
                            .entry(id.clone())
                            .or_insert(at_ms.saturating_add(QUEUED_INPUT_TAKEN_AFTER_STOP_MS));
                    }
                }
            }
            // A question is a pending tool execution inside the turn, so the turn
            // has not ended. The screen shows the question (OD-19 (a)).
            ParkKind::QuestionPending => {
                self.record.turn = Turn::Running;
                if self.record.ui != Ui::Question {
                    self.ui_before_question = Some(self.record.ui.clone());
                }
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
