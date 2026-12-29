// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's inbox (`specs/Inbox-Prioritization.md` § "Inbox Items",
//! § "Next-Item Selector"): which sessions wait for the operator, since when
//! and on what, ordered by [`ah_inbox::rank`] and served as
//! `GET /api/v1/inbox`.
//!
//! What a session waits on is a fold over its timeline ([`WaitFold`]): the
//! agent parks for the user (`session_awaiting_input`, its refinement
//! `session_awaiting_input_kind`, an `agent_question`, a `login_required`)
//! and is released by a resume, a published `session.activity.state` other
//! than `waiting_on_operator` and `ended`, or a final status that ends the
//! wait ([`status_ends_wait`]). A published `ended` is one execution's exit,
//! not the session's end: it releases no wait, and the final status that
//! follows it decides. Neither a deliberate stop (`stopped`) nor a lost
//! execution (`interrupted`) ends a wait of either kind
//! (`specs/Session-Activity-States.md` § A stop or a lost execution does not
//! end a session, operator decision NI-OD5). An open question (a question,
//! permission prompt or login request) also outlives the final statuses that
//! only say the process ended: only an answer or a dismissal releases it
//! (§ A question outlives its agent, operator decision, 2026-11-10). A
//! session whose recorder publishes no state is also
//! released by user input or a tool call; once a state is published they
//! release nothing, because a sub-agent's tool calls arrive while the main
//! agent's question is open and a question needs input whatever else runs
//! (NI-AREQ1). No event marks a question answered, so the release is the
//! answer. This is the one statement of the release rule; the code below
//! refers to it.
//! The session view projects its `awaiting_input` and `state` from the same
//! fold and the same rule ([`WaitFold::project`]), so the session list, the
//! session detail (on a hub too) and the inbox agree on every wait, a
//! stopped or interrupted turn end included; without a wait the view shows a
//! `stopped` or `interrupted` session as such, never as `ended`.
//!
//! [`InboxTracker`] keeps the fold per session the way the cache-warmth
//! tracker keeps its estimate: told of every event the session store
//! publishes, and hydrated from the session's whole history the first time
//! the inbox reads the session. Events that arrive while that history is
//! loading are buffered and applied after it, so a hydration racing a live
//! event loses nothing; applying an event the history already held again is
//! harmless, because the fold keeps the earliest start of a wait and the
//! latest release wins. Before the first read, with no load in flight,
//! nothing is kept: the history the first read loads holds those events.
//!
//! A session one read is hydrating is not loaded again for its wait by
//! another read, which waits for that load instead ([`InboxTracker::waiting`]):
//! two overlapping cold reads of the hub's inbox each decoded every session's
//! history
//! (`issues/2026-11-17-the-hub-inbox-is-empty-until-its-first-read-hydrates-every-session.org`).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::duration::parse_config_duration;
use ah_config_types::inbox::InboxConfig;
use ah_inbox::{InboxCandidate, RankedItem, SelectorConfig};
use ah_llm_cost::ReachMargin;
use ah_rest_api_contract::{
    AwaitingInputKind, FilterQuery, InboxBoost, InboxBoostReason, InboxItem, InboxItemKind,
    InboxResponse, InboxSessionSummary, Session, SessionCacheWarmth, SessionEvent,
};
use chrono::{DateTime, Utc};

use crate::models::SessionEventObserver;
use crate::state::AppState;

/// How many live events of a not-yet-hydrated session are kept for its
/// hydration. Only the latest matter: the state is decided by the last park
/// and the last release, and anything older is in the history the hydration
/// loads.
const BUFFERED_EVENTS: usize = 32;

// ---------------------------------------------------------------------------
// Settings

/// The inbox's resolved options: the `[inbox]` keys of
/// `specs/Inbox-Prioritization.md` § "Configuration" other than
/// `default-priority`, which the launchers resolve.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InboxSettings {
    pub selector: SelectorConfig,
    /// `inbox.notify-before`: raise `SessionCacheExpiring` this long before a
    /// cache-boost deadline; `None` when `off` (the default).
    pub notify_before: Option<Duration>,
}

/// An `[inbox]` value the server cannot use, naming its key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid inbox.{key} = {value:?}: {reason}")]
pub struct InboxSettingsError {
    pub key: &'static str,
    pub value: String,
    pub reason: String,
}

impl InboxSettings {
    /// Resolve the `[inbox]` section; an absent key takes its default.
    pub fn from_config(config: &InboxConfig) -> Result<Self, InboxSettingsError> {
        let defaults = SelectorConfig::default();
        let selector = SelectorConfig {
            cache_boost: config.cache_boost.unwrap_or(defaults.cache_boost),
            boost_threshold: config.boost_threshold.unwrap_or(defaults.boost_threshold),
            local_boost_threshold: match &config.local_boost_threshold {
                Some(value) => duration("local-boost-threshold", value)?,
                None => defaults.local_boost_threshold,
            },
            recency_window: match &config.recency_window {
                Some(value) => optional_duration("recency-window", value, "off")?,
                None => defaults.recency_window,
            },
            reach_margin: match &config.reach_margin {
                Some(value) => match optional_duration("reach-margin", value, "auto")? {
                    Some(margin) => ReachMargin::Fixed(margin.as_secs()),
                    None => ReachMargin::Auto,
                },
                None => defaults.reach_margin,
            },
        };
        let notify_before = match &config.notify_before {
            Some(value) => optional_duration("notify-before", value, "off")?,
            None => None,
        };
        Ok(Self {
            selector,
            notify_before,
        })
    }
}

fn duration(key: &'static str, value: &str) -> Result<Duration, InboxSettingsError> {
    parse_config_duration(value).map_err(|error| InboxSettingsError {
        key,
        value: value.to_string(),
        reason: error.to_string(),
    })
}

/// A duration, or `None` for the key's keyword (`off`, `auto`).
fn optional_duration(
    key: &'static str,
    value: &str,
    keyword: &str,
) -> Result<Option<Duration>, InboxSettingsError> {
    if value.trim().eq_ignore_ascii_case(keyword) {
        return Ok(None);
    }
    duration(key, value).map(Some).map_err(|error| InboxSettingsError {
        reason: format!("{} (or {keyword})", error.reason),
        ..error
    })
}

// ---------------------------------------------------------------------------
// What a session waits on

/// What a session waits on now.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Waiting {
    pub kind: ah_inbox::InboxItemKind,
    /// When the agent stopped: the first park of this wait.
    pub since: DateTime<Utc>,
    /// The question's text, for a blocked question.
    pub question: Option<String>,
    /// The request the agent parked under, from the latest park that named
    /// one (`SessionAwaitingInput.request`, `AgentQuestion.request`): the
    /// feedback request an answer to the item resolves.
    pub request_id: Option<String>,
    /// The pause metadata of a budget pause
    /// ([`ah_inbox::InboxItemKind::BudgetApprovalRequired`]): the first trip
    /// of the pause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ah_rest_api_contract::BudgetPauseState>,
    /// For an ended turn, the agent's last message of the turn (its thinking
    /// left out), bounded to [`LAST_MESSAGE_MAX_CHARS`]: the inbox page's
    /// ended-turn card shows it (`lastMessage`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
}

/// Whether `thought` is the agent's thinking, not a message it said (the
/// marker the session-file reader gives thinking, as the session index reads
/// it).
fn is_thinking(thought: &ah_rest_api_contract::SessionThoughtEvent) -> bool {
    thought.reasoning.as_deref() == Some(b"session-file:thinking".as_slice())
}

/// The name of the activity observation a launcher's recorder appends once
/// the broker answers a parked gate, or it expires
/// (`specs/Sandboxing/Sudo-Broker.md` § Approval transport).
pub const GATE_DECIDED: &str = "ah.gate.decided";

/// The payload of a [`GATE_DECIDED`] observation: the gate's `request`.
#[derive(serde::Deserialize)]
struct GateDecided {
    request: String,
}

/// A sudo or egress request a launcher's broker parked, as the session's
/// `approval_required` event announced it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GateWait {
    pub gate: ah_rest_api_contract::InboxSecurityGate,
    /// The broker's request id, the `{requestId}` of the gate's decision
    /// route.
    pub request_id: u64,
    /// The command, or the domain and port, in one line.
    pub summary: String,
    /// When the broker parked it.
    pub since: DateTime<Utc>,
}

/// A command the session's agent handed to a person and that is still with
/// the person, as its `command_handed_to_person` event announced it
/// (`specs/REST-Service/API.md` § Inbox, `interactive_command`). Its text is
/// the agent's and the process's, bounded as it is kept
/// ([`COMMAND_TEXT_MAX_CHARS`], [`COMMAND_OUTPUT_MAX_LINES`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HandedCommand {
    /// The `cmd-…` id.
    pub id: String,
    pub command_line: String,
    pub classification: String,
    pub reason: String,
    /// The last screen lines at the hand-over.
    pub last_output: Vec<String>,
    /// The path of the command's PTY stream.
    pub pty: String,
    /// When it was handed over: the item's `enteredAt`, and its id's
    /// second half.
    pub since: DateTime<Utc>,
}

/// How many characters of a handed-over command's line, reason and each
/// output line the inbox keeps.
pub const COMMAND_TEXT_MAX_CHARS: usize = 2000;

/// How many of a handed-over command's last output lines the inbox keeps.
pub const COMMAND_OUTPUT_MAX_LINES: usize = 40;

/// The reason an item shows when the hand-over gave none (the spec's
/// fallback when the command printed nothing).
const NO_REASON: &str = "The agent asked for a person";

impl HandedCommand {
    /// The item's `command` block.
    fn block(&self) -> ah_rest_api_contract::InboxInteractiveCommand {
        ah_rest_api_contract::InboxInteractiveCommand {
            id: self.id.clone(),
            command_line: self.command_line.clone(),
            classification: self.classification.clone(),
            reason: self.reason.clone(),
            last_output: self.last_output.clone(),
            pty: self.pty.clone(),
        }
    }
}

/// `text` bounded to [`COMMAND_TEXT_MAX_CHARS`] characters, with `…` where
/// it was cut.
fn bounded_command_text(text: &str) -> String {
    match text.char_indices().nth(COMMAND_TEXT_MAX_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

/// The gate and broker request id of an `approval_required` event that is a
/// gate's: category `sudo` or `egress`, request `<category>:<id>`.
fn gate_of(
    approval: &ah_rest_api_contract::SessionApprovalRequiredEvent,
) -> Option<(ah_rest_api_contract::InboxSecurityGate, u64)> {
    use ah_rest_api_contract::InboxSecurityGate;
    let gate = match approval.category.as_slice() {
        b"sudo" => InboxSecurityGate::Sudo,
        b"egress" => InboxSecurityGate::Egress,
        _ => return None,
    };
    let request = std::str::from_utf8(&approval.request).ok()?;
    let (prefix, id) = request.split_once(':')?;
    (prefix.as_bytes() == approval.category.as_slice()).then_some(())?;
    Some((gate, id.parse().ok()?))
}

/// Whether `status` starts a later execution (`queued`, `provisioning`),
/// whose launcher and terminal replace the earlier one's. Not `resuming`: a
/// paused session passes through it back to the same execution (`SIGCONT`),
/// and a resume after a final status follows the final status, which ends
/// the execution already.
fn ends_launcher_execution(status: &ah_rest_api_contract::SessionStatus) -> bool {
    matches!(
        status,
        ah_rest_api_contract::SessionStatus::Queued
            | ah_rest_api_contract::SessionStatus::Provisioning
    )
}

/// How many characters of the agent's last message an ended turn keeps.
pub const LAST_MESSAGE_MAX_CHARS: usize = 2000;

/// `text` bounded to [`LAST_MESSAGE_MAX_CHARS`] characters, with `…` where
/// it was cut.
fn bounded_message(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(LAST_MESSAGE_MAX_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

impl Waiting {
    /// The item's id: the session and the start of its wait, so it stays
    /// the same while the wait is refined (an ended turn found to be a
    /// question) and differs for the session's next wait.
    pub fn item_id(&self, session_id: &str) -> String {
        format!("{session_id}@{}", self.since.timestamp_millis())
    }
}

/// A published `session.activity.state` payload
/// (`specs/Session-Activity-States.md` § Where the state is computed and how
/// it travels). Only `state` is required. The inbox fold and the session view
/// read the payload with this one parser, so a payload one of them takes is
/// never one the other ignores.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PublishedState {
    pub state: ah_agent_activity::SessionState,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub since: Option<u64>,
    #[serde(default)]
    pub counts: std::collections::BTreeMap<String, u64>,
    #[serde(default)]
    pub unobservable: Vec<String>,
}

impl PublishedState {
    /// The payload of a `session.activity.state` observation; `None` when it
    /// does not parse, which is no published state.
    pub(crate) fn parse(payload: &[u8]) -> Option<Self> {
        serde_json::from_slice(payload).ok()
    }

    /// The published state an activity observation carries, if it is one.
    pub(crate) fn of_observation(name: &[u8], payload: &[u8]) -> Option<Self> {
        (name == ah_agent_activity::STATE_EVENT.as_bytes())
            .then(|| Self::parse(payload))
            .flatten()
    }
}

/// The fold over a session's timeline (module docs). Serializable, so that a
/// recording summary stores it and its next fold resumes from it
/// (`crate::recording_summaries`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WaitFold {
    waiting: Option<Waiting>,
    /// Whether the recorder published a `session.activity.state`, which
    /// changes the release rule (module docs).
    state_published: bool,
    /// The last `session.activity.state` the recorder published.
    published: Option<PublishedState>,
    /// The last one this execution published that was not `ended`: what a
    /// wait that holds through a published `ended` shows (NI-OD5), so the
    /// source, start and counts beside `waiting_on_operator` are the wait's
    /// own. Cleared by `SessionResumed`, which starts a new execution.
    published_before_end: Option<PublishedState>,
    /// The state of a session whose recorder publishes none, read from its
    /// parks and releases (`legacy-park`), with when it was entered.
    legacy: Option<(ah_agent_activity::SessionState, u64)>,
    /// A budget pause (`BudgetCircuitBreakerTripped`), kept apart from
    /// [`Self::waiting`] because its release rule is its own: only a budget
    /// approval (`BudgetOverrideApproved`), a release when no cap blocks
    /// (`BudgetConstraintExpired`), a resume, or a final status that ends the
    /// wait releases it. The in-flight turn's tool calls and the
    /// recorder's published states that follow a trip release nothing, since
    /// the session stays paused until someone approves
    /// (`specs/Spend-Circuit-Breakers.md` § "Graceful Pause"). While it holds
    /// it is what the session waits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budget: Option<Waiting>,
    /// The ceilings approvals raised (`BudgetOverrideApproved`), one per
    /// scope, window and unit, with the start of the window the approval
    /// fell in. A trip of the same window below the raised ceiling was
    /// decided before the approval (a refused turn racing it) and parks
    /// nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    approved_ceilings: Vec<ApprovedCeiling>,
    /// The wait's source: the request of the latest park that names one
    /// (`SessionAwaitingInput`, `AgentQuestion`, `LoginRequired`,
    /// `ApprovalRequired`), as the session detail has always shown it in
    /// `awaiting_input_source` (a refinement of an ended turn into a
    /// question names the question's). Cleared once no wait is left. The session list, the detail and the row read it from
    /// this one fold, so they agree on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    /// The agent's last message of the current turn (its thinking left out),
    /// bounded: user input or a resume starts a new turn and clears it. An
    /// ended turn's wait takes it as its `last_message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_message: Option<String>,
    /// The sudo and egress requests a launcher's broker parked and has not
    /// answered, by their `request` (`sudo:<id>`, `egress:<id>`): each a
    /// `security_approval` item beside the session's own wait
    /// (`specs/Sandboxing/Sudo-Broker.md` § Approval transport). A gate's
    /// `approval_required` adds one, its `ah.gate.decided` observation takes
    /// it out, and a final status (the broker ended with the session) takes
    /// them all.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    gates: std::collections::BTreeMap<String, GateWait>,
    /// The commands the session's agent handed to a person, by command id,
    /// until each comes back ([`Self::commands`]).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    commands: std::collections::BTreeMap<String, HandedCommand>,
    /// The wait as it was before the native-TUI park `request` opened, kept
    /// until that park's question arrives: a park whose question is a
    /// transcript row is a recognizer false positive and is undone
    /// ([`Self::drops_native_question`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before_native: Option<(String, Option<Waiting>)>,
    /// The native-TUI request the fold undid as a false positive: the rest
    /// of its park is ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dropped_native: Option<String>,
}

/// A ceiling an approval raised, as [`WaitFold`] remembers it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ApprovedCeiling {
    scope: String,
    window: String,
    unit: String,
    window_start_ms: i64,
    new_limit: u64,
}

/// The start of the window `window` that `at_ms` falls in: 0 for a lifecycle
/// window and for an unknown one.
fn window_start_of(window: &str, at_ms: i64) -> i64 {
    ah_domain_types::spend::SpendWindowKind::parse(window)
        .map_or(0, |window| window.window_start_ms(at_ms))
}

impl WaitFold {
    /// The fold of `events`, in order.
    pub fn of<'a>(events: impl IntoIterator<Item = &'a SessionEvent>) -> Self {
        let mut fold = Self::default();
        for event in events {
            fold.apply(event);
        }
        fold
    }

    /// What the session waits on, if anything: a budget pause first.
    pub fn waiting(&self) -> Option<&Waiting> {
        self.budget.as_ref().or(self.waiting.as_ref())
    }

    /// What the session waits on while its status is `status`: the fold's
    /// wait, unless the status ends it ([`status_ends_wait`]). A caller passes
    /// the session's own status, which a store may hold without a status
    /// event in the timeline (a stop, a re-registration).
    pub fn waiting_in(
        &self,
        status: Option<&ah_rest_api_contract::SessionStatus>,
    ) -> Option<&Waiting> {
        let open = |waiting: &&Waiting| {
            !status.is_some_and(|status| status_ends_wait(waiting.kind, status))
        };
        self.budget.as_ref().filter(open).or_else(|| self.waiting.as_ref().filter(open))
    }

    /// Project the fold onto the session view's activity for a session in
    /// `status` (`specs/Session-Activity-States.md` § States, § A question
    /// outlives its agent, § A stop or a lost execution does not end a
    /// session): `awaiting_input` is the wait, read by the inbox's own rule
    /// ([`Self::waiting_in`]), and `state` is `waiting_on_operator` whenever it
    /// holds (and also during a turn end's quiet period, when the recorder
    /// has published `waiting_on_operator` but not parked yet, so
    /// `awaiting_input` is still false). Without a wait, a `stopped` or
    /// `interrupted` session is in that state and any other terminal one is
    /// `ended` ([`terminal_state`]), else the recorder's last published state,
    /// else the state read from the parks of a recorder that publishes none.
    /// A session the fold knows nothing about keeps the state it has.
    pub(crate) fn project(
        &self,
        activity: &mut ah_rest_api_contract::SessionActivity,
        status: Option<&ah_rest_api_contract::SessionStatus>,
    ) {
        use ah_agent_activity::SessionState;
        let waiting = self.waiting_in(status);
        activity.awaiting_input = waiting.is_some();
        activity.awaiting_input_source = if waiting.is_some() {
            self.source.clone()
        } else {
            None
        };
        // A wait that holds through a published `ended` (one execution's
        // exit, which releases no wait) is shown from the publication before
        // it, so `state_source` and `state_counts` agree with the
        // `waiting_on_operator` shown.
        let published = match self.published.as_ref() {
            Some(published) if waiting.is_some() && published.state == SessionState::Ended => {
                self.published_before_end.as_ref()
            }
            published => published,
        };
        if let Some(published) = published {
            activity.state_counts = Some(published.counts.clone());
            activity.state_unobservable = Some(published.unobservable.clone());
        }
        let (state, source, since) = match (waiting, published) {
            (Some(_), Some(published)) if published.state == SessionState::WaitingOnOperator => {
                (published.state, published.source.clone(), published.since)
            }
            // The wait holds where the recorder's state does not say so: a
            // question that outlived the agent, a park the recorder's state
            // has not caught up with, or a recorder that publishes no state.
            (Some(waiting), published) => {
                let source = if outlives_agent(waiting.kind) {
                    Some(ah_agent_activity::NATIVE_QUESTION_SOURCE.to_owned())
                } else if let Some(published) = published {
                    published.source.clone()
                } else if self.state_published {
                    // A recorder that publishes state, but published nothing
                    // in this execution before its `ended`: the park holding
                    // the wait came from the turn-end hook. `legacy-park`
                    // names a recorder that publishes no state at all.
                    Some(ah_agent_activity::StateSource::TurnEndHook.as_str().to_owned())
                } else {
                    Some("legacy-park".to_owned())
                };
                let since = match self.legacy {
                    Some((SessionState::WaitingOnOperator, at)) if !self.state_published => at,
                    _ => u64::try_from(waiting.since.timestamp_millis()).unwrap_or_default(),
                };
                (SessionState::WaitingOnOperator, source, Some(since))
            }
            (None, published) => match (status.and_then(terminal_state), published) {
                (Some(state), _) => (state, Some("session-status".to_owned()), None),
                (None, Some(published)) => {
                    (published.state, published.source.clone(), published.since)
                }
                (None, None) => match self.legacy {
                    Some((state, at)) => (state, Some("legacy-park".to_owned()), Some(at)),
                    None => return,
                },
            },
        };
        activity.state = Some(state.as_str().to_owned());
        activity.state_source = source;
        activity.state_since = since;
        // The wait's reason, named as its inbox item's kind (§ An expired
        // login); only a wait has one.
        activity.state_reason = (state == SessionState::WaitingOnOperator)
            .then(|| waiting.map(|waiting| waiting.kind.as_str().to_owned()))
            .flatten();
    }

    /// Whether `event` can change the fold (the others are not buffered).
    pub fn is_relevant(event: &SessionEvent) -> bool {
        match event {
            SessionEvent::SessionAwaitingInput(_)
            | SessionEvent::SessionAwaitingInputKind(_)
            | SessionEvent::AgentQuestion(_)
            | SessionEvent::LoginRequired(_)
            | SessionEvent::ApprovalRequired(_)
            | SessionEvent::BudgetCircuitBreakerTripped(_)
            | SessionEvent::BudgetOverrideApproved(_)
            | SessionEvent::BudgetConstraintExpired(_)
            | SessionEvent::SessionResumed(_)
            | SessionEvent::UserInput(_)
            | SessionEvent::ToolUse(_) => true,
            // The agent's message, which an ended turn carries.
            SessionEvent::Thought(thought) => !is_thinking(thought),
            // A final status, and a later execution's start, which voids the
            // gates and commands of the execution before it.
            SessionEvent::Status(status) => {
                status.status.is_terminal() || ends_launcher_execution(&status.status)
            }
            SessionEvent::SessionActivityObservation(observation) => {
                observation.name.as_slice() == ah_agent_activity::STATE_EVENT.as_bytes()
                    || observation.name.as_slice() == GATE_DECIDED.as_bytes()
            }
            SessionEvent::CommandHandedToPerson(_) | SessionEvent::CommandReturned(_) => true,
            _ => false,
        }
    }

    /// A gate's or a handed-over command's event, which changes only
    /// [`Self::gates`] or [`Self::commands`]: `true` when `event` was one (a
    /// final status, or a later execution's start, also clears both, and
    /// goes on to the session's own wait).
    fn apply_gate(&mut self, event: &SessionEvent) -> bool {
        match event {
            SessionEvent::CommandHandedToPerson(handed) => {
                let Some(since) = crate::handlers::sessions::event_timestamp_to_datetime(handed.ts)
                else {
                    return true;
                };
                let text = |bytes: &[u8]| bounded_command_text(&String::from_utf8_lossy(bytes));
                let command = &handed.command;
                let reason = text(&command.reason);
                let lines = command.last_output.len();
                // The id is the key a return names: kept whole.
                let id = String::from_utf8_lossy(&command.id).into_owned();
                self.commands.entry(id.clone()).or_insert(HandedCommand {
                    id,
                    command_line: text(&command.command_line),
                    classification: text(&command.classification),
                    reason: if reason.trim().is_empty() {
                        NO_REASON.to_string()
                    } else {
                        reason
                    },
                    // The last lines, the ones nearest the prompt.
                    last_output: command.last_output
                        [lines.saturating_sub(COMMAND_OUTPUT_MAX_LINES)..]
                        .iter()
                        .map(|line| text(line))
                        .collect(),
                    pty: text(&command.pty),
                    since,
                });
                true
            }
            SessionEvent::CommandReturned(returned) => {
                self.commands.remove(String::from_utf8_lossy(&returned.command_id).as_ref());
                true
            }
            SessionEvent::ApprovalRequired(approval) => {
                let Some((gate, request_id)) = gate_of(approval) else {
                    return false;
                };
                let Some(since) =
                    crate::handlers::sessions::event_timestamp_to_datetime(event.timestamp())
                else {
                    return true;
                };
                let request = String::from_utf8_lossy(&approval.request).into_owned();
                let summary = String::from_utf8_lossy(&approval.summary);
                self.gates.entry(request).or_insert(GateWait {
                    gate,
                    request_id,
                    summary: summary.split_whitespace().collect::<Vec<_>>().join(" "),
                    since,
                });
                true
            }
            SessionEvent::SessionActivityObservation(observation)
                if observation.name.as_slice() == GATE_DECIDED.as_bytes() =>
            {
                if let Ok(decided) = serde_json::from_slice::<GateDecided>(&observation.payload) {
                    self.gates.remove(&decided.request);
                }
                true
            }
            // The launcher's broker ends with its execution: a final status
            // (a stop or an interruption included) voids every request it
            // parked, and so does the start of a later execution (`queued`,
            // `provisioning`), whose launcher has a broker of its own. A pause
            // and its resume (`paused`, `resuming`) do not, nor does a
            // `session_resumed` (an answered question, a released AREQ step):
            // the same launcher, and its broker, keeps running.
            // A command handed to a person runs in the execution's terminal,
            // and ends with it too.
            SessionEvent::Status(status)
                if status.status.is_terminal() || ends_launcher_execution(&status.status) =>
            {
                self.gates.clear();
                self.commands.clear();
                false
            }
            _ => false,
        }
    }

    /// Whether a tool call or user input can still release this fold's
    /// wait: only while the recorder has published no state (module docs).
    /// Once one is published it never resets, so those events never change
    /// the fold again.
    pub fn input_releases(&self) -> bool {
        !self.state_published
    }

    /// Whether `event` is one that changes a fold only through
    /// [`Self::input_releases`]: a tool call or a user input.
    pub fn releases_on_input_only(event: &SessionEvent) -> bool {
        matches!(event, SessionEvent::UserInput(_) | SessionEvent::ToolUse(_))
    }

    /// Whether `event` parks a session (starts or refines a wait).
    pub fn parks(event: &SessionEvent) -> bool {
        matches!(
            event,
            SessionEvent::SessionAwaitingInput(_)
                | SessionEvent::SessionAwaitingInputKind(_)
                | SessionEvent::AgentQuestion(_)
                | SessionEvent::LoginRequired(_)
                | SessionEvent::BudgetCircuitBreakerTripped(_)
        ) || matches!(event, SessionEvent::ApprovalRequired(approval) if gate_of(approval).is_none())
    }

    /// The gates the session's broker parked and has not answered.
    pub fn gates(&self) -> impl Iterator<Item = &GateWait> {
        self.gates.values()
    }

    /// The commands the session's agent handed to a person that are still
    /// with the person.
    pub fn commands(&self) -> impl Iterator<Item = &HandedCommand> {
        self.commands.values()
    }

    /// Whether `event` is a gate's park or decision ([`Self::gates`]), or a
    /// command's hand-over or return ([`Self::commands`]).
    pub fn touches_gates(event: &SessionEvent) -> bool {
        match event {
            SessionEvent::CommandHandedToPerson(_) | SessionEvent::CommandReturned(_) => true,
            SessionEvent::ApprovalRequired(approval) => gate_of(approval).is_some(),
            SessionEvent::SessionActivityObservation(observation) => {
                observation.name.as_slice() == GATE_DECIDED.as_bytes()
            }
            _ => false,
        }
    }

    /// Apply one event.
    pub fn apply(&mut self, event: &SessionEvent) {
        if self.apply_gate(event) {
            return;
        }
        match event {
            SessionEvent::Thought(thought) if !is_thinking(thought) => {
                let said = bounded_message(&String::from_utf8_lossy(&thought.thought));
                if !said.is_empty() {
                    // The agent's final message can be recorded after the
                    // stop hook's park (the session-file tailer is behind it):
                    // an open ended turn takes it too.
                    if let Some(waiting) = self.waiting.as_mut() {
                        if waiting.kind == ah_inbox::InboxItemKind::EndedTurn {
                            waiting.last_message = Some(said.clone());
                        }
                    }
                    self.turn_message = Some(said);
                }
            }
            SessionEvent::UserInput(_) | SessionEvent::SessionResumed(_) => {
                self.turn_message = None
            }
            _ => {}
        }
        self.apply_wait(event);
        let request = match event {
            SessionEvent::SessionAwaitingInput(wait) => Some(&wait.request),
            SessionEvent::AgentQuestion(question) => Some(&question.request),
            SessionEvent::LoginRequired(login) => Some(&login.request),
            SessionEvent::ApprovalRequired(approval) => Some(&approval.request),
            _ => None,
        };
        let dropped = request.is_some_and(|request| {
            self.dropped_native.as_deref().map(str::as_bytes) == Some(request.as_slice())
        });
        if dropped {
            self.source = self.waiting.as_ref().and_then(|waiting| waiting.request_id.clone());
        } else if let Some(request) = request {
            self.source = Some(String::from_utf8_lossy(request).into_owned());
        } else if self.waiting.is_none() && self.budget.is_none() {
            self.source = None;
        }
    }

    /// Whether `event` belongs to a native-TUI park the fold undoes: the
    /// park's question is a terminal transcript row (a finished turn's
    /// footer, a usage-limit notice, a background-task notice), which a
    /// recorder that predates the picker recognizer's positive-proof rule
    /// parked as a question (`specs/Session-Activity-States.md` § "Native
    /// questions need positive proof"). The wait returns to what it was
    /// before the park. Handles the park's events itself and answers `true`
    /// for each one that must not be applied.
    fn drops_native_question(&mut self, event: &SessionEvent) -> bool {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        match event {
            SessionEvent::SessionAwaitingInput(park)
                if is_native_question_request(&text(&park.request)) =>
            {
                let request = text(&park.request);
                if self.dropped_native.as_deref() == Some(request.as_str()) {
                    return true;
                }
                if self.before_native.as_ref().is_none_or(|(kept, _)| *kept != request) {
                    self.before_native = Some((request, self.waiting.clone()));
                }
                false
            }
            SessionEvent::AgentQuestion(question)
                if is_native_question_request(&text(&question.request)) =>
            {
                let request = text(&question.request);
                if self.dropped_native.as_deref() == Some(request.as_str()) {
                    return true;
                }
                let before = self.before_native.take().filter(|(kept, _)| *kept == request);
                if !ah_scenario_format::agent_question::tui::is_claude_transcript_row(&text(
                    &question.prompt,
                )) {
                    return false;
                }
                if let Some((_, waiting)) = before {
                    self.waiting = waiting;
                }
                self.dropped_native = Some(request);
                true
            }
            SessionEvent::SessionAwaitingInputKind(kind) => {
                self.dropped_native.as_deref() == Some(text(&kind.request).as_str())
            }
            _ => false,
        }
    }

    /// [`Self::apply`]'s park and release rules (module docs), without the
    /// wait's source.
    fn apply_wait(&mut self, event: &SessionEvent) {
        use ah_agent_activity::SessionState;
        use ah_inbox::InboxItemKind as Kind;
        if self.drops_native_question(event) {
            return;
        }
        if Self::parks(event) {
            self.legacy_state(SessionState::WaitingOnOperator, event.timestamp());
        }
        match event {
            SessionEvent::SessionAwaitingInput(_) => self.park(event, Kind::EndedTurn, None),
            SessionEvent::SessionAwaitingInputKind(wait) => {
                let kind = match wait.kind {
                    AwaitingInputKind::QuestionPending => Kind::BlockedQuestion,
                    AwaitingInputKind::LoginExpired => Kind::LoginExpired,
                    AwaitingInputKind::TurnEnded | AwaitingInputKind::Unknown => Kind::EndedTurn,
                };
                self.park(event, kind, None);
            }
            SessionEvent::AgentQuestion(question) => self.park(
                event,
                question_kind(question),
                Some(String::from_utf8_lossy(&question.prompt).into_owned()),
            ),
            SessionEvent::LoginRequired(_) => self.park(event, Kind::LoginRequest, None),
            // The card shows what will happen, so the step's summary rides in
            // the item's question text.
            SessionEvent::ApprovalRequired(approval) => self.park(
                event,
                Kind::ApprovalRequest,
                Some(String::from_utf8_lossy(&approval.summary).into_owned()),
            ),
            SessionEvent::BudgetCircuitBreakerTripped(trip) => self.park_budget(event, trip),
            // A budget approval releases the budget pause alone; the resume
            // that follows it releases the rest.
            SessionEvent::BudgetOverrideApproved(approved) => {
                self.budget = None;
                let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
                let ceiling = ApprovedCeiling {
                    scope: text(&approved.scope),
                    window: text(&approved.window),
                    unit: text(&approved.unit),
                    window_start_ms: window_start_of(
                        &text(&approved.window),
                        i64::try_from(crate::handlers::sessions::event_timestamp_to_ms(
                            approved.timestamp,
                        ))
                        .unwrap_or(i64::MAX),
                    ),
                    new_limit: approved.new_limit,
                };
                self.approved_ceilings.retain(|known| {
                    (&known.scope, &known.window, &known.unit)
                        != (&ceiling.scope, &ceiling.window, &ceiling.unit)
                });
                self.approved_ceilings.push(ceiling);
            }
            // No cap blocks the session any more: its hold is cleared
            // without an approval (`specs/Spend-Circuit-Breakers.md`
            // § "Release when no cap blocks"), and the budget pause alone is
            // released, as by an approval.
            SessionEvent::BudgetConstraintExpired(_) => self.budget = None,
            // The releases (module docs).
            SessionEvent::SessionResumed(_) => {
                self.waiting = None;
                self.budget = None;
                // A new execution: what the previous one published before its
                // `ended` is not the state of a wait this one opens.
                self.published_before_end = None;
                self.legacy_state(SessionState::Working, event.timestamp());
            }
            SessionEvent::UserInput(_) | SessionEvent::ToolUse(_) if !self.state_published => {
                self.waiting = None;
                self.legacy_state(SessionState::Working, event.timestamp());
            }
            SessionEvent::Status(status) => {
                if self
                    .waiting
                    .as_ref()
                    .is_some_and(|waiting| status_ends_wait(waiting.kind, &status.status))
                {
                    self.waiting = None;
                }
                if self
                    .budget
                    .as_ref()
                    .is_some_and(|budget| status_ends_wait(budget.kind, &status.status))
                {
                    self.budget = None;
                }
            }
            SessionEvent::SessionActivityObservation(observation) => {
                if let Some(published) =
                    PublishedState::of_observation(&observation.name, &observation.payload)
                {
                    self.state_published = true;
                    // `ended` is one execution's exit, which answers no
                    // wait: the final status that follows decides (module
                    // docs).
                    if !published.state.needs_input() && published.state != SessionState::Ended {
                        self.waiting = None;
                    }
                    if published.state != SessionState::Ended {
                        self.published_before_end = Some(published.clone());
                    }
                    self.published = Some(published);
                }
            }
            _ => {}
        }
    }

    /// Record the state a recorder that publishes none is in, keeping when it
    /// entered a state it is already in.
    fn legacy_state(&mut self, state: ah_agent_activity::SessionState, at: u64) {
        if self.state_published || self.legacy.is_some_and(|(current, _)| current == state) {
            return;
        }
        self.legacy = Some((state, at));
    }

    /// A hard spend cap paused the session. A second trip while it is paused
    /// (a refused retry, another cap) keeps the first one's start and pause
    /// metadata: the pause is one wait, approved once.
    fn park_budget(
        &mut self,
        event: &SessionEvent,
        trip: &ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent,
    ) {
        // The trip's own millisecond time (which a trip recorded before M5
        // round E, in whole seconds, carries too): the earliest paused
        // session stands for a consolidated item, and siblings refused
        // within one second must still be ordered.
        let at = i64::try_from(trip.tripped_at_ms)
            .ok()
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .or_else(|| crate::handlers::sessions::event_timestamp_to_datetime(event.timestamp()));
        let Some(at) = at else {
            return;
        };
        let pause = trip.budget_pause();
        let window_start = window_start_of(
            &pause.window,
            i64::try_from(pause.tripped_at_ms).unwrap_or(i64::MAX),
        );
        let stale = self.approved_ceilings.iter().any(|approved| {
            approved.scope == pause.scope
                && approved.window == pause.window
                && approved.unit == pause.unit
                && approved.window_start_ms == window_start
                && pause.limit_value < approved.new_limit
        });
        if stale {
            return;
        }
        match &mut self.budget {
            Some(budget) => budget.since = budget.since.min(at),
            None => {
                self.budget = Some(Waiting {
                    kind: ah_inbox::InboxItemKind::BudgetApprovalRequired,
                    since: at,
                    question: None,
                    request_id: None,
                    budget: Some(trip.budget_pause()),
                    last_message: None,
                })
            }
        }
    }

    /// The agent parked (or reported more about the park it is in). A
    /// session already waiting keeps the start of its wait; the kind only
    /// becomes more specific: an ended turn may turn out to be a question
    /// or a login, never the reverse.
    fn park(
        &mut self,
        event: &SessionEvent,
        kind: ah_inbox::InboxItemKind,
        question: Option<String>,
    ) {
        let Some(at) = crate::handlers::sessions::event_timestamp_to_datetime(event.timestamp())
        else {
            return;
        };
        // Every wait that names a request carries it, so a card or a
        // scheduler can answer the request it shows (Inbox-Prioritization,
        // "What an item carries for the Manager", `requestId`).
        let request = match event {
            SessionEvent::SessionAwaitingInput(park) => park.request.as_slice(),
            SessionEvent::AgentQuestion(question) => question.request.as_slice(),
            SessionEvent::LoginRequired(login) => login.request.as_slice(),
            SessionEvent::ApprovalRequired(approval) => approval.request.as_slice(),
            _ => &[],
        };
        let request_id =
            (!request.is_empty()).then(|| String::from_utf8_lossy(request).into_owned());
        match &mut self.waiting {
            // A turn that ended after a question the agent drew in its own
            // terminal says the agent moved on: the question is no longer on
            // its screen (an agent never ends its turn while its own picker
            // waits), so the wait is the ended turn from now on, not a
            // question nobody can answer any more.
            Some(waiting)
                if kind == ah_inbox::InboxItemKind::EndedTurn
                    && waiting.kind == ah_inbox::InboxItemKind::BlockedQuestion
                    && waiting.request_id.as_deref().is_some_and(is_native_question_request)
                    && request_id
                        .as_deref()
                        .is_some_and(|request| !is_native_question_request(request)) =>
            {
                *waiting = Waiting {
                    kind,
                    since: at,
                    question: None,
                    request_id,
                    budget: None,
                    last_message: self.turn_message.clone(),
                };
            }
            Some(waiting) => {
                // A park as specific as the wait, or more, names its request:
                // a question that arrives while a login is pending leaves the
                // login's request on the login item.
                if request_id.is_some() && specificity(kind) >= specificity(waiting.kind) {
                    waiting.request_id = request_id;
                }
                // The earliest report starts the wait, whichever arrives
                // first: live events come in delivery order, a history in
                // time order, and both must give the same item.
                waiting.since = waiting.since.min(at);
                if specificity(kind) > specificity(waiting.kind) {
                    waiting.kind = kind;
                }
                if question.is_some() {
                    waiting.question = question;
                }
                if self.turn_message.is_some() {
                    waiting.last_message = self.turn_message.clone();
                }
            }
            None => {
                self.waiting = Some(Waiting {
                    kind,
                    since: at,
                    question,
                    request_id,
                    budget: None,
                    last_message: self.turn_message.clone(),
                })
            }
        }
    }
}

/// Whether a wait of `kind` outlives the agent: an open question, permission
/// prompt, login request or expired login, which only the operator (or
/// credential rotation) answers
/// (`specs/Session-Activity-States.md` § A question outlives its agent). A
/// turn end does not.
fn outlives_agent(kind: ah_inbox::InboxItemKind) -> bool {
    matches!(
        kind,
        ah_inbox::InboxItemKind::BlockedQuestion
            | ah_inbox::InboxItemKind::PermissionGate
            | ah_inbox::InboxItemKind::LoginRequest
            | ah_inbox::InboxItemKind::LoginExpired
            | ah_inbox::InboxItemKind::ApprovalRequest
    )
}

/// Whether `status` dismisses every wait: the session ended for good, so no
/// answer can be delivered (`cancelled`), or its resources are released
/// (`reclaimed`). The other final statuses only say the agent process ended,
/// and answering such a session restores it
/// (`specs/Agent-Question-Automation.md` § "Human Fallback: Inline Card +
/// Inbox-on-Stop").
fn dismisses(status: &ah_rest_api_contract::SessionStatus) -> bool {
    matches!(
        status,
        ah_rest_api_contract::SessionStatus::Cancelled
            | ah_rest_api_contract::SessionStatus::Reclaimed
    )
}

/// Whether `status` ends one execution and not the session: a deliberate
/// stop (`stopped`) or a lost execution (`interrupted`). Both are dormant and
/// resumable, so neither ends a wait for the operator
/// (`specs/Session-Activity-States.md` § A stop or a lost execution does not
/// end a session, operator decision NI-OD5).
fn ends_only_the_execution(status: &ah_rest_api_contract::SessionStatus) -> bool {
    matches!(
        status,
        ah_rest_api_contract::SessionStatus::Stopped
            | ah_rest_api_contract::SessionStatus::Interrupted
    )
}

/// Whether a session in `status` no longer waits on a wait of `kind`. One
/// rule for the inbox and the session view: an open question ends only on a
/// dismissal (§ A question outlives its agent, operator decision,
/// 2026-11-10); a turn end on any final status but `stopped` and
/// `interrupted` (NI-OD5).
pub(crate) fn status_ends_wait(
    kind: ah_inbox::InboxItemKind,
    status: &ah_rest_api_contract::SessionStatus,
) -> bool {
    if outlives_agent(kind) {
        dismisses(status)
    } else {
        status.is_terminal() && !ends_only_the_execution(status)
    }
}

/// The state the session view shows for a session in `status` with no open
/// wait, when the status alone decides it: `stopped` and `interrupted` as
/// themselves, any other final status as `ended` (§ States); `None` for a
/// status that is not final, which leaves the state to the recorder.
fn terminal_state(
    status: &ah_rest_api_contract::SessionStatus,
) -> Option<ah_agent_activity::SessionState> {
    use ah_agent_activity::SessionState;
    use ah_rest_api_contract::SessionStatus;
    match status {
        SessionStatus::Stopped => Some(SessionState::Stopped),
        SessionStatus::Interrupted => Some(SessionState::Interrupted),
        status if status.is_terminal() => Some(SessionState::Ended),
        _ => None,
    }
}

/// The kind of wait a question event opens: a permission gate when its
/// options carry ACP permission kinds, otherwise a blocked question
/// (`specs/Agent-Question-Automation.md` § "Answering a permission gate").
fn question_kind(
    question: &ah_rest_api_contract::SessionAgentQuestionEvent,
) -> ah_inbox::InboxItemKind {
    let options: Vec<ah_rest_api_contract::SessionAgentQuestionOption> =
        serde_json::from_slice(&question.options_json).unwrap_or_default();
    if ah_rest_api_contract::SessionAgentQuestionOption::is_permission_gate(&options) {
        ah_inbox::InboxItemKind::PermissionGate
    } else {
        ah_inbox::InboxItemKind::BlockedQuestion
    }
}

/// How much a kind says about a wait: an ended turn is the least specific.
/// A permission gate says more than a pending question, which may be one, so
/// a gate's question event refines a pending question that arrived first.
fn specificity(kind: ah_inbox::InboxItemKind) -> u8 {
    match kind {
        ah_inbox::InboxItemKind::EndedTurn => 0,
        ah_inbox::InboxItemKind::AsyncFeedback => 0,
        ah_inbox::InboxItemKind::BlockedQuestion => 1,
        ah_inbox::InboxItemKind::PermissionGate => 2,
        ah_inbox::InboxItemKind::LoginRequest => 3,
        // An expired login is what ended the turn, so it says more than the
        // turn end's own park that may come before or after its refinement.
        ah_inbox::InboxItemKind::LoginExpired => 3,
        ah_inbox::InboxItemKind::ApprovalRequest => 3,
        ah_inbox::InboxItemKind::BudgetApprovalRequired => 4,
        // An AREQ approval does not stop the agent: like an async feedback
        // request, it never hides a wait that does.
        ah_inbox::InboxItemKind::AreqApproval => 0,
        // Nor does a call's verdict, or a note: no agent waits on them.
        ah_inbox::InboxItemKind::CallVerdict | ah_inbox::InboxItemKind::UnreviewedNote => 0,
        ah_inbox::InboxItemKind::SecurityApproval | ah_inbox::InboxItemKind::InteractiveCommand => {
            3
        }
    }
}

// ---------------------------------------------------------------------------
// The tracker

#[derive(Debug, Default)]
struct Tracked {
    hydrated: bool,
    fold: WaitFold,
    /// How many history loads of this session are in flight.
    loading: u32,
    /// Live events seen while a load is in flight (latest
    /// [`BUFFERED_EVENTS`]); applied after the history it loads.
    buffered: VecDeque<SessionEvent>,
}

/// Every session's [`WaitFold`] and the inbox's settings (module docs).
/// Cloning shares it.
#[derive(Clone, Default)]
pub struct InboxTracker {
    sessions: Arc<Mutex<HashMap<String, Tracked>>>,
    settings: Arc<InboxSettings>,
    /// Whether a session store reports its events ([`Self::watch_store`]).
    /// An unwired tracker never sees a live event, so it keeps nothing and
    /// folds the history on every read instead of going stale.
    watching: Arc<std::sync::atomic::AtomicBool>,
    /// Signalled on every event that can change what a session waits on,
    /// so the cache-expiry notifier re-reads the inbox.
    changed: Arc<tokio::sync::Notify>,
    /// Every `BudgetCircuitBreakerTripped` the store publishes, for the
    /// budget-pause coordinator ([`crate::budget_pause`]).
    budget_trips: BudgetTrips,
    /// Whether the server reads each session's wait from its persisted row
    /// ([`crate::wait_state`], [`Self::read_rows`]): the tracker then keeps
    /// no fold and hydrates nothing, and only forwards budget trips and
    /// wakes [`Self::changed`].
    rows: Arc<std::sync::atomic::AtomicBool>,
    /// One gate per session whose hydration is under way, so concurrent
    /// reads (the start-up warm-up, the WebUI, the CLI) load a session's
    /// history once between them ([`Self::waiting`]). An entry is removed
    /// when its session is hydrated; one left by a cancelled read is
    /// reused by the next.
    hydrations: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// The drift repair and completeness count, refreshed off the request
    /// path (HHP-M3, [`crate::inbox_upkeep`]).
    upkeep: Arc<crate::inbox_upkeep::InboxUpkeep>,
    /// The inbox cursors' moves, announced on the inbox streams of each
    /// cursor's owner (FES-M13, [`crate::inbox_cursors`]).
    cursor_moves: crate::inbox_cursors::CursorMoves,
    /// What credential rotation did about each `login_expired` item, by item
    /// id ([`crate::login_rotation`]). Kept in memory: a restarted server
    /// rotates an item again, which moves nothing a refused switch did not.
    rotations: Arc<std::sync::Mutex<HashMap<String, ah_rest_api_contract::InboxLoginRotation>>>,
    /// The login requests credential rotation raised, by request id: the
    /// session and the item each renews ([`crate::login_rotation`]).
    rotation_logins: Arc<std::sync::Mutex<HashMap<String, (String, String)>>>,
    /// The latest question each session's agent asked, by session id: its
    /// request and its `questionPayload` (`None`: looked up, and the session
    /// recorded no question event under that request). Kept from the live
    /// events, so a polled read costs nothing more; read from the session's
    /// events once, for a live blocking question a restarted server has not
    /// seen asked ([`Self::question_payload`]).
    questions: Arc<std::sync::Mutex<HashMap<String, AskedQuestion>>>,
}

/// A session's latest question for the inbox: its request, and its
/// `questionPayload` (`None` when the session recorded no question event under
/// that request).
type AskedQuestion = (String, Option<ah_rest_api_contract::InboxQuestionPayload>);

/// A session's budget trip as the store published it.
#[derive(Debug, Clone)]
pub struct BudgetTrip {
    pub session_id: String,
    pub trip: ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent,
}

/// The channel the tracker publishes [`BudgetTrip`]s on. A broadcast, so a
/// tracker whose trips nobody reads (a server built without the coordinator)
/// keeps nothing.
#[derive(Clone)]
struct BudgetTrips(tokio::sync::broadcast::Sender<BudgetTrip>);

impl Default for BudgetTrips {
    fn default() -> Self {
        Self(tokio::sync::broadcast::channel(BUDGET_TRIP_BACKLOG).0)
    }
}

/// How many trips wait for the coordinator before the oldest is dropped (the
/// coordinator logs a lag). Trips are rare: one per paused session.
const BUDGET_TRIP_BACKLOG: usize = 1024;

impl std::fmt::Debug for InboxTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sessions = self.sessions.lock().map(|sessions| sessions.len()).unwrap_or(0);
        f.debug_struct("InboxTracker")
            .field("sessions", &sessions)
            .field("settings", &self.settings)
            .finish()
    }
}

impl SessionEventObserver for InboxTracker {
    fn observe(&self, session_id: &str, event: &SessionEvent) {
        if let SessionEvent::BudgetCircuitBreakerTripped(trip) = event {
            // No receiver is not an error: nothing coordinates pauses here.
            let _ = self.budget_trips.0.send(BudgetTrip {
                session_id: session_id.to_string(),
                trip: trip.clone(),
            });
        }
        if let SessionEvent::AgentQuestion(question) = event {
            self.questions.lock().unwrap_or_else(|poison| poison.into_inner()).insert(
                session_id.to_string(),
                (
                    String::from_utf8_lossy(&question.request).into_owned(),
                    Some(question_payload_of(question)),
                ),
            );
        }
        if !WaitFold::is_relevant(event) {
            return;
        }
        // Where the server reads each session's wait from its row
        // (`Self::read_rows`), the row's writers wake the readers: they commit
        // before the store reports the event, except on a server that keeps
        // recordings, where the recording-summary maintainer advances the row
        // a fold later and wakes them itself (`crate::recording_summaries`).
        // A tool call wakes nobody: it releases only a legacy park, which
        // the maintainer's wake covers. The folds below still follow the
        // sessions this tracker hydrated: a server whose store is wrapped by
        // one that keeps no rows reads the history path, and its tracker must
        // not freeze at its first read. A server that reads the rows hydrates
        // nothing here, so it keeps nothing.
        let rows = self.rows.load(std::sync::atomic::Ordering::SeqCst)
            && !matches!(event, SessionEvent::ToolUse(_) | SessionEvent::Thought(_));
        let mut sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        let changed = match sessions.get_mut(session_id) {
            Some(tracked) if tracked.hydrated => {
                let before = tracked.fold.waiting().cloned();
                let gates_before = tracked.fold.gates().cloned().collect::<Vec<_>>();
                let commands_before = tracked.fold.commands().cloned().collect::<Vec<_>>();
                tracked.fold.apply(event);
                tracked.fold.waiting() != before.as_ref()
                    || !tracked.fold.gates().eq(gates_before.iter())
                    || !tracked.fold.commands().eq(commands_before.iter())
            }
            Some(tracked) if tracked.loading > 0 => {
                // A history load is in flight: it may have read the store
                // before this event, so keep it for after.
                if tracked.buffered.len() == BUFFERED_EVENTS {
                    tracked.buffered.pop_front();
                }
                tracked.buffered.push_back(event.clone());
                WaitFold::parks(event) || WaitFold::touches_gates(event)
            }
            // Not read yet and no load in flight: the history the first read
            // loads holds this event. A park, or a gate's park or decision,
            // may still be a new item or one that left.
            _ => WaitFold::parks(event) || WaitFold::touches_gates(event),
        };
        drop(sessions);
        // Only a change of what some session waits on wakes the notifier, not
        // every tool call of every session.
        if changed || rows {
            self.changed.notify_waiters();
        }
    }
}

impl InboxTracker {
    /// The rotation of the `login_expired` item `item_id`: what rotation
    /// recorded, or `rotating` before it has an outcome.
    pub fn rotation_of(&self, item_id: &str) -> ah_rest_api_contract::InboxLoginRotation {
        self.rotations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(item_id)
            .cloned()
            .unwrap_or_else(|| ah_rest_api_contract::InboxLoginRotation {
                outcome: "rotating".to_string(),
                reason: None,
                login_request_id: None,
                actions: Vec::new(),
            })
    }

    /// Remember that rotation raised login request `request_id` to renew the
    /// login of `session_id`, whose wait is `item_id`.
    pub fn expect_rotation_login(&self, request_id: &str, session_id: &str, item_id: &str) {
        self.rotation_logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                request_id.to_string(),
                (session_id.to_string(), item_id.to_string()),
            );
    }

    /// The session and item of the rotation login request `request_id`,
    /// forgotten as they are returned; `None` for any other request.
    pub fn take_rotation_login(&self, request_id: &str) -> Option<(String, String)> {
        self.rotation_logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(request_id)
    }

    /// Record what rotation did about `item_id`, and wake the inbox's readers.
    pub fn set_rotation(&self, item_id: &str, rotation: ah_rest_api_contract::InboxLoginRotation) {
        self.rotations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(item_id.to_string(), rotation);
        self.changed.notify_waiters();
    }

    /// The `questionPayload` of the question `session_id`'s agent parked
    /// under `request`: from the question events this tracker saw, or, for a
    /// question a running agent is blocked on (`live`) that it did not see
    /// asked (a restarted server), from the session's events, read once and
    /// kept. `None` when the session recorded no question under `request`.
    pub(crate) async fn question_payload(
        &self,
        state: &AppState,
        session_id: &str,
        request: &str,
        live: bool,
    ) -> Option<ah_rest_api_contract::InboxQuestionPayload> {
        let known = self
            .questions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(session_id)
            .filter(|(asked, _)| asked == request)
            .map(|(_, payload)| payload.clone());
        if let Some(payload) = known {
            return payload;
        }
        if !live {
            return None;
        }
        let events = state.session_store.get_session_events(session_id).await.ok()?;
        let payload = events.iter().rev().find_map(|event| match event {
            SessionEvent::AgentQuestion(question) if question.request == request.as_bytes() => {
                Some(question_payload_of(question))
            }
            _ => None,
        });
        let mut questions = self.questions.lock().unwrap_or_else(|poison| poison.into_inner());
        // A question asked while the events were read is the newer one.
        if questions.get(session_id).is_none_or(|(asked, _)| asked == request) {
            questions.insert(
                session_id.to_string(),
                (request.to_string(), payload.clone()),
            );
        }
        payload
    }

    /// A tracker with `settings`.
    pub fn new(settings: InboxSettings) -> Self {
        Self {
            settings: Arc::new(settings),
            ..Self::default()
        }
    }

    /// Watch `store`: every event it publishes reaches the tracker. Returns
    /// whether the store supports observers.
    pub fn watch_store(&self, store: &Arc<dyn crate::models::SessionStore>) -> bool {
        // Mark it first, so no event the store reports before the call
        // returns finds the tracker unwired; a store that takes no observers
        // leaves it unwired, folding the history on every read.
        self.watching.store(true, std::sync::atomic::Ordering::SeqCst);
        let observed =
            store.add_event_observer(Arc::new(self.clone()) as Arc<dyn SessionEventObserver>);
        self.watching.store(observed, std::sync::atomic::Ordering::SeqCst);
        observed
    }

    pub fn settings(&self) -> &InboxSettings {
        &self.settings
    }

    /// Every budget trip the watched store publishes from now on.
    pub fn budget_trips(&self) -> tokio::sync::broadcast::Receiver<BudgetTrip> {
        self.budget_trips.0.subscribe()
    }

    /// Resolves at the next event that can change what a session waits on.
    pub fn changed(&self) -> tokio::sync::futures::Notified<'_> {
        self.changed.notified()
    }

    /// The signal [`Self::changed`] waits on, for a writer of the persisted
    /// wait state outside the session store's event reports (the
    /// recording-summary maintainer, the backfill) to wake the inbox's
    /// readers when it changes what a session waits on.
    pub fn change_signal(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.changed)
    }

    /// The inbox cursors' moves (FES-M13): the cursor routes publish each
    /// move, and every inbox stream follows its caller's.
    pub fn cursor_moves(&self) -> &crate::inbox_cursors::CursorMoves {
        &self.cursor_moves
    }

    /// Read each session's wait from its persisted row from now on
    /// ([`crate::wait_state`]): every wait-relevant event but a tool call
    /// wakes [`Self::changed`], and the tracker hydrates no session for the
    /// inbox, so it keeps no fold (milestone M16). Set on a single-user server whose store keeps
    /// the rows ([`crate::wait_state::rows_kept`]); a multi-tenant server
    /// keeps the folds, as before the rows existed.
    pub fn read_rows(&self) {
        self.rows.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether `session_id` still has to be hydrated from its history.
    pub fn needs_history(&self, session_id: &str) -> bool {
        if !self.watching.load(std::sync::atomic::Ordering::SeqCst) {
            return true;
        }
        let sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        !sessions.get(session_id).is_some_and(|tracked| tracked.hydrated)
    }

    /// What `session_id` waits on, hydrating it from `history` first if
    /// the tracker has not done so.
    ///
    /// A read that finds another read hydrating the session waits for that
    /// hydration and does not call `history`: decoding a long recording
    /// twice is what made two overlapping cold reads of the hub's inbox take
    /// twice as long (module docs). If the read it waited for was cancelled,
    /// the session is still not hydrated and this read loads it.
    pub async fn waiting<F, Fut>(&self, session_id: &str, history: F) -> Option<Waiting>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Vec<SessionEvent>>,
    {
        if !self.needs_history(session_id) {
            return self.hydrated_waiting(session_id);
        }
        if !self.watching.load(std::sync::atomic::Ordering::SeqCst) {
            return WaitFold::of(&history().await).waiting().cloned();
        }
        let gate = Arc::clone(
            self.hydrations
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .entry(session_id.to_string())
                .or_default(),
        );
        // Held until this read's hydration is recorded (or the read is
        // dropped, which releases it to the next reader).
        let _hydrating = gate.lock().await;
        if !self.needs_history(session_id) {
            self.forget_hydration_gate(session_id);
            return self.hydrated_waiting(session_id);
        }
        // Announce the load before it reads, so a live event that races it
        // is buffered rather than lost.
        self.sessions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry(session_id.to_string())
            .or_default()
            .loading += 1;
        // A read dropped during the load (a client that went away) takes its
        // load back, so the session's buffer is cleared again once no load
        // is in flight.
        let mut in_flight = LoadInFlight {
            sessions: &self.sessions,
            session_id,
            armed: true,
        };
        let history = history().await;
        in_flight.armed = false;
        let mut sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        let tracked = sessions.entry(session_id.to_string()).or_default();
        tracked.loading = tracked.loading.saturating_sub(1);
        if !tracked.hydrated {
            let mut fold = WaitFold::of(&history);
            for event in &tracked.buffered {
                fold.apply(event);
            }
            tracked.fold = fold;
            tracked.hydrated = true;
        }
        if tracked.loading == 0 {
            tracked.buffered.clear();
        }
        let waiting = tracked.fold.waiting().cloned();
        drop(sessions);
        // Hydrated: later reads take the fold without the gate. A reader
        // already queued on it holds its own handle and finds the session
        // hydrated once it gets the gate.
        self.forget_hydration_gate(session_id);
        waiting
    }

    /// Drop `session_id`'s hydration gate: the session is hydrated, so no
    /// later read takes it.
    fn forget_hydration_gate(&self, session_id: &str) {
        self.hydrations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(session_id);
    }

    /// The gates a session's broker parked and has not answered
    /// ([`WaitFold::gates`]): from the hydrated fold, else from `history`
    /// (which a caller that just asked [`Self::waiting`] has loaded already).
    pub async fn gates<F, Fut>(&self, session_id: &str, history: F) -> Vec<GateWait>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Vec<SessionEvent>>,
    {
        let hydrated = {
            let sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
            sessions
                .get(session_id)
                .filter(|tracked| tracked.hydrated)
                .map(|tracked| tracked.fold.gates().cloned().collect::<Vec<_>>())
        };
        match hydrated {
            Some(gates) => gates,
            None => WaitFold::of(&history().await).gates().cloned().collect(),
        }
    }

    /// The commands `session_id`'s agent handed to a person that are still
    /// with the person ([`WaitFold::commands`]): from the hydrated fold, else
    /// from `history`.
    pub async fn commands<F, Fut>(&self, session_id: &str, history: F) -> Vec<HandedCommand>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Vec<SessionEvent>>,
    {
        let hydrated = {
            let sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
            sessions
                .get(session_id)
                .filter(|tracked| tracked.hydrated)
                .map(|tracked| tracked.fold.commands().cloned().collect::<Vec<_>>())
        };
        match hydrated {
            Some(commands) => commands,
            None => WaitFold::of(&history().await).commands().cloned().collect(),
        }
    }

    /// What a hydrated `session_id` waits on, from its kept fold.
    fn hydrated_waiting(&self, session_id: &str) -> Option<Waiting> {
        let sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        sessions.get(session_id).and_then(|tracked| tracked.fold.waiting().cloned())
    }

    /// Every hydrated session that waits now, with what it waits on.
    pub fn waiting_sessions(&self) -> Vec<(String, Waiting)> {
        let sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        sessions
            .iter()
            .filter(|(_, tracked)| tracked.hydrated)
            .filter_map(|(id, tracked)| tracked.fold.waiting().map(|w| (id.clone(), w.clone())))
            .collect()
    }
}

/// A history load [`InboxTracker::waiting`] announced in its session's
/// `loading`; dropped while armed (the read was cancelled mid-load), it
/// withdraws the announcement, as the completed load does.
struct LoadInFlight<'a> {
    sessions: &'a Mutex<HashMap<String, Tracked>>,
    session_id: &'a str,
    armed: bool,
}

impl Drop for LoadInFlight<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut sessions = self.sessions.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(tracked) = sessions.get_mut(self.session_id) {
            tracked.loading = tracked.loading.saturating_sub(1);
            if tracked.loading == 0 {
                tracked.buffered.clear();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The served inbox

/// What the response needs of a ranked item's session besides the
/// selector's inputs.
struct ItemContext {
    /// The item's session; `None` for an item no session raised (a note).
    session: Option<InboxSessionSummary>,
    question: Option<String>,
    cache_warmth: Option<SessionCacheWarmth>,
    /// The request the agent parked under ([`Waiting::request_id`]).
    request_id: Option<String>,
    /// The session's status when the inbox was read; `None` without one.
    status: Option<ah_rest_api_contract::SessionStatus>,
    /// The session's Manager role, when it is one of the Manager's own
    /// ([`crate::manager_session::MANAGER_ROLE_LABEL`]).
    manager_role: Option<String>,
    /// The credential rotation of a `login_expired` item.
    rotation: Option<ah_rest_api_contract::InboxLoginRotation>,
    /// The session's `manager` block, when the read holds it.
    manager: Option<ah_rest_api_contract::ManagerRequest>,
    /// The budget approval of a `budget_approval_required` item.
    budget: Option<ah_rest_api_contract::InboxBudgetApproval>,
    /// The gate of a security approval.
    security: Option<ah_rest_api_contract::InboxSecurityApproval>,
    /// The AREQ of an AREQ approval.
    areq: Option<ah_rest_api_contract::InboxAreqApproval>,
    /// The command of an `interactive_command` item.
    command: Option<ah_rest_api_contract::InboxInteractiveCommand>,
    /// An ended turn's last agent message.
    last_message: Option<String>,
    /// The note of an `unreviewed_note` item.
    note: Option<ah_rest_api_contract::InboxNote>,
    /// The call of a `call_verdict` item.
    call: Option<ah_rest_api_contract::InboxCallVerdict>,
    /// The task of an `async_feedback` item whose request names no session,
    /// and that task's title ([`FeedbackOrigin::Task`]); `None` otherwise.
    task: Option<(String, Option<String>)>,
    /// The question a `blocked_question` item's agent asked, as its question
    /// event carried it ([`InboxTracker::question_payload`]).
    question_payload: Option<ah_rest_api_contract::InboxQuestionPayload>,
}

/// An item that is not a session's own wait, listed beside it on one of the
/// caller's sessions (`specs/Inbox-Prioritization.md` § Inbox Items):
///
/// - a sudo or egress gate parked for a person, a `security_approval`; the
///   gates live in the sudo and domain approval bridges
///   (`crate::sudo_approvals`, `crate::domain_approvals`);
/// - an AREQ the Manager proposed, an `areq_approval`, on the Manager
///   session behind it; the proposals live in the AREQ ledger.
struct SideItem {
    session: Session,
    kind: ah_inbox::InboxItemKind,
    priority: ah_domain_types::SessionPriority,
    request_id: Option<String>,
    security: Option<ah_rest_api_contract::InboxSecurityApproval>,
    areq: Option<ah_rest_api_contract::InboxAreqApproval>,
    command: Option<ah_rest_api_contract::InboxInteractiveCommand>,
    since: DateTime<Utc>,
}

/// One session paused on a tripped cap, before the sessions paused on the
/// same cap are folded into one item.
struct BudgetMember {
    session: Session,
    waiting: Waiting,
    pause: ah_rest_api_contract::BudgetPauseState,
    campaign: Option<String>,
    cache_warmth: Option<SessionCacheWarmth>,
}

/// The inbox ranked at the server clock's now, each item with what the
/// response needs of its session.
struct RankedInbox {
    items: Vec<(RankedItem, ItemContext)>,
    now: DateTime<Utc>,
    next_change_at: Option<DateTime<Utc>>,
    /// How complete the persisted wait state is (`GET /api/v1/inbox`'s
    /// `backfill` and `unknown`); `None` on a server that keeps none.
    completeness: Option<ah_local_db::WaitStateProgress>,
    /// The tags of each pending feedback request the read listed, by request
    /// id: an item whose `requestId` names one carries its tags
    /// ([`item_tags`]).
    tags_by_request: HashMap<String, Vec<String>>,
}

/// The tags an item carries (`specs/Agent-Feedback.md` § Tags): those of the
/// feedback request behind an `async_feedback` item, or behind a
/// `blocked_question` parked under a feedback request's id; none for any other
/// item, whose `requestId` (a gate's, a permission's) names no feedback
/// request.
fn item_tags(item: &InboxItem, tags_by_request: &HashMap<String, Vec<String>>) -> Vec<String> {
    if !matches!(
        item.kind,
        InboxItemKind::AsyncFeedback | InboxItemKind::BlockedQuestion
    ) {
        return Vec::new();
    }
    item.request_id
        .as_ref()
        .and_then(|request| tags_by_request.get(request))
        .cloned()
        .unwrap_or_default()
}

/// The inbox of the sessions `org_id` (and `team`) may see, narrowed by
/// `filters` as the session list narrows by them, ordered at the server
/// clock's now.
pub async fn inbox_for(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
) -> anyhow::Result<InboxResponse> {
    Box::pin(caller_inbox_for(
        state,
        filters,
        org_id,
        team,
        allow_unscoped,
        None,
    ))
    .await
}

/// [`inbox_for`] as a caller reads it (`GET /api/v1/inbox`, its stream, its
/// cursors): with the caller's unreviewed notes when `notes` names whose
/// ([`NoteReader`]; `None` lists none). The other readers of the inbox (the
/// evaluation scheduler, a claim's check, the expiry notices) read the
/// sessions' items alone: a note is the user's, and no Manager acts on it.
pub(crate) async fn caller_inbox_for(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
    notes: Option<&NoteReader>,
) -> anyhow::Result<InboxResponse> {
    let (notes, verdicts) = match notes {
        Some(reader) => (
            caller_notes(filters, org_id, team, reader).await,
            caller_call_verdicts(state, filters, org_id, team),
        ),
        None => (Vec::new(), Vec::new()),
    };
    // Pending feedback requests are the caller's items whichever reader
    // asks (a claim's check reads them too), but not the sessions' waits:
    // their agents keep working, so [`ranked_inbox`] leaves them out.
    let feedback = caller_async_feedback(state, filters, org_id, team, allow_unscoped).await?;
    let ranked = ranked_inbox_with_notes(
        state,
        filters,
        org_id,
        team,
        allow_unscoped,
        CallerItems {
            notes,
            verdicts,
            feedback,
        },
    )
    .await?;
    let (backfill, unknown) = match ranked.completeness {
        Some(progress) => (
            (progress.done < progress.total).then_some(ah_rest_api_contract::InboxBackfill {
                done: progress.done,
                total: progress.total,
            }),
            progress.unknown,
        ),
        None => (None, 0),
    };
    let now_ms =
        u64::try_from(state.cache_warmth.clock().now().timestamp_millis()).unwrap_or_default();
    let mut dispositions = if ranked.items.is_empty() {
        HashMap::new()
    } else {
        manager_dispositions(state).await
    };
    let tags_by_request = ranked.tags_by_request;
    Ok(InboxResponse {
        items: ranked
            .items
            .into_iter()
            .map(|(item, context)| {
                let mut item = wire_item(item, context);
                item.manager_composing = manager_composing(state, &item.id, now_ms);
                item.manager_disposition = dispositions.remove(&item.id);
                item.tags = item_tags(&item, &tags_by_request);
                item
            })
            .collect(),
        generated_at: ranked.now,
        next_change_at: ranked.next_change_at,
        degraded: Vec::new(),
        backfill,
        unknown,
        cursor: None,
    })
}

/// Whether `item_id` is an item of the inbox [`inbox_for`] would list for
/// these arguments: what a claim checks (`POST` and `DELETE
/// /api/v1/inbox/items/{itemId}/claim`).
///
/// Hub Hot-Path Performance HHP-M3 (L7): an item id names its session and
/// the start of its wait (`{session}@{ms}`, [`Waiting::item_id`]), so on a
/// server that keeps wait-state rows, with the roster seeded, only that
/// session's row and its roster entry are read: the item waits when the row,
/// re-projected with the session's stored status, waits since that
/// instant, and the session is one the caller's inbox lists. A wait on a
/// budget cap is folded with the other sessions paused on that cap into one
/// item named after one of them, which only the whole inbox decides; it,
/// and a session the roster does not hold, are answered by the whole inbox,
/// as every item was before.
pub async fn item_waits(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
    item_id: &str,
) -> anyhow::Result<bool> {
    let whole_inbox = || async {
        let inbox = Box::pin(inbox_for(state, filters, org_id, team, allow_unscoped)).await?;
        anyhow::Ok(inbox.items.iter().any(|item| item.id == item_id))
    };
    // A feedback request that names no session (`feedback:<requestId>`, q6)
    // has no session to read: only the whole inbox lists it.
    if item_id.starts_with(FEEDBACK_ITEM_PREFIX) {
        return whole_inbox().await;
    }
    let Some(session_id) = crate::inbox_claims::item_session(item_id) else {
        return Ok(false);
    };
    let roster = state.session_store.active_sessions().filter(|topics| topics.roster.is_seeded());
    // A gate parked on the session, or an AREQ proposed behind it, is listed
    // beside its own wait, which the session's row does not hold: only the
    // whole inbox says whether the item is one of those.
    if has_parked_gate(state, session_id) || behind_a_proposal(state, org_id, session_id).await {
        return whole_inbox().await;
    }
    // So is a pending feedback request the session sent: its
    // `async_feedback` item is listed beside the session's own wait.
    if asks_for_feedback(state, org_id, session_id).await? {
        return whole_inbox().await;
    }
    let (true, Some(topics)) = (crate::wait_state::rows_kept(state), roster) else {
        return whole_inbox().await;
    };
    let ids = [session_id.to_string()];
    let Some(answered) = Box::pin(crate::roster::inbox_sessions(
        state,
        &topics,
        &ids,
        filters,
        org_id,
        team,
        allow_unscoped,
    ))
    .await?
    else {
        return whole_inbox().await;
    };
    if !answered.missing.is_empty() {
        return whole_inbox().await;
    }
    let Some(session) = answered.sessions.first() else {
        // Out of the caller's scope or filters: not in its inbox.
        return Ok(false);
    };
    if crate::manager_session::is_feed_session(&session.task.labels) {
        return Ok(false);
    }
    let Some(record) = ah_local_db::SessionWaitStateStore::get(state.db.pool(), session_id).await?
    else {
        return Ok(false);
    };
    let Some(waiting) =
        crate::wait_state::waiting_at_status(&record, answered.stored_status.get(session_id))
    else {
        return Ok(false);
    };
    if waiting.budget.is_some() {
        return whole_inbox().await;
    }
    Ok(waiting.item_id(session_id) == item_id)
}

/// Whether `session_id` has a pending feedback request, whose
/// `async_feedback` item the session's own wait row does not hold.
async fn asks_for_feedback(
    state: &AppState,
    org_id: &str,
    session_id: &str,
) -> anyhow::Result<bool> {
    let tenant = ah_local_db::TenantContext::new(ah_local_db::TenantId::new(org_id)?);
    let pending = ah_local_db::FeedbackRequestStore::for_database(state.db.as_ref(), &tenant)
        .list_as_read(&ah_local_db::FeedbackRequestFilter {
            status: Some(ah_local_db::FeedbackStatus::Pending),
            session_id: Some(session_id.to_string()),
            limit: Some(1),
            ..ah_local_db::FeedbackRequestFilter::default()
        })
        .await?;
    Ok(!pending.is_empty())
}

/// One session that waits, with what the ranking needs of it.
struct WaitingSession {
    session: Session,
    waiting: Waiting,
    cache_warmth: Option<SessionCacheWarmth>,
}

/// The inbox's sessions, each with what it waits on, ranked. A single-user
/// server that keeps each session's wait state reads the rows
/// ([`waiting_sessions_from_rows`]); any other folds each session's history
/// through the tracker ([`waiting_sessions_from_history`]).
async fn ranked_inbox(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
) -> anyhow::Result<RankedInbox> {
    Box::pin(ranked_inbox_with_notes(
        state,
        filters,
        org_id,
        team,
        allow_unscoped,
        CallerItems::default(),
    ))
    .await
}

/// [`ranked_inbox`], with the caller's unreviewed notes ranked among the
/// sessions' items ([`note_item`]).
/// The caller's items that are neither a session's own wait nor a side item
/// on one: its unreviewed notes, its call verdicts and its pending feedback
/// requests. A reader that is not the caller's ([`ranked_inbox`]) has none.
#[derive(Default)]
struct CallerItems {
    notes: Vec<crate::voice_notes::NoteRecord>,
    verdicts: Vec<(InboxCandidate, ItemContext)>,
    feedback: Vec<FeedbackItem>,
}

async fn ranked_inbox_with_notes(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
    caller: CallerItems,
) -> anyhow::Result<RankedInbox> {
    let CallerItems {
        notes,
        verdicts,
        feedback,
    } = caller;
    if crate::wait_state::rows_kept(state) {
        // The completeness count counts every session, which no poll should
        // pay for once every row is complete: the upkeep keeps it off the
        // request path then (HHP-M3, [`crate::inbox_upkeep`]).
        let progress = state.inbox.upkeep.progress(state.db.pool()).await;
        // Boxed: these futures are large, and a debug build polls them on
        // stacks near their limit (the evaluation scheduler's, a test's).
        let (waiting, cold, drifted) = Box::pin(waiting_sessions_from_rows(
            state,
            filters,
            org_id,
            team,
            allow_unscoped,
        ))
        .await?;
        let mut side = security_gates(state, filters, org_id, team, allow_unscoped).await?;
        side.extend(side_items_from_rows(state, filters, org_id, team, allow_unscoped).await?);
        side.extend(areq_approvals(state, filters, org_id, team, allow_unscoped).await?);
        let mut ranked =
            rank_waiting_sessions(state, waiting, side, notes, verdicts, feedback).await;
        ranked.completeness = progress;
        // The sessions whose cache-warmth estimate is not hydrated are
        // hydrated in the background, queued once the answer is ranked so
        // their history reads do not compete with this read.
        for session_id in cold {
            state.cache_warmth.warmth_or_queue_hydration(&session_id);
        }
        // The rows read re-projected are written once the answer is ranked
        // too ([`crate::wait_state::drifted_waits`]).
        crate::wait_state::catch_up_in_background(state.db.pool(), drifted);
        return Ok(ranked);
    }
    let (waiting, gate_items) =
        waiting_sessions_from_history(state, filters, org_id, team, allow_unscoped).await?;
    let mut side = security_gates(state, filters, org_id, team, allow_unscoped).await?;
    side.extend(gate_items);
    side.extend(areq_approvals(state, filters, org_id, team, allow_unscoped).await?);
    Ok(rank_waiting_sessions(state, waiting, side, notes, verdicts, feedback).await)
}

/// The item of one unreviewed rough note (`specs/Inbox-Prioritization.md`
/// § Inbox Items, `unreviewed_note`; `specs/REST-Service/API.md` § Inbox):
/// `note:<note id>`, no session, at the priority `[voice.notes]
/// inbox_priority` gave it when the note was stored, entered at its capture.
/// No agent waits on it, so it has no warmth and is never boosted.
fn note_item(note: crate::voice_notes::NoteRecord) -> (InboxCandidate, ItemContext) {
    use ah_domain_types::SessionPriority;
    let priority = match note.inbox_priority {
        ah_voice::NoteInboxPriority::Low => SessionPriority::Low,
        ah_voice::NoteInboxPriority::Normal => SessionPriority::Normal,
        ah_voice::NoteInboxPriority::High => SessionPriority::High,
    };
    let candidate = InboxCandidate {
        id: format!("{NOTE_ITEM_PREFIX}{}", note.id),
        session_id: None,
        kind: ah_inbox::InboxItemKind::UnreviewedNote,
        priority,
        entered_at: note.captured_at,
        warmth: None,
        live_blocking: false,
    };
    let context = ItemContext {
        session: None,
        question: None,
        cache_warmth: None,
        request_id: None,
        status: None,
        manager_role: None,
        manager: None,
        budget: None,
        security: None,
        areq: None,
        command: None,
        last_message: None,
        note: Some(ah_rest_api_contract::InboxNote {
            excerpt: note.transcript.as_deref().and_then(note_excerpt),
            id: note.id,
            captured_at: note.captured_at,
            surface: note.surface,
        }),
        call: None,
        task: None,
        rotation: None,
        question_payload: None,
    };
    (candidate, context)
}

/// An unreviewed note's item id is `note:` and the note's id (a UUID, so it
/// never reads as `<session>@<enteredAt>`).
pub(crate) const NOTE_ITEM_PREFIX: &str = "note:";

/// The start of a note's transcript, at most
/// [`ah_rest_api_contract::INBOX_NOTE_EXCERPT_CHARS`] characters, its
/// whitespace runs made single spaces; cut short with `…` when longer.
/// `None` for a transcript with no text.
pub(crate) fn note_excerpt(transcript: &str) -> Option<String> {
    let flat = transcript.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return None;
    }
    let limit = ah_rest_api_contract::INBOX_NOTE_EXCERPT_CHARS;
    if flat.chars().count() <= limit {
        return Some(flat);
    }
    let mut cut: String = flat.chars().take(limit - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    Some(cut)
}

/// How an item no agent waits on is named before its explanation ("Note ·
/// <its transcript's start>"; `specs/Inbox-Prioritization.md` § Inbox Items,
/// "What it shows").
fn sessionless_name(context: &ItemContext) -> Option<String> {
    if let Some(call) = &context.call {
        return Some(format!("Call verdict · {}", call.title));
    }
    // A feedback request with no session is named by its task, which is all
    // the item carries in place of a session.
    if let Some((task_id, title)) = &context.task {
        return Some(format!(
            "Feedback · {}",
            title.as_deref().unwrap_or(task_id)
        ));
    }
    let note = context.note.as_ref()?;
    Some(match &note.excerpt {
        Some(excerpt) => format!("Note · {excerpt}"),
        None => "Note · couldn't transcribe".to_string(),
    })
}

/// Whose unreviewed notes a read of the inbox lists: the caller's, on a read
/// with no filter but the caller's own organization, and no team
/// (`specs/REST-Service/API.md` § Inbox, `unreviewed_note`: "listed to the user
/// who captured the note, on a read with no filter or with that user's
/// `org_id` … A read with a `project_id` filter, or scoped to a team, does not
/// list it").
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NoteReader {
    /// Whose notes the caller reaches
    /// ([`crate::handlers::voice_notes::note_caller`]).
    pub caller: crate::handlers::voice_notes::NoteCaller,
}

/// The caller's unreviewed notes for this read, oldest first; none when the
/// read is filtered to a project, scoped to a team, or names another
/// organization. A notes directory that cannot be read lists none, and says
/// so in the log: the sessions' items are served whatever the notes do.
async fn caller_notes(
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    reader: &NoteReader,
) -> Vec<crate::voice_notes::NoteRecord> {
    let other_org = filters.org_id.as_deref().is_some_and(|org| org != org_id);
    if filters.project_id.is_some() || team.is_some() || other_org {
        return Vec::new();
    }
    let Some(root) = crate::voice_notes::default_root() else {
        return Vec::new();
    };
    let store = crate::voice_notes::NoteStore::for_org(&root, org_id);
    // A caller with no user (a service token on a hub with users) has none.
    let Some(user) = reader.caller.record_user().map(|user| user.map(str::to_string)) else {
        return Vec::new();
    };
    let read = tokio::task::spawn_blocking(move || {
        store.list_of(crate::voice_notes::NoteFilter::Unreviewed, user.as_deref())
    })
    .await;
    match read {
        Ok(Ok(notes)) => notes,
        Ok(Err(error)) => {
            tracing::warn!(%error, "inbox: the unreviewed notes could not be read; the inbox lists none");
            Vec::new()
        }
        Err(error) => {
            tracing::warn!(%error, "inbox: reading the unreviewed notes failed; the inbox lists none");
            Vec::new()
        }
    }
}

/// The caller's calls' verdicts that wait to be confirmed, as `call_verdict`
/// items (`specs/Inbox-Prioritization.md` § Inbox Items; `specs/REST-Service/
/// API.md` § Inbox): `verdict:<callId>`, or `verdict:<callId>/<n>` for an item
/// of an inbox voice mode call; no session; `normal`; entered when the engine
/// wrote the verdict. Listed as the caller's notes are: on a read with no
/// project filter and no team, in the caller's organization. No agent waits
/// on one, so it has no warmth and is never boosted; only the user acts on it.
fn caller_call_verdicts(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
) -> Vec<(InboxCandidate, ItemContext)> {
    let other_org = filters.org_id.as_deref().is_some_and(|org| org != org_id);
    if filters.project_id.is_some() || team.is_some() || other_org {
        return Vec::new();
    }
    state
        .voice_rings
        .engine
        .verdicts_to_confirm(org_id)
        .into_iter()
        .map(|(call_id, title, verdict)| {
            let id = if verdict.n == 1 {
                format!("{CALL_VERDICT_ITEM_PREFIX}{call_id}")
            } else {
                format!("{CALL_VERDICT_ITEM_PREFIX}{call_id}/{}", verdict.n)
            };
            let candidate = InboxCandidate {
                id,
                session_id: None,
                kind: ah_inbox::InboxItemKind::CallVerdict,
                priority: ah_domain_types::SessionPriority::Normal,
                entered_at: verdict.written_at,
                warmth: None,
                live_blocking: false,
            };
            let context = ItemContext {
                session: None,
                question: None,
                cache_warmth: None,
                request_id: None,
                status: None,
                manager_role: None,
                manager: None,
                budget: None,
                security: None,
                areq: None,
                command: None,
                last_message: None,
                note: None,
                call: Some(ah_rest_api_contract::InboxCallVerdict {
                    call_id,
                    n: verdict.n,
                    title,
                }),
                task: None,
                rotation: None,
                question_payload: None,
            };
            (candidate, context)
        })
        .collect()
}

/// A call verdict's item id is `verdict:` and the call's id
/// (Inbox-Prioritization.md, "Its identity is fixed at its origin").
pub(crate) const CALL_VERDICT_ITEM_PREFIX: &str = "verdict:";

/// Rank-ready items of the caller's pending feedback requests, added after
/// the sessions' own items so their ids are known
/// (`specs/Inbox-Prioritization.md` § How the server serves it):
///
/// - a request its session is held on (a blocking question that arrived as a
///   feedback request, parked under the request's id) is already that
///   session's item, whose `requestId` names it, and is not listed again;
/// - a request with a session is `<sessionId>@<createdAt ms>`; when another
///   item of that session already has that id, the milliseconds move forward
///   until it is free, as for the session's side items, so the id keeps its
///   form and still names its session;
/// - a request with no session is `feedback:<requestId>`, at the default
///   priority, carrying its task.
///
/// Its agent keeps working, so no item has a warmth or a cache boost.
fn place_feedback_items(
    feedback: Vec<FeedbackItem>,
    candidates: &mut Vec<InboxCandidate>,
    contexts: &mut HashMap<String, ItemContext>,
) {
    for item in feedback {
        let (id, session_id, priority, context) = match item.origin {
            FeedbackOrigin::Session(session) => {
                let held = contexts.values().any(|context| {
                    context.request_id.as_deref() == Some(item.request_id.as_str())
                        && context.session.as_ref().is_some_and(|held| held.id == session.id)
                });
                if held {
                    continue;
                }
                let mut ms = item.since.timestamp_millis();
                while contexts.contains_key(&format!("{}@{ms}", session.id)) {
                    ms += 1;
                }
                let context = ItemContext {
                    session: Some(summary(&session)),
                    question: Some(item.question),
                    cache_warmth: None,
                    request_id: Some(item.request_id),
                    status: Some(session.status.clone()),
                    manager_role: session
                        .task
                        .labels
                        .get(crate::manager_session::MANAGER_ROLE_LABEL)
                        .cloned(),
                    manager: None,
                    budget: None,
                    security: None,
                    areq: None,
                    command: None,
                    last_message: None,
                    note: None,
                    call: None,
                    task: None,
                    rotation: None,
                    question_payload: None,
                };
                (
                    format!("{}@{ms}", session.id),
                    Some(session.id.clone()),
                    session.priority,
                    context,
                )
            }
            FeedbackOrigin::Task(task_id, title) => {
                let context = ItemContext {
                    session: None,
                    question: Some(item.question),
                    cache_warmth: None,
                    request_id: Some(item.request_id.clone()),
                    status: None,
                    manager_role: None,
                    manager: None,
                    budget: None,
                    security: None,
                    areq: None,
                    command: None,
                    last_message: None,
                    note: None,
                    call: None,
                    task: Some((task_id, title)),
                    rotation: None,
                    question_payload: None,
                };
                (
                    format!("{FEEDBACK_ITEM_PREFIX}{}", item.request_id),
                    None,
                    ah_domain_types::SessionPriority::default(),
                    context,
                )
            }
        };
        candidates.push(InboxCandidate {
            id: id.clone(),
            session_id,
            kind: ah_inbox::InboxItemKind::AsyncFeedback,
            priority,
            entered_at: item.since,
            warmth: None,
            live_blocking: false,
        });
        contexts.insert(id, context);
    }
}

/// The id of an `async_feedback` item whose request names no session is
/// `feedback:` and the request's id: no session can carry it
/// (`specs/Inbox-Prioritization.md` § How the server serves it). It has no
/// `@`, so [`crate::inbox_claims::item_session`] reads no session from it.
pub(crate) const FEEDBACK_ITEM_PREFIX: &str = "feedback:";

/// Where an `async_feedback` item belongs.
enum FeedbackOrigin {
    /// The session the request names, as the caller's session list scopes it.
    Session(Box<Session>),
    /// A request that names no session: its task's id and title.
    Task(String, Option<String>),
}

/// A pending feedback request the caller may see, before it is ranked
/// (`specs/Inbox-Prioritization.md` § How the server serves it, the
/// `async_feedback` item).
struct FeedbackItem {
    request_id: String,
    since: chrono::DateTime<chrono::Utc>,
    question: String,
    origin: FeedbackOrigin,
    /// The request's tags (`specs/Agent-Feedback.md` § Tags).
    tags: Vec<String>,
}

/// How many pending requests one read lists. The inbox has no pages, so this
/// is the store's own ceiling on a listing
/// ([`ah_local_db::FeedbackRequestFilter::limit`]).
const FEEDBACK_ITEMS_MAX: i64 = 10_000;

/// The caller's pending feedback requests, each an `async_feedback` item
/// (`specs/Inbox-Prioritization.md` § How the server serves it):
///
/// - a request that names a session is listed when the caller's session list
///   lists that session (its scoping, as for a gate), and not when the
///   session was dismissed or is a Manager's feed;
/// - a request that names none is listed when the caller may read its task,
///   as `GET /api/v1/tasks` scopes it. A read filtered to a project lists
///   none of them, since a task records no project, and nor does a read
///   naming another organization;
/// - a request past its `expiresAt` is not listed: it has expired, and an
///   answer to it is refused, before the store marks it `expired`.
///
/// A server lists the requests it holds; a fleet's inbox carries them as any
/// other item.
async fn caller_async_feedback(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
) -> anyhow::Result<Vec<FeedbackItem>> {
    if filters.org_id.as_deref().is_some_and(|org| org != org_id) {
        return Ok(Vec::new());
    }
    let tenant = ah_local_db::TenantContext::new(ah_local_db::TenantId::new(org_id)?);
    let requests = ah_local_db::FeedbackRequestStore::for_database(state.db.as_ref(), &tenant)
        .list_as_read(&ah_local_db::FeedbackRequestFilter {
            status: Some(ah_local_db::FeedbackStatus::Pending),
            task_id: filters.task_id.clone(),
            limit: Some(FEEDBACK_ITEMS_MAX),
            ..ah_local_db::FeedbackRequestFilter::default()
        })
        .await?
        .into_iter()
        .filter(|request| !crate::feedback_channels::is_past_expiry(request))
        .collect::<Vec<_>>();
    if requests.is_empty() {
        return Ok(Vec::new());
    }

    let mut session_ids: Vec<String> =
        requests.iter().filter_map(|request| request.session_id.clone()).collect();
    session_ids.sort();
    session_ids.dedup();
    let sessions: HashMap<String, Session> = if session_ids.is_empty() {
        HashMap::new()
    } else {
        state
            .session_store
            .sessions_by_ids_for_team(&session_ids, filters, org_id, team, allow_unscoped)
            .await?
            .into_iter()
            .filter(|session| {
                !dismisses(&session.status)
                    && !crate::manager_session::is_feed_session(&session.task.labels)
            })
            .map(|session| (session.id.clone(), session))
            .collect()
    };

    let team_id = team.map(ah_local_db::TeamId::new).transpose()?;
    let tasks = ah_local_db::TaskStore::for_database(state.db.as_ref(), &tenant).with_team(team_id);
    let mut task_titles: HashMap<String, Option<Option<String>>> = HashMap::new();
    let mut items = Vec::new();
    for request in requests {
        let Ok(since) = crate::feedback_channels::parse_feedback_timestamp(&request.created_at)
        else {
            tracing::warn!(
                request_id = %request.id,
                created_at = %request.created_at,
                "a feedback request with an unreadable creation time is not listed"
            );
            continue;
        };
        let origin = match request.session_id.as_deref() {
            Some(session_id) => match sessions.get(session_id) {
                Some(session) => FeedbackOrigin::Session(Box::new(session.clone())),
                None => continue,
            },
            None => {
                if filters.project_id.is_some() {
                    continue;
                }
                // `Some(title)` for a task the caller may read, `None` for
                // one it may not; read once per task.
                let title = match task_titles.get(&request.task_id) {
                    Some(title) => title.clone(),
                    None => {
                        let title = tasks
                            .get(&ah_local_db::TaskId(request.task_id.clone()))
                            .await?
                            .map(|task| ah_domain_types::agent::session_prompt_title(&task.prompt));
                        task_titles.insert(request.task_id.clone(), title.clone());
                        title
                    }
                };
                match title {
                    Some(title) => FeedbackOrigin::Task(request.task_id.clone(), title),
                    None => continue,
                }
            }
        };
        items.push(FeedbackItem {
            request_id: request.id.to_string(),
            since,
            question: request.question,
            origin,
            tags: request.tags,
        });
    }
    Ok(items)
}

/// A gate a session's broker parked, as a `security_approval` side item.
fn gate_item(session: Session, gate: GateWait) -> SideItem {
    SideItem {
        priority: session.priority,
        session,
        kind: ah_inbox::InboxItemKind::SecurityApproval,
        request_id: Some(gate.request_id.to_string()),
        security: Some(ah_rest_api_contract::InboxSecurityApproval {
            gate: gate.gate,
            request_id: gate.request_id,
            summary: gate.summary,
        }),
        areq: None,
        command: None,
        since: gate.since,
    }
}

/// The `interactive_command` item of a command `session`'s agent handed to a
/// person.
fn command_item(session: Session, handed: HandedCommand) -> SideItem {
    SideItem {
        priority: session.priority,
        session,
        kind: ah_inbox::InboxItemKind::InteractiveCommand,
        request_id: None,
        security: None,
        areq: None,
        command: Some(handed.block()),
        since: handed.since,
    }
}

/// The side items the rows hold beside each session's own wait: the gates
/// the caller's sessions' brokers parked
/// ([`ah_local_db::SessionWaitStateStore::gated`], [`WaitFold::gates`]) and
/// the commands their agents handed to a person
/// ([`ah_local_db::SessionWaitStateStore::commanded`], [`WaitFold::commands`]).
async fn side_items_from_rows(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
) -> anyhow::Result<Vec<SideItem>> {
    let pool = state.db.pool();
    let gated = ah_local_db::SessionWaitStateStore::gated(pool, org_id, allow_unscoped).await?;
    let commanded =
        ah_local_db::SessionWaitStateStore::commanded(pool, org_id, allow_unscoped).await?;
    if gated.is_empty() && commanded.is_empty() {
        return Ok(Vec::new());
    }
    // Each row's JSON array, by session.
    enum Held {
        Gate(GateWait),
        Command(HandedCommand),
    }
    fn read<T: serde::de::DeserializeOwned>(
        rows: Vec<(String, String)>,
        what: &str,
        held: fn(T) -> Held,
        into: &mut Vec<(String, Held)>,
    ) {
        for (session_id, json) in rows {
            match serde_json::from_str::<Vec<T>>(&json) {
                Ok(values) => {
                    into.extend(values.into_iter().map(|value| (session_id.clone(), held(value))));
                }
                Err(error) => {
                    tracing::warn!(session_id = %session_id, "a row's {what} could not be read: {error}")
                }
            }
        }
    }
    let mut pending = Vec::new();
    read(gated, "gates", Held::Gate, &mut pending);
    read(commanded, "commands", Held::Command, &mut pending);
    let mut ids: Vec<String> = pending.iter().map(|(id, _)| id.clone()).collect();
    ids.sort();
    ids.dedup();
    let mut sessions = state
        .session_store
        .sessions_by_ids_for_team(&ids, filters, org_id, team, allow_unscoped)
        .await?;
    // A session that exists only as a recording keeps a row too: read under
    // the list's tenant and filter rules, as the rows path's own waits are.
    let among = ids
        .iter()
        .map(String::as_str)
        .filter(|id| !sessions.iter().any(|session| session.id == *id))
        .collect::<std::collections::HashSet<_>>();
    if !among.is_empty() {
        let recorded = crate::handlers::sessions::recording_only_inbox_sessions(
            state,
            org_id,
            team,
            allow_unscoped,
            filters,
            &sessions,
            Some(&among),
            |status| !status.is_terminal(),
        )
        .await?;
        sessions.extend(recorded);
    }
    let sessions: HashMap<String, Session> = sessions
        .into_iter()
        .filter(|session| {
            !session.status.is_terminal()
                && !crate::manager_session::is_feed_session(&session.task.labels)
        })
        .map(|session| (session.id.clone(), session))
        .collect();
    Ok(pending
        .into_iter()
        .filter_map(|(session_id, held)| {
            let session = sessions.get(&session_id)?.clone();
            Some(match held {
                Held::Gate(gate) => gate_item(session, gate),
                Held::Command(handed) => command_item(session, handed),
            })
        })
        .collect())
}

/// The AREQs in the ledger's `proposed` stage, each an `areq_approval` item
/// on the Manager session behind it: the session that answered the
/// proposal's conversation last (`currentSessionId`), else the first session
/// the ledger tracks for it, whichever the caller's inbox scopes in. A
/// proposal with neither is not listed. The item is `normal`, `high` when
/// that session is high or urgent; it enters when the AREQ became proposed.
/// A server whose ledger is not configured lists none.
async fn areq_approvals(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
) -> anyhow::Result<Vec<SideItem>> {
    use ah_rest_api_contract::areq_ledger::AreqStage;
    let Ok(ledger) = state.config.areq_ledger.current().await else {
        return Ok(Vec::new());
    };
    let proposals: Vec<(
        Vec<String>,
        ah_rest_api_contract::InboxAreqApproval,
        DateTime<Utc>,
    )> = ledger
        .items
        .iter()
        .filter(|entry| entry.stage == AreqStage::Proposed)
        .filter_map(|entry| {
            // When it was proposed, as its card records it, so its item
            // keeps one id and one entry time across restarts; the stage
            // clock only for a card that records none.
            let since = entry.proposed_at.or(entry.stage_since)?;
            let candidates = proposal_sessions(state, org_id, entry);
            let areq = ah_rest_api_contract::InboxAreqApproval {
                key: entry.key.clone(),
                title: entry.title.clone(),
            };
            Some((candidates, areq, since))
        })
        .collect();
    if proposals.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids: Vec<String> = proposals.iter().flat_map(|(ids, _, _)| ids.clone()).collect();
    ids.sort();
    ids.dedup();
    let sessions: HashMap<String, Session> = state
        .session_store
        .sessions_by_ids_for_team(&ids, filters, org_id, team, allow_unscoped)
        .await?
        .into_iter()
        .filter(|session| !dismisses(&session.status))
        .map(|session| (session.id.clone(), session))
        .collect();
    Ok(proposals
        .into_iter()
        .filter_map(|(candidates, areq, since)| {
            let session = candidates.iter().find_map(|id| sessions.get(id))?.clone();
            let priority = match session.priority {
                ah_domain_types::SessionPriority::High
                | ah_domain_types::SessionPriority::Urgent => {
                    ah_domain_types::SessionPriority::High
                }
                _ => ah_domain_types::SessionPriority::Normal,
            };
            Some(SideItem {
                session,
                kind: ah_inbox::InboxItemKind::AreqApproval,
                priority,
                request_id: None,
                security: None,
                areq: Some(areq),
                command: None,
                since,
            })
        })
        .collect())
}

/// The sudo and egress gates parked on the caller's sessions (scoped as the
/// session list is), each a `security_approval` item. The session list is
/// read only when a gate is parked anywhere on this server.
async fn security_gates(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
) -> anyhow::Result<Vec<SideItem>> {
    use ah_rest_api_contract::{InboxSecurityApproval, InboxSecurityGate};
    let one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut parked: Vec<(String, InboxSecurityApproval, std::time::SystemTime)> = state
        .sudo_approvals
        .pending_gates()
        .into_iter()
        .map(|(session_id, request, parked_at)| {
            let security = InboxSecurityApproval {
                gate: InboxSecurityGate::Sudo,
                request_id: request.id,
                summary: one_line(&request.command),
            };
            (session_id, security, parked_at)
        })
        .collect();
    parked.extend(state.domain_approvals.pending_gates().into_iter().map(
        |(session_id, request, parked_at)| {
            let security = InboxSecurityApproval {
                gate: InboxSecurityGate::Egress,
                request_id: request.id,
                summary: one_line(&request.host),
            };
            (session_id, security, parked_at)
        },
    ));
    if parked.is_empty() {
        return Ok(Vec::new());
    }
    // A fixed order, so two gates parked in one millisecond get the same
    // item ids on every read (see `rank_waiting_sessions`).
    parked.sort_by(|a, b| {
        (a.2, a.1.gate == InboxSecurityGate::Egress, a.1.request_id).cmp(&(
            b.2,
            b.1.gate == InboxSecurityGate::Egress,
            b.1.request_id,
        ))
    });
    let mut ids: Vec<String> = parked.iter().map(|(session_id, _, _)| session_id.clone()).collect();
    ids.sort();
    ids.dedup();
    let sessions: HashMap<String, Session> = state
        .session_store
        .sessions_by_ids_for_team(&ids, filters, org_id, team, allow_unscoped)
        .await?
        .into_iter()
        .filter(|session| {
            !dismisses(&session.status)
                && !crate::manager_session::is_feed_session(&session.task.labels)
        })
        .map(|session| (session.id.clone(), session))
        .collect();
    Ok(parked
        .into_iter()
        .filter_map(|(session_id, security, parked_at)| {
            let session = sessions.get(&session_id)?.clone();
            Some(SideItem {
                priority: session.priority,
                session,
                kind: ah_inbox::InboxItemKind::SecurityApproval,
                request_id: Some(security.request_id.to_string()),
                security: Some(security),
                areq: None,
                command: None,
                since: DateTime::<Utc>::from(parked_at),
            })
        })
        .collect())
}

/// The sessions an AREQ awaiting approval may be listed on, in order: the
/// session that answered its conversation last, then the ones the ledger
/// tracks for it ([`areq_approvals`] takes the first the caller's inbox
/// scopes in).
fn proposal_sessions(
    state: &AppState,
    org_id: &str,
    entry: &ah_rest_api_contract::areq_ledger::AreqEntry,
) -> Vec<String> {
    let answered_by = entry.conversation_id.as_deref().and_then(|conversation| {
        state
            .config
            .manager_conversations
            .current_session_id(Some(org_id), conversation)
    });
    answered_by.into_iter().chain(entry.sessions.iter().cloned()).collect()
}

/// Whether an AREQ awaiting approval may be listed on `session_id`
/// ([`proposal_sessions`]), read from the ledger as it last refreshed.
async fn behind_a_proposal(state: &AppState, org_id: &str, session_id: &str) -> bool {
    use ah_rest_api_contract::areq_ledger::AreqStage;
    let Ok(ledger) = state.config.areq_ledger.current().await else {
        return false;
    };
    ledger
        .items
        .iter()
        .filter(|entry| entry.stage == AreqStage::Proposed)
        .any(|entry| proposal_sessions(state, org_id, entry).iter().any(|id| id == session_id))
}

/// Whether a sudo or egress gate is parked on `session_id` on this server.
fn has_parked_gate(state: &AppState, session_id: &str) -> bool {
    state
        .sudo_approvals
        .list_pending(session_id)
        .is_some_and(|pending| !pending.is_empty())
        || state
            .domain_approvals
            .list_pending(session_id)
            .is_some_and(|pending| !pending.is_empty())
}

/// The sessions that wait, from their persisted wait-state rows
/// (`specs/Session-Activity-States.md` § The wait state is kept per session):
/// the rows that need input, with any row whose status the `sessions` table
/// has since changed read as its catch-up will write it
/// ([`crate::wait_state::drifted_waits`], which leaves the writes to the
/// background), and of their sessions only those the session list would list for the
/// caller under `filters`. No history is read and no status is applied here:
/// the row's wait is the item. The cache-warmth estimate of a session the
/// tracker has not hydrated is left out, and the session is returned among
/// the cold ones for the caller to queue its hydration
/// ([`crate::cache_warmth::CacheWarmthTracker::warmth_or_queue_hydration`]).
async fn waiting_sessions_from_rows(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
) -> anyhow::Result<(Vec<WaitingSession>, Vec<String>, Vec<String>)> {
    let pool = state.db.pool();
    // Hub Hot-Path Performance HHP-M3 (L6): with the roster of active
    // sessions seeded, the read costs the waiting rows. They are read through
    // the waiting index's ranges of the caller's scope, and each is
    // re-projected with its session's stored status as the roster holds it
    // (what the drift repair would write, which runs off the request path).
    // Their sessions come from the roster; only those it does not hold are
    // read from the store, by id.
    let roster = state.session_store.active_sessions().filter(|topics| topics.roster.is_seeded());
    let records = match roster {
        Some(_) => {
            ah_local_db::SessionWaitStateStore::waiting_in_scope(pool, org_id, allow_unscoped)
                .await?
        }
        None => ah_local_db::SessionWaitStateStore::waiting(pool, None).await?,
    };
    let ids = records.iter().map(|record| record.session_id.clone()).collect::<Vec<_>>();
    let from_roster = match roster.as_ref() {
        Some(topics) => {
            Box::pin(crate::roster::inbox_sessions(
                state,
                topics,
                &ids,
                filters,
                org_id,
                team,
                allow_unscoped,
            ))
            .await?
        }
        None => None,
    };
    let (mut sessions, stored_status, store_ids) = match from_roster {
        Some(answered) => (answered.sessions, answered.stored_status, answered.missing),
        None => (Vec::new(), HashMap::new(), ids),
    };
    // A row whose status the `sessions` table has since changed is read as
    // its catch-up will write it, without waiting for that write: with the
    // roster, only the rows of the sessions it does not hold (their status
    // is the store's), the others re-projected with the roster's below.
    let drifted = match roster {
        Some(_) if store_ids.is_empty() => HashMap::new(),
        Some(_) => crate::wait_state::drifted_waits_of(pool, Some(&store_ids)).await?,
        None => crate::wait_state::drifted_waits(pool).await?,
    };
    let mut waits = HashMap::new();
    for record in records {
        if drifted.contains_key(&record.session_id) {
            continue;
        }
        let status = stored_status.get(&record.session_id);
        if let Some(waiting) = crate::wait_state::waiting_at_status(&record, status) {
            waits.insert(record.session_id.clone(), waiting);
        }
    }
    let drifted_ids = drifted.keys().cloned().collect::<Vec<_>>();
    for (session_id, waiting) in drifted {
        if let Some(waiting) = waiting {
            waits.insert(session_id, waiting);
        }
    }
    if waits.is_empty() {
        return Ok((Vec::new(), Vec::new(), drifted_ids));
    }
    // The waiting sessions the roster did not answer for: read from the
    // store by id.
    let held = sessions
        .iter()
        .map(|session| session.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    let mut store_ids = waits
        .keys()
        .filter(|id| !held.contains(id.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    store_ids.sort_unstable();
    if !store_ids.is_empty() {
        sessions.extend(
            state
                .session_store
                .sessions_by_ids_for_team(&store_ids, filters, org_id, team, allow_unscoped)
                .await?,
        );
    }
    // The waiting sessions that exist only as a recording, under the list's
    // tenant and filter rules: only those neither the roster nor the store
    // holds a row of.
    let among = store_ids.iter().map(String::as_str).collect::<std::collections::HashSet<_>>();
    let recorded = crate::handlers::sessions::recording_only_inbox_sessions(
        state,
        org_id,
        team,
        allow_unscoped,
        filters,
        &sessions,
        Some(&among),
        |_| true,
    )
    .await?;
    sessions.extend(recorded);
    let mut cold = Vec::new();
    let waiting = sessions
        .into_iter()
        .filter(|session| !crate::manager_session::is_feed_session(&session.task.labels))
        .filter_map(|session| {
            let waiting = waits.remove(&session.id)?;
            let cache_warmth = match state.cache_warmth.hydrated_warmth(&session.id) {
                Some(cache_warmth) => cache_warmth,
                None => {
                    cold.push(session.id.clone());
                    None
                }
            };
            Some(WaitingSession {
                session,
                waiting,
                cache_warmth,
            })
        })
        .collect();
    Ok((waiting, cold, drifted_ids))
}

/// The sessions that wait, each folded from its history by the inbox
/// tracker ([`InboxTracker::waiting`]): the inbox of a server that keeps no
/// wait-state rows (a multi-tenant one, or one over an in-memory store).
async fn waiting_sessions_from_history(
    state: &AppState,
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
) -> anyhow::Result<(Vec<WaitingSession>, Vec<SideItem>)> {
    let mut sessions = state
        .session_store
        .list_sessions_for_team(filters, org_id, team, allow_unscoped)
        .await?;
    // The inbox lists what the session list lists: also the sessions that
    // exist only as a recording (a recorded launch whose row was never
    // written), under the list's own tenant and filter rules, but every one
    // of them: the inbox has no pages.
    let recorded = crate::handlers::sessions::recording_only_inbox_sessions(
        state,
        org_id,
        team,
        allow_unscoped,
        filters,
        &sessions,
        None,
        |status| !dismisses(status),
    )
    .await?;
    sessions.extend(recorded);
    let mut waiting_sessions = Vec::new();
    let mut gate_items = Vec::new();
    // A Manager baseline's own sessions (its start and its feeds) are the
    // Manager's machinery, answered by the proxy and ended by their host:
    // never inbox items (`specs/Manager-Agent.md` § the proxy-fed baseline
    // host).
    for session in sessions.into_iter().filter(|session| {
        !dismisses(&session.status)
            && !crate::manager_session::is_feed_session(&session.task.labels)
    }) {
        // One history load serves both trackers, whichever needs it first.
        let history = tokio::sync::OnceCell::<Vec<SessionEvent>>::new();
        let load = || async {
            history
                .get_or_init(|| {
                    crate::handlers::sessions::load_session_history(
                        state.session_store.as_ref(),
                        state.config.recordings_dir.as_deref(),
                        &session.id,
                        "inbox_waiting",
                    )
                })
                .await
                .clone()
        };
        // The session's own status decides too: a store may hold a stop the
        // timeline has no event for (`WaitFold::waiting_in`).
        let waiting = state.inbox.waiting(&session.id, load).await;
        // A stopped, interrupted or ended session's broker ended with it.
        if !session.status.is_terminal() {
            for gate in state.inbox.gates(&session.id, load).await {
                gate_items.push(gate_item(session.clone(), gate));
            }
            for handed in state.inbox.commands(&session.id, load).await {
                gate_items.push(command_item(session.clone(), handed));
            }
        }
        let Some(waiting) =
            waiting.filter(|waiting| !status_ends_wait(waiting.kind, &session.status))
        else {
            continue;
        };
        let cache_warmth = state.cache_warmth.session_warmth(&session, load).await;
        waiting_sessions.push(WaitingSession {
            session,
            waiting,
            cache_warmth,
        });
    }
    Ok((waiting_sessions, gate_items))
}

/// Rank `waiting` at the server clock's now: one item per session, the
/// sessions paused on one tripped cap folded into one item.
async fn rank_waiting_sessions(
    state: &AppState,
    waiting: Vec<WaitingSession>,
    side: Vec<SideItem>,
    notes: Vec<crate::voice_notes::NoteRecord>,
    verdicts: Vec<(InboxCandidate, ItemContext)>,
    feedback: Vec<FeedbackItem>,
) -> RankedInbox {
    let mut candidates = Vec::new();
    let mut contexts = HashMap::new();
    // The sessions paused on each tripped cap (`budget_pause::pause_key`),
    // ordered by key so the items come out in one order on every read.
    let mut budget_groups = std::collections::BTreeMap::<String, Vec<BudgetMember>>::new();
    for WaitingSession {
        session,
        waiting,
        cache_warmth,
    } in waiting
    {
        if let Some(pause) = waiting.budget.clone() {
            // Folded with the other sessions paused on the same cap below.
            let campaign = crate::budget_pause::session_campaign(state, &session).await;
            let key = crate::budget_pause::pause_key(&pause, &session.id, campaign.as_deref());
            budget_groups.entry(key).or_default().push(BudgetMember {
                session,
                waiting,
                pause,
                campaign,
                cache_warmth,
            });
            continue;
        }
        // The session's `manager` block, when the read already holds it or
        // the roster of active sessions does (kept current by the writes
        // that keep its row current, `crate::roster::manager_of`): a polled
        // read never queries the sessions for it (HHP-M3). A scheduler on
        // another server reads the block from the session's own server when
        // it evaluates the item (FM25).
        let manager = session.manager.clone().or_else(|| {
            let topics = state.session_store.active_sessions()?;
            crate::roster::manager_of(&topics, &session.id).map(|manager| (*manager).clone())
        });
        let id = waiting.item_id(&session.id);
        // An expired login goes to credential rotation (NI-AREQ3), whose
        // outcome the item carries.
        let rotation = (waiting.kind == ah_inbox::InboxItemKind::LoginExpired)
            .then(|| state.inbox.rotation_of(&id));
        // A question a running agent is blocked on leads the order (rule 0);
        // one parked by an agent that has exited stays listed, below it.
        let live_blocking = blocks_live(waiting.kind, &session.status);
        let question_payload = match (waiting.kind, waiting.request_id.as_deref()) {
            (ah_inbox::InboxItemKind::BlockedQuestion, Some(request)) => {
                state.inbox.question_payload(state, &session.id, request, live_blocking).await
            }
            _ => None,
        };
        candidates.push(InboxCandidate {
            id: id.clone(),
            session_id: Some(session.id.clone()),
            kind: waiting.kind,
            priority: session.priority,
            entered_at: waiting.since,
            warmth: state.cache_warmth.estimate(&session.id),
            live_blocking,
        });
        contexts.insert(
            id,
            ItemContext {
                session: Some(summary(&session)),
                question: waiting.question,
                cache_warmth,
                request_id: waiting.request_id,
                status: Some(session.status.clone()),
                manager_role: session
                    .task
                    .labels
                    .get(crate::manager_session::MANAGER_ROLE_LABEL)
                    .cloned(),
                manager,
                budget: None,
                security: None,
                areq: None,
                command: None,
                last_message: (waiting.kind == ah_inbox::InboxItemKind::EndedTurn)
                    .then_some(waiting.last_message)
                    .flatten(),
                note: None,
                call: None,
                task: None,
                rotation,
                question_payload,
            },
        );
    }
    let now = state.cache_warmth.clock().now();
    for mut members in budget_groups.into_values() {
        sort_budget_members(&mut members);
        // What consumed the tripped window: read once per item, for the
        // session that stands for it.
        let spend = match members.first() {
            Some(first) => {
                crate::budget_pause::window_spend(state, &first.session, &first.pause).await
            }
            None => None,
        };
        let (candidate, context) = budget_item(state, members, now, spend);
        contexts.insert(candidate.id.clone(), context);
        candidates.push(candidate);
    }
    for item in side {
        // The item's id names its session and when it entered, as every
        // item's does; an item that entered in the millisecond of another
        // item of its session gets the next free one, in the side items'
        // fixed order. One that leaves can still pass its id on to one that
        // entered in the same millisecond after it; that is rare.
        let mut ms = item.since.timestamp_millis();
        while contexts.contains_key(&format!("{}@{ms}", item.session.id)) {
            ms += 1;
        }
        let id = format!("{}@{ms}", item.session.id);
        candidates.push(InboxCandidate {
            id: id.clone(),
            session_id: Some(item.session.id.clone()),
            kind: item.kind,
            priority: item.priority,
            entered_at: item.since,
            // Only a kind whose agent is stopped lets its cache age.
            warmth: item
                .kind
                .agent_stopped()
                .then(|| state.cache_warmth.estimate(&item.session.id))
                .flatten(),
            live_blocking: false,
        });
        contexts.insert(
            id,
            ItemContext {
                session: Some(summary(&item.session)),
                question: None,
                cache_warmth: None,
                request_id: item.request_id,
                status: Some(item.session.status.clone()),
                manager_role: item
                    .session
                    .task
                    .labels
                    .get(crate::manager_session::MANAGER_ROLE_LABEL)
                    .cloned(),
                // A gate and an AREQ's approval are a person's decisions: no
                // Manager reads them.
                manager: None,
                budget: None,
                security: item.security,
                areq: item.areq,
                command: item.command,
                last_message: None,
                note: None,
                call: None,
                task: None,
                rotation: None,
                question_payload: None,
            },
        );
    }
    // Read before the requests are placed: a request its session is held on
    // is that session's item, and still lends it its tags.
    let tags_by_request: HashMap<String, Vec<String>> = feedback
        .iter()
        .filter(|item| !item.tags.is_empty())
        .map(|item| (item.request_id.clone(), item.tags.clone()))
        .collect();
    place_feedback_items(feedback, &mut candidates, &mut contexts);
    for note in notes {
        let (candidate, context) = note_item(note);
        contexts.insert(candidate.id.clone(), context);
        candidates.push(candidate);
    }
    for (candidate, context) in verdicts {
        contexts.insert(candidate.id.clone(), context);
        candidates.push(candidate);
    }
    let selector = &state.inbox.settings().selector;
    let ranked = ah_inbox::rank(candidates, selector, now);
    let next_change_at = ah_inbox::next_change(&ranked, selector, now);
    let items = ranked
        .into_iter()
        .filter_map(|item| {
            let context = contexts.remove(&item.candidate.id)?;
            Some((item, context))
        })
        .collect();
    RankedInbox {
        items,
        now,
        next_change_at,
        completeness: None,
        tags_by_request,
    }
}

/// The one item of the sessions paused on one tripped cap
/// (`specs/Spend-Circuit-Breakers.md` § "Boundary 2", item 3: one
/// consolidated approval item for a campaign or higher scope).
///
/// The earliest paused session stands for the item: its id, its wait's start
/// and its cache warmth (the boost and the countdown) are the item's, and its
/// pause metadata is the item's. The item is `high`, or `urgent` when any of
/// its sessions is (§ "Smart Inbox Escalation & Notification Routing").
fn budget_item(
    state: &AppState,
    mut members: Vec<BudgetMember>,
    now: DateTime<Utc>,
    spend: Option<ah_rest_api_contract::InboxBudgetSpend>,
) -> (InboxCandidate, ItemContext) {
    use ah_domain_types::SessionPriority;
    sort_budget_members(&mut members);
    let priority =
        if members.iter().any(|member| member.session.priority == SessionPriority::Urgent) {
            SessionPriority::Urgent
        } else {
            SessionPriority::High
        };
    let paused_sessions = members.iter().map(|member| member.session.id.clone()).collect();
    let first = members.swap_remove(0);
    let cache_expires_in_secs = first
        .cache_warmth
        .as_ref()
        .filter(|warmth| {
            matches!(
                warmth.state,
                ah_rest_api_contract::CacheWarmthState::Warm
                    | ah_rest_api_contract::CacheWarmthState::Expiring
            )
        })
        .and_then(|warmth| warmth.deadline)
        .and_then(|deadline| u64::try_from((deadline - now).num_seconds()).ok());
    let candidate = InboxCandidate {
        id: first.waiting.item_id(&first.session.id),
        session_id: Some(first.session.id.clone()),
        kind: ah_inbox::InboxItemKind::BudgetApprovalRequired,
        priority,
        entered_at: first.waiting.since,
        warmth: state.cache_warmth.estimate(&first.session.id),
        live_blocking: false,
    };
    let context = ItemContext {
        session: Some(summary(&first.session)),
        question: None,
        cache_warmth: first.cache_warmth,
        request_id: None,
        status: Some(first.session.status.clone()),
        manager_role: first
            .session
            .task
            .labels
            .get(crate::manager_session::MANAGER_ROLE_LABEL)
            .cloned(),
        // A budget approval is a person's decision: no Manager reads it.
        manager: None,
        security: None,
        areq: None,
        command: None,
        last_message: None,
        note: None,
        call: None,
        task: None,
        budget: Some(ah_rest_api_contract::InboxBudgetApproval {
            pause: first.pause,
            campaign_id: first.campaign,
            paused_sessions,
            cache_expires_in_secs,
            spend,
        }),
        rotation: None,
        question_payload: None,
    };
    (candidate, context)
}

/// The sessions of one budget item, earliest paused first (the session that
/// stands for the item), by session id within the same instant.
fn sort_budget_members(members: &mut [BudgetMember]) {
    members.sort_by(|a, b| {
        (a.waiting.since, a.session.id.as_str()).cmp(&(b.waiting.since, b.session.id.as_str()))
    });
}

/// An item's title: the session's description, else its prompt's title,
/// unless the prompt is withheld. A placeholder in either place (the
/// "Unknown task" a session without a task row reads back) is no title, so
/// the clients label the item by agent, host and short id instead
/// ([`InboxSessionSummary::label`]).
fn inbox_title(description: Option<&str>, prompt: &str, withheld: bool) -> Option<String> {
    let real = |text: &&str| !crate::handlers::sessions::placeholder_session_prompt(text.trim());
    description.filter(real).map(str::to_string).or_else(|| {
        (!withheld && real(&prompt))
            .then(|| ah_domain_types::agent::session_prompt_title(prompt))
            .flatten()
    })
}

fn summary(session: &Session) -> InboxSessionSummary {
    let withheld = session.withholds(ah_rest_api_contract::SESSION_WITHHELD_PROMPT);
    let mut summary = InboxSessionSummary {
        id: session.id.clone(),
        title: inbox_title(
            session.description.as_deref(),
            &session.task.prompt,
            withheld,
        ),
        host: session.workspace.host.clone().filter(|host| !host.is_empty()),
        agent: session.agent.agent.software,
        status: session.status.clone(),
        handle: session.handle.clone(),
        label: String::new(),
    };
    summary.label = summary.label();
    summary
}

pub(crate) fn wire_kind(kind: ah_inbox::InboxItemKind) -> InboxItemKind {
    match kind {
        ah_inbox::InboxItemKind::BlockedQuestion => InboxItemKind::BlockedQuestion,
        ah_inbox::InboxItemKind::EndedTurn => InboxItemKind::EndedTurn,
        ah_inbox::InboxItemKind::PermissionGate => InboxItemKind::PermissionGate,
        ah_inbox::InboxItemKind::LoginRequest => InboxItemKind::LoginRequest,
        ah_inbox::InboxItemKind::LoginExpired => InboxItemKind::LoginExpired,
        ah_inbox::InboxItemKind::ApprovalRequest => InboxItemKind::ApprovalRequest,
        ah_inbox::InboxItemKind::AsyncFeedback => InboxItemKind::AsyncFeedback,
        ah_inbox::InboxItemKind::BudgetApprovalRequired => InboxItemKind::BudgetApprovalRequired,
        ah_inbox::InboxItemKind::SecurityApproval => InboxItemKind::SecurityApproval,
        ah_inbox::InboxItemKind::AreqApproval => InboxItemKind::AreqApproval,
        ah_inbox::InboxItemKind::InteractiveCommand => InboxItemKind::InteractiveCommand,
        ah_inbox::InboxItemKind::CallVerdict => InboxItemKind::CallVerdict,
        ah_inbox::InboxItemKind::UnreviewedNote => InboxItemKind::UnreviewedNote,
    }
}

fn wire_reason(reason: ah_inbox::BoostReason) -> InboxBoostReason {
    match reason {
        ah_inbox::BoostReason::CacheWarm => InboxBoostReason::CacheWarm,
        ah_inbox::BoostReason::Recent => InboxBoostReason::Recent,
    }
}

/// The item's `managerComposing` (`specs/Inbox-Prioritization.md` § "Manager
/// composing"): the claim a Manager holds on it in this server's claims,
/// read from memory, so the polled read costs nothing more. A claim this
/// server relayed to a direct session's origin is held there, and shows on
/// the origin's inbox.
fn manager_composing(
    state: &AppState,
    item_id: &str,
    now_ms: u64,
) -> Option<ah_rest_api_contract::InboxManagerComposing> {
    let claim = state.config.inbox_claims.composing(item_id, now_ms)?;
    let at = |ms: u64| {
        i64::try_from(ms)
            .ok()
            .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
            .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC)
    };
    Some(ah_rest_api_contract::InboxManagerComposing {
        since: at(claim.taken_at_ms),
        expires_at: at(claim.expires_at_ms),
        claimant: claim.claimant,
    })
}

/// What the Manager did with each item it acted on, by item id: the
/// evaluation scheduler's records (`crate::evaluation_scheduler`), served as
/// the items' `managerDisposition` (`specs/REST-Service/API.md` § Inbox,
/// FM-REQ55). Only a server with a Manager installed keeps them; a record
/// goes when its item leaves the inbox, and a session's next wait is another
/// item. A read that fails serves none, as before any was recorded.
async fn manager_dispositions(
    state: &AppState,
) -> HashMap<String, ah_rest_api_contract::InboxManagerDisposition> {
    if state.config.manager_evaluation.get().is_none() {
        return HashMap::new();
    }
    match ah_local_db::ManagerItemEvaluations::dispositions(state.db.pool()).await {
        Ok(dispositions) => dispositions
            .into_iter()
            .filter_map(|(item_id, json)| {
                serde_json::from_str(&json).ok().map(|disposition| (item_id, disposition))
            })
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "inbox: could not read the Manager's dispositions");
            HashMap::new()
        }
    }
}

/// The wire shape of a ranked item. The stake stays behind: it is in the
/// candidate's estimate, which is not copied out.
fn wire_item(item: RankedItem, context: ItemContext) -> InboxItem {
    let boost = item.boosted().then(|| {
        let deadline = item.boost_deadline();
        // The reason whose end is the deadline: the later one, an
        // open-ended boost counting as the latest.
        let deciding = item
            .boosts
            .iter()
            .max_by_key(|boost| (boost.until.is_none(), boost.until))
            .map(|boost| boost.reason)
            .unwrap_or(ah_inbox::BoostReason::Recent);
        InboxBoost {
            reason: wire_reason(deciding),
            reasons: item.boosts.iter().map(|boost| wire_reason(boost.reason)).collect(),
            deadline,
        }
    });
    let explanation = match sessionless_name(&context) {
        Some(name) => format!("{name} · {}", item.explanation),
        None => item.explanation,
    };
    InboxItem {
        tags: Vec::new(),
        id: item.candidate.id,
        kind: wire_kind(item.candidate.kind),
        session: context.session,
        task_id: context.task.as_ref().map(|(id, _)| id.clone()),
        task_title: context.task.and_then(|(_, title)| title),
        priority: item.candidate.priority,
        effective_priority: item.effective_priority,
        boost,
        position: u32::try_from(item.position).unwrap_or(u32::MAX),
        explanation,
        entered_at: item.candidate.entered_at,
        question: context.question,
        cache_warmth: context.cache_warmth,
        budget: context.budget,
        server: None,
        server_origin: None,
        request_id: context.request_id,
        manager: context.manager,
        manager_role: context.manager_role,
        manager_composing: None,
        security: context.security,
        areq: context.areq,
        command: context.command,
        call: context.call,
        note: context.note,
        last_message: context.last_message,
        manager_disposition: None,
        rotation: context.rotation,
        blocking_live: item.candidate.live_blocking,
        question_payload: context.question_payload,
    }
}

/// Whether an item of `kind` is a question a running agent is blocked on now
/// (`InboxItem::blocking_live`): a blocked question whose session's agent
/// process runs. A question parked by an agent that stopped, was
/// interrupted, or ended stays in the inbox (it outlives the agent), but it
/// unblocks nothing running until the session is resumed.
pub(crate) fn blocks_live(
    kind: ah_inbox::InboxItemKind,
    status: &ah_rest_api_contract::SessionStatus,
) -> bool {
    kind == ah_inbox::InboxItemKind::BlockedQuestion
        && matches!(status, ah_rest_api_contract::SessionStatus::Running)
}

/// The inbox's `questionPayload` of the question event `question`.
pub(crate) fn question_payload_of(
    question: &ah_rest_api_contract::SessionAgentQuestionEvent,
) -> ah_rest_api_contract::InboxQuestionPayload {
    let options: Vec<ah_rest_api_contract::SessionAgentQuestionOption> =
        serde_json::from_slice(&question.options_json).unwrap_or_default();
    ah_rest_api_contract::InboxQuestionPayload {
        kind: question.kind,
        prompt: String::from_utf8_lossy(&question.prompt).into_owned(),
        options,
        multi_select: question.kind == ah_rest_api_contract::SessionAgentQuestionKind::MultiChoice,
        native: is_native_question_request(&String::from_utf8_lossy(&question.request)),
    }
}

/// Whether `request` names a question the agent drew in its own terminal UI
/// (the recorder's native-TUI park, `<session>:native-question:<n>`).
pub(crate) fn is_native_question_request(request: &str) -> bool {
    request.contains(":native-question:")
}

/// The selector's kind of a served item's kind.
pub(crate) fn inbox_kind(kind: InboxItemKind) -> ah_inbox::InboxItemKind {
    match kind {
        InboxItemKind::BlockedQuestion => ah_inbox::InboxItemKind::BlockedQuestion,
        InboxItemKind::EndedTurn => ah_inbox::InboxItemKind::EndedTurn,
        InboxItemKind::PermissionGate => ah_inbox::InboxItemKind::PermissionGate,
        InboxItemKind::LoginRequest => ah_inbox::InboxItemKind::LoginRequest,
        InboxItemKind::LoginExpired => ah_inbox::InboxItemKind::LoginExpired,
        InboxItemKind::ApprovalRequest => ah_inbox::InboxItemKind::ApprovalRequest,
        InboxItemKind::AsyncFeedback => ah_inbox::InboxItemKind::AsyncFeedback,
        InboxItemKind::BudgetApprovalRequired => ah_inbox::InboxItemKind::BudgetApprovalRequired,
        InboxItemKind::SecurityApproval => ah_inbox::InboxItemKind::SecurityApproval,
        InboxItemKind::AreqApproval => ah_inbox::InboxItemKind::AreqApproval,
        InboxItemKind::InteractiveCommand => ah_inbox::InboxItemKind::InteractiveCommand,
        InboxItemKind::CallVerdict => ah_inbox::InboxItemKind::CallVerdict,
        InboxItemKind::UnreviewedNote => ah_inbox::InboxItemKind::UnreviewedNote,
    }
}

/// The estimate a connected server serves for a session, as the scheduler
/// plans with it. The stake never leaves its server, so it is unknown here:
/// a deadline of another server's session never qualifies by stake.
fn fleet_warmth(warmth: &SessionCacheWarmth) -> ah_llm_cost::CacheWarmth {
    use ah_llm_cost::{WarmthConfidence, WarmthSource, WarmthState};
    use ah_rest_api_contract::{CacheWarmthConfidence, CacheWarmthSource, CacheWarmthState};
    ah_llm_cost::CacheWarmth {
        state: match warmth.state {
            CacheWarmthState::Warm => WarmthState::Warm,
            CacheWarmthState::Expiring => WarmthState::Expiring,
            CacheWarmthState::Cold => WarmthState::Cold,
            CacheWarmthState::Neutral => WarmthState::Neutral,
            CacheWarmthState::Unknown => WarmthState::Unknown,
        },
        deadline: warmth.deadline,
        confidence: match warmth.confidence {
            CacheWarmthConfidence::Exact => WarmthConfidence::Exact,
            CacheWarmthConfidence::Estimated => WarmthConfidence::Estimated,
            CacheWarmthConfidence::Learned => WarmthConfidence::Learned,
        },
        surface: None,
        ttl_secs: warmth.ttl_secs,
        anchor: warmth.anchor,
        prefix_tokens: warmth.prefix_tokens,
        stake: None,
        source: warmth.source.map(|source| match source {
            CacheWarmthSource::Agent => WarmthSource::Agent,
            CacheWarmthSource::Provider => WarmthSource::Provider,
            CacheWarmthSource::Capture => WarmthSource::Capture,
            CacheWarmthSource::Learned => WarmthSource::Learned,
            CacheWarmthSource::Activity => WarmthSource::Activity,
        }),
    }
}

// ---------------------------------------------------------------------------
// SessionCacheExpiring

/// A cache boost whose end is within `notify_before` of `now`: the item's
/// session and the boost's end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpiryNotice {
    pub session_id: String,
    /// The item the notice is raised for: the session's first-ranked item
    /// with a cache boost (a session with a security gate beside its own
    /// wait has two items, and one cache).
    pub item_id: String,
    pub cache_boost_until: DateTime<Utc>,
}

/// The notices due at `now` among `ranked` (`specs/Inbox-Prioritization.md`
/// § "Notifications": a boosted item whose deadline is within
/// `notify-before`), and the next instant one falls due. Only the cache boost
/// counts: the notification is about a cache that can still be saved, and a
/// recency boost saves nothing.
pub fn expiry_notices(
    ranked: &[RankedItem],
    notify_before: Duration,
    now: DateTime<Utc>,
) -> (Vec<ExpiryNotice>, Option<DateTime<Utc>>) {
    let lead = chrono::Duration::from_std(notify_before).unwrap_or(chrono::Duration::MAX);
    let mut due = Vec::new();
    let mut next = None::<DateTime<Utc>>;
    let mut sessions = std::collections::HashSet::new();
    for item in ranked {
        let cache_until = item.boosts.iter().find_map(|boost| match boost.reason {
            ah_inbox::BoostReason::CacheWarm => boost.until,
            ah_inbox::BoostReason::Recent => None,
        });
        let Some(until) = cache_until else { continue };
        // Only a session's item has a cache to save.
        let Some(session_id) = item.candidate.session_id.as_deref() else {
            continue;
        };
        if !sessions.insert(session_id) {
            continue;
        }
        let notify_at = until.checked_sub_signed(lead).unwrap_or(DateTime::<Utc>::MIN_UTC);
        if now >= notify_at {
            due.push(ExpiryNotice {
                session_id: session_id.to_string(),
                item_id: item.candidate.id.clone(),
                cache_boost_until: until,
            });
        } else {
            next = Some(next.map_or(notify_at, |next| next.min(notify_at)));
        }
    }
    (due, next)
}

/// Start the task that raises `SessionCacheExpiring` through notification
/// routing, when `inbox.notify-before` is set and the server has a
/// notification store. `None` otherwise.
///
/// The task re-reads the inbox when a session's wait changes, when an
/// estimate changes, and when the next notice falls due on the server
/// clock, so a test moving a [`crate::cache_warmth::ManualWarmthClock`]
/// drives it. Each wait (the item id: the session and the start of its
/// wait) is noticed once, however its deadline moves: in this process by the
/// set it keeps, and across restarts by the notification's idempotency key.
/// A failed publish is tried again 30 s later.
///
/// The spec raises the notice only "when the inbox is not open"; the server
/// has no signal of an open inbox until the inbox stream and cursors exist,
/// so it raises it regardless (recorded in the milestone's deviations).
pub fn start_cache_expiry_notifier(state: &AppState) -> Option<tokio::task::JoinHandle<()>> {
    let notify_before = state.inbox.settings().notify_before?;
    let (Some(store), Some(resolver)) = (
        state.notification_routes.clone(),
        state.notification_resolver.clone(),
    ) else {
        tracing::info!(
            "inbox.notify-before is set but no notification store is wired: \
             SessionCacheExpiring is not raised"
        );
        return None;
    };
    let state = state.clone();
    Some(tokio::spawn(async move {
        let (org_id, allow_unscoped) = default_inbox_scope(&state);
        let router = ah_notification_routing::BasicNotificationRouter::with_resolver_and_awaiters(
            store,
            state.notification_sinks.clone(),
            resolver,
            state.notification_awaiters.clone(),
            org_id.clone(),
        );
        let mut estimates = state.cache_warmth.subscribe();
        // The items noticed: one notice per wait (the item id is the session
        // and the start of its wait), however its deadline moves.
        let mut raised = std::collections::HashSet::<String>::new();
        // How long to wait before trying a failed publish again.
        let retry = chrono::Duration::seconds(30);
        loop {
            // Subscribe before reading, so a change during the read wakes
            // the next wait.
            let changed = state.inbox.changed();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let next = match ranked_inbox(
                &state,
                &FilterQuery::default(),
                &org_id,
                None,
                allow_unscoped,
            )
            .await
            {
                Ok(ranked) => {
                    let items: Vec<RankedItem> =
                        ranked.items.iter().map(|(item, _)| item.clone()).collect();
                    let (due, mut next) = expiry_notices(&items, notify_before, ranked.now);
                    // An item that left the inbox can never be due again.
                    raised.retain(|id| items.iter().any(|item| &item.candidate.id == id));
                    for notice in due {
                        let Some((item, context)) = ranked
                            .items
                            .iter()
                            .find(|(item, _)| item.candidate.id == notice.item_id)
                        else {
                            continue;
                        };
                        if raised.contains(&item.candidate.id) {
                            continue;
                        }
                        match ah_notification_routing::NotificationRouter::publish(
                            &router,
                            expiry_notification(&org_id, item, context, &notice),
                        )
                        .await
                        {
                            Ok(_) => {
                                raised.insert(item.candidate.id.clone());
                            }
                            Err(error) => {
                                tracing::warn!(
                                    session_id = %notice.session_id,
                                    %error,
                                    "inbox: could not raise SessionCacheExpiring; retrying"
                                );
                                let again = ranked.now + retry;
                                next = Some(next.map_or(again, |next| next.min(again)));
                            }
                        }
                    }
                    next
                }
                Err(error) => {
                    tracing::warn!(%error, "inbox: could not read the inbox for cache-expiry notices");
                    None
                }
            };
            let clock = state.cache_warmth.clock();
            tokio::select! {
                () = async {
                    match next {
                        Some(at) => clock.sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {}
                _ = estimates.recv() => {}
                () = &mut changed => {}
            }
        }
    }))
}

/// The inbox the server's own tasks watch (the cache-expiry notifier, the
/// evaluation scheduler): the local daemon and the hub keep every session in
/// the default organization. Its id, and whether a single-user server lists
/// sessions recorded with no organization.
pub(crate) fn default_inbox_scope(state: &AppState) -> (String, bool) {
    (
        ah_local_db::DEFAULT_TENANT_ID.to_string(),
        matches!(
            state.config.deployment_mode,
            crate::config::DeploymentMode::SingleUser
        ),
    )
}

/// The sessions of `org_id` that wait in its inbox now, by id: what the fleet
/// balance counts as work waiting on the operator, and not as running
/// (`specs/Fleet-Balance/Balance-Model.md`, Snapshot additions, `fleet.work`:
/// "A session blocked in the inbox counts as waiting and not as running").
///
/// The same read `GET /api/v1/inbox` answers from, unfiltered and over the
/// whole organization (team scoping of the balance is out of scope, see
/// `crate::handlers::fleet_balance`), so the two cannot disagree about which
/// sessions wait.
pub(crate) async fn waiting_session_ids(
    state: &AppState,
    org_id: &str,
    allow_unscoped: bool,
) -> anyhow::Result<Vec<String>> {
    let ranked = Box::pin(ranked_inbox(
        state,
        &FilterQuery::default(),
        org_id,
        None,
        allow_unscoped,
    ))
    .await?;
    Ok(ranked
        .items
        .into_iter()
        .filter_map(|(item, _)| item.candidate.session_id)
        .collect())
}

/// One waiting item of the default inbox, with what the evaluation scheduler
/// needs of it.
#[derive(Debug, Clone)]
pub(crate) struct WaitingItem {
    /// The item's id ([`Waiting::item_id`]).
    pub id: String,
    pub session_id: String,
    pub kind: ah_inbox::InboxItemKind,
    pub entered_at: DateTime<Utc>,
    pub question: Option<String>,
    pub request_id: Option<String>,
    pub status: ah_rest_api_contract::SessionStatus,
    /// The server's estimate, with its stake.
    pub warmth: Option<ah_llm_cost::CacheWarmth>,
    /// The role of the Manager session that waits
    /// ([`crate::manager_session::MANAGER_ROLE_LABEL`]); `None` for any
    /// other session.
    pub manager_role: Option<String>,
    /// The item's owning server: the catalog name of the connected server
    /// whose inbox listed it, `None` for this server's own item
    /// (`specs/Manager-Agent.md` § The evaluation scheduler, "Sessions on
    /// other servers").
    pub server: Option<String>,
    /// The session's `manager` block when the read held it (a connected
    /// server's item may serve it); `None` otherwise, and then the scheduler
    /// reads the block from the session's server when it evaluates the item.
    pub manager: Option<ah_rest_api_contract::ManagerRequest>,
}

impl WaitingItem {
    /// A connected server's item, as `server` served it; `None` for an item
    /// no session raised (a note), which no Manager evaluates.
    fn from_fleet(server: &str, item: InboxItem) -> Option<Self> {
        let session = item.session?;
        Some(Self {
            id: item.id,
            session_id: session.id,
            kind: inbox_kind(item.kind),
            entered_at: item.entered_at,
            question: item.question,
            request_id: item.request_id,
            status: session.status,
            warmth: item.cache_warmth.as_ref().map(fleet_warmth),
            manager_role: item.manager_role,
            server: Some(server.to_string()),
            manager: item.manager,
        })
    }
}

/// The default inbox's items ([`default_inbox_scope`]), in the served order,
/// and the server clock's now when they were read.
pub(crate) async fn default_inbox_items(
    state: &AppState,
) -> anyhow::Result<(Vec<WaitingItem>, DateTime<Utc>)> {
    let (org_id, allow_unscoped) = default_inbox_scope(state);
    let filters = FilterQuery::default();
    // The pending feedback requests are the scheduler's too: the Manager
    // answers an async one under its session's `feedback` consent (q7,
    // `specs/Manager-Agent.md` § The evaluation scheduler). They are not in
    // [`ranked_inbox`], which the waiting-sessions count also reads.
    let feedback = caller_async_feedback(state, &filters, &org_id, None, allow_unscoped).await?;
    let ranked = Box::pin(ranked_inbox_with_notes(
        state,
        &filters,
        &org_id,
        None,
        allow_unscoped,
        CallerItems {
            feedback,
            ..CallerItems::default()
        },
    ))
    .await?;
    let items = ranked
        .items
        .into_iter()
        // The default inbox lists the sessions' items alone; an item without
        // a session (a feedback request with none, until its consent is the
        // user's default set) is none of the scheduler's yet.
        .filter_map(|(item, context)| {
            Some(WaitingItem {
                id: item.candidate.id,
                session_id: item.candidate.session_id?,
                kind: item.candidate.kind,
                entered_at: item.candidate.entered_at,
                question: context.question,
                request_id: context.request_id,
                status: context.status?,
                warmth: item.candidate.warmth,
                manager_role: context.manager_role,
                server: None,
                manager: context.manager,
            })
        })
        .collect();
    Ok((items, ranked.now))
}

/// What the evaluation scheduler reads: its own server's items and every
/// connected server's (`specs/Inbox-Prioritization.md` § "A fleet's inbox
/// through the local daemon", "The scheduler reads this inbox").
#[derive(Debug, Clone)]
pub(crate) struct SchedulerInbox {
    /// Each item once, its owning server named.
    pub items: Vec<WaitingItem>,
    /// This server's clock when its own inbox was read.
    pub read_at: DateTime<Utc>,
    /// The connected servers whose inbox could not be read.
    pub degraded: Vec<String>,
}

impl SchedulerInbox {
    /// Whether the item `item_id` of `server` (`None`: this server) has left
    /// the inbox: its server was read and lists no item of that id. An item
    /// of a degraded server has not left: its server's answer is unknown, so
    /// its claim and evaluation record stand.
    pub fn has_left(&self, item_id: &str, server: Option<&str>) -> bool {
        if server.is_some_and(|server| self.is_degraded(server)) {
            return false;
        }
        !self.items.iter().any(|item| item.id == item_id)
    }

    /// Whether `server` could not be read.
    pub fn is_degraded(&self, server: &str) -> bool {
        self.degraded.iter().any(|degraded| degraded == server)
    }
}

/// The scheduler's inbox from this server's own items (`local`, read at
/// `read_at`) and each connected server's read. A connected server's item
/// whose session is among `local_sessions` (this server holds it itself: a
/// direct session it registered with the hub) is left out, as is an item an
/// earlier list gave already: this server's own items first, then the
/// servers by name.
pub(crate) fn scheduler_inbox(
    local: Vec<WaitingItem>,
    read_at: DateTime<Utc>,
    mut fleet: Vec<(String, Result<InboxResponse, String>)>,
    local_sessions: &std::collections::HashSet<String>,
) -> SchedulerInbox {
    fleet.sort_by(|(a, _), (b, _)| a.cmp(b));
    let mut seen: std::collections::HashSet<String> =
        local.iter().map(|item| item.id.clone()).collect();
    let mut items = local;
    let mut degraded = Vec::new();
    for (server, read) in fleet {
        match read {
            Ok(inbox) => {
                for item in inbox.items {
                    // An item no session raised is the user's: the scheduler skips it.
                    let Some(session) = &item.session else {
                        continue;
                    };
                    if local_sessions.contains(&session.id) || !seen.insert(item.id.clone()) {
                        continue;
                    }
                    items.extend(WaitingItem::from_fleet(&server, item));
                }
            }
            Err(reason) => {
                tracing::debug!(%server, %reason, "evaluation scheduler: a connected server's inbox could not be read");
                degraded.push(server);
            }
        }
    }
    SchedulerInbox {
        items,
        read_at,
        degraded,
    }
}

/// The scheduler's inbox ([`scheduler_inbox`]): this server's default inbox
/// ([`default_inbox_items`]) and, on a daemon with a fleet, every connected
/// server's. A connected server's items are read as it serves them, whether
/// or not this daemon's fleet index lists their sessions yet: the scheduler
/// reads the owning server for everything it needs, and never opens the
/// session through the index.
pub(crate) async fn scheduler_inbox_items(state: &AppState) -> anyhow::Result<SchedulerInbox> {
    let (local, read_at) = default_inbox_items(state).await?;
    let fleet = match state.config.fleet_upstream.get() {
        Some(upstream) => read_fleet_inboxes(upstream).await,
        None => Vec::new(),
    };
    let local_sessions = local_sessions_among(state, &fleet).await;
    Ok(scheduler_inbox(local, read_at, fleet, &local_sessions))
}

/// The sessions among the connected servers' items that this server holds
/// itself, in its default scope ([`default_inbox_scope`]).
async fn local_sessions_among(
    state: &AppState,
    fleet: &[(String, Result<InboxResponse, String>)],
) -> std::collections::HashSet<String> {
    let ids: Vec<String> = fleet
        .iter()
        .filter_map(|(_, read)| read.as_ref().ok())
        .flat_map(|inbox| {
            inbox.items.iter().filter_map(|item| Some(item.session.as_ref()?.id.clone()))
        })
        .collect();
    if ids.is_empty() {
        return std::collections::HashSet::new();
    }
    let (org_id, allow_unscoped) = default_inbox_scope(state);
    match state
        .session_store
        .existing_session_ids_for_team(&ids, &org_id, None, allow_unscoped)
        .await
    {
        Ok(local) => local,
        Err(error) => {
            // Without the answer every item is kept: a session evaluated as
            // the hub's copy is claimed on the hub, where its own scheduler's
            // claim would be refused, so nothing is decided twice.
            tracing::warn!(%error, "inbox: could not tell this server's sessions among the fleet's items");
            std::collections::HashSet::new()
        }
    }
}

/// The `SessionCacheExpiring` notification for `item`.
fn expiry_notification(
    org_id: &str,
    item: &RankedItem,
    context: &ItemContext,
    notice: &ExpiryNotice,
) -> ah_notification_routing::NewNotification {
    use ah_notification_routing::{
        ContentFormat, NewNotification, NotificationKind, NotificationPayload,
        NotificationRecipient, NotificationSource, Trust, Urgency,
    };
    // Only a session's item is boosted, so only a session's is noticed.
    let label = match &context.session {
        Some(session) => session.title.clone().unwrap_or_else(|| match &session.host {
            Some(host) => format!("session {} on {host}", session.id),
            None => format!("session {}", session.id),
        }),
        None => format!("item {}", item.candidate.id),
    };
    let key = format!("session-cache-expiring/{}", item.candidate.id);
    NewNotification {
        recipient: NotificationRecipient::Role {
            org_id: org_id.to_string(),
            role: "operator".to_string(),
        },
        kind: NotificationKind::SessionCacheExpiring,
        urgency: Urgency::Medium,
        source: NotificationSource::Infrastructure {
            component: "inbox".to_string(),
        },
        // The title quotes the session's title, which is the user's prompt.
        trust: Trust::External,
        payload: NotificationPayload {
            title: format!("Answer soon to keep the cache warm: {label}"),
            body: Some(item.explanation.clone()),
            body_format: ContentFormat::Text,
            attachments: Vec::new(),
            extras: serde_json::json!({
                "session_id": notice.session_id,
                "item_id": item.candidate.id,
                "cache_boost_until": notice.cache_boost_until,
            }),
        },
        expect_response: false,
        response_schema: None,
        expires_at: Some(notice.cache_boost_until),
        correlation_id: Some(key.clone()),
        idempotency_key: Some(key),
    }
}

// ---------------------------------------------------------------------------
// A fleet's inbox through the local daemon
// ---------------------------------------------------------------------------

/// How long the daemon waits for one connected server's inbox before it
/// serves the merge without it (listed as degraded): a slow hub must not
/// hold the local inbox up.
pub(crate) const FLEET_INBOX_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// `local` merged with every connected server's inbox, when this daemon has
/// a fleet (`specs/Inbox-Prioritization.md` § "A fleet's inbox through the
/// local daemon"); `local` unchanged otherwise.
pub(crate) async fn with_fleet(state: &AppState, local: InboxResponse) -> InboxResponse {
    let Some(upstream) = state.config.fleet_upstream.get() else {
        return local;
    };
    if upstream.servers().is_empty() {
        return local;
    }
    let mut reads = read_fleet_inboxes(upstream).await;
    // A server's own sessions are not repeated from the hub: a direct
    // session this daemon registered with the hub is listed there too, under
    // the same item id, and is served once, as this daemon's own item.
    let local_sessions = local_sessions_among(state, &reads).await;
    // A server's inbox reads the server's own database, while this daemon
    // opens a fleet session (`GET /api/v1/sessions/{id}` and every session
    // route) through its index of the fleet's sessions, which follows the
    // servers' lifecycle feeds. An item whose session the index does not list
    // would open as "not found", so it is left out until the index lists it.
    let openable = openable_fleet_sessions(state);
    for (server, read) in &mut reads {
        let Ok(inbox) = read else { continue };
        // An item no session raised (a note) is kept: nothing opens it
        // through the fleet index (`specs/Inbox-Prioritization.md` § "A
        // fleet's inbox through the local daemon", "Only items the daemon can
        // open").
        inbox.items.retain(|item| {
            item.session
                .as_ref()
                .is_none_or(|session| !local_sessions.contains(&session.id))
        });
        let served = inbox.items.len();
        inbox.items.retain(|item| {
            item.session.as_ref().is_none_or(|session| openable.contains(&session.id))
        });
        let left_out = served - inbox.items.len();
        if left_out > 0 {
            tracing::debug!(
                server = %server,
                left_out,
                "inbox: left out items whose session this daemon's fleet index does not list yet"
            );
        }
    }
    merge_fleet_inboxes(local, reads)
}

/// A connected server's `serverOrigin`: its catalog `url` as a base URL a
/// browser opens an item under (`specs/REST-Service/API.md` § Inbox;
/// approved 2026-12-10). Scheme, host, port and any path prefix are kept;
/// userinfo, query, fragment and a trailing `/` are dropped. The catalog
/// already lists the URL so (`GET /api/v1/fleet/servers`); it is parsed again
/// here so that no credential can reach a client through this field whatever
/// the catalog holds. A URL a browser could not open (not `http`/`https`, no
/// host, unparseable) gives none rather than a link that leads nowhere.
///
/// URL parsing follows the WHATWG URL Standard (<https://url.spec.whatwg.org/>),
/// which also lowercases the scheme and host and drops a default port.
pub(crate) fn server_origin(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
        return None;
    }
    parsed.set_username("").ok()?;
    parsed.set_password(None).ok()?;
    parsed.set_query(None);
    parsed.set_fragment(None);
    Some(parsed.as_str().trim_end_matches('/').to_string())
}

/// Every connected server's inbox, read side by side, each within
/// [`FLEET_INBOX_TIMEOUT`], or the reason it could not be read.
async fn read_fleet_inboxes(
    upstream: std::sync::Arc<dyn crate::fleet_upstream::FleetUpstream>,
) -> Vec<(String, Result<InboxResponse, String>)> {
    let reads = upstream.servers().into_iter().map(|server| {
        let upstream = upstream.clone();
        async move {
            let read =
                tokio::time::timeout(FLEET_INBOX_TIMEOUT, upstream.inbox(&server.name)).await;
            let result = match read {
                Ok(Ok(mut inbox)) => {
                    // Each of the server's items opens under its base URL;
                    // whatever the server itself set is replaced, as `server`
                    // is in the merge.
                    let origin = server_origin(&server.url);
                    for item in &mut inbox.items {
                        item.server_origin.clone_from(&origin);
                        // Its tags are shown here whatever that server
                        // allowed: what a tag may not hold (a terminal
                        // escape, a bidirectional override) is removed
                        // (`specs/Agent-Feedback.md` § Tags).
                        item.tags = ah_rest_api_contract::sanitize_remote_tags(&item.tags);
                    }
                    Ok(inbox)
                }
                Ok(Err(error)) => Err(crate::error::ServerError::from(error).to_string()),
                Err(_) => Err(format!(
                    "its inbox did not answer within {} s",
                    FLEET_INBOX_TIMEOUT.as_secs()
                )),
            };
            (server.name, result)
        }
    });
    futures::future::join_all(reads).await
}

/// The fleet sessions this daemon's session routes resolve: the ones its
/// index lists, on a server that serves fleet sessions at all
/// ([`crate::handlers::fleet_sessions::upstream`]).
fn openable_fleet_sessions(state: &AppState) -> std::collections::HashSet<String> {
    crate::handlers::fleet_sessions::upstream(state)
        .map(|upstream| {
            crate::handlers::fleet_sessions::fleet_sessions(upstream.as_ref())
                .into_iter()
                .map(|row| row.session_id)
                .collect()
        })
        .unwrap_or_default()
}

/// Merge the daemon's own inbox with its servers' (each in its server's
/// order, or the reason it could not be read).
///
/// The stake that ranks items within a level never leaves a server, so the
/// merged order is not recomputed: it repeatedly takes the best of the
/// lists' first items by the rules the items show (§ "Order" rules 1 to 4
/// and 6, as `ah_inbox`'s selector applies them), the local list first and
/// the servers by name on a tie. Comparing only first items keeps each
/// server's order and is well defined, where a comparator over all items
/// that mixed a server's order with "the older first" could loop.
pub(crate) fn merge_fleet_inboxes(
    local: InboxResponse,
    mut servers: Vec<(String, Result<InboxResponse, String>)>,
) -> InboxResponse {
    servers.sort_by(|(a, _), (b, _)| a.cmp(b));
    let mut next_change_at = local.next_change_at;
    let mut degraded = local.degraded;
    let mut lists = vec![std::collections::VecDeque::from(local.items)];
    for (server, read) in servers {
        match read {
            Ok(inbox) => {
                next_change_at = match (next_change_at, inbox.next_change_at) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                lists.push(
                    inbox
                        .items
                        .into_iter()
                        .map(|mut item| {
                            item.server = Some(server.clone());
                            item
                        })
                        .collect(),
                );
            }
            Err(reason) => {
                degraded.push(ah_rest_api_contract::InboxDegradedServer { server, reason })
            }
        }
    }

    let mut items = Vec::with_capacity(lists.iter().map(std::collections::VecDeque::len).sum());
    loop {
        // The first list whose first item no later list's beats: on a tie
        // the earlier list (local, then servers by name) wins.
        let best = lists
            .iter()
            .enumerate()
            .filter_map(|(index, list)| list.front().map(|item| (index, item)))
            .reduce(|best, candidate| {
                if merge_order(candidate.1, best.1) == std::cmp::Ordering::Less {
                    candidate
                } else {
                    best
                }
            })
            .map(|(index, _)| index);
        let Some(index) = best else { break };
        let Some(mut item) = lists[index].pop_front() else {
            break;
        };
        item.position = u32::try_from(items.len() + 1).unwrap_or(u32::MAX);
        items.push(item);
    }

    InboxResponse {
        items,
        generated_at: local.generated_at,
        next_change_at,
        degraded,
        // How complete this server's own wait state is: a connected server's
        // is its own, and its items are listed as it serves them.
        backfill: local.backfill,
        unknown: local.unknown,
        cursor: None,
    }
}

/// § "Order" as a served item shows it: a live blocking question first, then
/// higher effective priority, boosted
/// first with the earlier deadline (an open-ended boost after every timed
/// one), a stopped agent before async feedback, then the older. The stake
/// (rule 5) is not on the wire.
fn merge_order(a: &InboxItem, b: &InboxItem) -> std::cmp::Ordering {
    let deadline_key = |item: &InboxItem| {
        let deadline = item.boost.as_ref().and_then(|boost| boost.deadline);
        (deadline.is_none(), deadline)
    };
    let stopped = |item: &InboxItem| item.kind != InboxItemKind::AsyncFeedback;
    b.blocking_live
        .cmp(&a.blocking_live)
        .then_with(|| b.effective_priority.cmp(&a.effective_priority))
        .then_with(|| b.boost.is_some().cmp(&a.boost.is_some()))
        .then_with(|| {
            if a.boost.is_some() && b.boost.is_some() {
                deadline_key(a).cmp(&deadline_key(b))
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .then_with(|| stopped(b).cmp(&stopped(a)))
        .then_with(|| a.entered_at.cmp(&b.entered_at))
}

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod tests;
