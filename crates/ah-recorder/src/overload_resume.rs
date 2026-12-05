// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Overload-resume episodes (HD-AREQ6, `specs/Halt-Discovery.md` § "The
//! recorder resumes the session").
//!
//! When the proxy's overload hold cannot get past a provider overload, it
//! hands the overload back to the agent and publishes the delivered hand-off
//! on its notification socket; the recorder writes it to the AHR file as a
//! `ProxyOverloadHold` event (`phase = handed_off`). The agent re-sends; when
//! an answer finally reaches it, the proxy publishes the end of the held
//! sequence (`phase = ended`). If instead the agent's **turn ends** after a
//! hand-off with no answer since, the overload stopped the session, and the
//! recorder opens one overload-resume episode for it: an `OverloadResume`
//! event (`state = opened`) naming the held sequence and how long it held
//! the turn.
//!
//! The turn's end is the recorder's `SessionAwaitingInputKind` event of kind
//! `TurnEnded`, whichever source produced it (Codex's `task_complete` settle,
//! a hook, the activity IPC), so the rule is the same for every agent.
//!
//! [`OverloadResumeTracker`] is the rule as a state machine over the session
//! events the recorder writes; both recorders run every event they write
//! through one [`OverloadResumeMonitor`] and write the events it returns
//! after it. An open episode is what the resume schedule, the provider probe
//! and the prompt attach to; it closes for one of
//! [`EpisodeCloseReason`]'s stop conditions.
//!
//! [`OverloadResumeConfig`] is `[anti_halting.overload_resume]` as the
//! recorder uses it (`specs/Halt-Discovery.md` § "Resuming after an overload
//! the proxy could not absorb" → Configuration). The launcher reads and
//! validates the table (`ah_command_trace_server::anti_halting::
//! OverloadResumeSettings`) and hands the recorder this typed copy; with
//! `max_attempts = 0` the feature is off and the rule opens no episode.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_api_contract::{
    AwaitingInputKind, OVERLOAD_HOLD_PHASE_ENDED, OVERLOAD_HOLD_PHASE_HANDED_OFF,
    OVERLOAD_RESUME_OPENED_TURN_ENDED_AFTER_HANDOFF, OVERLOAD_RESUME_STATE_CLOSED,
    OVERLOAD_RESUME_STATE_OPENED, SessionEvent,
};

/// `[anti_halting.overload_resume] max_attempts`'s default: the spec's "very
/// high" bound on wakes (HD-AREQ6), about 10 days at the `max_interval` cap.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 1000;

/// `[anti_halting.overload_resume] first_interval`'s default: 2 minutes.
pub const DEFAULT_FIRST_INTERVAL: Duration = Duration::from_secs(2 * 60);

/// `[anti_halting.overload_resume] max_interval`'s default: the spec's cap of
/// about 15 minutes (HD-AREQ6).
pub const DEFAULT_MAX_INTERVAL: Duration = Duration::from_secs(15 * 60);

/// `[anti_halting.overload_resume] prompt`'s default: what the recorder types
/// into a session the provider's overload stopped.
pub const DEFAULT_PROMPT: &str = "The session was interrupted due to Codex server overload. \
     Please resume all work. (Sent automatically by Agent Harbor.)";

/// `[anti_halting.overload_resume]`, validated, as the recorder uses it.
///
/// The launcher builds it from the configuration, which refuses a value
/// that breaks the invariants below (a bare-number duration, a zero
/// `first_interval`, a `first_interval` past `max_interval`, an empty
/// `prompt`), so a recorder never sees one. [`Default`] is the spec's
/// defaults, which is also what a recorder no launcher configured uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverloadResumeConfig {
    /// How many scheduled wakes an episode may take before it closes as
    /// [`EpisodeCloseReason::AttemptsExhausted`]. `0` disables the feature:
    /// no episode opens ([`Self::enabled`]).
    pub max_attempts: u32,
    /// The first wait after the turn ends. Positive.
    pub first_interval: Duration,
    /// The longest wait: the schedule doubles from `first_interval` up to
    /// this and stays there. At least `first_interval`.
    pub max_interval: Duration,
    /// What the recorder types into the session to resume it. Not empty.
    pub prompt: String,
}

impl Default for OverloadResumeConfig {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            first_interval: DEFAULT_FIRST_INTERVAL,
            max_interval: DEFAULT_MAX_INTERVAL,
            prompt: DEFAULT_PROMPT.to_string(),
        }
    }
}

impl OverloadResumeConfig {
    /// Whether overload resume is on: `max_attempts = 0` disables it
    /// (HD-AREQ6), and then a stopped turn opens no episode.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.max_attempts > 0
    }
}

/// Why an overload-resume episode closed: the stop conditions of
/// `specs/Halt-Discovery.md` § "The recorder resumes the session".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeCloseReason {
    /// The agent's LLM traffic succeeded again.
    LlmTrafficSucceeded,
    /// A human typed into the session.
    HumanInput,
    /// The session ended.
    SessionEnded,
    /// `max_attempts` wakes passed without a resume.
    AttemptsExhausted,
}

impl EpisodeCloseReason {
    /// The spelling the AHR event uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LlmTrafficSucceeded => "llm_traffic_succeeded",
            Self::HumanInput => "human_input",
            Self::SessionEnded => "session_ended",
            Self::AttemptsExhausted => "attempts_exhausted",
        }
    }
}

/// Where an episode is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeState {
    /// Opened, not yet closed: the session is being resumed.
    Open,
    /// Closed, for the reason given.
    Closed(EpisodeCloseReason),
}

/// One overload-resume episode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverloadResumeEpisode {
    /// The episode's id: the held sequence it was opened for and its ordinal
    /// in this recording (`<sequence id>#<n>`), so it is unique in the
    /// session and names its sequence.
    pub id: String,
    /// The held sequence whose hand-off stopped the turn.
    pub sequence_id: String,
    /// Hand-offs the sequence had delivered when the turn ended.
    pub handoffs: u32,
    /// How long the sequence had held the turn at its last hand-off, ms.
    pub held_ms: u64,
    /// When it opened (ms since the Unix epoch).
    pub opened_at_ms: u64,
    /// Open or closed.
    pub state: EpisodeState,
}

/// The last hand-off of a held sequence, waiting for the turn to end.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingHandoff {
    sequence_id: String,
    handoffs: u32,
    held_ms: u64,
}

/// The overload-resume rule over the session events the recorder writes.
///
/// [`Default`] runs it under the spec's default configuration.
#[derive(Debug, Default)]
pub struct OverloadResumeTracker {
    /// `[anti_halting.overload_resume]`: whether the rule opens episodes at
    /// all, and what the resume schedule an episode runs is.
    config: OverloadResumeConfig,
    /// A delivered hand-off that no answer has followed yet: the trigger,
    /// armed until the turn ends (opening an episode) or an answer arrives.
    pending: Option<PendingHandoff>,
    /// The latest episode, open or closed.
    episode: Option<OverloadResumeEpisode>,
    /// Episodes opened so far, for their ids.
    opened: u32,
}

impl OverloadResumeTracker {
    /// The rule under `config`.
    #[must_use]
    pub fn new(config: OverloadResumeConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    /// The configuration the rule runs under.
    pub fn config(&self) -> &OverloadResumeConfig {
        &self.config
    }

    /// Observe one event the recorder wrote, at `now_ms`, and return the
    /// event to write after it, if it opened an episode.
    ///
    /// - A `ProxyOverloadHold` hand-off arms the trigger.
    /// - The sequence's end (an answer reached the agent) disarms it.
    /// - A `TurnEnded` wait with the trigger armed opens an episode, unless
    ///   one is already open: that stop is the open episode's. Either way the
    ///   trigger is spent, so one stop opens at most one episode however
    ///   many sources report the turn's end.
    ///
    /// Under `max_attempts = 0` nothing arms and nothing opens: the feature
    /// is off ([`OverloadResumeConfig::enabled`]).
    pub fn observe_at(&mut self, event: &SessionEvent, now_ms: u64) -> Option<SessionEvent> {
        if !self.config.enabled() {
            return None;
        }
        match event {
            SessionEvent::ProxyOverloadHold(hold) => {
                if hold.phase == OVERLOAD_HOLD_PHASE_HANDED_OFF.as_bytes() {
                    self.pending = Some(PendingHandoff {
                        sequence_id: String::from_utf8_lossy(&hold.sequence_id).into_owned(),
                        handoffs: hold.handoffs,
                        held_ms: hold.held_ms,
                    });
                } else if hold.phase == OVERLOAD_HOLD_PHASE_ENDED.as_bytes() {
                    self.pending = None;
                }
                None
            }
            SessionEvent::SessionAwaitingInputKind(wait)
                if wait.kind == AwaitingInputKind::TurnEnded =>
            {
                let pending = self.pending.take()?;
                if self.open_episode().is_some() {
                    return None;
                }
                self.opened = self.opened.saturating_add(1);
                let episode = OverloadResumeEpisode {
                    id: format!("{}#{}", pending.sequence_id, self.opened),
                    sequence_id: pending.sequence_id,
                    handoffs: pending.handoffs,
                    held_ms: pending.held_ms,
                    opened_at_ms: now_ms,
                    state: EpisodeState::Open,
                };
                let opened = episode_event(
                    &episode,
                    OVERLOAD_RESUME_STATE_OPENED,
                    OVERLOAD_RESUME_OPENED_TURN_ENDED_AFTER_HANDOFF,
                    now_ms,
                );
                self.episode = Some(episode);
                Some(opened)
            }
            _ => None,
        }
    }

    /// The open episode, if there is one.
    pub fn open_episode(&self) -> Option<&OverloadResumeEpisode> {
        self.episode.as_ref().filter(|episode| episode.state == EpisodeState::Open)
    }

    /// Close the open episode for `reason` at `now_ms`, returning the event
    /// to write; `None` when no episode is open.
    pub fn close_at(&mut self, reason: EpisodeCloseReason, now_ms: u64) -> Option<SessionEvent> {
        let episode =
            self.episode.as_mut().filter(|episode| episode.state == EpisodeState::Open)?;
        episode.state = EpisodeState::Closed(reason);
        Some(episode_event(
            episode,
            OVERLOAD_RESUME_STATE_CLOSED,
            reason.as_str(),
            now_ms,
        ))
    }
}

/// The AHR event of `episode` in `state` for `reason`.
fn episode_event(
    episode: &OverloadResumeEpisode,
    state: &str,
    reason: &str,
    now_ms: u64,
) -> SessionEvent {
    SessionEvent::overload_resume(
        episode.id.clone(),
        state,
        reason,
        episode.sequence_id.clone(),
        episode.handoffs,
        episode.held_ms,
        now_ms,
    )
}

/// A recording's [`OverloadResumeTracker`], shared by the places that write
/// its session events. Cloning shares it.
#[derive(Debug, Clone, Default)]
pub struct OverloadResumeMonitor {
    tracker: Arc<Mutex<OverloadResumeTracker>>,
}

impl OverloadResumeMonitor {
    /// A monitor whose rule runs under `config`.
    #[must_use]
    pub fn new(config: OverloadResumeConfig) -> Self {
        Self {
            tracker: Arc::new(Mutex::new(OverloadResumeTracker::new(config))),
        }
    }

    /// [`OverloadResumeTracker::observe_at`] now.
    pub fn observe(&self, event: &SessionEvent) -> Option<SessionEvent> {
        let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
        self.with_tracker(|tracker| tracker.observe_at(event, now_ms))
    }

    /// Run `f` on the tracker. A poisoned lock still holds a consistent
    /// tracker: every transition is a few field assignments.
    pub fn with_tracker<R>(&self, f: impl FnOnce(&mut OverloadResumeTracker) -> R) -> R {
        let mut tracker = self.tracker.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&mut tracker)
    }
}

#[cfg(test)]
mod tests {
    //! The episode rule on the real tracker and the real contract events.
    //! No mocks.

    use super::*;
    use ah_rest_api_contract::{SessionOverloadResumeEvent, SessionProxyOverloadHoldEvent};

    fn hold(sequence: &str, phase: &str, handoffs: u32, held_ms: u64) -> SessionEvent {
        SessionEvent::ProxyOverloadHold(SessionProxyOverloadHoldEvent {
            sequence_id: sequence.as_bytes().to_vec(),
            phase: phase.as_bytes().to_vec(),
            outcome: Vec::new(),
            transport: b"mitm-http".to_vec(),
            attempts: 1,
            waited_ms: 50,
            retry_after_secs: 1,
            handoffs,
            held_ms,
            timestamp: 1,
        })
    }

    fn turn_ended() -> SessionEvent {
        SessionEvent::session_awaiting_input_kind(
            "codex-task-complete",
            AwaitingInputKind::TurnEnded,
            2,
        )
    }

    fn opened(event: Option<SessionEvent>) -> SessionOverloadResumeEvent {
        match event {
            Some(SessionEvent::OverloadResume(event)) => event,
            other => panic!("expected an opened episode, got {other:?}"),
        }
    }

    /// A hand-off followed by the turn's end opens one episode naming the
    /// sequence and its held time; a second report of the same turn end does
    /// not open another.
    #[test]
    fn a_turn_ending_after_a_handoff_opens_one_episode() {
        let mut tracker = OverloadResumeTracker::default();
        assert_eq!(
            tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 181_000), 10),
            None
        );
        assert_eq!(
            tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 2, 363_000), 11),
            None
        );
        let event = opened(tracker.observe_at(&turn_ended(), 20));
        assert_eq!(event.state, OVERLOAD_RESUME_STATE_OPENED.as_bytes());
        assert_eq!(
            event.reason,
            OVERLOAD_RESUME_OPENED_TURN_ENDED_AFTER_HANDOFF.as_bytes()
        );
        assert_eq!(event.sequence_id, b"seq");
        assert_eq!(event.episode_id, b"seq#1");
        assert_eq!(
            (event.handoffs, event.held_ms, event.timestamp),
            (2, 363_000, 20)
        );
        assert_eq!(
            tracker.observe_at(&turn_ended(), 21),
            None,
            "the same stop, reported again"
        );
        assert_eq!(tracker.open_episode().map(|e| e.id.as_str()), Some("seq#1"));
    }

    /// An answer after the hand-off disarms the trigger: the turn that then
    /// ends opens nothing. A turn end with no hand-off opens nothing.
    #[test]
    fn an_answer_after_the_handoff_cancels_the_trigger() {
        let mut tracker = OverloadResumeTracker::default();
        assert_eq!(tracker.observe_at(&turn_ended(), 1), None, "no hand-off");
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 2);
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_ENDED, 1, 60), 3);
        assert_eq!(tracker.observe_at(&turn_ended(), 4), None);
        assert!(tracker.open_episode().is_none());
    }

    /// While an episode is open, another stop folds into it; once it is
    /// closed, the next stop opens a new episode with its own id.
    #[test]
    fn an_open_episode_absorbs_further_stops_until_it_closes() {
        let mut tracker = OverloadResumeTracker::default();
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 1);
        opened(tracker.observe_at(&turn_ended(), 2));
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 2, 90), 3);
        assert_eq!(
            tracker.observe_at(&turn_ended(), 4),
            None,
            "folded into the open episode"
        );
        let closed = match tracker.close_at(EpisodeCloseReason::HumanInput, 5) {
            Some(SessionEvent::OverloadResume(event)) => event,
            other => panic!("expected a closed episode, got {other:?}"),
        };
        assert_eq!(closed.state, OVERLOAD_RESUME_STATE_CLOSED.as_bytes());
        assert_eq!(closed.reason, b"human_input");
        assert_eq!(closed.episode_id, b"seq#1");
        assert_eq!(
            tracker.close_at(EpisodeCloseReason::SessionEnded, 6),
            None,
            "already closed"
        );
        assert_eq!(
            tracker.observe_at(&turn_ended(), 6),
            None,
            "a spent trigger does not reopen an episode once the open one closed"
        );
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 3, 120), 7);
        assert_eq!(
            opened(tracker.observe_at(&turn_ended(), 8)).episode_id,
            b"seq#2"
        );
    }

    /// The configuration's defaults are the spec's
    /// (`specs/Halt-Discovery.md` § "Resuming after an overload the proxy
    /// could not absorb" → Configuration), and they leave the feature on.
    #[test]
    fn the_default_configuration_is_the_specs() {
        let config = OverloadResumeConfig::default();
        assert_eq!(config.max_attempts, 1000);
        assert_eq!(config.first_interval, Duration::from_secs(120));
        assert_eq!(config.max_interval, Duration::from_secs(900));
        assert_eq!(
            config.prompt,
            "The session was interrupted due to Codex server overload. Please resume all work. \
             (Sent automatically by Agent Harbor.)"
        );
        assert!(config.enabled());
        assert_eq!(
            OverloadResumeTracker::default().config(),
            &config,
            "an unconfigured rule runs under the defaults"
        );
        assert!(
            OverloadResumeConfig {
                max_attempts: 1,
                ..config
            }
            .enabled(),
            "one attempt is on"
        );
    }

    /// `max_attempts = 0` disables overload resume (HD-AREQ6): a turn that
    /// ends after a hand-off opens no episode, through the tracker and
    /// through the monitor the recorders share, and nothing stays armed for
    /// a later turn end. The same events open one under `max_attempts = 1`.
    #[test]
    fn max_attempts_zero_opens_no_episode() {
        let disabled = OverloadResumeConfig {
            max_attempts: 0,
            ..OverloadResumeConfig::default()
        };
        assert!(!disabled.enabled());
        let mut tracker = OverloadResumeTracker::new(disabled.clone());
        assert_eq!(
            tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 1),
            None
        );
        assert_eq!(tracker.observe_at(&turn_ended(), 2), None, "no episode");
        assert_eq!(tracker.observe_at(&turn_ended(), 3), None, "nor later");
        assert!(tracker.open_episode().is_none());
        assert_eq!(tracker.close_at(EpisodeCloseReason::SessionEnded, 4), None);

        let monitor = OverloadResumeMonitor::new(disabled);
        assert_eq!(
            monitor.observe(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50)),
            None
        );
        assert_eq!(monitor.observe(&turn_ended()), None, "the shared monitor");

        let mut enabled = OverloadResumeTracker::new(OverloadResumeConfig {
            max_attempts: 1,
            ..OverloadResumeConfig::default()
        });
        enabled.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 1);
        assert_eq!(
            opened(enabled.observe_at(&turn_ended(), 2)).episode_id,
            b"seq#1",
            "the control: the same events open an episode when the feature is on"
        );
    }

    /// A question the agent parks on is not the turn's end.
    #[test]
    fn only_a_turn_end_triggers() {
        let mut tracker = OverloadResumeTracker::default();
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 1);
        let question = SessionEvent::session_awaiting_input_kind(
            "question",
            AwaitingInputKind::QuestionPending,
            2,
        );
        assert_eq!(tracker.observe_at(&question, 2), None);
        assert!(
            tracker.observe_at(&turn_ended(), 3).is_some(),
            "the trigger stayed armed"
        );
    }
}
